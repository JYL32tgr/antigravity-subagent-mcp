//! Lightweight, spec-compliant MCP stdio JSON-RPC 2.0 server (zero HTTP/Web dependencies).

use crate::concurrency::ConcurrencyLimiter;
use crate::policy::{get_allowed_models_catalog, DEFAULT_MODEL_SLUG};
use crate::runner::{
    find_agy_binary, run_antigravity_subagent, run_readonly_cli_command, PermissionMode,
    ProgressCallback, RunError, SubagentRequest, SubagentRunResult,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinSet;

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
const PREFERRED_PROTOCOL_VERSION: &str = "2025-11-25";

type StdoutWriter = Arc<Mutex<tokio::io::Stdout>>;
type ActiveMap = Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>;

async fn write_json(out: &StdoutWriter, msg: &Value) {
    let Ok(mut line) = serde_json::to_string(msg) else {
        return;
    };
    line.push('\n');
    let mut guard = out.lock().await;
    let _ = guard.write_all(line.as_bytes()).await;
    let _ = guard.flush().await;
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn negotiate_protocol(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for v in SUPPORTED_PROTOCOL_VERSIONS {
            if *v == req {
                return v;
            }
        }
    }
    PREFERRED_PROTOCOL_VERSION
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "delegate_to_antigravity",
                "description": "Delegate a self-contained task to a stateless Gemini subagent via official `agy -p` (zero chat history, zero residue; deliverables preserved; Carbon blocked). To minimize latency and thinking tokens: state exact goal, known facts, scope boundaries, and output format in `task`; pass existing files via `context_files` instead of pasting contents; match `effort` and `permission_mode` to task complexity.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task": {
                            "type": "string",
                            "description": "Self-contained brief (subagent sees NO prior chat). Include: (1) exact goal & deliverable/output format, (2) distilled facts/decisions already known & work NOT to repeat, (3) concrete scope/constraints. Reference disk files via `context_files`/`workspace_dir` rather than pasting large file bodies. For web data unless `permission_mode=\"full_auto\"`, ask for web search rather than shell/curl API calls."
                        },
                        "workspace_dir": {
                            "type": ["string", "null"],
                            "description": "Optional local project directory to work in. When omitted, an ephemeral directory is used and destroyed on exit."
                        },
                        "output_dir": {
                            "type": ["string", "null"],
                            "description": "Optional directory where deliverable files (reports, code artifacts, generated images) must be saved and preserved."
                        },
                        "context_files": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Exact file paths the subagent should read first via local I/O. Prefer passing paths here over pasting file contents into `task`."
                        },
                        "model": {
                            "type": ["string", "null"],
                            "description": "Optional Gemini model family or slug (`helium` [default], `neon`, `hydrogen`, `orchestrator-neon`, or full non-Carbon Gemini slug). Carbon models are strictly blocked."
                        },
                        "effort": {
                            "type": ["string", "null"],
                            "description": "Thinking effort (`low`, `medium`, `high`, `xhigh`; aliases: `none`/`min` -> `low`, `extra`/`max` -> `xhigh`). Choose the lowest tier that fits to save tokens/latency: `low` = simple lookup, translation, formatting, short Q&A; `medium` = web search synthesis, summarization, routine edits, image prompts (default for `neon`/`hydrogen`); `high` = complex coding, debugging, multi-source analysis (default for `helium`); `xhigh` = hard algorithmic/root-cause reasoning only."
                        },
                        "permission_mode": {
                            "type": "string",
                            "enum": ["read_only", "workspace_write", "full_auto"],
                            "default": "workspace_write",
                            "description": "`read_only` (sandboxed, file writes & shell commands denied — best for pure Q&A/web research), `workspace_write` (default; file edits allowed in workspace/output dirs, unapproved shell commands auto-denied in headless mode), or `full_auto` (`--dangerously-skip-permissions` — use ONLY when shell command/test execution is genuinely required)."
                        },
                        "expects_media": {
                            "type": ["boolean", "null"],
                            "description": "Set true if task may invoke Nano Banana (`image-generator`) or similar media generation to enforce strict serial execution (`concurrency=1`) + cooldown. Auto-detected if omitted."
                        },
                        "timeout_seconds": {
                            "type": ["integer", "null"],
                            "minimum": 30,
                            "maximum": 900,
                            "description": "Wall-clock timeout in seconds (default 300 standard / 420 media, clamped 30..900)."
                        },
                        "json_schema": {
                            "type": ["object", "string", "null"],
                            "description": "Optional JSON Schema object or string to enforce structured output."
                        },
                        "system_hint": {
                            "type": ["string", "null"],
                            "description": "Optional role or formatting hint for the subagent."
                        },
                        "raw_prompt": {
                            "type": ["boolean", "null"],
                            "description": "Optional. Set true (or env `AGY_MCP_RAW_PROMPT=1`) to pass `task` verbatim to `agy -p` with zero added session/tool context notes—recommended for sensitive-domain text (e.g. security audits, legal/medical/creative work) to avoid wrapper-induced false-positive refusals."
                        }
                    },
                    "required": ["task"]
                }
            },
            {
                "name": "list_antigravity_models",
                "description": "Diagnostic only (do NOT call routinely before delegating). List permitted non-Carbon Gemini model slugs and effort tiers.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "verify_live": {
                            "type": "boolean",
                            "default": false,
                            "description": "Cross-check against live `agy models` output while filtering Carbon."
                        }
                    }
                }
            },
            {
                "name": "check_antigravity_status",
                "description": "Diagnostic only (do NOT call routinely before delegating). Check Antigravity CLI readiness, read-only quota (`agy usage --json`), and concurrency slots.",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }
        ]
    })
}

