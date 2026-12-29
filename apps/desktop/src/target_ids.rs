use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use lilia_harness::LiliaMode;
use nana_ui::runtime::view::{El, NodeRef, node_ref, on_cleanup, on_mount, use_context};
use nana_ui::runtime::{ComponentView, StableNodeId, UiWorld};
use nana_ui::theme::ThemeAppearance;

use crate::store::{MemoryUse, OutputGroup, WorkbenchTab};

pub const TAB_CONVERSATION: &str = "lilia.workbench.tab.conversation";
pub const TAB_DIFF: &str = "lilia.workbench.tab.diff";
pub const TAB_FILES: &str = "lilia.workbench.tab.files";
pub const TAB_TERMINAL: &str = "lilia.workbench.tab.terminal";
pub const TAB_SUBAGENTS: &str = "lilia.workbench.tab.subagents";
pub const TAB_BROWSER: &str = "lilia.workbench.tab.browser";
pub const TAB_SETTINGS: &str = "lilia.workbench.tab.settings";

pub const MODE_STANDARD: &str = "lilia.workbench.mode.standard";
pub const MODE_CODE: &str = "lilia.workbench.mode.code";
pub const MODE_MINIMAL: &str = "lilia.workbench.mode.minimal";
pub const MODE_CREATOR: &str = "lilia.workbench.mode.creator";

pub const TITLEBAR_NEW_CONVERSATION: &str = "lilia.workbench.titlebar.new-task";
pub const TITLEBAR_SETTINGS: &str = "lilia.workbench.titlebar.settings";
pub const TITLEBAR_SETTINGS_BACK: &str = "lilia.workbench.titlebar.settings-back";
pub const TITLEBAR_MORE_PANELS: &str = "lilia.workbench.titlebar.more-panels";
pub const TITLEBAR_SUBAGENTS_PILL: &str = "lilia.workbench.titlebar.subagents-pill";
pub const TITLEBAR_BROWSER_PILL: &str = "lilia.workbench.titlebar.browser-pill";
pub const DOCK_RESET_LAYOUT: &str = "lilia.workbench.dock.reset-layout";
pub const TITLEBAR_COMMAND_PALETTE: &str = "lilia.workbench.titlebar.command-palette";
pub const TITLEBAR_ARCHIVED_BADGE: &str = "lilia.titlebar.archived-badge";
pub const THEME_LIGHT: &str = "lilia.workbench.theme.light";
pub const THEME_DARK: &str = "lilia.workbench.theme.dark";
pub const THEME_TOGGLE: &str = "lilia.workbench.theme.toggle";

pub const NEW_CONVERSATION: &str = "lilia.workbench.new-task";
pub const SIDEBAR_SEARCH_TOGGLE: &str = "lilia.workbench.sidebar.search-toggle";
pub const SIDEBAR_SEARCH: &str = "lilia.workbench.sidebar.search";
pub const SIDEBAR_MORE_TAGS: &str = "lilia.workbench.sidebar.more-tags";
pub const SIDEBAR_TAG_SEARCH: &str = "lilia.workbench.sidebar.tag-search";
pub const CONVERSATION_LABEL_FIELD: &str = "lilia.sidebar.conversation.label-field";
pub const CONVERSATION_LABEL_ADD: &str = "lilia.sidebar.conversation.label-add";
pub const CONVERSATION_FORK_DIVIDER: &str = "lilia.conversation.fork-divider";
pub const CONVERSATION_SOURCE: &str = "lilia.conversation.source";
pub const SIDEBAR_SORT_TOGGLE: &str = "lilia.workbench.sidebar.sort-toggle";
pub const SIDEBAR_CONTEXT_MENU: &str = "lilia.workbench.sidebar.context-menu";
pub const SIDEBAR_CONTEXT_MENU_BACK: &str = "lilia.workbench.sidebar.context-menu.back";
pub const PROJECT_PREFIX: &str = "lilia.project.";
pub const PROJECT_NEW_CONVERSATION_PREFIX: &str = "lilia.project.new-task.";
pub const PROJECT_MENU_PREFIX: &str = "lilia.project.menu.";
pub const PROJECT_MENU_NEW_CONVERSATION_PREFIX: &str = "lilia.project.menu-new-task.";
pub const PROJECT_SETTINGS_PREFIX: &str = "lilia.project.settings.";
pub const PROJECT_OPEN_DIR_PREFIX: &str = "lilia.project.open-dir.";
pub const PROJECT_ARCHIVE_ALL_PREFIX: &str = "lilia.project.archive-all.";
pub const PROJECT_RENAME_PREFIX: &str = "lilia.project.rename.";
pub const PROJECT_DELETE_PREFIX: &str = "lilia.project.delete.";
pub const CONVERSATION_PREFIX: &str = "lilia.task.";
pub const CONVERSATION_MENU_PREFIX: &str = "lilia.task.menu.";
pub const CONVERSATION_PIN_PREFIX: &str = "lilia.task.pin.";
pub const CONVERSATION_FORK_PREFIX: &str = "lilia.task.fork.";
pub const CONVERSATION_COPY_ID_PREFIX: &str = "lilia.task.copy-id.";
pub const CONVERSATION_CONTINUE_WORKSPACE_PREFIX: &str = "lilia.task.continue-workspace.";
pub const CONVERSATION_OPEN_WINDOW_PREFIX: &str = "lilia.task.open-window.";
pub const CONVERSATION_ARCHIVE_PREFIX: &str = "lilia.task.archive.";
pub const CONVERSATION_QUICK_ARCHIVE_PREFIX: &str = "lilia.task.quick-archive.";
pub const CONVERSATION_RENAME_PREFIX: &str = "lilia.task.rename.";
pub const CONVERSATION_DELETE_PREFIX: &str = "lilia.task.delete.";
pub const CONVERSATION_UNREAD_DOT_PREFIX: &str = "lilia.task.unread.";
pub const CONVERSATION_STOP_PREFIX: &str = "lilia.task.stop.";
pub const SIDEBAR_ACTIVITY: &str = "lilia.sidebar.activity";
pub const SIDEBAR_ACTIVITY_PREFIX: &str = "lilia.sidebar.activity.";
pub const PROJECT_SHOW_MORE_PREFIX: &str = "lilia.project.show-more.";

pub const WORKSPACE_SETTINGS_DIALOG: &str = "lilia.dialog.workspace-settings";
pub const WORKSPACE_SETTINGS_NAME_INPUT: &str = "lilia.dialog.workspace-settings.name";
pub const WORKSPACE_SETTINGS_OPEN_DIR: &str = "lilia.dialog.workspace-settings.open-dir";
pub const WORKSPACE_SETTINGS_COPY_PATH: &str = "lilia.dialog.workspace-settings.copy-path";
pub const WORKSPACE_SETTINGS_PERMISSION_PREFIX: &str =
    "lilia.dialog.workspace-settings.permission.";
pub const WORKSPACE_SETTINGS_REASONING_PREFIX: &str = "lilia.dialog.workspace-settings.reasoning.";
pub const WORKSPACE_SETTINGS_PLAN_MODE: &str = "lilia.dialog.workspace-settings.plan-mode";
pub const WORKSPACE_SETTINGS_SAVE: &str = "lilia.dialog.workspace-settings.save";
pub const WORKSPACE_SETTINGS_CANCEL: &str = "lilia.dialog.workspace-settings.cancel";

pub const STATUS_PROJECT_PICKER: &str = "lilia.status-bar.project-picker";
pub const STATUS_PROJECT_ITEM_PREFIX: &str = "lilia.status-bar.project.";
pub const STATUS_PROJECT_OPEN: &str = "lilia.status-bar.project-open";
pub const STATUS_WORKPLACE: &str = "lilia.status.workplace";
pub const WORKPLACE_DIRECTORY: &str = "lilia.workplace.directory";
pub const WORKPLACE_WORKTREE: &str = "lilia.workplace.worktree";
pub const WORKPLACE_SHOW_CHANGES: &str = "lilia.workplace.show-changes";
pub const WORKPLACE_MERGE: &str = "lilia.workplace.merge";
pub const WORKPLACE_REMOVE_WORKTREE: &str = "lilia.workplace.remove-worktree";
pub const WORKPLACE_PLANNED: &str = "lilia.workplace.planned";
pub const WORKPLACE_BRANCH: &str = "lilia.workplace.branch";
pub const PARALLEL_USE_WORKTREE: &str = "lilia.parallel.use-worktree";
pub const PARALLEL_USE_DIRECTORY: &str = "lilia.parallel.use-directory";
pub const PARALLEL_WAIT: &str = "lilia.parallel.wait";
pub const REPLACE_ANSWERS_DIALOG: &str = "lilia.replace-answers.dialog";
pub const REPLACE_ANSWERS_CANCEL: &str = "lilia.replace-answers.cancel";
pub const REPLACE_ANSWERS_KEEP: &str = "lilia.replace-answers.keep";
pub const REPLACE_ANSWERS_CONFIRM: &str = "lilia.replace-answers.confirm";
pub const PLUGIN_OFFER_DIALOG: &str = "lilia.plugin-offer.dialog";
pub const PLUGIN_OFFER_TICK_PREFIX: &str = "lilia.plugin-offer.tick.";
pub const PLUGIN_OFFER_DECLINE: &str = "lilia.plugin-offer.decline";
pub const PLUGIN_OFFER_ALLOW: &str = "lilia.plugin-offer.allow";
pub const PLUGIN_PANEL: &str = "lilia.plugin-panel";
pub const PLUGIN_PANEL_STEP: &str = "lilia.plugin-panel.step";
pub const PLUGIN_PANEL_ORIGINAL: &str = "lilia.plugin-panel.original";
pub const PROJECT_COMMANDS_DIALOG: &str = "lilia.project-commands.dialog";
pub const PROJECT_COMMANDS_DECLINE: &str = "lilia.project-commands.decline";
pub const PROJECT_COMMANDS_ALLOW: &str = "lilia.project-commands.allow";
pub const MERGE_DIALOG: &str = "lilia.merge.dialog";
pub const MERGE_TARGET_BASE: &str = "lilia.merge.target.base";
pub const MERGE_TARGET_PULL_REQUEST: &str = "lilia.merge.target.pull-request";
pub const MERGE_TARGET_PUSH: &str = "lilia.merge.target.push";
pub const MERGE_PULL_REQUEST_TITLE: &str = "lilia.merge.pull-request-title";
pub const MERGE_PULL_REQUEST_TEXT: &str = "lilia.merge.pull-request-text";
pub const MERGE_REMOVE_WORKTREE: &str = "lilia.merge.remove-worktree";
pub const MERGE_COMMIT_FIRST: &str = "lilia.merge.commit-first";
pub const MERGE_RESOLVE_CONFLICTS: &str = "lilia.merge.resolve-conflicts";
pub const MERGE_CANCEL: &str = "lilia.merge.cancel";
pub const MERGE_CONFIRM: &str = "lilia.merge.confirm";

