# antigravity-subagent-mcp

**[中文](./README.md) | [English](./README_EN.md)**

![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)
![Language: Rust](https://img.shields.io/badge/Rust-Single_Binary-DEA584.svg)
![Zero Runtime Deps](https://img.shields.io/badge/Runtime_Deps-Zero-10B981.svg)
![Authored by: Gemini](https://img.shields.io/badge/Authored_by-Gemini-8B5CF6.svg)

> [!WARNING]
> **100% AI 产物声明（100% AI-Generated Declaration）**
>
> 本仓库中的全部 Rust 源代码、架构设计、单元测试、GitHub Actions 工作流、安装脚本与文档均为 **100% 纯 AI 生成产物**。
>
> **作者（Author / Contributor）**：**`Gemini`**。

> [!CAUTION]
> **免责声明与不维护声明（Disclaimer & No Maintenance）**
>
> 本项目仅作为技术研究与分享目的，按“现状（AS IS）”公开提供，**不附带任何明示或暗示的担保**（包括但不限于适销性、特定用途适用性及非侵权性）。
>
> **作者及仓库发布者不负责任何后续维护**（包括但不限于 Bug 修复、功能迭代、兼容性适配、Issue/PR 响应或技术支持），亦**不对任何人因使用、修改、集成或分发本项目而产生的任何直接或间接损失、模型配额消耗、数据丢失、任务失败、系统异常或账号风控/限制承担任何责任**。使用者须在理解全部代码行为后自行评估风险并承担全部后果。

> [!IMPORTANT]
> **版本与政策时效性防御条款（Version & Policy Validity Notice）**
>
> 本项目的设计逻辑、CLI 调用参数与合规判断**仅针对开发及验证时点（2026 年 12 月）的特定软件版本与当时有效的官方政策**：
> - Google Antigravity CLI：`v1.5.22`–`v1.6.1`
> - OpenCode：`v2.6.4`–`v2.6.6`
> - 当时有效的《[Google Antigravity Additional Terms of Service](https://antigravity.google/terms/)》与[官方 FAQ](https://antigravity.google/docs/faq.md)
>
> Google 随时可能在不另行通知的情况下调整其服务条款（ToS）、使用政策、CLI 参数、模型名称、并发限制或配额计费规则。使用者在安装及每次使用前，有责任自行查阅并确认最新的 Google 官方条款与文档。**若未来软件版本演进或政策变更导致本项目的调用方式不再符合官方规定，请立即停止使用。**

---

## 简介

`antigravity-subagent-mcp` 是一个**纯 Rust 单文件、零运行时依赖、合规、按需启停（`stdio`）、无残留（Zero-Residue）**的 [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) Server。

它通过**未修改的官方 Google Antigravity CLI (`agy -p`)** 的 headless 模式，将自包含任务委派给 Gemini 子 Agent，适用于 **OpenCode** 以及任何支持本地 `stdio` MCP 的 harness（Claude Code、Cursor、Codex 等）。

---

## 1. 核心特性

- **真正零依赖单文件（Rust Native Binary）**：无需安装 Python、Node.js、Git 或任何第三方运行时；毫秒级冷启动、极低内存占用，编译产物由 GitHub Actions 云端自动构建并发布到 Releases。
- **架构级官方合规**：仅调用未修改的官方 `agy` 二进制文件，**绝不读取/提取/转发 `oauth_creds.json` 等 OAuth 凭证**，不做 `/v1/chat/completions` 类原始模型代理，并在 `src/policy.rs` 中内置反代理/防凭证提取护栏。
- **官方默认模型与 Carbon 封禁策略**：遵循官方默认设定，默认显式传入 `--model gemini-helium-high`（`neon` 与 `hydrogen` 未指定档位时为官方默认 `medium`）；支持按需自选 `helium` / `neon` / `hydrogen` / `orchestrator-neon` 及 `low`/`medium`/`high`/`xhigh` 档位；**硬性封禁全部 Carbon 模型**（含 `gemini-pro-orchestrator`）与非 Gemini 第三方模型。
- **无残留 + 产物交付闭环**：每次调用使用独立的临时目录、`--log-file` 与 `--settings`；结束时（含失败/超时/取消）先行回收产物文件至 `output_dir`，再调用官方 `agy conversations clean --yes <id>` 清理对话数据库子树，最后物理擦除 `brain/<uuid>` 与临时目录，不污染 Antigravity 桌面版与 CLI 历史记录。
- **原生 Win32 内核控制（无孤儿进程 / 无磁盘锁文件）**：
  - 使用 `windows-sys` 绑定 **Win32 Job Object**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），宿主异常终止时内核自动回收 `agy.exe` 子进程树；
  - 使用 **Win32 命名内核信号量**跨多个 OpenCode 窗口限流（普通并发默认 `2`；Nano Banana / 生图任务严格**串行 `1` + 默认 `8s` 冷却**，并注入单轮防并行、禁循环重试指令）。非 Windows 自动使用 Tokio 进程内同步原语。
- **三重超时与保护配额的错误分级**：启动超时（30s）、流式心跳空闲超时（普通 180s / 媒体 240s）、总墙钟超时（默认 300s / 媒体 420s）；遇到限流（429）、配额耗尽或媒体超时严格零重试；自动解析 `result.denied_actions` 与 `auto-denied` 提示，将“权限被拒导致空输出”明确报错为 `PERMISSION_DENIED`（绝不伪装成空 `SUCCESS`），并在 `read_only` / `workspace_write` 模式下引导优先使用内置 `search_web`。
- **断点快照、超长输出防爆与无锁热升级**：超时/中断时保留已执行的步骤轨迹与流式半成品输出（`## Partial Progress Snapshot`），同时仍 100% 清空 CLI 会话；超过 `32 KB`（可配 `AGY_MCP_MAX_INLINE_BYTES`）的响应自动落盘为 `subagent_full_response.md` 并仅内联首尾摘要以保护主上下文；Windows 安装脚本支持运行中重命名热替换与自动 `opencode reload`，并兼容 `none`/`max` 档位别名（映射至 `low`/`xhigh`）。
- **内置一键配置与自检 CLI**：提供 `--install-opencode`、`--uninstall-opencode`、`--print-config`、`--doctor`。

---

## 2. 一键零依赖安装

### 前置条件

仅需提前安装官方 **Google Antigravity CLI (`agy`)**（[antigravity.google/download](https://antigravity.google/download/)），并在终端**手动执行一次 `agy` 完成官方登录认证**（本 MCP 不会触碰你的登录凭证）。

### 方式一：Windows PowerShell 一键安装（推荐）

自动从 GitHub Releases 下载预编译单文件 `.exe`、校验 `SHA256SUMS.txt`、加入用户 `PATH`、无损写入 `~/.config/opencode/opencode.json` 并运行 `--doctor` 自检：

```powershell
irm https://raw.githubusercontent.com/JYL32tgr/antigravity-subagent-mcp/main/install.ps1 | iex
```

> 可选环境变量：`$env:AGY_MCP_SKIP_OPENCODE = "1"`（跳过修改 OpenCode 配置）、`$env:AGY_MCP_OPENCODE_CONFIG = "D:\path\to\opencode.json"`、`$env:AGY_MCP_INSTALL_DIR = "D:\custom\bin"`。

### 方式二：macOS / Linux 一键安装

自动识别平台（`macos-aarch64` / `macos-x86_64` / `linux-x86_64`）、下载并校验 SHA256、安装至 `~/.local/bin/antigravity-subagent-mcp` 并配置 OpenCode：

```bash
curl -fsSL https://raw.githubusercontent.com/JYL32tgr/antigravity-subagent-mcp/main/install.sh | bash
```

> 可选环境变量：`AGY_MCP_SKIP_OPENCODE=1`、`AGY_MCP_OPENCODE_CONFIG=/path/to/opencode.json`、`AGY_MCP_INSTALL_DIR=/custom/bin`。

### 方式三：手动下载 Release 单文件

前往 [Releases](https://github.com/JYL32tgr/antigravity-subagent-mcp/releases/latest) 下载对应平台文件与 `SHA256SUMS.txt`，校验后执行：

```bash
antigravity-subagent-mcp --install-opencode
antigravity-subagent-mcp --doctor
```

### 方式四：源码编译（仅开发者需要）

```bash
git clone https://github.com/JYL32tgr/antigravity-subagent-mcp.git
cd antigravity-subagent-mcp
cargo test --all-targets
cargo build --release
```

---

## 3. 使用说明

### 3.1 接入各 MCP Harness

执行安装后，可使用内置命令直接生成适配你当前可执行文件路径的配置：

```bash
antigravity-subagent-mcp --print-config opencode
antigravity-subagent-mcp --print-config claude-code
antigravity-subagent-mcp --print-config cursor
antigravity-subagent-mcp --print-config generic
```

#### OpenCode (`v2.6+`) 配置示例（`~/.config/opencode/opencode.json`）

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "antigravity-subagent": {
        "type": "local",
        "command": [
          "<path-to-antigravity-subagent-mcp>"
        ],
        "environment": {
          "AGY_MCP_MAX_CONCURRENCY": "2",
          "AGY_MCP_MEDIA_COOLDOWN_SEC": "8"
        },
        "timeout": {
          "startup": 20000,
          "catalog": 20000,
          "execution": 960000
        }
      }
    }
  }
}
```

配置完成后重启 OpenCode，或执行 `opencode mcp list`（桌面版对应 `opencode-cli mcp list`），看到 `✓ antigravity-subagent connected` 即表示成功。

### 3.2 内置命令行参数

> 无参数（或 `--stdio`）直接启动标准 `stdio` MCP Server，保证 `stdout` 为纯净 JSON-RPC 2.0。

| 参数 | 作用 |
| --- | --- |
| `--stdio` | 启动 `stdio` MCP Server（默认行为） |
| `--install-opencode` | 无损向 `opencode.json` 写入/更新 `antigravity-subagent` |
| `--uninstall-opencode` | 从 `opencode.json` 移除 `antigravity-subagent`（保留其他配置） |
| `--opencode-config <path>` | 指定自定义 `opencode.json` 路径 |
| `--print-config {opencode,claude-code,cursor,generic}` | 打印对应客户端配置片段或命令 |
| `--doctor` | 运行零残留环境、认证状态与配置自检 |
| `-V`, `--version` | 显示版本号 |
| `-h`, `--help` | 显示帮助 |

### 3.3 暴露的 MCP 工具

#### 1) `delegate_to_antigravity` — 委派自包含子 Agent 任务

| 参数 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `task` | `string` | 必填 | 自包含的任务描述 |
| `workspace_dir` | `string \| null` | `null` | 目标项目目录；省略时在独立临时目录中执行并随后销毁 |
| `output_dir` | `string \| null` | `null` | 交付产物目录（报告、代码、生成图片会保留在此处） |
| `context_files` | `string[] \| null` | `null` | 提示子 Agent 优先读取的文件路径列表 |
| `model` | `string \| null` | `"helium"` | 支持 `helium`、`neon`、`hydrogen`、`orchestrator-neon` 或非 Carbon Gemini slug；**禁止 Carbon 与非 Gemini 模型** |
| `effort` | `string \| null` | `"high"`（Helium）/ `"medium"`（Neon、Hydrogen） | 思考强度：`low`、`medium`、`high`、`xhigh`（支持 `none`/`min`→`low`、`extra`/`max`→`xhigh` 别名） |
| `permission_mode` | `"read_only" \| "workspace_write" \| "full_auto"` | `"workspace_write"` | `read_only`（沙箱禁写文件与 Shell 命令）、`workspace_write`（默认，限工作区/产物目录内编辑，未授权 Shell 命令自动拒绝）、`full_auto`（`--dangerously-skip-permissions`） |
| `expects_media` | `boolean \| null` | `null` | 是否可能调用 Nano Banana / 生图；省略时自动启发式检测 |
| `timeout_seconds` | `integer \| null` | `300`（媒体 `420`） | 墙钟总超时，范围 `30..900` |
| `json_schema` | `object \| string \| null` | `null` | 约束子 Agent 返回结构化 JSON |
| `system_hint` | `string \| null` | `null` | 可选角色或格式约束提示 |
| `raw_prompt` | `boolean \| null` | `false` | 设为 `true`（或设 `AGY_MCP_RAW_PROMPT=1`）时将 `task` 原文裸传给 `agy -p`，不附加任何会话/工具提示（仍保留并发限流与零残留清理） |

#### 2) `list_antigravity_models` — 查询允许的 Gemini 模型

- 参数：`verify_live`（默认 `false`）。设为 `true` 时会调用只读 `agy models` 在线核对并自动过滤全部 Carbon 模型。

#### 3) `check_antigravity_status` — 环境与配额检查

- 只读调用 `agy --version` 与 `agy usage --json`，返回 CLI 可用性、账户配额剩余比例及并发槽位状态，**不创建任何对话**。

#### 高效委派与省 Token 建议

- **按复杂度选择 `effort` 档位**：`low` 适合简单查证、翻译、格式化与简短问答；`medium` 适合网页检索汇总、摘要、常规修改与生图提示词（`neon`/`hydrogen` 默认）；`high` 留给复杂编码、排障与多源分析（`helium` 默认）；`xhigh` 仅用于高难度算法或根因推理。
- **磁盘文件走 `context_files`**：已有文件请传精确路径，避免把大段原文粘贴进 `task`；对话中已确认的结论与排除项则浓缩写进 `task`（子 Agent 看不到主对话历史）。
- **按需求匹配 `permission_mode`**：纯问答/联网检索用 `read_only`，读写代码或生成文件用 `workspace_write`，仅在确需执行 Shell 命令或测试时才显式传 `full_auto`。
- **避免外壳误拒**：默认模式将 `task` 原文置于首位，仅在末尾附中性、无角色伪装的会话环境说明；对于安全审计、法务/医学案例或特定创作等边缘敏感内容，可传 `raw_prompt=true`（或设 `AGY_MCP_RAW_PROMPT=1`）完全裸传 `task`。

### 3.4 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `AGY_BIN` | 自动探测 | 自定义 `agy` / `agy.exe` 路径 |
| `AGY_CLI_DATA_DIR` | `~/.gemini/antigravity-cli` | 覆盖 CLI 本地数据目录 |
| `AGY_MCP_MAX_CONCURRENCY` | `2` | 普通任务跨进程最大并发（硬限制 `1..3`） |
| `AGY_MCP_MEDIA_COOLDOWN_SEC` | `8` | 媒体/Nano Banana 串行任务间隔冷却秒数 |
| `AGY_MCP_QUEUE_TIMEOUT_SEC` | `180` | 排队等待并发槽位的超时秒数 |
| `AGY_MCP_MAX_INLINE_BYTES` | `32768` | 内联响应字节上限（`4096..262144`），超出后全文落盘并仅返回首尾摘要 |
| `AGY_MCP_RAW_PROMPT` | `0` | 设为 `1` 时全局开启纯裸传模式，不给 `agy -p` 附加任何额外会话/工具说明 |

### 3.5 常见排障

- **`AUTH_REQUIRED`**：在终端手动运行一次 `agy`，完成官方登录认证后再重试。
- **`POLICY_REJECTED`**：检查是否请求了被封禁的 Carbon / `gemini-pro-orchestrator` / 第三方模型，或 Prompt 是否误触发凭证提取/原始代理护栏。
- **`PERMISSION_DENIED`（空响应并附 `denied_actions`）**：headless 模式下 `run_command` 等需交互审批的工具会被 `agy` 自动拒绝；联网检索请在任务中说明使用内置 `search_web` 而不执行命令，若确需执行 Shell 命令请显式传入 `permission_mode="full_auto"`。
- **`MEDIA_SUBAGENT_STALLED` / `RATE_LIMITED` / `QUOTA_EXHAUSTED`**：本 MCP 故意不做自动重试以保护额度；请等待冷却/滚动窗口恢复后再手动调用。
- **修改配置后未生效**：重启 OpenCode（或其后台 MCP 服务）以加载新二进制进程。

---

## 4. 设计原理与工程架构

### 4.1 总体架构

```mermaid
flowchart LR
    H["Host Harness<br/>(OpenCode / Claude Code / Cursor)"]
    M["antigravity-subagent-mcp<br/>(Rust Single Binary, stdio MCP)"]
    P["Policy & Guardrails<br/>(src/policy.rs)"]
    C["Concurrency Limiter<br/>(src/concurrency.rs)"]
    R["Stream Runner & Cleaner<br/>(src/runner.rs)"]
    A["Official agy CLI (Unmodified)<br/>agy -p --output-format stream-json"]
    O["output_dir<br/>(Deliverables Preserved)"]

    H -- "JSON-RPC 2.0 (stdio)" --> M
    M --> P
    P --> C
    C --> R
    R -- "Win32 Job Object + NDJSON" --> A
    A -- "Artifacts / Text" --> R
    R -- "1. Harvest" --> O
    R -- "2. Clean DB + brain + temp" --> A
    R -- "Structured Result" --> H
```

### 4.2 单次调用无残留生命周期

```mermaid
sequenceDiagram
    participant H as Host Harness
    participant M as Rust MCP Server
    participant A as Official agy -p
    participant D as Local CLI Store

    H->>M: tools/call delegate_to_antigravity(task, output_dir)
    M->>M: 1. policy.rs 校验合规与模型(默认 gemini-helium-high, 禁 Carbon)
    M->>M: 2. concurrency.rs 获取跨进程命名信号量(媒体任务独占串行+冷却)
    M->>A: 3. 创建独立 temp/log/settings + Win32 Job Object 绑定子进程
    A-->>M: NDJSON init(main_conv_id) & step_update(subagent_ids)
    A-->>M: NDJSON result(response, usage, structured_output)
    Note over M,D: 退出清理闭环 (成功/失败/超时/取消均执行)
    M->>A: 4. 终止残留进程树 + agy --log-file ... conversations clean --dry-run <main_id>
    M->>D: 5. 回收 brain/<uuid> 与 temp workspace 产物至 output_dir 并重写路径
    M->>A: 6. agy --log-file ... conversations clean --yes <main_id> 删除 SQLite 对话树
    M->>D: 7. 物理删除 brain/<uuid>、残留 .db* 与本次 temp 目录
    M-->>H: 返回结果 + Deliverables + Zero-Residue Verified: True
```

### 4.3 五大核心原理

1. **架构级 ToS 合规与反代理护栏（`src/policy.rs`）**：只通过未修改的官方 `agy -p` 原生接口执行自包含子 Agent 任务；绝不读取或复用 OAuth Token，拒绝原始 `/v1/chat/completions` 代理负载；遵循官方默认档位（Helium→`High`、Neon/Hydrogen→`Medium`）并硬封禁 Carbon 与非 Gemini 模型。
2. **精简原生 `stdio` 协议与零孤儿进程（`src/mcp.rs` + `src/concurrency.rs`）**：不引入任何 HTTP/Web 框架依赖，直接基于 `tokio` 实现轻量级 MCP JSON-RPC 2.0 协议层（支持并发任务调度、`notifications/progress` 与 `notifications/cancelled`）；Windows 下通过原生 `windows-sys` Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）在宿主崩溃或硬杀时由 OS 内核自动清理 `agy.exe`。
3. **六步无残留闭环与产物先行回收（`src/runner.rs`）**：利用 Antigravity 桌面版（`~/.gemini/antigravity/`）与 CLI（`~/.gemini/antigravity-cli/`）目录天然隔离，从 NDJSON 流实时捕获主/子 UUID，在退出时严格执行“强杀进程树 → `--dry-run` 探测子树 → 先回收真实产物并重写路径 → `--yes` 删除 SQLite 对话树 → 物理擦除 `brain/<uuid>` → 删除临时日志/配置目录”。
4. **跨进程并发限制与 Nano Banana 串行防卡死（`src/concurrency.rs`）**：使用 Win32 命名内核信号量（无磁盘锁文件）在多窗口间共享限流状态，普通任务默认并发 `2`，Nano Banana (`image-generator`) 与生图/媒体任务强制独占串行 `1` + `8s` 冷却并注入单轮防并行、禁重试提示。
5. **三重超时看门狗与配额保护（`src/runner.rs`）**：启动超时（30s）、流式心跳空闲超时（普通 180s / 媒体 240s）、墙钟总超时（默认 300s / 媒体 420s）；遇到限流、配额耗尽、媒体超时、认证失败或权限拒绝严格零重试。

更多合规与 Nano Banana 调研细节请参见 [DOCS_AND_TOS_COMPLIANCE.md](./DOCS_AND_TOS_COMPLIANCE.md)。

---

## 贡献者（Contributors）

- **Gemini**

---

## License

[MIT License](./LICENSE) — Copyright (c) 2026 **Gemini**.
