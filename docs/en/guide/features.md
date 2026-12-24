# Feature Status

Checked items are currently usable as user-facing features. Unchecked items still need critical product loops.

## Shared Agent Capabilities (Mutsuki / Lilia protocol)

- [x] Native AgentKit execution: conversation turns go LiliaCore → Mutsuki Agent Wire / AgentKit. Claude Code / Codex product CLIs are not required.
- [x] Permission modes: full access, ask-first, read-only, and free modes mapped to Mutsuki `permission_mode`.
- [x] Todo display: show the agent task list and progress.
- [x] Long-running processes: the agent can start a dev server, keep working, and read its output; you can stop it at any time.
- [x] Command isolation (Linux, macOS): limit agent commands to the workspace and control network access.
- [x] Background subagents: delegate in parallel, wait, and follow up; their permission requests appear in the conversation.
- [x] Process timeline: reasoning, commands, tool calls, file changes, and replies projected from AgentKit events.
- [x] Key node navigation: highlight important timeline nodes and jump quickly.
- [x] Non-interruptive interaction: permission requests, agent questions, and plan confirmations move into a pending area.
- [x] Guidance queue: priority actions for user messages and plugin behavior.
- [x] MCP / shared services: MCP, Git, code index, LSP, and Memory via AgentKit plugins and shared services.
- [x] Consent for project commands: MCP servers and hooks that come with a project run only after you allow them, and new or changed ones ask again. After "暂不运行" (not now) they can be enabled in the settings.
- [x] Unified interaction protocol: plan confirmation, tool consent, and agent questions use Lilia-neutral interactions.
- [x] Unified Lilia protocol: UI exposes Lilia workflows and runtime commands only; Mutsuki implements them.
- [ ] Built-in workflow types: `ChatWorkflow` is defined in the contracts; the desktop app has no picker yet.
- [x] Intelligent model selection: automatic model tier and reasoning effort with send-time overrides.
- [x] File context: mention files, directories, and images with `@`.
- [x] Slash commands: `/` palette, built-ins, and `.lilia/commands` project commands.
- [x] Cost limits: cap a conversation or each automation run (needs known model pricing).
- [x] Fallback provider: switch to a chosen provider when the current one is unavailable.
- [x] Native credentials: OpenAI-compatible / Anthropic Messages / Gemini API keys, import, and diagnostics.
- [x] Model protocol adapters: OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, and Gemini (LLM APIs, not official agent products).

## LiliaCode-Specific Features

- [x] Project management: open local projects, rename, pin, archive, and delete. GitHub cloning has no UI yet.
- [x] Project overview: see what needs you, how far tasks and milestones are, and the usage and cost of each conversation on the project page. Usage without a price or with incomplete records is marked.
- [x] Conversations: each belongs to a project or the default workspace, with archive, pin, rename, fork, and move. A fork does not take over approvals, questions, or plan confirmations that still wait in the source. It shows its source and where its own part begins.
- [x] Conversation tags: tags are shared by all projects; the sidebar search can filter conversations by one or more of them.
- [x] Search across conversations: search titles and messages in the sidebar, and open a result right at its message.
- [x] Tasks: create, edit, complete, archive, and delete tasks on the project page, with description, status, priority, completion criteria, and tags. Creating a task does not start an agent; a conversation linked to a task cannot move to another project.
- [x] Links between tasks and conversations: start a conversation from a task, turn a conversation into a task, or link it to an existing one. A finished run never changes the status of a task.
- [x] Agent access to tasks: agents can read the tasks of the project and, once approved, create and change them, check completion criteria, or complete a task. An outdated write is refused.
- [x] Task dependencies: see, add, and remove them on the project page; agents can set them once approved, and cycles are refused. Starting a conversation while dependencies are unfinished asks first, and the sidebar can remind you once all are done.
- [ ] Built-in Lilia workflows: `lilia_task_workflow.kind` is defined in the contracts and not yet wired into the desktop app.
- [ ] Automatic orchestration: framework exists; multi-agent scheduling targets `v2.0`.
- [ ] Plugin system (partial): official Claude/Codex extension management removed; AgentKit-native MCP/Skill/Hook surface is still iterating.
- [x] Memory: manual user/project memories with Layer 1 injection at session start.
- [x] Milestones: create, order, and edit them on the project page, with task progress, blocked and waiting tasks, and overdue dates; agents can read milestones and, once approved, put tasks into them.
- [ ] Helper agents: lower-cost assistants target `v2.0`.
- [x] Built-in Lilia protocol: single product backend path `native-agentkit`.

## Android Remote Beta

- [x] Experimental companion: PC HTTP bridge, pairing, task inbox, timeline, composer, and key interactions; LAN connections are encrypted, verify the PC, and nearby PCs can be discovered.
- [ ] Stable remote control and full release regression: outside current `v1.0` commitments.
