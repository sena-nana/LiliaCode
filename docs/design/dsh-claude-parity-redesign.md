# LiliaCode × `dsh` × Claude Desktop 全链路整改与界面重设计（Wave 1–4）

> 状态：2026-12-07 全仓源码 + 离屏渲染截图深度审计基线（基于 HEAD `ae597ede`）。  
> 目标：消除对标 DeepSeek Harness (`dsh`) 与 Claude Desktop / Claude Code 剩余的 P0 断层、半接线能力与界面交互噪声，分四波次完成全量工程闭环。

---

## 1. 当前基线与核心问题总结

此前 M7–M10 与重构已补齐大量底层能力，但对标日常高频工程体验仍存在两类集中短板：

1. **桌面主路径确定性 Bug 与交互失衡**：
   - MCP 斜杠补全后空参直接提交；Markdown `:line:col` 跳转丢弃行号；Search / 未解析 Read 步骤点击「在侧栏查看」反而关闭右侧栏；实时工具卡片按 `"error"` 关键词误标红；后台任务等待审批时左侧栏仍显示普通转圈；Diff 行级动作误操作整块 Hunk；Mermaid 图表灯箱未激活 Overlay；关闭对话搜索焦错节点；移除附件未持久化 `drafts.json` 且漏清纹理槽。
   - ToastStack 位于右下角压住发送按钮；Terminal 工具栏在标准宽度右侧截断；Browser 上方常驻手动 DOM 选择器调试条；Diff 面板首屏被顶部多层栏位、5 子标签与常驻提交框吃掉 80%+ 高度；Composer 权限下拉与独立「计划」开关语义重叠且窄宽度下折行；设置页 13 项平铺且把权限规则藏在「自定义配置」最底端。
   - `PointerPhase::Up` 全窗刷盘/刷视口、UI 线程同步读图/解图/CRUD、流式 Markdown 重复全量解析。
2. **后端 Harness 与生态能力断层**：
   - Agent 只有单次无状态 `terminal.exec`，无持久 Shell/PTY、无后台进程管理、每次命令全仓内存快照；
   - `browser.act(screenshot)` 丢失截图字节、`workspace.read_file` 读图片/PDF 仅返回元数据，多模态模型无法视觉闭环；
   - 未接入 Mutsuki 现成的 `OpenAI Responses API` 与原生 Gemini 协议；
   - Prompt Cache 被 `WorkspaceContextRunner` 易变文件树击穿、记忆提取每轮同步阻塞主模型、审批恢复丢失 `Stop` Hook 反馈与压缩/重试、任务级 `mode_overrides` 死代码、MCP Elicitation / Subagent / PTC 交互审批未透传；
   - 缺少 `~/.claude/` 全局配置兼容、异步 Subagent、`http`/`prompt` Hook、Creator UI 扩展，以及 Remote 局域网 TLS/HMAC/mDNS/双向推流。

---

## 2. 已锁定的交互与架构决策

1. **顶栏与右侧工作台**：顶栏保持克制的 `代码变更 + 终端 + ... 更多` 入口，右侧栏保持单面板标题头，不增加多面板标签条；补齐面板切换保留 Files 树状态/筛选/分栏比例与 `Ctrl+1..5`、`Ctrl+P` 快速打开。
2. **Diff 面板极简 Claude Code 风格**：首屏仅保留「变更列表 + 差异审阅 + 快捷提交（默认单行，按需展开）」；分支管理 / 提交记录 / 暂存列表 / 工作树收进右上角菜单与二级视图，无变基时隐藏 `继续变基`。
3. **Composer 单一执行模式**：取消独立「计划」按钮，将「权限模式 + 计划模式」合并为单一执行模式选择器（`询问 / 自动编辑 / 计划模式 / 只读 / 自动绕过`，`Shift+Tab` 循环），窄宽度永不折行；空态欢迎页与 Composer 去重双「配置模型」入口。
4. **时间线与阻断交互对齐 Claude Code**：历史 `Thinking` 拆出为独立可折叠「思考过程 (Xs)」块；文件编辑工具卡片内联迷你 Diff；终端工具卡片内联流式输出尾部预览；末条助手回复操作常显；审批 / AskUser / PlanReview / MCP Elicitation 支持全键盘操作并去除重复拒绝按钮。
5. **设置页收敛为 7 项**：`外观与通用` / `模型服务` / `权限与安全` / `能力与扩展（MCP·技能·联网搜索）` / `记忆与定时任务` / `远程控制` / `高级与开发者（自定义配置·钩子·本地扩展·运行概览·旧数据导入）`；模型服务收敛为两步简洁表单（高级选项默认折叠）。
6. **Agent 终端与多模态**：Agent 终端走「后台进程起停与日志 + 可复用持久 Shell/PTY 会话」双层补齐，并用轻量增量/Git 变更取代全仓快照；协议侧优先接入 `OpenAI Responses API` + 原生 Gemini + Agent 视觉工具直传（不做非官方订阅 OAuth）。
7. **深度生态与 Remote 协同（方案 A）**：兼容 `~/.claude/`、异步 Subagent、`http`/`prompt` Hook、Creator 支持自定义斜杠命令与轻量结果卡片/面板；**保留桌面进程内直连**，为 Remote Bridge 补齐自签/指纹固定 TLS + 默认 HMAC + mDNS + 桌面发起回合双向 SSE 推流，并与 `lilia-service --serve` 通过 SQLite 冲突自动重载协同。

