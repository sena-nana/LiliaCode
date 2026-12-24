//! Lets an agent work with the tasks of the project its conversation belongs to, and read its
//! milestones.
//!
//! Every write is a [`lilia_product`] command, so an agent is under the same rules as the user.
//! Which project and conversation a call is about comes from the host through [`ScopeResolver`],
//! never from what the model passes.

mod approval;
mod context;
mod input;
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
pub use scope::{ScopeResolver, TaskScope};
pub use tools::{
    PLUGIN_ID, SET_PROGRESS, TASK_TOOL_PROTOCOL, TOOLS_RUNNER_ID, TaskToolProtocol, TaskTools,
    WRITE_TOOLS, execute_tool_request, tool_descriptors, tools_plugin, tools_plugin_descriptor,
};