pub const TASKS_PAGE: &str = "lilia.tasks.page";
pub const TASKS_NEW: &str = "lilia.tasks.new";
pub const TASKS_SEARCH: &str = "lilia.tasks.search";
pub const TASKS_PRIORITY_FILTER: &str = "lilia.tasks.filter.priority";
pub const TASKS_TAG_FILTER: &str = "lilia.tasks.filter.tag";
pub const TASKS_MILESTONE_FILTER: &str = "lilia.tasks.filter.milestone";
pub const TAG_SEARCH: &str = "lilia.tasks.filter.tag.search";
pub const OVERVIEW_TAB: &str = "lilia.tasks.tab.overview";
pub const OVERVIEW_RETRY: &str = "lilia.overview.retry";
pub const OVERVIEW_USAGE_RANGE: &str = "lilia.overview.usage.range";
pub const OVERVIEW_USAGE_RETRY: &str = "lilia.overview.usage.retry";
pub const TASKS_TAB: &str = "lilia.tasks.tab.tasks";
pub const MILESTONES_TAB: &str = "lilia.tasks.tab.milestones";
pub const TASKS_RETRY: &str = "lilia.tasks.retry";
pub const TASK_DETAIL: &str = "lilia.tasks.detail";
pub const TASK_OUTPUTS: &str = "lilia.tasks.detail.outputs";
pub const OUTPUTS_TITLE: &str = "lilia.outputs.title";
pub const OUTPUTS_RETRY: &str = "lilia.outputs.retry";
pub const TASK_CLOSE: &str = "lilia.tasks.detail.close";
pub const TASK_MENU: &str = "lilia.tasks.detail.menu";
pub const TASK_ARCHIVE: &str = "lilia.tasks.detail.archive";
pub const TASK_DELETE: &str = "lilia.tasks.detail.delete";
pub const TASK_TITLE: &str = "lilia.tasks.detail.title";
pub const TASK_DESCRIPTION: &str = "lilia.tasks.detail.description";
pub const TASK_STATUS: &str = "lilia.tasks.detail.status";
pub const TASK_BLOCKED_REASON: &str = "lilia.tasks.detail.blocked-reason";
pub const TASK_PRIORITY: &str = "lilia.tasks.detail.priority";
pub const MILESTONE_SEARCH: &str = "lilia.tasks.milestone.search";
pub const TASK_MILESTONE: &str = "lilia.tasks.detail.milestone";
pub const TASK_ADD_TAG: &str = "lilia.tasks.detail.tag.add";
pub const TASK_NEW_TAG: &str = "lilia.tasks.detail.tag.new";
pub const TASK_ADD_CRITERION: &str = "lilia.tasks.detail.criterion.add";
pub const TASK_NEW_CRITERION: &str = "lilia.tasks.detail.criterion.new";
pub const TASK_START: &str = "lilia.tasks.detail.start";
pub const TASK_START_FLOW: &str = "lilia.tasks.detail.start-flow";
pub const TASK_MANAGE_AUTOMATIONS: &str = "lilia.tasks.detail.manage-automations";
pub const TASK_START_CONVERSATION: &str = "lilia.tasks.detail.start-conversation";
pub const TASK_COMPLETE: &str = "lilia.tasks.detail.complete";
pub const TASK_SAVE_EDITS: &str = "lilia.tasks.detail.save-edits";
pub const TASK_KEEP_EDITS: &str = "lilia.tasks.detail.keep-edits";
pub const TASK_DROP_EDITS: &str = "lilia.tasks.detail.drop-edits";
pub const TASK_ADD_DEPENDENCY: &str = "lilia.tasks.detail.dependency.add";
pub const TASK_DEPENDENCY_SEARCH: &str = "lilia.tasks.detail.dependency.search";
pub const TASK_READY_REMINDER: &str = "lilia.tasks.detail.ready-reminder";
pub const START_EARLY_DIALOG: &str = "lilia.tasks.start-early";
pub const START_EARLY_CANCEL: &str = "lilia.tasks.start-early.cancel";
pub const START_EARLY_CONFIRM: &str = "lilia.tasks.start-early.confirm";
pub const MILESTONES_NEW: &str = "lilia.milestones.new";
pub const MILESTONE_TITLE: &str = "lilia.milestones.detail.title";
pub const MILESTONE_DESCRIPTION: &str = "lilia.milestones.detail.description";
pub const MILESTONE_STATUS: &str = "lilia.milestones.detail.status";
pub const MILESTONE_START: &str = "lilia.milestones.detail.start";
pub const MILESTONE_DUE: &str = "lilia.milestones.detail.due";
pub const MILESTONE_ADD_TASK: &str = "lilia.milestones.detail.task.add";
pub const MILESTONE_COMPLETE: &str = "lilia.milestones.detail.complete";
pub const MILESTONE_SPLIT: &str = "lilia.milestones.detail.split";
pub const MILESTONE_NOTE_ASK: &str = "lilia.milestones.detail.note.ask";
pub const MILESTONE_NOTE_BASIS: &str = "lilia.milestones.detail.note.basis";
pub const MILESTONE_NOTE_SOURCE: &str = "lilia.milestones.detail.note.source";
pub const MILESTONE_MENU: &str = "lilia.milestones.detail.menu";
pub const MILESTONE_DELETE: &str = "lilia.milestones.detail.delete";
pub const DESIGN_TAB: &str = "lilia.tasks.tab.design";
pub const DESIGN_NEW: &str = "lilia.assets.new";
pub const PRINCIPLES_NEW: &str = "lilia.assets.new.principle";
pub const DIAGRAMS_NEW: &str = "lilia.assets.new.diagram";
pub const DIAGRAMS_LET_AGENT: &str = "lilia.assets.new.agent";
pub const DIAGRAMS_EMPTY_NEW: &str = "lilia.assets.empty.new";
pub const DIAGRAMS_EMPTY_LET_AGENT: &str = "lilia.assets.empty.agent";
pub const ASSETS_RETRY: &str = "lilia.assets.retry";
pub const ASSET_TITLE: &str = "lilia.assets.detail.title";
pub const PRINCIPLE_TEXT: &str = "lilia.principles.detail.text";
pub const PRINCIPLE_SCOPE: &str = "lilia.principles.detail.scope";
pub const PRINCIPLE_EXAMPLES: &str = "lilia.principles.detail.examples";
pub const PRINCIPLE_COUNTEREXAMPLES: &str = "lilia.principles.detail.counterexamples";
pub const PRINCIPLE_USAGE: &str = "lilia.principles.detail.usage";
pub const ASSET_MENU: &str = "lilia.assets.detail.menu";
pub const ASSET_DELETE: &str = "lilia.assets.detail.delete";
pub const ASSET_CANCEL: &str = "lilia.assets.detail.cancel";
pub const ASSET_SAVE: &str = "lilia.assets.detail.save";
pub const ASSET_HISTORY: &str = "lilia.assets.detail.history";
pub const MEMORIES_PAGE: &str = "lilia.memories.page";
pub const MEMORIES_NEW: &str = "lilia.memories.new";
pub const MEMORIES_EMPTY_NEW: &str = "lilia.memories.empty.new";
pub const MEMORIES_EMPTY_CLEAR: &str = "lilia.memories.empty.clear";
pub const MEMORIES_SEARCH: &str = "lilia.memories.search";
pub const MEMORIES_FILTER: &str = "lilia.memories.filter";
pub const MEMORIES_FILTER_CLEAR: &str = "lilia.memories.filter.clear";
pub const MEMORIES_RETRY: &str = "lilia.memories.retry";
pub const MEMORIES_MORE: &str = "lilia.memories.more";
pub const MEMORY_DETAIL: &str = "lilia.memories.detail";
pub const MEMORY_TITLE: &str = "lilia.memories.detail.title";
pub const MEMORY_TEXT: &str = "lilia.memories.detail.text";
pub const MEMORY_PLACE: &str = "lilia.memories.detail.place";
pub const MEMORY_ADD_TAG: &str = "lilia.memories.detail.add-tag";
pub const MEMORY_NEW_TAG: &str = "lilia.memories.detail.new-tag";
pub const MEMORY_ALWAYS: &str = "lilia.memories.detail.always";
pub const MEMORY_SOURCE: &str = "lilia.memories.detail.source";
pub const MEMORY_MENU: &str = "lilia.memories.detail.menu";
pub const MEMORY_ARCHIVE: &str = "lilia.memories.detail.archive";
pub const MEMORY_DELETE: &str = "lilia.memories.detail.delete";
pub const MEMORY_STATE: &str = "lilia.memories.detail.state";
pub const MEMORY_HISTORY: &str = "lilia.memories.detail.history";
pub const MEMORY_CANCEL: &str = "lilia.memories.detail.cancel";
pub const MEMORY_SAVE: &str = "lilia.memories.detail.save";
pub const MEMORY_UNDO_MERGE: &str = "lilia.memories.undo-merge";
pub const MEMORY_MERGE_DIALOG: &str = "lilia.memories.merge";
pub const MEMORY_MERGE_TEXT: &str = "lilia.memories.merge.text";
pub const MEMORY_MERGE_CANCEL: &str = "lilia.memories.merge.cancel";
pub const MEMORY_MERGE_CONFIRM: &str = "lilia.memories.merge.confirm";
pub const VERSIONS_BACK: &str = "lilia.versions.back";
pub const VERSIONS_OLDER: &str = "lilia.versions.older";
pub const VERSIONS_RETRY: &str = "lilia.versions.retry";
pub const VERSIONS_RESTORE: &str = "lilia.versions.restore";
pub const DIAGRAM_ENLARGE: &str = "lilia.diagrams.detail.enlarge";
pub const DIAGRAM_LOST_SEEN: &str = "lilia.diagrams.lost.seen";
pub const DIAGRAM_NOTE: &str = "lilia.diagrams.detail.note";
pub const DIAGRAM_ADD_NODE: &str = "lilia.diagrams.detail.add-node";
pub const DIAGRAM_ADD_EDGE: &str = "lilia.diagrams.detail.add-edge";
pub const DIAGRAM_NODE_NAME: &str = "lilia.diagrams.node.name";
pub const DIAGRAM_NODE_NOTE: &str = "lilia.diagrams.node.note";
pub const DIAGRAM_NODE_PATH: &str = "lilia.diagrams.node.path";
pub const DIAGRAM_EDGE_FROM: &str = "lilia.diagrams.edge.from";
pub const DIAGRAM_EDGE_TO: &str = "lilia.diagrams.edge.to";
pub const DIAGRAM_EDGE_NOTE: &str = "lilia.diagrams.edge.note";
pub const DIAGRAM_NODE_SEARCH: &str = "lilia.diagrams.edge.search";
pub const DIAGRAM_PART_DONE: &str = "lilia.diagrams.part.done";
pub const DIAGRAM_LET_AGENT: &str = "lilia.diagrams.detail.agent";
pub const DIAGRAM_DIALOG: &str = "lilia.diagrams.enlarged";
pub const TASK_PRINCIPLES: &str = "lilia.tasks.detail.principles";
pub const NEW_MILESTONE_DIALOG: &str = "lilia.milestones.new-dialog";
pub const NEW_MILESTONE_TITLE: &str = "lilia.milestones.new-dialog.title";
pub const NEW_MILESTONE_DESCRIPTION: &str = "lilia.milestones.new-dialog.description";
pub const NEW_MILESTONE_START: &str = "lilia.milestones.new-dialog.start";
pub const NEW_MILESTONE_DUE: &str = "lilia.milestones.new-dialog.due";
pub const NEW_MILESTONE_CANCEL: &str = "lilia.milestones.new-dialog.cancel";
pub const NEW_MILESTONE_CREATE: &str = "lilia.milestones.new-dialog.create";
pub const AUTOMATIONS_TAB: &str = "lilia.tasks.tab.automations";
pub const AUTOMATIONS_NEW: &str = "lilia.automations.new";
pub const AUTOMATIONS_RETRY: &str = "lilia.automations.retry";
pub const AUTOMATION_RUN_NOW: &str = "lilia.automations.detail.run";
pub const AUTOMATION_MENU: &str = "lilia.automations.detail.menu";
pub const AUTOMATION_EDIT: &str = "lilia.automations.detail.edit";
pub const AUTOMATION_TOGGLE: &str = "lilia.automations.detail.toggle";
pub const AUTOMATION_DELETE: &str = "lilia.automations.detail.delete";
pub const AUTOMATION_STOP: &str = "lilia.automations.detail.stop";
pub const RUN_TASK: &str = "lilia.automations.run-detail.task";
pub const RUN_MENU: &str = "lilia.automations.run-detail.menu";
pub const RUN_CHANGE_LIMIT: &str = "lilia.automations.run-detail.menu.limit";
pub const RUN_AUTOMATION: &str = "lilia.automations.run-detail.menu.automation";
pub const RUN_APPROVE: &str = "lilia.automations.run-detail.approve";
pub const RUN_SEND_BACK: &str = "lilia.automations.run-detail.send-back";
pub const RUN_COMMENT: &str = "lilia.automations.run-detail.comment";
pub const RUN_SEND_COMMENT: &str = "lilia.automations.run-detail.comment.send";
pub const RUN_CANCEL_COMMENT: &str = "lilia.automations.run-detail.comment.cancel";
pub const RUN_RETRY: &str = "lilia.automations.run-detail.retry";
pub const RUN_STOP_RETRYING: &str = "lilia.automations.run-detail.stop-retrying";
pub const RUN_SKIP: &str = "lilia.automations.run-detail.skip";
pub const RUN_RAISE_LIMIT: &str = "lilia.automations.run-detail.raise-limit";
pub const RUN_LIMIT: &str = "lilia.automations.run-detail.limit";
pub const RUN_SAVE_LIMIT: &str = "lilia.automations.run-detail.limit.save";
pub const RUN_CANCEL_LIMIT: &str = "lilia.automations.run-detail.limit.cancel";
pub const AUTOMATION_EARLIER_RUNS: &str = "lilia.automations.detail.runs.earlier";
pub const AUTOMATION_EDITOR: &str = "lilia.automations.editor";
pub const AUTOMATION_NAME: &str = "lilia.automations.editor.name";
pub const AUTOMATION_RHYTHM: &str = "lilia.automations.editor.rhythm";
pub const AUTOMATION_TIME: &str = "lilia.automations.editor.time";
pub const AUTOMATION_WEEKDAYS: &str = "lilia.automations.editor.weekdays";
pub const AUTOMATION_MONTH_DAY: &str = "lilia.automations.editor.month-day";
pub const AUTOMATION_EVERY: &str = "lilia.automations.editor.every";
pub const AUTOMATION_UNIT: &str = "lilia.automations.editor.unit";
pub const AUTOMATION_RULE: &str = "lilia.automations.editor.rule";
pub const AUTOMATION_TIMEZONE: &str = "lilia.automations.editor.timezone";
pub const AUTOMATION_DATE: &str = "lilia.automations.editor.date";
pub const AUTOMATION_MISSED: &str = "lilia.automations.editor.missed";
pub const AUTOMATION_ADD_STEP: &str = "lilia.automations.editor.add-step";
pub const AUTOMATION_ROLE: &str = "lilia.automations.editor.role";
pub const AUTOMATION_AGENT: &str = "lilia.automations.editor.agent";
pub const AUTOMATION_AGENT_NOTE: &str = "lilia.automations.editor.agent-note";
pub const AUTOMATION_QUESTION: &str = "lilia.automations.editor.question";
pub const AUTOMATION_SEND_BACK_TO: &str = "lilia.automations.editor.send-back-to";
pub const AUTOMATION_ASKED: &str = "lilia.automations.editor.condition.step";
pub const AUTOMATION_DECIDING: &str = "lilia.automations.editor.condition.when";
pub const AUTOMATION_OUTCOME: &str = "lilia.automations.editor.condition.then";
pub const AUTOMATION_ROUNDS: &str = "lilia.automations.editor.condition.times";
pub const AUTOMATION_WAIT_FOR: &str = "lilia.automations.editor.wait.for";
pub const AUTOMATION_WAIT_TIME: &str = "lilia.automations.editor.wait.time";
pub const AUTOMATION_RETRIES: &str = "lilia.automations.editor.retries";
pub const AUTOMATION_RETRY_AFTER: &str = "lilia.automations.editor.retry-after";
pub const AUTOMATION_PERMISSION: &str = "lilia.automations.editor.permission";
pub const AUTOMATION_PROMPT: &str = "lilia.automations.editor.prompt";
pub const AUTOMATION_COST_LIMIT: &str = "lilia.automations.editor.cost-limit";
pub const AUTOMATION_PROJECT: &str = "lilia.automations.editor.project";
pub const AUTOMATION_CANCEL: &str = "lilia.automations.editor.cancel";
pub const AUTOMATION_NEW_CONVERSATION: &str = "lilia.automations.editor.new-conversation";
pub const AUTOMATION_GONE: &str = "lilia.automations.editor.gone";
pub const AUTOMATION_CONFLICT: &str = "lilia.automations.editor.conflict";
pub const AUTOMATION_RELOAD: &str = "lilia.automations.editor.reload";
pub const AUTOMATION_SAVE: &str = "lilia.automations.editor.save";
pub const COMPLETE_EARLY_DIALOG: &str = "lilia.milestones.complete-early";
pub const COMPLETE_EARLY_CANCEL: &str = "lilia.milestones.complete-early.cancel";
pub const COMPLETE_EARLY_CONFIRM: &str = "lilia.milestones.complete-early.confirm";
pub const DATE_PICKER: &str = "lilia.date-picker";
pub const DATE_CLEAR: &str = "lilia.date-picker.clear";
pub const NEW_TASK_DIALOG: &str = "lilia.tasks.new-dialog";
pub const NEW_TASK_TITLE: &str = "lilia.tasks.new-dialog.title";
pub const NEW_TASK_DESCRIPTION: &str = "lilia.tasks.new-dialog.description";
pub const NEW_TASK_PRIORITY: &str = "lilia.tasks.new-dialog.priority";
pub const NEW_TASK_TAGS: &str = "lilia.tasks.new-dialog.tags";
pub const NEW_TASK_CANCEL: &str = "lilia.tasks.new-dialog.cancel";
pub const NEW_TASK_CREATE: &str = "lilia.tasks.new-dialog.create";
pub const NEW_TASK_CREATE_AND_START: &str = "lilia.tasks.new-dialog.create-and-start";
pub const STATUS_CONTEXT_RING: &str = "lilia.status-bar.context-ring";

