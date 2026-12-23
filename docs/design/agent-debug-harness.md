# Native Agent Debug & Performance Harness (v2)

## 目标

Agent Debug 为正式 NanaUI/WGPU 桌面（`apps/desktop`）提供开发态结构化观察、控件操作与帧耗时探测入口。它验证真实窗口、WGPU 渲染管线、响应式 `Store` 状态与产品持久化行为，不用于生产发布，也不依赖浏览器自动化。

## `lilia-agent-debug-v2` 协议与编译期门禁

- **调试门禁（`#[cfg(debug_assertions)]` 与 `[dev-dependencies]`）**：
  - `apps/desktop/src/lib.rs` 仅在 `#[cfg(debug_assertions)]` 下导出 `pub mod agent_debug;`；`apps/desktop/src/view.rs` 仅在调试构建下包含 `DesktopMessage::AgentDebug`；`apps/desktop/src/app.rs` 仅在调试构建下调用 `agent_debug::maybe_start_listener`、`handle_debug_envelope` 以及 `presented` 中的 `PendingFrameProbe` 完成逻辑。
  - 离屏调试宿主 `apps/desktop/examples/agent_debug_offscreen.rs` 仅在 `#[cfg(debug_assertions)]` 下启用，且 `nana-ui-devtools` 仅作为 `apps/desktop/Cargo.toml` 的 `[dev-dependencies]` 接入，不进入正式桌面运行路径。
  - Release 构建（`cargo build --locked --release -p lilia-desktop`）完全剥离调试监听、帧探针与 `LILIA_AGENT_DEBUG` 相关逻辑；`target/release/liliacode.exe` 与 `target/release/liliacode_host.dll` 中均不得出现 `"LILIA_AGENT_DEBUG"` 字节。
- **本地 TCP 传输**：
  - 桌面或离屏调试宿主在 `LILIA_AGENT_DEBUG=1` 时监听本地 TCP（默认 `127.0.0.1:0`，可通过 `LILIA_AGENT_DEBUG_ADDR` 覆盖），并将实际绑定地址写入 `LILIA_AGENT_DEBUG_READY` 指定路径；离屏宿主同时接收 `LILIA_AGENT_DEBUG_OFFSCREEN=1` 以避免重复启动主循环 TCP 监听线程。
  - 采用单行 JSON 请求/响应协议（10s/30s 请求超时），所有状态与 UI 操作均直接驱动 `RuntimeApplication<LiliaDesktopApp>` 主窗口文档与响应式 `Store`。
- **支持命令**：
  - `observe`：返回 `"protocol": "lilia-agent-debug-v2"` 与产品观测快照 `observation`（含 `activeMode`、`activeTab`、`theme`、`activeProjectId`、`activeTaskId`、`projectCount`、`taskCount`、`messageCount`、`timelineEventCount`、`pendingApprovalCount`、`providerReady`、`cacheHitLabel`、`draftLength`、`inspectorVisible`、`inspectorWidthPx`、`browserAvailable`、`browserTabCount`、`remoteHostEnabled`、`remoteState`、`remotePairingActive`、`remoteDeviceCount`、`pluginCount`、`runtimeScopeCount`、`statusText`、`errors`）。
  - `ui-snapshot`：从当前 `WorkbenchStore` 读取活跃控件列表 `snapshot.targets`（每项包含 `id`、`kind`、`visible`、`enabled`）。
  - `ui-click`：校验 `targetId` 在 `live_snapshot_targets` 中存在且 `enabled == true` 后，分派至对应 `LiliaDesktopApp` / `AppContext` 业务方法执行并返回更新后的 `observation`；不按坐标猜测控件。
  - `ui-input`：仅接受 `lilia.task-session.composer.input`（且当前处于 `conversation` 页签），写入 `draft_prompt` 并执行 `cx.flush_reactive()` 后返回 `observation`。
  - `ui-input-frame` / `resize-panel-frame`：分别更新 Composer 草稿或调整 Inspector 宽度（`extent` 为字符串浮点数），在离屏宿主中推进重绘、`turn_until_quiescent` 与 `HeadlessHost::screenshot` 渲染主窗口后返回含 `durationMs` 的响应（在窗口宿主中于 `presented` 回调完成 `PendingFrameProbe`），用于测量端到端渲染帧耗时。
  - `capture`：离屏宿主将主窗口 `WindowId::PRIMARY` 经 `HeadlessHost::screenshot_png` 渲染并保存至请求指定 `path`，同时返回 `width`、`height`、`uniqueColors`、`nonclearRatio`、`nonBackgroundPixels`、`meanLuminance` 等像素统计。
  - `set-theme`：切换 `light` / `dark` 主题并返回 `observation`。
  - `quit`：干净退出宿主循环并确保标准输出/错误日志刷盘。

## 稳定功能路径 Target IDs

`apps/desktop/src/target_ids.rs` 定义 v2 工作台的稳定功能路径标识符（在 Release 与 Debug 构建中均作为纯常量/映射供视图与测试共享）：

