# 产品定位

LiliaCode 是一个人带多个代理做项目的本地工作台：交代事情、并行推进、验收成果、合入代码。它只面向个人开发者，不提供多人协作。

LiliaCode 不是把外部 Agent 官方 CLI 包进聊天窗口。它在 **Mutsuki 实现的 Lilia 自有协议** 之上，组织项目、会话、任务、权限和执行过程。

- **会话** 是与代理的一段对话，也是日常工作的入口。
- **任务** 是要完成的一件事，由用户管理状态。任务可以没有会话，也可以有多个会话。
- **里程碑** 把一组任务归到同一个目标和日期。

任务与会话已分开。任务依赖、里程碑和部分验收流程仍在实施，当前可用能力见[功能状态](features.md)，范围与顺序见 [v1.0 产品计划](../design/v1-product-plan.md)。

## Lilia 系列

Lilia 是面向高 Agent 协同的工具链应用系列。系列目标是把不同执行环境和工程工作流接入同一套可观察、可调度、可恢复的本地工作台。

LiliaCode 聚焦代码工程场景。同系列应用可以继续围绕其他高协同 Agent 工作流扩展，并共享项目状态、任务主对象、插件化能力和人机协作边界等基础理念。

## Agent 核心（三层）

| 层 | 说明 |
| --- | --- |
| **Lilia Protocol** | 高层对话指令：`ChatWorkflow`、`ChatRuntimeCommand`、交互与 timeline（`crates/lilia-contracts`） |
| **Model** | 模型目录、管理器与分流器；按角色预设组 / tier 路由本轮模型 |
| **Provider** | LLM 提供方与连接实现（凭据、端点、协议 Adapter）；不是官方 Agent 产品 |
| LiliaCore / 防腐层 | 会话与 Agent session 的绑定、profile 装配、Agent Wire、事件投影 |
| Mutsuki AgentKit | session / turn / approval / plugin / model gateway 的唯一实现 |

详细边界见 [Provider · Model · Lilia Protocol 架构](../design/lilia-agent-interface.md) 与 [Mutsuki 依赖 pin](../design/mutsuki-dependency-pin.md)。

## 核心差异

| 能力 | 说明 |
| --- | --- |
| 对话为主线 | 从对话交代和推进工作；任务与里程碑用于安排，不要求每次提问都建立任务。 |
| 本地工程状态 | 记录项目、任务、待办、过程和关键交互，便于恢复和继续推进。 |
| 过程可观察 | 用时间线呈现 Agent 的思考、工具调用、命令执行、文件变更和最终回复。 |
| 非打断交互 | 权限请求、计划确认和 Agent 提问可以进入待处理区，减少对输入流的打断。 |
| 以验收收尾 | 按会话查看改动、提出修改，再提交或合入（v1.0 实施中）。 |

## 存储边界

LiliaCode 维护自己的项目、会话、任务与本地时间线。  
AgentKit session / checkpoint 由 Mutsuki 语义拥有；产品仅保存 `AgentSessionBinding` 等挂钩，不复制官方 CLI 历史格式，也不再提供 Claude / Codex 历史导入工具。
