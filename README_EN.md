# antigravity-subagent-mcp

**[中文](./README.md) | [English](./README_EN.md)**

![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)
![Language: Rust](https://img.shields.io/badge/Rust-Single_Binary-DEA584.svg)
![Zero Runtime Deps](https://img.shields.io/badge/Runtime_Deps-Zero-10B981.svg)
![Authored by: Gemini](https://img.shields.io/badge/Authored_by-Gemini-8B5CF6.svg)

> [!WARNING]
> **100% AI-Generated Declaration**
>
> All Rust source code, architecture design, unit tests, GitHub Actions workflows, installer scripts, and documentation in this repository are **100% AI-generated**.
>
> **Author / Contributor**: **`Gemini`**.

> [!CAUTION]
> **Disclaimer & No-Maintenance Notice**
>
> This repository is shared strictly for technical research and reference **"AS IS"**, without warranty of any kind, express or implied.
>
> **The author and repository publisher assume no responsibility for ongoing maintenance** (including bug fixes, feature updates, compatibility patches, issue/PR responses, or support), and **assume no liability for any direct or indirect damages, quota consumption, data loss, failed tasks, or account restrictions** arising from using, modifying, integrating, or distributing this project. You use this software entirely at your own risk.

> [!IMPORTANT]
> **Version & Policy Validity Notice**
>
> The design, CLI flags, and compliance reasoning in this repository apply **only to the versions and Google policies verified at the time of authoring (December 2026)**:
> - Google Antigravity CLI: `v1.5.22`–`v1.6.1`
> - OpenCode: `v2.6.4`–`v2.6.6`
> - [Google Antigravity Additional Terms of Service](https://antigravity.google/terms/) and [Official FAQ](https://antigravity.google/docs/faq.md) as of December 2026
>
> Google may change its Terms of Service, usage policies, CLI flags, model names, concurrency limits, or quota rules at any time without notice. Users are responsible for reviewing the latest official terms and documentation before use. **If future changes render this invocation pattern non-compliant, stop using this project immediately.**

---

## Overview

`antigravity-subagent-mcp` is a **pure Rust single-binary, zero-runtime-dependency, compliant, on-demand (`stdio`), zero-residue** [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server.

It delegates self-contained subagent tasks to Gemini by invoking the **unmodified official Google Antigravity CLI (`agy -p`)** in headless mode, integrating cleanly with **OpenCode** and any other local `stdio` MCP harness (Claude Code, Cursor, Codex, etc.).

---

## 1. Key Features

- **Zero-dependency single binary (Rust)**: No Python, Node.js, Git, or runtime packages required. Fast cold start, tiny memory footprint, automatically compiled and published via GitHub Actions for Windows, macOS, and Linux.
- **Compliance-first architecture**: Runs only the unmodified official `agy` binary. Never reads, extracts, or forwards OAuth credentials (`oauth_creds.json`), never acts as a raw `/v1/chat/completions` proxy, and enforces anti-proxy checks in `src/policy.rs`.
- **Official model defaults & strict Carbon block**: Explicitly passes `--model gemini-helium-high` by default (matching upstream Antigravity's official `High` default for Helium; `neon`/`hydrogen` default to `medium` when effort is omitted). **Strictly blocks all Carbon models** (including `gemini-pro-orchestrator`) and non-Gemini third-party models.
- **Zero-residue cleanup with deliverable harvesting**: Isolated temp dir, `--log-file`, and `--settings` per call. Harvests real deliverable files into `output_dir`, purges conversation DB subtrees via `agy conversations clean --yes <id>`, and removes `brain/<uuid>` and temp dirs on every exit path.
- **Native Win32 kernel control (no orphans / no lock files)**: Uses `windows-sys` Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) and named kernel semaphores (standard concurrency `2`; Nano Banana / media tasks strictly serialized at `1` + `8s` cooldown + intra-turn sequential prompt guardrail). Falls back to in-process Tokio synchronization on macOS/Linux.
- **Three-tier timeouts & quota-safe errors**: Startup (`30s`), streaming idle (`180s` / `240s` media), and wall (`300s` / `420s` media). Never auto-retries `429`, quota exhaustion, or media stall errors. Parses `result.denied_actions` and `auto-denied` notices so empty responses caused by denied tool permissions surface as `PERMISSION_DENIED` instead of silent `SUCCESS`, while guiding `read_only` / `workspace_write` tasks to prefer built-in `search_web`.
- **Partial progress snapshots, output spill guard & lock-free hot upgrade**: On timeout or interruption, returns a bounded step trail and streamed partial output (`## Partial Progress Snapshot`) while still performing 100% zero-residue cleanup. Responses larger than `32 KB` (`AGY_MCP_MAX_INLINE_BYTES`) automatically spill full text to `subagent_full_response.md` and return a head/tail preview to protect caller context. Windows `install.ps1` supports lock-free rename hot-swap plus automatic `opencode reload`, and effort parsing accepts `none`/`max` aliases (`low`/`xhigh`).
- **Built-in setup & diagnostic CLI**: `--install-opencode`, `--uninstall-opencode`, `--print-config`, `--doctor`.

---

## 2. One-Click Zero-Dependency Installation

### Prerequisites

Install the official **Google Antigravity CLI (`agy`)** from [antigravity.google/download](https://antigravity.google/download/) and run `agy` interactively once to sign in.

### Windows PowerShell One-Liner (Recommended)

Downloads the prebuilt single `.exe` from GitHub Releases, verifies `SHA256SUMS.txt`, adds to user `PATH`, registers in OpenCode config, and runs `--doctor`:

```powershell
irm https://raw.githubusercontent.com/JYL32tgr/antigravity-subagent-mcp/main/install.ps1 | iex
```

Optional env vars: `$env:AGY_MCP_SKIP_OPENCODE = "1"`, `$env:AGY_MCP_OPENCODE_CONFIG = "D:\path\to\opencode.json"`, `$env:AGY_MCP_INSTALL_DIR = "D:\custom\bin"`.

### macOS / Linux One-Liner

```bash
curl -fsSL https://raw.githubusercontent.com/JYL32tgr/antigravity-subagent-mcp/main/install.sh | bash
```

Optional env vars: `AGY_MCP_SKIP_OPENCODE=1`, `AGY_MCP_OPENCODE_CONFIG=/path/to/opencode.json`, `AGY_MCP_INSTALL_DIR=/custom/bin`.

### Build from Source (Developers)

```bash
git clone https://github.com/JYL32tgr/antigravity-subagent-mcp.git
cd antigravity-subagent-mcp
cargo test --all-targets
cargo build --release
```

---

## 3. Usage

```bash
antigravity-subagent-mcp --print-config opencode
antigravity-subagent-mcp --print-config claude-code
antigravity-subagent-mcp --print-config cursor
antigravity-subagent-mcp --print-config generic
antigravity-subagent-mcp --doctor
```

### Exposed MCP Tools

1. **`delegate_to_antigravity`**: Delegates a self-contained task to `agy -p`. Supports `task`, `workspace_dir`, `output_dir`, `context_files`, `model` (default `"helium"`), `effort` (default `"high"` for Helium, `"medium"` for Neon/Hydrogen), `permission_mode` (`"read_only"` | `"workspace_write"` | `"full_auto"`), `expects_media`, `timeout_seconds` (`30..900`), `json_schema`, `system_hint`, and `raw_prompt`.
2. **`list_antigravity_models`**: Returns permitted Gemini models and effort tiers (optional `verify_live=true` cross-checks live `agy models` while filtering Carbon).
3. **`check_antigravity_status`**: Read-only check returning binary path, version, `agy usage --json` quota snapshot, and concurrency slot metrics without creating a conversation.

### Efficient Delegation & Token-Saving Tips

- **Pick the lowest sufficient `effort` tier**: `low` for simple lookups, translation, formatting, and short Q&A; `medium` for web search synthesis, summarization, routine edits, and image prompts (default for `neon`/`hydrogen`); `high` for complex coding, debugging, and multi-source analysis (default for `helium`); `xhigh` only for hard algorithmic or root-cause reasoning.
- **Pass disk files via `context_files`**: Reference exact file paths instead of pasting large file bodies into `task`; distill chat-only facts, decisions, and non-goals into `task` because the subagent has zero access to prior chat history.
- **Match `permission_mode` to the task**: Use `read_only` for pure Q&A/web research, `workspace_write` for file edits/deliverables, and `full_auto` only when shell command or test execution is genuinely required.
- **Avoid wrapper-induced false refusals**: Prompts place `task` first with neutral, zero-persona session metadata in a footer. For sensitive-domain work (security audits, legal/medical/creative text), pass `raw_prompt=true` (or set `AGY_MCP_RAW_PROMPT=1`) for verbatim passthrough with zero added text (concurrency limits and zero-residue cleanup remain active).

### Environment Variables

| Variable | Default | Description |
| --- | --- | --- |
| `AGY_BIN` | auto-detect | Override path to `agy` / `agy.exe` |
| `AGY_CLI_DATA_DIR` | `~/.gemini/antigravity-cli` | Override CLI local data directory |
| `AGY_MCP_MAX_CONCURRENCY` | `2` | Cross-process standard task concurrency (`1..3`) |
| `AGY_MCP_MEDIA_COOLDOWN_SEC` | `8` | Post-run cooldown between Nano Banana / media tasks |
| `AGY_MCP_QUEUE_TIMEOUT_SEC` | `180` | Queue wait timeout for concurrency slots |
| `AGY_MCP_MAX_INLINE_BYTES` | `32768` | Inline response cap (`4096..262144` bytes); larger outputs spill full text to a file |
| `AGY_MCP_RAW_PROMPT` | `0` | Set `1` to pass `task` verbatim to `agy -p` with zero added session/tool notes |

---

## 4. Design Principles

1. **Compliance by Construction (`src/policy.rs`)**: Wraps unmodified `agy -p` strictly as a subagent task runner—no OAuth extraction, no raw API proxying, official `gemini-helium-high` default (`medium` for Neon/Hydrogen), hard Carbon / `gemini-pro-orchestrator` / non-Gemini blocks.
2. **Minimal Native `stdio` MCP & OS Cleanup (`src/mcp.rs`, `src/concurrency.rs`)**: Lightweight Tokio JSON-RPC 2.0 server with zero HTTP/Web bloat; Windows `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` prevents orphan `agy.exe` processes even on hard host termination.
3. **Six-Step Zero-Residue Cleanup (`src/runner.rs`)**: Captures `main_conv_id` and child `subagent_ids` from NDJSON streams; terminates lingering children, runs `agy --log-file ... conversations clean --dry-run <id>`, harvests real artifacts from `brain/<uuid>` (skipping internal dirs) and ephemeral workspace into `output_dir` while rewriting response paths, runs `agy --log-file ... conversations clean --yes <id>`, deletes `brain/<uuid>` and residual `.db*`, and deletes the ephemeral temp dir.
4. **Cross-Process Throttling & Nano Banana Serialization (`src/concurrency.rs`)**: Win32 named kernel semaphores (zero lock files on disk; Tokio fallback on POSIX) cap standard concurrency at `2` and serialize media/image tasks at `1` with cooldown pacing and single-turn sequential prompt guardrails.
5. **Three-Tier Watchdog & Quota-Safe Error Handling (`src/runner.rs`)**: Startup (`30s`), idle (`180s` / `240s` media), and wall (`300s` / `420s` media) timeouts. Zero retries on `RATE_LIMITED`, `QUOTA_EXHAUSTED`, `MEDIA_SUBAGENT_STALLED`, `AUTH_REQUIRED`, or `PERMISSION_DENIED`.

See [DOCS_AND_TOS_COMPLIANCE.md](./DOCS_AND_TOS_COMPLIANCE.md) for the full compliance and Nano Banana research notes (in Chinese).

---

## Contributors

- **Gemini**

---

## License

[MIT License](./LICENSE) — Copyright (c) 2026 **Gemini**.
