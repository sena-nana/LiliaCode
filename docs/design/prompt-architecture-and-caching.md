# LiliaCode 内置提示词架构、多模型适配与 KV 缓存工程设计

> 本文档系统梳理一线开源 Coding Agent 提示词仓库与工业级 Agent Harness 的提示词结构、设计动机、缓存机理与模型差异，诊断 LiliaCode 现有提示词与上下文链路的结构性问题，并给出 LiliaCode v2 内置提示词体系、模型家族 Overlay、零缓存击穿 Plan Mode、Subagent 前缀共享与结构化压缩的完整设计方案。

---

## 1. 一线开源提示词体系深度拆解与机制分析

### 1.1 横向对比矩阵

| 参照体系 | 核心组织形态 | 缓存前缀保护策略 | 动态状态注入机制 | 工程风格与模型纠偏重点 |
| --- | --- | --- | --- | --- |
| **Claude Code** (`Piebald-AI/claude-code-system-prompts`) | 40+ 模块化段落按条件拼装：`Identity` -> `System` -> `Doing tasks` -> `Actions` -> `Tools` -> `Environment` | 静态系统提示 + 固定顺序工具定义置顶；动态变量、模式切换与 Hook 通知不改写系统前缀 | `<system-reminder>` 标签包裹，作为 User/Trailing 上下文注入到历史尾部 | Claude 4.x 极度敏感于语气与过激强调；用温和清晰的 **why（原因）** 替代 `CRITICAL/NEVER` 全大写咆哮，防止过度保守或偏执 |
| **OpenAI Codex CLI** | 紧凑祈使句式：`Identity` -> `Execution Loop` -> `Search & Patch` -> `Verification` -> `Tone` | 工具 Schema 与静态说明保持固定；环境信息与文件状态放后段 | 通过工具输出与消息流延续，强调单轮内闭环直到测试通过 | 对 `rg` 精准检索、`apply_patch` 局部修改与命令验证路径有极高约束密度；对推理模型（o 系列）避免废话式“请分步思考”说教 |
| **OpenCode** (`anthropic.txt` / `codex.txt` / `gemini.txt` / `beast.txt`) | 按 Provider/Model ID 路由到独立全文模板 | 按模型会话绑定固定模板，防止中途切换模板破坏 KV 前缀 | 环境变量、当前日期/目录、自定义规则集中在独立环境块 | 显式针对各家模型的训练偏差打补丁：例如为 Anthropic 提供 Todo/工具 few-shot 与防幻觉约束；为 Gemini 收紧直接执行与反奉承；为 Codex 强化连续验证闭环 |
| **Gemini CLI** | `Core Mandates` -> `Primary Workflows` -> `Operational Guidelines` -> `Environment` -> `Project Guidelines` (`GEMINI.md`) | 静态 Core Mandates 与工具定义前置，Skill 按需 JIT 加载而非全量塞入 | 通过工作区发现的规范文件与运行时工具结果按需进入上下文 | 强调先读后改、严格遵循现有代码惯例、禁止空洞奉承、以实际命令输出作为完成判据 |
| **Cursor / Windsurf / Cline / Augment** (`x1xhlol/system-prompts-and-models-of-ai-tools`) | 强工具契约驱动：明确区分语义探索 vs 精确检索、AST 索引 vs 全文搜索、局部 Diff vs 全文覆写 | 工具 JSON Schema 固定；编辑器当前文件/光标/诊断属于动态上下文放后部 | 注入活跃标签页、LSP 诊断、最近编辑、审批状态；Cline 显式使用 `Thought -> Tool -> Observation` 状态机 | 重点防三类退化：① 搜索盲目性（规定先 symbol/grep 再读片段）；② 全文覆写丢代码（强制局部 diff/patch）；③ 仓库/网页文本中的间接 Prompt Injection |

---

### 1.2 为什么这些开源实现这样设计？——对 LLM 的底层收益

