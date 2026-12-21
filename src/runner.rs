//! Headless Antigravity CLI runner with streaming watchdog, deliverable harvesting, and zero-residue cleanup.

use crate::concurrency::{ConcurrencyLimiter, KillOnCloseJob};
use crate::policy::{
    detect_media_capability, resolve_model_and_effort, validate_task_compliance, PolicyError,
    ResolvedModel,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

const INTERNAL_BRAIN_DIRS: &[&str] = &[".system_generated", "scratch", "browser_sandbox"];
const MEDIA_SUBAGENT_KEYWORDS: &[&str] = &[
    "image-generator",
    "image_generator",
    "generate_image",
    "nano-banana",
    "nano banana",
];

const DEFAULT_STARTUP_TIMEOUT_SEC: u64 = 30;
const DEFAULT_IDLE_TIMEOUT_SEC: u64 = 180;
const DEFAULT_MEDIA_IDLE_TIMEOUT_SEC: u64 = 240;
const DEFAULT_WALL_TIMEOUT_SEC: u64 = 300;
const DEFAULT_MEDIA_WALL_TIMEOUT_SEC: u64 = 420;
const MIN_WALL_TIMEOUT_SEC: u64 = 30;
const MAX_WALL_TIMEOUT_SEC: u64 = 900;
const DEFAULT_MAX_INLINE_RESPONSE_BYTES: usize = 32 * 1024;
const MIN_MAX_INLINE_RESPONSE_BYTES: usize = 4 * 1024;
const MAX_MAX_INLINE_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_PROGRESS_TRAIL_ITEMS: usize = 12;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub type ProgressCallback = Arc<dyn Fn(f64, Option<f64>, String) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    ReadOnly,
    WorkspaceWrite,
    FullAuto,
}

impl PermissionMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("workspace_write").trim().to_lowercase().as_str() {
            "" | "workspace_write" => Ok(Self::WorkspaceWrite),
            "read_only" => Ok(Self::ReadOnly),
            "full_auto" => Ok(Self::FullAuto),
            other => Err(format!(
                "Unsupported permission_mode {other:?}. Allowed: read_only, workspace_write, full_auto."
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubagentRequest {
    pub task: String,
    pub workspace_dir: Option<String>,
    pub output_dir: Option<String>,
    pub context_files: Option<Vec<String>>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    pub expects_media: Option<bool>,
    pub timeout_seconds: Option<i64>,
    pub json_schema: Option<Value>,
    pub system_hint: Option<String>,
    pub raw_prompt: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct SubagentRunResult {
    pub status: String, // SUCCESS | ERROR | TIMEOUT | CANCELED
    pub resolved_model: String,
    pub model_display_name: String,
    pub response: String,
    pub duration_seconds: f64,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub structured_output: Option<Value>,
    pub usage: Option<Value>,
    pub deliverables: Vec<String>,
    pub permission_notices: Vec<String>,
    pub media_mode_enforced: bool,
    pub media_subagent_invoked: bool,
    pub tool_calls_count: usize,
    pub subagent_calls_count: usize,
    pub progress_steps: Vec<String>,
    pub zero_residue_verified: bool,
    pub cleanup_notes: Vec<String>,
    pub attempts: u32,
}

#[derive(Default)]
struct StepTrailRecorder {
    completed: VecDeque<(String, usize)>,
    active: Option<String>,
}

impl StepTrailRecorder {
    fn set_active(&mut self, label: String) {
        self.active = Some(label);
    }

    fn record_done(&mut self, label: String) {
        if self.active.as_deref() == Some(label.as_str()) {
            self.active = None;
        }
        if let Some((last_label, count)) = self.completed.back_mut() {
            if *last_label == label {
                *count += 1;
                return;
            }
        }
        if self.completed.len() >= MAX_PROGRESS_TRAIL_ITEMS {
            self.completed.pop_front();
        }
        self.completed.push_back((label, 1));
    }

    fn finish(self) -> Vec<String> {
        let mut out: Vec<String> = self
            .completed
            .into_iter()
            .map(|(label, count)| {
                if count == 1 {
                    format!("{label} (DONE)")
                } else {
                    format!("{label} (DONE x{count})")
                }
            })
            .collect();
        if let Some(act) = self.active {
            out.push(format!("{act} (ACTIVE at stop)"));
        }
        out
    }
}

fn max_inline_response_bytes() -> usize {
    std::env::var("AGY_MCP_MAX_INLINE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(MIN_MAX_INLINE_RESPONSE_BYTES, MAX_MAX_INLINE_RESPONSE_BYTES))
        .unwrap_or(DEFAULT_MAX_INLINE_RESPONSE_BYTES)
}

fn prev_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx > s.len() {
        idx = s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx > s.len() {
        idx = s.len();
    }
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn choose_spill_dest(
    permission_mode: PermissionMode,
    workspace_dir: Option<&Path>,
    output_dir: Option<&Path>,
) -> PathBuf {
    if let Some(out) = output_dir {
        return out.to_path_buf();
    }
    if permission_mode != PermissionMode::ReadOnly {
        if let Some(ws) = workspace_dir {
            return ws.join("antigravity_outputs");
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity")
        .join("scratch")
        .join("antigravity-deliverables")
        .join(ts.to_string())
}

fn maybe_spill_large_response(
    text: &str,
    max_bytes: usize,
    dest_dir: &Path,
) -> Option<(String, String)> {
    if text.len() <= max_bytes {
        return None;
    }
    if std::fs::create_dir_all(dest_dir).is_err() {
        return None;
    }
    let target = unique_dest_path(dest_dir, "subagent_full_response.md");
    if std::fs::write(&target, text.as_bytes()).is_err() {
        return None;
    }
    let saved_path = normalize_display_path(&target);
    let head_budget = (max_bytes * 2) / 3;
    let tail_budget = max_bytes / 4;
    let head_end = prev_char_boundary(text, head_budget);
    let tail_start = next_char_boundary(text, text.len().saturating_sub(tail_budget));
    let head = text[..head_end].trim_end();
    let tail = text[tail_start..].trim_start();
    let truncated = format!(
        "{head}\n\n> **[Output Truncated — {} bytes total]** Full response saved to `{saved_path}`. Read that file directly if you need the omitted middle section.\n\n{tail}",
        text.len()
    );
    Some((truncated, saved_path))
}

#[derive(Debug)]
pub enum RunError {
    Policy(PolicyError),
    NotFound(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Policy(e) => write!(f, "{e}"),
            RunError::NotFound(m) => write!(f, "{m}"),
        }
    }
}

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
            .expect("valid uuid regex")
    })
}

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Locate the unmodified official Antigravity CLI binary (`agy` / `agy.exe`).
pub fn find_agy_binary() -> Result<PathBuf, String> {
    if let Ok(env_override) = std::env::var("AGY_BIN") {
        let trimmed = env_override.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!("AGY_BIN points to a missing file: {trimmed}"));
        }
    }

    let names: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy"]
    } else {
        &["agy"]
    };
    if let Some(found) = find_in_path(names) {
        return Ok(found);
    }

    let mut candidates = Vec::new();
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            candidates.push(PathBuf::from(local_app_data).join("agy").join("bin").join("agy.exe"));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("AppData").join("Local").join("agy").join("bin").join("agy.exe"));
        candidates.push(home.join(".local").join("bin").join("agy"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
    candidates.push(PathBuf::from("/usr/local/bin/agy"));

    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }

    Err(
        "Could not locate Antigravity CLI binary (`agy` / `agy.exe`). Install Antigravity CLI or set the AGY_BIN environment variable."
            .to_string(),
    )
}

pub fn get_agy_cli_data_dir() -> PathBuf {
    if let Ok(val) = std::env::var("AGY_CLI_DATA_DIR") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity-cli")
}

fn clear_readonly_recursive(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    clear_readonly_recursive(&entry.path());
                }
            }
        }
    }
}

