# LiliaCode v2 架构设计：NanaUI L3 + Mutsuki Harness 对标 DeepSeek Harness

> 状态：v2 M0–M6 全量落地与验收基线（2026-11-29）。  
> 目标：废除自建微内核与命令式巨型桌面壳，全面对齐 **NanaUI L3 Pure-Rust Reactive**、**Mutsuki 时空可组合微内核与 AgentKit Harness**，并完整对标 **DeepSeek Harness (`dsh`)** 架构范式。

---

## 1. 现状诊断与重构动机

| 维度 | v1 遗留现状 | v2 目标架构 |
| --- | --- | --- |
| **NanaUI 基线** | pin `b57ccd92`（落后 2,517+ 提交）；命令式 `RuntimeProgram` 与巨型 `PrimaryShellSnapshot` 全量刷新 | 升级至 `036d62460763aa0d9c10099da7f65b693a632125`（Rust 2024）；Pure-Rust L3 声明式响应式视图 + `#[derive(Store)]` + `DockWorkspace` |
| **Mutsuki 基线** | pin `bb728d20`（落后 172+ 提交）；LiliaCode 自建 `lilia-kernel` 与 22 个旧 `lilia-feature-*` | 升级至 `949793af367a900a5b69459e5cc52d5b71ee690e`（经 `1f0171cd` 过渡后完成重构同步）；**从 M0 起移除 `lilia-kernel` 与旧 feature/application 胶水** |
| **桌面端代码债务** | `apps/desktop/src` 达 140,567 行（单文件 `desktop.rs` 34,910 行、`runtime_shell.rs` 9,652 行） | 桌面壳收缩为极薄 `ApplicationState` + 按领域隔离的 `Store` 与纯 Rust 视图模块 |
| **Harness 能力** | 回合队列/审批半收敛，缺少 Session Log SSOT 完整落地、Trajectory 轨迹、Profile/Mode 切换、PTC 与 Creator Mode | **Everything-is-a-Plugin + Profile/Mode + Session Log SSOT & Trajectory + Capability Seam + Subagent + PTC + Creator Mode** |

---

## 2. 三方职责与总体分层

坚持清晰的单向依赖与所有权边界：

1. **Mutsuki（微内核 + AgentKit Harness）**：拥有插件作用域、依赖解析、可逆 `ScopedEffect`/`AsyncEffect`、世代热重载（`RuntimeLoadPlan` / `PreparedRuntimeReload`）、`TaskPool` / `HostRuntime`、`ServiceRuntime`、以及 AgentKit（`AgentLoop`、Append-only Session Log、Context/Prompt/Model/Tool/Subagent/Trajectory 协议）。
2. **LiliaCode（产品装配 + 领域插件 + 多端前端）**：拥有 **Task-first 产品主模型**（Project / Task / Binding / Automation / Memory / Roadmap / Architecture）、`LiliaMode` Profile 编译器、Context Cache 编排器、领域插件集（Workspace、Coding、Terminal、Browser、PTC、Creator、Remote）、NanaUI 桌面工作台与 Android 远控客户端。
3. **NanaUI（保留式渲染与原生窗口引擎）**：拥有 `UiWorld` → `UiScene` → `SceneWgpuPainter` 保留式渲染树、`#[derive(Store)]` 细粒度信号、内置复合控件（`Dock`、`RichText` + Mermaid `nana-ui-diagram`、`nana-ui-charts`、`DiffView`、`TerminalView`、`GraphCanvas`、`WebSurface`）及 `ActionRegistry`/`Keymap`。

