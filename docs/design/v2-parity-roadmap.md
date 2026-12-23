# LiliaCode v2 对标 DeepSeek Harness (`dsh`) 与 Claude Desktop 现状审计及 M7–M10 演进路线图

> 状态：2026-12-02 全仓源码审计基线（紧随 M0–M6 v2 架构重整之后）。  
> 目标：如实记录 LiliaCode 在生产路径上的开箱可用性断路、降级占位与功能缺口，并锁定 **M7–M10** 四阶段全量补齐方案与架构决策。

---

## 1. 全仓现实审计总结

### 1.1 是否存在 Mock 数据或假响应？

- **生产路径无假数据 / 无 Mock LLM 回复**：`apps/desktop` 启动时从真实 `$LILIA_HOME/db/product.db` 与 `$LILIA_HOME/agent/sessions.sqlite3` 恢复；未注册有效 Provider 时严格 fail-loud 返回 `agent.provider_unavailable`。所有 `proj-demo`、`MockBrowserBackend`、`MockDispatcher` 与 loopback scripted server 均仅存在于 `#[cfg(test)]` 与集成测试中。
- **但存在 3 个 P0 级“开箱断路”与多处降级/未接通实现**，导致当前版本尚无法作为日常桌面工程工具完整闭环使用。

### 1.2 P0 级开箱断路（影响基础主路径）

| 断路点 | 现状与根因 | 影响 |
| --- | --- | --- |
| **1. 模型服务无法在 UI 配通** | [settings_view.rs](../../apps/desktop/src/panels/settings_view.rs) 仅提供 `"系统凭据键"` 输入框，无 API Key 密码框与钥匙串写入入口；[runtime.rs](../../crates/lilia-harness/src/runtime.rs) `save_provider_profile()` 只写 `providers.json` 而不热注册进运行中 `ModelGateway`；[provider_config.rs](../../crates/lilia-harness/src/provider_config.rs) 对无密钥 `localhost`（Ollama/LM Studio）直接跳过；且无编辑/删除/测试连接。 | 新用户无法在应用内直接配通任何模型服务。 |
| **2. 工作区工具未挂载到 Agent** | `LiliaDesktopApp::initialize` 以 `workspace_root: None` 启动 `LiliaHarnessRuntime`，而 [engine.rs](../../crates/lilia-harness/src/engine.rs) 仅在 `workspace_root.is_some()` 时注册 `workspace` / `coding` / `terminal` 工具与上下文提供者；打开或切换项目时不会更新 `LiliaAgentEngine`。 | 桌面端对话中 Agent 无法读/写/搜索项目文件、无法执行 Git 或命令。 |
| **3. 同步阻塞 UI 线程且无流式/中止** | [app.rs](../../apps/desktop/src/app.rs) `submit_prompt_text()` 与 `resolve_approval()` 直接在 UI `update()` 线程阻塞等待 `run_turn()`（最长 120s）；且底层 `Mutsuki` 的 Anthropic adapter 与 `ModelGateway::stream_async()` 均未实现真 SSE 流式。 | 发送消息或批准操作期间界面假死，无流式输出、无思考过程增量、无法中途停止。 |

### 1.3 对比 DeepSeek Harness (`dsh`) 缺口矩阵

