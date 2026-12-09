# NanaUI API 缺口提案

对照：LiliaCode 桌面（当前正式 pin `b701d633a`，模块结构 `view.rs` / `panels/` / `app/`）与 IDE 工作台（VS Code / Cursor）。权威文档：该 pin 的 `docs/reference/rust-layout.md`、`docs/reference/l3-authoring.md`、`docs/guide/composition.md`、`docs/components/command-palette.md`。

不修改 cargo git checkout。下列「建议 API」是给 NanaUI 仓库的提案草稿。

## 分类

- **A 已有、应用未用或用了平行实现**
- **B 有控件但能力不完整**
- **C 正常 GUI 有、NanaUI 无（真缺口）**

## A. 已有能力（含已完成接入状态）

| 能力 | NanaUI API | Lilia 现状 | 建议 |
| --- | --- | --- | --- |
| Flex 预设 | `Stack::{row,fill_row,column,fill_column,bar}` + `border(role, width)` | 已全面迁移 `Stack` 预设与 token `gap_step`/`padding_step`（`panels/mod.rs`） | 已完成；保持无手写像素布局。 |
| 描边卡片 | `Card` + `CardKind::Outlined` | 已统一通过 `outlined_item_card()` 构造（`panels/mod.rs`） | 已完成。 |
| 桌面壳分区 | `DesktopShell` title / navigation / primary / inspector / overlay / status | 已接入 `view.rs` | 继续。不要再手写四栏。 |
| 工作区区域 | `Workspace` / `WorkspaceModel` | `DesktopShell.from_model` 已接 `WorkspaceModel`，使用 `SetRegionVisible` + `SetRegionSize` | 见下方 `b701d633a` 缺口 1。 |
| 分栏与工作区停靠 | `SplitPane` / `Dock` | 壳层侧栏与检查器使用 `WorkspaceModel` 拖拽分隔线 | 保持。 |
| 浮层与命令面板 | `ConfirmDialog` `Toast` `Popover` `ActionMenu` `ContextMenu` `CommandPalette` | 均已接入 `view.rs` / `panels/`：`ConfirmDialog` 与 `CommandPalette` 共用 `DesktopShell::overlay`（`OverlayHost`），`Toast` 走 `DesktopShell::status` | 见下方 `b701d633a` 缺口 2。 |
| 提示与状态反馈 | `Tooltip` / `IconButton::with_tooltip` / `StatusBadge` / `EmptyState` / `Callout` | 已全面接入（含 `settings_view.rs` 状态横幅与空状态） | 保持。 |
| 表单与选择控件 | `Select` `Dropdown` `NumberInput` `Switch` `SegmentedControl` `TextArea` `TextInput` | 已接入（`NumberInput::unit("秒")`、`TextArea::auto_grow`、只读代码与 LSP 诊断 `TextArea::diagnostics`） | 保持。 |
| 代码差异与终端 | `DiffView` `TerminalView` | `diff_view.rs` 已直接承载 `DiffView`（去嵌套滚动与去手算高度）；`terminal_view.rs` 已接 `TerminalView` 与浅/深色 16 色调色板 | 保持。 |
| 富文本与虚拟列表 | `NativeMarkdown` `each_virtual` | 流式回复使用单节点 `NativeMarkdown` 原地 `.bind` 更新；时间线使用稳定 key `each_virtual` | 保持。 |
| 设置页 | `SettingsSidebar` `SettingsGroup` `SettingsRow` | 已接入 `settings_view.rs`，表单动作收进 `.footer(...)` | 保持。 |

## B. 不完整

| 正常 GUI | 当前 API | 缺口 | 应用能否绕过 | 建议 API |
| --- | --- | --- | --- | --- |
| `Stack::row` 默认起点对齐 | `Stack` 预设统一默认起点对齐 | 历史平行实现与框架预设不一致，工具条容易排反 | 平行实现已删除，`Stack::row` 是唯一水平预设 | 无需新 API；已完成 |
| 侧栏任务行：拖拽排序 + 行内停止/菜单 | `ReorderItem::tools` + live 行子节点 | 已接到 Lilia 侧栏；跨列表拖到收集箱仍不能一次完成 | 任务/运行中会话可拖；项目是 drop target | 无需新 API |
| 补全列表贴着输入框 | `ActionMenu` / `Popover` 可锚定；应用把补全做成 Composer 内 `column` | 键盘上下 + 锚定宽度跟输入框走不完整 | 继续槽位列表 | `Popover`/`SearchDropdown` 支持 textarea 插车锚点与 Arrow 导航 |
| 代码编辑器 | `TextArea` + 可选 `syntax-highlighting` presenter | 无行号、诊断沟、 minimap、多光标 | 继续 `TextArea`，诊断放 bottom | `TextEditor`：gutter、diagnostics、revision 仍由应用拥有 |
| 终端 | 本地联调已有 `TerminalView` / `TerminalScreen` | 正式 pin 尚未包含网格、选区和尺寸事件 API；应用 PTY 生命周期已完成 | 正式构建暂以兼容层阻塞 | 发布 `TerminalView`：rows/styles、resize(cols,rows)、submit/interrupt，并保持屏幕快照与输入事件契约 |
| Markdown 图与公式 | `NativeMarkdown` 给出 mermaid/math 槽，**不渲染** | 槽要宿主自己画 | 继续纯文本/代码围栏 | 官方 presenter 或明确「宿主 GPU 槽」示例 |
| 架构/自动化图 | `GraphCanvas` 画网格、框、边 | 节点内部 UI 要应用塞子节点 | 继续 | 保持；文档写清节点内容合同即可 |