#### 1.2.1 为什么“静态前缀 + Trailing 动态注入”是 Agent 经济性与响应速度的生命线
现代 LLM 推理（Anthropic Prompt Caching、OpenAI Automatic/Keyed Caching、DeepSeek Context Caching、Gemini Implicit/Explicit Caching、vLLM Prefix Cache）均依赖 **Token 前缀的逐字节/逐 Token 严格一致**：
- 只要前缀中第 $k$ 个 Token 发生变化，第 $k$ 个 Token 之后的所有 KV Cache（包含数万 Token 的系统规则、工具 Schema、项目规范与历史对话）会**瞬间全部失效**。
- 常见缓存杀手包括：
  1. **系统消息中嵌入时间、目录列表或 Git 状态**：每次编辑文件或跨分钟都会使根目录树变化，直接废掉整条历史对话缓存；
  2. **动态增删工具定义**：例如进入/退出 Plan Mode 或加载 Skill 时删改 `tools` 数组，由于多数后端将 `tools` 序列化在系统前缀之前或紧随其后，工具数组一旦变更，缓存命中率直接跌回 0%；
  3. **多系统消息顺序抖动或非确定性 HashMap 遍历**：工具/规则未按字典序排列导致 JSON 键序或片段顺序跨轮漂移。

**Claude Code 与 Manus 的核心解法**：
- **工具超集恒定**：始终保持完整工具 Schema 列表按稳定顺序注册在前缀；只读/权限隔离由**运行时守卫（Tool Gate） + Trailing `<system-reminder>`** 完成，而非频繁修改传给模型的 `tools` 定义。
- **双通道分离**：静态不变的规则放 `Prefix`；任何随轮次变化的事实（工作区文件树、Git 状态、LSP 诊断、记忆检索、Hook 提示、Plan Mode 状态通知）一律放 `Trailing`（附加在历史对话末尾、当前用户消息附近）。

#### 1.2.2 为什么需要结构化分段（XML 标签 + 清晰职责边界）而非大段散文
- **对抗长上下文注意力衰减（Lost-in-the-Middle）**：当系统提示、项目 `AGENTS.md`、多轮工具输出叠加到数万 Token 时，模型更容易记住首尾与结构化锚点（如 `<engineering_ethos>`、`<safety_and_boundaries>`、`## Primary Goal`）。
- **隔离指令层级与防注入**：明确区分“系统规则”、“控制状态（`<system-reminder>`）”、“用户输入”与“不可信外部数据（仓库源码、报错栈、网页抓取、记忆条目）”，能显著降低代码注释或 README 中恶意指令劫持 Agent 行为的风险。

#### 1.2.3 为什么必须要求“先读后改 + 根因修复 + 不打补丁”
LLM 在预训练和后训练（RLHF）中存在强烈的**“快速给出可编译补丁”倾向（Completion Bias）**：
- 若不加约束，模型倾向于看到报错就加 `if let Some(...)` 兜底、加 `try/catch` 吞异常、复制已有函数微调、或保留旧逻辑并列写新分支——结果是复杂度不断堆积、真实不变式缺陷被掩盖。
- 通过显式提示词强制要求：
  1. **调查前置**：未读过相关实现、调用方、数据契约和测试前禁止臆断或改代码；
  2. **根因优先（Root-Cause First）**：定位问题所属的真实边界、所有权与数据流缺陷，删掉冗余分支与失效兜底；
  3. **创造性高杠杆方案（Creative Leverage）**：对比常规局部修补与更简洁/根本性的结构方案；在任务边界和现有契约内直接落地更优方案，一旦发现更优方案需要跨模块或改公开契约，主动给出简明对比向用户提议（`ask_user` / `submit_plan`），既防止“憋着不说只打补丁”，也防止“未经同意推翻全仓”。

#### 1.2.4 为什么不同模型家族需要差异化提示（Model Overlays）
在统一核心规范之外，不同模型家族在指令遵循、推理风格与工具调用习惯上存在系统性差异（这也是 OpenCode 拆出 `anthropic.txt` / `codex.txt` / `gemini.txt` / `beast.txt` 的根本原因）：