pub const COMPOSER_INPUT: &str = "lilia.task-session.composer.input";
pub const COMPOSER_SEND: &str = "lilia.task-session.composer.send";
pub const COMPOSER_STOP: &str = "lilia.task-session.composer.stop";
pub const COMPOSER_QUICK_ACTIONS: &str = "lilia.task-session.composer.quick-actions";
pub const COMPOSER_ATTACH_FILES: &str = "lilia.task-session.composer.attach-files";
pub const COMPOSER_PASTE_IMAGE: &str = "lilia.task-session.composer.paste-image";
pub const COMPOSER_COMPACT: &str = "lilia.task-session.composer.compact";
pub const COMPOSER_FORK: &str = "lilia.task-session.composer.fork";
pub const COMPOSER_MODE_MENU: &str = "lilia.task-session.composer.mode-menu";
pub const COMPOSER_MODE_MANAGE: &str = "lilia.task-session.composer.mode-manage";
pub const COMPOSER_PROFILE_PREFIX: &str = "lilia.task-session.composer.profile.";
pub const COMPOSER_MODEL_MENU: &str = "lilia.task-session.composer.model-menu";
pub const COMPOSER_MODEL_CONFIGURE: &str = "lilia.task-session.composer.model-configure";
pub const COMPOSER_MODEL_ITEM_PREFIX: &str = "lilia.task-session.composer.model.";
pub const COMPOSER_MODEL_MANAGE: &str = "lilia.task-session.composer.model-manage";
pub const COMPOSER_CONVERSATION_MODEL_CLEAR: &str = "lilia.task-session.composer.model-clear";
pub const COMPOSER_REASONING_MENU: &str = "lilia.task-session.composer.reasoning-menu";
pub const COMPOSER_REASONING_PREFIX: &str = "lilia.task-session.composer.reasoning.";
pub const COMPOSER_PLAN_TOGGLE: &str = "lilia.task-session.composer.plan-toggle";
pub const COMPOSER_PERMISSION_PREFIX: &str = "lilia.task-session.composer.permission.";
pub const COMPOSER_EDIT_CANCEL: &str = "lilia.task-session.composer.edit-cancel";
pub const COMPOSER_REFUSED_FILES_CLOSE: &str = "lilia.task-session.composer.refused-files-close";
pub const COMPOSER_EDITOR_FILE_SKIP_PREFIX: &str = "lilia.task-session.composer.editor-file-skip.";
pub const COMPOSER_ATTACHMENT_REMOVE_PREFIX: &str =
    "lilia.task-session.composer.attachment-remove.";
pub const COMPOSER_ATTACHMENT_PREVIEW_PREFIX: &str =
    "lilia.task-session.composer.attachment-preview.";
pub const COMPOSER_TODO_STRIP: &str = "lilia.task-session.composer.todo-strip";
pub const COMPOSER_TODO_TOGGLE: &str = "lilia.task-session.composer.todo-toggle";
pub const COMPOSER_COST_LIMIT_PREFIX: &str = "lilia.task-session.composer.cost-limit.";
pub const SUBAGENT_APPROVAL_PREFIX: &str = "lilia.task-session.subagent-approval.";
pub const AGENT_PROCESS_STOP_PREFIX: &str = "lilia.terminal.process-stop.";
pub const COMPOSER_QUEUE_STRIP: &str = "lilia.task-session.composer.queue-strip";
pub const COMPOSER_QUEUE_EDIT_PREFIX: &str = "lilia.task-session.composer.queue-edit.";
pub const COMPOSER_QUEUE_CANCEL_PREFIX: &str = "lilia.task-session.composer.queue-cancel.";
pub const COMPOSER_QUEUE_STEER_PREFIX: &str = "lilia.task-session.composer.queue-steer.";
pub const CONVERSATION_ARCHIVED_BANNER: &str = "lilia.task-session.archived.banner";
pub const CONVERSATION_UNARCHIVE: &str = "lilia.task-session.archived.unarchive";
pub const CONVERSATION_UNREADABLE_DELETE: &str = "lilia.task-session.unreadable.delete";
pub const CONVERSATION_ARCHIVED_NEW_CONVERSATION: &str = "lilia.task-session.archived.new-task";
pub const TIMELINE: &str = "lilia.task-session.timeline";
pub const TIMELINE_JUMP_BOTTOM: &str = "lilia.task-session.timeline.jump-bottom";
pub const WELCOME_CONFIGURE_PROVIDER: &str = "lilia.welcome.configure-provider";
pub const USAGE_OVERVIEW_CARD: &str = "lilia.welcome.usage-overview";
pub const USAGE_HEATMAP_GRID: &str = "lilia.welcome.usage-heatmap";
pub const USAGE_TAB_OVERVIEW: &str = "lilia.welcome.usage-tab-overview";
pub const USAGE_TAB_MODELS: &str = "lilia.welcome.usage-tab-models";
pub const USAGE_RANGE_ALL: &str = "lilia.welcome.usage-range-all";
pub const USAGE_RANGE_30D: &str = "lilia.welcome.usage-range-30d";
pub const USAGE_RANGE_7D: &str = "lilia.welcome.usage-range-7d";
pub const STREAMING_REPLY_ROW: &str = "lilia.task-session.streaming-reply";
pub const STREAMING_TOOLS_LIST: &str = "lilia.task-session.streaming-tools";
pub const STREAMING_TOOL_CARD_PREFIX: &str = "lilia.task-session.streaming-tool.";
pub const CONVERSATION_SEARCH_BAR: &str = "lilia.task-session.search.bar";
pub const CONVERSATION_SEARCH_INPUT: &str = "lilia.task-session.search.input";
pub const CONVERSATION_SEARCH_PREV: &str = "lilia.task-session.search.prev";
pub const CONVERSATION_SEARCH_NEXT: &str = "lilia.task-session.search.next";
pub const CONVERSATION_SEARCH_CLOSE: &str = "lilia.task-session.search.close";
pub const MARKDOWN_CODE_COPY_PREFIX: &str = "lilia.markdown.code-copy.";
pub const CHECKPOINT_RESTORE_DIALOG: &str = "lilia.checkpoint.restore-dialog";
pub const CHECKPOINT_RESTORE_REWIND_CHECK: &str = "lilia.checkpoint.restore-rewind";
/// Followed by the path.
pub const CHECKPOINT_RESTORE_ANYWAY_PREFIX: &str = "lilia.checkpoint.restore-anyway.";
pub const CHECKPOINT_RESTORE_CONFIRM: &str = "lilia.checkpoint.restore-confirm";
pub const CHECKPOINT_RESTORE_CANCEL: &str = "lilia.checkpoint.restore-cancel";
pub const TIMELINE_EXPAND_PREFIX: &str = "lilia.timeline.expand.";
pub const TIMELINE_INSPECT_PREFIX: &str = "lilia.timeline.inspect.";
pub const TIMELINE_QUOTE_PREFIX: &str = "lilia.timeline.quote.";
pub const TIMELINE_COPY_PREFIX: &str = "lilia.timeline.copy.";
pub const TIMELINE_EDIT_PREFIX: &str = "lilia.timeline.edit.";
pub const TIMELINE_RETRY_PREFIX: &str = "lilia.timeline.retry.";
pub const TIMELINE_REGENERATE_PREFIX: &str = "lilia.timeline.regenerate.";
pub const TIMELINE_FORK_PREFIX: &str = "lilia.timeline.fork.";
pub const TIMELINE_RESTORE_CHECKPOINT_PREFIX: &str = "lilia.timeline.restore-checkpoint.";
pub const TURN_RESULT_PREFIX: &str = "lilia.turn-result.card.";
pub const TURN_RESULT_CHANGES_PREFIX: &str = "lilia.turn-result.changes.";
pub const TURN_RESULT_OUTPUTS_PREFIX: &str = "lilia.turn-result.outputs.";
pub const TURN_RESULT_UNDO_PREFIX: &str = "lilia.turn-result.undo.";
pub const CONVERSATION_UNDO_ROW_PREFIX: &str = "lilia.undo.row.";
pub const CONVERSATION_UNDO_TAKE_BACK: &str = "lilia.undo.take-back";
pub const PLAN_FEEDBACK_PREFIX: &str = "lilia.plan.feedback.";
pub const PLAN_CANCEL_PREFIX: &str = "lilia.plan.cancel.";
pub const PLAN_REVISE_PREFIX: &str = "lilia.plan.revise.";
pub const PLAN_APPROVE_PREFIX: &str = "lilia.plan.approve.";
pub const ASK_USER_OPTION_PREFIX: &str = "lilia.ask-user.option.";
pub const ASK_USER_FREE_TEXT_PREFIX: &str = "lilia.ask-user.free-text.";
pub const ASK_USER_CANCEL_PREFIX: &str = "lilia.ask-user.cancel.";
pub const ASK_USER_SUBMIT_PREFIX: &str = "lilia.ask-user.submit.";

pub const INSPECTOR: &str = "lilia.task-session.inspector";
pub const INSPECTOR_TOGGLE: &str = "lilia.task-session.inspector.toggle";
pub const INSPECTOR_CLOSE: &str = "lilia.task-session.inspector.close";

pub const DIFF_REFRESH: &str = "lilia.diff.refresh";
pub const DIFF_SCOPE_CONVERSATION: &str = "lilia.diff.scope.conversation";
pub const DIFF_SCOPE_LAST_TURN: &str = "lilia.diff.scope.last-turn";
pub const DIFF_SCOPE_REPOSITORY: &str = "lilia.diff.scope.repository";
pub const DIFF_CHANGE_PREFIX: &str = "lilia.diff.change.";
pub const DIFF_CHANGE_FULL: &str = "lilia.diff.change.full";
pub const DIFF_COMMENT_INPUT: &str = "lilia.diff.comment.input";
pub const DIFF_COMMENT_SAVE: &str = "lilia.diff.comment.save";
pub const DIFF_COMMENT_CANCEL: &str = "lilia.diff.comment.cancel";
pub const DIFF_COMMENT_EDIT_PREFIX: &str = "lilia.diff.comment.edit.";
pub const DIFF_COMMENT_DELETE_PREFIX: &str = "lilia.diff.comment.delete.";
pub const DIFF_COMMENTS_SEND: &str = "lilia.diff.comments.send";
pub const DIFF_CHANGES_COMMIT_TOGGLE: &str = "lilia.diff.changes.commit";
pub const DIFF_VIEW_UNSTAGED: &str = "lilia.diff.view.unstaged";
pub const DIFF_VIEW_STAGED: &str = "lilia.diff.view.staged";
pub const DIFF_COMMIT_INPUT: &str = "lilia.diff.commit.input";
pub const DIFF_COMMIT_SUBMIT: &str = "lilia.diff.commit.submit";
pub const DIFF_FOCUS_CLEAR: &str = "lilia.diff.focus-clear";
pub const DIFF_FILE_PREFIX: &str = "lilia.diff.file.";
pub const DIFF_FILE_MENU_PREFIX: &str = "lilia.diff.file.menu.";
pub const DIFF_FILE_STAGE_PREFIX: &str = "lilia.diff.file.stage.";
pub const DIFF_FILE_UNSTAGE_PREFIX: &str = "lilia.diff.file.unstage.";
pub const DIFF_FILE_DISCARD_PREFIX: &str = "lilia.diff.file.discard.";
pub const DIFF_DETAIL_OPEN_FILE: &str = "lilia.diff.detail.open-file";
pub const DIFF_DETAIL_STAGE_FILE: &str = "lilia.diff.detail.stage-file";
pub const DIFF_DETAIL_UNSTAGE_FILE: &str = "lilia.diff.detail.unstage-file";
pub const DIFF_DETAIL_DISCARD_FILE: &str = "lilia.diff.detail.discard-file";
pub const DIFF_VIEW: &str = "lilia.diff.view";
pub const DIFF_REMOTE_MENU: &str = "lilia.diff.remote-menu";
pub const DIFF_GIT_FETCH: &str = "lilia.diff.git.fetch";
pub const DIFF_GIT_PULL: &str = "lilia.diff.git.pull";
pub const DIFF_GIT_PUSH: &str = "lilia.diff.git.push";
pub const DIFF_GIT_STASH_PUSH: &str = "lilia.diff.git.stash-push";
pub const DIFF_GIT_STASH_POP: &str = "lilia.diff.git.stash-pop";
pub const DIFF_STAGE_ALL: &str = "lilia.diff.stage-all";
pub const DIFF_UNSTAGE_ALL: &str = "lilia.diff.unstage-all";
pub const DIFF_BRANCH_SELECT: &str = "lilia.diff.branch-select";
pub const DIFF_NEW_BRANCH_TOGGLE: &str = "lilia.diff.new-branch.toggle";
pub const DIFF_NEW_BRANCH_INPUT: &str = "lilia.diff.new-branch.input";
pub const DIFF_NEW_BRANCH_CREATE: &str = "lilia.diff.new-branch.create";
pub const DIFF_NEW_BRANCH_CANCEL: &str = "lilia.diff.new-branch.cancel";
pub const DIFF_SUBTAB_CHANGES: &str = "lilia.diff.subtab.changes";
pub const DIFF_SUBTAB_LOG: &str = "lilia.diff.subtab.log";
pub const DIFF_SUBTAB_STASHES: &str = "lilia.diff.subtab.stashes";
pub const DIFF_SUBTAB_WORKTREES: &str = "lilia.diff.subtab.worktrees";
pub const DIFF_WORKTREE_PATH_INPUT: &str = "lilia.diff.worktree.path";
pub const DIFF_WORKTREE_BRANCH_INPUT: &str = "lilia.diff.worktree.branch";
pub const DIFF_WORKTREE_ADD: &str = "lilia.diff.worktree.add";
pub const DIFF_WORKTREE_REMOVE_PREFIX: &str = "lilia.diff.worktree.remove.";