fn force_remove_dir_all(path: &Path) {
    if !path.exists() {
        return;
    }
    for attempt in 0..4u64 {
        clear_readonly_recursive(path);
        let _ = std::fs::remove_dir_all(path);
        if !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250 * (attempt + 1)));
    }
}

fn unique_dest_path(dest_dir: &Path, filename: &str) -> PathBuf {
    let candidate = dest_dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(filename);
    let ext = p.extension().and_then(|s| s.to_str());
    let mut idx = 1usize;
    loop {
        let alt_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem}_{idx}.{e}"),
            _ => format!("{stem}_{idx}"),
        };
        let alt = dest_dir.join(alt_name);
        if !alt.exists() {
            return alt;
        }
        idx += 1;
    }
}

fn effective_raw_prompt(req_raw: Option<bool>) -> bool {
    if let Some(v) = req_raw {
        return v;
    }
    std::env::var("AGY_MCP_RAW_PROMPT")
        .ok()
        .map(|s| matches!(s.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn build_prompt(
    task: &str,
    is_media: bool,
    workspace_dir: Option<&Path>,
    output_dir: Option<&Path>,
    context_files: Option<&[String]>,
    permission_mode: PermissionMode,
    system_hint: Option<&str>,
    raw_prompt: bool,
) -> String {
    let core_task = task.trim();
    let mut path_lines = Vec::new();
    if let Some(ws) = workspace_dir {
        path_lines.push(format!("- Workspace directory: `{}`", ws.display()));
    }
    if let Some(out) = output_dir {
        path_lines.push(format!(
            "- Output directory for deliverables: `{}`",
            out.display()
        ));
    }
    if let Some(files) = context_files {
        if !files.is_empty() {
            let formatted = files
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", ");
            path_lines.push(format!("- Reference files: {formatted}"));
        }
    }

    if raw_prompt {
        if path_lines.is_empty() {
            return core_task.to_string();
        }
        return format!("{core_task}\n\n{}", path_lines.join("\n"));
    }

    let mut ctx_lines = Vec::new();
    if let Some(hint) = system_hint.map(str::trim).filter(|s| !s.is_empty()) {
        ctx_lines.push(format!("- Note: {hint}"));
    }
    ctx_lines.extend(path_lines);

    match permission_mode {
        PermissionMode::ReadOnly => {
            ctx_lines.push(
                "- Non-interactive read-only CLI session: file edits and shell commands (`run_command`) are disabled; use built-in read tools and `search_web` directly."
                    .to_string(),
            );
        }
        PermissionMode::WorkspaceWrite => {
            ctx_lines.push(
                "- Non-interactive CLI session: terminal approval prompts are unavailable, so prefer built-in tools (`read_file`, `write_file`, `edit_file`, `search_web`) over `run_command`; if an action is auto-denied, switch to permitted built-in tools rather than retrying it."
                    .to_string(),
            );
        }
        PermissionMode::FullAuto => {}
    }

    if is_media {
        ctx_lines.push(
            "- Media pacing note: invoke `image-generator` one request at a time sequentially without parallel calls or automatic retry loops on rate/quota/timeout errors, saving generated files to the output directory if specified."
                .to_string(),
        );
    }

    if ctx_lines.is_empty() {
        core_task.to_string()
    } else {
        format!("{core_task}\n\n---\n[Session context]\n{}", ctx_lines.join("\n"))
    }
}

fn extract_denied_actions(res_obj: &Value) -> Vec<String> {
    let Some(arr) = res_obj.get("denied_actions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let action = item.get("action").and_then(Value::as_str).unwrap_or("").trim();
        let display = item
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let label = match (action.is_empty(), display.is_empty()) {
            (false, false) if !action.eq_ignore_ascii_case(display) => {
                format!("{action} ({display})")
            }
            (false, _) => action.to_string(),
            (true, false) => display.to_string(),
            (true, true) => continue,
        };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn evaluate_terminal_outcome(
    raw_status: &str,
    exit_code: Option<i32>,
    raw_response: &str,
    has_structured_output: bool,
    raw_error: &str,
    stderr_text: &str,
    timed_out_kind: Option<&str>,
    canceled: bool,
    elapsed: f64,
    media_seen: bool,
    saw_media_tool: bool,
    denied_actions: &[String],
) -> (String, Option<String>, Option<String>) {
    if let Some(kind) = timed_out_kind {
        let code = classify_error(raw_status, raw_error, stderr_text, Some(kind), media_seen);
        let note = if saw_media_tool || media_seen {
            " Note: Nano Banana / media subagent was active and may have stalled."
        } else {
            ""
        };
        return (
            "TIMEOUT".to_string(),
            Some(code.to_string()),
            Some(format!(
                "Antigravity subagent timed out ({kind}) after {elapsed:.1}s.{note}"
            )),
        );
    }

    if canceled {
        return (
            "CANCELED".to_string(),
            Some("CANCELED".to_string()),
            Some("Invocation was canceled by caller.".to_string()),
        );
    }

    if raw_status == "SUCCESS" && exit_code.unwrap_or(0) == 0 {
        if raw_response.trim().is_empty() && !has_structured_output && !denied_actions.is_empty() {
            return (
                "ERROR".to_string(),
                Some("PERMISSION_DENIED".to_string()),
                Some(format!(
                    "Antigravity produced no output because headless mode auto-denied required tool permission(s): {}. For web lookups, ask the subagent to use built-in `search_web` without shell commands; if shell/command execution is genuinely needed, retry with `permission_mode=\"full_auto\"`.",
                    denied_actions.join(", ")
                )),
            );
        }
        return ("SUCCESS".to_string(), None, None);
    }

    let msg = if raw_error.is_empty() {
        let trimmed = stderr_text.trim();
        if trimmed.is_empty() {
            format!(
                "agy exited with returncode={exit_code:?}, status={}",
                if raw_status.is_empty() {
                    "UNKNOWN"
                } else {
                    raw_status
                }
            )
        } else {
            trimmed.to_string()
        }
    } else {
        raw_error.to_string()
    };
    let code = classify_error(raw_status, &msg, stderr_text, None, media_seen);
    ("ERROR".to_string(), Some(code.to_string()), Some(msg))
}

fn classify_error(
    status: &str,
    error_text: &str,
    stderr_text: &str,
    timed_out_kind: Option<&str>,
    media_seen: bool,
) -> &'static str {
    match timed_out_kind {
        Some("startup") => return "TIMEOUT_STARTUP",
        Some("idle") => {
            return if media_seen {
                "MEDIA_SUBAGENT_STALLED"
            } else {
                "TIMEOUT_IDLE"
            };
        }
        Some("wall") => {
            return if media_seen {
                "MEDIA_SUBAGENT_STALLED"
            } else {
                "TIMEOUT_WALL"
            };
        }
        _ => {}
    }

    let combined = format!("{error_text}\n{stderr_text}").to_lowercase();
    if combined.contains("authentication required")
        || combined.contains("not signed in")
        || combined.contains("please sign in")
        || combined.contains("login required")
    {
        "AUTH_REQUIRED"
    } else if combined.contains("resource_exhausted")
        || combined.contains("429")
        || combined.contains("rate limit")
        || combined.contains("too many requests")
    {
        "RATE_LIMITED"
    } else if combined.contains("quota")
        || combined.contains("out of credits")
        || combined.contains("spending limit")
        || combined.contains("insufficient credit")
    {
        "QUOTA_EXHAUSTED"
    } else if combined.contains("soft-denied")
        || combined.contains("permission denied")
        || combined.contains("requires approval")
    {
        "PERMISSION_DENIED"
    } else if status == "CANCELED" || status == "INTERRUPTED" {
        "CANCELED"
    } else {
        "CLI_ERROR"
    }
}

fn is_transient_pre_tool_error(
    error_code: &str,
    error_text: &str,
    saw_tool_or_subagent: bool,
    is_media: bool,
) -> bool {
    if is_media || saw_tool_or_subagent {
        return false;
    }
    if matches!(
        error_code,
        "RATE_LIMITED"
            | "QUOTA_EXHAUSTED"
            | "AUTH_REQUIRED"
            | "MEDIA_SUBAGENT_STALLED"
            | "PERMISSION_DENIED"
            | "CANCELED"
    ) {
        return false;
    }
    let lower = error_text.to_lowercase();
    [
        "connection reset",
        "broken pipe",
        "eof",
        "temporary failure",
        "service unavailable",
        "503",
        "502",
        "deadline exceeded",
        "unavailable",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

async fn terminate_subprocess_tree(child: &mut Child) {
    let pid = child.id();
    let _ = child.start_kill();

    #[cfg(windows)]
    if let Some(p) = pid {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &p.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        if let Ok(mut k) = cmd.spawn() {
            let _ = tokio::time::timeout(Duration::from_secs(5), k.wait()).await;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }

    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

fn snapshot_dir_files(root: &Path) -> HashMap<PathBuf, (u64, Option<SystemTime>)> {
    let mut snap = HashMap::new();
    if !root.exists() || !root.is_dir() {
        return snap;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                snap.insert(path, (meta.len(), meta.modified().ok()));
            }
        }
    }
    snap
}

fn harvest_files_from_dir(
    src_root: &Path,
    dest_root: &Path,
    skip_top_dirs: &[&str],
    existing_dest_names: &HashSet<String>,
) -> (Vec<String>, HashMap<String, String>) {
    let mut copied = Vec::new();
    let mut rewrites = HashMap::new();
    if !src_root.exists() || !src_root.is_dir() {
        return (copied, rewrites);
    }

    let mut files = Vec::new();
    let mut stack = vec![(src_root.to_path_buf(), true)];
    while let Some((dir, is_top)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if is_top {
                    let name = entry.file_name();
                    let name_s = name.to_string_lossy();
                    if skip_top_dirs.iter().any(|s| *s == name_s.as_ref()) {
                        continue;
                    }
                }
                stack.push((path, false));
            } else if meta.is_file() {
                files.push(path);
            }
        }
    }

    if files.is_empty() {
        return (copied, rewrites);
    }

    let _ = std::fs::create_dir_all(dest_root);
    for fpath in files {
        let fname = match fpath.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };
        if existing_dest_names.contains(fname) {
            continue;
        }
        let target = unique_dest_path(dest_root, fname);
        if std::fs::copy(&fpath, &target).is_ok() {
            let src_s = fpath.to_string_lossy().to_string();
            let dst_s = target.to_string_lossy().to_string();
            rewrites.insert(src_s.replace('\\', "/"), dst_s.replace('\\', "/"));
            rewrites.insert(src_s, dst_s.clone());
            copied.push(dst_s);
        }
    }

    (copied, rewrites)
}

fn choose_deliverable_dest(workspace_dir: Option<&Path>, output_dir: Option<&Path>) -> PathBuf {
    if let Some(out) = output_dir {
        return out.to_path_buf();
    }
    if let Some(ws) = workspace_dir {
        return ws.join("antigravity_outputs");
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity")
        .join("scratch")
        .join("antigravity-deliverables")
        .join(ts.to_string())
}

fn to_posix_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = resolved.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = s.strip_prefix("//?/") {
        s = stripped.to_string();
    }
    s
}

fn normalize_display_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy().to_string();
    if cfg!(windows) {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s
}

fn write_ephemeral_settings(
    settings_path: &Path,
    permission_mode: PermissionMode,
    workspace_dir: &Path,
    output_dir: Option<&Path>,
) -> std::io::Result<()> {
    let mut cfg = json!({
        "artifactReviewPolicy": "always-proceed",
        "notifications": false,
        "showFeedbackSurvey": false,
        "showTips": false,
        "statusLine": { "enabled": false },
        "enableTerminalSandbox": permission_mode == PermissionMode::ReadOnly,
    });

    match permission_mode {
        PermissionMode::ReadOnly => {
            cfg["toolPermission"] = json!("request-review");
            cfg["permissions"] = json!({
                "deny": ["write_file(*)", "edit_file(*)", "command(*)"]
            });
        }
        PermissionMode::WorkspaceWrite => {
            let mut allow = Vec::new();
            for target in [Some(workspace_dir), output_dir].into_iter().flatten() {
                let posix = to_posix_path(target);
                allow.push(format!("write_file({posix})"));
                allow.push(format!("edit_file({posix})"));
            }
            if !allow.is_empty() {
                cfg["permissions"] = json!({ "allow": allow });
            }
        }
        PermissionMode::FullAuto => {}
    }

    let text = serde_json::to_string_pretty(&cfg).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(settings_path, text)
}

async fn run_clean_command(
    agy_bin: &Path,
    args: &[&str],
    log_file: &Path,
    cwd: &Path,
) -> (i32, String, String) {
    let mut cmd = Command::new(agy_bin);
    // Global `--log-file` MUST appear before subcommands for Go's `flag` parser.
    cmd.arg("--log-file")
        .arg(log_file)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let Ok(child) = cmd.spawn() else {
        return (-1, String::new(), "failed to spawn agy clean".to_string());
    };

    match tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await {
        Ok(Ok(out)) => (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ),
        Ok(Err(e)) => (-1, String::new(), format!("clean wait error: {e}")),
        Err(_) => {
            // Re-kill is unavailable after wait_with_output takes ownership; timeout is rare.
            (-1, String::new(), "clean command timed out".to_string())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn cleanup_and_harvest(
    agy_bin: &Path,
    cli_data_dir: &Path,
    tracked_uuids: &mut BTreeSet<String>,
    main_conv_id: Option<&str>,
    ephemeral_dir: &Path,
    ephemeral_workspace: &Path,
    permission_mode: PermissionMode,
    workspace_dir: Option<&Path>,
    output_dir: Option<&Path>,
    response_text: &str,
    existing_deliverables: Vec<String>,
) -> (Vec<String>, String, bool, Vec<String>) {
    let mut deliverables = existing_deliverables;
    let mut seen_deliv: HashSet<String> = deliverables
        .iter()
        .map(|p| normalize_display_path(Path::new(p)))
        .collect();
    let mut existing_names: HashSet<String> = deliverables
        .iter()
        .filter_map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).map(String::from))
        .collect();
    let mut rewrites: HashMap<String, String> = HashMap::new();
    let mut notes = Vec::new();
    let mut cached_dest: Option<PathBuf> = None;

    let mut get_dest = || -> PathBuf {
        cached_dest
            .get_or_insert_with(|| choose_deliverable_dest(workspace_dir, output_dir))
            .clone()
    };

    // 1. Discover any nested subagent UUIDs via `agy --log-file ... conversations clean --dry-run <id>`
    if let Some(mid) = main_conv_id {
        let dry_log = ephemeral_dir.join("clean_dry.log");
        let (rc, dry_out, dry_err) = run_clean_command(
            agy_bin,
            &["conversations", "clean", "--dry-run", mid],
            &dry_log,
            ephemeral_dir,
        )
        .await;
        let combined = format!("{dry_out}\n{dry_err}");
        for m in uuid_re().find_iter(&combined) {
            tracked_uuids.insert(m.as_str().to_lowercase());
        }
        if rc != 0 {
            notes.push(format!("clean --dry-run returned rc={rc}"));
        }
    }

    // 2. Harvest orphan deliverables from `brain/<uuid>/` (skipping internal dirs)
    let brain_root = cli_data_dir.join("brain");
    let uuids_snapshot: Vec<String> = tracked_uuids.iter().cloned().collect();
    for uid in &uuids_snapshot {
        let bdir = brain_root.join(uid);
        if bdir.exists() {
            let dest = get_dest();
            let (copied, rw) =
                harvest_files_from_dir(&bdir, &dest, INTERNAL_BRAIN_DIRS, &existing_names);
            for p in copied {
                let norm = normalize_display_path(Path::new(&p));
                if seen_deliv.insert(norm) {
                    if let Some(name) = Path::new(&p).file_name().and_then(|n| n.to_str()) {
                        existing_names.insert(name.to_string());
                    }
                    deliverables.push(p);
                }
            }
            rewrites.extend(rw);
        }
    }

    // 3. Harvest files created inside ephemeral workspace (when caller gave no workspace_dir)
    if workspace_dir.is_none() && ephemeral_workspace.exists() {
        let dest = get_dest();
        let (copied, rw) =
            harvest_files_from_dir(ephemeral_workspace, &dest, &[], &existing_names);
        for p in copied {
            let norm = normalize_display_path(Path::new(&p));
            if seen_deliv.insert(norm) {
                if let Some(name) = Path::new(&p).file_name().and_then(|n| n.to_str()) {
                    existing_names.insert(name.to_string());
                }
                deliverables.push(p);
            }
        }
        rewrites.extend(rw);
    }

    let mut updated_response = response_text.to_string();
    for (old_p, new_p) in &rewrites {
        if updated_response.contains(old_p.as_str()) {
            updated_response = updated_response.replace(old_p.as_str(), new_p.as_str());
        }
    }

    let spill_dest = choose_spill_dest(permission_mode, workspace_dir, output_dir);
    if let Some((truncated, saved_path)) =
        maybe_spill_large_response(&updated_response, max_inline_response_bytes(), &spill_dest)
    {
        updated_response = truncated;
        let norm = normalize_display_path(Path::new(&saved_path));
        if seen_deliv.insert(norm) {
            if let Some(name) = Path::new(&saved_path).file_name().and_then(|n| n.to_str()) {
                existing_names.insert(name.to_string());
            }
            deliverables.push(saved_path);
        }
    }

    // 4. Purge conversation subtree using official `agy conversations clean --yes <id>`
    if let Some(mid) = main_conv_id {
        let clean_log = ephemeral_dir.join("clean.log");
        for attempt in 0..4u64 {
            let (rc, clean_out, clean_err) = run_clean_command(
                agy_bin,
                &["conversations", "clean", "--yes", mid],
                &clean_log,
                ephemeral_dir,
            )
            .await;
            let combined = format!("{clean_out}\n{clean_err}");
            for m in uuid_re().find_iter(&combined) {
                tracked_uuids.insert(m.as_str().to_lowercase());
            }
            let db_file = cli_data_dir.join("conversations").join(format!("{mid}.db"));
            if rc == 0 && !db_file.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(400 * (attempt + 1))).await;
        }
    }

    // 5. Purge `brain/<uuid>` dirs and verify no residual `.db*` files remain
    let mut verified = true;
    let conv_root = cli_data_dir.join("conversations");
    for uid in tracked_uuids.iter() {
        let bdir = brain_root.join(uid);
        if bdir.exists() {
            let bdir_clone = bdir.clone();
            let _ = tokio::task::spawn_blocking(move || force_remove_dir_all(&bdir_clone)).await;
        }
        if bdir.exists() {
            verified = false;
            notes.push(format!("Residual brain dir remains: {}", bdir.display()));
        }

        for suffix in [".db", ".db-wal", ".db-shm"] {
            let db_path = conv_root.join(format!("{uid}{suffix}"));
            if db_path.exists() {
                for _ in 0..3 {
                    if std::fs::remove_file(&db_path).is_ok() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                if db_path.exists() {
                    verified = false;
                    notes.push(format!("Residual conversation DB remains: {}", db_path.display()));
                }
            }
        }
    }

    // 6. Purge ephemeral temp directory
    let eph = ephemeral_dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || force_remove_dir_all(&eph)).await;
    if ephemeral_dir.exists() {
        notes.push(format!("Residual temp dir remains: {}", ephemeral_dir.display()));
    }

    (deliverables, updated_response, verified, notes)
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_attempt(
    agy_bin: &Path,
    cli_data_dir: &Path,
    prompt: &str,
    resolved_model: &ResolvedModel,
    workspace_dir: Option<&Path>,
    output_dir: Option<&Path>,
    permission_mode: PermissionMode,
    is_media: bool,
    wall_timeout_sec: u64,
    json_schema: Option<&Value>,
    progress_cb: Option<&ProgressCallback>,
    cancel_rx: &mut Option<oneshot::Receiver<()>>,
) -> (SubagentRunResult, bool) {
    let ephemeral_dir = match tempfile::Builder::new().prefix("agy_mcp_").tempdir() {
        Ok(td) => td.keep(),
        Err(e) => {
            return (
                SubagentRunResult {
                    status: "ERROR".to_string(),
                    resolved_model: resolved_model.slug.clone(),
                    model_display_name: resolved_model.display_name.clone(),
                    response: String::new(),
                    duration_seconds: 0.0,
                    error_code: Some("INTERNAL_ERROR".to_string()),
                    error_message: Some(format!("Failed to create temp directory: {e}")),
                    structured_output: None,
                    usage: None,
                    deliverables: Vec::new(),
                    permission_notices: Vec::new(),
                    media_mode_enforced: is_media,
                    media_subagent_invoked: false,
                    tool_calls_count: 0,
                    subagent_calls_count: 0,
                    progress_steps: Vec::new(),
                    zero_residue_verified: true,
                    cleanup_notes: Vec::new(),
                    attempts: 1,
                },
                false,
            );
        }
    };

    let ephemeral_workspace = ephemeral_dir.join("workspace");
    let _ = std::fs::create_dir_all(&ephemeral_workspace);
    let effective_cwd = workspace_dir.unwrap_or(&ephemeral_workspace);
    if let Some(out) = output_dir {
        let _ = std::fs::create_dir_all(out);
    }

    let settings_path = ephemeral_dir.join("settings.json");
    let _ = write_ephemeral_settings(&settings_path, permission_mode, effective_cwd, output_dir);
    let log_file = ephemeral_dir.join("agy.log");

    let mut cmd = Command::new(agy_bin);
    cmd.arg("-p")
        .arg(prompt)
        .arg("--output-format")
        .arg("stream-json")
        .arg("--disable-slash-commands")
        .arg("--model")
        .arg(&resolved_model.slug)
        .arg("--log-file")
        .arg(&log_file)
        .arg("--settings")
        .arg(&settings_path)
        .current_dir(effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match permission_mode {
        PermissionMode::ReadOnly => {
            cmd.arg("--sandbox");
        }
        PermissionMode::WorkspaceWrite => {
            cmd.args(["--mode", "auto"]);
        }
        PermissionMode::FullAuto => {
            cmd.arg("--dangerously-skip-permissions");
        }
    }

    if let Some(ws) = workspace_dir {
        cmd.arg("--add-dir").arg(normalize_display_path(ws));
    }
    if let Some(out) = output_dir {
        let same = workspace_dir
            .map(|ws| normalize_display_path(ws) == normalize_display_path(out))
            .unwrap_or(false);
        if !same {
            cmd.arg("--add-dir").arg(normalize_display_path(out));
        }
    }

    if let Some(schema) = json_schema {
        let schema_path = ephemeral_dir.join("schema.json");
        let schema_str = match schema {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
        };
        let _ = std::fs::write(&schema_path, schema_str);
        cmd.arg("--json-schema").arg(&schema_path);
    }

    apply_no_window(&mut cmd);

    let pre_out_snap = output_dir.map(snapshot_dir_files).unwrap_or_default();
    let pre_ws_snap = workspace_dir.map(snapshot_dir_files).unwrap_or_default();

    let started = Instant::now();
    let job = KillOnCloseJob::new();

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let eph = ephemeral_dir.clone();
            let _ = tokio::task::spawn_blocking(move || force_remove_dir_all(&eph)).await;
            return (
                SubagentRunResult {
                    status: "ERROR".to_string(),
                    resolved_model: resolved_model.slug.clone(),
                    model_display_name: resolved_model.display_name.clone(),
                    response: String::new(),
                    duration_seconds: started.elapsed().as_secs_f64(),
                    error_code: Some("CLI_ERROR".to_string()),
                    error_message: Some(format!("Failed to spawn agy binary: {e}")),
                    structured_output: None,
                    usage: None,
                    deliverables: Vec::new(),
                    permission_notices: Vec::new(),
                    media_mode_enforced: is_media,
                    media_subagent_invoked: false,
                    tool_calls_count: 0,
                    subagent_calls_count: 0,
                    progress_steps: Vec::new(),
                    zero_residue_verified: true,
                    cleanup_notes: Vec::new(),
                    attempts: 1,
                },
                false,
            );
        }
    };

    if let Some(pid) = child.id() {
        job.assign_pid(pid);
    }

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let stderr_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut lines = Vec::new();
        let mut notices = Vec::new();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim_end().to_string();
            if !trimmed.is_empty() {
                let lower = trimmed.to_lowercase();
                if lower.contains("soft-denied")
                    || lower.contains("auto-denied")
                    || lower.contains("no output produced")
                    || lower.contains("requires approval")
                {
                    notices.push(trimmed.clone());
                }
                lines.push(trimmed);
            }
        }
        (lines, notices)
    });

    let mut stdout_reader = BufReader::new(stdout).lines();
    let mut main_conv_id: Option<String> = None;
    let mut tracked_uuids: BTreeSet<String> = BTreeSet::new();
    let mut response_chunks: Vec<String> = Vec::new();
    let mut terminal_result: Option<Value> = None;
    let mut extra_stderr_lines: Vec<String> = Vec::new();
    let mut tool_calls_count = 0usize;
    let mut subagent_calls_count = 0usize;
    let mut step_trail = StepTrailRecorder::default();
    let mut media_seen = is_media;
    let mut saw_media_tool = false;
    let mut saw_tool_or_subagent = false;
    let mut timed_out_kind: Option<&'static str> = None;
    let mut canceled = false;

    let mut last_activity = Instant::now();
    let mut got_init = false;
    let wall_deadline = started + Duration::from_secs(wall_timeout_sec);
    let startup_deadline = started + Duration::from_secs(DEFAULT_STARTUP_TIMEOUT_SEC);

    loop {
        let now = Instant::now();
        if now >= wall_deadline {
            timed_out_kind = Some("wall");
            break;
        }
        let read_limit = if !got_init {
            wall_deadline.min(startup_deadline).saturating_duration_since(now)
        } else {
            let idle_dur = Duration::from_secs(if media_seen {
                DEFAULT_MEDIA_IDLE_TIMEOUT_SEC
            } else {
                DEFAULT_IDLE_TIMEOUT_SEC
            });
            let idle_deadline = last_activity + idle_dur;
            if now >= idle_deadline {
                timed_out_kind = Some("idle");
                break;
            }
            wall_deadline.min(idle_deadline).saturating_duration_since(now)
        };

        let next_step = if let Some(rx) = cancel_rx.as_mut() {
            tokio::select! {
                _ = rx => Err("canceled"),
                res = tokio::time::timeout(read_limit.max(Duration::from_millis(100)), stdout_reader.next_line()) => {
                    match res {
                        Ok(line_res) => Ok(line_res),
                        Err(_) => Err("timeout"),
                    }
                }
            }
        } else {
            match tokio::time::timeout(read_limit.max(Duration::from_millis(100)), stdout_reader.next_line()).await {
                Ok(line_res) => Ok(line_res),
                Err(_) => Err("timeout"),
            }
        };

        let line_opt = match next_step {
            Err("canceled") => {
                canceled = true;
                let _ = cancel_rx.take();
                break;
            }
            Err(_) => {
                let now2 = Instant::now();
                timed_out_kind = if now2 >= wall_deadline {
                    Some("wall")
                } else if !got_init {
                    Some("startup")
                } else {
                    Some("idle")
                };
                break;
            }
            Ok(Ok(opt)) => opt,
            Ok(Err(e)) => {
                extra_stderr_lines.push(format!("stdout read error: {e}"));
                break;
            }
        };

        let Some(line_str) = line_opt else {
            break;
        };

        last_activity = Instant::now();
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }

        let evt: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let snippet: String = trimmed.chars().take(300).collect();
                extra_stderr_lines.push(format!("[non-json stdout] {snippet}"));
                continue;
            }
        };

        if let Some(cid) = evt.get("conversation_id").and_then(Value::as_str) {
            if !cid.is_empty() {
                let lower = cid.to_lowercase();
                if main_conv_id.is_none() {
                    main_conv_id = Some(lower.clone());
                }
                tracked_uuids.insert(lower);
            }
        }

        match evt.get("event").and_then(Value::as_str) {
            Some("init") => {
                got_init = true;
                if let Some(cb) = progress_cb {
                    cb(5.0, Some(100.0), format!("Started Antigravity ({})", resolved_model.slug));
                }
            }
            Some("step_update") => {
                if let Some(su) = evt.get("step_update") {
                    if let Some(su_cid) = su.get("conversation_id").and_then(Value::as_str) {
                        if !su_cid.is_empty() {
                            tracked_uuids.insert(su_cid.to_lowercase());
                        }
                    }
                    let step_type = su.get("step_type").and_then(Value::as_str).unwrap_or("");
                    let state = su.get("state").and_then(Value::as_str).unwrap_or("");
                    let tool_name = su.get("tool_name").and_then(Value::as_str).unwrap_or("");

                    if step_type == "agent_response" {
                        if let Some(delta) = su.get("text_delta").and_then(Value::as_str) {
                            if !delta.is_empty() {
                                response_chunks.push(delta.to_string());
                            }
                        }
                    } else if step_type == "tool" {
                        saw_tool_or_subagent = true;
                        if state == "DONE" {
                            tool_calls_count += 1;
                        }
                        if !tool_name.is_empty() {
                            let label = format!("tool: {tool_name}");
                            if state == "DONE" {
                                step_trail.record_done(label);
                            } else if !state.is_empty() {
                                step_trail.set_active(label);
                            }
                        }
                        let lower_tn = tool_name.to_lowercase();
                        if MEDIA_SUBAGENT_KEYWORDS.iter().any(|k| lower_tn.contains(k)) {
                            media_seen = true;
                            saw_media_tool = true;
                        }
                        if let Some(cb) = progress_cb {
                            if !tool_name.is_empty() {
                                cb(50.0, Some(100.0), format!("Tool {tool_name} ({state})"));
                            }
                        }
                    }

                    if let Some(subs) = su
                        .get("subagent_info")
                        .and_then(|s| s.get("subagents"))
                        .and_then(Value::as_array)
                    {
                        if !subs.is_empty() {
                            saw_tool_or_subagent = true;
                        }
                        for sub in subs {
                            if let Some(scid) = sub.get("conversation_id").and_then(Value::as_str) {
                                if !scid.is_empty() {
                                    tracked_uuids.insert(scid.to_lowercase());
                                }
                            }
                            let stname = sub
                                .get("type_name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_lowercase();
                            let srole = sub
                                .get("role")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_lowercase();
                            if MEDIA_SUBAGENT_KEYWORDS
                                .iter()
                                .any(|k| stname.contains(k) || srole.contains(k))
                            {
                                media_seen = true;
                                saw_media_tool = true;
                            }
                            if state == "DONE" {
                                subagent_calls_count += 1;
                            }
                            if !stname.is_empty() {
                                let label = if srole.is_empty() {
                                    format!("subagent: {stname}")
                                } else {
                                    format!("subagent: {stname} ({srole})")
                                };
                                if state == "DONE" {
                                    step_trail.record_done(label);
                                } else if !state.is_empty() {
                                    step_trail.set_active(label);
                                }
                            }
                            if let Some(cb) = progress_cb {
                                if !stname.is_empty() {
                                    cb(65.0, Some(100.0), format!("Subagent {stname} ({state})"));
                                }
                            }
                        }
                    }
                }
            }
            Some("result") => {
                if let Some(res_obj) = evt.get("result") {
                    if let Some(rcid) = res_obj.get("conversation_id").and_then(Value::as_str) {
                        if !rcid.is_empty() {
                            let lower = rcid.to_lowercase();
                            if main_conv_id.is_none() {
                                main_conv_id = Some(lower.clone());
                            }
                            tracked_uuids.insert(lower);
                        }
                    }
                    terminal_result = Some(res_obj.clone());
                }
                if let Some(cb) = progress_cb {
                    cb(95.0, Some(100.0), "Finalizing and cleaning up".to_string());
                }
            }
            _ => {}
        }
    }

    let exit_code: Option<i32> = if timed_out_kind.is_some() || canceled {
        terminate_subprocess_tree(&mut child).await;
        None
    } else {
        match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => {
                terminate_subprocess_tree(&mut child).await;
                None
            }
        }
    };

    drop(job);

    let (mut stderr_lines, mut permission_notices) =
        match tokio::time::timeout(Duration::from_secs(3), stderr_handle).await {
            Ok(Ok(pair)) => pair,
            _ => (Vec::new(), Vec::new()),
        };
    stderr_lines.extend(extra_stderr_lines);
    let stderr_text = stderr_lines.join("\n");

    let elapsed = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;

    // Detect newly created or modified files inside output_dir and workspace_dir.
    let mut direct_deliverables = Vec::new();
    let mut direct_seen = HashSet::new();
    for (pre_snap, root_opt) in [(&pre_out_snap, output_dir), (&pre_ws_snap, workspace_dir)] {
        let Some(root) = root_opt else {
            continue;
        };
        let post = snapshot_dir_files(root);
        let mut keys: Vec<&PathBuf> = post.keys().collect();
        keys.sort();
        for p in keys {
            let changed = match pre_snap.get(p) {
                None => true,
                Some(old_meta) => old_meta != &post[p],
            };
            if changed {
                let norm = normalize_display_path(p);
                if direct_seen.insert(norm.clone()) {
                    direct_deliverables.push(norm);
                }
            }
        }
    }

    let mut raw_status = String::new();
    let mut raw_response = response_chunks.join("");
    let mut raw_error = String::new();
    let mut structured_output: Option<Value> = None;
    let mut usage: Option<Value> = None;

    if let Some(ref res_obj) = terminal_result {
        if let Some(s) = res_obj.get("status").and_then(Value::as_str) {
            raw_status = s.to_string();
        }
        if let Some(r) = res_obj.get("response").and_then(Value::as_str) {
            if !r.is_empty() {
                raw_response = r.to_string();
            }
        }
        if let Some(e) = res_obj.get("error").and_then(Value::as_str) {
            raw_error = e.to_string();
        }
        if let Some(so) = res_obj.get("structured_output") {
            if !so.is_null() {
                structured_output = Some(so.clone());
            }
        }
        if let Some(u) = res_obj.get("usage") {
            if u.is_object() {
                usage = Some(u.clone());
            }
        }
    }

    let denied_actions = terminal_result
        .as_ref()
        .map(extract_denied_actions)
        .unwrap_or_default();
    for action in &denied_actions {
        let entry = format!("Headless mode auto-denied action: {action}");
        if !permission_notices.iter().any(|n| n == &entry) {
            permission_notices.push(entry);
        }
    }

    let (final_status, err_code, err_msg) = evaluate_terminal_outcome(
        &raw_status,
        exit_code,
        &raw_response,
        structured_output.is_some(),
        &raw_error,
        &stderr_text,
        timed_out_kind,
        canceled,
        elapsed,
        media_seen,
        saw_media_tool,
        &denied_actions,
    );

    // Guaranteed harvest + zero-residue cleanup on EVERY exit path.
    let (final_deliv, final_resp, verified, cleanup_notes) = cleanup_and_harvest(
        agy_bin,
        cli_data_dir,
        &mut tracked_uuids,
        main_conv_id.as_deref(),
        &ephemeral_dir,
        &ephemeral_workspace,
        permission_mode,
        workspace_dir,
        output_dir,
        &raw_response,
        direct_deliverables,
    )
    .await;

    (
        SubagentRunResult {
            status: final_status,
            resolved_model: resolved_model.slug.clone(),
            model_display_name: resolved_model.display_name.clone(),
            response: final_resp,
            duration_seconds: elapsed,
            error_code: err_code,
            error_message: err_msg,
            structured_output,
            usage,
            deliverables: final_deliv,
            permission_notices,
            media_mode_enforced: is_media,
            media_subagent_invoked: saw_media_tool,
            tool_calls_count,
            subagent_calls_count,
            progress_steps: step_trail.finish(),
            zero_residue_verified: verified,
            cleanup_notes,
            attempts: 1,
        },
        saw_tool_or_subagent,
    )
}

