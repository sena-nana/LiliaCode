# Roadmap

LiliaCode's roadmap is organized around one goal: letting one developer run several agents in parallel and clearly review, accept, and merge each result. The current phase is `v1.0`, focused on the review flow, tasks, and milestones.

## Delivered Capabilities

- Project management: open local projects, rename, pin, archive, and delete.
- Conversations and tasks: separate records that can be linked; tasks are managed on the project page, and agents can read them and, once approved, change them.
- Task dependencies: persisted, with cycles refused; shown and set on the project page, with a reminder once all are done.
- Milestones: managed on the project page, with task progress, overdue dates, and a hint once all tasks are done.
- Plugin and toolchain integration: MCP, Skill, Plugin, and Hook management plus runtime injection are available.
- Agent execution: long-running processes, command isolation, background subagents, todo lists, fallback providers, and cost limits.
- Memory baseline: user-level and project-level memories can be saved manually and injected at session startup as the Layer 1 baseline.
- Android remote beta: the current experimental path includes the PC HTTP bridge, pairing QR code, active PC, task inbox, task detail, timeline, composer, and key remote actions.

## v1.0 Review Flow And Task Planning

Scope, batches, and completion criteria are in the [v1.0 product plan](../../design/v1-product-plan.md) (Chinese).

- Data foundation: one writer per data home, tasks separated from conversations, and version checks on edits.
- Tasks and milestones: edit tasks, dependencies, and completion criteria on the project page; see progress, waiting dependencies, and overdue dates per milestone.
- Review: view changes by conversation or turn, comment on diff lines, and see changes and test results when a turn ends.
- Parallel work: conversations use the current directory by default or a separate worktree, then merge or open a PR.
- Core conversation path: stabilize sending, continuing, restoring, permission interactions, plan confirmation, and file context.
- Release workflow: complete the Windows installer, release notes, installation checks, and known-limitations documentation.
- Android remote control: remains experimental. Run `cargo xtask android test` and `cargo xtask android build` before release, and avoid promises for a stable full remote-control product.

## v2.0 Agent Roles And Automation

`v2.0` lets several agents work on one task by role and moves multi-step flows forward automatically.

- Project overview: see progress, blockers, failures, and cost per project.
- Sidebar artifacts: show Agent-produced files, reports, screenshots, build results, links, and follow-up actions.
- Memory browsing and Layer 2: provide better Memory browsing, filtering, and session opportunity-window guidance.
- Roles and assignment: assign agent roles such as implementation, review, and testing to tasks.
- Multi-Agent writing and scheduling: support multiple Agents contributing to one goal through writing, review, verification, and integration flows.
- Automation in the main conversation path: connect the automation framework to scheduling, failure handling, recovery, and degradation strategy.
- AgentKit extensions and helper agents: complete Mutsuki-native MCP / Skill / Hook management, Subagents display and scheduling, and low-cost helper Agents.
- Conversation-level completion: add conversation tags and let cross-conversation search jump to a specific message.
- Android remote-control hardening: turn the `v1.0-beta` experimental path into a stable remote-control entry point, including event stream coverage, capability negotiation, foreground/background recovery, error recovery, and end-to-end regression coverage.

## v3.0 Project-Level Knowledge Assets

`v3.0` upgrades project-level information from support pages into long-lived maintainable assets. Architecture, principles, roadmap, and memory should persist and influence Agent work.

- Advanced project overview metrics: explain task state, activity, cost, risk, and progress instead of only showing aggregates.
- Architecture graph as a first-class asset: support generation, editing, versioning, change history, rollback, and task references.
- Art / design principles as first-class assets: make design principles, visual standards, product constraints, and project style viewable, referenceable, and evolvable.
- Advanced project Memory retrieval: add external-model retrieval, quality evaluation, recall-gap checks, and adoption metrics.
- Advanced Roadmap / Milestone interpretation: explain progress, risk, and next actions across weeks, versions, and tasks.
- Advanced automation: add cron, webhooks, retries, concurrent instances, subflows, remote execution, and workflow reuse.
- Plugin / workflow distribution: move reusable plugins, skills, and workflows from local management into distributable assets.
- Remote control and multi-device collaboration: evaluate multi-device, PC-PC, and more complex remote collaboration after Android remote-control hardening.

## Development Status

LiliaCode is still changing quickly. The local database schema may be migrated or cleared as features evolve, so do not use it as the only place where important data is stored.
