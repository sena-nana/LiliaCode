//! 新会话页显示的内容与由它开始的会话一致。

use std::path::Path;

use lilia_harness::{ConversationId, LiliaHarnessRuntime, LiliaPermissionMode, ReasoningEffort};
use nana_ui::runtime::DocumentId;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;

use super::desk::Desk;
use super::support::{ScriptedAdapter, text};
use crate::messages::{ConversationMsg, ConversationSelectionPayload, DesktopMessage, ShellMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationModes, ConversationStoreStoreFields,
    LiveStreamStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields,
    WorkbenchStoreStoreFields, parse_lilia_permission_mode,
};

const MAIN: WindowId = WindowId::PRIMARY;
const OTHER: WindowId = WindowId(2);

const ASK: ConversationModes = ConversationModes {
    permission: LiliaPermissionMode::Ask,
    reasoning_effort: ReasoningEffort::Auto,
    plan: false,
};
const FREE: ConversationModes = ConversationModes {
    permission: LiliaPermissionMode::Bypass,
    reasoning_effort: ReasoningEffort::High,
    plan: true,
};

struct Windows {
    desk: Desk,
    other: RuntimeDocument,
}

impl Windows {
    fn open(home: &Path, root: &Path) -> Self {
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let mut desk = Desk::open(home, root, &adapter);
        let id = DocumentId::new(9_101).unwrap();
        let mut other = super::open_document(id);
        let cx = other.context_mut();
        desk.app.mount_window(OTHER, cx, id).unwrap();
        Self { desk, other }
    }

    fn send(&mut self, window: WindowId, message: impl Into<DesktopMessage>) {
        if window == MAIN {
            return self.desk.send(message);
        }
        let cx = self.other.context_mut();
        let app = &mut self.desk.app;
        app.process_desktop_message(window, cx, None, message.into())
            .unwrap();
    }

    fn select_project(&mut self, window: WindowId, project: &str) {
        self.send(window, ShellMsg::SelectProject(project.to_owned()));
    }

    fn write(&mut self, window: WindowId, draft: &str) {
        self.send(window, ConversationMsg::DraftPromptChanged(draft.into()));
    }

    fn draft(&self, window: WindowId) -> String {
        let store = self.desk.app.window_session(window).unwrap().store;
        let composer = store.conversation().composer();
        composer.draft_prompt().get_untracked()
    }

    fn active(&self, window: WindowId) -> String {
        let store = self.desk.app.window_session(window).unwrap().store;
        store.shell().active_conversation_id().get_untracked()
    }

    fn shown(&self, window: WindowId) -> ConversationModes {
        let store = self.desk.app.window_session(window).unwrap().store;
        let composer = store.conversation().composer().get_untracked();
        ConversationModes {
            permission: parse_lilia_permission_mode(&composer.permission_mode),
            reasoning_effort: match composer.conversation_reasoning_effort.as_str() {
                "low" => ReasoningEffort::Low,
                "medium" => ReasoningEffort::Medium,
                "high" => ReasoningEffort::High,
                _ => ReasoningEffort::Auto,
            },
            plan: composer.plan_mode_enabled,
        }
    }

    fn with_conversation<T>(
        &self,
        conversation: &str,
        act: impl FnOnce(&LiliaHarnessRuntime, &ConversationId) -> T,
    ) -> T {
        let harness = self.desk.app.harness_arc();
        let id = ConversationId::new(conversation).unwrap();
        act(&harness.read().unwrap(), &id)
    }

    fn modes(&self, conversation: &str) -> ConversationModes {
        let harness = self.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let id = ConversationId::new(conversation).unwrap();
        ConversationModes {
            permission: harness.conversation_lilia_permission_mode(&id),
            reasoning_effort: harness.conversation_reasoning_effort(&id),
            plan: harness.is_conversation_plan_mode(&id),
        }
    }

    /// Sends a first message and returns the conversation that began with it.
    fn begin(&mut self, window: WindowId) -> String {
        assert_eq!(self.active(window), "");
        self.write(window, "开始");
        self.send(window, ConversationMsg::SubmitPrompt);
        let begun = self.active(window);
        assert!(!begun.is_empty());
        begun
    }

    fn choose(&mut self, window: WindowId, permission: &str, effort: &str) {
        let permission = ConversationMsg::SetConversationPermissionMode(permission.into());
        self.send(window, permission);
        let effort = ConversationMsg::SetConversationReasoningEffort(effort.into());
        self.send(window, effort);
    }