```mermaid
flowchart TD
    subgraph Frontends["产品前端层（零业务事实源）"]
        Desktop["apps/desktop: LiliaDesktop\nNanaUI L3 Pure-Rust Reactive + Store + DockWorkspace"]
        Android["apps/android: Remote Control\nJetpack Compose + remote-core"]
        CLI["liliacode CLI\n启动 / 打开项目 / 单实例转发 / Handoff"]
    end

    subgraph Product["LiliaCode 产品装配与领域插件层"]
        Harness["crates/lilia-harness\nLiliaMode Profile 编译 / Context Cache 编排 / Trajectory 投影 / Runtime 装配"]
        Plugins["Lilia 领域插件 (Mutsuki PluginBuilder)\nWorkspace / Coding / Terminal / Browser / PTC / Creator / Automation / Remote"]
        Storage["crates/lilia-storage\nLILIA_HOME (~/.lilia) / Single product.db + Artifacts"]
        Contracts["crates/lilia-contracts\n产品契约 / Mode Profile DTO / Android Remote Contract"]
    end

    subgraph Mutsuki["Mutsuki 微内核与 AgentKit Harness"]
        Scope["PluginScopeManager + RuntimeLoadPlan\n时空可组合 / 可逆 HostEffect / 世代热重载与 Drain"]
        Service["ServiceRuntime + TaskPool\nBatch-first Runner / 进程与 ABI v2 Loader / IPC & MutsukiLink"]
        AgentKit["AgentKit Harness\nAgentLoop / Session Log SSOT / ContextProviderCollect / Trajectory@1 / Subagent"]
    end

    subgraph UIEngine["NanaUI 渲染与窗口引擎"]
        Nana["nana-ui (036d62460)\nReactive View / Store / ActionRegistry / Dock / Charts / Diagram / Devtools"]
    end

    Desktop --> Nana
    Desktop --> Harness
    CLI --> Harness
    Android -->|"LAN HTTP Bridge / 后续 MutsukiLink"| Plugins
    Harness --> Scope
    Harness --> Service
    Harness --> Plugins
    Harness --> Storage
    Plugins --> AgentKit
    Plugins --> Storage
    Plugins --> Contracts
    AgentKit --> Service
    Scope --> Service
```

---

## 3. 对标 DeepSeek Harness (`dsh`) 的核心设计

### 3.1 Everything-is-a-Plugin（废除 `lilia-kernel`）

| 原 `lilia-kernel` 概念 | Mutsuki 权威替代 | 设计收益 |
| --- | --- | --- |
| `Feature` + `ServiceRegistry` | `PluginBuilder` + `PluginScopeManager` + `HostServiceRegistry` | 声明式依赖图、作用域隔离、`FailedDirty` 故障隔离 |
| `ContributionRegistry` | `PluginExtensionDescriptor` + `ExtensionProjection::{Required, Optional}` | 同一插件按当前 Mode Profile 投影出不同能力面（`agent.tools` / `workbench.panels` / `remote.commands`） |
| `mount` / `unmount` | `ScopedEffect` / `AsyncEffect` + `RuntimeLoadPlan` + `PreparedRuntimeReload` | 原子预备、世代切换、旧世代 Drain、支持热重载 |
| `Jobs` / `JobSlot` | Mutsuki `TaskPool` + `TaskSubmitter` + `ExecutionDomainConfig` + `LaneExecutionPolicy` | 消除自建 `LiliaJobRuntime` 与 `JobExchange` 胶水；支持进程/ABI/Python 统一执行面 |
| `Journal` + `EventBus` | AgentKit Append-only `AgentSession.events`（SSOT）+ `ControlChangeSubscription` | 运行时与会话历史同源，消除双日志序列 |

### 3.2 Profile / Mode 切换体系

对标 DeepSeek Harness 的 `$DSH_HOME/profiles/<name>` 与运行模式预设，定义 `LiliaMode`：

| Mode | 启用的能力与插件矩阵 | 默认权限边界 | 典型场景 |
| --- | --- | --- | --- |
| **`Standard`** | Workspace、Git、Terminal、Search、Web Search、MCP、Skills、Subagent、Context Providers、Plan/AskUser | `ask`（写操作与敏感工具受非打断审批门禁） | 日常全功能工程开发 |
| **`Code`** | `Standard` + LSP + Code Index + Next Edit + Code Completion + **`lilia-plugin-ptc`**（代码化批量工具调用）+ Diff 审阅 | `ask`（PTC 脚本内调用工具逐项回落 Mutsuki 权限校验） | 大型仓库重构、代码分析与批量工具编排 |
| **`Minimal`** | 仅 Model Gateway + Session Log SSOT + 最小文件/命令 Seam；裁撤后台 watcher 与扩展包 | `ask` 或只读评测配置 | 轻量对话、Prompt/模型行为基准评测 |
| **`Creator`** | `Code` + **`lilia-plugin-creator`**（运行时槽位自检、插件脚手架、契约测试与世代热重载） | `ask`（插件安装与热重载须显式确认） | 用 Agent 在 LiliaCode 内开发、校验与热加载自定义插件 |

切换 Mode 时通过 Mutsuki `PreparedRuntimeReload` 构建新世代 `RuntimeLoadPlan`，校验通过后切换权威并优雅 Drain 旧世代。

### 3.3 Session Log SSOT、Trajectory 轨迹与 Context Caching