pub const FILES_REFRESH: &str = "lilia.files.refresh";
pub const FILES_FILTER: &str = "lilia.files.filter";
pub const FILES_NEW_TOGGLE: &str = "lilia.files.new-toggle";
pub const FILES_NEW_INPUT: &str = "lilia.files.new.input";
pub const FILES_NEW_CREATE: &str = "lilia.files.new.create";
pub const FILES_NEW_CANCEL: &str = "lilia.files.new.cancel";
pub const FILES_NEW_DIR_TOGGLE: &str = "lilia.files.new-dir.toggle";
pub const FILES_NEW_DIR_INPUT: &str = "lilia.files.new-dir.input";
pub const FILES_NEW_DIR_CREATE: &str = "lilia.files.new-dir.create";
pub const FILES_NEW_DIR_CANCEL: &str = "lilia.files.new-dir.cancel";
pub const FILES_RENAME_INPUT: &str = "lilia.files.rename.input";
pub const FILES_RENAME_SUBMIT: &str = "lilia.files.rename.submit";
pub const FILES_RENAME_CANCEL: &str = "lilia.files.rename.cancel";
pub const FILES_DIR_RENAME: &str = "lilia.files.dir.rename";
pub const FILES_DIR_DELETE: &str = "lilia.files.dir.delete";
pub const FILES_MODE_TREE: &str = "lilia.files.mode.tree";
pub const FILES_MODE_SEARCH: &str = "lilia.files.mode.search";
pub const FILES_CONTENT_SEARCH_INPUT: &str = "lilia.files.content-search.input";
pub const FILES_CONTENT_SEARCH_PREV: &str = "lilia.files.content-search.prev";
pub const FILES_CONTENT_SEARCH_NEXT: &str = "lilia.files.content-search.next";
pub const FILES_CONTENT_SEARCH_HIT_PREFIX: &str = "lilia.files.content-search.hit.";
pub const FILES_TREE: &str = "lilia.files.tree";
pub const FILES_SAVE: &str = "lilia.files.save";
pub const FILES_RENAME: &str = "lilia.files.rename";
pub const FILES_DELETE: &str = "lilia.files.delete";
pub const FILES_FIND_REPLACE: &str = "lilia.files.find-replace";
pub const FILES_EDITOR: &str = "lilia.files.editor";
pub const FILES_DIAGNOSTICS_SCOPE: &str = "lilia.files.diagnostics.scope";
pub const FILES_DIAGNOSTIC_PREFIX: &str = "lilia.files.diagnostic.";

pub const TERMINAL_SUBTAB_INTERACTIVE: &str = "lilia.terminal.subtab.interactive";
pub const TERMINAL_SUBTAB_AGENT: &str = "lilia.terminal.subtab.agent";
pub const TERMINAL_NEW_TAB: &str = "lilia.terminal.new-tab";
pub const TERMINAL_SHELL_MENU: &str = "lilia.terminal.shell-menu";
pub const TERMINAL_SHELL_PREFIX: &str = "lilia.terminal.shell.";
pub const TERMINAL_EMPTY_NEW_TAB: &str = "lilia.terminal.empty.new-tab";
pub const TERMINAL_STOP_AGENT: &str = "lilia.terminal.agent.stop";
pub const TERMINAL_FOCUS_CLEAR: &str = "lilia.terminal.agent.focus-clear";
pub const TERMINAL_PTY_TAB_PREFIX: &str = "lilia.terminal.pty-tab.";
pub const TERMINAL_PTY_VIEW: &str = "lilia.terminal.pty.view";
pub const TERMINAL_CMD_INTERRUPT: &str = "lilia.terminal.cmd.interrupt";
pub const TERMINAL_CMD_COPY: &str = "lilia.terminal.cmd.copy";
pub const TERMINAL_CMD_PASTE: &str = "lilia.terminal.cmd.paste";
pub const TERMINAL_MORE_MENU: &str = "lilia.terminal.more-menu";

pub const SUBAGENTS_SUBTAB_LIST: &str = "lilia.subagents.subtab.list";
pub const SUBAGENTS_SUBTAB_TRAJECTORY: &str = "lilia.subagents.subtab.trajectory";
pub const SUBAGENTS_EXPORT: &str = "lilia.subagents.export";
pub const SUBAGENTS_FOCUS_CLEAR: &str = "lilia.subagents.focus-clear";
pub const SUBAGENT_TOGGLE_PREFIX: &str = "lilia.subagents.toggle.";
pub const SUBAGENT_ABORT_PREFIX: &str = "lilia.subagents.abort.";
pub const SUBAGENT_CONTINUE_PREFIX: &str = "lilia.subagents.continue.";
pub const SUBAGENT_CONTINUE_CONFIRM: &str = "lilia.subagents.continue-confirm";
pub const SUBAGENT_CONTINUE_CANCEL: &str = "lilia.subagents.continue-cancel";
pub const SUBAGENT_DETAILS_RETRY: &str = "lilia.subagents.details-retry";
pub const SUBAGENT_WORKTREE_DIFF_PREFIX: &str = "lilia.subagents.worktree.diff.";
pub const SUBAGENT_WORKTREE_MERGE_PREFIX: &str = "lilia.subagents.worktree.merge.";
pub const SUBAGENT_WORKTREE_CLEANUP_PREFIX: &str = "lilia.subagents.worktree.cleanup.";
pub const SUBAGENT_WORKTREE_DIFF_DIALOG: &str = "lilia.subagents.worktree.diff-dialog";

pub const TOAST_DISMISS: &str = "lilia.toast.dismiss";
pub const TOAST_ACTION: &str = "lilia.toast.action";
pub const PLUGINS_REFRESH: &str = "lilia.plugins.refresh";
pub const PLUGINS_SCAFFOLD: &str = "lilia.plugins.scaffold";

pub const SETTINGS_BACK: &str = "lilia.settings.back";
pub const SETTINGS_SECTION_PREFIX: &str = "lilia.settings.section.";
pub const SETTINGS_APPEARANCE_SECTION: &str = "lilia.settings.appearance.section";
pub const SETTINGS_APPEARANCE_THEME: &str = "lilia.settings.appearance.theme";
pub const SETTINGS_APPEARANCE_TEXT_SIZE: &str = "lilia.settings.appearance.text-size";
pub const SETTINGS_APPEARANCE_MATERIAL: &str = "lilia.settings.appearance.material";
pub const SETTINGS_APPEARANCE_TARGET: &str = "lilia.settings.appearance.target";
pub const SETTINGS_APPEARANCE_TITLEBAR_FOLLOWS: &str = "lilia.settings.appearance.titlebar-follows";
pub const SETTINGS_APPEARANCE_OPACITY: &str = "lilia.settings.appearance.opacity";
pub const SETTINGS_APPEARANCE_WORKSPACE_CORNERS: &str =
    "lilia.settings.appearance.workspace-corners";
pub const SETTINGS_APPEARANCE_RADIUS: &str = "lilia.settings.appearance.radius";
pub const SETTINGS_APPEARANCE_RESET: &str = "lilia.settings.appearance.reset";
pub const SETTINGS_LAYOUT_SIDEBAR: &str = "lilia.settings.layout.sidebar";
pub const SETTINGS_LAYOUT_INSPECTOR: &str = "lilia.settings.layout.inspector";
pub const SETTINGS_LAYOUT_DIFF_SPLIT: &str = "lilia.settings.layout.diff-split";
pub const SETTINGS_PROVIDER_PRESETS: &str = "lilia.settings.provider.presets";
pub const SETTINGS_PROVIDER_PRESET_PREFIX: &str = "lilia.settings.provider.preset.";
pub const SETTINGS_PROVIDER_ID: &str = "lilia.settings.provider.id";
pub const SETTINGS_PROVIDER_PROTOCOL: &str = "lilia.settings.provider.protocol";
pub const SETTINGS_PROVIDER_ENDPOINT: &str = "lilia.settings.provider.endpoint";
pub const SETTINGS_PROVIDER_API_KEY: &str = "lilia.settings.provider.api-key";
pub const SETTINGS_PROVIDER_FALLBACK: &str = "lilia.settings.provider.fallback";
pub const SETTINGS_PROVIDER_PROXY: &str = "lilia.settings.provider.proxy";
pub const SETTINGS_PROVIDER_CUSTOM_HEADERS: &str = "lilia.settings.provider.custom-headers";
pub const SETTINGS_PROVIDER_MODEL_INPUT: &str = "lilia.settings.provider.model-input";
pub const SETTINGS_PROVIDER_MODEL_ADD: &str = "lilia.settings.provider.model-add";
pub const SETTINGS_PROVIDER_MODEL_TOGGLE_PREFIX: &str = "lilia.settings.provider.model-toggle.";
pub const SETTINGS_PROVIDER_MODEL_CONTEXT_PREFIX: &str = "lilia.settings.provider.model-context.";
pub const SETTINGS_PROVIDER_MODEL_OUTPUT_PREFIX: &str = "lilia.settings.provider.model-output.";
pub const SETTINGS_PROVIDER_MODEL_DEFAULT_PREFIX: &str = "lilia.settings.provider.model-default.";
pub const SETTINGS_PROVIDER_IS_DEFAULT: &str = "lilia.settings.provider.is-default";
pub const SETTINGS_PROVIDER_CANCEL_EDIT: &str = "lilia.settings.provider.cancel-edit";
pub const SETTINGS_PROVIDER_TEST: &str = "lilia.settings.provider.test";
pub const SETTINGS_PROVIDER_SAVE: &str = "lilia.settings.provider.save";
pub const SETTINGS_PROVIDER_EDIT_PREFIX: &str = "lilia.settings.provider.edit.";
pub const SETTINGS_PROVIDER_DELETE: &str = "lilia.settings.provider.delete";
pub const SETTINGS_PROVIDER_CATALOG_BACK: &str = "lilia.settings.provider.catalog-back";
pub const SETTINGS_PROVIDER_IMPORT_ENV_PREFIX: &str = "lilia.settings.provider.import-env.";
pub const SETTINGS_PERMISSION_RULE_TOOL: &str = "lilia.settings.permission.tool";
pub const SETTINGS_PERMISSION_RULE_COMMAND_PREFIX: &str =
    "lilia.settings.permission.command-prefix";