---

## 3. 四波次演进规划与验收标准

### Wave 1：P0 Bug 清零 + 界面交互重构 + 设置页 7 项收敛（本轮落地）
- **Wave 1A（确定性 Bug 与主线程性能）**：修复 MCP 斜杠空参提交、Markdown `:line:col` 行号丢失、Search/Read 侧栏跳转误关、实时工具卡片 `"error"` 误标红、后台任务待审批徽标缺失、Diff 行级动作误整块操作、Mermaid 图表灯箱未激活、搜索关闭焦错控件、移除附件漏写 `drafts.json`；消除 `PointerPhase::Up` 全窗刷盘、异步化图片解码与剪贴板读图、增加流式 Markdown 稳定块缓存。
- **Wave 1B（壳层与面板瘦身）**：Toast 移至顶部居中不遮发送按钮；Diff 极简重排；Terminal 工具栏图标化防溢出与快捷键；Browser 去除常驻 DOM 调试条；Files 状态持久化与头部去噪；左侧栏静止态可见 `+ 打开项目`、去除双重折叠箭头；补齐 `Ctrl+P`、`Ctrl+1..5` 与层级化 `Esc`。
- **Wave 1C（Composer 与时间线升级）**：合并权限与计划单一选择器、工具栏窄宽不折行、扩展 `/model`/`/effort`/`/permissions`/`/diff`/`/help`、上下文条一键压缩、排队消息打断直发；时间线独立「思考过程」块、编辑工具内联迷你 Diff、终端实时输出尾部、末条回复操作常显、MCP Elicitation 纳入阻断与全键盘审批。
- **Wave 1D（设置页 7 项重组）**：收敛为 7 项一级导航、权限规则独立升格+工具下拉+删除确认、模型服务两步引导表单、记忆空筛选状态修复、快捷键表纠偏与 target ID 归口。
- **验收**：`cargo xtask verify` 全量通过 + `cargo xtask agent-debug` 通过 + 人工审阅全部 8 张核心场景 PNG 截图无遮挡/溢出/断层。

### Wave 2：Harness 核心闭环、缓存性能与 Agent 终端双层升级
- **Agent 终端双层升级**：新增后台进程工具（启动/读日志/停止）+ Agent 可复用持久 Shell/PTY 会话；`terminal.exec` 检查点改用轻量增量/Git 状态追踪，取消每次 64 MiB 全仓快照。
- **Prompt Cache 与记忆异步化**：分离 `WorkspaceContextRunner` 中的 `Prefix` 与 `Trailing`（文件树不再击穿 KV 缓存）；回合末 LLM 记忆提取改为后台异步线程（可选轻量模型）。
- **Harness 完整性与审批透传**：审批/交互恢复路径补齐 `Stop` Hook 反馈、瞬时重试与溢出压缩；接线任务级 `mode_overrides`；打通 MCP Elicitation、Subagent Approval Broker 与 PTC 内部写工具的交互审批转发。

### Wave 3：模型协议升级 + Agent 视觉与网页闭环
- 接入 Mutsuki `OpenAI Responses API` 与原生 Gemini 协议（支持原生思考/多模态/上下文缓存）。
- `browser.act(screenshot)` 与 `workspace.read_file`（图片/PDF）直接向模型返回多模态内容块。
- 暴露 `browser.console_logs` / `browser.network_logs` 进 Mode，优化本地开发 `allow_localhost` 体验；接通 `web.fetch` SPA 浏览器回退与 FlateDecode PDF 正文提取。

