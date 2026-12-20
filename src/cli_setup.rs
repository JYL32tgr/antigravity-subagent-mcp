//! One-click configuration, multi-harness snippet generation, and zero-residue diagnostics.

use crate::concurrency::IS_WINDOWS;
use crate::policy::DEFAULT_MODEL_SLUG;
use crate::runner::{find_agy_binary, run_readonly_cli_command};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

pub const SERVER_NAME: &str = "antigravity-subagent";
pub const OPENCODE_SCHEMA_URL: &str = "https://opencode.ai/config.json";

pub fn default_opencode_config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}

pub fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| SERVER_NAME.to_string())
}

pub fn build_opencode_server_entry(exe_path: Option<&str>) -> Value {
    let bin = exe_path
        .map(String::from)
        .unwrap_or_else(current_exe_string);
    json!({
        "type": "local",
        "command": [bin],
        "environment": {
            "AGY_MCP_MAX_CONCURRENCY": "2",
            "AGY_MCP_MEDIA_COOLDOWN_SEC": "8"
        },
        "timeout": {
            "startup": 20000,
            "catalog": 20000,
            "execution": 960000
        }
    })
}

fn load_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(format!("Expected JSON object in {}", path.display())),
    }
}

pub fn install_opencode_config(
    config_path: Option<&Path>,
    exe_path: Option<&str>,
) -> Result<PathBuf, String> {
    let target = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_opencode_config_path);
    let mut data = load_json_object(&target)?;

    if !data.contains_key("$schema") {
        data.insert("$schema".to_string(), json!(OPENCODE_SCHEMA_URL));
    }

    let mut mcp_obj = match data.remove("mcp") {
        None => Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(format!("Expected 'mcp' object in {}", target.display())),
    };

    let mut servers_obj = match mcp_obj.remove("servers") {
        None => Map::new(),
        Some(Value::Object(s)) => s,
        Some(_) => {
            return Err(format!(
                "Expected 'mcp.servers' object in {}",
                target.display()
            ));
        }
    };

    servers_obj.insert(SERVER_NAME.to_string(), build_opencode_server_entry(exe_path));
    mcp_obj.insert("servers".to_string(), Value::Object(servers_obj));
    data.insert("mcp".to_string(), Value::Object(mcp_obj));

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let rendered = serde_json::to_string_pretty(&Value::Object(data))
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    std::fs::write(&target, format!("{rendered}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", target.display()))?;
    Ok(target)
}

pub fn uninstall_opencode_config(config_path: Option<&Path>) -> Result<(PathBuf, bool), String> {
    let target = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_opencode_config_path);
    if !target.exists() {
        return Ok((target, false));
    }

    let mut data = load_json_object(&target)?;
    let removed = match data.get_mut("mcp").and_then(Value::as_object_mut) {
        Some(mcp_obj) => match mcp_obj.get_mut("servers").and_then(Value::as_object_mut) {
            Some(servers_obj) => servers_obj.remove(SERVER_NAME).is_some(),
            None => false,
        },
        None => false,
    };

    if removed {
        let rendered = serde_json::to_string_pretty(&Value::Object(data))
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        std::fs::write(&target, format!("{rendered}\n"))
            .map_err(|e| format!("Failed to write {}: {e}", target.display()))?;
    }

    Ok((target, removed))
}

pub fn print_harness_config(target: &str, exe_path: Option<&str>) -> Result<String, String> {
    let bin = exe_path
        .map(String::from)
        .unwrap_or_else(current_exe_string);
    match target.trim().to_lowercase().as_str() {
        "opencode" => {
            let val = json!({
                "$schema": OPENCODE_SCHEMA_URL,
                "mcp": {
                    "servers": {
                        SERVER_NAME: build_opencode_server_entry(Some(&bin))
                    }
                }
            });
            serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
        }
        "claude-code" => Ok(format!(
            "claude mcp add --transport stdio {SERVER_NAME} \
-e AGY_MCP_MAX_CONCURRENCY=2 -e AGY_MCP_MEDIA_COOLDOWN_SEC=8 \
-- \"{bin}\""
        )),
        "cursor" | "generic" => {
            let val = json!({
                "mcpServers": {
                    SERVER_NAME: {
                        "command": bin,
                        "args": [],
                        "env": {
                            "AGY_MCP_MAX_CONCURRENCY": "2",
                            "AGY_MCP_MEDIA_COOLDOWN_SEC": "8"
                        }
                    }
                }
            });
            serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
        }
        other => Err(format!(
            "Unknown harness target {other:?}. Supported: opencode, claude-code, cursor, generic."
        )),
    }
}