    /// Makes the most permissive modes the defaults of `project`, or takes its defaults away.
    fn set_defaults(&mut self, window: WindowId, project: &str, is_free: bool) {
        self.send(window, ShellMsg::OpenWorkspaceSettings(project.to_owned()));
        let (permission, effort) = if is_free {
            ("bypass", "high")
        } else {
            ("", "")
        };
        for message in [
            ShellMsg::SetWorkspaceSettingsPermissionMode(permission.into()),
            ShellMsg::SetWorkspaceSettingsReasoningEffort(effort.into()),
            ShellMsg::SetWorkspaceSettingsPlanMode(is_free),
            ShellMsg::SaveWorkspaceSettings,
        ] {
            self.send(window, message);
        }
    }

    fn project(&self, name: &str) -> String {
        let harness = self.desk.app.harness_arc();
        let made = harness.read().unwrap().create_project(name, None);
        made.unwrap().id.as_str().to_owned()
    }
}

#[test]
fn a_choice_on_the_page_outlives_what_other_windows_set() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("empty");
    windows.select_project(MAIN, &project);
    windows.choose(MAIN, "bypass", "high");
    windows.choose(OTHER, "ask", "low");
    windows.select_project(MAIN, &project);
    let chosen = ConversationModes {
        plan: false,
        ..FREE
    };
    assert_eq!(windows.shown(MAIN), chosen);
    let begun = windows.begin(MAIN);
    assert_eq!(windows.modes(&begun), chosen);
    assert_eq!(windows.shown(MAIN), chosen);
}

#[test]
fn a_page_shows_the_defaults_of_its_project() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let (plain, free) = (windows.project("plain"), windows.project("free"));
    windows.set_defaults(OTHER, &free, true);
    windows.select_project(MAIN, &plain);
    windows.choose(MAIN, "read_only", "low");
    let read_only = windows.shown(MAIN);

    windows.select_project(MAIN, &free);
    assert_eq!(windows.shown(MAIN), FREE);
    let begun = windows.begin(MAIN);
    assert_eq!(windows.modes(&begun), FREE);

    windows.select_project(MAIN, &plain);
    assert_eq!(windows.shown(MAIN), read_only);

    // Leaving the plan mode by choosing another holds against the default.
    let next = windows.project("next");
    windows.set_defaults(MAIN, &next, true);
    windows.select_project(MAIN, &next);
    windows.choose(MAIN, "ask", "auto");
    windows.select_project(MAIN, &next);
    assert_eq!(windows.shown(MAIN), ASK);
    let begun = windows.begin(MAIN);
    assert_eq!(windows.modes(&begun), ASK);
}

#[test]
fn a_conversation_begins_as_its_page_showed_it() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("raised");
    windows.choose(MAIN, "ask", "auto");
    windows.select_project(MAIN, &project);
    assert_eq!(windows.shown(MAIN), ASK);
    windows.set_defaults(OTHER, &project, true);
    let shown = windows.shown(MAIN);
    let begun = windows.begin(MAIN);
    assert_eq!(windows.modes(&begun), shown);

    // Lowered while the page still shows more.
    let project = windows.project("lowered");
    windows.set_defaults(OTHER, &project, true);
    windows.select_project(MAIN, &project);
    windows.set_defaults(OTHER, &project, false);
    let shown = windows.shown(MAIN);
    let begun = windows.begin(MAIN);
    assert_eq!(windows.modes(&begun), shown);

    // Shown and changed in the same window.
    let project = windows.project("own");
    windows.select_project(MAIN, &project);
    windows.set_defaults(MAIN, &project, true);
    assert_eq!(windows.shown(MAIN), FREE);
}

#[test]
fn two_windows_with_the_page_of_a_new_conversation() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let (project, next) = (windows.project("shared"), windows.project("next"));
    for window in [MAIN, OTHER] {
        windows.select_project(window, &project);
        windows.choose(window, "ask", "auto");
    }
    windows.send(OTHER, ConversationMsg::TogglePlanMode);
    let blank = windows.active(OTHER);
    assert!(!blank.is_empty());

    // The other window sees how its blank conversation is taken over.
    windows.choose(MAIN, "bypass", "high");
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    assert_eq!(windows.active(MAIN), blank);
    assert_eq!(windows.shown(MAIN), FREE);
    assert_eq!(windows.shown(OTHER), FREE);

    // What the other window shows stays saved when this one begins.
    let third = windows.project("third");
    windows.select_project(MAIN, &next);
    windows.select_project(OTHER, &third);
    windows.write(OTHER, "另一个窗口的草稿");
    windows.begin(MAIN);
    assert_eq!(windows.draft(OTHER), "另一个窗口的草稿");
    let fourth = windows.project("fourth");
    windows.select_project(MAIN, &fourth);
    assert_eq!(windows.draft(MAIN), "另一个窗口的草稿");
}

