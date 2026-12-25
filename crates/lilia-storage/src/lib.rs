//! Lilia Storage — product persistence and Agent event projection store (#56).
//!
//! This crate does **not** define Agent Runtime session/tool semantics. Projection
//! repositories persist timeline / todo / artifact / pending product surfaces,
//! while an isolated opaque repository persists resumable runtime bytes.
//! Product domain repositories persist Project / Task / Conversation / Binding.
//! Durable AgentKit MCP/Skills registry files under `$LILIA_HOME/config/` are
//! loaded here for Host / Shared Services.

mod agentkit_registry;
mod artifact_policy;
mod conversation;
mod db;
mod legacy_import;
mod paths;
mod product;
mod product_schema;
mod product_tx;
mod project_consent;
mod repository;
mod runtime_state;
mod sqlite;
mod timeline;
mod workflow_run;
mod writer;

pub use agentkit_registry::{
    AGENTKIT_HOOKS_DOCUMENT_FILE, AGENTKIT_MCP_REGISTRY_FILE, AGENTKIT_PLUGINS_REGISTRY_FILE,
    AGENTKIT_SKILLS_REGISTRY_FILE, AgentkitHookHandler, AgentkitHooksDocument, AgentkitMcpRegistry,
    AgentkitMcpRegistryEntry, AgentkitPluginPackageRef, AgentkitPluginsRegistry,
    AgentkitSkillPackageRef, AgentkitSkillsRegistry, LILIA_PLUGIN_MANIFEST_FILE,
    LiliaPluginContributions, LiliaPluginManifest, load_hooks_document, load_mcp_registry,
    load_mcp_registry_file, load_plugin_manifest, load_plugins_registry, load_skills_registry,
    mcp_registry_path, plugin_manifest_path, plugins_registry_path, plugins_root_path,
    project_hooks_document_path, registry_status_json, save_hooks_document, save_mcp_registry,
    save_plugins_registry, save_skills_registry, skills_registry_path, user_hooks_document_path,
};
pub use artifact_policy::{
    ARTIFACT_DEFAULT_COMPAT_UNTIL, ARTIFACT_STATUS_AVAILABLE, ARTIFACT_STATUS_EXPIRED,
    ARTIFACT_STATUS_INACCESSIBLE, ARTIFACT_STATUS_PINNED, ArtifactPolicyDecision,
    ArtifactRetentionPolicy, apply_retention_for_conversation, evaluate_artifact, pin_artifact_row,
};
pub use db::{Db, DbError, Migration, open_owned_for_reading, open_read_only_connection};
pub use legacy_import::{
    LegacyImportCounts, LegacyImportPreview, LegacyImportReport, LegacyImportedMessage,
    MigrationRunRecord, execute_legacy_import, list_legacy_messages_for_conversation,
    list_migration_runs, preview_legacy_import,
};
pub use paths::{
    AGENT_RUNTIME_DB_FILE, LEGACY_DESKTOP_DB_FILE, LILIA_HOME_ENV, LiliaDataPaths, PRODUCT_DB_FILE,
    PRODUCT_PROJECTIONS_DB_FILE,
};
pub use conversation::UnreadableConversation;
pub use product::{LegacySessionProvenance, SqliteProductStore};
pub use product_schema::{PRODUCT_SCHEMA_VERSION, ensure_product_schema_supported};
pub use product_tx::{
    ConversationLink, NewProductEvent, ProductTx, TaskDependencies, UnreadableTask, Unreferenced,
};
pub use project_consent::{
    HIDDEN, ProjectCommand, ProjectCommandDetail, ProjectCommandForm, ProjectCommandKind,
    ProjectConsent, Runs, visible,
};
pub use repository::{ProductRepository, ensure_expected_revision};
pub use runtime_state::SqliteAgentRuntimeStateStore;
pub use sqlite::SqliteTimelineProjectionStore;
pub use workflow_run::{NewWorkflowRun, WorkflowStepResult};
pub use writer::{HomeWriter, HomeWriterError, WriterHolder, WriterRole};
pub use timeline::{
    InMemoryTimelineProjectionStore, ProjectionApplyResult, TimelineProjectionRepository,
};