1. **会话日志唯一事实源（SSOT）**：
   - 所有送入模型的上下文注入（规则、记忆、Git 状态、打开文件、诊断）均通过 `ContextProviderCollectRunner`（`mutsuki.agent.context.provider/collect@1`）采集，并以 `AgentEvent::ContextInjected { turn_id, text, provenance: ContextProvenance }` 记入 append-only session log。
   - 任意一轮发给模型的完整消息列表均由 `derive_model_messages` 从事件流确定性重建，支持审计、分叉（`session/fork@1`）与任意步倒带。
2. **Trajectory 轨迹可视化**：
   - 消费 `mutsuki.agent.session/trajectory@1`（`project_session_trajectory`）与步骤耗时/Token/Cache 统计，在桌面端呈现为步骤树 + 甘特时序图（`nana-ui-charts`）+ Provenance 检验器，支持导出 JSONL。
3. **Context Caching 友好前缀编排（`LiliaContextPrefixOrder`）**：
   - 强制固定从静态到动态的单调分层顺序：
     1. `SystemPersona`（稳定系统指令与人设，头部禁止插入时间戳或易变列表）
     2. `ToolSchemas`（按工具 ID 字典序稳定排列，避免工具顺序抖动失效缓存）
     3. `StaticWorkspaceRules`（项目级静态规范与架构摘要）
     4. `SessionTranscript`（Append-only 历史消息前缀，严禁原地改写已发送前缀；大工具输出外置为 `ResourceRef`）
     5. `DynamicTurnContext`（本轮动态尾注，如打开文件、光标与临时诊断）

### 3.4 Capability Seams、沙箱与非打断审批

