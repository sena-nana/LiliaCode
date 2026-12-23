use lilia_plugin_terminal::{TerminalPluginConfig, execute_tool_request};
use lilia_plugin_workspace::WorkspaceSandbox;
use mutsuki_agent_contracts::{
    AgentPermissionMode, AgentResult, AgentToolApproval, AgentToolExecuteRequest,
    PermissionDecision, PermissionDecisionKind, PermissionRequest, ToolSideEffect,
};
use serde_json::Value;

pub fn unapproved(session: &str, tool: &str, input: Value) -> AgentToolExecuteRequest {
    AgentToolExecuteRequest {
        call_id: Some("call-1".into()),
        name: tool.into(),
        input,
        session_id: Some(session.into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::Full,
    }
}

pub fn approved(session: &str, tool: &str, input: Value) -> AgentToolExecuteRequest {
    let mut request = unapproved(session, tool, input);
    request.approval = Some(AgentToolApproval {
        request: PermissionRequest {
            session_id: session.into(),
            turn_id: "turn-1".into(),
            action_id: "call-1".into(),
            tool: tool.into(),
            side_effect: ToolSideEffect::ExternalWrite,
            summary: String::new(),
            version: 1,
        },
        decision: PermissionDecision {
            session_id: session.into(),
            turn_id: "turn-1".into(),
            action_id: "call-1".into(),
            version: 1,
            decision: PermissionDecisionKind::Approved,
        },
    });
    request
}

pub fn run(config: &TerminalPluginConfig, request: &AgentToolExecuteRequest) -> AgentResult<Value> {
    let sandbox = WorkspaceSandbox::new(&config.workspace_root).expect("workspace sandbox");
    execute_tool_request(&sandbox, config, request)
}