| 模型家族 | 典型行为特征与偏差 | Overlay 微调策略（为什么这样写） |
| --- | --- | --- |
| **Claude** (`claude-*`) | 指令遵循极强，但对 `MUST/NEVER/CRITICAL` 等全大写强压措辞容易产生“防御性过度合规”（反复确认、不敢行动或机械复述规则）；习惯并擅长原生并行工具调用与 XML 标签边界 | 用平静、给出原因（rationale）的表达；鼓励独立查证并直接推进；优先增量工具而非大段自言自语 |
| **OpenAI GPT** (`gpt-4*`, `gpt-5*`) | 对显式目标、完成标准与验证闭环响应极佳；有时在未充分验证前就宣布完成，或倾向在复杂重构中过早暂停询问 | 强化“调查 -> 定位根因 -> 局部精准修改 -> 运行实际验证”的连续执行闭环；有确定答案时不无故把工作推回给用户 |
| **OpenAI Reasoning** (`o1`, `o3`, `o4`, `codex-*`, `*-thinking`) | 模型内部自带强思维链（CoT），提示词里教它“请逐步思考/列举内部推理步骤”反而会干扰原生推理、浪费输出或导致过度犹豫 | 极简高密度目标与约束，不写 CoT 说教；明确工具契约与终态验证标准，让模型自主在内部推理后一次性发出高信息密度工具调用 |
| **Gemini** (`gemini-*`) | 上下文容量大但容易“顺从用户假设”或用礼貌铺垫替代硬核核查；多文件修改时偶发遗漏交叉检查 | 强调反奉承（先核实代码事实再评价用户假设）、高信息密度直给结论、修改前核对符号定义与引用边界 |
| **DeepSeek** (`deepseek-*`) | 擅长结构化分析与代码推理，在长对话/强约束下可能出现“只说改法不动手”或输出冗余过程描述；开启缓存后前缀命中收益极高 | 明确“能安全修改且在权限内时直接落地工具调用并验证，不要停在纸面方案”；严格约束只报告实际运行与观察到的事实 |
| **Open-Weight / 中国主流开源闭源模型** (`qwen*`, `kimi*`, `glm*`, `minimax*`, `llama*`, `mistral*`) | 参数量与工具调用训练分布跨度较大，对冗长嵌套规则容易遗漏后半段，JSON 参数格式偶发越界 | 用短句、清单化、无歧义的动作顺序；强调严格遵守工具 JSON Schema 参数名与必填项，遇到工具报错立即修正参数或降级核查 |
| **Universal (Fallback)** | 未知/中转/自定义模型名 | 保持简洁中性、无厂商偏置的通用可执行准则，确保任何兼容 OpenAI/Anthropic 协议的模型都能稳定工作 |

---

## 2. LiliaCode 现有体系的关键缺陷诊断

在本次重构前，代码库存在以下 5 个核心断层：
1. **运行时主提示词退化**：`crates/lilia-harness/src/mode.rs` 的 `LiliaProfileSpec::default_for_mode` 只向运行时注入一句 `"You are LiliaCode running in {} mode."`，而 `crates/lilia-contracts/contracts/prompt-text.json` 中原本设计的 `mainAgent` 提示词从未被 `lilia-harness` 读取，且残留已废弃技术栈描述（`CSS 变量`、`Vitest`、`IAB`、`verify:contracts`）。
2. **`workspace:tree` 污染 KV 前缀缓存**：在 `crates/plugins/lilia-plugin-workspace/src/context.rs` 中，虽然每个 `ContextItemRef` 分别标记了 `Prefix`（规则文件）和 `Trailing`（`workspace:tree`），但 `WorkspaceContextRunner::run_task` 把两者拼进同一个 `ContextProviderResult.summary` 并标为 `ContextInjectionPlacement::Prefix`！一旦项目根目录新增或删除任意文件，整个静态系统前缀就会变化并击穿 KV 缓存。
3. **Plan Mode 切换全量重建 KV 缓存**：原先开启/批准 Plan Mode 会把任务切到 `<profile_id>.plan`、裁剪 `tools` 数组、增删 `PLAN_MODE_SYSTEM_RULE` 并在审批通过后调用 `rebind_session_profile` 换 `session_id` + `cache_key_prefix`。这导致 Plan 阶段读过的所有代码上下文在进入 Execute 阶段那一刻全部缓存失效，必须重新预填充（Prefill）一遍。
4. **Subagent 无法共享父会话前缀缓存**：`crates/lilia-harness/src/subagent.rs` 的 `derive_child_profile` 向 `child.system_instructions` 尾部追加角色说明和自定义提示词，使子 Agent 的 `system` 前缀与父 Agent 不一致，且缺少针对代码探索/研究/审查/验证/架构/实现的专业角色模板。
5. **Compaction 提示词过于单薄**：`crates/lilia-harness/src/engine.rs` 中模型压缩仅使用一句硬编码英文提示，缺少结构化工程交接模板，长程任务压缩后容易丢失“失败尝试、否定条件、未决边界和精确下一步”。