### Wave 4：深度 `dsh`/Claude Code 生态、Creator UI 与 Remote 方案 A
- 全面兼容 `~/.claude/`（`CLAUDE.md`、`CLAUDE.local.md`、`@import`、`settings.json`、`skills/`、`agents/`）。
- 支持异步后台 Subagent、`http`/`prompt` Hook、工作区与技能目录热监听。
- 扩展 `lilia-plugin-creator` manifest 支持向桌面端注册自定义斜杠命令与轻量结果卡片/面板。
- Remote Bridge 补齐自签/指纹固定 TLS、默认开启 HMAC、mDNS 局域网发现、桌面主动发起回合双向 SSE 推流，以及桌面与 `lilia-service --serve` 的 SQLite 冲突自动重载。

## 4. 模型服务配置（对齐 `dsh` 的 provider → models 结构）

- **单一服务目录**：快速预设只来自 `lilia_harness::builtin_provider_presets()`（含建议的 profile id，如 `openai-main` / `ollama-local`），桌面端不再维护第二份预设表；设置页按目录渲染「服务目录」，并以接口地址判断是否已添加。
- **页面内编辑，不用侧栏抽屉**：模型服务页为左侧服务列表 + 右侧内联详情（连接、模型表、高级选项），「添加服务」在同一内容区切换为服务目录网格；选好预设后回到列表并直接编辑新草稿。草稿以载入时的快照为基线判断「有未保存的更改」，放弃即重新载入该服务；保存后保持选中刚保存的服务。设置页在此分区放宽内容最大宽度以容纳双栏。
- **模型表**：每行一个模型，含启用勾选、上下文窗口、最大输出与默认标记；「设为默认」把该模型移到首位，与「首个已启用模型即默认」规则保持一致。
- **模型是一等配置**：每个服务保存启用模型列表，排在最前的已启用模型即默认模型；`providers.json` 中 `model` 与 `models[0]` 保持一致。
- **按模型的词元上限**：`LiliaProviderProfile.model_limits` 以模型 id 为键保存 `context_window` 与 `max_output_tokens`（对应 `dsh` 的 `contextWindow` / `maxTokens`）。只保留已启用模型且大于 0 的值；未设置时回落到内置模型表。
- **解析优先级**：上下文窗口为「模型上限 → 服务级 `context_window_override`（旧字段，仅兼容读取）→ 内置模型表」；最大输出为「任务级覆盖 → 模型上限 → 适配器默认」，经请求元数据 `max_output_tokens` 下发。
- **旧数据迁移**：编辑仍带服务级 `context_window_override` 的服务时，把该值填入各启用模型的上下文窗口，保存后服务级字段清空；未编辑的旧文件继续按回落规则生效，不做自动改写。
- **`/models` 元数据发现与真实上下文锚点**：获取模型列表时同步解析 `context_window`/`context_length`/`max_model_len`/`inputTokenLimit` 与 `max_output_tokens`/`max_completion_tokens`/`outputTokenLimit` 并回填未手填项；适配器层在每个模型步骤完成时记录单步真实输入词元锚点（`StepContextAnchor`），避免多步工具调用累加 `Usage.input_tokens` 虚高上下文占用，并据此即时同步状态栏与 Mutsuki `ModelCapability`。

## 5. 双层自动上下文压缩

- **动态预算模型（`ContextBudgetPlan`）**：由 `resolve_model_limits` 解析出的 `(context_window, max_output_tokens)` 动态计算 `output_reserve`、`effective_input_budget`、`auto_compact_threshold`、`intra_turn_guard_threshold` 与 `tail_token_budget`，不再硬编码固定 `128k` 或单一比例。
- **Layer 1（持久化换会话压缩）**：在回合启动前、`Stop` Hook 续跑前、以及溢出安全恢复路径统一经 `LiliaConversationBridge` 检查预测占用并触发 Durable 换会话压缩（生成 `sess-compact-*` 并迁移 checkpoint/skills，保留原始会话；已提交副作用的回合仅做总结续跑、不回滚重放）；尾部按 `tail_token_budget` 动态保留，支持单轮单条超大工具输出压缩，摘要输入预算随模型窗口自适应缩放。
- **Layer 2（回合内非破坏微压缩）**：在 `DenialReasonRewritingAdapter` 请求发送前检查当前单步请求体积，仅当逼近 `intra_turn_guard_threshold` 时对更早步骤的大体积 `Tool` 正文做内存级紧凑裁剪（严格保留最近工具轮次、原始 `tool_call_id` 配对与完整持久历史），防止单回合多步工具执行中途溢出。