fn format_subagent_result(res: &SubagentRunResult) -> String {
    let duration_line = if res.tool_calls_count > 0 || res.subagent_calls_count > 0 {
        if res.subagent_calls_count > 0 {
            format!(
                "**Duration**: `{:.2}s` (attempts: {}, tools: {}, subagents: {})",
                res.duration_seconds, res.attempts, res.tool_calls_count, res.subagent_calls_count
            )
        } else {
            format!(
                "**Duration**: `{:.2}s` (attempts: {}, tools: {})",
                res.duration_seconds, res.attempts, res.tool_calls_count
            )
        }
    } else {
        format!(
            "**Duration**: `{:.2}s` (attempts: {})",
            res.duration_seconds, res.attempts
        )
    };

    let mut header = vec![
        format!("**Status**: `{}`", res.status),
        format!("**Model**: `{}` ({})", res.resolved_model, res.model_display_name),
        duration_line,
        format!(
            "**Zero-Residue Verified**: `{}`",
            if res.zero_residue_verified { "True" } else { "False" }
        ),
    ];

    if res.media_mode_enforced || res.media_subagent_invoked {
        header.push(format!(
            "**Media Serialization (Nano Banana Guard)**: `enforced={}, invoked={}`",
            res.media_mode_enforced, res.media_subagent_invoked
        ));
    }

    if let Some(ref usage) = res.usage {
        if let Some(total) = usage.get("total_tokens").and_then(Value::as_u64) {
            let inp = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            let out = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            let thk = usage.get("thinking_tokens").and_then(Value::as_u64).unwrap_or(0);
            header.push(format!(
                "**Usage**: total={total}, input={inp}, output={out}, thinking={thk}"
            ));
        }
    }

    if let Some(ref code) = res.error_code {
        header.push(format!("**Error Code**: `{code}`"));
    }

    let mut parts = vec![header.join("\n")];

    if let Some(ref msg) = res.error_message {
        parts.push(format!("## Error\n{msg}"));
    }

    if !res.response.trim().is_empty() {
        let heading = if res.status == "SUCCESS" {
            "## Subagent Response"
        } else {
            "## Partial Subagent Output (Before Stop)"
        };
        parts.push(format!("{heading}\n{}", res.response.trim()));
    } else if res.status == "SUCCESS" && res.structured_output.is_none() {
        parts.push("## Subagent Response\n_(No text response returned.)_".to_string());
    }

    if res.status != "SUCCESS"
        && (res.tool_calls_count > 0
            || res.subagent_calls_count > 0
            || !res.progress_steps.is_empty()
            || !res.deliverables.is_empty())
    {
        let mut lines = vec![format!(
            "- Completed steps before stop: tools={}, subagents={}",
            res.tool_calls_count, res.subagent_calls_count
        )];
        for step in &res.progress_steps {
            lines.push(format!("  - `{step}`"));
        }
        lines.push(
            "_Stateless zero-residue cleanup completed. To continue from this checkpoint, pass harvested deliverables / `context_files` and a brief summary of completed work into a new `delegate_to_antigravity` call._"
                .to_string(),
        );
        parts.push(format!("## Partial Progress Snapshot\n{}", lines.join("\n")));
    }

    if let Some(ref so) = res.structured_output {
        let pretty = serde_json::to_string_pretty(so).unwrap_or_else(|_| so.to_string());
        parts.push(format!("## Structured Output\n```json\n{pretty}\n```"));
    }

    if !res.deliverables.is_empty() {
        let list = res
            .deliverables
            .iter()
            .map(|p| format!("- `{p}`"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("## Deliverables\n{list}"));
    }

    if !res.permission_notices.is_empty() {
        let list = res
            .permission_notices
            .iter()
            .take(10)
            .map(|n| format!("- {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("## Permission Notices\n{list}"));
    }

    if !res.cleanup_notes.is_empty() {
        let list = res
            .cleanup_notes
            .iter()
            .map(|n| format!("- {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("## Cleanup Notes\n{list}"));
    }

    parts.join("\n\n")
}

fn opt_string(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(String::from)
}

fn opt_string_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    })
}

async fn handle_delegate(
    args: &Value,
    limiter: &ConcurrencyLimiter,
    out: &StdoutWriter,
    progress_token: Option<Value>,
    cancel_rx: oneshot::Receiver<()>,
) -> String {
    let task = match opt_string(args, "task") {
        Some(t) => t,
        None => {
            return "**Status**: `ERROR`\n**Error Code**: `INVALID_ARGUMENTS`\n\n## Error\nMissing required parameter: `task`.".to_string();
        }
    };

    let permission_mode = match PermissionMode::parse(args.get("permission_mode").and_then(Value::as_str)) {
        Ok(m) => m,
        Err(msg) => {
            return format!("**Status**: `ERROR`\n**Error Code**: `INVALID_ARGUMENTS`\n\n## Error\n{msg}");
        }
    };

    let json_schema = args.get("json_schema").filter(|v| !v.is_null()).cloned();

    let req = SubagentRequest {
        task,
        workspace_dir: opt_string(args, "workspace_dir"),
        output_dir: opt_string(args, "output_dir"),
        context_files: opt_string_vec(args, "context_files"),
        model: opt_string(args, "model"),
        effort: opt_string(args, "effort"),
        permission_mode,
        expects_media: args.get("expects_media").and_then(Value::as_bool),
        timeout_seconds: args.get("timeout_seconds").and_then(Value::as_i64),
        json_schema,
        system_hint: opt_string(args, "system_hint"),
        raw_prompt: args.get("raw_prompt").and_then(Value::as_bool),
    };

    let progress_cb: Option<ProgressCallback> = progress_token.map(|tok| {
        let out_c = out.clone();
        let rt = tokio::runtime::Handle::current();
        let cb: ProgressCallback = Arc::new(move |cur, total, msg| {
            let out_inner = out_c.clone();
            let tok_c = tok.clone();
            let mut params = json!({
                "progressToken": tok_c,
                "progress": cur,
                "message": msg,
            });
            if let Some(t) = total {
                params["total"] = json!(t);
            }
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": params,
            });
            rt.spawn(async move {
                write_json(&out_inner, &notif).await;
            });
        });
        cb
    });

    match run_antigravity_subagent(req, limiter, progress_cb, Some(cancel_rx)).await {
        Ok(res) => format_subagent_result(&res),
        Err(RunError::Policy(e)) => format!("**Status**: `POLICY_REJECTED`\n\n## Error\n{e}"),
        Err(RunError::NotFound(e)) => {
            format!("**Status**: `ERROR`\n**Error Code**: `PATH_OR_BINARY_NOT_FOUND`\n\n## Error\n{e}")
        }
    }
}