- **Protocol / Host-injected Provider / Consumer 三层 Seam**：遵循 Mutsuki `NativeCodingBackends` 的 fail-loud 原则，未注入后端时返回 `agent.provider_unavailable`，绝不注册隐式 Fake。
- **执行沙箱**：本地进程执行支持 Direct Local 与 Workspace-jailed 隔离（Windows JobObject 约束进程树 + `filtered_environment` 凭据隔离）。
- **用户终端**：关闭终端标签会结束其中的所有程序，包括后台任务以及用 `nohup`、`disown` 留下的任务，不等待它们自行退出；用 `setsid` 脱离终端会话的程序不受影响。shell 先结束而后台任务仍在使用终端时，标签立即显示已退出和退出码，后台任务继续到标签关闭。已结束的 shell 到标签关闭时才由系统回收，其编号在此之前不会分给别的进程，因此结束整个会话时不会误伤。输入由终端自己的线程按顺序写入，程序不读取时界面和关闭都不等待；等待写入的内容最多 8 MB，放不下的一次输入整体不发送并提示。中断、退出和挂起键（通常是 Ctrl+C、Ctrl+\ 和 Ctrl+Z）和系统终端一样丢弃它之前未读的输入并立即生效；自行处理这些键的程序按顺序收到它们。粘贴的文字中会起这些作用的控制字符被去掉，除非程序要求标记粘贴内容并自行处理这些键。
- **非打断交互**：权限请求、计划确认、AskUser、MCP Elicitation、架构变更确认进入待处理队列；恢复请求必须携带精确版本 `{session_id, turn_id, version, interaction_id}`。
- **会话之间互不等待**：会占用时间的工具（终端、MCP、网页、浏览器、文件、代码、插件、Subagent）按会话排队，不同会话同时执行；同一会话内，同一类工具按提出顺序逐个执行，不同类之间不保证先后。每类工具同时最多执行 16 个，占用的是单独的线程，不影响模型应答和其他短任务。停止会话时，先让会话和它的所有 Subagent 不再发起调用，再结束正在运行的命令，因此还没开始的调用不再执行；无法中断的调用结束前，同一会话的同类工具继续等待。
- **同一目录内的多个会话**：读改写同一文件的工具互斥执行；命令运行期间，其他会话用文件工具改动的文件不计入该命令。两条命令同时运行时改动的文件无法区分来源，两个会话都会列出，并标为共同修改。Git 的索引锁由 Git 自己处理，冲突会作为命令失败返回给模型。
- **撤销只还原本对话的改动**：检查点按发生顺序记录每次调用在各路径上“看到的”和“留下的”状态。所有调用的开始、结束和文件工具前后的状态进入同一条时间线，每一步变化归本次调用、本对话、其他对话或“无法确定”，只在一处判断。撤销时，路径现在的状态必须与本对话最后留下的一致，各轮之间也没有别人的改动，否则保持原样，列入 `kept` 并注明原因（其他对话改过，或之后又有改动，包括用户自己的修改）；无法确定是谁写的同样保留。移动过的内容整体移回或整体保留。别人的内容只剩一份时，即使那个位置是本对话创建的，也不删除、不替换、不移走，而是保留并列出。判断时按内容比较：要移走或替换的文件，若其内容是这些轮次在改动、移动或删除文件时已经在那里、且不是它们写出的，就必须在撤销后仍有一份，即由本次撤销写回，或留在不受影响的文件中（包括随文件夹移回的文件和保留的文件）；只在本对话接触过的路径中查找。命令只是读取或复制（如 `cp`）而没有改动的文件不会被记录，其内容不受此保护：源文件后来被别人删除时，复制出的那一份仍会随撤销移走。因此内容相同的空文件等不会妨碍撤销本对话自己创建的那一份。命令型 Hook 与命令一样，前后各观察一次整个工作目录。它在本轮已经改过的文件和触发它的那次调用的文件中的改动算作这一轮；期间其他文件的改动无法与用户在应用之外的修改区分，因此默认不还原，以“Hook 运行时改动”为由保留，可以选择仍然还原；与其他对话的调用重叠时，无法确定归属的同样保留。命令移动过的文件若之后被用户删除，撤销时不会在原处重新写出，只列出。用户在应用内保存、新建、改名、删除或还原文件时也记入时间线，同时运行的命令不会把这些改动算作自己的。时间线上每次观察只保存与前一次的差异，不再需要的随即丢弃，长命令旁有许多短命令时内存不会随之增长。重发、压缩或更换配置后的新会话仍属同一对话，派生出的对话是另一个对话。
- **仍然还原保留的文件**：预览为每个保留的路径给出原因、当前摘要、移动前的位置和会一并受影响的位置，包括文件夹内其他对话留下的文件；整体移动的内容是一个选项。`restore_conversation_checkpoint_anyway` 接受路径与预览时的摘要，任何一个之后又有变化就整体拒绝；被替换的内容进入撤销存储，恢复撤销时一并回来。别人的内容原本应回到某处、但该处要放回更早的内容时，若别处没有这份内容，该路径列入 `not_undone`，内容仍在检查点中。桌面默认不勾选，勾选时说明会去掉谁的改动；被拒绝时重新读取预览并告知，内容未变的勾选保留。
- **撤销的已知限制**：命令运行期间，用户在应用之外（其他编辑器、终端）的修改会算作该命令的改动，应用内切换分支、拉取和暂存等针对整个仓库的 Git 操作也是如此。两个对话的命令重叠时，重叠期间改动的文件在两边都保留：两个同时忙碌的对话都配有格式化 Hook 时，这些文件以“其他对话改过”为由保留，消息也因此不回退；一方用 `git stash` 收起又恢复文件时，另一方只有自己改过的文件也可能保留。本对话移动过的文件夹中若有用户后来编辑或放入的文件，这些文件随文件夹一起移回，内容不变。从已撤销的轮次派生的对话再次撤销时，可能列出已经还原过、之后又被别人改动的文件。每个命令型 Hook 都要扫描两次工作目录，开销与一条命令相同（5 万个文件约 0.35 至 0.5 秒）。本轮已改过的文件，若用户在 Hook 运行时又在应用之外修改，仍算作这一轮。程序在命令或 Hook 运行中途退出时，它已经造成的改动没有记录，撤销既不还原也不列出。移动过的文件或文件夹若已被别人移回原处，其中的内容按现在的名称判断：与本轮留下的一致才还原，否则保留。撤销后用户又删除了命令移动过的文件时，撤回撤销先列出该文件而不放回，再撤回一次才放回。系统时钟被调回时，撤销与其后轮次的记录时间接在上一条记录之后，先后顺序不变。一次撤销移回的文件超过一万个时，撤回时不逐一列出其后被删除的文件。MCP、插件和后台进程写入的文件没有记录，不扫描的目录中由命令造成的改动也没有记录。大小超限的文件只按大小和修改时间比较，因此别人若换上大小和修改时间都相同的另一份内容，无法察觉；但判断别人的内容是否还有另一份时会逐字节比较，不会把这样的两个文件当作相同。项目超出命令快照的数量或总量上限时，未读取内容的小文件同样按大小和修改时间比较。升级前的检查点没有状态记录，只检查现在的内容是否由其他对话留下，不保护其中只剩一份的别人的内容。
- **撤销不销毁内容**：撤销要删除或覆盖的文件、文件夹和链接不分大小，都先移入 `checkpoints/undone.d/<对话>/<序号>`（跨卷时先复制到临时名、落盘并核对，再改名并删除原件）；移不走的留在原处，并在结果的 `not_undone` 中列出。代理或命令移动过的文件按移动记录，撤销时移回原处，因此不需要保存内容；`workspace.delete_file` 和 `workspace.rename_path` 去掉的大文件留在检查点中。所有路径都按条目本身处理，不经过链接，改名从不覆盖已有条目。
- **撤销可以逐次恢复**：每次撤销有自己的目录，新的撤销不影响以前的。`undo_last_conversation_restore` 在锁内核对标识，只恢复指定且确为最近一次的撤销，完整恢复后前一次成为最近一次；其后还有中断的撤销时先退回它，退不完整就拒绝；撤销后又变化的文件不覆盖，只列出，对应内容继续保留。已经撤销的轮次不会再次撤销，除非那次撤销已恢复；撤销不完整时，再次撤销只处理剩下的部分。目录只在完整恢复且为空时，或随对话一起删除；记录损坏的目录改名为 `<序号>.damaged` 保留。
- **对话中的撤销记录**：桌面不另存记录，每次都由 `undos` 从撤销日志读出（日志的大小和时间不变时使用上次读出的结果），因此切换会话、重启和多个窗口看到的相同。读取不等待正在进行的撤销，未结束的不显示。日志记下撤销的时间，以及相关回答后来是否因回退、重新生成或重新发送而不在对话中；旧版本没有记时间，改用日志文件的创建时间，恢复一部分后位置不变。记录显示在当时最后一轮之后；对话中已没有更早的轮次时显示在最前。只有最近一次可以恢复；它或其后中断的撤销发生在另一个文件夹时，只说明原因，不提供按钮。恢复完成后半秒内不接受同一对话的下一次恢复，因为下一条记录的按钮可能正好移到指针下，双击的第二下不应作用于它。正在撤销或恢复时，桌面拒绝同一对话的另一次撤销，新开始的回答则等它结束后再运行；等待期间可以停止，消息回到输入框。
- **撤销可以中断**：`steps.jsonl` 每批步骤一次写入并落盘后才执行，同批步骤互不影响，因此任何一步是否发生都能从文件位置判断。没有结束行的撤销在下次启动或下次撤销时先退回到撤销之前。写不进日志就不再继续，未做的部分列入 `not_undone`。
- **撤销只作用于原来的项目**：检查点和撤销都记录项目文件夹的路径与标识。文件夹改名后仍可撤销；对话移到其他项目后拒绝撤销。恢复撤销同样只在原来的项目文件夹中进行；文件夹暂时不在时，撤销的内容原样保留。对话记录只在用户事先知道哪些内容会保持现状时回退：调用方传入预览中保留的名称，撤销后还有其他内容没有还原就不回退，因为记录仍对应这些改动。无法还原的内容同样使对话记录不回退。
- **命令改动的识别**：命令前后各扫描一次工作目录，按条目类型、内容或文件标识比较。大小或数量超限的文件没有内容备份，只能识别移动；内容已改变或丢失时记录原来的大小和时间，撤销时列出。只有创建时间不早于扫描开始的新条目才会删除，其余（来自不扫描的目录，或与已丢失内容的旧文件大小相同）保留并列出；文件时间的时钟比系统时钟滞后，因此扫描至少持续 20 毫秒。名称不是文本的条目不能写入记录，只随文件夹整体移动，否则保留并列出。
- **MCP 表单归属**：表单显示在发起调用的会话中，也只阻塞该会话；Subagent 的调用归主会话。协议不说明表单由哪次调用引起：HTTP 可由应答流确定，stdio 只知道哪些会话正在等待该服务，多个会话同时等待时都会显示，任一会话均可作答。连接或列出工具时提出的表单没有对应的调用：项目服务的显示在使用该目录的会话中，没有这样的会话时和全局服务的一样显示在当前会话中。
- **运行时任务历史**：完整记录只保留最近 256 个已结束的任务，更早的任务最多保留 65536 个标识，避免长时间运行时内存持续增长。

