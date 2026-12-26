use std::sync::Arc;

use lilia_product::{MILESTONE_NOTE_MAX_CHARS, NEW_TASKS_MAX, NEW_TASKS_MAX_CHARS, ProductService};
use mutsuki_agent_contracts::{
    AgentError, AgentKitPluginDescriptor, AgentPermissionMode, AgentResult, AgentToolApproval,
    AgentToolDescriptor, AgentToolExecuteRequest, PermissionDecisionKind, ToolSideEffect,
    ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde_json::{Value, json};

use crate::input::{
    self, MAX_CRITERION, MAX_DESCRIPTION, MAX_IDS, MAX_REASON, MAX_TAG, MAX_TAGS, MAX_TITLE,
    WriteInput,
};
use crate::scope::{ScopeResolver, resolve};
use crate::{diagram, principle, view, write};

pub const PLUGIN_ID: &str = "lilia.plugin.project";
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.project.tools.runner";
pub const TASK_TOOL_PROTOCOL: &str = "lilia.task.tool/execute@1";

const LIST: &str = "task.list";
const GET: &str = "task.get";
/// Also under `task.`, because that name decides which sessions get these tools.
const MILESTONES: &str = "task.milestones";
pub(crate) const CREATE: &str = "task.create";
pub const CREATE_MANY: &str = "task.create_many";
pub(crate) const UPDATE: &str = "task.update";
pub const SET_PROGRESS: &str = "task.set_progress";
pub const SAVE_MILESTONE_NOTE: &str = "task.save_milestone_note";

pub(crate) const PRINCIPLE_LIST: &str = "principle.list";
pub const PRINCIPLE_GET: &str = "principle.get";
pub const PRINCIPLE_CREATE: &str = "principle.create";
pub const PRINCIPLE_UPDATE: &str = "principle.update";

pub(crate) const DIAGRAM_GET: &str = "diagram.get";
pub const DIAGRAM_CREATE: &str = "diagram.create";
pub const DIAGRAM_UPDATE: &str = "diagram.update";

/// The tools that change something, for hosts that must keep them from a session.
pub const WRITE_TOOLS: [&str; 9] = [
    CREATE,
    CREATE_MANY,
    UPDATE,
    SET_PROGRESS,
    SAVE_MILESTONE_NOTE,
    PRINCIPLE_CREATE,
    PRINCIPLE_UPDATE,
    DIAGRAM_CREATE,
    DIAGRAM_UPDATE,
];

#[derive(Clone, Debug)]
pub struct TaskToolProtocol;

impl SdkProtocol for TaskToolProtocol {
    const PROTOCOL_ID: &'static str = TASK_TOOL_PROTOCOL;
}

impl ProtocolSpec for TaskToolProtocol {}

pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    let task_id = json!({ "type": "string", "minLength": 1 });
    let milestone_id = json!({
        "type": "string",
        "minLength": 1,
        "description": "An id from task.milestones"
    });
    let status = json!({
        "type": "string",
        "enum": ["todo", "in_progress", "blocked", "done", "cancelled"]
    });
    let priority = json!({ "type": "string", "enum": ["low", "normal", "high", "urgent"] });
    let title = json!({ "type": "string", "minLength": 1, "maxLength": MAX_TITLE });
    let tags = json!({
        "type": "array",
        "maxItems": MAX_TAGS,
        "items": { "type": "string", "maxLength": MAX_TAG }
    });
    let criterion = json!({ "type": "string", "minLength": 1, "maxLength": MAX_CRITERION });
    let ids = json!({ "type": "array", "maxItems": MAX_IDS, "items": { "type": "string" } });
    let revision = json!({
        "type": "integer",
        "minimum": 1,
        "description": "The revision of the task as you last read it"
    });
    let mut tools = vec![
        read(
            LIST,
            "List the tasks of this conversation's project. Shows no descriptions; read one task \
             with task.get. If the result has next_offset, more tasks follow",
            json!({
                "type": "object",
                "properties": {
                    "status": status,
                    "milestone_id": milestone_id,
                    "include_archived": { "type": "boolean" },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "additionalProperties": false
            }),
        ),
        read(
            GET,
            "Read one task with its revision, completion criteria, dependencies, milestone and \
             conversations. Without task_id it is the task this conversation is linked to. If the \
             result has next_description_offset or next_criteria_offset, call again with it to \
             read on",
            json!({
                "type": "object",
                "properties": {
                    "task_id": task_id,
                    "description_offset": { "type": "integer", "minimum": 0 },
                    "criteria_offset": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        read(
            MILESTONES,
            "List the milestones of this conversation's project with their dates and how far their \
             tasks are. With milestone_id, read one of them with its description, the last note \
             about its progress and the basis for a new one. Continue from next_offset or \
             next_description_offset. Milestones cannot be changed by tools",
            json!({
                "type": "object",
                "properties": {
                    "milestone_id": milestone_id,
                    "offset": { "type": "integer", "minimum": 0 },
                    "description_offset": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        write(
            CREATE,
            "Create a task in this conversation's project (requires approval). Not for your own \
             working steps, which belong in todo.write",
            json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": title,
                    "description": { "type": "string", "maxLength": MAX_DESCRIPTION },
                    "priority": priority,
                    "tags": tags,
                    "completion_criteria": {
                        "type": "array",
                        "maxItems": MAX_IDS,
                        "items": criterion
                    },
                    "depends_on": ids,
                    "milestone_id": milestone_id,
                    "link_conversation": {
                        "type": "boolean",
                        "description": "Link this conversation to the new task"
                    }
                },
                "additionalProperties": false
            }),
        ),
        write(
            CREATE_MANY,
            "Create several tasks in this conversation's project at once (requires one approval \
             for all of them). All are created or none. Use it when you split a milestone or \
             another piece of work into tasks; milestone_id puts all of them into that milestone",
            json!({
                "type": "object",
                "required": ["tasks"],
                "properties": {
                    "milestone_id": milestone_id,
                    "tasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": NEW_TASKS_MAX,
                        "description": format!(
                            "All texts together have at most {NEW_TASKS_MAX_CHARS} characters"
                        ),
                        "items": {
                            "type": "object",
                            "required": ["title"],
                            "properties": {
                                "title": title,
                                "description": { "type": "string", "maxLength": MAX_DESCRIPTION },
                                "priority": priority,
                                "tags": tags,
                                "completion_criteria": {
                                    "type": "array",
                                    "maxItems": MAX_IDS,
                                    "items": criterion
                                },
                                "depends_on": {
                                    "type": "array",
                                    "maxItems": MAX_IDS,
                                    "items": { "type": "string" },
                                    "description": "Ids of tasks that already exist"
                                }
                            },
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            }),
        ),
        write(
            UPDATE,
            "Change one thing about a task (requires approval). Fields by action: edit takes \
             title, description, priority, tags (an empty description removes it, tags replace \
             all tags); set_dependencies takes depends_on, the full new list; set_milestone \
             takes milestone_id (an empty one takes the task out of its milestone); add_criterion \
             takes text; edit_criterion takes criterion_id and text and unchecks it; \
             remove_criterion takes criterion_id; link_conversation takes nothing and links this \
             conversation. Make one change at a time: every change raises the revision, so take the \
             one the last call returned for the next. If the result is stale, nothing was \
             written: look at the returned task before you call again",
            json!({
                "type": "object",
                "required": ["task_id", "revision", "action"],
                "properties": {
                    "task_id": task_id,
                    "revision": revision,
                    "action": {
                        "type": "string",
                        "enum": [
                            "edit",
                            "set_dependencies",
                            "set_milestone",
                            "add_criterion",
                            "edit_criterion",
                            "remove_criterion",
                            "link_conversation"
                        ]
                    },
                    "title": title,
                    "description": { "type": "string", "maxLength": MAX_DESCRIPTION },
                    "priority": priority,
                    "tags": tags,
                    "depends_on": ids,
                    "milestone_id": { "type": "string" },
                    "criterion_id": { "type": "string" },
                    "text": criterion
                },
                "additionalProperties": false
            }),
        ),
        write(
            SET_PROGRESS,
            "Check or uncheck completion criteria of a task by id, set its status, or both \
             (requires approval). All of it happens or nothing. To finish a task, pass the \
             criteria that are met now together with status done. Checking criteria alone never \
             changes the status. If the result is stale, nothing was written: look at the \
             returned task before you call again",
            json!({
                "type": "object",
                "required": ["task_id", "revision"],
                "properties": {
                    "task_id": task_id,
                    "revision": revision,
                    "check": ids,
                    "uncheck": ids,
                    "status": status,
                    "blocked_reason": {
                        "type": "string",
                        "maxLength": MAX_REASON,
                        "description": "Only with status blocked"
                    }
                },
                "additionalProperties": false
            }),
        ),
        write(
            SAVE_MILESTONE_NOTE,
            "Save a note about how a milestone is going, in place of its last one (requires \
             approval). Only when the user asks for it. First read the milestone with \
             task.milestones and its milestone_id, then its tasks with task.list and task.get, and \
             pass the basis the milestone came with. Say what is done, what is missing and what is \
             blocked, and only what the tasks show. It changes neither the milestone nor its \
             tasks. If the result is stale, nothing was written: read both again before you write \
             a new one",
            json!({
                "type": "object",
                "required": ["milestone_id", "basis", "text"],
                "properties": {
                    "milestone_id": milestone_id,
                    "basis": {
                        "type": "string",
                        "minLength": 1,
                        "description": "As task.milestones returned it with the milestone"
                    },
                    "text": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MILESTONE_NOTE_MAX_CHARS
                    }
                },
                "additionalProperties": false
            }),
        ),
    ];
    tools.extend(principle::descriptors());
    tools.extend(diagram::descriptors());
    tools
}

pub(crate) fn read(name: &str, description: &str, schema: Value) -> AgentToolDescriptor {
    tool(name, description, schema, ToolSideEffect::None)
}

pub(crate) fn write(name: &str, description: &str, schema: Value) -> AgentToolDescriptor {
    tool(name, description, schema, ToolSideEffect::ExternalWrite)
}

fn tool(
    name: &str,
    description: &str,
    schema: Value,
    side_effect: ToolSideEffect,
) -> AgentToolDescriptor {
    let requires_approval = side_effect.is_write();
    let mut descriptor = ToolBuilder::for_protocol::<TaskToolProtocol>(name, description)
        .input_schema(schema)
        .side_effect(side_effect)
        .requires_approval(requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

pub fn tools_plugin_descriptor() -> AgentKitPluginDescriptor {
    AgentKitPluginDescriptor {
        plugin_id: PLUGIN_ID.to_owned(),
        generation: 1,
        tools: tool_descriptors(),
        context_providers: Vec::new(),
        hooks: Vec::new(),
        policies: Vec::new(),
        commands: Vec::new(),
        services: Vec::new(),
        required_capabilities: Vec::new(),
        required_services: Vec::new(),
    }
}

/// What the tools work with. `service` must be the one of the host, whose subscribers hear about
/// the changes.
#[derive(Clone)]
pub struct TaskTools {
    pub service: Arc<ProductService>,
    pub scopes: ScopeResolver,
    pub commits: CommitResolver,
}

/// The current Git commit where an agent session works, for what is written about the code. `None`
/// without a repository.
pub type CommitResolver = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub fn tools_plugin(tools: TaskTools) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<TaskToolProtocol>()
        .runner(Box::new(TaskToolRunner {
            descriptor: orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
                .accepts::<TaskToolProtocol>()
                .build(),
            tools,
        }))
}

struct TaskToolRunner {
    descriptor: RunnerDescriptor,
    tools: TaskTools,
}

impl TaskToolRunner {
    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != TASK_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let output = execute_tool_request(&self.tools, &request)
            .map_err(|error| runtime_failure(PLUGIN_ID, &task.task_id, error))?;
        result_event(task.task_id.clone(), "lilia.task.tool.executed", output)
    }
}

impl Runner for TaskToolRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

pub fn execute_tool_request(
    tools: &TaskTools,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let scope = || resolve(&tools.scopes, request.session_id.as_deref());
    match request.name.as_str() {
        LIST => view::list(&tools.service, &scope()?, &input::parse(&request.input)?),
        MILESTONES => view::milestones(&tools.service, &scope()?, &input::parse(&request.input)?),
        GET => view::get(&tools.service, &scope()?, &input::parse(&request.input)?),
        PRINCIPLE_LIST => {
            principle::list(&tools.service, &scope()?, &input::parse(&request.input)?)
        }
        PRINCIPLE_GET => principle::get(&tools.service, &scope()?, &input::parse(&request.input)?),
        DIAGRAM_GET => diagram::get(&tools.service, &scope()?, &input::parse(&request.input)?),
        name if WRITE_TOOLS.contains(&name) => {
            let call = write::Call::new(&approved(request)?.request)?;
            let input = WriteInput::parse(name, &request.input)?;
            write::run(tools, &scope()?, &call, input)
        }
        name => Err(unknown(name)),
    }
}

pub(crate) fn unknown(tool: &str) -> AgentError {
    AgentError::not_found(format!("there is no task tool `{tool}`"))
}

/// The approval of exactly this call, which every write needs.
fn approved(request: &AgentToolExecuteRequest) -> AgentResult<&AgentToolApproval> {
    let name = &request.name;
    if request.permission_mode == AgentPermissionMode::ReadOnly {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!("tool `{name}` is blocked by read-only policy"),
        ));
    }
    let approval = request.approval.as_ref().ok_or_else(|| {
        AgentError::new(
            "agent.approval_required",
            format!("tool `{name}` requires explicit approval"),
        )
    })?;
    let AgentToolApproval {
        request: asked,
        decision,
    } = approval;
    if decision.decision != PermissionDecisionKind::Approved {
        return Err(AgentError::new(
            "agent.permission.denied",
            format!("tool `{name}` was not approved"),
        ));
    }
    let is_set = |value: &str| !value.trim().is_empty();
    let for_this_call = is_set(&asked.session_id)
        && is_set(&asked.action_id)
        && request.session_id.as_ref() == Some(&asked.session_id)
        && request.call_id.as_ref() == Some(&asked.action_id)
        && &asked.tool == name
        && asked.side_effect == ToolSideEffect::ExternalWrite;
    let decided_on_it = decision.session_id == asked.session_id
        && decision.turn_id == asked.turn_id
        && decision.action_id == asked.action_id
        && decision.version == asked.version;
    if !for_this_call || !decided_on_it {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            format!("the approval does not belong to this call of `{name}`"),
        ));
    }
    Ok(approval)
}
