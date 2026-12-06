use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by Skills discovery/parsing or Lifecycle Hooks loading/execution.
#[derive(Debug, Error)]
pub enum ExtensionsError {
    #[error("invalid SKILL.md at `{}`: {reason}", path.display())]
    InvalidSkill { path: PathBuf, reason: String },
    #[error("skill `{skill}` does not allow tool `{tool}`")]
    SkillToolDenied { skill: String, tool: String },
    #[error("invalid hooks configuration: {0}")]
    InvalidHookConfig(String),
    #[error("invalid hook matcher `{pattern}`: {reason}")]
    InvalidMatcher { pattern: String, reason: String },
    #[error("hook command `{command}` failed: {message}")]
    HookExecution { command: String, message: String },
    #[error("hook command `{command}` timed out after {timeout_ms}ms")]
    HookTimeout { command: String, timeout_ms: u64 },
    #[error("extensions I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("extensions JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl ExtensionsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidSkill { .. } => "extensions.invalid_skill",
            Self::SkillToolDenied { .. } => "extensions.skill_tool_denied",
            Self::InvalidHookConfig(_) => "extensions.invalid_hook_config",
            Self::InvalidMatcher { .. } => "extensions.invalid_matcher",
            Self::HookExecution { .. } => "extensions.hook_execution_failed",
            Self::HookTimeout { .. } => "extensions.hook_timeout",
            Self::Io(_) => "extensions.io_error",
            Self::Json(_) => "extensions.json_error",
        }
    }
}