### 3.5 Task-First 主模型与 Subagent 委派

- 用户直接面向 **Task**（而非裸露底层 session），底层 AgentKit Session 通过 `TaskSessionBinding` 挂接。
- Subagent 委派使用 Mutsuki `SubAgentDescriptor`、`DelegationMode`（`AgentAsTool` / `Handoff` / `Parallel`）、`DelegationBudget::intersect` 与 `DelegationScope::intersect`：子 Agent 权限与预算严格取父子交集，拥有独立上下文与独立 `session_id`，并在 Task 树与 Trajectory 中嵌套展示。

### 3.6 PTC / Code Mode（`lilia-plugin-ptc`）

- 作为 LiliaCode 产品插件实现（不污染 Mutsuki Core/AgentKit 内核），仅在 `Code` / `Creator` Mode 启用。
- 向模型暴露 `run_tool_program` 工具；受控子进程沙箱通过 `PtcToolBridge` 将脚本内的 `tools.<name>(...)` 调用回落到 Mutsuki `mutsuki.agent.tool/execute@1`，共享同一套权限校验、Hook 拦截、预算计费与 `run_batch` 并发；大批量中间结果写入 `ResourceRef`，仅向主模型返回紧凑汇总。

### 3.7 Creator Mode（`lilia-plugin-creator`）

