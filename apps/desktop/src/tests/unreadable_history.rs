//! 历史读不出的会话仍在列表中，只能删除。

use lilia_contracts::ConversationId;
use lilia_harness::LiliaMode;
use nana_ui::runtime::view::StorePath;
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size};
use nana_ui_platform::WindowId;

use super::desk::{Desk, repository, snapshot};
use super::support::{FailingLogs, ScriptedAdapter, damage_database, text};
use crate::messages::{CodingMsg, ShellMsg};
use crate::store::{
    ChangeView, ChangesStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStoreStoreFields,
};
use crate::target_ids;

struct Damaged {
    desk: Desk,
    damaged: String,
    other: String,
    _home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
}

/// The damaged conversation is the one that was shown last.
fn open() -> Damaged {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let other = desk.conversation(&adapter, "整理发布说明", &[]);
    let damaged = desk.conversation(&adapter, "修复登录超时", &[]);
    drop(desk);
    let runtime = super::reopen_runtime(home.path(), LiliaMode::Code);
    let id = ConversationId::new(&damaged).unwrap();
    let session = runtime.ensure_conversation_session(&id).unwrap().session_id;
    drop(runtime);
    rusqlite::Connection::open(home.path().join("agent/sessions.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET payload_json = substr(payload_json, 1, 200)
             WHERE session_id = ?1",
            [session],
        )
        .unwrap();
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    desk.layout();
    Damaged {
        desk,
        damaged,
        other,
        _home: home,
        _workspace: workspace,
    }
}

impl Damaged {
    fn shows(&self, target: &str) -> bool {
        let world = self.desk.document.context().world();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        session.targets.mounted_node_id(world, target).is_some()
    }

    fn select(&mut self, conversation: &str) {
        let cx = self.desk.document.context_mut();
        self.desk
            .app
            .select_conversation(WindowId::PRIMARY, cx, conversation)
            .unwrap();
        self.desk.layout();
    }

    fn listed(&self) -> Vec<String> {
        let rows = self.desk.store().shell().conversations().get_untracked();
        rows.into_iter().map(|row| row.id).collect()
    }
}

#[test]
fn a_conversation_with_a_damaged_history_can_only_be_deleted() {
    let mut open = open();
    let (damaged, other) = (open.damaged.clone(), open.other.clone());
    assert!(open.listed().contains(&damaged));
    let shown = open.desk.store().shell().active_conversation_id();
    assert_eq!(shown.get_untracked(), damaged);
    assert!(open.shows(target_ids::CONVERSATION_UNREADABLE_DELETE));

    open.select(&other);
    assert!(open.shows(target_ids::COMPOSER_INPUT));
    assert!(!open.shows(target_ids::CONVERSATION_UNREADABLE_DELETE));

    open.select(&damaged);
    assert!(!open.shows(target_ids::COMPOSER_INPUT));
    open.desk.press(target_ids::CONVERSATION_UNREADABLE_DELETE);
    assert!(open.listed().contains(&damaged), "the user is asked first");
    open.desk.send(ShellMsg::ConfirmPendingAction);

    assert_eq!(open.listed(), [other]);
    assert!(open.shows(target_ids::COMPOSER_INPUT));
}

#[test]
fn the_changes_of_a_damaged_conversation_do_not_stay_loading() {
    let mut open = open();
    let changes = open.desk.store().tools().changes();
    for view in [ChangeView::Conversation, ChangeView::LastTurn] {
        open.desk.send(CodingMsg::SetChangeView(view));
        assert!(changes.loaded().get_untracked(), "{view:?}");
    }
}

/// The database gives errors for a while.
#[test]
fn a_conversation_that_fails_to_load_is_not_damaged_and_can_be_opened_later() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let other = desk.conversation(&adapter, "整理发布说明", &[]);
    let shown = desk.conversation(&adapter, "修复登录超时", &[]);
    drop(desk);

    let failing = FailingLogs::new(home.path(), "payload_json", "TRUE");
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let shell = desk.store().shell();
    assert_eq!(shell.active_conversation_id().get_untracked(), "");
    assert_eq!(
        shell.toast_message().get_untracked(),
        "会话加载失败，请重试"
    );
    assert_eq!(shell.conversations().get_untracked().len(), 2);
    let mut select = |conversation: &str| {
        let cx = desk.document.context_mut();
        let app = &mut desk.app;
        app.select_conversation(WindowId::PRIMARY, cx, conversation)
    };
    select(&other).unwrap_err();
    assert_eq!(shell.active_conversation_id().get_untracked(), "");

    drop(failing);
    select(&shown).unwrap();
    assert_eq!(shell.active_conversation_id().get_untracked(), shown);
    desk.layout();
    let world = desk.document.context().world();
    let targets = &desk.app.window_session(WindowId::PRIMARY).unwrap().targets;
    let mounted = |target| targets.mounted_node_id(world, target).is_some();
    assert!(mounted(target_ids::COMPOSER_INPUT));
    assert!(!mounted(target_ids::CONVERSATION_UNREADABLE_DELETE));
}

#[test]
fn a_damaged_database_does_not_ask_the_user_to_try_again() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let long = "0123456789".repeat(5_000);
    desk.conversation(&adapter, "整理日志", &[("log.txt", &long)]);
    drop(desk);
    damage_database(home.path());

    let desk = Desk::open(home.path(), workspace.path(), &adapter);

    let message = desk.store().shell().toast_message().get_untracked();
    assert_eq!(message, "会话数据库已损坏，无法读取这个会话。");
}

/// Set `LILIA_UNREADABLE_SNAPSHOT_DIR` to keep the images.
#[test]
fn a_damaged_history_is_painted_in_both_themes() {
    let mut open = open();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    open.desk.viewport = Size::new(1280, 800);
    for (theme, appearance) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        let tokens = builtin_theme_arc(appearance);
        let cx = open.desk.document.context_mut();
        cx.set_theme_tokens(tokens).unwrap();
        for (name, shown) in [
            ("list", open.other.clone()),
            ("opened", open.damaged.clone()),
        ] {
            open.select(&shown);
            snapshot(
                &mut open.desk,
                &mut snapshots,
                "LILIA_UNREADABLE_SNAPSHOT_DIR",
                &format!("{name}-{theme}"),
            );
        }
    }
}
