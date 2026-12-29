# NanaUI 依赖升级规则

当前使用的提交以仓库根 `Cargo.toml` 的 `[workspace.dependencies]` 为准，其他文档不重复记录。全部 `nana-ui*` 条目使用同一 Git 仓库和同一个完整 40 位提交，各 crate 只写 `workspace = true`。

## 何时可以升级

- 有明确需要：LiliaCode 要用的能力或修复已进入 NanaUI，或需要跟上不兼容改动。不为追新而升级。
- 目标提交已在 NanaUI 的 `main` 上。分支上的提交可能在合并或删除分支后消失，之后无法重新构建旧版本，因此不能进入 LiliaCode 的 `main`。
- 联调尚未发布的 NanaUI 改动时，可在本机用临时的 `[patch]` 或 `path`，不提交这些改动和随之变化的 `Cargo.lock`。

## 一起更新

1. 根 `Cargo.toml` 中全部 `nana-ui*` 的 `rev`，以及 `Cargo.lock`。锁文件中的 `wgpu` 应只有一个版本。
2. 新版本改变或弃用的写法，以及它已经补齐、应用不再需要的绕过代码。
3. [NanaUI API 缺口提案](nanaui-api-gaps.md)：移除已补齐的条目，补上新发现的缺口。
4. 布局或渲染约定有变化时，更新根 `AGENTS.md` 的「UI 布局与边框参考」和 `lilia-app-design` Skill。

升级单独提交；适配改动只包含让应用在新版本上正确工作所需的部分。

## 验证

```bash
cargo xtask pin-check --upstream
cargo xtask verify
cargo xtask agent-debug
```

- `pin-check` 检查提交是否固定、一致并与锁文件相符，可离线运行，`verify` 已包含它。
- `pin-check --upstream` 需要网络，另外检查每个 Git 依赖的提交是否在上游 `main` 上，不在时列出对应仓库和提交。CI 会运行这项检查。
- `agent-debug` 的截图要实际查看：NanaUI 的布局和绘制变化不一定使测试失败。
- 渲染、滚动或动画路径有变化时，再运行 `cargo xtask performance`。