#[test]
fn a_draft_is_saved_for_the_conversation_of_its_window() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let [first, second] = ["first", "second"].map(|title| {
        let harness = windows.desk.app.harness_arc();
        let made = harness.read().unwrap().create_conversation(None, title);
        made.unwrap().id.as_str().to_owned()
    });
    let select = |windows: &mut Windows, window, id: &str| {
        windows.send(window, ShellMsg::SelectConversation(id.to_owned()));
    };
    select(&mut windows, MAIN, &first);
    select(&mut windows, OTHER, &second);
    windows.write(OTHER, "二");
    windows.write(MAIN, "一");
    select(&mut windows, MAIN, &second);
    assert_eq!(windows.draft(MAIN), "二");
    select(&mut windows, OTHER, &first);
    assert_eq!(windows.draft(OTHER), "一");
}

#[test]
fn a_mode_set_in_one_conversation_is_not_that_of_another() {
    for window in [MAIN, OTHER] {
        let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut windows = Windows::open(home.path(), root.path());
        let project = windows.project("shared");
        windows.choose(MAIN, "ask", "auto");
        let in_sidebar = || ShellMsg::NewConversationInProject(project.clone());
        windows.send(MAIN, in_sidebar());
        let first = windows.active(MAIN);
        windows.write(MAIN, "开始");
        windows.send(MAIN, ConversationMsg::SubmitPrompt);
        let launched = ShellMsg::ProjectFolderOpened {
            result: Ok(project.clone()),
            pending_new_conversation_title: Some("启动时新建".into()),
            pending_prompt: None,
        };
        windows.send(MAIN, launched);
        let second = windows.active(MAIN);

        windows.send(window, in_sidebar());
        let other = windows.active(window);
        assert!(other != first && other != second);
        windows.choose(window, "bypass", "high");
        let raised = ConversationModes {
            plan: false,
            ..FREE
        };
        assert_eq!(windows.modes(&other), raised);
        if window == OTHER {
            assert_eq!(windows.active(MAIN), second);
            assert_eq!(windows.shown(MAIN), ASK);
        }
        for conversation in [first, second] {
            assert_eq!(windows.modes(&conversation), ASK);
            let select = ShellMsg::SelectConversation(conversation.clone());
            windows.send(MAIN, select);
            assert_eq!(windows.shown(MAIN), ASK);
            // The page does not know of it, so the turn does not have it either.
            let id = ConversationId::new(&conversation).unwrap();
            let harness = windows.desk.app.harness_arc();
            let harness = harness.read().unwrap();
            harness
                .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
                .unwrap();
            drop(harness);
            windows.write(MAIN, "继续");
            windows.send(MAIN, ConversationMsg::SubmitPrompt);
            assert_eq!(windows.modes(&conversation), ASK);
        }
    }
}

#[test]
fn a_late_load_shows_the_modes_of_now() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("loading");
    windows.choose(MAIN, "bypass", "high");
    windows.select_project(MAIN, &project);
    let load = |windows: &Windows, conversation: &str| {
        let app = &windows.desk.app;
        let request_seq = app.begin_conversation_selection(windows.desk.store());
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        ShellMsg::ConversationSelectionLoaded(Box::new(ConversationSelectionPayload {
            request_seq,
            projects: harness.list_projects().unwrap(),
            conversations: harness.list_conversations().unwrap(),
            project_id: project.clone(),
            conversation_id: conversation.to_owned(),
            conversation_provider_override: None,
            conversation_model_override: None,
            messages: Vec::new(),
            trajectory: None,
            last_copied_turn: None,
            subagents: Vec::new(),
            interactions: Vec::new(),
            checkpoints: Vec::new(),
        }))
    };
    let loaded = load(&windows, "");
    windows.set_defaults(OTHER, &project, true);
    windows.send(MAIN, loaded);
    assert_eq!(windows.active(MAIN), "");
    assert_eq!(windows.shown(MAIN), FREE);

    let begun = windows.begin(MAIN);
    let loaded = load(&windows, &begun);
    windows.choose(MAIN, "ask", "auto");
    windows.send(MAIN, loaded);
    assert_eq!(windows.shown(MAIN), ASK);
    assert_eq!(windows.modes(&begun), ASK);
}

#[test]
fn an_edit_in_one_window_leaves_the_draft_of_the_other_to_be_kept() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("edited");
    windows.select_project(MAIN, &project);
    let conversation = windows.begin(MAIN);
    windows.write(MAIN, "原来的草稿");
    let select = ShellMsg::SelectConversation(conversation.clone());
    windows.send(OTHER, select);

    let entries = windows.desk.store().conversation().timeline();
    let entries = entries.timeline_entries().get_untracked();
    let sent = entries.iter().find(|row| row.user_turn_index.is_some());
    let edit = ConversationMsg::TimelineStartEdit(sent.unwrap().id.clone());
    windows.send(MAIN, edit);
    windows.write(MAIN, "改过的消息");
    let kept = |windows: &mut Windows| {
        windows.desk.app.persist_drafts_sync();
        let mut kept = crate::app::read_drafts_from_home(home.path());
        kept.conversation_drafts.remove(&conversation).unwrap().0
    };
    assert_eq!(kept(&mut windows), "原来的草稿");

    windows.write(OTHER, "另一个窗口的草稿");
    assert_eq!(kept(&mut windows), "另一个窗口的草稿");
}