## C. 真缺口（相对正常 GUI）

| 正常 GUI | 建议 API | 为何是框架而不是 Lilia | 应用暂绕过 |
| --- | --- | --- | --- |
| VS Code 状态栏：左 Git/诊断，右缩进/编码 | `StatusBar` 槽（leading/trailing），高度进 `UI_METRICS` | 多应用重复的壳层 chrome | `DesktopShell.bottom` 只放诊断列表 |
| 聊天输入的附件拖放目标 | `DropTarget` 事件：文件 URI 列表 | 拖放命中与系统剪贴板同属输入适配器 | 只用「添加文件」按钮 |
| 多条待处理队列（badge + 列表） | 不必新控件；缺的是 `Tabs`/`List` 上的 overflow badge 模式 | 若变成通用「inbox strip」再升框架 | 一次只投影当前 pending |
| 检查器工具窗标签（Problems / Todo / Browser） | Dock pane 标题条 + tab；部分已在 `DockPanel` | 应用不该自绘第二套 tool window chrome | 第一批：单表面 + 关闭。后续用 Dock |
| 可聚焦分区环（F6 在侧栏/编辑器/终端间跳） | `Workspace` 焦点环 API | 分区焦点属于壳 | 继续单焦点控件 |
| 面包屑 | 标题栏槽位 | 应用手写 `Text` 面包屑 | 继续手写短面包屑 | 若多产品需要，再升 `Breadcrumb` |
| Agent 补丁 diff / merge | 无 | Cursor 式行内 diff 属于编辑器平台 | 时间线用 markdown 摘要 | `DiffView`：hunk、接受/拒绝，buffer 仍由应用拥有 |

| 原生内容区域 | 本地联调已有 `NativeContent`、`NativeContentRegion`、`WindowsComposition` | 正式 pin 尚未发布裁剪、可见性、焦点和合成宿主合同 | 平台宿主暂依赖本地联调，正式构建仍阻塞 |

## 视图层重做补齐的接口（NanaUI `150bd172e`）

| 接口 | 用途 |
| --- | --- |
| `Toast::timeout(Duration)` | 到时发出 `ToastDismissed`。由组件动画计时，只唤醒宿主一次 |
| `PointerHoverChanged` | 指针进出节点子树，只发给挂了处理函数的节点。用于悬停露出消息操作 |
| `DiffView::review_actions(false)` | 只读审阅；增删行按语义色着色 |
| `Button::content_align` | 列表行按钮内容左对齐 |
| `Spinner::label_visible(false)` | 侧栏运行指示只画转圈，可访问名保留 |
| `Dropdown::bare_trigger(true)` | Composer 工具条里的模型、推理强度用无底色触发器 |
| Markdown 代码块面板 | 围栏代码画成带内边距的面板，不再逐段洗色 |

随后补齐（NanaUI `b57ccd92d`）：

| 接口 | 用途 |
| --- | --- |
| `FocusWithinChanged` | 键盘焦点进出节点子树，规则同 `PointerHoverChanged`。监听者正在更新时延后送达。用于让悬停露出的消息操作也能被 Tab 到 |
| `UiWorld::text_selection_bounds` | `NativeMarkdown` / `SelectableRichText` 选区在窗口里的外接矩形，计入滚动和变换。用于把选区工具条锚在选区上 |

不再需要的：
- 按光标锚定的补全弹层：Composer 补全改为贴着输入卡浮出，见 `desktop-interaction-redesign.md`。
- `ScrollView` 原生标记：滚动地图留在应用侧，是可 Tab 的按钮。

