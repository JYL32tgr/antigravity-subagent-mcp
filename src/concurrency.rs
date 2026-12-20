//! Cross-process Windows concurrency limiting and Job Object lifecycle isolation.
//!
//! Uses Win32 Named Kernel Semaphores (zero lock files on disk) and a Win32 Job Object
//! with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so child `agy.exe` processes can never linger
//! if the MCP server exits unexpectedly. On non-Windows platforms, falls back cleanly to
//! in-process Tokio synchronization primitives.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

pub const TASK_SEMAPHORE_NAME: &str = r"Local\AntigravitySubagentMcp_TaskSlots_v1";
pub const MEDIA_SEMAPHORE_NAME: &str = r"Local\AntigravitySubagentMcp_MediaSerial_v1";

pub const IS_WINDOWS: bool = cfg!(windows);

#[derive(Debug, Clone)]
pub struct ConcurrencyTimeoutError(pub String);

impl std::fmt::Display for ConcurrencyTimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ConcurrencyTimeoutError {}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateSemaphoreW, OpenProcess, ReleaseSemaphore, WaitForSingleObject, PROCESS_SET_QUOTA,
        PROCESS_TERMINATE,
    };

    #[derive(Debug)]
    struct SendHandle(usize);

    impl SendHandle {
        fn new(h: HANDLE) -> Option<Self> {
            let v = h as usize;
            if v == 0 {
                None
            } else {
                Some(Self(v))
            }
        }

        fn raw(&self) -> HANDLE {
            self.0 as HANDLE
        }
    }

    impl Drop for SendHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.raw());
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    #[derive(Debug)]
    pub struct NamedSemaphore {
        name: String,
        handle: SendHandle,
    }

    impl NamedSemaphore {
        pub fn new(name: &str, max_count: usize) -> Result<Self, String> {
            let wide = to_wide_null(name);
            let max_i32 = max_count.max(1).min(i32::MAX as usize) as i32;
            let h = unsafe { CreateSemaphoreW(std::ptr::null(), max_i32, max_i32, wide.as_ptr()) };
            let handle = SendHandle::new(h).ok_or_else(|| {
                format!(
                    "CreateSemaphoreW({name:?}) failed: {}",
                    std::io::Error::last_os_error()
                )
            })?;
            Ok(Self {
                name: name.to_string(),
                handle,
            })
        }

        pub fn acquire_blocking(&self, timeout: Duration) -> Result<bool, String> {
            let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
            let res = unsafe { WaitForSingleObject(self.handle.raw(), ms) };
            if res == WAIT_OBJECT_0 || res == WAIT_ABANDONED {
                Ok(true)
            } else if res == WAIT_TIMEOUT {
                Ok(false)
            } else {
                Err(format!(
                    "WaitForSingleObject({:?}) failed: result={res}, err={}",
                    self.name,
                    std::io::Error::last_os_error()
                ))
            }
        }

        pub fn release(&self) {
            unsafe {
                ReleaseSemaphore(self.handle.raw(), 1, std::ptr::null_mut());
            }
        }
    }

    #[derive(Debug)]
    pub struct KillOnCloseJob {
        handle: Option<SendHandle>,
    }

    impl KillOnCloseJob {
        pub fn new() -> Self {
            unsafe {
                let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                let Some(handle) = SendHandle::new(raw) else {
                    return Self { handle: None };
                };
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle.raw(),
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok != 0 {
                    Self {
                        handle: Some(handle),
                    }
                } else {
                    Self { handle: None }
                }
            }
        }

        pub fn assign_pid(&self, pid: u32) -> bool {
            let Some(ref handle) = self.handle else {
                return false;
            };
            if pid == 0 {
                return false;
            }
            unsafe {
                let proc_h = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                let Some(proc_guard) = SendHandle::new(proc_h) else {
                    return false;
                };
                AssignProcessToJobObject(handle.raw(), proc_guard.raw()) != 0
            }
        }
    }
}

#[cfg(not(windows))]
mod win32 {
    use std::time::Duration;

    #[derive(Debug)]
    pub struct NamedSemaphore;

    impl NamedSemaphore {
        pub fn new(_name: &str, _max_count: usize) -> Result<Self, String> {
            Ok(Self)
        }

        pub fn acquire_blocking(&self, _timeout: Duration) -> Result<bool, String> {
            Ok(true)
        }

        pub fn release(&self) {}
    }

    #[derive(Debug)]
    pub struct KillOnCloseJob;

