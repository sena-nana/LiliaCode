//! Writing a `LILIA_HOME` without starting the agent.

use lilia_contracts::{ProductConversation, Project, ProjectId};
use lilia_storage::{HomeWriter, SqliteProductStore};

use crate::HarnessError;
use crate::conversation_bridge::{create_conversation_in, create_project_in};
use crate::runtime::open_product_store;

/// Changes product data for as long as a single command needs. Unlike
/// [`crate::LiliaHarnessRuntime`] it starts no agent, plugin or MCP server, so the home is not held
/// while one of them is slow to respond.
pub struct LiliaHomeEditor {
    product_store: SqliteProductStore,
}

impl LiliaHomeEditor {
    pub fn open(writer: &HomeWriter) -> Result<Self, HarnessError> {
        let workspace_dir = writer.paths().default_workspace_dir();
        Ok(Self {
            product_store: open_product_store(writer, &workspace_dir)?,
        })
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_path: Option<&str>,
    ) -> Result<Project, HarnessError> {
        create_project_in(&self.product_store, name, workspace_path)
    }

    pub fn create_conversation(
        &self,
        project_id: Option<&ProjectId>,
        title: &str,
    ) -> Result<ProductConversation, HarnessError> {
        create_conversation_in(&self.product_store, project_id, title, None)
    }
}