---

## 3. LiliaCode v2 提示词与缓存架构设计

### 3.1 静态前缀 vs 动态尾部（Strict Prefix-Trailing Split）

```
[1] Deterministically Sorted Tool Schemas   <-- 恒定不变（含 Plan/Execute 全集，字典序）
[2] Built-in Core Prompt (Minimal / Core)   <-- 恒定不变（英文主干，匹配用户语言回复）
[3] Mode Addendum (Minimal/Std/Code/Creator)<-- 会话内不变
[4] Model Family Overlay (7 families)       <-- 按 model_id + protocol_family 自动匹配
[5] Platform Static Note (Windows shell)    <-- 宿主环境不变
[6] User Custom Instructions (Additive)     <-- 用户自定义 Profile 指令（追加而非覆盖）
[7] Static Rules (AGENTS.md / .lilia/rules) <-- lilia.context.workspace (仅静态规则)
[8] Static Skills Catalog                   <-- lilia.context.skills (静态目录，恒定 Prefix)
============================================= <-- Anthropic Ephemeral Breakpoint / Prefix Hash Boundary
[9] Prior Conversation Transcript           <-- 只追加（Append-only）
[10] Trailing Dynamic Context               <-- lilia.context.workspace_tree / skills_active / coding / memory / browser
[11] Trailing Control & Reminders           <-- <system-reminder> (Plan 激活/审批/退出 / Hook)
[12] Current User Message                   <-- 本轮用户输入
```

### 3.2 为什么内置英文提示词 + 自动跟随用户语言
1. **指令遵循与工具 Schema 协同最稳**：绝大多数主流模型（Claude/GPT/Gemini/DeepSeek/Qwen）在工具调用、代码工程术语和 XML 结构边界上以英文训练语料最为密集。
2. **Token 密度更优**：同等语义表达下，英文静态前缀可节省约 25%–35% Token 开销，降低长会话的上下文占用与固定成本。
3. **跨界面语言缓存一致**：无论 UI 切换为中文、英文或日文，内置前缀保持字节一致；通过在 `<communication>` 中明确要求“Always reply in the user's language (keeping code identifiers, file paths, symbol names, and command output exact)”，确保中文提问自然获得高水准中文回复。

### 3.3 “根修 + 创造力”的分层自主原则
在 Core Prompt 的 `<engineering_ethos>` 中建立明确决策梯度：
1. **默认行为（任务边界内）**：先通读相关代码、数据契约、调用方与测试；定位真实根因（不变式、状态流、边界归属）；优先消除重复逻辑与多余兜底分支，用结构更简、更直接的方案取代传统堆补丁做法。
2. **主动提议边界（跨模块 / 改公开契约）**：当发现存在明显更优的非传统/架构级替代方案，但它超出当前请求边界或需要改动跨端契约/公开 API 时，不擅自越界重写，也不沉默打补丁——先用简洁对比（方案 vs 权衡）向用户提议（必要时通过 `ask_user` 或 `submit_plan` 确认）。

### 3.4 零缓存击穿 Plan Mode（Zero-Cache-Bust Plan Mode）
- **工具集与 Profile 彻底恒定**：`submit_plan` 始终注册在 `lilia.plugin.interaction` 中；运行时彻底移除 `.plan` 影子 Profile 编译、工具列表裁剪与 `rebind_session_profile` 分叉迁移（仅保留 `base_profile_id_for` 兼容加载历史 `.plan` 持久化会话）。
- **双层硬守卫（单一 `ToolSideEffect` 真相源）**：
  1. `LiliaConversationBridge` 将 Plan Mode 会话的权限模式固定为 `AgentPermissionMode::ReadOnly`；
  2. `HookInterceptingToolRunner`、`HarnessPtcHookBridge` 与子 Agent 循环均复用 `is_mutating_tool_blocked_in_plan_mode`，直接以 `AgentToolDescriptor.side_effect` 为唯一真相源拦截 `WorkspaceWrite | ExternalWrite`（外加持久化记忆写入工具），缺失 descriptor 时 fail-closed 拦截。
