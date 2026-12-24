# 功能状态

以下按当前可交付能力列出。已勾选项目表示可作为用户功能使用；未勾选项目表示目标能力尚有关键闭环待补齐。

## 共通 Agent 能力（Mutsuki / Lilia 协议）

- [x] Native AgentKit 执行：对话 turn 经 LiliaCore → Mutsuki Agent Wire / AgentKit，不再直连 Claude Code / Codex 官方产品。
- [x] 权限模式：按执行风险选择完全访问、询问、只读等执行范围（对齐 Mutsuki `permission_mode`）。
- [x] Todo 展示：展示 Agent 当前任务清单和执行进度。
- [x] 长驻进程：代理可以启动开发服务器等进程，继续工作时读取输出，用户可随时停止。
- [x] 命令隔离（Linux、macOS）：可限制代理命令只能修改工作区，并控制能否访问网络。
- [x] 后台子代理：主会话可并行委派、等待和续发消息，子代理的权限请求在会话内处理。
- [x] 过程时间线：区分并展示 Agent 的思考、命令、工具调用、文件变更和回复（AgentKit 事件投影）。
- [x] 关键节点跳转：在滚动条中高亮关键节点，并支持快速跳转。
- [x] 非打断交互切换：将权限请求、Agent 提问和计划确认收进待处理区，不抢占输入框。
- [x] 引导功能：提供优先级操作队列，让用户消息和插件行为进入统一引导队列。
- [x] MCP / 共享服务接入：经 AgentKit plugin 与 shared services 发现 MCP、Git、代码索引、LSP、Memory 等能力。
- [x] 统一交互协议：计划确认、工具确认和 Agent 提问使用 Lilia 中性 interaction 契约。
- [x] 统一 Lilia 协议：界面层只暴露 Lilia workflow / runtime command；实现层由 Mutsuki 兑现。
- [ ] 内置工作流类型：契约已定义 `ChatWorkflow`，桌面端尚无选择入口。
- [x] 智能模型选择：根据工作流、计划模式、上下文规模自动选择模型级别与思考强度，发送前可手动覆盖。
- [x] 文件上下文：支持通过 `@` 提及文件、目录和图片等上下文。
- [x] 会话变更：按本会话、上一轮或整个仓库查看差异，可在差异行留言后一起发给代理。
- [x] 本轮结果：有改动的回合结束时显示文件增删、测试结果和剩余待办，可查看变更或撤销本轮。
- [x] 未保存文件保护：编辑器中有未保存修改的文件，代理的文件工具不会写入；终端命令不受此限制，造成的冲突会在编辑器中提示。
- [x] 附带编辑器内容：发消息时附带文件面板中当前打开的文件、选中的行和未保存的修改，输入框上方逐个列出，可以移除；移除只对这一条消息生效。排队的消息附带入队时的内容，重新生成时沿用原来的内容。内容过长时只附带文件名和行号，`.env`、私钥等凭据文件和被 Git 忽略的文件不会附带。
- [x] 提交：选择文件并提交，默认选中本会话的文件。
- [x] 独立工作树：会话可在单独的工作树和分支中工作，完成后合入来源分支，或推送并通过 `gh` 创建 PR。
- [x] 本机浏览器：代理可操作 Edge、Chrome 或 Chromium，用户可随时接管；上传、下载和新窗口由用户决定。
- [x] 斜杠命令：支持 `/` 命令面板、内置命令和 `.lilia/commands` 项目命令；结果回写任务 timeline。
- [x] 费用上限：可为会话和定时任务的单次运行设置上限（需模型价格已知）。
- [x] 备用服务：模型服务不可用时改用指定的备用服务。
- [x] Native 凭据：OpenAI-compatible / Anthropic Messages / Gemini 等 LLM API Key 登录、导入与诊断。
- [x] 模型协议适配：OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 与 Gemini（**不是**官方 Agent CLI）。

## LiliaCode 特色功能

- [x] 项目级管理：打开本地项目，支持重命名、置顶、归档与删除；克隆 GitHub 项目与项目总览尚无界面。
- [x] 任务主对象：对话以 Task 持久化（Agent session 对用户隐形），归属项目或默认工作区，支持归档、置顶和排序。
- [ ] 任务树：父子关系与依赖已有存储，桌面端尚无界面。
- [ ] 内置 Lilia 工作流类型：契约以 `lilia_task_workflow.kind` 路由，桌面端尚未接入。
- [ ] 自动编排：已具备 automation 执行框架；多 Agent 调度与策略闭环目标阶段为 `v2.0`。
- [ ] 插件系统（部分）：官方 Claude/Codex 扩展管理已移除；AgentKit 原生 MCP / Skill / Hook 管理面仍在迭代。
- [x] Memory：支持手动保存用户级和项目级记忆，并在会话启动时按 Layer 1 基线注入。
- [ ] Roadmap / Milestone：里程碑已有存储，桌面端尚无路线图页面。
- [ ] 辅助 Agent：会话内低成本辅助 Agent 目标阶段为 `v2.0`。
- [x] 内置 Lilia 协议：运行时只保留 `native-agentkit` 单一产品后端路径。

## Android Remote Beta

- [x] 实验性 companion：PC HTTP bridge、配对、任务收件箱、timeline、composer 与关键交互；局域网连接加密并校验电脑身份，可发现附近的电脑。
- [ ] 稳定远控与完整发布回归：不在当前 `v1.0` 承诺范围内。
