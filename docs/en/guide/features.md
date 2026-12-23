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

- [x] Project management: open local projects, rename, pin, archive, and delete. GitHub cloning and the project overview have no UI yet.
- [x] Task-based conversations: every conversation is a task in a project or the default workspace, with archive, pin, and order.
- [ ] Task tree: parent-child links and dependencies are stored; the desktop app has no UI for them yet.
- [ ] Built-in Lilia workflows: `lilia_task_workflow.kind` is defined in the contracts and not yet wired into the desktop app.
- [ ] Automatic orchestration: framework exists; multi-agent scheduling targets `v2.0`.
- [ ] Plugin system (partial): official Claude/Codex extension management removed; AgentKit-native MCP/Skill/Hook surface is still iterating.
- [x] Memory: manual user/project memories with Layer 1 injection at session start.
- [ ] Roadmap and milestones: milestones are stored; the desktop app has no roadmap page yet.
- [ ] Helper agents: lower-cost assistants target `v2.0`.
- [x] Built-in Lilia protocol: single product backend path `native-agentkit`.

## Android Remote Beta

- [x] Experimental companion: PC HTTP bridge, pairing, task inbox, timeline, composer, and key interactions; LAN connections are encrypted, verify the PC, and nearby PCs can be discovered.
- [ ] Stable remote control and full release regression: outside current `v1.0` commitments.