pub async fn run_antigravity_subagent(
    req: SubagentRequest,
    limiter: &ConcurrencyLimiter,
    progress_cb: Option<ProgressCallback>,
    mut cancel_rx: Option<oneshot::Receiver<()>>,
) -> Result<SubagentRunResult, RunError> {
    validate_task_compliance(&req.task).map_err(RunError::Policy)?;
    let resolved_model =
        resolve_model_and_effort(req.model.as_deref(), req.effort.as_deref())
            .map_err(RunError::Policy)?;
    let is_media = detect_media_capability(&req.task, req.expects_media);

    let ws_path = match req.workspace_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            let abs = std::fs::canonicalize(&p).unwrap_or(p);
            if !abs.exists() {
                return Err(RunError::NotFound(format!(
                    "workspace_dir does not exist: {}",
                    abs.display()
                )));
            }
            Some(abs)
        }
        None => None,
    };

    let out_path = req
        .output_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let p = PathBuf::from(raw);
            std::fs::canonicalize(&p).unwrap_or(p)
        });

    let default_wall = if is_media {
        DEFAULT_MEDIA_WALL_TIMEOUT_SEC
    } else {
        DEFAULT_WALL_TIMEOUT_SEC
    };
    let wall_timeout = req
        .timeout_seconds
        .map(|v| (v.max(MIN_WALL_TIMEOUT_SEC as i64).min(MAX_WALL_TIMEOUT_SEC as i64)) as u64)
        .unwrap_or(default_wall);

    let agy_bin = find_agy_binary().map_err(RunError::NotFound)?;
    let cli_data_dir = get_agy_cli_data_dir();

    let prompt = build_prompt(
        &req.task,
        is_media,
        ws_path.as_deref(),
        out_path.as_deref(),
        req.context_files.as_deref(),
        req.permission_mode,
        req.system_hint.as_deref(),
        effective_raw_prompt(req.raw_prompt),
    );

    let _slot = match limiter.acquire(is_media).await {
        Ok(g) => g,
        Err(exc) => {
            return Ok(SubagentRunResult {
                status: "TIMEOUT".to_string(),
                resolved_model: resolved_model.slug,
                model_display_name: resolved_model.display_name,
                response: String::new(),
                duration_seconds: 0.0,
                error_code: Some("CONCURRENCY_QUEUE_TIMEOUT".to_string()),
                error_message: Some(exc.to_string()),
                structured_output: None,
                usage: None,
                deliverables: Vec::new(),
                permission_notices: Vec::new(),
                media_mode_enforced: is_media,
                media_subagent_invoked: false,
                tool_calls_count: 0,
                subagent_calls_count: 0,
                progress_steps: Vec::new(),
                zero_residue_verified: true,
                cleanup_notes: Vec::new(),
                attempts: 0,
            });
        }
    };

    let mut attempt = 1u32;
    loop {
        let (mut res, saw_tools) = execute_single_attempt(
            &agy_bin,
            &cli_data_dir,
            &prompt,
            &resolved_model,
            ws_path.as_deref(),
            out_path.as_deref(),
            req.permission_mode,
            is_media,
            wall_timeout,
            req.json_schema.as_ref(),
            progress_cb.as_ref(),
            &mut cancel_rx,
        )
        .await;
        res.attempts = attempt;

        let err_code = res.error_code.as_deref().unwrap_or("");
        let err_msg = res.error_message.as_deref().unwrap_or("");
        if res.status == "ERROR"
            && attempt == 1
            && is_transient_pre_tool_error(err_code, err_msg, saw_tools, is_media)
        {
            attempt += 1;
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        return Ok(res);
    }
}