| 能力域 | `dsh` 标准范式 | LiliaCode 当前状态 |
| --- | --- | --- |
| **Plugin & 热重载** | Cordis 时空可组合微内核，支持运行时热加载与副作用回滚 | `HostRuntime` 以 `RuntimeProfileMode::LockedBuiltin`、`allow_hot_reload: false` 启动；`switch_mode` 仅切内存配置，不走 `PreparedRuntimeReload`；模型工具 schema 在启动时全量冻结，不随 Mode 过滤。 |
| **Creator Mode** | 对话生成、编译、契约测试并动态挂载真实插件/UI | `lilia-plugin-creator` 的 `reload_user_plugin` 仅在 `PluginScopeManager` 建空 scope（generation +1）；无真实 `cargo`/脚本编译、无 `mutsuki-agent-plugin-conformance` 执行、无进程/ABI 加载。 |
| **PTC / Code Mode** | 沙箱化脚本运行时调用 `tools.<name>(...)`，真并发且受同一权限与 Hook 管控 | `lilia-plugin-ptc` 为进程内 5 操作 JSON 流水线解释器；`parallel`/`map` 默认串行、绕过 `ToolRouter`/Hooks、子写操作无法交互审批。 |
| **MCP / Skills / Hooks / Web** | 一等公民外部工具、技能包、生命周期 Hook 与联网检索 | `LiliaModeCapabilities` 中 `enable_mcp`/`enable_web_search`/`enable_subagents` 为未消费开关；无 MCP client、无 `SKILL.md` 加载器、无 Hooks 执行链、无 `web_search`/`web_fetch`。 |
| **Subagent / Memory / Automation** | 真实子代理循环、自动记忆提取注入、定时触发调度 | `subagent.rs` 仅事件投影（无派发工具）；`domain_views.rs` 仅只读列表；`bundle.memory` 与 `bundle.proactive` 为空。 |
| **Session SSOT / Fork / Rewind / Profile** | Append-only 事件重建、任意步分叉/倒带、自定义 Profile | 实际回放 `session.messages`；无 Rewind、无上下文压缩、Fork 未接桌面 UI；`profile_store.rs` 仅支持 4 个固定 Mode 名；`context_cache.rs` 为未接线代码（注：`Mutsuki` `ContextCachePolicy` 已真实传递并回收 cache token）。 |
| **OS 进程与文件沙箱** | 隔离进程树与工作区越权访问 | `lilia-plugin-terminal` 仅在入口校验 `cwd` 且超时只杀直接子 PID；无 Windows JobObject 进程树清理与 OS 级隔离。 |

### 1.4 对比 Claude Desktop 缺口矩阵

| 能力域 | Claude Desktop 核心体验 | LiliaCode 当前状态 |
| --- | --- | --- |
| **对话与 Composer** | 真流式、随时停止、编辑重发、重新生成、分叉、文件/图片附件、拖拽、贴图、`@file`、`/` 命令、Plan 确认、`AskUser` 表单 | 同步阻塞、无停止、无编辑重发/重新生成/分叉、无附件/拖拽/贴图/`@file`/`/`；`Plan`/`AskUser` 无交互表单。 |
| **项目与会话生命周期** | 重命名/删除项目与会话、首轮自动生成标题 | 仅支持创建与切换，不能重命名或删除项目/会话；任务标题固定 `"Task #N"`。 |
| **Files / Diff / Coding** | 可编辑源码 + 语法高亮、Diff hunk 级审阅/暂存/回退、LSP 诊断/跳转、多语言代码索引 | `Files` 为 64 KiB 只读纯文本预览；`Diff` 禁用 `.review_actions(false)`；无 LSP；`code_index` 仅行前缀扫描 `.rs/.md/.toml`。 |
| **Terminal & Browser** | 可交互 PTY 终端；真实可用内置网页预览与接管 | `Terminal` 仅为只读 `terminal.exec` 日志；`Browser` 在生产恒为 `UnavailableBrowserBackend`，无地址栏与渲染画布，Host Request 缺“批准”按钮。 |
| **桌面壳、CLI 与远控** | 窗口位置/尺寸记忆、命令面板、快捷键、拖拽调宽、自动关闭 Toast、CLI 打开项目与单实例、远控强鉴权与推送、系统托盘 | `main-window-state.json` 只读不写；`ActionRegistry` 未接命令面板/快捷键；无拖拽缩放手柄；Toast 需手动关闭；`main.rs` 忽略 CLI 参数与单实例；远控 `/dispatch` 仅校验 `device_id` 存在且无 SSE 推送；`apps/service` 仅为单次 CLI 工具。 |

---

## 2. 已锁定的关键架构决策