#[test]
fn both_windows_of_a_conversation_show_its_modes() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    windows.choose(MAIN, "ask", "auto");
    let project = windows.project("shared");
    let blank = {
        let harness = windows.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let project = lilia_harness::ProjectId::new(&project).unwrap();
        let title = lilia_harness::DEFAULT_CONVERSATION_TITLE;
        let made = harness.create_conversation(Some(&project), title);
        made.unwrap().id.as_str().to_owned()
    };
    windows.send(OTHER, ShellMsg::SelectConversation(blank.clone()));
    windows.choose(MAIN, "bypass", "high");
    assert_eq!(windows.shown(OTHER), ASK);
    windows.send(MAIN, ShellMsg::NewConversationInProject(project));
    assert_eq!(windows.active(MAIN), blank);

    let of = |permission, plan| ConversationModes {
        permission,
        plan,
        ..FREE
    };
    let assert_both = |windows: &Windows, modes| {
        assert_eq!(windows.modes(&blank), modes);
        assert_eq!(
            [MAIN, OTHER].map(|window| windows.shown(window)),
            [modes; 2]
        );
    };
    use LiliaPermissionMode::{Ask, Bypass};
    assert_both(&windows, of(Bypass, false));
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    assert_both(&windows, of(Bypass, true));
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    assert_both(&windows, of(Bypass, false));
    windows.send(OTHER, ConversationMsg::TogglePlanMode);
    let ask = ConversationMsg::SetConversationPermissionMode("ask".into());
    windows.send(MAIN, ask);
    assert_both(&windows, of(Ask, false));

    // The phone approves a plan.
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    windows.with_conversation(&blank, |harness, id| {
        harness.set_conversation_plan_mode(id, false).unwrap();
    });
    for window in [MAIN, OTHER] {
        windows.send(window, ShellMsg::RunStatesChanged);
    }
    assert_both(&windows, of(Ask, false));
}

#[test]
fn a_queued_message_has_the_modes_that_were_shown() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("queued");
    windows.select_project(MAIN, &project);
    let begun = windows.begin(MAIN);
    windows.choose(MAIN, "ask", "auto");
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    windows.with_conversation(&begun, |harness, id| {
        let free = harness.set_conversation_lilia_permission_mode(id, FREE.permission);
        free.unwrap();
        harness.set_conversation_plan_mode(id, false).unwrap();
    });
    let live = windows.desk.store().conversation().live();
    live.generating_conversation_ids()
        .set([begun.clone()].into());
    windows.write(MAIN, "之后再做");
    windows.send(MAIN, ConversationMsg::SubmitPrompt);
    // The approval of the plan of the running turn may have ended the plan mode.
    assert_eq!(windows.modes(&begun), ASK);
    assert_eq!(windows.shown(MAIN), ASK);
}

#[test]
fn all_windows_show_the_part_of_a_change_that_was_saved() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("half");
    windows.select_project(MAIN, &project);
    let begun = windows.begin(MAIN);
    windows.choose(MAIN, "ask", "auto");
    windows.send(MAIN, ConversationMsg::TogglePlanMode);
    windows.send(OTHER, ShellMsg::SelectConversation(begun.clone()));
    let file = home.path().join("agent/plan_modes.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let choice = ConversationMsg::SetConversationPermissionMode("bypass".into());
    assert!(windows.desk.try_send(choice).is_err());
    let saved = ConversationModes {
        reasoning_effort: ReasoningEffort::Auto,
        ..FREE
    };
    assert_eq!(windows.modes(&begun), saved);
    assert_eq!(windows.shown(MAIN), saved);
    assert_eq!(windows.shown(OTHER), saved);
}

#[test]
fn a_page_whose_modes_cannot_be_kept_begins_nothing() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut windows = Windows::open(home.path(), root.path());
    let project = windows.project("blocked");
    windows.select_project(MAIN, &project);
    windows.choose(MAIN, "ask", "auto");
    windows.choose(OTHER, "bypass", "high");
    windows.write(MAIN, "开始");
    let conversations = |windows: &Windows| {
        let harness = windows.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        harness.list_conversations().unwrap().len()
    };
    let before = conversations(&windows);
    let file = home.path().join("agent/permission_modes.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(
        windows
            .desk
            .try_send(ConversationMsg::SubmitPrompt)
            .is_err()
    );
    assert_eq!(conversations(&windows), before);
    assert_eq!(windows.active(MAIN), "");
    assert_eq!(windows.draft(MAIN), "开始");
}
