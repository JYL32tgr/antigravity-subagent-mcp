# Google Antigravity 官方规范、ToS 合规与 Nano Banana 并发调研报告

> [!WARNING]
> **100% AI 产物与时效性声明**
>
> 本文档及配套 Rust 仓库全部由 **Gemini** 生成（100% AI 产物），按“现状（AS IS）”分享且不负责后续维护。
> 核查基准日期：**2026-12-20**，对应 Google Antigravity CLI **`v1.5.22`–`v1.6.1`**、OpenCode **`v2.6.4`–`v2.6.5`** 与当时有效的官方 ToS / 文档。若未来政策或版本变更，请以最新官方条款为准，必要时立即停止使用。

## 1. Terms of Service (ToS) 与官方 FAQ 合规边界

来源：
- `https://antigravity.google/terms/`
- `https://antigravity.google/docs/faq.md`
- `https://antigravity.google/docs/cli/headless.md`
- `https://antigravity.google/docs/models.md`
- `https://antigravity.google/docs/plans.md`

### 明确禁止的行为（高风险/违规）
1. **提取/复用 OAuth 凭证**：禁止将 Antigravity 登录生成的 OAuth Token（例如 `~/.gemini/oauth_creds.json`）提取或注入第三方软件、自定义插件或外部服务中使用。
2. **篡改运行时或作为原始模型代理（Raw Model Proxy）**：禁止修改/绕过官方 Antigravity 运行时，禁止将 Antigravity harness 改造为外部 agent loop 的原始推理代理（例如伪造 `/v1/chat/completions` 接口、注入序列化外部工具循环）。
3. **账号共享/池化/转售**：禁止多用户共享、池化、轮询或转售个人订阅配额。

### 官方明确允许的正规用法（本 MCP 采用的路径）
官方 ToS 与 FAQ 原文明确许可：
> *"Running the unmodified Antigravity harness through its supported interfaces—such as wrapping it with a third-party user interface (e.g., via agent client protocol), calling it as a tool or subagent from another harness, using the Antigravity CLI in headless mode (`agy -p`), or configuring it through supported customization and extension mechanisms...—is permitted."*

**本 Rust MCP 的合规设计：**
- 仅通过 `tokio::process::Command` 调用**未修改的官方 `agy` / `agy.exe` CLI** 的 headless 模式（`agy -p ... --output-format stream-json --disable-slash-commands`）。
- 仅在单机当前已登录桌面用户身份下运行，**绝不读取、触碰、转发或持久化任何 OAuth 凭证文件**。
- 提供**子 Agent 任务委派语义**（`delegate_to_antigravity`），并在 `src/policy.rs` 中内置反代理/防凭证提取检查（拒绝 OpenAI `messages` + `tools` 原始代理负载和涉及 `oauth_creds.json` 的指令）。

## 2. 模型与思考强度档位规范

经 `agy models`（`v1.5.22`）实测与 `models.md` 核对：

| 模型家族 | 可选档位 (`effort`) | CLI Slug | 策略状态 |
| --- | --- | --- | --- |
| **Gemini Helium** | `low`, `medium`, `high`, `xhigh` | `gemini-helium-{effort}` | **默认 `gemini-helium-high`**（与官方默认一致） |
| **Gemini Neon** | `low`, `medium`, `high`, `xhigh` | `gemini-4-neon-{effort}` | 允许（需对应套餐权限） |
| **Gemini Hydrogen** | `low`, `medium`, `high`, `xhigh` | `gemini-4-hydrogen-{effort}` | 允许 |
| **Orchestrator (Neon)** | 固定（不传 `--effort`） | `gemini-pro-orchestrator-neon` | 允许 |
| **Gemini Carbon** | `low`, `medium`, `high` | `gemini-4-carbon-*` | **严格禁止** |
| **Orchestrator (Carbon)** | 固定 | `gemini-pro-orchestrator` | **严格禁止**（planner 为 Carbon） |
| **第三方模型（Claude 等）** | — | `claude-*` 等 | **禁止**（本 MCP 专供 Gemini 子 Agent） |

> **官方默认对齐说明**：官方文档明确指出 Antigravity 上游对 **Gemini Helium** 的默认思考强度档位是 **`High`**（而 `Neon` 与 `Hydrogen` 默认档位为 `Medium`）。本 MCP 遵循官方默认设定，在调用者未显式指定模型/档位时，**显式传入 `--model gemini-helium-high`**；调用者仍可随时传入 `effort="low"` / `"medium"` / `"xhigh"` 覆盖。

## 3. Nano Banana (`image-generator`) 并发与配额调研