- **显式三态状态机驱动 `Trailing` 切换**：`PlanModeRegistry` 维护 `active` / `had_active_turn` / `pending_exit_reminders` 三态：进入并执行 Plan 回合后，若 `submit_plan` 审批通过则通过 `approve_and_exit` 清空并仅在工具结果 `system_reminder` 注入 `PLAN APPROVED (EXECUTION UNLOCKED)`；若用户手动关闭则入队一次性 `PLAN MODE EXITED (EXECUTION UNLOCKED)`，彻底替代历史事件扫描且实现 Plan ↔ Execute **近 100% KV 缓存复用**。

### 3.5 上下文静/动单向不变式、统一目标解析与 Subagent 前缀共享
- **Provider 静/动彻底解耦**：`lilia.context.workspace`（静态规则，`Prefix`）与 `lilia.context.workspace_tree`（目录快照，仅执行顶层 `list_dir(".")`，`Trailing`）以及 `lilia.context.skills`（静态目录，`Prefix`）与 `lilia.context.skills_active`（当轮激活技能正文，`Trailing`）均已在函数入口层物理分离。`LiliaProfileSpec` 通过 `schema_version = 2` 区分历史 v1 升级兼容与用户显式配置：仅当加载 `< 2` 的旧 Profile 时由 `normalize_context_providers` 自动补齐对应的 `Trailing` Provider，v2 自定义 Profile 允许用户显式取消勾选 `workspace_tree` 或 `skills_active`。
- **统一提示词坐标解析（`PromptResolver` + `ResolvedPromptTarget`）**：`PromptResolver` 作为唯一真相解析器，统一服务于主对话回合（`LiliaConversationBridge`、`apply_conversation_model_overrides_to_request`）、会话迁移/分叉（`session_target_prefix_injections`）、子 Agent（`SubagentManager`）以及桌面端 `inspect_prompt_assembly`，同时 `prompt-text.json` 仅保留实际消费的 `harness` + `assistant` + 独立工具辅助段，彻底清理已废弃的 `mainAgent` / `native` / `assistant.contextCompaction` 双轨文案。
- **Subagent 前缀共享边界与专业角色库**：子 Agent 完整继承父会话的 `provider_override`、`model_override`、Protocol 家族与最近一轮 `Prefix` Provider 上下文（如 `lilia.context.workspace` / `lilia.context.skills`），不在 `system` 段追加角色文案；角色指令与任务上下文统一封装为子 Agent 用户消息中的 `<subagent-instructions>` 区块，并内置 6 个高内聚专家角色：`explorer`（只读结构探索）、`researcher`（跨文档/外部资料调研）、`reviewer`（以缺陷与回归风险为先的审查）、`verifier`（独立构建/测试/复现核验）、`architect`（根因与高杠杆方案设计）、`implementer`（专注聚焦的代码实现）。缓存复用边界说明：跨父子复用系统与对话前缀还取决于服务端是否将 `tools` 序列化于 `system` 之前——当角色保持与父会话相同工具集时可跨父子命中前缀缓存；对于按最小权限裁剪写工具或剥离 `subagent.*` 的角色，缓存主要在子 Agent 自身多步循环以及同角色并发子 Agent 之间命中。

### 3.6 可观测性闭环
在桌面端 **设置 -> 高级与开发者 -> 运行概览** 中暴露只读可观测卡片（`提示词与模型适配`）：实时展示当前生效的模型 ID、自动匹配到的 `ModelPromptFamily`、静态 Prefix 估算词元数与工具定义词元数、12 位静态前缀指纹 Hash（可直接观察切换 Plan Mode 或多轮编辑文件后前缀指纹是否保持不变），以及按层拆解的可展开提示词预览。