pub const SETTINGS_PERMISSION_RULE_PATH_GLOB: &str = "lilia.settings.permission.path-glob";
pub const SETTINGS_PERMISSION_RULE_ACTION: &str = "lilia.settings.permission.action";
pub const SETTINGS_PERMISSION_RULE_CANCEL_EDIT: &str = "lilia.settings.permission.cancel-edit";
pub const SETTINGS_PERMISSION_RULE_ADD: &str = "lilia.settings.permission.add";
pub const SETTINGS_PERMISSION_RULE_EDIT_PREFIX: &str = "lilia.settings.permission.edit.";
pub const SETTINGS_PERMISSION_RULE_TOGGLE_PREFIX: &str = "lilia.settings.permission.toggle.";
pub const SETTINGS_PERMISSION_RULE_REMOVE_PREFIX: &str = "lilia.settings.permission.remove.";
pub const SETTINGS_WEB_SEARCH_PROVIDER: &str = "lilia.settings.web-search.provider";
pub const SETTINGS_WEB_SEARCH_API_KEY: &str = "lilia.settings.web-search.api-key";
pub const SETTINGS_WEB_SEARCH_CLEAR_KEY: &str = "lilia.settings.web-search.clear-key";
pub const SETTINGS_WEB_SEARCH_ENDPOINT: &str = "lilia.settings.web-search.endpoint";
pub const SETTINGS_WEB_SEARCH_MAX_RESULTS: &str = "lilia.settings.web-search.max-results";
pub const SETTINGS_WEB_SEARCH_SAVE: &str = "lilia.settings.web-search.save";
pub const SETTINGS_PROFILE_NAME: &str = "lilia.settings.profile.name";
pub const SETTINGS_PROFILE_DISPLAY_NAME: &str = "lilia.settings.profile.display-name";
pub const SETTINGS_PROFILE_BASE_MODE: &str = "lilia.settings.profile.base-mode";
pub const SETTINGS_PROFILE_MODEL: &str = "lilia.settings.profile.model";
pub const SETTINGS_PROFILE_INSTRUCTIONS: &str = "lilia.settings.profile.instructions";
pub const SETTINGS_PROFILE_CANCEL_EDIT: &str = "lilia.settings.profile.cancel-edit";
pub const SETTINGS_PROFILE_SAVE: &str = "lilia.settings.profile.save";
pub const SETTINGS_PROFILE_DEACTIVATE: &str = "lilia.settings.profile.deactivate";
pub const SETTINGS_PROFILE_ACTIVATE_PREFIX: &str = "lilia.settings.profile.activate.";
pub const SETTINGS_PROFILE_EDIT_PREFIX: &str = "lilia.settings.profile.edit.";
pub const SETTINGS_PROFILE_DELETE_PREFIX: &str = "lilia.settings.profile.delete.";
pub const SETTINGS_MCP_NAME: &str = "lilia.settings.mcp.name";
pub const SETTINGS_MCP_SCOPE: &str = "lilia.settings.mcp.scope";
pub const SETTINGS_MCP_TRANSPORT: &str = "lilia.settings.mcp.transport";
pub const SETTINGS_MCP_COMMAND: &str = "lilia.settings.mcp.command";
pub const SETTINGS_MCP_ARGS: &str = "lilia.settings.mcp.args";
pub const SETTINGS_MCP_CWD: &str = "lilia.settings.mcp.cwd";
pub const SETTINGS_MCP_ENV: &str = "lilia.settings.mcp.env";
pub const SETTINGS_MCP_URL: &str = "lilia.settings.mcp.url";
pub const SETTINGS_MCP_HEADERS: &str = "lilia.settings.mcp.headers";
pub const SETTINGS_MCP_AUTH_TOKEN: &str = "lilia.settings.mcp.auth-token";
pub const SETTINGS_MCP_REQUIRES_APPROVAL: &str = "lilia.settings.mcp.requires-approval";
pub const SETTINGS_MCP_CANCEL_EDIT: &str = "lilia.settings.mcp.cancel-edit";
pub const SETTINGS_MCP_SAVE: &str = "lilia.settings.mcp.save";
pub const SETTINGS_MCP_TOGGLE_PREFIX: &str = "lilia.settings.mcp.toggle.";
pub const SETTINGS_MCP_RECONNECT_PREFIX: &str = "lilia.settings.mcp.reconnect.";
pub const SETTINGS_MCP_EDIT_PREFIX: &str = "lilia.settings.mcp.edit.";
pub const SETTINGS_MCP_DELETE_PREFIX: &str = "lilia.settings.mcp.delete.";
pub const SETTINGS_SKILL_SCOPE: &str = "lilia.settings.skill.scope";
pub const SETTINGS_SKILL_NAME: &str = "lilia.settings.skill.name";
pub const SETTINGS_SKILL_DESCRIPTION: &str = "lilia.settings.skill.description";
pub const SETTINGS_SKILL_BODY: &str = "lilia.settings.skill.body";
pub const SETTINGS_SKILL_CANCEL_EDIT: &str = "lilia.settings.skill.cancel-edit";
pub const SETTINGS_SKILL_SAVE: &str = "lilia.settings.skill.save";
pub const SETTINGS_SKILL_USE_PREFIX: &str = "lilia.settings.skill.use.";
pub const SETTINGS_SKILL_EDIT_PREFIX: &str = "lilia.settings.skill.edit.";
pub const SETTINGS_SKILL_DELETE_PREFIX: &str = "lilia.settings.skill.delete.";
pub const SETTINGS_HOOK_SCOPE: &str = "lilia.settings.hook.scope";
pub const SETTINGS_HOOK_ID: &str = "lilia.settings.hook.id";
pub const SETTINGS_HOOK_EVENT: &str = "lilia.settings.hook.event";
pub const SETTINGS_HOOK_MATCHER: &str = "lilia.settings.hook.matcher";
pub const SETTINGS_HOOK_KIND: &str = "lilia.settings.hook.kind";
pub const SETTINGS_HOOK_URL: &str = "lilia.settings.hook.url";
pub const SETTINGS_HOOK_PROMPT: &str = "lilia.settings.hook.prompt";
pub const SETTINGS_HOOK_COMMAND: &str = "lilia.settings.hook.command";
pub const SETTINGS_HOOK_ARGS: &str = "lilia.settings.hook.args";
pub const SETTINGS_HOOK_CANCEL_EDIT: &str = "lilia.settings.hook.cancel-edit";
pub const SETTINGS_HOOK_SAVE: &str = "lilia.settings.hook.save";
pub const SETTINGS_HOOK_TOGGLE_PREFIX: &str = "lilia.settings.hook.toggle.";
pub const SETTINGS_HOOK_EDIT_PREFIX: &str = "lilia.settings.hook.edit.";
pub const SETTINGS_HOOK_DELETE_PREFIX: &str = "lilia.settings.hook.delete.";
pub const PLUGINS_ID: &str = "lilia.plugins.id";
pub const PLUGINS_NAME: &str = "lilia.plugins.name";
pub const PLUGINS_DESCRIPTION: &str = "lilia.plugins.description";
pub const PLUGINS_KIND: &str = "lilia.plugins.kind";
pub const PLUGINS_VALIDATE_PREFIX: &str = "lilia.plugins.validate.";
pub const PLUGINS_RELOAD_PREFIX: &str = "lilia.plugins.reload.";
pub const PLUGINS_ALLOW_PREFIX: &str = "lilia.plugins.allow.";
pub const PLUGINS_UNLOAD_PREFIX: &str = "lilia.plugins.unload.";
pub const PLUGINS_DELETE_PREFIX: &str = "lilia.plugins.delete.";
pub const PLUGINS_INTERFACE_PREFIX: &str = "lilia.plugins.interface.";
pub const PLUGINS_RETRY: &str = "lilia.plugins.retry";
pub const PLUGINS_UNINSTALL_PREFIX: &str = "lilia.plugins.uninstall.";
pub const SETTINGS_REMOTE_TOGGLE: &str = "lilia.settings.remote.toggle";
pub const SETTINGS_REMOTE_KEEP_AWAKE: &str = "lilia.settings.remote.keep-awake";
pub const SETTINGS_REMOTE_START_PAIRING: &str = "lilia.settings.remote.start-pairing";
pub const SETTINGS_REMOTE_CANCEL_PAIRING: &str = "lilia.settings.remote.cancel-pairing";
pub const SETTINGS_REMOTE_REVOKE_PREFIX: &str = "lilia.settings.remote.revoke.";
pub const SETTINGS_IMPORT_PATH: &str = "lilia.settings.import.path";
pub const SETTINGS_IMPORT_PREVIEW: &str = "lilia.settings.import.preview";
pub const SETTINGS_IMPORT_EXECUTE: &str = "lilia.settings.import.execute";

// Wave 2 desktop-settings target IDs
pub const SETTINGS_PROFILE_TOOL_ALLOWLIST: &str = "lilia.settings.profile.tool-allowlist";
pub const SETTINGS_PROFILE_CONTEXT_PROVIDERS: &str = "lilia.settings.profile.context-providers";
pub const SETTINGS_PROFILE_MAX_STEPS: &str = "lilia.settings.profile.max-steps";
pub const SETTINGS_PROFILE_DEFAULT_PERMISSION: &str = "lilia.settings.profile.default-permission";
pub const SETTINGS_MCP_TIMEOUT_MS: &str = "lilia.settings.mcp.timeout-ms";
pub const SETTINGS_MCP_AUTH_HEADER: &str = "lilia.settings.mcp.auth-header";
pub const SETTINGS_MCP_AUTH_SCHEME: &str = "lilia.settings.mcp.auth-scheme";
pub const SETTINGS_MCP_OAUTH_CLIENT_ID: &str = "lilia.settings.mcp.oauth.client-id";
pub const SETTINGS_MCP_OAUTH_AUTH_URL: &str = "lilia.settings.mcp.oauth.auth-url";
pub const SETTINGS_MCP_OAUTH_TOKEN_URL: &str = "lilia.settings.mcp.oauth.token-url";
pub const SETTINGS_MCP_OAUTH_SCOPES: &str = "lilia.settings.mcp.oauth.scopes";
pub const SETTINGS_MCP_IMPORT_PATH: &str = "lilia.settings.mcp.import-path";
pub const SETTINGS_MCP_IMPORT_CLAUDE: &str = "lilia.settings.mcp.import-claude";
pub const SETTINGS_MCP_STDERR_PREFIX: &str = "lilia.settings.mcp.stderr.";
pub const SETTINGS_MCP_CATALOG_PREFIX: &str = "lilia.settings.mcp.catalog.";
pub const SETTINGS_MCP_ELICITATION_ACCEPT_PREFIX: &str = "lilia.settings.mcp.elicitation.accept.";
pub const SETTINGS_MCP_ELICITATION_DECLINE_PREFIX: &str = "lilia.settings.mcp.elicitation.decline.";
pub const SETTINGS_MCP_OAUTH_LOGIN_PREFIX: &str = "lilia.settings.mcp.oauth-login.";
pub const CENTER_MCP_ELICITATION_ACCEPT_PREFIX: &str = "lilia.center.mcp.elicitation.accept.";
pub const CENTER_MCP_ELICITATION_DECLINE_PREFIX: &str = "lilia.center.mcp.elicitation.decline.";
pub const SETTINGS_SKILL_TOGGLE_PREFIX: &str = "lilia.settings.skill.toggle.";
pub const SETTINGS_HOOK_MATCHER_KIND: &str = "lilia.settings.hook.matcher-kind";
pub const SETTINGS_HOOK_TIMEOUT_MS: &str = "lilia.settings.hook.timeout-ms";
pub const SETTINGS_HOOK_TEST_TOOL: &str = "lilia.settings.hook.test-tool";
pub const SETTINGS_HOOK_TEST_EXECUTE: &str = "lilia.settings.hook.test-execute";
pub const SETTINGS_HOOK_DRY_RUN: &str = "lilia.settings.hook.dry-run";
pub const SETTINGS_HOOK_IMPORT_PATH: &str = "lilia.settings.hook.import-path";
pub const SETTINGS_HOOK_IMPORT_CLAUDE: &str = "lilia.settings.hook.import-claude";
pub const SETTINGS_REMOTE_PC_NAME_INPUT: &str = "lilia.settings.remote.pc-name.input";
pub const SETTINGS_REMOTE_PC_NAME_SAVE: &str = "lilia.settings.remote.pc-name.save";
pub const SETTINGS_REMOTE_PORT_INPUT: &str = "lilia.settings.remote.port.input";
pub const SETTINGS_REMOTE_PORT_SAVE: &str = "lilia.settings.remote.port.save";
pub const SETTINGS_SYSTEM_AUTOSTART: &str = "lilia.settings.system.autostart";
pub const SETTINGS_SYSTEM_CHECK_UPDATES: &str = "lilia.settings.system.check-updates";
pub const SETTINGS_SYSTEM_OPEN_RELEASE: &str = "lilia.settings.system.open-release";
pub const SETTINGS_SYSTEM_REFRESH_KEYRING: &str = "lilia.settings.system.refresh-keyring";
pub const SETTINGS_TELEMETRY_PROMPT_PREVIEW_TOGGLE: &str =
    "lilia.settings.telemetry.prompt-preview-toggle";
pub const SETTINGS_CAPABILITIES_SUBTAB_MCP: &str = "lilia.settings.capabilities.mcp";
pub const SETTINGS_CAPABILITIES_SUBTAB_SKILLS: &str = "lilia.settings.capabilities.skills";
pub const SETTINGS_CAPABILITIES_SUBTAB_WEB_SEARCH: &str = "lilia.settings.capabilities.web-search";
pub const SETTINGS_CAPABILITIES_SUBTAB_AGENTS: &str = "lilia.settings.capabilities.agents";
pub const SETTINGS_AGENT_TOGGLE_PREFIX: &str = "lilia.settings.agents.toggle.";
pub const SETTINGS_AGENT_ALL_TOOLS: &str = "lilia.settings.agents.all-tools";
pub const SETTINGS_AGENT_OPEN_FILE: &str = "lilia.settings.agents.open-file";
pub const SETTINGS_ADVANCED_SUBTAB_PROFILES: &str = "lilia.settings.advanced.profiles";
pub const SETTINGS_ADVANCED_SUBTAB_HOOKS: &str = "lilia.settings.advanced.hooks";
pub const SETTINGS_ADVANCED_SUBTAB_EXTENSIONS: &str = "lilia.settings.advanced.extensions";
pub const SETTINGS_ADVANCED_SUBTAB_TELEMETRY: &str = "lilia.settings.advanced.telemetry";
pub const SETTINGS_ADVANCED_SUBTAB_WORKTREES: &str = "lilia.settings.advanced.worktrees";
pub const SETTINGS_WORKTREE_REMOVE_PREFIX: &str = "lilia.settings.worktree-remove.";
pub const SETTINGS_ADVANCED_SUBTAB_DATA_IMPORT: &str = "lilia.settings.advanced.data-import";
pub const SETTINGS_PROVIDER_LABEL: &str = "lilia.settings.provider.label";
pub const SETTINGS_PROVIDER_ADVANCED_TOGGLE: &str = "lilia.settings.provider.advanced-toggle";
pub const SETTINGS_PROVIDER_FETCH_MODELS: &str = "lilia.settings.provider.fetch-models";
pub const SETTINGS_PERMISSION_RULE_TOOL_PICKER: &str = "lilia.settings.permission-rule.tool-picker";
pub const SETTINGS_LAYOUT_CLOSE_TO_TRAY: &str = "lilia.settings.layout.close-to-tray";
pub const SETTINGS_SKILL_PREVIEW_PREFIX: &str = "lilia.settings.skill.preview.";
pub const SETTINGS_SKILL_PREVIEW_CLOSE: &str = "lilia.settings.skill.preview-close";
pub const SETTINGS_REMOTE_REQUIRE_HMAC: &str = "lilia.settings.remote.require-hmac";
pub const SETTINGS_REMOTE_COPY_PAIRING_URI: &str = "lilia.settings.remote.copy-pairing-uri";
pub const SETTINGS_ABOUT_OPEN_HOME: &str = "lilia.settings.about.open-home";
pub const SETTINGS_EDITOR_DRAWER: &str = "lilia.settings.editor.drawer";
pub const SETTINGS_PROVIDER_NEW: &str = "lilia.settings.provider.new";
pub const SETTINGS_ISOLATION_ENABLED: &str = "lilia.settings.isolation.enabled";
pub const SETTINGS_ISOLATION_NETWORK: &str = "lilia.settings.isolation.network";
pub const SETTINGS_ISOLATION_PATHS: &str = "lilia.settings.isolation.paths";
pub const SETTINGS_ISOLATION_PATHS_SAVE: &str = "lilia.settings.isolation.paths-save";
pub const SETTINGS_FLOW_COST_LIMIT: &str = "lilia.settings.flow.cost-limit";
pub const SETTINGS_FLOW_COST_LIMIT_SAVE: &str = "lilia.settings.flow.cost-limit-save";
pub const SETTINGS_PERMISSION_RULE_NEW: &str = "lilia.settings.permission-rule.new";
pub const SETTINGS_MCP_NEW: &str = "lilia.settings.mcp.new";
pub const SETTINGS_SKILL_NEW: &str = "lilia.settings.skill.new";
pub const SETTINGS_HOOK_NEW: &str = "lilia.settings.hook.new";
pub const SETTINGS_PROFILE_NEW: &str = "lilia.settings.profile.new";