仍缺（NanaUI `b701d633a` 实测确认）：
- `Dropdown` 宽度设为 `Shrink` 时只按文字测量，没算下拉箭头，文字会被截断。Composer 工具条里的模型和推理强度下拉只能定宽，文字和箭头之间留白偏大。
- `SidebarRow` 在 pin `b701d633` 上默认使用 `RowToolsRest::Yield` 时，静止态 `visible_tools()` 返回 `None` 使传给 `ListItem` 的 `slots.trailing` 为 `None`，但 `tools` 节点仍留在 `node.children` 中，导致 `ListItem::has_body_children_with` 误判为自定义 body 并清空行标签。应用侧对带 `.tools(...)` 的 `SidebarRow` 显式传 `.tools_rest(RowToolsRest::Reserve)` 绕过。
- **`DesktopShell` 缺失折叠动画时钟驱动**：`DesktopShell` 虽持有 `WorkspaceModel`，但内部不自动泵送 `WorkspaceModel::animation_sample`，调用 `WorkspaceMutation::SetRegionCollapsed` 不会推进折叠动画。当前应用继续使用 `SetRegionVisible(RegionId::*, visible)`。
- **`ToastParts` 未暴露关闭按钮句柄**：`Toast` 在内部构造关闭按钮，但未提供公开句柄或 `.close_button(...)` slot，导致测试/调试无法将 `target_ids::TOAST_DISMISS` 直接绑定到 `Toast` 的关闭按钮实体。
- **`HostTextureRegistry` 与运行时动态 PNG 截屏**：`HostTexture::new(&GpuTexture)` 要求调用方持有 NanaUI 内部 WGPU 设备创建的 `GpuTexture`，而 `ApplicationState` 不向应用暴露 `wgpu::Device` 或 CPU 像素/PNG 上传接口（如 `HostTexture::from_rgba`），且 `Thumbnail` 按列表行 `ControlSize` 固定高度。因此浏览器面板的动态 PNG 文件截屏预览（`panels/browser_view.rs`）继续使用 `SnapshotImagePainter` 配合缓存的 data URI 调用 `PaintContext::image`。
- **`FindReplaceBar::new()` 未设 `DisplaySpec::Flex`**：`FindReplaceBar::new()` 在 `layout` 上仅设了 `direction = FlexDirection::Column` 而未设置 `display = DisplaySpec::Flex`，导致折叠态仅含“查找替换”按钮时容器仍处于 Block 布局并忽略 `align_items`，使窄宽度按钮被拉伸至全宽且文字居中。应用侧在构造 `FindReplaceBar` 后显式补齐 `layout.display = Some(DisplaySpec::Flex)` 与 `layout.align_items = AlignSpec::Start` 绕过。

## 下沉评审补充（NanaUI `d404e9314`）

对照 `apps/desktop` 与 `crates/lilia-platform` 的自建实现后，下列能力不含产品语义，其他 NanaUI 应用会原样重写，应由 NanaUI 提供。依据是在该 pin 的源码与文档中检索不到对应入口。

| 优先 | 能力 | Lilia 现状 | NanaUI 现状 | 建议 API |
| --- | --- | --- | --- | --- |
| 1 | 稳定调试目标 ID 与实窗调试会话 | `target_ids.rs` 的 `TargetRegistry` / `bind_target` 把语义 ID 映射到 `StableNodeId`；`agent_debug.rs` 在实窗上做点击、输入、观察 | devtools 协议 `Target` 已有 `agent_id` 选择器，但 runtime 没有给 Rust 视图挂 ID 的入口；`AgentSession` 只有离屏实现 | `El::agent_id(..)` 写入 runtime 可查询的索引；devtools 提供可接入 `run_runtime` 实窗的 `AgentSession`，应用只保留产品专属命令 |
| 2 | 嵌入式输入框与圆形图标按钮 | `panels/mod.rs` 的 `flatten_composer_textarea` 逐字段清除 `TextArea` 的边框、悬停、聚焦和禁用态样式；`composer_send_button` 手改尺寸、圆角和内边距 | `Dropdown::bare_trigger` 是唯一的无底色变体 | `TextArea::bare(true)`；`IconButton::shape(Round)` |
| 3 | 悬停或聚焦时露出操作 | `timeline_row.rs` 的 `Reveal` 用 `PointerHoverChanged` 与 `FocusWithinChanged` 两个信号控制透明度，保留布局占位 | 只有 `SidebarRow` / `ListItem` 的 `RowToolsRest` | 任意容器可用的 `El::reveal_within(RowToolsRest::Reserve)` |
| 4 | 终端调色板 | `terminal_view.rs` 自带 16 色浅/深表与 xterm 256 色换算 | `TerminalCell` 只接受 RGBA | `TerminalCell` 接受索引色，`TerminalView` 按主题解析；或公开 `TerminalPalette::for_appearance` |
| 5 | 统一 diff 头解析 | `diff_view.rs` 从 `@@ -a,b +c,d @@` 推算每行行号 | `DiffLine::{added,removed,context}` 要求调用方给行号 | `DiffHunk::from_unified(header, lines)` |
| 6 | LSP 坐标转字节区间 | `files_view.rs` 的 `lsp_position_to_byte_span` 把 UTF-16 行列转成字节偏移 | `TextDiagnosticSpan` 只接受字节偏移 | `TextDiagnosticSpan::at_utf16_position(text, line, column)` |
| 7 | 可收缩填充预设 | `min_width Px(0.0)` 在面板层出现一百多次；`vertical_fill_scroll` 被七个面板共用 | `flex_shrink` 缺省为 0，`Stack::fill_*` 之外的容器都要手写 | `ScrollView::fill(axes)`；`Stack` 上的 `.shrinkable()` 一次写全 `min_width` 与 `flex_shrink` |
| 8 | 桌面单实例、防休眠、打开外部链接 | `lilia-platform` 的 `launcher.rs` 与 `power.rs` | 移动端有 `set_keep_screen_awake`，桌面端只有 `reveal_in_file_manager` | `nana-window` 提供单实例守卫与启动参数转发、桌面防休眠、`open_external` |