| 类别 | Target ID / 前缀 |
| --- | --- |
| 工作台 7 个页签 | `lilia.workbench.tab.{conversation,diff,terminal,subagents,browser,plugins,settings}` |
| 4 种 Mode Profile | `lilia.workbench.mode.{standard,code,minimal,creator}` |
| 明暗主题 | `lilia.workbench.theme.{light,dark}` |
| 项目与任务导航 | `lilia.workbench.new-task`、`lilia.project.<project_id>`、`lilia.task.<task_id>` |
| 对话与 Inspector | `lilia.task-session.{timeline,composer.input,composer.send,inspector,inspector.toggle}` |
| Diff / Plugins | `lilia.diff.refresh`、`lilia.plugins.{refresh,scaffold}` |
| Settings 与远控 | `lilia.settings.provider.save`、`lilia.settings.remote.{toggle,start-pairing,cancel-pairing}`、`lilia.settings.remote.revoke.<device_id>` |
| 浏览器托管 | `lilia.browser.{takeover,resume,close}.<tab_id>` |
| 非打断审批 | `lilia.approval.{approve,deny}.<action_id>` |

## 运行命令与窗口捕获策略

从仓库根目录执行：

```bash
cargo xtask agent-debug
cargo xtask agent-debug --no-capture
cargo xtask agent-debug --matrix

cargo xtask performance
cargo xtask performance --no-capture

cargo xtask screenshot --matrix
```

### `HeadlessHost` 离屏 WGPU 渲染与捕获策略

- `cargo xtask agent-debug`、`cargo xtask agent-debug --matrix` 与 `cargo xtask performance` 均构建并启动 `apps/desktop/examples/agent_debug_offscreen.rs`（`cargo build --locked -p lilia-desktop --example agent_debug_offscreen`）。
- 离屏宿主遵循 NanaUI 单 `Device` / 单 `Queue` 渲染合同：通过 `OffscreenSnapshots::new()` 获取唯一 GPU 上下文并装配 `nana_ui_devtools::headless::HeadlessHost<RuntimeApplication<LiliaDesktopApp>>`，不创建第二套 WGPU `Device`/`Queue`，也不在正式发布路径引入 CPU 回读。
- 所有视觉截图均由 `Session::capture` 经 TCP 发送 `{"command": "capture", "path": "..."}` 驱动 `HeadlessHost::screenshot_png` 离屏渲染并保存 PNG，随后由 xtask 校验文件非空、通过 `validate_capture_content` 验证像素内容非空白/非单色，并将响应中的像素统计写入对应 `*.window.json`。
- 因此，在隔离沙箱桌面（如 Windows `exebox-*`）或无交互窗口会话下也可直接采集真实 WGPU 渲染 PNG，无需 Win32 `PrintWindow` / `OpenInputDesktop` 检查、无需 macOS `screencapture` 权限，也绝不修改任何 Windows ACL 或安全权限。

### `--no-capture` 模式

- 传入 `--no-capture` 时，`cargo xtask agent-debug --no-capture` 与 `cargo xtask performance --no-capture` 跳过每步 `capture` PNG 落盘与像素内容校验，但仍完整运行 `agent_debug_offscreen` 进程、执行全部控件点击/输入/主题切换/状态断言/帧探针与 secret canary 扫描。
- `summary.json` 与 `performance.json` 均记录 `"renderMode": "offscreen-wgpu"`，并按是否采集截图记录 `"visualEvidence": "captured-offscreen"`（默认模式）或 `"visualEvidence": "not_collected"`（`--no-capture`）。
- 独立面板/外壳多尺寸快照回归仍可通过 `cargo xtask screenshot --matrix` 运行（调用 `apps/desktop` 的 `product_shell_paints_offscreen` 测试与 `nana-ui-devtools` GPU `OffscreenSnapshots`），产出 `960x600` / `1440x900` 明暗双主题共 4 张 PNG。

## 源码指纹与二进制一致性验证

xtask 在构建前后通过完整 `cargo metadata --locked --format-version 1` 与本地 NanaUI 路径指纹校验构建一致性，并将结果写入每次运行的 artifact 目录：

- `source.json`：记录当前 Git revision、工作区状态、NanaUI 本地 patch 状态及构建前后源码指纹（若构建期间源码变化则返回 `source_changed_during_build`）。
- `build-artifact.json` & `runtime-artifact-verified.json`：记录构建可执行文件（`agent_debug_offscreen.exe`）路径与 `executableSha256`。由于 `agent_debug_offscreen` 静态链接 `liliacode_host`（`rlib`）而非动态加载 `cdylib`，`hostLibrary` 字段为可选（记录为 `null`）；对于动态加载的桌面启动器（`liliacode`），仍强制要求并校验相邻 `liliacode_host` 动态库的 `sha256`。
- 多轮运行（`--matrix` 与 `performance` 5 次冷启动）通过 `verify_same_binary` 核对 `executableSha256`（及存在时的 `hostLibrary.sha256`）一致，否则报 `debug_binary_changed`。

## `agent-debug` 验收流程与产物

每次运行在隔离的 `LILIA_HOME`（`agent-debug-runs/lilia-agent-debug-<timestamp>/home/`）下启动 `agent_debug_offscreen` 进程，并写入：

