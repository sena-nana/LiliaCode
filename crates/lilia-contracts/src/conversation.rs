use serde::{Deserialize, Serialize};

use crate::{ConversationId, ProductRevision, ProjectId, TaskId, WorkflowRunId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConversationReference {
    #[serde(rename = "taskId")]
    pub conversation_id: String,
    pub title: String,
    pub route: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
}

impl ChatConversationReference {
    pub fn reference_text(&self) -> String {
        format!("[对话引用: {} | {}]", self.title, self.conversation_id)
    }
}

/// Where the agent of a conversation reads and changes files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum ConversationWorkspace {
    /// The working directory of the project the conversation belongs to.
    #[default]
    ProjectDirectory,
    /// The worktree is created when the next message is sent. Nothing may run before that.
    PlannedWorktree {
        /// A branch name the user typed; otherwise one is derived from the title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// The branch of the conversation this one was forked from, whose commits it builds on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// A Git worktree of its own.
    Worktree(ConversationWorktree),
    /// What is stored cannot be read by this version, so the agent must not work anywhere. Only
    /// reading produces this; the stored text stays as it is.
    #[serde(skip_deserializing)]
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationWorktree {
    /// Root of the repository checkout.
    pub path: String,
    /// The project directory inside `path`; the same as `path` unless the project is a
    /// subdirectory of its repository.
    pub directory: String,
    /// The project directory the worktree was made from, which its branch is merged back into.
    pub project_directory: String,
    pub branch: String,
    pub base_branch: String,
    pub base_commit: String,
}

/// One conversation with an agent. Whether it is running, waiting or idle follows from its session
/// log and is not stored here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductConversation {
    pub id: ConversationId,
    pub project_id: ProjectId,
    /// The task this conversation works on.
    pub task_id: Option<TaskId>,
    pub title: String,
    pub pinned: bool,
    pub sort_order: i64,
    pub archived: bool,
    pub labels: Vec<String>,
    pub forked_from: Option<ConversationId>,
    #[serde(default)]
    pub workspace: ConversationWorkspace,
    /// When the program was found to have exited in the middle of a turn, in Unix epoch
    /// milliseconds. Cleared by the next turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<i64>,
    /// The run it was made for. Such a conversation is reached through its run and not listed among
    /// those of the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<WorkflowRunId>,
    /// Provenance only — never a Claude/Codex brand field on the core model.
    pub legacy_source: Option<String>,
    /// Unix epoch milliseconds. Hosts set this through their clock port.
    pub created_at: i64,
    /// Last activity in Unix epoch milliseconds: an edit, or a turn that started or stopped. Turns
    /// do not raise the revision.
    pub updated_at: i64,
    pub revision: ProductRevision,
}

impl ProductConversation {
    pub fn new(
        id: ConversationId,
        project_id: ProjectId,
        title: impl Into<String>,
    ) -> Result<Self, crate::ProductError> {
        let title = title.into();
        if title.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "title".into(),
                message: "conversation title must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            project_id,
            task_id: None,
            title,
            pinned: false,
            sort_order: 0,
            archived: false,
            labels: Vec::new(),
            forked_from: None,
            workspace: ConversationWorkspace::ProjectDirectory,
            interrupted_at: None,
            workflow_run_id: None,
            legacy_source: None,
            created_at: 0,
            updated_at: 0,
            revision: ProductRevision::INITIAL,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_stored_without_a_workspace_uses_the_project_directory() {
        let mut conversation = ProductConversation::new(
            ConversationId::new("conversation-1").unwrap(),
            ProjectId::new("project-1").unwrap(),
            "Conversation",
        )
        .unwrap();
        let mut stored = serde_json::to_value(&conversation).unwrap();
        stored.as_object_mut().unwrap().remove("workspace");
        assert_eq!(
            serde_json::from_value::<ProductConversation>(stored).unwrap(),
            conversation
        );

        conversation.workspace = ConversationWorkspace::Worktree(ConversationWorktree {
            path: "/work/feature".into(),
            directory: "/work/feature".into(),
            project_directory: "/project".into(),
            branch: "feature".into(),
            base_branch: "main".into(),
            base_commit: "abc".into(),
        });
        let planned = ConversationWorkspace::PlannedWorktree {
            branch: Some("typed".into()),
            from: None,
        };
        let text = serde_json::to_string(&planned).unwrap();
        assert_eq!(
            serde_json::from_str::<ConversationWorkspace>(&text).unwrap(),
            planned
        );
        let stored = serde_json::to_value(&conversation).unwrap();
        assert_eq!(
            stored["workspace"],
            serde_json::json!({
                "kind": "worktree",
                "path": "/work/feature",
                "directory": "/work/feature",
                "projectDirectory": "/project",
                "branch": "feature",
                "baseBranch": "main",
                "baseCommit": "abc"
            })
        );
        assert_eq!(
            serde_json::from_value::<ProductConversation>(stored).unwrap(),
            conversation
        );
    }

    #[test]
    fn conversation_reference_matches_the_frontend_wire_format() {
        let reference = ChatConversationReference {
            conversation_id: "task-1".to_owned(),
            title: "相关设计".to_owned(),
            route: "/projects/project-1/tasks/task-1".to_owned(),
            project_id: Some("project-1".to_owned()),
            project_name: Some("Lilia".to_owned()),
        };

        assert_eq!(reference.reference_text(), "[对话引用: 相关设计 | task-1]");
        assert_eq!(
            serde_json::to_value(reference).unwrap(),
            serde_json::json!({
                "taskId": "task-1",
                "title": "相关设计",
                "route": "/projects/project-1/tasks/task-1",
                "projectId": "project-1",
                "projectName": "Lilia",
            })
        );
    }
}