1. **流式与上游 `Mutsuki` 边界**：同步升级上游 `Mutsuki`（`OpenAiCompatibleAdapter` + `AnthropicMessagesAdapter` 真分块 SSE、`ModelGateway` 零 SQLite 开销的瞬时实时事件通道、`ModelGateway` 运行时热注册/切默认/注销、`AgentLoop` 按 Profile 下发工具列表与 `turn_id`），不在 `lilia-harness` 中编写绕过通道。
2. **多项目工作区工具绑定**：采用**任务级动态沙箱路由（`ConversationWorkspaceResolver`）**——`workspace` / `coding` / `terminal` 插件在引擎启动时统一挂载，每次工具调用与上下文采集依据 `session_id -> Task -> Project / Git Worktree`（或当前活跃项目回退）动态解析 `WorkspaceSandbox`。
3. **模型服务与凭据策略**：设置页提供密码遮罩输入框直写 OS 钥匙串（`providers.json` 零明文）、支持 `localhost`/`127.0.0.1` 无密钥本地模型、支持只读探测常见环境变量并一键导入钥匙串、保存即热注册 `ModelGateway`、提供测试连接与 Composer 内联切模型。
4. **可扩展生态与联网能力**：
   - MCP：兼容 `$LILIA_HOME/config/mcp.json` 与项目 `.lilia/mcp.json`，支持 `stdio` 与 Streamable HTTP/SSE。
   - Skills：自动发现 `$LILIA_HOME/skills/` 与工作区 `.agents/skills/` 下的 `SKILL.md`，支持 Composer `/` 触发与按需注入。
   - Web：内置安全 `web_fetch`（正文 Markdown 提取）+ 可配置 `web_search`（Tavily / Brave / Exa / SearXNG，未配置 Key 时提供免 Key 轻量兜底）。
5. **终端与沙箱模型**：**双轨分离、同面板切换**——用户侧拥有真实可输入持久 PTY 标签页（ConPTY / `portable-pty` + NanaUI `TerminalView`）；Agent 侧 `terminal.exec` 保持独立隔离运行，升级为流式输出、可中途取消及 Windows JobObject 整树清理。
6. **嵌入式浏览器**：联动上游 `NanaUI` 扩展 `WebSurface`（WebView2 / WKWebView JS/DOM 观测、click/type/scroll、前进/后退及宿主下载/上传事件），让 `lilia-plugin-browser` 原生渲染入桌面端，零外部浏览器进程依赖。
7. **PTC 与 Creator Mode**：PTC 采用嵌入式 QuickJS 沙箱执行 `tools.<name>(...)`，全部子调用走 `ToolRouter`/Hooks/审批链与并发调度；Creator Mode 基于 `Mutsuki` `PreparedRuntimeReload` + 进程隔离插件（Rust 二进制 / 脚本进程），支持真实构建、契约校验与失败自动回滚。
8. **后台拓扑与 UI 原则**：桌面端进程内直连 `lilia-harness` 并支持系统托盘保活，同时为 `apps/service` 增加 `--serve` 常驻守护模式；按 M7–M10 严格顺序全量推进，不隐藏现有工作台入口。

---

## 3. M7–M10 里程碑规划与验收矩阵

### M7：Mutsuki 真 SSE 流式 + 4 项 P0 开箱必通闭环（本轮执行）

- **M7.1 上游 Mutsuki 真流式与热网关**：
  - `mutsuki-agent-contracts`：`AgentModelGenerateRequest` 新增可选 `turn_id` 与 `tools`；`AgentModelGenerateResult`/`AgentModelStreamResult` 新增可选 `reasoning`。
  - `mutsuki-agent-adapter-api`：`ModelProtocolAdapter` 新增默认实现的 `stream_with_sink` 与 `ModelStreamSink`。
  - `mutsuki-agent-adapter-openai` & `mutsuki-agent-adapter-anthropic`：实现分块字节缓冲 SSE 解析（UTF-8 安全、连接+chunk 空闲超时分离）、支持 DeepSeek `reasoning_content` 与 Anthropic `thinking_delta`、支持增量 `tool_calls`/`tool_use` 累积与真实缓存 token 统计，并支持 `localhost` 无密钥访问。
  - `mutsuki-plugin-agent-model-gateway` & `mutsuki-plugin-agent-loop`：`ModelGateway.default_provider` 改为 `Arc<Mutex<String>>` 并增加 `set_default_provider` / `unregister`；新增瞬时实时广播通道 `subscribe_live`；`AgentLoop` 按当前 Profile 传入 `tools` 与 `turn_id` 并持久化汇总 `ReasoningDelta`。
- **M7.2 任务级动态工作区路由**：
  - `lilia-plugin-workspace` / `coding` / `terminal` 支持 `WorkspaceResolver`；`lilia-harness` 实现 `ConversationWorkspaceResolver`，桌面端启动即挂载全套工具并在打开/切换项目时即时生效。
- **M7.3 Provider 钥匙串直连、本地模型与热生效**：
  - 设置页密码遮罩输入框直写 OS 钥匙串（自动生成 `provider.<id>` 键）；新增 Ollama 本地预设；环境变量只读探测与一键导入；保存立即热更新 `ModelGateway`；支持编辑/删除/设为默认/测试连接与 Composer 内联模型切换。
