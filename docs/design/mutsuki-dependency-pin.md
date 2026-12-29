# Mutsuki 依赖：PATH / GIT 切换

LiliaCode 通过根 `Cargo.toml` 的 `[workspace.dependencies]` 统一 pin Host + AgentKit。
所有 `mutsuki-*` 条目必须使用同一模式与同一 revision，禁止混用 path / git。

远端仓库：`https://github.com/sena-nana/Mutsuki.git`（本地 checkout 目录名可能仍为 `MutsukiCore/`）。

## 当前默认：GIT 模式

当前 revision 以根 `Cargo.toml` 为准，本文不重复记录：

```toml
mutsuki-agent-bundle = { git = "https://github.com/sena-nana/Mutsuki.git", rev = "<完整 40 位提交>", package = "mutsuki-agent-bundle" }
# …其余 mutsuki-* 同一 git + rev…
```

验证：

```bash
cargo xtask pin-check --upstream
cargo xtask verify
```

`--upstream` 需要网络，检查 pin 的提交是否在上游 `main` 上；`verify` 不做这项检查，可离线运行。

用途：可提交 / CI / Release；与远端 Mutsuki `main` 对齐。

## PATH 模式（本地 sibling，联调临时）

前提：仓库布局为

```text
Documents/workspace/
  LiliaCode/
  MutsukiCore/
```

需要联调尚未 push 的 Mutsuki 改动时：

1. 将根 `Cargo.toml` 中全部 `mutsuki-*` 从 `git` + `rev` 改为 `path = "../MutsukiCore/..."`。
2. 更新 `Cargo.lock`。
3. 再跑上节验证命令。

示例：

```toml
mutsuki-agent-adapter-anthropic = { path = "../MutsukiCore/kits/agent/crates/mutsuki-agent-adapter-anthropic" }
mutsuki-agent-bundle = { path = "../MutsukiCore/kits/agent/crates/mutsuki-agent-bundle" }
# …其余 mutsuki-* 同目录 sibling path…
```

联调结束后务必切回 GIT pin，勿将 PATH 模式提交为默认。

## 切回 / 更新 GIT pin 检查清单

- [ ] 全部 `mutsuki-*` 同一模式（全 path 或全同一 git rev）
- [ ] 目标 crate 已在远端 `Mutsuki` revision 的 workspace 成员中
- [ ] `cargo xtask pin-check --upstream` 通过
- [ ] `cargo metadata --locked` / 相关 `cargo test` 通过
- [ ] 未把本地 secret、临时 endpoint 写进提交