    impl KillOnCloseJob {
        pub fn new() -> Self {
            Self
        }

        pub fn assign_pid(&self, _pid: u32) -> bool {
            false
        }
    }
}

pub use win32::KillOnCloseJob;

fn parse_usize_env(name: &str, default: usize, min_v: usize, max_v: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|v| v.clamp(min_v, max_v))
        .unwrap_or(default)
}

fn parse_f64_env(name: &str, default: f64, min_v: f64, max_v: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(min_v, max_v))
        .unwrap_or(default)
}

struct LimiterInner {
    max_concurrency: usize,
    media_cooldown: Duration,
    queue_timeout: Duration,
    task_async_sem: Arc<Semaphore>,
    media_async_lock: Arc<Mutex<()>>,
    task_os_sem: Arc<win32::NamedSemaphore>,
    media_os_sem: Arc<win32::NamedSemaphore>,
    active_tasks: AtomicUsize,
    active_media: AtomicUsize,
    waiting_tasks: AtomicUsize,
    waiting_media: AtomicUsize,
    last_media_finished: std::sync::Mutex<Option<Instant>>,
}

#[derive(Clone)]
pub struct ConcurrencyLimiter {
    inner: Arc<LimiterInner>,
}

impl ConcurrencyLimiter {
    pub fn from_env() -> Result<Self, String> {
        let max_concurrency = parse_usize_env("AGY_MCP_MAX_CONCURRENCY", 2, 1, 3);
        let media_cooldown_sec = parse_f64_env("AGY_MCP_MEDIA_COOLDOWN_SEC", 8.0, 0.0, 120.0);
        let queue_timeout_sec = parse_f64_env("AGY_MCP_QUEUE_TIMEOUT_SEC", 180.0, 1.0, 600.0);
        Self::new(
            max_concurrency,
            Duration::from_secs_f64(media_cooldown_sec),
            Duration::from_secs_f64(queue_timeout_sec),
            TASK_SEMAPHORE_NAME,
            MEDIA_SEMAPHORE_NAME,
        )
    }

    pub fn new(
        max_concurrency: usize,
        media_cooldown: Duration,
        queue_timeout: Duration,
        task_sem_name: &str,
        media_sem_name: &str,
    ) -> Result<Self, String> {
        let max_c = max_concurrency.clamp(1, 3);
        let task_os_sem = Arc::new(win32::NamedSemaphore::new(task_sem_name, max_c)?);
        let media_os_sem = Arc::new(win32::NamedSemaphore::new(media_sem_name, 1)?);
        Ok(Self {
            inner: Arc::new(LimiterInner {
                max_concurrency: max_c,
                media_cooldown,
                queue_timeout,
                task_async_sem: Arc::new(Semaphore::new(max_c)),
                media_async_lock: Arc::new(Mutex::new(())),
                task_os_sem,
                media_os_sem,
                active_tasks: AtomicUsize::new(0),
                active_media: AtomicUsize::new(0),
                waiting_tasks: AtomicUsize::new(0),
                waiting_media: AtomicUsize::new(0),
                last_media_finished: std::sync::Mutex::new(None),
            }),
        })
    }