pub const BROWSER_BACK: &str = "lilia.browser.nav.back";
pub const BROWSER_FORWARD: &str = "lilia.browser.nav.forward";
pub const BROWSER_RELOAD: &str = "lilia.browser.nav.reload";
pub const BROWSER_ADDRESS_INPUT: &str = "lilia.browser.nav.address";
pub const BROWSER_NAVIGATE: &str = "lilia.browser.nav.go";
pub const BROWSER_SCREENSHOT: &str = "lilia.browser.nav.screenshot";
pub const BROWSER_NEW_TAB: &str = "lilia.browser.nav.new-tab";
pub const BROWSER_SNAPSHOT_THUMB: &str = "lilia.browser.snapshot.thumb";
pub const BROWSER_VIEWPORT_SURFACE: &str = "lilia.browser.viewport.surface";
pub const BROWSER_IMAGE_ZOOM: &str = "lilia.browser.snapshot.zoom";
pub const BROWSER_IMAGE_VIEWER: &str = "lilia.browser.image-viewer";
pub const BROWSER_CLICK_INPUT: &str = "lilia.browser.action.click-input";
pub const BROWSER_CLICK_BTN: &str = "lilia.browser.action.click";
pub const BROWSER_SCROLL_UP: &str = "lilia.browser.action.scroll-up";
pub const BROWSER_SCROLL_DOWN: &str = "lilia.browser.action.scroll-down";
pub const BROWSER_TYPE_TARGET_INPUT: &str = "lilia.browser.action.type-target";
pub const BROWSER_TYPE_TEXT_INPUT: &str = "lilia.browser.action.type-text";
pub const BROWSER_TYPE_BTN: &str = "lilia.browser.action.type";
pub const BROWSER_FOCUS_CLEAR: &str = "lilia.browser.focus-clear";
pub const BROWSER_TARGET_CHIP_PREFIX: &str = "lilia.browser.target.";
pub const BROWSER_TAB_SELECT_PREFIX: &str = "lilia.browser.tab.select.";
pub const BROWSER_HOST_APPROVE_PREFIX: &str = "lilia.browser.host-request.approve.";
pub const BROWSER_HOST_REJECT_PREFIX: &str = "lilia.browser.host-request.reject.";
pub const BROWSER_TAKEOVER_PREFIX: &str = "lilia.browser.takeover.";
pub const BROWSER_VISIBLE_WINDOW_TOGGLE: &str = "lilia.browser.visible-window-toggle";
pub const BROWSER_TAKEOVER_VISIBLE_WINDOW: &str = "lilia.browser.takeover.visible-window";
pub const BROWSER_RESUME_PREFIX: &str = "lilia.browser.resume.";
pub const BROWSER_CLOSE_PREFIX: &str = "lilia.browser.close.";

pub const APPROVAL_APPROVE_PREFIX: &str = "lilia.approval.approve.";
pub const APPROVAL_ALLOW_SESSION_PREFIX: &str = "lilia.approval.allow-session.";
pub const APPROVAL_ALLOW_DURABLE_PREFIX: &str = "lilia.approval.allow-durable.";
pub const APPROVAL_CRITERIA_ONLY_PREFIX: &str = "lilia.approval.criteria-only.";
pub const APPROVAL_DENY_PREFIX: &str = "lilia.approval.deny.";
pub const APPROVAL_APPROVE_ALL: &str = "lilia.approval.approve-all";
pub const MARKDOWN_IMAGE_VIEWER: &str = "lilia.markdown.image-viewer";
pub const MARKDOWN_DIAGRAM_DIALOG: &str = "lilia.markdown.diagram-dialog";

// --- desktop-chat Wave 2 additions ---
pub const THEME_SYSTEM: &str = "lilia.workbench.theme.system";
pub const CHAT_DROP_ZONE: &str = "lilia.chat.drop-zone";
pub const GLOBAL_PENDING_BADGE: &str = "lilia.workbench.global-pending";
pub const INTERRUPTED_RECOVERY_BANNER: &str = "lilia.chat.interrupted-banner";
pub const INTERRUPTED_RECOVERY_DISMISS: &str = "lilia.chat.interrupted-dismiss";
pub const INTERRUPTED_RECOVERY_RESUME_PREFIX: &str = "lilia.chat.interrupted-resume.";
pub const WELCOME_OPEN_PROJECT: &str = "lilia.welcome.open-project";
pub const WELCOME_ENV_IMPORT_PREFIX: &str = "lilia.welcome.env-import.";
pub const PROVIDER_MISSING_BANNER_CTA: &str = "lilia.composer.provider-cta";
pub const COMPOSER_EXPORT_MARKDOWN: &str = "lilia.task-session.composer.export-markdown";
pub const ARTIFACT_PREVIEW_DIALOG: &str = "lilia.artifact.preview-dialog";
pub const MARKDOWN_ARTIFACT_PREVIEW_PREFIX: &str = "lilia.markdown.artifact-preview.";
pub const APPROVAL_DENY_REASON_PREFIX: &str = "lilia.approval.deny-reason.";
pub const APPROVAL_DENY_WITH_REASON_PREFIX: &str = "lilia.approval.deny-with-reason.";
pub const PROJECT_PIN_PREFIX: &str = "lilia.project.pin.";
pub const PROJECT_ARCHIVE_PREFIX: &str = "lilia.project.archive.";
pub const CONVERSATION_MOVE_PROJECT_PREFIX: &str = "lilia.task.move-project.";
pub const STREAMING_TOOL_TOGGLE_PREFIX: &str = "lilia.task-session.streaming-tool.toggle.";
pub const STREAMING_TOOL_JUMP_PREFIX: &str = "lilia.task-session.streaming-tool.jump.";

pub const CONFIRM_DIALOG_CONFIRM: &str = "lilia.confirm.confirm";
pub const CONFIRM_DIALOG_CANCEL: &str = "lilia.confirm.cancel";
pub const COMMAND_PALETTE: &str = "lilia.command-palette";

/// Maps semantic debug target IDs to currently mounted NanaUI `StableNodeId`s.
#[derive(Clone, Default)]
pub struct TargetRegistry {
    nodes: Arc<Mutex<HashMap<String, StableNodeId>>>,
}

impl TargetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: &str, node: StableNodeId) {
        if let Ok(mut guard) = self.nodes.lock() {
            guard.insert(id.to_owned(), node);
        }
    }

    pub fn unregister(&self, id: &str, expected: StableNodeId) {
        if let Ok(mut guard) = self.nodes.lock()
            && guard.get(id) == Some(&expected)
        {
            guard.remove(id);
        }
    }

    pub fn node_id(&self, id: &str) -> Option<StableNodeId> {
        self.nodes.lock().ok()?.get(id).copied()
    }

    pub fn mounted_node_id(&self, world: &UiWorld, id: &str) -> Option<StableNodeId> {
        let node = self.node_id(id)?;
        is_node_visible_in_world(world, node).then_some(node)
    }

    pub fn is_named(&self, node: StableNodeId, is: impl Fn(&str) -> bool) -> bool {
        let Ok(guard) = self.nodes.lock() else {
            return false;
        };
        guard.iter().any(|(id, &named)| named == node && is(id))
    }

    pub fn mounted_targets(&self, world: &UiWorld) -> HashSet<String> {
        let Ok(guard) = self.nodes.lock() else {
            return HashSet::new();
        };
        guard
            .iter()
            .filter(|&(_, &node)| is_node_visible_in_world(world, node))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn mounted_target_entries(&self, world: &UiWorld) -> Vec<(String, StableNodeId, bool)> {
        let Ok(guard) = self.nodes.lock() else {
            return Vec::new();
        };
        let mut entries: Vec<(String, StableNodeId, bool)> = guard
            .iter()
            .filter(|&(_, &node)| is_node_visible_in_world(world, node))
            .map(|(id, &node)| (id.clone(), node, !world.is_disabled_in_chain(node)))
            .collect();
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }
}

pub fn is_node_visible_in_world(world: &UiWorld, node: StableNodeId) -> bool {
    world.is_mounted(node) && world.is_overlay_reachable(node) && !world.is_inert(node)
}

/// Create a [`NodeRef`] that registers its mounted node under `target_id` when a `TargetRegistry` is active.
pub fn bind_target_ref(target_id: impl Into<String>) -> NodeRef {
    let ref_node = node_ref();
    let Some(registry) = use_context::<TargetRegistry>() else {
        return ref_node;
    };
    let target_id = target_id.into();
    let mount_id = target_id.clone();
    let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
    let mount_reg = registry.clone();
    let mount_slot = Arc::clone(&mounted);
    on_mount(move |_| {
        if let Some(id) = ref_node.get_untracked() {
            if let Ok(mut guard) = mount_slot.lock() {
                *guard = Some(id);
            }
            mount_reg.register(&mount_id, id);
        }
    });
    on_cleanup(move || {
        let id = mounted.lock().ok().and_then(|mut guard| guard.take());
        if let Some(id) = id {
            registry.unregister(&target_id, id);
        }
    });
    ref_node
}

/// Bind a mounted NanaUI element to a stable debug target ID when a `TargetRegistry` is active.
pub fn bind_target<C: ComponentView, Children>(
    el: El<C, Children>,
    target_id: impl Into<String>,
) -> El<C, Children> {
    el.node_ref(bind_target_ref(target_id))
}

pub use bind_target as bind_target_dynamic;

pub const fn tab_target_id(tab: WorkbenchTab) -> &'static str {
    match tab {
        WorkbenchTab::Conversation => TAB_CONVERSATION,
        WorkbenchTab::Diff => TAB_DIFF,
        WorkbenchTab::Files => TAB_FILES,
        WorkbenchTab::Terminal => TAB_TERMINAL,
        WorkbenchTab::Subagents => TAB_SUBAGENTS,
        WorkbenchTab::Browser => TAB_BROWSER,
        WorkbenchTab::PluginPanel => PLUGIN_PANEL,
        WorkbenchTab::Tasks => TASKS_PAGE,
        WorkbenchTab::Settings => TAB_SETTINGS,
    }
}

pub fn tab_for_target_id(target_id: &str) -> Option<WorkbenchTab> {
    match target_id {
        TAB_CONVERSATION => Some(WorkbenchTab::Conversation),
        TAB_DIFF => Some(WorkbenchTab::Diff),
        TAB_FILES => Some(WorkbenchTab::Files),
        TAB_TERMINAL => Some(WorkbenchTab::Terminal),
        TAB_SUBAGENTS => Some(WorkbenchTab::Subagents),
        TAB_BROWSER => Some(WorkbenchTab::Browser),
        TAB_SETTINGS => Some(WorkbenchTab::Settings),
        _ => None,
    }
}

pub const fn mode_target_id(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => MODE_STANDARD,
        LiliaMode::Code => MODE_CODE,
        LiliaMode::Minimal => MODE_MINIMAL,
        LiliaMode::Creator => MODE_CREATOR,
    }
}

pub fn mode_for_target_id(target_id: &str) -> Option<LiliaMode> {
    match target_id {
        MODE_STANDARD => Some(LiliaMode::Standard),
        MODE_CODE => Some(LiliaMode::Code),
        MODE_MINIMAL => Some(LiliaMode::Minimal),
        MODE_CREATOR => Some(LiliaMode::Creator),
        _ => None,
    }
}

pub const fn theme_target_id(appearance: ThemeAppearance) -> &'static str {
    match appearance {
        ThemeAppearance::Light => THEME_LIGHT,
        ThemeAppearance::Dark | ThemeAppearance::Custom => THEME_DARK,
    }
}

pub fn theme_for_target_id(target_id: &str) -> Option<ThemeAppearance> {
    match target_id {
        THEME_LIGHT => Some(ThemeAppearance::Light),
        THEME_DARK => Some(ThemeAppearance::Dark),
        _ => None,
    }
}

pub fn project_target_id(project_id: &str) -> String {
    format!("{PROJECT_PREFIX}{project_id}")
}

pub fn conversation_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_PREFIX}{conversation_id}")
}

pub fn remote_revoke_target_id(device_id: &str) -> String {
    format!("{SETTINGS_REMOTE_REVOKE_PREFIX}{device_id}")
}

pub fn settings_section_target_id(section_id: &str) -> String {
    format!("{SETTINGS_SECTION_PREFIX}{section_id}")
}

pub fn diff_file_target_id(path: &str) -> String {
    format!("{DIFF_FILE_PREFIX}{path}")
}

pub fn diff_file_menu_target_id(path: &str) -> String {
    format!("{DIFF_FILE_MENU_PREFIX}{path}")
}

pub fn diff_file_stage_target_id(path: &str) -> String {
    format!("{DIFF_FILE_STAGE_PREFIX}{path}")
}

pub fn diff_file_unstage_target_id(path: &str) -> String {
    format!("{DIFF_FILE_UNSTAGE_PREFIX}{path}")
}

pub fn diff_file_discard_target_id(path: &str) -> String {
    format!("{DIFF_FILE_DISCARD_PREFIX}{path}")
}

pub fn files_diagnostic_target_id(key: &str) -> String {
    format!("{FILES_DIAGNOSTIC_PREFIX}{key}")
}

pub fn terminal_pty_tab_target_id(session_id: &str) -> String {
    format!("{TERMINAL_PTY_TAB_PREFIX}{session_id}")
}

pub fn subagent_toggle_target_id(subagent_id: &str) -> String {
    format!("{SUBAGENT_TOGGLE_PREFIX}{subagent_id}")
}

pub fn agent_toggle_target_id(key: &str) -> String {
    format!("{SETTINGS_AGENT_TOGGLE_PREFIX}{key}")
}

pub fn subagent_continue_target_id(subagent_id: &str) -> String {
    format!("{SUBAGENT_CONTINUE_PREFIX}{subagent_id}")
}

pub fn subagent_abort_target_id(subagent_id: &str) -> String {
    format!("{SUBAGENT_ABORT_PREFIX}{subagent_id}")
}

pub fn browser_target_chip_id(target_id: &str) -> String {
    format!("{BROWSER_TARGET_CHIP_PREFIX}{target_id}")
}

pub fn browser_tab_select_target_id(tab_key: &str) -> String {
    format!("{BROWSER_TAB_SELECT_PREFIX}{tab_key}")
}

pub fn browser_host_approve_target_id(request_id: &str) -> String {
    format!("{BROWSER_HOST_APPROVE_PREFIX}{request_id}")
}

pub fn browser_host_reject_target_id(request_id: &str) -> String {
    format!("{BROWSER_HOST_REJECT_PREFIX}{request_id}")
}

pub fn browser_takeover_target_id(tab_id: &str) -> String {
    format!("{BROWSER_TAKEOVER_PREFIX}{tab_id}")
}

pub fn browser_resume_target_id(tab_id: &str) -> String {
    format!("{BROWSER_RESUME_PREFIX}{tab_id}")
}

pub fn browser_close_target_id(tab_id: &str) -> String {
    format!("{BROWSER_CLOSE_PREFIX}{tab_id}")
}