平台层改用 NanaUI 托盘、文件对话框、剪贴板和窗口几何持久化后新暴露的缺口：

- **应用拿不到窗口正在用的剪贴板实例**：`HostServices` 只传给输入路由，`AppContext` 与 `RuntimeProgramContext` 都没有入口。应用侧在 `apps/desktop/src/clipboard.rs` 另持一个 `native_shared_clipboard()`。建议 `RuntimeProgramContext::clipboard()`。
- **Windows 剪贴板不读位图格式**：后端只在存在已注册的 `PNG` 格式时给出图片，不读 `CF_DIB` / `CF_DIBV5` / `CF_BITMAP`；macOS 同样跳过仅 TIFF 的内容。只放位图的来源无法粘贴为附件。Windows 一侧已由 NanaUI `bb5f3c74c` 补上位图转 `image/png` / `image/rgba8`，Lilia 已推进到该 pin；macOS 的 TIFF 仍缺。
- **托盘菜单选择没有专属回流通道**：选中的 id 进入与原生菜单栏共用的进程级队列，由 `take_menu_activations()` 取出。应用若同时有菜单栏，必须自己做统一分发。建议托盘事件走 `ApplicationState` 钩子或独立队列。
- **最大化状态的恢复有前提**：窗口从未移动或缩放就最大化时，下次启动不会恢复最大化。

## 第一批对 Lilia 的约束

1. 新容器用 `Stack` 预设，不手写 `LayoutStyle` 布局字段。
2. 边框必须 `outline(role, width)`。
3. 浮层只用已有 overlay 控件，不绝对定位。
4. 不在 app 里实现 Dock 算法、终端仿真或代码编辑器。
5. 真缺口只记录在本文件，不在 UI 上放「即将推出」。

## 建议提交给 NanaUI 的优先序

1. **TextEditor gutter/diagnostics** — 挡住文件页。
2. **TerminalView** — 挡住终端页。
3. **DropTarget** — 挡住 Composer 拖入文件。
4. **DiffView** — 挡住 Agent 补丁审阅。
5. **StatusBar 槽** — 体验，可后做。

应用侧先修、不必等 NanaUI 的：`Stack` 替换新容器（pending/检查器顶栏已做）、菜单锚定槽而不是 `(420, 48)`（行菜单已改为按 more 按钮布局盒 / 右键光标点锚定，配合 `ContextMenu::place_in` 视口钳制）、对话与 IAB 检查器 `EmptyState`（已做）、图标 `IconButton::with_tooltip`、时间线 `materialize_virtual_list`（已做）。

Lilia 已使用 NanaUI 的 `IconButton::with_tooltip`、侧栏 `ReorderList` + `ReorderItem::tools`、`sidebar_row_tool_button` 行级工具构造器、`Icon::More` 目录项、`Icon::from_data` 宿主图标扩展、行工具槽统一承担图标列对齐（按钮簇间隔回归宿主 gap）、`ReorderListEvent::Secondary`（行表面 `pointer_events: none`，行体右键由 `secondary_press_at` 冒泡解析到行并发事件，`x`/`y` 为窗口坐标可直接作菜单锚点）。这些能力随当前正式 pin 或本地联调 checkout 的实际状态分别记录，不能将未发布接口写成可获取版本。

每条提案应对 NanaUI：现有类型、缺的方法/事件、应用侧绕过、以及一个最小 example。