- `observe.json`、`ui-before.json`、`desktop.png`：初始 `observe`（校验 `protocol == "lilia-agent-debug-v2"`）、初始 `ui-snapshot` 与初始离屏 WGPU 渲染截图。
- `task-created.json`：点击 `lilia.workbench.new-task` 验证 `taskCount >= 1` 与 `projectCount >= 1`。
- `modes.json`：依次点击 `lilia.workbench.mode.{code,creator,standard}` 并校验 `activeMode`。
- `tab-{conversation,diff,terminal,subagents,browser,plugins,settings}.json` 与配对 `tab-*.png`：遍历全部 7 个工作台页签并断言各页签必选 target 出现在 `ui-snapshot` 中，且离屏截图通过非空/非单色校验。
- `remote.json`：在 Settings 页签点击 `lilia.settings.remote.toggle`、`lilia.settings.remote.start-pairing`、`lilia.settings.remote.cancel-pairing` 并核对 `remoteHostEnabled` 与 `remotePairingActive`。
- `composer.json`：切回 `conversation` 页签后向 `lilia.task-session.composer.input` 注入多行中文草稿（`"中文草稿\n第二行"`）并验证 `draftLength > 0`。
- `task-light.json`、`task-dark.json` 与配对 `task-light.png`、`task-dark.png`：通过 `set-theme` 验证明暗主题切换，并断言 `task-light.png` 与 `task-dark.png` 字节不一致，证明主题切换真实改变渲染像素。
- `errors.json`：最终 `observe` 检查 `observation.errors` 为空数组。
- `secret-canary.json`：离屏宿主进程干净 `quit` 后，注入的 `LILIA_AGENT_DEBUG_SECRET_CANARY`（`sk-lilia-v2-secret-canary-9f8e7d6c`）不得出现在任何 `.json` 产物及 `desktop.stdout.log` / `desktop.stderr.log` 中。
- `summary.json`：汇总 `ok`、`passed`、`protocol: "lilia-agent-debug-v2"`、`interactionPath: "mounted-runtime-control"`、`renderMode: "offscreen-wgpu"`、`visualEvidence`（`"captured-offscreen"` 或 `"not_collected"`）。

## `performance` 基准流程、Fixture 与绝对阈值

- **Fixture 定义与播种**：
  - `tests/desktop/performance-v2.json` 定义固定 v2 语料契约：`schemaVersion: 2`、`fixtureId: "v2-perf"`、`projectId: "v2-perf-project"`、`taskId: "v2-perf-task"`、`bindingId: "v2-perf-binding"`、`sessionId: "v2-perf-session"`、`events: 1000`。
  - `xtask/src/performance.rs` 在首轮启动前调用 `cargo run --locked --quiet -p lilia-desktop --example performance_fixture_v2 -- --home <home> --events 1000` 写入 1,000 条持久化会话事件（500 轮 `user_message` + `final_response`）并校验 `conversation_trajectory` 与 `SqliteSessionPersistence`。
- **测量项与默认绝对门禁（写入 `agent-debug-runs/lilia-performance-<timestamp>/performance.json`，`schemaVersion: 2`）**：
  1. `thousandTimelineReadyMs`（阈值 `<= 30000.0` ms）：点击 `lilia.project.v2-perf-project` 与 `lilia.task.v2-perf-task` 至 `timelineEventCount == 1000` 的耗时。
  2. `composerFrameP95Ms`（阈值 `<= 100.0` ms）：30 次串行 `ui-input-frame` 探测的 P95 帧耗时（含离屏 WGPU 渲染帧）。
  3. `panelResizeFrameP95Ms`（阈值 `<= 100.0` ms）：展开 Inspector 后 30 次串行 `resize-panel-frame`（`368` / `352` 交替）探测的 P95 帧耗时（含离屏 WGPU 渲染帧）。
  4. `performance.png`（默认采集）：通过 `Session::capture` 采集并验证性能态主窗口离屏 WGPU 渲染截图；`performance.json` 记录 `renderMode: "offscreen-wgpu"` 与 `visualEvidence: "captured-offscreen"`（`--no-capture` 时为 `"not_collected"`）。
  5. `idleCpuPercent`（阈值 `<= 10.0`%）与 `idleRssBytes`（阈值 `<= 1073741824` bytes / 1 GiB）：静置 5s 后进行 1s 主进程 CPU 与工作集采样。
  6. `processStartupReadyP95Ms`（阈值 `<= 15000.0` ms）：5 次独立冷进程启动至 debug ready 文件就绪的 P95 耗时（校验 `verify_same_binary`，且前一次进程退出后才启动下一次）。
- 上述门禁可通过 `LILIA_PERFORMANCE_COLD_START_P95_MS`、`LILIA_PERFORMANCE_FRAME_P95_MS`、`LILIA_PERFORMANCE_TIMELINE_MS`、`LILIA_PERFORMANCE_IDLE_CPU_PERCENT`、`LILIA_PERFORMANCE_IDLE_RSS_BYTES` 覆盖。
