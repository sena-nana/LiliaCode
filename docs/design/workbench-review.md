# 桌面工作台整体检查（2026-12）

范围：`apps/desktop`、`crates/lilia-harness`、`crates/lilia-storage`、`crates/lilia-contracts` 与 `docs/`。记录本轮的交互决定、架构优化顺序、Harness 能力取舍和仍待决定的事项。

## 交互决定

| 表面 | 之前 | 现在 | 理由 |
| --- | --- | --- | --- |
| 空会话首屏 | 只有用量统计卡片 | 所在项目、阻塞开始的配置项、用量卡片 | 首屏先回答「在哪里开始」；用量卡片是装饰，固定保留。最近会话只在侧栏出现，不在首屏重复 |
| 需要用户处理的会话 | 标题栏铃铛、输入框横幅、会话行各算一遍 | 侧栏顶部一组，按「等你处理 → 进行中 → 未读」排序 | 多会话并行时只需看一个地方。标题栏铃铛只在侧栏收起时出现 |
| 会话列表 | 每个项目全部平铺 | 每个项目默认 6 条，可展开；当前会话和需要关注的会话始终可见 | 会话多时项目不再被挤出屏幕 |
| 新对话 | 每次新建一条，标题为英文 `Task #N` | 当前项目已有空白会话时复用，标题为「新会话」 | 避免堆积空会话 |
| 标题栏工具 | 三个入口加「更多」菜单 | 保留原布局，新增命令面板入口和快捷键提示 | 浏览器、子代理与重置布局仍在「更多」中。被其他标签盖住的面板，点一次切到最前，再点才关闭 |
| 快捷键 | 键位表、硬编码分支、设置页手写列表三份 | 全部来自 `actions.rs`，设置页和提示由它生成 | 显示的快捷键就是生效的快捷键 |
| 弹层 | 约六处各自枚举打开状态，设置编辑抽屉被漏掉 | `store/overlay.rs` 一份有序清单 | 抽屉打开时快捷键不再作用到下层；`Esc` 每次只关最上层 |

项目行不提供折叠按钮，沿用「精简侧边栏」时的决定。

启动时没有可恢复的会话，改为选择最近更新的会话；没有会话则优先选择用户自己的项目。原先按随机 ID 排序取第一条，结果不稳定。

## 架构优化顺序

1. **统一后台任务执行。** 桌面端有一百多处直接 `thread::spawn`，许多操作同步、异步各写一遍。应收敛为一个执行入口，统一处理取消、过期结果丢弃和错误提示，再逐个模块迁移。收益最大，也是后续几项的前提。
2. **收敛模式切换流程。** 模式已按会话生效；全局模式与自定义配置切换仍独占运行时锁，并重复「编译 → 配置 → 应用 profile」流程五到七次。
3. **拆分 `LiliaHarnessRuntime`。** 它有四百多个公开函数，约五十个没有外部调用者。先删除无调用者的转发，再按会话、编码工具、扩展、设置拆成几个门面。
4. **拆分 `LiliaAgentEngine::boot`。** 单函数约一千行，按能力注册、存储、运行时装配分段。
5. **清理契约。** `lilia-contracts` 的 41 份 JSON 中约 29 份无人引用，automation、sidebar、context、execution、frontend_contract、memory 等模块没有外部使用。需先确认 Android 与外部工具是否依赖。
6. **拆分大测试文件。** `tests/workbench.rs` 约 1.6 万行，按表面拆分即可。
7. **补格式门禁。** 部分文件不符合 rustfmt。先单独提交一次全量格式化，再加入 `cargo xtask verify`。

## 产品缺口

已有处理逻辑但没有可见入口：中止合并、删除分支、丢弃暂存、移动会话到其他项目。前三项是破坏性操作，补入口时需要确认框。

只有存储或契约、桌面端没有界面：任务父子关系与依赖、路线图与里程碑、项目总览、内置工作流类型。需要在「实现」和「从产品定义中移除」之间做决定；在此之前 `docs/guide` 按未完成标注。

体验缺口：底部栏同时有模式、权限、模型三个选择器，窄窗口下拥挤，可以合并。

## Harness 能力补齐

原清单已实现。以下记录取舍与已知限制。

