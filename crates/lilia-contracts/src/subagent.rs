use serde::{Deserialize, Serialize};

/// Why a subagent ended without completing its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentEndCause {
    /// The program ended while it worked.
    Interrupted,
    StepLimit,
    TokenLimit,
    ModelError,
    Stopped,
    Other,
}

impl SubagentEndCause {
    pub const ALL: [Self; 6] = [
        Self::Interrupted,
        Self::StepLimit,
        Self::TokenLimit,
        Self::ModelError,
        Self::Stopped,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::StepLimit => "step_limit",
            Self::TokenLimit => "token_limit",
            Self::ModelError => "model_error",
            Self::Stopped => "stopped",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cause| cause.as_str() == value)
    }

    pub const fn user_message(self) -> &'static str {
        match self {
            Self::Interrupted => "应用退出时没有做完",
            Self::StepLimit => "达到步数上限",
            Self::TokenLimit => "达到词元上限",
            Self::ModelError => "模型请求失败",
            Self::Stopped => "已被停止",
            Self::Other => "没有完成，原因见详情",
        }
    }
}

/// Why the user cannot continue a subagent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentContinueRefusal {
    DefinitionGone,
    WorktreeGone,
    /// Something else is where its worktree was.
    WorktreeOccupied,
    OfAutomation,
    /// A fork shows the subagents of the conversation that it comes from.
    OfOtherConversation,
    ConversationAtWork,
    ConversationArchived,
    ProjectArchived,
    AtWork,
    TooManyAtWork,
    Completed,
    /// Its log cannot be read, or an older version wrote it and does not say what was allowed.
    NoRecord,
}

impl SubagentContinueRefusal {
    pub const fn user_message(self) -> &'static str {
        match self {
            Self::DefinitionGone => "这个代理的定义已不存在",
            Self::WorktreeGone => "独立工作树已不在",
            Self::WorktreeOccupied => "独立工作树的位置已有其他内容",
            Self::OfAutomation => "请在自动化的运行中重试",
            Self::OfOtherConversation => "请在原来的会话中继续",
            Self::ConversationAtWork => "这个会话正在进行，结束后才能继续",
            Self::ConversationArchived => "会话已归档",
            Self::ProjectArchived => "项目已归档",
            Self::AtWork => "子代理正在运行",
            Self::TooManyAtWork => "同时运行的子代理已经够多，请稍后再试",
            Self::Completed => "子代理已经完成",
            Self::NoRecord => "没有足够的记录，无法继续",
        }
    }
}

/// How the user sees a role that needs no definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinAgent {
    pub name: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
}

const fn builtin(
    name: &'static str,
    display_name: &'static str,
    description: &'static str,
) -> BuiltinAgent {
    BuiltinAgent {
        name,
        display_name,
        description,
    }
}

pub const BUILTIN_AGENTS: [BuiltinAgent; 6] = [
    builtin("explorer", "探索", "快速找出入口、模块边界和调用关系"),
    builtin("researcher", "调研", "从文档、代码和网页收集事实并核对"),
    builtin("reviewer", "审查", "找出逻辑错误、回退和缺少的测试"),
    builtin("verifier", "验证", "运行构建和测试，确认行为是否正确"),
    builtin("architect", "架构", "分析结构问题，比较不同方案"),
    builtin("implementer", "实现", "完成范围明确的修改并运行相关测试"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_role_is_shown_to_the_user() {
        let mut shown: Vec<_> = BUILTIN_AGENTS.iter().map(|agent| agent.name).collect();
        shown.sort_unstable();
        assert_eq!(shown, crate::harness_subagent_role_names());
    }
}