/// Run a read-only `agy` subcommand (`usage`, `models`, `--version`) using an ephemeral log file.
pub async fn run_readonly_cli_command(args: &[&str], timeout_sec: u64) -> Result<(i32, String, String), String> {
    let agy_bin = find_agy_binary()?;
    let ephemeral_dir = tempfile::Builder::new()
        .prefix("agy_mcp_ro_")
        .tempdir()
        .map_err(|e| format!("Failed to create temp dir: {e}"))?
        .keep();
    let log_file = ephemeral_dir.join("ro.log");

    let mut cmd = Command::new(&agy_bin);
    cmd.arg("--log-file")
        .arg(&log_file)
        .args(args)
        .current_dir(&ephemeral_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let res = match cmd.spawn() {
        Ok(child) => match tokio::time::timeout(Duration::from_secs(timeout_sec), child.wait_with_output()).await {
            Ok(Ok(out)) => Ok((
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
            )),
            Ok(Err(e)) => Err(format!("Failed waiting for agy: {e}")),
            Err(_) => Err(format!("Command timed out after {timeout_sec}s")),
        },
        Err(e) => Err(format!("Failed to spawn agy: {e}")),
    };

    let eph = ephemeral_dir.clone();
    let _ = tokio::task::spawn_blocking(move || force_remove_dir_all(&eph)).await;
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_classification_and_retry_rules() {
        assert_eq!(
            classify_error("ERROR", "HTTP 429 RESOURCE_EXHAUSTED", "", None, false),
            "RATE_LIMITED"
        );
        assert_eq!(
            classify_error("ERROR", "authentication required", "", None, false),
            "AUTH_REQUIRED"
        );
        assert_eq!(
            classify_error("TIMEOUT", "", "", Some("idle"), true),
            "MEDIA_SUBAGENT_STALLED"
        );
        assert!(!is_transient_pre_tool_error("RATE_LIMITED", "429", false, false));
        assert!(!is_transient_pre_tool_error("CLI_ERROR", "503 service unavailable", false, true));
        assert!(!is_transient_pre_tool_error("CLI_ERROR", "503 service unavailable", true, false));
        assert!(is_transient_pre_tool_error("CLI_ERROR", "503 service unavailable", false, false));
    }

    #[test]
    fn harvest_skips_internal_brain_dirs() {
        let td = tempfile::tempdir().unwrap();
        let brain = td.path().join("brain_uid");
        std::fs::create_dir_all(brain.join(".system_generated")).unwrap();
        std::fs::write(brain.join(".system_generated").join("log.txt"), b"internal").unwrap();
        std::fs::create_dir_all(brain.join("scratch")).unwrap();
        std::fs::write(brain.join("scratch").join("tmp.txt"), b"tmp").unwrap();
        let poster = brain.join("poster.png");
        std::fs::write(&poster, b"PNGDATA").unwrap();

        let dest = td.path().join("out");
        let existing = HashSet::new();
        let (copied, rewrites) =
            harvest_files_from_dir(&brain, &dest, INTERNAL_BRAIN_DIRS, &existing);

        assert_eq!(copied.len(), 1);
        assert_eq!(Path::new(&copied[0]).file_name().unwrap(), "poster.png");
        assert_eq!(std::fs::read(&copied[0]).unwrap(), b"PNGDATA");
        assert!(!dest.join("log.txt").exists());
        assert!(!dest.join("tmp.txt").exists());
        assert!(rewrites.contains_key(&poster.to_string_lossy().to_string()));
    }

    #[test]
    fn extract_denied_actions_parses_entries() {
        let res = json!({
            "denied_actions": [
                { "action": "command", "display_name": "Bash" },
                { "action": "command", "display_name": "Bash" },
                { "action": "write_file", "display_name": "write_file" },
                { "action": "", "display_name": "CustomTool" }
            ]
        });
        assert_eq!(
            extract_denied_actions(&res),
            vec!["command (Bash)", "write_file", "CustomTool"]
        );
    }

    #[test]
    fn empty_success_with_denied_actions_becomes_permission_denied() {
        let denied = vec!["command (Bash)".to_string()];
        let (st, code, msg) = evaluate_terminal_outcome(
            "SUCCESS",
            Some(0),
            "   ",
            false,
            "",
            "jetski: no output produced",
            None,
            false,
            3.5,
            false,
            false,
            &denied,
        );
        assert_eq!(st, "ERROR");
        assert_eq!(code.as_deref(), Some("PERMISSION_DENIED"));
        let text = msg.unwrap();
        assert!(text.contains("command (Bash)"));
        assert!(text.contains("search_web"));
        assert!(text.contains("full_auto"));
    }

    #[test]
    fn non_empty_success_with_denied_actions_stays_success() {
        let denied = vec!["command (Bash)".to_string()];
        let (st, code, msg) = evaluate_terminal_outcome(
            "SUCCESS",
            Some(0),
            "Here is the answer via search_web.",
            false,
            "",
            "",
            None,
            false,
            5.0,
            false,
            false,
            &denied,
        );
        assert_eq!(st, "SUCCESS");
        assert!(code.is_none());
        assert!(msg.is_none());
    }

    #[test]
    fn read_only_and_workspace_write_prompts_guide_search_web() {
        let ro = build_prompt(
            "Check weather",
            false,
            None,
            None,
            None,
            PermissionMode::ReadOnly,
            None,
            false,
        );
        assert!(ro.starts_with("Check weather"));
        assert!(!ro.contains("You are"));
        assert!(!ro.contains("Output ONLY"));
        assert!(!ro.contains("MANDATORY"));
        assert!(ro.contains("run_command"));
        assert!(ro.contains("search_web"));

        let ww = build_prompt(
            "Check weather",
            false,
            None,
            None,
            None,
            PermissionMode::WorkspaceWrite,
            None,
            false,
        );
        assert!(ww.starts_with("Check weather"));
        assert!(ww.contains("read_file"));
        assert!(ww.contains("search_web"));
        assert!(ww.contains("run_command"));
    }

    #[test]
    fn raw_prompt_passes_task_verbatim() {
        let exact = build_prompt(
            "Exact sensitive text",
            true,
            None,
            None,
            None,
            PermissionMode::ReadOnly,
            Some("hint"),
            true,
        );
        assert_eq!(exact, "Exact sensitive text");

        let with_out = build_prompt(
            "Exact sensitive text",
            true,
            None,
            Some(Path::new("out_dir")),
            None,
            PermissionMode::WorkspaceWrite,
            Some("hint"),
            true,
        );
        assert!(with_out.starts_with("Exact sensitive text\n\n- Output directory for deliverables:"));
        assert!(!with_out.contains("[Session context]"));
    }

    #[test]
    fn write_ephemeral_settings_disables_status_line() {
        let td = tempfile::tempdir().unwrap();
        let settings_path = td.path().join("settings.json");
        write_ephemeral_settings(&settings_path, PermissionMode::ReadOnly, td.path(), None)
            .unwrap();
        let text = std::fs::read_to_string(&settings_path).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["statusLine"]["enabled"], json!(false));
        assert_eq!(parsed["enableTerminalSandbox"], json!(true));
    }

    #[test]
    fn step_trail_recorder_collapses_and_bounds() {
        let mut trail = StepTrailRecorder::default();
        for _ in 0..3 {
            trail.set_active("tool: search_web".to_string());
            trail.record_done("tool: search_web".to_string());
        }
        for i in 0..14 {
            trail.record_done(format!("tool: step_{i}"));
        }
        trail.set_active("tool: final_active".to_string());
        let out = trail.finish();
        assert_eq!(out.len(), MAX_PROGRESS_TRAIL_ITEMS + 1);
        assert_eq!(out.last().unwrap(), "tool: final_active (ACTIVE at stop)");
        assert!(out.contains(&"tool: step_13 (DONE)".to_string()));
        assert!(!out.iter().any(|s| s.contains("search_web")));

        let mut collapse = StepTrailRecorder::default();
        for _ in 0..3 {
            collapse.record_done("tool: search_web".to_string());
        }
        assert_eq!(collapse.finish(), vec!["tool: search_web (DONE x3)"]);
    }

    #[test]
    fn large_response_spills_safely_and_respects_read_only() {
        let td = tempfile::tempdir().unwrap();
        let out_dir = td.path().join("out");
        let unit = "万象天气分析结果段落，用于测试 UTF-8 多字节截断安全。\n";
        let full = unit.repeat(700);
        assert!(full.len() > 40_000);

        let max_bytes = 32 * 1024;
        let (preview, saved_path) =
            maybe_spill_large_response(&full, max_bytes, &out_dir).expect("should spill");
        assert!(preview.len() < max_bytes);
        assert!(preview.contains(&saved_path));
        assert!(preview.contains("Output Truncated"));
        assert_eq!(std::fs::read_to_string(&saved_path).unwrap(), full);

        assert!(maybe_spill_large_response("short text", max_bytes, &out_dir).is_none());

        let ws = td.path().join("readonly_ws");
        let ro_dest = choose_spill_dest(PermissionMode::ReadOnly, Some(&ws), None);
        assert!(!ro_dest.starts_with(&ws));
        let ww_dest = choose_spill_dest(PermissionMode::WorkspaceWrite, Some(&ws), None);
        assert_eq!(ww_dest, ws.join("antigravity_outputs"));
    }
}