async fn handle_list_models(args: &Value) -> String {
    let mut payload = get_allowed_models_catalog();
    let verify_live = args
        .get("verify_live")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if verify_live {
        match run_readonly_cli_command(&["models"], 20).await {
            Ok((0, stdout, _)) => {
                let mut live = Vec::new();
                for line in stdout.lines() {
                    let mut parts = line.split('\t');
                    if let (Some(slug), Some(label), None) = (parts.next(), parts.next(), parts.next()) {
                        let s = slug.trim();
                        let l = label.trim();
                        let sl = s.to_lowercase();
                        if sl.contains("carbon") || sl == "gemini-pro-orchestrator" {
                            continue;
                        }
                        if sl.starts_with("gemini-") {
                            live.push(format!("{s} ({l})"));
                        }
                    }
                }
                payload["live_cli_permitted_gemini_models"] = json!(live);
            }
            Ok((rc, _, stderr)) => {
                let msg = stderr.trim();
                payload["live_cli_error"] = json!(if msg.is_empty() {
                    format!("agy models exited rc={rc}")
                } else {
                    msg.to_string()
                });
            }
            Err(e) => {
                payload["live_cli_error"] = json!(e);
            }
        }
    }

    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
}

async fn handle_check_status(limiter: &ConcurrencyLimiter) -> String {
    let mut report = json!({
        "default_model": DEFAULT_MODEL_SLUG,
        "concurrency": limiter.snapshot(),
    });

    match find_agy_binary() {
        Ok(bin) => {
            report["agy_binary"] = json!(bin.to_string_lossy());
            report["agy_binary_found"] = json!(true);
        }
        Err(e) => {
            report["agy_binary_found"] = json!(false);
            report["error"] = json!(e);
            return serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string());
        }
    }

    if let Ok((0, out_v, _)) = run_readonly_cli_command(&["--version"], 10).await {
        report["agy_version"] = json!(out_v.trim());
    }

    match run_readonly_cli_command(&["usage", "--json"], 20).await {
        Ok((0, out_u, _)) if !out_u.trim().is_empty() => {
            match serde_json::from_str::<Value>(&out_u) {
                Ok(parsed) => report["usage"] = parsed,
                Err(_) => report["usage_raw"] = json!(out_u.trim()),
            }
        }
        Ok((rc, out_u, err_u)) => {
            report["usage_status"] = json!("unavailable");
            let detail = if !err_u.trim().is_empty() {
                err_u.trim().to_string()
            } else if !out_u.trim().is_empty() {
                out_u.trim().to_string()
            } else {
                format!("rc={rc}")
            };
            report["usage_error"] = json!(detail);
        }
        Err(e) => {
            report["usage_status"] = json!("unavailable");
            report["usage_error"] = json!(e);
        }
    }

    serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string())
}