pub fn approval_approve_target_id(action_id: &str) -> String {
    format!("{APPROVAL_APPROVE_PREFIX}{action_id}")
}

pub fn approval_allow_session_target_id(action_id: &str) -> String {
    format!("{APPROVAL_ALLOW_SESSION_PREFIX}{action_id}")
}

pub fn subagent_approval_target_id(id: u64, action: &str) -> String {
    format!("{SUBAGENT_APPROVAL_PREFIX}{action}.{id}")
}

pub fn agent_process_stop_target_id(process_id: &str) -> String {
    format!("{AGENT_PROCESS_STOP_PREFIX}{process_id}")
}

pub fn composer_cost_limit_target_id(key: &str) -> String {
    format!("{COMPOSER_COST_LIMIT_PREFIX}{key}")
}

pub fn approval_criteria_only_target_id(action_id: &str) -> String {
    format!("{APPROVAL_CRITERIA_ONLY_PREFIX}{action_id}")
}

pub fn approval_deny_target_id(action_id: &str) -> String {
    format!("{APPROVAL_DENY_PREFIX}{action_id}")
}

pub fn composer_permission_target_id(mode: &str) -> String {
    format!("{COMPOSER_PERMISSION_PREFIX}{mode}")
}

pub fn project_new_conversation_target_id(project_id: &str) -> String {
    format!("{PROJECT_NEW_CONVERSATION_PREFIX}{project_id}")
}

pub fn project_menu_target_id(project_id: &str) -> String {
    format!("{PROJECT_MENU_PREFIX}{project_id}")
}

pub fn project_menu_new_conversation_target_id(project_id: &str) -> String {
    format!("{PROJECT_MENU_NEW_CONVERSATION_PREFIX}{project_id}")
}

pub fn project_settings_target_id(project_id: &str) -> String {
    format!("{PROJECT_SETTINGS_PREFIX}{project_id}")
}

pub fn project_open_dir_target_id(project_id: &str) -> String {
    format!("{PROJECT_OPEN_DIR_PREFIX}{project_id}")
}

pub fn project_archive_all_conversations_target_id(project_id: &str) -> String {
    format!("{PROJECT_ARCHIVE_ALL_PREFIX}{project_id}")
}

pub fn project_rename_target_id(project_id: &str) -> String {
    format!("{PROJECT_RENAME_PREFIX}{project_id}")
}

pub fn project_delete_target_id(project_id: &str) -> String {
    format!("{PROJECT_DELETE_PREFIX}{project_id}")
}

pub fn conversation_menu_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_MENU_PREFIX}{conversation_id}")
}

pub fn conversation_pin_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_PIN_PREFIX}{conversation_id}")
}

pub fn conversation_fork_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_FORK_PREFIX}{conversation_id}")
}

pub fn conversation_copy_id_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_COPY_ID_PREFIX}{conversation_id}")
}

pub fn conversation_continue_workspace_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_CONTINUE_WORKSPACE_PREFIX}{conversation_id}")
}

pub fn conversation_open_window_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_OPEN_WINDOW_PREFIX}{conversation_id}")
}

pub fn conversation_archive_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_ARCHIVE_PREFIX}{conversation_id}")
}

pub fn conversation_quick_archive_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_QUICK_ARCHIVE_PREFIX}{conversation_id}")
}

pub fn conversation_rename_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_RENAME_PREFIX}{conversation_id}")
}

pub fn conversation_delete_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_DELETE_PREFIX}{conversation_id}")
}

pub fn workspace_settings_permission_target_id(mode: &str) -> String {
    let key = if mode.is_empty() { "default" } else { mode };
    format!("{WORKSPACE_SETTINGS_PERMISSION_PREFIX}{key}")
}

pub fn workspace_settings_reasoning_target_id(effort: &str) -> String {
    let key = if effort.is_empty() { "default" } else { effort };
    format!("{WORKSPACE_SETTINGS_REASONING_PREFIX}{key}")
}

pub fn status_project_item_target_id(project_id: &str) -> String {
    format!("{STATUS_PROJECT_ITEM_PREFIX}{project_id}")
}

pub fn composer_profile_target_id(name: &str) -> String {
    format!("{COMPOSER_PROFILE_PREFIX}{name}")
}

pub fn composer_model_item_target_id(model_id: &str) -> String {
    format!("{COMPOSER_MODEL_ITEM_PREFIX}{model_id}")
}

pub fn composer_editor_file_skip_target_id(path: &str) -> String {
    format!("{COMPOSER_EDITOR_FILE_SKIP_PREFIX}{path}")
}

pub fn composer_attachment_remove_target_id(key: &str) -> String {
    format!("{COMPOSER_ATTACHMENT_REMOVE_PREFIX}{key}")
}

pub fn composer_queue_edit_target_id(item_id: &str) -> String {
    format!("{COMPOSER_QUEUE_EDIT_PREFIX}{item_id}")
}

pub fn composer_queue_cancel_target_id(item_id: &str) -> String {
    format!("{COMPOSER_QUEUE_CANCEL_PREFIX}{item_id}")
}

pub fn composer_queue_steer_target_id(item_id: &str) -> String {
    format!("{COMPOSER_QUEUE_STEER_PREFIX}{item_id}")
}

pub fn timeline_expand_target_id(row_id: &str) -> String {
    format!("{TIMELINE_EXPAND_PREFIX}{row_id}")
}

pub fn timeline_inspect_target_id(row_id: &str) -> String {
    format!("{TIMELINE_INSPECT_PREFIX}{row_id}")
}

pub fn timeline_quote_target_id(row_id: &str) -> String {
    format!("{TIMELINE_QUOTE_PREFIX}{row_id}")
}

pub fn timeline_copy_target_id(row_id: &str) -> String {
    format!("{TIMELINE_COPY_PREFIX}{row_id}")
}

pub fn timeline_edit_target_id(row_id: &str) -> String {
    format!("{TIMELINE_EDIT_PREFIX}{row_id}")
}

pub fn timeline_retry_target_id(row_id: &str) -> String {
    format!("{TIMELINE_RETRY_PREFIX}{row_id}")
}

pub fn timeline_regenerate_target_id(row_id: &str) -> String {
    format!("{TIMELINE_REGENERATE_PREFIX}{row_id}")
}

pub fn timeline_fork_target_id(row_id: &str) -> String {
    format!("{TIMELINE_FORK_PREFIX}{row_id}")
}

pub fn timeline_restore_checkpoint_target_id(row_id: &str) -> String {
    format!("{TIMELINE_RESTORE_CHECKPOINT_PREFIX}{row_id}")
}

pub fn turn_result_target_id(turn_id: &str) -> String {
    format!("{TURN_RESULT_PREFIX}{turn_id}")
}

pub fn turn_result_changes_target_id(turn_id: &str) -> String {
    format!("{TURN_RESULT_CHANGES_PREFIX}{turn_id}")
}

pub fn turn_result_outputs_target_id(turn_id: &str) -> String {
    format!("{TURN_RESULT_OUTPUTS_PREFIX}{turn_id}")
}

pub fn outputs_whole_target_id(group: OutputGroup) -> String {
    format!("lilia.outputs.{}.whole", group.as_str())
}

/// `part` of the row of one output: `open`, `menu`, `step` or `quote`.
pub fn output_target_id(group: OutputGroup, key: &str, part: &str) -> String {
    format!("lilia.outputs.{}.{part}.{key}", group.as_str())
}

pub fn turn_result_task_target_id(turn_id: &str) -> String {
    format!("lilia.turn-result.task.{turn_id}")
}

pub fn turn_result_undo_target_id(turn_id: &str) -> String {
    format!("{TURN_RESULT_UNDO_PREFIX}{turn_id}")
}

pub fn plan_feedback_target_id(interaction_id: &str) -> String {
    format!("{PLAN_FEEDBACK_PREFIX}{interaction_id}")
}

pub fn plan_cancel_target_id(interaction_id: &str) -> String {
    format!("{PLAN_CANCEL_PREFIX}{interaction_id}")
}

pub fn plan_revise_target_id(interaction_id: &str) -> String {
    format!("{PLAN_REVISE_PREFIX}{interaction_id}")
}

pub fn plan_approve_target_id(interaction_id: &str) -> String {
    format!("{PLAN_APPROVE_PREFIX}{interaction_id}")
}

pub fn ask_user_option_target_id(key: &str) -> String {
    format!("{ASK_USER_OPTION_PREFIX}{key}")
}

pub fn ask_user_free_text_target_id(key: &str) -> String {
    format!("{ASK_USER_FREE_TEXT_PREFIX}{key}")
}

pub fn ask_user_cancel_target_id(interaction_id: &str) -> String {
    format!("{ASK_USER_CANCEL_PREFIX}{interaction_id}")
}

pub fn ask_user_submit_target_id(interaction_id: &str) -> String {
    format!("{ASK_USER_SUBMIT_PREFIX}{interaction_id}")
}

pub fn conversation_unread_dot_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_UNREAD_DOT_PREFIX}{conversation_id}")
}

pub fn conversation_stop_target_id(conversation_id: &str) -> String {
    format!("{CONVERSATION_STOP_PREFIX}{conversation_id}")
}

pub fn streaming_tool_card_target_id(call_id: &str) -> String {
    format!("{STREAMING_TOOL_CARD_PREFIX}{call_id}")
}

pub fn markdown_code_copy_target_id(id: &str) -> String {
    format!("{MARKDOWN_CODE_COPY_PREFIX}{id}")
}

pub fn composer_reasoning_target_id(effort: &str) -> String {
    format!("{COMPOSER_REASONING_PREFIX}{effort}")
}

pub fn composer_attachment_preview_target_id(id: &str) -> String {
    format!("{COMPOSER_ATTACHMENT_PREVIEW_PREFIX}{id}")
}

pub fn approval_allow_durable_target_id(action_id: &str) -> String {
    format!("{APPROVAL_ALLOW_DURABLE_PREFIX}{action_id}")
}

// --- desktop-chat Wave 2 target id helpers ---
pub fn interrupted_recovery_resume_target_id(conversation_id: &str) -> String {
    format!("{INTERRUPTED_RECOVERY_RESUME_PREFIX}{conversation_id}")
}

pub fn sidebar_activity_target_id(conversation_id: &str) -> String {
    format!("{SIDEBAR_ACTIVITY_PREFIX}{conversation_id}")
}

pub fn project_show_more_target_id(project_id: &str) -> String {
    format!("{PROJECT_SHOW_MORE_PREFIX}{project_id}")
}

pub fn project_tasks_target_id(id: &str) -> String {
    format!("lilia.sidebar.project.tasks.{id}")
}

pub fn task_row_target_id(id: &str) -> String {
    format!("lilia.tasks.row.{id}")
}

pub fn task_criterion_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.criterion.check.{id}")
}

pub fn task_criterion_text_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.criterion.text.{id}")
}

pub fn task_criterion_remove_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.criterion.remove.{id}")
}

pub fn task_conversation_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.conversation.{id}")
}

pub fn task_unlink_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.unlink.{id}")
}

pub fn task_related_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.related.{id}")
}

pub fn task_dependency_remove_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.dependency.remove.{id}")
}

pub fn task_dependency_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.dependency.choice.{id}")
}

pub fn task_ready_reminder_choice_target_id(remind: bool) -> String {
    format!("lilia.tasks.detail.ready-reminder.choice.{remind}")
}

pub fn conversation_to_task_target_id(id: &str) -> String {
    format!("lilia.sidebar.conversation.to-task.{id}")
}

pub fn conversation_link_task_target_id(id: &str) -> String {
    format!("lilia.sidebar.conversation.link-task.{id}")
}

pub fn conversation_unlink_task_target_id(id: &str) -> String {
    format!("lilia.sidebar.conversation.unlink-task.{id}")
}

pub fn conversation_labels_target_id(conversation_id: &str) -> String {
    format!("lilia.sidebar.conversation.labels.{conversation_id}")
}

pub fn conversation_label_choice_target_id(label: &str) -> String {
    format!("lilia.sidebar.conversation.label-choice.{label}")
}

pub fn conversation_more_hits_target_id(conversation_id: &str) -> String {
    format!("lilia.sidebar.conversation.more-hits.{conversation_id}")
}

pub fn message_hit_target_id(conversation_id: &str, message_id: &str) -> String {
    format!("lilia.sidebar.conversation.hit.{conversation_id}.{message_id}")
}

pub fn sidebar_tag_target_id(tag: &str) -> String {
    format!("lilia.workbench.sidebar.tag.{tag}")
}

pub fn sidebar_tag_choice_target_id(tag: &str) -> String {
    format!("lilia.workbench.sidebar.tag-choice.{tag}")
}

pub fn link_task_choice_target_id(id: &str) -> String {
    format!("lilia.sidebar.conversation.task-choice.{id}")
}

pub fn task_status_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.status.choice.{id}")
}

pub fn task_milestone_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.milestone.choice.{id}")
}

pub fn tasks_milestone_filter_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.filter.milestone.choice.{id}")
}

pub fn tasks_tag_filter_choice_target_id(tag: &str) -> String {
    format!("lilia.tasks.filter.tag.choice.{tag}")
}

/// `kind` tells conversations, tasks and milestones apart.
pub fn overview_attention_target_id(kind: &str, id: &str) -> String {
    format!("lilia.overview.attention.{kind}.{id}")
}

pub fn overview_count_target_id(status: lilia_contracts::ProductTaskStatus) -> String {
    format!("lilia.overview.count.{status:?}")
}

pub fn overview_milestone_target_id(id: &str) -> String {
    format!("lilia.overview.milestone.{id}")
}

pub fn overview_usage_target_id(conversation_id: &str) -> String {
    format!("lilia.overview.usage.{conversation_id}")
}

pub fn automation_row_target_id(automation_id: &str) -> String {
    format!("lilia.automations.row.{automation_id}")
}

pub fn automation_run_target_id(run_id: &str) -> String {
    format!("lilia.automations.run.{run_id}")
}

pub fn run_conversation_target_id(run_id: &str, step_id: &str) -> String {
    format!("lilia.automations.run.{run_id}.step.{step_id}.conversation")
}

pub fn run_row_target_id(run_id: &str) -> String {
    format!("lilia.automations.active.{run_id}")
}