- 仅在 `Creator` Mode 启用。
- **运行时自检**：查询 `PluginScopeManager` 活跃作用域、依赖拓扑、已挂载协议/工具/Hook/ContextProvider 槽位。
- **插件开发与热重载**：在 `$LILIA_HOME/plugins/<id>` 生成 ABI v2 Rust / Process Binary / Python 插件脚手架，执行编译与 `mutsuki-agent-plugin-conformance` 契约校验，通过后触发 Mutsuki 世代热重载，失败自动回滚。

---

## 4. NanaUI L3 Pure-Rust Reactive 桌面架构

完全采用 NanaUI `036d62460` 的 **Pure-Rust Reactive View + `#[derive(Store)]`**（参考 NanaUI `examples/task-workbench` 与 `docs/reference/l3-authoring.md`）：

- **薄宿主生命周期**：`NanaApplication::builder(ApplicationIdentity)` + `ApplicationState` + `RuntimeApplication<LiliaDesktopApp>`。统一使用 `ApplicationPaths` 与 `nana-diagnostics`，零 `eprintln!`，零 UI 线程阻塞或裸 `thread::spawn`。
- **单向数据流与 `Store` 切片**：
  - 彻底消灭巨型 `DesktopProgram` 与 `PrimaryShellSnapshot`。
  - 拆分为领域 Store：`WorkbenchStore`、`ConversationStore`（支持 `store_with_history`）、`InspectorStore`、`CodeSurfaceStore`、`PluginStudioStore`。
  - 视图树在 `build` 时通过 `mount_view_root` **只构建一次**；后续后端事件经 `spawn_local` 定点更新对应 Store 字段或键值行，零整树重绘。
- **工作台组件映射**：
  - 布局与停靠：`DockWorkspace` / `AreaLayout` / `OverlayHost`（支持弹出独立任务窗口）
  - 对话时间线：`each_virtual` + `rich-text` + `nana-ui-diagram`（原生 Mermaid）+ `ImageViewer`
  - Trajectory 与用量分析：`each_virtual` 步骤树 + `nana-ui-charts`（甘特耗时、Cache 命中趋势、环形占比）
  - 代码与终端：`TextArea`（`syntax-highlighting`）+ `DiffView` + `TerminalView` + `GraphCanvas`
  - 内嵌浏览器：`WebSurface` / `HostTexture`（宿主内容生产者进入同一布局与裁剪树）
  - 动作与菜单：唯一权威 `ActionRegistry` + `Keymap` + `MenuActionMap` + `AppMenuBar` + `CommandPalette`
  - 间距与主题：严格只用 `SpacingStep` / `SpacingRole` / `TypeRole` / `RadiusTier` 档位，接入 NanaUI `audit-theme-hardcoding.py` 与 `nana-ui-devtools` 离屏截图回归。

---

## 5. Android 远控与 `LILIA_HOME` 存储契约