pub async fn run_doctor(config_path: Option<&Path>) -> i32 {
    println!("[antigravity-subagent-mcp] doctor");
    println!("- Version: {} (Rust native binary)", env!("CARGO_PKG_VERSION"));
    println!("- Executable: {}", current_exe_string());
    println!("- Default model: {DEFAULT_MODEL_SLUG}");
    println!(
        "- Cross-process concurrency: {}",
        if IS_WINDOWS {
            "Win32 Named Kernel Semaphores + Job Object"
        } else {
            "tokio in-process fallback (non-Windows)"
        }
    );

    let mut ok = true;
    match find_agy_binary() {
        Ok(bin) => {
            println!("- agy CLI binary: {}", bin.display());
            match run_readonly_cli_command(&["--version"], 10).await {
                Ok((0, out_v, _)) => println!("- agy version: {}", out_v.trim()),
                Ok((rc, out_v, err_v)) => {
                    let detail = if !err_v.trim().is_empty() {
                        err_v.trim()
                    } else {
                        out_v.trim()
                    };
                    println!("- agy version: FAILED (rc={rc}, {detail})");
                    ok = false;
                }
                Err(e) => {
                    println!("- agy version: FAILED ({e})");
                    ok = false;
                }
            }

            match run_readonly_cli_command(&["usage", "--json"], 20).await {
                Ok((0, out_u, _)) if !out_u.trim().is_empty() => {
                    println!("- agy auth/usage: OK (signed in, read-only quota check succeeded)");
                }
                Ok((rc, out_u, err_u)) => {
                    println!(
                        "- agy auth/usage: NOT READY (rc={rc}) — run `agy` interactively once to sign in."
                    );
                    let detail = if !err_u.trim().is_empty() {
                        err_u.trim()
                    } else {
                        out_u.trim()
                    };
                    if !detail.is_empty() {
                        let snippet: String = detail.chars().take(200).collect();
                        println!("  detail: {snippet}");
                    }
                    ok = false;
                }
                Err(e) => {
                    println!("- agy auth/usage: NOT READY ({e})");
                    ok = false;
                }
            }
        }
        Err(e) => {
            println!("- agy CLI binary: MISSING ({e})");
            ok = false;
        }
    }

    let target = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_opencode_config_path);
    let status = if target.exists() {
        match load_json_object(&target) {
            Ok(data) => {
                let present = data
                    .get("mcp")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("servers"))
                    .and_then(Value::as_object)
                    .map(|s| s.contains_key(SERVER_NAME))
                    .unwrap_or(false);
                if present {
                    "REGISTERED".to_string()
                } else {
                    "not registered".to_string()
                }
            }
            Err(e) => format!("INVALID JSON ({e})"),
        }
    } else {
        "not registered".to_string()
    };
    println!("- OpenCode config ({}): {status}", target.display());
    println!("\nResult: {}", if ok { "OK" } else { "ISSUES FOUND" });
    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    #[test]
    fn opencode_install_merges_and_uninstalls_cleanly() {
        let td = tempfile::tempdir().unwrap();
        let cfg = td.path().join("opencode.json");
        std::fs::write(
            &cfg,
            serde_json::to_string(&json!({
                "theme": "dark",
                "mcp": {
                    "servers": {
                        "other-server": { "type": "local", "command": ["echo", "ok"] }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let written = install_opencode_config(Some(&cfg), Some("/usr/local/bin/agy-mcp")).unwrap();
        assert_eq!(written, cfg);
        let after_install: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(after_install["theme"], "dark");
        assert!(after_install["mcp"]["servers"]["other-server"].is_object());
        assert_eq!(
            after_install["mcp"]["servers"][SERVER_NAME]["command"][0],
            "/usr/local/bin/agy-mcp"
        );

        let (_, removed) = uninstall_opencode_config(Some(&cfg)).unwrap();
        assert!(removed);
        let after_uninstall: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(after_uninstall["mcp"]["servers"]["other-server"].is_object());
        assert!(after_uninstall["mcp"]["servers"].get(SERVER_NAME).is_none());

        let (_, removed_again) = uninstall_opencode_config(Some(&cfg)).unwrap();
        assert!(!removed_again);
    }

    #[test]
    fn print_harness_config_valid() {
        for target in ["opencode", "claude-code", "cursor", "generic"] {
            let out = print_harness_config(target, Some("antigravity-subagent-mcp")).unwrap();
            assert!(out.contains(SERVER_NAME));
            if target != "claude-code" {
                let parsed: Value = serde_json::from_str(&out).unwrap();
                assert!(parsed.is_object());
            }
        }
    }

    #[test]
    fn repository_contains_no_personal_paths_or_os_username() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let win_pat = format!(r"[A-Za-z]:\\+{}\\+[^\\/<>\s\x22\x27\[\]]+", "Users");
        let mac_pat = format!(r"/{}/[^/<>\s\x22\x27\[\]]+", "Users");
        let path_re = Regex::new(&format!("(?i)(?:{win_pat})|(?:{mac_pat})")).unwrap();

        let mut os_users = Vec::new();
        if let Some(name) = dirs::home_dir().and_then(|h| h.file_name().map(|n| n.to_string_lossy().to_string())) {
            if name.len() >= 4 && !name.eq_ignore_ascii_case("runner") {
                os_users.push(name);
            }
        }
        if let Ok(u) = std::env::var("USERNAME") {
            if u.len() >= 4 && !u.eq_ignore_ascii_case("runner") && !os_users.contains(&u) {
                os_users.push(u);
            }
        }

        let mut findings = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if name == ".git" || name == "target" {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    let Ok(text) = std::fs::read_to_string(&p) else {
                        continue;
                    };
                    let rel = p.strip_prefix(&root).unwrap_or(&p).display().to_string();
                    for (idx, line) in text.lines().enumerate() {
                        if path_re.is_match(line) {
                            findings.push(format!("{rel}:{}: hardcoded user path -> {}", idx + 1, line.trim()));
                        }
                        let lower = line.to_lowercase();
                        for u in &os_users {
                            if lower.contains(&u.to_lowercase()) {
                                findings.push(format!("{rel}:{}: username leak ({u}) -> {}", idx + 1, line.trim()));
                            }
                        }
                    }
                }
            }
        }

        assert!(
            findings.is_empty(),
            "Found personal information in repository:\n{}",
            findings.join("\n")
        );
    }
}
