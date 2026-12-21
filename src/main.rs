//! Compliant, on-demand, zero-residue Rust MCP server wrapping the official Google Antigravity CLI (`agy -p`).

mod cli_setup;
mod concurrency;
mod mcp;
mod policy;
mod runner;

use std::path::PathBuf;

fn print_help() {
    println!(
        "antigravity-subagent-mcp {}\n\
Compliant, zero-residue stdio MCP server wrapping Google Antigravity CLI (`agy -p`).\n\
Run with no arguments to start the stdio MCP server.\n\n\
OPTIONS:\n\
  --stdio                             Run as a stdio MCP server (default)\n\
  --install-opencode                  Add/update this server in opencode.json (non-destructive)\n\
  --uninstall-opencode                Remove this server from opencode.json\n\
  --opencode-config <PATH>            Custom path to opencode.json\n\
  --print-config <TARGET>             Print config snippet: opencode | claude-code | cursor | generic\n\
  --doctor                            Run a zero-residue environment, auth, and config self-check\n\
  -V, --version                       Print version and exit\n\
  -h, --help                          Print help and exit",
        env!("CARGO_PKG_VERSION")
    );
}

/// Best-effort cleanup of previous Windows hot-swapped binaries (`antigravity-subagent-mcp.old*.exe`).
/// Must stay completely silent so stdio JSON-RPC output is never polluted.
fn cleanup_old_binaries() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_lowercase();
        if lower.starts_with("antigravity-subagent-mcp.old") && lower.ends_with(".exe") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[tokio::main]
async fn main() {
    cleanup_old_binaries();
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Fast path for MCP hosts invoking with no args (or --stdio): keep stdout pure JSON-RPC.
    if args.is_empty() || (args.len() == 1 && args[0] == "--stdio") {
        if let Err(e) = mcp::run_stdio_server().await {
            eprintln!("[antigravity-subagent-mcp] fatal: {e}");
            std::process::exit(1);
        }
        return;
    }

    let mut do_stdio = false;
    let mut do_version = false;
    let mut do_help = false;
    let mut do_doctor = false;
    let mut do_install = false;
    let mut do_uninstall = false;
    let mut print_config: Option<String> = None;
    let mut opencode_config: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--stdio" => do_stdio = true,
            "-V" | "--version" => do_version = true,
            "-h" | "--help" => do_help = true,
            "--doctor" => do_doctor = true,
            "--install-opencode" => do_install = true,
            "--uninstall-opencode" => do_uninstall = true,
            "--opencode-config" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --opencode-config requires a path argument.");
                    std::process::exit(2);
                }
                opencode_config = Some(PathBuf::from(&args[i]));
            }
            "--print-config" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --print-config requires a target (opencode|claude-code|cursor|generic).");
                    std::process::exit(2);
                }
                print_config = Some(args[i].clone());
            }
            other => {
                eprintln!("Error: unknown argument {other:?}. Run with --help for usage.");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if do_help {
        print_help();
        return;
    }
    if do_version {
        println!("antigravity-subagent-mcp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if do_install {
        match cli_setup::install_opencode_config(opencode_config.as_deref(), None) {
            Ok(p) => {
                println!(
                    "Installed '{}' into {}",
                    cli_setup::SERVER_NAME,
                    p.display()
                );
                return;
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
    if do_uninstall {
        match cli_setup::uninstall_opencode_config(opencode_config.as_deref()) {
            Ok((p, true)) => {
                println!(
                    "Removed '{}' from {}",
                    cli_setup::SERVER_NAME,
                    p.display()
                );
                return;
            }
            Ok((p, false)) => {
                println!(
                    "'{}' was not present in {}",
                    cli_setup::SERVER_NAME,
                    p.display()
                );
                return;
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(target) = print_config {
        match cli_setup::print_harness_config(&target, None) {
            Ok(snippet) => {
                println!("{snippet}");
                return;
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
    if do_doctor {
        let code = cli_setup::run_doctor(opencode_config.as_deref()).await;
        std::process::exit(code);
    }
    if do_stdio {
        if let Err(e) = mcp::run_stdio_server().await {
            eprintln!("[antigravity-subagent-mcp] fatal: {e}");
            std::process::exit(1);
        }
    }
}