pub async fn run_stdio_server() -> Result<(), String> {
    let limiter = ConcurrencyLimiter::from_env()?;
    let out: StdoutWriter = Arc::new(Mutex::new(tokio::io::stdout()));
    let active: ActiveMap = Arc::new(Mutex::new(HashMap::new()));
    let mut tasks = JoinSet::new();

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();

    while let Ok(Some(line)) = stdin_lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[antigravity-subagent-mcp] invalid JSON-RPC input: {e}");
                continue;
            }
        };

        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();

        // Notifications (no `id`)
        if id.is_none() {
            if method == "notifications/cancelled" {
                if let Some(req_id) = msg.get("params").and_then(|p| p.get("requestId")) {
                    let key = id_key(req_id);
                    if let Some(tx) = active.lock().await.remove(&key) {
                        let _ = tx.send(());
                    }
                }
            }
            continue;
        }

        let req_id = id.expect("checked Some");
        match method {
            "initialize" => {
                let requested = msg
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str);
                let negotiated = negotiate_protocol(requested);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": negotiated,
                        "capabilities": {
                            "tools": {
                                "listChanged": false
                            }
                        },
                        "serverInfo": {
                            "name": "antigravity-subagent",
                            "title": "Google Antigravity Subagent (Compliant Zero-Residue)",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "instructions": "Offload self-contained research, analysis, coding, or image-generation subagent tasks to Gemini via the official Antigravity CLI (`delegate_to_antigravity`). Every run is stateless (zero access to your chat history) and zero-residue. Pass complete context and pick the lowest sufficient `effort`. Carbon models and raw API proxying are forbidden."
                    }
                });
                write_json(&out, &resp).await;
            }
            "ping" => {
                write_json(
                    &out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
                )
                .await;
            }
            "tools/list" => {
                write_json(
                    &out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": tool_definitions() }),
                )
                .await;
            }
            "resources/list" => {
                write_json(
                    &out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "resources": [] } }),
                )
                .await;
            }
            "prompts/list" => {
                write_json(
                    &out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "prompts": [] } }),
                )
                .await;
            }
            "tools/call" => {
                let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let progress_token = params
                    .get("_meta")
                    .and_then(|m| m.get("progressToken"))
                    .cloned();

                let out_c = out.clone();
                let limiter_c = limiter.clone();
                let active_c = active.clone();
                let key = id_key(&req_id);
                let (tx, rx) = oneshot::channel();
                active.lock().await.insert(key.clone(), tx);

                tasks.spawn(async move {
                    let (text, is_error) = match name.as_str() {
                        "delegate_to_antigravity" => (
                            handle_delegate(&args, &limiter_c, &out_c, progress_token, rx).await,
                            false,
                        ),
                        "list_antigravity_models" => (handle_list_models(&args).await, false),
                        "check_antigravity_status" => (handle_check_status(&limiter_c).await, false),
                        other => (format!("Unknown tool: {other}"), true),
                    };

                    active_c.lock().await.remove(&key);

                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_error,
                        }
                    });
                    write_json(&out_c, &resp).await;
                });
            }
            _ => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32601,
                        "message": format!("Method not found: {method}")
                    }
                });
                write_json(&out, &resp).await;
            }
        }
    }

    // Cancel any in-flight tasks on stdin EOF and give them time to finish zero-residue cleanup.
    {
        let mut guard = active.lock().await;
        for (_, tx) in guard.drain() {
            let _ = tx.send(());
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(8), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_result(status: &str, response: &str, steps: Vec<String>) -> SubagentRunResult {
        SubagentRunResult {
            status: status.to_string(),
            resolved_model: "gemini-helium-low".to_string(),
            model_display_name: "Gemini Helium (Low)".to_string(),
            response: response.to_string(),
            duration_seconds: 12.34,
            error_code: (status != "SUCCESS").then(|| "TIMEOUT_WALL".to_string()),
            error_message: (status != "SUCCESS").then(|| "Timed out.".to_string()),
            structured_output: None,
            usage: None,
            deliverables: Vec::new(),
            permission_notices: Vec::new(),
            media_mode_enforced: false,
            media_subagent_invoked: false,
            tool_calls_count: steps.len(),
            subagent_calls_count: 0,
            progress_steps: steps,
            zero_residue_verified: true,
            cleanup_notes: Vec::new(),
            attempts: 1,
        }
    }

    #[test]
    fn format_result_success_and_timeout_snapshot() {
        let ok = format_subagent_result(&sample_result("SUCCESS", "Done.", vec![]));
        assert!(ok.contains("## Subagent Response\nDone."));
        assert!(!ok.contains("Partial Progress Snapshot"));
        assert!(ok.contains("**Duration**: `12.34s` (attempts: 1)"));

        let timed_out = format_subagent_result(&sample_result(
            "TIMEOUT",
            "Halfway analysis...",
            vec![
                "tool: search_web (DONE x2)".to_string(),
                "tool: read_file (ACTIVE at stop)".to_string(),
            ],
        ));
        assert!(timed_out.contains("**Duration**: `12.34s` (attempts: 1, tools: 2)"));
        assert!(timed_out.contains("## Partial Subagent Output (Before Stop)\nHalfway analysis..."));
        assert!(timed_out.contains("## Partial Progress Snapshot"));
        assert!(timed_out.contains("tool: search_web (DONE x2)"));
        assert!(timed_out.contains("tool: read_file (ACTIVE at stop)"));
    }
}
