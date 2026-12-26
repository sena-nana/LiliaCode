//! Lets an agent work with the tasks, the design principles and the architecture diagrams of the
//! project its conversation belongs to, read its milestones and write notes about them.
//!
//! Every write is a [`lilia_product`] command, so an agent is under the same rules as the user.
//! Which project and conversation a call is about comes from the host through [`ScopeResolver`],
//! never from what the model passes.

mod approval;
mod asset;
mod context;
mod diagram;
mod input;
mod principle;
mod scope;
mod text;
mod tools;
mod view;
mod write;

pub use approval::{
    ApprovalChange, ApprovalDescription, Outdated, check_call, criteria_only, describe_approval,
};
pub use context::{
    CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, context_plugin, context_plugin_descriptor,
    current_task_context,
};
pub use principle::{
    OTHER_PRINCIPLES, PRINCIPLE_SOURCE, PrincipleText, UsedPrinciple, principles_context,
    used_principle,
};
pub use scope::{ScopeResolver, TaskScope};
pub use tools::{
    CREATE_MANY, CommitResolver, DIAGRAM_CREATE, DIAGRAM_UPDATE, PLUGIN_ID, PRINCIPLE_CREATE,
    PRINCIPLE_GET, PRINCIPLE_UPDATE, SAVE_MILESTONE_NOTE, SET_PROGRESS, TASK_TOOL_PROTOCOL,
    TOOLS_RUNNER_ID, TaskToolProtocol, TaskTools, WRITE_TOOLS, execute_tool_request,
    tool_descriptors, tools_plugin, tools_plugin_descriptor,
};