- **Android 远控**：保留并适配 `apps/android`（`Jetpack Compose` + `remote-core`），PC 为唯一权威。`lilia-contracts` 保留并扩展 `remote-control-command-contract.json`（新增 Mode/Profile、Subagent 状态与 Trajectory 摘要）；PC 端收敛为 `lilia-plugin-remote` 插件（现阶段复用 LAN HTTP Bridge，预留 `mutsuki-link` 传输切换接口）。
- **`LILIA_HOME` 存储契约**：默认 `~/.lilia`，统一由 `lilia-storage::LiliaDataPaths` 解析，包含单一 `product.db`、`agent/`（durable session log & checkpoints）、`artifacts/`、`profiles/`、`plugins/`。严禁读取或写入 legacy `db/lilia.db`。
- **目录权限（Unix）**：取得写入锁后，把数据目录和 `run/` 收紧为仅本人可访问。用户有意与用户组共享的目录（已对其他人关闭但保留组权限，或 `LILIA_HOME` 指向组可写或带 setgid 的目录）只去掉其他人的权限；用户主目录本身、带粘滞位的公共目录，以及 `LILIA_HOME` 指向的、还放有其他文件的目录不改动，只收紧其中的 `run/`。文件系统不支持或没有权限修改时照常启动。
- **身份与凭据**：正式产品名 `LiliaCode`，二进制/CLI `liliacode`，凭据身份 `liliacode`，凭据通过平台 keyring / Mutsuki `CredentialBrokerService` 解析，禁止进入 Profile/Payload/Session Log。

---

## 6. Mutsuki 同步重构路线图（独立里程碑）

因上游 `sena-nana/Mutsuki` 架构已有积累的兼容债与待完善契约，LiliaCode v2 落地过程中将同步对 `Mutsuki` 执行专项重构（另开独立变更集并全量回归验证）：

1. **统一 `SessionVersion` 跨等待/恢复/重启权威**：打通 `AgentSessionCoordinator` 与 `AgentLoop`，使审批（Approval）、交互（Interaction）与重启恢复共享单调权威 `SessionVersion` 与原生 `claim_token` 栅栏，消除消费端临时版本推导与自维护 epoch 锁。
2. **一等公民 `ContextCachePolicy`**：在 `mutsuki-agent-contracts` / `mutsuki-plugin-agent-prompt` 中正式建模前缀缓存断点（cache breakpoint）与稳定段元数据，并在 OpenAI / Anthropic Adapter 中直传缓存提示与 `cache_read_tokens` / `cache_creation_tokens` 遥测。
3. **增强 `Trajectory` Span 与 Usage 投影**：扩展 `mutsuki.agent.session/trajectory@1`，为每个事件/步骤绑定父子 span 关系（含 Subagent）、起止时间戳、耗时与 token/cost 增量。
4. **简化 `PluginScopeManager` 与 `ServiceRuntime` 装配体验**：提供类型安全的组合 Builder，减少消费方样板代码；清理旧 `#[deprecated]` API（如旧 `mutsuki-plugin-agent-loop::AgentLoop` 别名）与重复桥接层。

---

## 7. 目标 Workspace 布局与里程碑（M0–M6）

### 7.1 目标 Crate 布局

```text
LiliaCode/
├── Cargo.toml                         # edition = "2024", 统一 pin NanaUI + Mutsuki
├── crates/
│   ├── lilia-contracts/               # 产品词汇、Mode Profile DTO、JSON 契约（含 Android remote）
│   ├── lilia-storage/                 # LILIA_HOME 路径、单一 product.db + migrations、Artifact 存储
│   ├── lilia-platform/                # OS 端口（凭据、系统对话框、托盘、热键、单实例、进程沙箱）
│   ├── lilia-harness/                 # Mode Profile 编译、Context Cache 前缀编排、Trajectory 投影、Runtime 装配
│   └── plugins/                       # M1–M5 落地的 7 个标准 Mutsuki 领域插件
│       ├── lilia-plugin-workspace/
│       ├── lilia-plugin-coding/
│       ├── lilia-plugin-terminal/
│       ├── lilia-plugin-browser/
│       ├── lilia-plugin-ptc/
│       ├── lilia-plugin-creator/
│       └── lilia-plugin-remote/
├── apps/
│   ├── desktop/                       # NanaUI L3 Pure-Rust Reactive 工作台
│   ├── service/                       # 复用 lilia-harness 的 Headless 服务入口
│   └── android/                       # 远控客户端（Gradle/Kotlin: :remote-core, :voice-app）
├── xtask/                             # verify / agent-debug / performance / screenshot / android / release
└── docs/design/
```

### 7.2 里程碑规划

> 验收基线：Mutsuki `949793af367a900a5b69459e5cc52d5b71ee690e`、NanaUI `036d62460763aa0d9c10099da7f65b693a632125`。