- **M7.4 全异步非阻塞执行 + 实时流式 + 停止生成**：
  - `LiliaHarnessRuntime::turn_executor()` + `subscribe_session_stream()` + `interrupt_conversation()`；桌面端后台线程执行对话与审批，实时刷新流式思考与正文增量，支持随时点击「停止生成」。
- **M7.5 基础项目/会话生命周期与窗口记忆**：
  - 项目与任务重命名/删除、首轮对话自动命名任务标题、重新生成助手回复、编辑并重发用户消息、主窗口几何由 NanaUI `persist_key("main")` 持久化到 `$LILIA_HOME/view-state/local-storage.bin`（旧 `main-window-state.json` 只读，仅在新存储无记录时作为初始位置与尺寸）。

### M8：P1 效率增强、生态接入与桌面壳打磨

- **Agent 关键交互与能力**：`ask_user` 工具与桌面交互表单、`Plan Mode`（只读规划 + 确认/修改卡片）、会话分叉（`Fork` 按钮与任务分支绑定）、上下文压缩（`Compact`）、内置 `web_fetch` + 可配置 `web_search`。
- **MCP / Skills / Hooks**：`lilia-plugin-mcp`（`stdio` + Streamable HTTP/SSE + `mcp.json`）、`SKILL.md` 自动加载与 `/` 触发、生命周期 Hooks 拦截链、设置/插件页管理面板。
- **Composer 富输入**：文件/图片附件持久化与多模态输入、系统拖拽接入、剪贴板图片粘贴、`@file` 工作区模糊补全、`/` 斜杠命令面板。
- **桌面壳与远控加固**：`Ctrl+K` 命令面板与快捷键绑定（接线 `ActionRegistry`）、右侧面板拖拽缩放手柄、Toast 自动淡出、CLI 参数（`liliacode <path>`）与单实例转发、Remote `/dispatch` Bearer/HMAC 鉴权 + SSE 实时推送 + `lilia_platform::power` 防休眠联动。

### M9：交互式工程工作台（Files / Diff / Coding / Terminal / Browser）

- **Files & Diff**：`Files` 接入 NanaUI `TextArea` 语法高亮与编辑保存/新建/删除；`Diff` 启用 hunk 审阅、暂存/取消暂存/回退与提交。
- **Coding 智能**：`lilia-plugin-coding` 升级 `tree-sitter` 多语言索引（Rust/TS/JS/Python/Go/Kotlin 等）并接入标准 stdio LSP 客户端（诊断/定义/引用/悬停）。
- **双轨 Terminal & 沙箱**：用户可交互持久 PTY 标签页（ConPTY / `portable-pty` + `TerminalView`）；Agent `terminal.exec` 升级实时输出流、随时取消与 Windows JobObject 进程树清理。
- **原生 Browser**：扩展上游 `NanaUI` `WebSurface` 控制与事件协议，在 `apps/desktop` 挂载真实 `WebSurface` 画布、地址栏与导航控制，`lilia-plugin-browser` 接通真实 `BrowserBackend`，补充 HostRequest 批准/拒绝双按钮。

### M10：深度 `dsh` Harness 能力、后台自动化与数据迁移

- **Subagent 执行引擎**：基于 `Mutsuki` `DelegationBudget::intersect` / `DelegationScope::intersect` 实现独立子代理工具与并行执行器，在子代理面板可查看完整过程与中止子任务。
- **PTC QuickJS 沙箱**：将 `lilia-plugin-ptc` 升级为嵌入式 QuickJS 脚本引擎，`tools.*` 全量走 `ToolRouter`/Hooks/权限审批并支持真并发与 `ResourceRef` 溢出句柄。
- **Creator Mode 真热重载**：基于 `Mutsuki` `PreparedRuntimeReload` 与进程隔离插件，实现真实构建、运行 `mutsuki-agent-plugin-conformance`、动态挂载新工具/面板与失败回滚。
- **Memory & Automations & Service**：接入 `MemoryRouter` 自动记忆提取与回合注入；接入 `ProactiveScheduleService` 定时任务/触发器调度；实现系统托盘常驻与 `apps/service --serve` 后台守护模式；补齐显式导入旧 `db/lilia.db` 向导与 `migration_runs` 记录。