    pub fn snapshot(&self) -> Value {
        let remaining_cooldown_sec = self
            .inner
            .last_media_finished
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|t| {
                let elapsed = t.elapsed();
                if elapsed < self.inner.media_cooldown {
                    ((self.inner.media_cooldown - elapsed).as_secs_f64() * 100.0).round() / 100.0
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);

        json!({
            "max_concurrency": self.inner.max_concurrency,
            "media_max_concurrency": 1,
            "media_cooldown_seconds": self.inner.media_cooldown.as_secs_f64(),
            "queue_timeout_seconds": self.inner.queue_timeout.as_secs_f64(),
            "cross_process_kernel_semaphores": IS_WINDOWS,
            "active_tasks_in_process": self.inner.active_tasks.load(Ordering::Relaxed),
            "active_media_in_process": self.inner.active_media.load(Ordering::Relaxed),
            "waiting_tasks_in_process": self.inner.waiting_tasks.load(Ordering::Relaxed),
            "waiting_media_in_process": self.inner.waiting_media.load(Ordering::Relaxed),
            "media_cooldown_remaining_sec": remaining_cooldown_sec,
        })
    }

    pub async fn acquire(&self, is_media: bool) -> Result<SlotGuard, ConcurrencyTimeoutError> {
        let deadline = Instant::now() + self.inner.queue_timeout;
        let remaining = || -> Result<Duration, ConcurrencyTimeoutError> {
            let now = Instant::now();
            if now >= deadline {
                Err(ConcurrencyTimeoutError(format!(
                    "Timed out after {:.1}s waiting for an available {} execution slot.",
                    self.inner.queue_timeout.as_secs_f64(),
                    if is_media {
                        "media (Nano Banana serial)"
                    } else {
                        "subagent"
                    }
                )))
            } else {
                Ok(deadline - now)
            }
        };

        // RAII guard pieces released cleanly on error, drop, or cancellation.
        let mut media_async_guard: Option<OwnedMutexGuard<()>> = None;
        let mut media_os_acquired = false;
        let mut task_async_guard: Option<OwnedSemaphorePermit> = None;
        let mut task_os_acquired = false;

        // 1. Media / Nano Banana tasks acquire strict serial lock FIRST (concurrency = 1)
        //    and honor post-run cooldown pacing.
        if is_media {
            self.inner.waiting_media.fetch_add(1, Ordering::Relaxed);
            let media_res: Result<(), ConcurrencyTimeoutError> = async {
                let rem = remaining()?;
                let g = tokio::time::timeout(rem, self.inner.media_async_lock.clone().lock_owned())
                    .await
                    .map_err(|_| {
                        ConcurrencyTimeoutError(format!(
                            "Timed out after {:.1}s waiting for Nano Banana / media serial slot.",
                            self.inner.queue_timeout.as_secs_f64()
                        ))
                    })?;
                media_async_guard = Some(g);

                let rem_os = remaining()?;
                let sem = self.inner.media_os_sem.clone();
                let acquired = tokio::task::spawn_blocking(move || sem.acquire_blocking(rem_os))
                    .await
                    .map_err(|e| ConcurrencyTimeoutError(format!("Semaphore wait join error: {e}")))?
                    .map_err(ConcurrencyTimeoutError)?;
                if !acquired {
                    return Err(ConcurrencyTimeoutError(format!(
                        "Timed out after {:.1}s waiting for cross-process Nano Banana / media serial slot.",
                        self.inner.queue_timeout.as_secs_f64()
                    )));
                }
                media_os_acquired = true;

                let cooldown_wait = self
                    .inner
                    .last_media_finished
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .and_then(|last| self.inner.media_cooldown.checked_sub(last.elapsed()));

                if let Some(wait_dur) = cooldown_wait {
                    if !wait_dur.is_zero() {
                        let rem_cd = remaining()?;
                        if wait_dur > rem_cd {
                            return Err(ConcurrencyTimeoutError(format!(
                                "Media cooldown ({:.1}s) exceeds remaining queue timeout.",
                                wait_dur.as_secs_f64()
                            )));
                        }
                        tokio::time::sleep(wait_dur).await;
                    }
                }
                Ok(())
            }
            .await;
            self.inner.waiting_media.fetch_sub(1, Ordering::Relaxed);

            if let Err(err) = media_res {
                if media_os_acquired {
                    self.inner.media_os_sem.release();
                }
                drop(media_async_guard);
                return Err(err);
            }
        }

        // 2. General subagent concurrency slot (default 2, cross-process kernel semaphore)
        self.inner.waiting_tasks.fetch_add(1, Ordering::Relaxed);
        let task_res: Result<(), ConcurrencyTimeoutError> = async {
            let rem = remaining()?;
            let permit =
                tokio::time::timeout(rem, self.inner.task_async_sem.clone().acquire_owned())
                    .await
                    .map_err(|_| {
                        ConcurrencyTimeoutError(format!(
                            "Timed out after {:.1}s waiting for an available subagent concurrency slot.",
                            self.inner.queue_timeout.as_secs_f64()
                        ))
                    })?
                    .map_err(|_| {
                        ConcurrencyTimeoutError("Subagent concurrency semaphore closed.".to_string())
                    })?;
            task_async_guard = Some(permit);

            let rem_os = remaining()?;
            let sem = self.inner.task_os_sem.clone();
            let acquired = tokio::task::spawn_blocking(move || sem.acquire_blocking(rem_os))
                .await
                .map_err(|e| ConcurrencyTimeoutError(format!("Semaphore wait join error: {e}")))?
                .map_err(ConcurrencyTimeoutError)?;
            if !acquired {
                return Err(ConcurrencyTimeoutError(format!(
                    "Timed out after {:.1}s waiting for cross-process subagent concurrency slot.",
                    self.inner.queue_timeout.as_secs_f64()
                )));
            }
            task_os_acquired = true;
            Ok(())
        }
        .await;
        self.inner.waiting_tasks.fetch_sub(1, Ordering::Relaxed);

        if let Err(err) = task_res {
            if task_os_acquired {
                self.inner.task_os_sem.release();
            }
            drop(task_async_guard);
            if media_os_acquired {
                self.inner.media_os_sem.release();
            }
            drop(media_async_guard);
            return Err(err);
        }

        self.inner.active_tasks.fetch_add(1, Ordering::Relaxed);
        if is_media {
            self.inner.active_media.fetch_add(1, Ordering::Relaxed);
        }

        Ok(SlotGuard {
            inner: self.inner.clone(),
            is_media,
            _media_async_guard: media_async_guard,
            media_os_acquired,
            _task_async_guard: task_async_guard,
            task_os_acquired,
        })
    }
}

pub struct SlotGuard {
    inner: Arc<LimiterInner>,
    is_media: bool,
    _media_async_guard: Option<OwnedMutexGuard<()>>,
    media_os_acquired: bool,
    _task_async_guard: Option<OwnedSemaphorePermit>,
    task_os_acquired: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.inner.active_tasks.fetch_sub(1, Ordering::Relaxed);
        if self.is_media {
            self.inner.active_media.fetch_sub(1, Ordering::Relaxed);
            if let Ok(mut g) = self.inner.last_media_finished.lock() {
                *g = Some(Instant::now());
            }
        }
        if self.task_os_acquired {
            self.inner.task_os_sem.release();
        }
        if self.media_os_acquired {
            self.inner.media_os_sem.release();
        }
        // `_task_async_guard` and `_media_async_guard` release automatically afterwards.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn media_tasks_strictly_serialized_with_cooldown() {
        let limiter = ConcurrencyLimiter::new(
            2,
            Duration::from_millis(300),
            Duration::from_secs(5),
            r"Local\AgyMcpRsTest_Task_Serial",
            r"Local\AgyMcpRsTest_Media_Serial",
        )
        .unwrap();

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(std::sync::Mutex::new(Vec::<(&'static str, Instant)>::new()));

        let mut handles = Vec::new();
        for _ in 0..2 {
            let l = limiter.clone();
            let act = active.clone();
            let max_a = max_active.clone();
            let ev = events.clone();
            handles.push(tokio::spawn(async move {
                let _g = l.acquire(true).await.unwrap();
                let cur = act.fetch_add(1, Ordering::SeqCst) + 1;
                max_a.fetch_max(cur, Ordering::SeqCst);
                ev.lock().unwrap().push(("start", Instant::now()));
                tokio::time::sleep(Duration::from_millis(80)).await;
                ev.lock().unwrap().push(("end", Instant::now()));
                act.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        let evs = events.lock().unwrap();
        let starts: Vec<Instant> = evs.iter().filter(|(k, _)| *k == "start").map(|(_, t)| *t).collect();
        let ends: Vec<Instant> = evs.iter().filter(|(k, _)| *k == "end").map(|(_, t)| *t).collect();
        assert!(starts[1].duration_since(ends[0]) >= Duration::from_millis(250));
    }

    #[tokio::test]
    async fn general_tasks_allow_bounded_parallelism() {
        let limiter = ConcurrencyLimiter::new(
            2,
            Duration::ZERO,
            Duration::from_secs(5),
            r"Local\AgyMcpRsTest_Task_Par",
            r"Local\AgyMcpRsTest_Media_Par",
        )
        .unwrap();

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..3 {
            let l = limiter.clone();
            let act = active.clone();
            let max_a = max_active.clone();
            handles.push(tokio::spawn(async move {
                let _g = l.acquire(false).await.unwrap();
                let cur = act.fetch_add(1, Ordering::SeqCst) + 1;
                max_a.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(120)).await;
                act.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn queue_timeout_triggers() {
        let limiter = ConcurrencyLimiter::new(
            1,
            Duration::ZERO,
            Duration::from_millis(220),
            r"Local\AgyMcpRsTest_Task_TO",
            r"Local\AgyMcpRsTest_Media_TO",
        )
        .unwrap();

        let _held = limiter.acquire(false).await.unwrap();
        let err = limiter.acquire(false).await.err().expect("expected timeout");
        assert!(err.to_string().contains("Timed out"));
    }
}