- **M0（已实现并验收）**：Architecture 文档落盘；移除全部旧 `lilia-kernel` / `lilia-core` / `lilia-client` / `lilia-agent` / `lilia-service` / `lilia-feature-*` / 旧 `apps/desktop`；升级根 `Cargo.toml` 至 Edition 2024 + NanaUI `036d62460763aa0d9c10099da7f65b693a632125` + Mutsuki `949793af367a900a5b69459e5cc52d5b71ee690e`；建立 `lilia-harness` 与可运行 L3 Reactive `apps/desktop` + `apps/service`，`cargo xtask verify` 全绿。
- **M1（已实现并验收）**：Mutsuki 重构同步完成 + `lilia-harness` 完整运行闭环（`Standard`/`Minimal` Profile、Session Log SSOT、`trajectory@1`、模型对话与非打断审批端到端跑通，`lilia-plugin-workspace` 落地）。
- **M2（已实现并验收）**：NanaUI L3 最小垂直桌面工作台（项目/任务侧栏、虚拟化对话时间线 + Mermaid、Composer + Mode 切换、待审批区、Trajectory 轨迹与 Cache 命中率面板、`nana-ui-devtools` GPU `OffscreenSnapshots` 离屏快照门禁）。
- **M3（已实现并验收）**：`lilia-plugin-coding`（Git Worktree / LSP / Code Index / DiffView）、`lilia-plugin-terminal`、Subagent 树可视化、Memory / Roadmap / Architecture（`GraphCanvas`）/ Automation / Extensions / Provider 设置与 Usage。
- **M4（已实现并验收）**：`lilia-plugin-ptc`（Code Mode 沙箱与批量工具桥）+ `lilia-plugin-creator`（Creator Mode 运行时自检、脚手架、契约测试与世代热重载）。
- **M5（已实现并验收）**：`lilia-plugin-browser`（Browser Capability Seam + NanaUI `WebSurface`/`HostTexture` 接入）+ `lilia-plugin-remote`（LAN HTTP Bridge、`apps/desktop` 与 `apps/service` 远控集成，以及 `apps/android` `:remote-core` / `:voice-app` 远控适配与 `cargo xtask android test` 验收）。
- **M6（已实现并验收）**：
  - 完成跨全部 7 个领域插件（`lilia-plugin-workspace`、`lilia-plugin-coding`、`lilia-plugin-terminal`、`lilia-plugin-ptc`、`lilia-plugin-creator`、`lilia-plugin-browser`、`lilia-plugin-remote`）、`lilia-contracts`、`lilia-storage`、`lilia-platform`、`lilia-harness`、`apps/desktop`、`apps/service`、`xtask` 与 Android `:remote-core` / `:voice-app` 的全量检查：`cargo fmt --all -- --check`、全 workspace `cargo clippy --no-deps --workspace --locked --all-targets -- -D warnings`、`cargo xtask verify`（含 `boundary-check` 与 `pin-check`）、`cargo xtask screenshot --matrix`（`nana-ui-devtools` GPU `OffscreenSnapshots` 4 张 PNG）、`cargo xtask android doctor` 与 `cargo xtask android test` 均通过。
  - 完成 `lilia-agent-debug-v2` 全量迁移与验收：`apps/desktop/src/agent_debug.rs`（`#[cfg(debug_assertions)]` 严格门禁，Release 二进制 `liliacode.exe` 与 `liliacode_host.dll` 零 `"LILIA_AGENT_DEBUG"` 字节）、`apps/desktop/examples/agent_debug_offscreen.rs`（`#[cfg(debug_assertions)]` + `[dev-dependencies]` `nana-ui-devtools`，遵循单 `Device`/`Queue` WGPU 合同）、`apps/desktop/src/target_ids.rs`（7 个工作台页签 / 4 种 Mode / 主题 / Composer / Inspector / Browser / Remote / Approval 稳定目标 ID）、`apps/desktop/examples/performance_fixture_v2.rs` + `tests/desktop/performance-v2.json`，以及 `xtask/src/{agent_debug,agent_debug_source,performance}.rs` 全部迁移至 `lilia-agent-debug-v2` 离屏 WGPU 模式。
  - 视觉捕获契约：`cargo xtask agent-debug`（含 `--matrix`）与 `cargo xtask performance` 默认通过 NanaUI `HeadlessHost` + `OffscreenSnapshots` 离屏 WGPU 渲染真实 `RuntimeApplication<LiliaDesktopApp>` 并采集 PNG 视觉证据（`renderMode: "offscreen-wgpu"`、`visualEvidence: "captured-offscreen"`），在隔离沙箱桌面（如 `exebox-*`）下也可直接完成完整视觉与性能验收；`--no-capture` 选项跳过每步 PNG 落盘（标记 `visualEvidence: "not_collected"`），独立面板多尺寸快照仍由 `cargo xtask screenshot --matrix` 覆盖。