来源：`https://antigravity.google/docs/models.md`、Google AI Studio / Vertex AI 图像配额文档、社区（Reddit / `discuss.ai.google.dev`）反馈：

1. **内部实现**：Antigravity 内置 `image-generator` 子 Agent 调用 **Nano Banana 2** 生成 UI 稿、图标、插图、架构图等图像。
2. **配额维度**：
   - 个人套餐（Pro / Ultra）：基于算力消耗的滚动窗口（5 小时与每周额度双重限制），单次复杂生图或多轮迭代消耗远高于普通文本推理。
   - API / 开发者通道：受 RPM、RPD、IPM（Images Per Minute）及突发并发窗口限制，触发时返回 `429 RESOURCE_EXHAUSTED`。
3. **高并发挂起问题**：
   - 社区与实战反馈表明，当同一时间并发发起多次 Nano Banana 调用时，极易触发后端限流并导致 `image-generator` 子 Agent socket **长时间卡死不返回**，拖死整条任务链；自动重试循环会迅速耗尽 5 小时/每周配额。
4. **本 Rust MCP 的强制保护策略**：
   - **普通任务并发限制**：默认 `max_concurrency = 2`（可通过 `AGY_MCP_MAX_CONCURRENCY` 调整，范围 `1..3`），通过 `windows-sys` **Win32 命名内核信号量**（`Local\AntigravitySubagentMcp_TaskSlots_v1`）实现**跨 OpenCode 多窗口全局限流**且**不在磁盘留下锁文件**。
   - **媒体/Nano Banana 严格串行（`concurrency = 1`）+ 冷却间隔**：
     - 当 `expects_media=true` 或任务文本匹配图片/生图/Nano Banana 关键词时，强制获取独占命名内核信号量 `Local\AntigravitySubagentMcp_MediaSerial_v1`，并在任务结束后强制冷却（默认 `8s`，可通过 `AGY_MCP_MEDIA_COOLDOWN_SEC` 配置）。
   - **单轮内防并行指令注入**：自动向媒体任务 Prompt 注入硬约束，要求模型在调用 `image-generator` 时**严格逐个串行调用**，严禁同轮并行扇出，且失败后禁止循环重试。
   - **禁止自动重试限流/配额/媒体错误**：遇到 `429`、`RESOURCE_EXHAUSTED`、配额耗尽或媒体卡死超时，直接返回结构化错误码（`RATE_LIMITED` / `QUOTA_EXHAUSTED` / `MEDIA_SUBAGENT_STALLED`），不浪费配额。

## 4. 无残留（Zero-Residue）机制与产物交付

经实测目录隔离情况：
- Antigravity 桌面版数据位于 `~/.gemini/antigravity/`
- Antigravity CLI (`agy`) 数据位于 `~/.gemini/antigravity-cli/`
- 调用 `agy -p` **完全不会污染**桌面版的对话列表。

每次调用结束后（无论成功、失败、超时还是被取消），清理逻辑按严格顺序执行：
1. **进程树强杀 + Win32 Job Object**：子进程绑定 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，即使 MCP 进程被宿主硬杀，`agy.exe` 也不会残留在后台；超时或取消时额外执行 `taskkill /F /T /PID`。
2. **先探测子 Agent UUID 再回收产物**：执行 `agy --log-file <tmp> conversations clean --dry-run <main_id>`（注意：Go `flag` 要求 `--log-file` 位于子命令前，且 `--dry-run`/`--yes` 位于 `<main_id>` 前）获取所有衍生子 Agent UUID；扫描 `brain/<uuid>/`（排除 `.system_generated`、`scratch`、`browser_sandbox`）以及临时 `workspace/` 中的实际产物文件，安全复制到 `output_dir`（或未指定时复制到 `workspace_dir/antigravity_outputs` / 交付目录），并把回复文本中的旧临时路径重写为最终交付路径。**无产物时不创建空目录。**
3. **清理对话数据库子树**：执行 `agy --log-file <tmp> conversations clean --yes <main_id>`（Windows 下带重试，防止 SQLite WAL 句柄短暂占用），清除主对话及所有子 Agent 的 `.db` 与摘要索引。
4. **物理清理 `brain/<uuid>` 与临时目录**：逐个删除 `tracked_uuids` 对应的 `brain/<uuid>/`、`conversations/<uuid>.db*`（兜底检查）以及本次调用的临时目录（`settings.json`、`agy.log`、`clean.log`、`schema.json`、临时 `workspace/`）。
5. **不污染 `cli.log` 与 `history.jsonl`**：通过 `--log-file` 将日志定向到临时目录并随临时目录销毁；headless `-p` 本身不写入 `history.jsonl`。
