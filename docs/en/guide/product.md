# Product Positioning

LiliaCode is a local workbench for one developer running several agents on their projects: hand over work, let it progress in parallel, review the results, and merge the code. It is for individual developers and does not provide multi-person collaboration.

LiliaCode does not wrap official agent CLIs into a chat window. It organizes projects, conversations, tasks, permissions, and execution on top of the **Lilia product protocol implemented by Mutsuki AgentKit**.

- A **conversation** is a dialogue with an agent and the everyday entry point.
- A **task** is something to get done, with a status the user controls. It can have no conversation or several.
- A **milestone** groups tasks under one goal and date.

Tasks and conversations are separate records. Task dependencies, milestones, and parts of the review flow are in progress. See [feature status](features.md) for what works today and the [v1.0 product plan](../../design/v1-product-plan.md) (Chinese) for scope and order.

## The Lilia Family

Lilia is a family of toolchain applications for high-collaboration agent workflows. Its goal is to connect execution environments and engineering workflows into one observable, schedulable, and recoverable local workbench.

LiliaCode focuses on software engineering. Other applications in the same family may expand into additional collaboration workflows while sharing project state, task-first models, plugins, and human-agent collaboration boundaries.

## Agent Core (three layers)

| Layer | Description |
| --- | --- |
| **Lilia Protocol** | High-level instructions: `ChatWorkflow`, `ChatRuntimeCommand`, interactions, timeline (`crates/lilia-contracts`) |
| **Model** | Catalog, manager, and router; role preset groups / tiers pick the turn model |
| **Provider** | LLM vendor connection (credentials, endpoints, protocol adapters) — not official agent products |
| LiliaCore / anticorruption | Conversation↔session binding, profile assembly, Agent Wire, event projection |
| Mutsuki AgentKit | Sole implementation of session / turn / approval / plugins / model gateway |

See [Provider · Model · Lilia Protocol](../../design/lilia-agent-interface.md) and [Mutsuki dependency pin](../../design/mutsuki-dependency-pin.md).

## What Makes It Different

| Capability | Description |
| --- | --- |
| Conversation first | Hand over and advance work in conversations; tasks and milestones plan it, and a quick question needs no task. |
| Local engineering state | Record projects, tasks, todos, process details, and key interactions for recovery. |
| Observable process | Show reasoning, tool calls, commands, file changes, and replies in a timeline. |
| Non-interruptive interaction | Move permission requests, plan confirmations, and agent questions into a pending area. |
| Review to finish | See the changes of each conversation, ask for revisions, then commit or merge (in progress for v1.0). |

## Storage Boundary

LiliaCode owns its projects, conversations, tasks, and local timeline. AgentKit sessions/checkpoints follow Mutsuki semantics; the product only stores bindings such as `AgentSessionBinding`. Product SQLite does not copy official CLI history formats and no longer ships Claude/Codex history importers.