| 能力 | 做法 | 限制 |
| --- | --- | --- |
| 长驻进程 | `terminal.start/read/write/stop/list`，进程归任务所有，会话分叉后仍可访问，删除任务或退出应用时结束。启动和写入沿用 `terminal.exec` 的拒绝、询问规则与钩子匹配 | 进程启动后改动的文件不进检查点；同一时刻只执行一次终端调用 |
| 命令隔离 | Linux 用 bubblewrap，macOS 用 `sandbox-exec`，在「权限」设置中开启，默认关闭。凭据、数据库和浏览器资料目录始终隐藏 | Windows 不支持；开启后若隔离不可用，命令直接失败，不会退回无隔离执行。断网时不共享本机端口 |
| 视觉结果 | 工具返回的图片按服务协议送入模型，模型不支持图片时退回文字说明 | |
| 后台子代理 | `subagent.spawn` 可后台运行，配合 `subagent.wait`、`subagent.send_message`；主会话结束前等待结果并继续 | 应用重启后不自动继续，规则见产品领域架构第 6 节 |
| 子代理审批 | 子代理请求进入会话内的审批卡；自动化没有人值守，直接按未批准处理 | |
| 待办清单 | `todo.write` 按任务保存，未完成项每轮提醒模型，输入框上方显示进度 | |
| 模型协议 | 新增 OpenAI Responses 与 Gemini 原生接口 | Responses 暂不逐字显示 |
| 备用服务 | 每个服务可指定一个备用服务，限流、过载、网络故障、密钥失效或模型不存在时切换；回复已开始输出后不切换 | |
| 费用上限 | 会话上限在模型菜单中选择；自动化按每次运行单独计算 | 依赖内置价格表，价格未知的模型不受限制。重启后按日志重新算出会话已用的费用，规则与项目总览相同：按实际回答的模型计价，之后换模型不改变已用的费用（旧日志没有记录模型，按现在选用的模型估算）；重新生成前的回复和子代理计入，分叉复制的历史不计入。失败、取消或因上限停止的一轮同样计入。日志无法读取时，设有上限的会话不运行，说明原因并提示可以取消上限，没有上限的照常运行，下次运行时重新读取。压缩会话时请求摘要的费用计入，达到上限后不再请求摘要，也不压缩；提取记忆和钩子请求模型的费用不计入。检查发生在请求之前，最后一次请求可能略微超出 |
| 按会话的模式 | 模式随会话保存，新会话沿用当前会话的模式；自定义配置仍是全局的，启用时清除当前会话的单独设置 | |
| 钩子 | 除命令外支持请求网址和模型判断 | 工具调用前的钩子请求失败或超时会阻止该工具，与命令钩子一致 |
| 用户级配置 | 读取 `~/.claude` 的规则、技能和代理定义，只读 | |
| 远程控制 | 自签证书加指纹固定、默认签名、局域网发现，见 `android-remote-control.md` | |
| 效果评测 | `cargo xtask eval`，用例在 `evals/cases`，用真实模型在临时工作区运行，检查留下的结果 | 需要模型服务密钥并产生费用，不进入 `verify` |

写钩子时需要知道：

- `PreToolUse` 在用户答复之前运行，用户看到和批准的是它处理后的内容。因此之后被用户拒绝的调用也会触发它；应用重启后，仍在等待的调用会重新判断并再次触发。钩子不能假设工具随后一定执行，有副作用的动作应放在 `PostToolUse`。
- `PermissionRequest` 钩子返回的提示只写入会话记录，不发给模型；`PreToolUse` 的提示随工具结果发给模型。
- `PermissionRequest` 钩子运行失败时，调用改由用户决定，审批卡会说明；`PreToolUse` 钩子失败时，调用被拒绝。

子代理的权限不会超过主会话。命令隔离与审批互相独立：隔离限制命令能碰到什么，审批决定是否执行。

## 多余部分

以下消息只有处理分支，没有任何界面会发出，确认不打算补入口后可以删除：

- Shell：`DismissToast`、`SetTheme`、`SetInspectorWidth`、`CommitRename`、`CloseSidebarContextMenu`
- 对话：`SelectMentionFile`、`AddDurablePermissionRule`、`RemoveDurablePermissionRule`、`OpenConversationSearch`、`MarkdownExportPrepared`
- 编码：`LspDiagnosticsUpdated`、`LspSyncUnsavedBuffer`
- 设置：`EditGlobalSkill`、`RemovePermissionRule`、`DeleteSkillInScope`
- 终端与浏览器：`PtyAvailableShellsLoaded`、`BrowserHostClick`、`BrowserHostType`、`BrowserHostScroll`、`SetBrowserClickTarget`、`SetBrowserTypeTarget`

`ToggleCloseToTray`、`SetWorkspaceSearchFileGlob`、`RequestCloseFilesPanel` 目前只被测试使用。

`agent-authority-gap.md`、`microkernel-feature-architecture.md`、`desktop-interaction-redesign.md`、`workbench-functional-inventory.md` 大量引用已删除的模块，应归档或重写。