pub fn task_run_target_id(run_id: &str) -> String {
    format!("lilia.tasks.detail.run.{run_id}")
}

pub fn task_role_target_id(role: &str) -> String {
    format!("lilia.tasks.detail.role.{role}")
}

/// The choices of a button that opens a few of them, by their place.
pub fn choice_target_id(button: &str, choice: usize) -> String {
    format!("{button}.choice.{choice}")
}

/// The first choice is the default agent.
pub fn task_role_choice_target_id(role: &str, choice: usize) -> String {
    format!("lilia.tasks.detail.role.{role}.choice.{choice}")
}

pub fn automation_step_target_id(step_id: &str) -> String {
    format!("lilia.automations.editor.step.{step_id}")
}

pub fn automation_step_menu_target_id(step_id: &str) -> String {
    format!("lilia.automations.editor.step.{step_id}.menu")
}

pub fn automation_step_action_target_id(step_id: &str, action: &str) -> String {
    format!("lilia.automations.editor.step.{step_id}.{action}")
}

pub fn automation_new_step_target_id(kind: &str) -> String {
    format!("lilia.automations.editor.add-step.{kind}")
}

pub fn milestone_row_target_id(id: &str) -> String {
    format!("lilia.milestones.row.{id}")
}

pub fn milestone_task_remove_target_id(id: &str) -> String {
    format!("lilia.milestones.detail.task.remove.{id}")
}

pub fn milestone_note_task_target_id(id: &str) -> String {
    format!("lilia.milestones.detail.note.task.{id}")
}

pub fn milestone_status_choice_target_id(id: &str) -> String {
    format!("lilia.milestones.detail.status.choice.{id}")
}

pub fn task_priority_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.priority.choice.{id}")
}

pub fn welcome_env_import_target_id(env_var: &str) -> String {
    format!("{WELCOME_ENV_IMPORT_PREFIX}{env_var}")
}

pub fn markdown_artifact_preview_target_id(id: &str) -> String {
    format!("{MARKDOWN_ARTIFACT_PREVIEW_PREFIX}{id}")
}

pub fn approval_deny_reason_target_id(action_id: &str) -> String {
    format!("{APPROVAL_DENY_REASON_PREFIX}{action_id}")
}

pub fn approval_deny_with_reason_target_id(action_id: &str) -> String {
    format!("{APPROVAL_DENY_WITH_REASON_PREFIX}{action_id}")
}

pub fn project_pin_target_id(project_id: &str) -> String {
    format!("{PROJECT_PIN_PREFIX}{project_id}")
}

pub fn project_archive_target_id(project_id: &str) -> String {
    format!("{PROJECT_ARCHIVE_PREFIX}{project_id}")
}

pub fn conversation_move_project_target_id(conversation_id: &str, project_id: &str) -> String {
    format!("{CONVERSATION_MOVE_PROJECT_PREFIX}{conversation_id}.{project_id}")
}

pub fn streaming_tool_toggle_target_id(call_id: &str) -> String {
    format!("{STREAMING_TOOL_TOGGLE_PREFIX}{call_id}")
}

pub fn streaming_tool_jump_target_id(call_id: &str) -> String {
    format!("{STREAMING_TOOL_JUMP_PREFIX}{call_id}")
}

// === Wave 2 desktop-workbench ===
pub const INSPECTOR_TERMINAL_DOCK_TOGGLE: &str =
    "lilia.task-session.inspector.terminal-dock-toggle";
pub const INSPECTOR_TERMINAL_DOCK_SPLIT: &str = "lilia.task-session.inspector.terminal-dock-split";
pub const INSPECTOR_CLOSE_SAVE_ALL: &str = "lilia.task-session.inspector.close-save-all";
pub const INSPECTOR_CLOSE_KEEP_DRAFT: &str = "lilia.task-session.inspector.close-keep-draft";
pub const INSPECTOR_CLOSE_CANCEL: &str = "lilia.task-session.inspector.close-cancel";

pub const FILES_TAB_PREFIX: &str = "lilia.files.tab.";
pub const FILES_TAB_CLOSE_PREFIX: &str = "lilia.files.tab.close.";
pub const FILES_CONFLICT_RELOAD: &str = "lilia.files.conflict.reload";
pub const FILES_CONFLICT_OVERWRITE: &str = "lilia.files.conflict.overwrite";
pub const FILES_REVEAL_IN_FM: &str = "lilia.files.reveal-in-file-manager";
pub const FILES_IMAGE_PREVIEW: &str = "lilia.files.image-preview";
pub const FILES_SEARCH_CASE_TOGGLE: &str = "lilia.files.content-search.case-toggle";
pub const FILES_SEARCH_REGEX_TOGGLE: &str = "lilia.files.content-search.regex-toggle";
pub const FILES_SEARCH_GLOB_INPUT: &str = "lilia.files.content-search.glob-input";
pub const FILES_CODE_HINTS_MENU: &str = "lilia.files.code-hints.menu";
pub const FILES_CODE_HINTS_ON: &str = "lilia.files.code-hints.on";
pub const FILES_CODE_HINTS_OFF: &str = "lilia.files.code-hints.off";
pub const FILES_CODE_HINTS_ASK_ON: &str = "lilia.files.code-hints.ask.on";
pub const FILES_CODE_HINTS_ASK_OFF: &str = "lilia.files.code-hints.ask.off";
pub const FILES_LSP_DEFINITION: &str = "lilia.files.lsp.definition";
pub const FILES_LSP_HOVER: &str = "lilia.files.lsp.hover";
pub const FILES_LSP_REFERENCES: &str = "lilia.files.lsp.references";
pub const FILES_LSP_REFRESH_DIAGS: &str = "lilia.files.lsp.refresh-diags";
pub const FILES_LSP_REF_PREFIX: &str = "lilia.files.lsp.ref.";
pub const FILES_DIRTY_TAB_SAVE: &str = "lilia.files.dirty-tab.save";
pub const FILES_DIRTY_TAB_DISCARD: &str = "lilia.files.dirty-tab.discard";
pub const FILES_DIRTY_TAB_CANCEL: &str = "lilia.files.dirty-tab.cancel";

pub const DIFF_SUBTAB_BRANCHES: &str = "lilia.diff.subtab.branches";
pub const DIFF_AHEAD_BEHIND_PILL: &str = "lilia.diff.ahead-behind";
pub const DIFF_COMMIT_AMEND: &str = "lilia.diff.commit.amend";
pub const DIFF_COMMIT_EXPAND: &str = "lilia.diff.commit.expand";
pub const DIFF_COMMIT_AI_GEN: &str = "lilia.diff.commit.ai-generate";
pub const DIFF_GIT_PUSH_UPSTREAM: &str = "lilia.diff.git.push-upstream";
pub const DIFF_CONFLICT_OURS_PREFIX: &str = "lilia.diff.conflict.ours.";
pub const DIFF_CONFLICT_THEIRS_PREFIX: &str = "lilia.diff.conflict.theirs.";
pub const DIFF_MERGE_ABORT: &str = "lilia.diff.merge-abort";
pub const DIFF_BRANCH_DELETE_PREFIX: &str = "lilia.diff.branch.delete.";
pub const DIFF_REMOTE_BRANCH_CHECKOUT_PREFIX: &str = "lilia.diff.remote-branch.checkout.";
pub const DIFF_STASH_APPLY_PREFIX: &str = "lilia.diff.stash.apply.";
pub const DIFF_STASH_DROP_PREFIX: &str = "lilia.diff.stash.drop.";
pub const DIFF_STASH_PREVIEW_PREFIX: &str = "lilia.diff.stash.preview.";
pub const DIFF_WORKTREE_FORCE_TOGGLE: &str = "lilia.diff.worktree.force-toggle";
pub const DIFF_WORKTREE_OPEN_PREFIX: &str = "lilia.diff.worktree.open.";

pub const TERMINAL_CMD_CLEAR: &str = "lilia.terminal.cmd.clear";
pub const TERMINAL_CMD_SEARCH_TOGGLE: &str = "lilia.terminal.cmd.search-toggle";
pub const TERMINAL_SEARCH_INPUT: &str = "lilia.terminal.search.input";
pub const TERMINAL_SEARCH_PREV: &str = "lilia.terminal.search.prev";
pub const TERMINAL_SEARCH_NEXT: &str = "lilia.terminal.search.next";
pub const TERMINAL_SCROLL_UP: &str = "lilia.terminal.scroll.up";
pub const TERMINAL_SCROLL_DOWN: &str = "lilia.terminal.scroll.down";
pub const TERMINAL_SCROLL_BOTTOM: &str = "lilia.terminal.scroll.bottom";
pub const TERMINAL_LINK_PREFIX: &str = "lilia.terminal.link.";

pub const BROWSER_ALLOW_LOCALHOST_TOGGLE: &str = "lilia.browser.allow-localhost";
pub const BROWSER_INSPECTOR_DETAILS: &str = "lilia.browser.inspector.details";
pub const BROWSER_INSPECTOR_CONSOLE: &str = "lilia.browser.inspector.console";
pub const BROWSER_INSPECTOR_NETWORK: &str = "lilia.browser.inspector.network";
pub const BROWSER_CLEAR_LOGS: &str = "lilia.browser.inspector.clear-logs";

pub const SUBAGENTS_REFRESH: &str = "lilia.subagents.refresh";
pub const SUBAGENT_WORKTREE_DIFF_CLOSE: &str = "lilia.subagents.worktree.diff-close";

pub fn files_tab_target_id(path: &str) -> String {
    format!("{FILES_TAB_PREFIX}{path}")
}

pub fn files_tab_close_target_id(path: &str) -> String {
    format!("{FILES_TAB_CLOSE_PREFIX}{path}")
}

pub fn asset_row_target_id(key: &str) -> String {
    format!("lilia.assets.row.{key}")
}

pub fn diagram_part_menu_target_id(part: &crate::store::DiagramPart) -> String {
    diagram_part_target_id("menu", part)
}

pub fn diagram_part_edit_target_id(part: &crate::store::DiagramPart) -> String {
    diagram_part_target_id("edit", part)
}

pub fn diagram_part_remove_target_id(part: &crate::store::DiagramPart) -> String {
    diagram_part_target_id("remove", part)
}

fn diagram_part_target_id(action: &str, part: &crate::store::DiagramPart) -> String {
    use crate::store::DiagramPart;
    match part {
        DiagramPart::Node(id) => format!("lilia.diagrams.node.{action}.{id}"),
        DiagramPart::Edge { from, to } => format!("lilia.diagrams.edge.{action}.{from}>{to}"),
    }
}

pub fn diagram_edge_choice_target_id(node: &str) -> String {
    format!("lilia.diagrams.edge.choice.{node}")
}

pub fn principle_usage_choice_target_id(usage: &str) -> String {
    format!("lilia.principles.detail.usage.{usage}")
}

pub fn version_target_id(number: u32) -> String {
    format!("lilia.versions.version.{number}")
}

pub fn task_principle_choice_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.principles.choice.{id}")
}

/// The line below the answer of a turn that lists its memories.
pub fn used_memories_target_id(turn_id: &str) -> String {
    format!("lilia.conversation.memories.line.{turn_id}")
}

pub fn used_memories_view_target_id(turn_id: &str) -> String {
    format!("lilia.conversation.memories.view.{turn_id}")
}

pub fn used_memories_read_again_target_id(turn_id: &str) -> String {
    format!("lilia.conversation.memories.read_again.{turn_id}")
}

pub fn memory_use_target_id(action: &str, place: &MemoryUse) -> String {
    format!(
        "lilia.conversation.memories.{action}.{}.{}",
        place.turn, place.id
    )
}

pub fn memory_row_target_id(id: &str) -> String {
    format!("lilia.memories.row.{id}")
}

pub fn memory_tab_target_id(tab: &str) -> String {
    format!("lilia.memories.tab.{tab}")
}

/// One of the decisions on what may need tidying.
pub fn tidy_target_id(key: &str, decision: &str) -> String {
    format!("lilia.memories.tidy.{decision}.{key}")
}

/// The first or the second of two memories that are merged.
pub fn merge_choice_target_id(at: usize) -> String {
    format!("lilia.memories.merge.keep.{at}")
}

pub fn memory_filter_target_id(name: &str) -> String {
    format!("lilia.memories.filter.{name}")
}

pub fn plugin_command_target_id(plugin_id: &str, command: &str) -> String {
    format!("lilia.plugin-command.{plugin_id}.{command}")
}

pub fn plugin_card_panel_target_id(row: &str) -> String {
    format!("lilia.plugin-card.panel.{row}")
}

pub fn is_composer_input(id: &str) -> bool {
    id == COMPOSER_INPUT
}

/// Whether a key that is held down presses this only once: what it says may have changed since the
/// key went down.
pub fn takes_single_presses(id: &str) -> bool {
    matches!(
        id,
        AUTOMATION_SAVE
            | CONFIRM_DIALOG_CANCEL
            | CONFIRM_DIALOG_CONFIRM
            | DESIGN_NEW
            | DIAGRAMS_EMPTY_NEW
            | DIAGRAM_EDGE_FROM
            | DIAGRAM_EDGE_TO
            | DIAGRAM_PART_DONE
            | ASSET_CANCEL
            | ASSET_HISTORY
            | VERSIONS_BACK
            | VERSIONS_RESTORE
            | MEMORIES_NEW
            | MEMORIES_EMPTY_NEW
            | MEMORY_CANCEL
            | MEMORY_HISTORY
            | MEMORY_STATE
            | MEMORY_UNDO_MERGE
            | MEMORY_MERGE_CONFIRM
            | TASK_PRINCIPLES
            | PLUGIN_OFFER_ALLOW
            | COMPOSER_SEND
    ) || id.starts_with(&asset_row_target_id(""))
        || id.starts_with(&memory_row_target_id(""))
        || id.starts_with("lilia.memories.tidy.")
        || id.starts_with("lilia.conversation.memories.")
        || ["menu", "edit", "remove"].iter().any(|action| {
            let prefixes = ["node", "edge"].map(|part| format!("lilia.diagrams.{part}.{action}."));
            prefixes.iter().any(|prefix| id.starts_with(prefix))
        })
        || id.starts_with(&task_principle_choice_target_id(""))
}

pub fn task_principle_remove_target_id(id: &str) -> String {
    format!("lilia.tasks.detail.principles.remove.{id}")
}
