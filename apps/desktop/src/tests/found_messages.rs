//! 会话标签、搜索到的消息与分叉来源。

use std::time::{Duration, Instant};

use lilia_contracts::Actor;
use lilia_harness::{ConversationId, ConversationRunState, TextQuery};
use lilia_product::{NewTask, ProductCommand};
use nana_ui::RuntimeProgramUpdate;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionMenuItem, Activate, Button, Chip, Entity, ListItem, MenuItemMark, SidebarRow, Text,
    TextChanged, TextInput, TextSelection, TextSubmitted,
};
use nana_ui::theme::ThemeAppearance;
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{WindowEvent, WindowId};

use super::desk::{Desk, open_app, snapshot};
use super::project_page::run;
use super::snapshots::{Host, host_of};
use super::support::{ScriptedAdapter, text};
use crate::app::LiliaDesktopApp;
use crate::messages::{ConversationMsg, DesktopMessage, ProjectPageMsg, SettingsMsg, ShellMsg};
use crate::store::{
    AwaitedMessage, ConversationRow, ConversationStoreStoreFields, MessageHits,
    ProjectPageStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields, SidebarMenuKind,
    TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, edit_draft,
};
use crate::target_ids;

/// A turn that ended well.
fn ended(conversation: &str) -> DesktopMessage {
    let ended = ConversationMsg::TurnFinished {
        conversation_id: conversation.to_owned(),
        status_note: None,
        error: None,
        cancelled: false,
        completed_cleanly: true,
    };
    ended.into()
}

const QUESTION: &str = "为什么服务启动时还要拿写入锁？";
const REPLY: &str = "因为桌面和服务可能同时启动。先取得写入锁，再打开数据库，失败时给出占用者。";

struct Conversations {
    desk: Desk,
    adapter: std::sync::Arc<ScriptedAdapter>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

impl Conversations {
    fn open() -> Self {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let desk = Desk::open(dirs.0.path(), dirs.1.path(), &adapter);
        Self {
            desk,
            adapter,
            _dirs: dirs,
        }
    }

    /// Each turn is a prompt and its reply.
    fn add(&mut self, title: &str, turns: &[(&str, &str)]) -> String {
        let id = {
            let harness = self.desk.app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let made = harness.create_conversation(Some(&project), title).unwrap();
            for (prompt, reply) in turns {
                let reply = (*reply).to_owned();
                self.adapter.set_script(move |_| text(&reply));
                harness.run_conversation_prompt(&made.id, prompt).unwrap();
            }
            made.id.as_str().to_owned()
        };
        self.open_conversation(&id);
        id
    }

    fn open_conversation(&mut self, id: &str) {
        self.desk.send(ShellMsg::SelectConversation(id.to_owned()));
    }

    fn label(&mut self, id: &str, labels: &[&str]) {
        for label in labels {
            self.desk.send(ShellMsg::ToggleConversationLabel {
                conversation_id: id.to_owned(),
                label: (*label).to_owned(),
            });
        }
    }

    fn search(&mut self, text: &str) {
        let open = self.desk.store().shell().sidebar_search_open();
        if !open.get_untracked() {
            self.desk.send(ShellMsg::ToggleSidebarSearch);
        }
        let query = self.desk.store().shell().sidebar_search();
        query.set(text.to_owned());
        self.desk.send(ShellMsg::SidebarSearchTyped);
    }

    fn active(&self) -> String {
        let shell = self.desk.store().shell();
        shell.active_conversation_id().get_untracked()
    }

    fn is_mounted(&self, target: &str) -> bool {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        session.targets.mounted_node_id(world, target).is_some()
    }

    fn is_listed(&self, id: &str) -> bool {
        self.is_mounted(&target_ids::conversation_target_id(id))
    }

    fn read<V: nana_ui::runtime::ComponentView, T>(
        &self,
        target: &str,
        read: impl FnOnce(&V) -> T,
    ) -> T {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let context = self.desk.document.context();
        let node = session.targets.mounted_node_id(context.world(), target);
        let node = node.unwrap_or_else(|| panic!("{target} is not mounted"));
        context
            .read(Entity::<V>::from_stable_id(node), read)
            .unwrap()
    }

    fn hits(&self, id: &str) -> Vec<String> {
        let hits = self.desk.store().shell().sidebar_message_matches();
        hits.with(|hits| {
            let found = hits.found.get(id).map(|found| found.first(99, 9, 9));
            let found = found.unwrap_or_default().into_iter();
            found.map(|message| message.id).collect()
        })
    }

    /// The message the search in the conversation is at.
    fn current_match(&self) -> Option<String> {
        let timeline = self.desk.store().conversation().timeline();
        let ids = timeline.search_match_ids().get_untracked();
        let at = timeline.search_active_index().get_untracked();
        (timeline.search_open().get_untracked()).then(|| ids.get(at).cloned())?
    }

    fn open_label_menu(&mut self, id: &str) {
        self.desk.send(ShellMsg::OpenSidebarContextMenu {
            kind: SidebarMenuKind::Conversation,
            target_id: id.to_owned(),
            anchor: Some((60.0, 120.0)),
        });
        self.desk
            .emit::<ActionMenuItem, _>(&target_ids::conversation_labels_target_id(id), Activate);
        self.desk.layout();
    }

    fn mark(&self, label: &str) -> MenuItemMark {
        let target = target_ids::conversation_label_choice_target_id(label);
        self.read::<ActionMenuItem, _>(&target, |item| item.mark)
    }

    fn fork(&mut self, id: &str) -> String {
        std::thread::sleep(std::time::Duration::from_millis(5));
        self.desk.send(ShellMsg::ForkConversation(id.to_owned()));
        let fork = self.active();
        assert_ne!(fork, id);
        fork
    }

    fn send_prompt(&mut self, id: &str, prompt: &str) {
        std::thread::sleep(std::time::Duration::from_millis(5));
        {
            let harness = self.desk.app.harness_arc();
            let harness = harness.read().unwrap();
            let id = ConversationId::new(id).unwrap();
            harness.run_conversation_prompt(&id, prompt).unwrap();
        }
        self.open_conversation(id);
    }
}

#[test]
fn a_found_message_opens_its_conversation_at_the_message() {
    let mut desk = Conversations::open();
    let long = "没有关系的回复。\n\n".repeat(12);
    let mut turns = vec![(QUESTION, REPLY)];
    turns.extend(std::iter::repeat_n(("继续", long.as_str()), 25));
    turns.push(("写入锁会残留吗？", "写入锁由操作系统释放。"));
    let source = desk.add("统一写入入口", &turns);
    let other = desk.add("桌面与服务互斥", &[("你好", "写入锁由操作系统释放。")]);
    assert_eq!(desk.active(), other);

    desk.search("写入锁");
    let hits = desk.hits(&source);
    assert_eq!(hits.len(), 4);
    assert_eq!(desk.hits(&other).len(), 1);
    let target = |at: usize| target_ids::message_hit_target_id(&source, &hits[at]);
    assert!(desk.is_mounted(&target(1)));
    assert!(!desk.is_mounted(&target(2)));
    let more = target_ids::conversation_more_hits_target_id(&source);
    let label = desk.read::<Button, _>(&more, |button| button.label.to_string());
    assert_eq!(label, "还有 2 条");
    desk.desk.press(&more);
    desk.desk.layout();
    assert!(desk.is_mounted(&target(3)));
    assert!(!desk.is_mounted(&more));

    // The first message is far above what a conversation shows when it is opened.
    let copy = |at: usize| target_ids::timeline_copy_target_id(&hits[at]);
    desk.desk.emit::<ListItem, _>(&target(0), Activate);
    desk.desk.layout();
    assert_eq!(desk.active(), source);
    assert_eq!(desk.current_match().as_ref(), Some(&hits[0]));
    let timeline = desk.desk.store().conversation().timeline();
    assert_eq!(timeline.search_query().get_untracked(), "写入锁");
    assert!(desk.is_mounted(&copy(0)));
    assert!(!desk.is_mounted(&copy(3)));
    assert!(desk.read::<ListItem, _>(&target(0), |item| item.selected));

    desk.desk.emit::<ListItem, _>(&target(3), Activate);
    desk.desk.layout();
    assert_eq!(desk.current_match().as_ref(), Some(&hits[3]));
    assert!(desk.is_mounted(&copy(3)));
    assert!(!desk.is_mounted(&copy(0)));

    // More of the conversation does not move the match away.
    desk.send_prompt(&source, "写入锁还有什么？");
    assert_eq!(desk.current_match().as_ref(), Some(&hits[3]));
    assert_eq!(timeline.search_match_ids().get_untracked().len(), 6);

    // Opening another conversation meanwhile wins.
    desk.desk.send(ShellMsg::SelectConversation(other.clone()));
    assert_eq!(desk.active(), other);
    assert!(timeline.awaited_message().get_untracked().is_none());
}

#[test]
fn a_message_the_window_does_not_show_yet_is_loaded_and_a_gone_one_is_not_replaced() {
    let mut desk = Conversations::open();
    let id = desk.add("统一写入入口", &[(QUESTION, REPLY)]);
    let run = |desk: &Conversations, prompt: &str| {
        let harness = desk.desk.app.harness_arc();
        let conversation = ConversationId::new(&id).unwrap();
        let harness = harness.read().unwrap();
        harness
            .run_conversation_prompt(&conversation, prompt)
            .unwrap();
    };
    let choose = |desk: &mut Conversations, message: &str| {
        let query = desk.desk.store().shell().sidebar_search();
        desk.desk.send(ShellMsg::OpenMessage(AwaitedMessage {
            conversation_id: id.clone(),
            message_id: message.to_owned(),
            query: query.get_untracked(),
        }));
    };
    run(&desk, "写入锁还有什么？");
    desk.search("写入锁还有");
    let new = desk.hits(&id)[0].clone();
    let copy = target_ids::timeline_copy_target_id(&new);
    assert!(!desk.is_mounted(&copy));
    choose(&mut desk, &new);
    assert_eq!(desk.current_match().as_ref(), Some(&new));
    assert!(desk.is_mounted(&copy));
    let toast = desk.desk.store().shell().toast_message();
    let before = toast.get_untracked();

    run(&desk, "再说一次");
    desk.open_conversation(&id);
    desk.search("写入锁");
    let hits = desk.hits(&id);
    let gone = hits.last().unwrap();
    {
        let harness = desk.desk.app.harness_arc();
        let conversation = ConversationId::new(&id).unwrap();
        let harness = harness.read().unwrap();
        desk.adapter.set_script(|_| text("写入锁的另一个回答"));
        harness.regenerate_from_user_turn(&conversation, 2).unwrap();
    }
    desk.open_conversation(&id);
    assert_eq!(toast.get_untracked(), before);
    desk.desk.send(ConversationMsg::CloseConversationSearch);
    choose(&mut desk, gone);
    assert_eq!(desk.current_match(), None);
    assert_eq!(toast.get_untracked(), "这条消息已不在会话中");
}

/// The application with the threads it starts, and with more than one window.
pub(super) struct Running {
    pub(super) host: Host,
    _dirs: Vec<tempfile::TempDir>,
}

impl Running {
    fn open(conversations: &[(&str, &[(&str, &str)])]) -> (Self, Vec<String>) {
        assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let app = open_app(dirs.0.path(), dirs.1.path(), &adapter, |_| {});
        let ids = {
            let harness = app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let add = |(title, turns): &(&str, &[(&str, &str)])| {
                let made = harness.create_conversation(Some(&project), title).unwrap();
                for (prompt, reply) in *turns {
                    let reply = (*reply).to_owned();
                    adapter.set_script(move |_| text(&reply));
                    harness.run_conversation_prompt(&made.id, prompt).unwrap();
                }
                made.id.as_str().to_owned()
            };
            conversations.iter().map(add).collect()
        };
        let mut running = Self::with(app, vec![dirs.0, dirs.1]);
        running.select(&running.active());
        (running, ids)
    }

    pub(super) fn with(app: LiliaDesktopApp, dirs: Vec<tempfile::TempDir>) -> Self {
        Self {
            host: host_of(app),
            _dirs: dirs,
        }
    }

    pub(super) fn turn(&mut self) {
        self.host.turn();
        std::thread::sleep(Duration::from_millis(5));
    }

    pub(super) fn turn_until(&mut self, what: &str, is_so: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !is_so(self) {
            assert!(Instant::now() < deadline, "{what}");
            self.turn();
        }
    }

    /// The last turn begins once `time` is over, so what takes no longer than that has ended, even if
    /// the machine stood still meanwhile.
    pub(super) fn turn_for(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.turn();
        }
        self.turn();
    }

    pub(super) fn select(&mut self, id: &str) {
        self.host
            .update(ShellMsg::SelectConversation(id.to_owned()).into());
        let id = id.to_owned();
        self.turn_until("the conversation is shown", |running| {
            running.active() == id
        });
    }

    pub(super) fn open_window(&mut self, conversation: &str) -> WindowId {
        let message = ShellMsg::OpenConversationInNewWindow(conversation.to_owned());
        self.host.update(message.into());
        self.turn_until("the window opens", |running| {
            running.host.windows().count() == 2
        });
        let mut ids = self.host.windows().map(|(id, _)| id);
        ids.find(|id| *id != WindowId::PRIMARY).unwrap()
    }

    pub(super) fn store(&self, window: WindowId) -> Store<WorkbenchStore> {
        let app = &self.host.program().state.inner;
        app.window_session(window).unwrap().store
    }

    fn active(&self) -> String {
        let shell = self.store(WindowId::PRIMARY).shell();
        shell.active_conversation_id().get_untracked()
    }

    pub(super) fn send(&mut self, window: WindowId, message: impl Into<DesktopMessage>) {
        self.host.context_for(window).dispatch(message.into());
        self.turn();
    }

    /// As its text field does.
    fn type_search(&mut self, window: WindowId, query: &str) {
        let app = &self.host.program().state.inner;
        let session = app.window_session(window).unwrap();
        session.store.shell().sidebar_search().set(query.to_owned());
        session
            .dispatcher
            .dispatch(ShellMsg::SidebarSearchTyped.into());
        self.turn();
    }

    fn hits(&self, window: WindowId) -> MessageHits {
        let hits = self.store(window).shell().sidebar_message_matches();
        hits.with(|hits| (**hits).clone())
    }

    pub(super) fn is_mounted(&self, window: WindowId, target: &str) -> bool {
        self.node(window, target).is_some()
    }

    pub(super) fn node(
        &self,
        window: WindowId,
        target: &str,
    ) -> Option<nana_ui::runtime::StableNodeId> {
        let app = &self.host.program().state.inner;
        let targets = &app.window_session(window).unwrap().targets;
        let node = self.host.with_document(window, |document| {
            targets.mounted_node_id(document.context().world(), target)
        });
        node.unwrap().unwrap()
    }
}

#[test]
fn every_window_has_its_own_search() {
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &[(QUESTION, REPLY)]),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    let main = WindowId::PRIMARY;
    let other = running.open_window(&ids[1]);
    running.send(other, ShellMsg::ToggleSidebarSearch);
    running.type_search(other, "写入锁");
    running.turn_until("the second window finds it", |running| {
        running.hits(other).query == "写入锁"
    });
    assert!(running.hits(other).found.contains_key(&ids[0]));
    assert!(running.is_mounted(other, &target_ids::conversation_target_id(&ids[0])));
    assert!(!running.is_mounted(other, &target_ids::conversation_target_id(&ids[1])));
    assert_eq!(running.hits(main), MessageHits::default());
    assert_eq!(
        running.store(main).shell().sidebar_search().get_untracked(),
        ""
    );

    // Both at once: neither takes the answer of the other, nor stops it.
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.type_search(main, "照旧");
    running.type_search(other, "操作系统");
    running.turn_until("both windows have an answer", |running| {
        running.hits(main).query == "照旧" && running.hits(other).query == "操作系统"
    });
    assert!(running.hits(main).found.contains_key(&ids[1]));
    assert!(running.hits(other).found.is_empty());

    running.type_search(other, "写入锁");
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.turn_until("the search in the other window goes on", |running| {
        running.hits(other).query == "写入锁"
    });
    assert_eq!(running.hits(main), MessageHits::default());
}

#[test]
fn what_was_found_follows_the_conversations_and_stays_in_place() {
    let turns = [
        (QUESTION, REPLY),
        ("写入锁会残留吗？", "写入锁由系统释放。"),
    ];
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &turns),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    let main = WindowId::PRIMARY;
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.type_search(main, "写入锁");
    running.turn_until("the search answers", |running| {
        running.hits(main).query == "写入锁"
    });
    let hits = running.hits(main).found[&ids[0]].first(9, 9, 9);
    assert_eq!(hits.len(), 4);
    let more = target_ids::conversation_more_hits_target_id(&ids[0]);
    let more = Entity::<Button>::from_stable_id(running.node(main, &more).unwrap());
    let pressed = running.host.with_document_mut(main, |document| {
        let cx = document.context_mut();
        cx.update_component(more, |_, cx| cx.emit(Activate))
            .unwrap();
    });
    pressed.unwrap().unwrap();
    running.turn();
    let last = target_ids::message_hit_target_id(&ids[0], &hits[3].id);
    let row = running.node(main, &last);
    assert!(row.is_some());

    let run = |running: &Running, id: &str, prompt: &str| {
        let harness = running.host.program().state.inner.harness_arc();
        let id = ConversationId::new(id).unwrap();
        harness
            .read()
            .unwrap()
            .run_conversation_prompt(&id, prompt)
            .unwrap();
    };
    for (at, count) in [(1, 4), (0, 5)] {
        run(&running, &ids[at], "写入锁还有什么？");
        running.host.update(ShellMsg::RunStatesChanged.into());
        running.select(&ids[at]);
        running.turn_until("the new message is found", |running| {
            let found = running.hits(main).found;
            found.contains_key(&ids[1]) && found[&ids[0]].count() == count
        });
        running.turn();
        assert_eq!(running.node(main, &last), row, "after a change of {at}");
    }
}

#[test]
fn a_turn_that_ends_meanwhile_does_not_undo_what_the_user_opens() {
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &[(QUESTION, REPLY)]),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    running.select(&ids[1]);
    running.type_search(WindowId::PRIMARY, "写入锁");
    running.turn_until("the search answers", |running| {
        running.hits(WindowId::PRIMARY).query == "写入锁"
    });
    let hit = running.hits(WindowId::PRIMARY).found[&ids[0]].first(1, 9, 9);
    let message = AwaitedMessage {
        conversation_id: ids[0].clone(),
        message_id: hit[0].id.clone(),
        query: String::from("写入锁"),
    };
    running.host.update(ShellMsg::OpenMessage(message).into());
    running.host.update(ended(&ids[1]));
    running.turn_for(Duration::from_millis(500));
    assert_eq!(running.active(), ids[0]);
    let timeline = running.store(WindowId::PRIMARY).conversation().timeline();
    assert_eq!(timeline.search_match_ids().get_untracked()[0], hit[0].id);
    assert_eq!(timeline.search_active_index().get_untracked(), 0);
}

#[test]
fn a_conversation_that_fails_to_load_is_not_opened_later() {
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &[(QUESTION, REPLY)]),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    let main = WindowId::PRIMARY;
    running.select(&ids[1]);
    running.turn_for(Duration::from_secs(1));
    let harness = running.host.program().state.inner.harness_arc();
    let rename = |from: &str, to: &str| {
        let db = harness.read().unwrap().product_store().db();
        let rename = format!("ALTER TABLE {from} RENAME TO {to}");
        db.lock().execute(&rename, []).unwrap();
    };
    let shell = running.store(main).shell();
    let timeline = running.store(main).conversation().timeline();

    rename("conversations", "gone");
    let message = AwaitedMessage {
        conversation_id: ids[0].clone(),
        message_id: String::from("any"),
        query: String::from("写入锁"),
    };
    running.host.update(ShellMsg::OpenMessage(message).into());
    assert!(shell.loading_selection().get_untracked().is_some());
    running.turn_until("the window gives up", |_| {
        shell.loading_selection().get_untracked().is_none()
    });
    rename("gone", "conversations");
    assert!(timeline.awaited_message().get_untracked().is_none());
    assert_eq!(
        shell.selection_shown().get_untracked(),
        shell.selection_request().get_untracked()
    );
    assert!(shell.toast_visible().get_untracked());

    // What is loaded again without being asked for fails without a word.
    let failed = shell.toast_message().get_untracked();
    shell.toast_message().set(String::new());
    rename("conversations", "gone");
    running.host.update(ended(&ids[1]));
    running.turn_until("the reload fails", |_| {
        shell.selection_shown().get_untracked() == shell.selection_request().get_untracked()
    });
    running.turn_for(Duration::from_millis(500));
    rename("gone", "conversations");
    assert_ne!(shell.toast_message().get_untracked(), failed);

    running.host.update(ended(&ids[1]));
    running.turn_for(Duration::from_millis(500));
    assert_eq!(running.active(), ids[1]);
    running.select(&ids[0]);
}

#[test]
fn a_message_of_a_deleted_conversation_is_not_awaited() {
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &[(QUESTION, REPLY)]),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    running.select(&ids[1]);
    {
        let harness = running.host.program().state.inner.harness_arc();
        let id = ConversationId::new(&ids[0]).unwrap();
        harness.read().unwrap().delete_conversation(&id).unwrap();
    }
    let message = AwaitedMessage {
        conversation_id: ids[0].clone(),
        message_id: String::from("any"),
        query: String::from("写入锁"),
    };
    running.host.update(ShellMsg::OpenMessage(message).into());
    let timeline = running.store(WindowId::PRIMARY).conversation().timeline();
    assert!(timeline.awaited_message().get_untracked().is_none());
    assert_eq!(running.active(), ids[1]);
}

#[test]
fn what_a_second_window_opens_stays_in_it() {
    let (mut running, ids) = Running::open(&[("统一写入入口", &[(QUESTION, REPLY)])]);
    let main = WindowId::PRIMARY;
    let directory = tempfile::tempdir().unwrap();
    let servers = r#"{ "mcpServers": { "tools": { "command": "true" } } }"#;
    std::fs::write(directory.path().join(".mcp.json"), servers).unwrap();
    let theirs = {
        let harness = running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        let path = directory.path().display().to_string();
        let project = harness.create_project("另一个项目", Some(&path)).unwrap();
        let made = harness
            .create_conversation(Some(&project.id), "命名约定")
            .unwrap();
        made.id.as_str().to_owned()
    };
    let other = running.open_window(&ids[0]);
    running.send(other, ShellMsg::SelectConversation(theirs.clone()));
    running.turn_until("the second window shows it", |running| {
        let shell = running.store(other).shell();
        shell.active_conversation_id().get_untracked() == theirs
    });
    running.send(other, SettingsMsg::RefreshRuntime);
    let asks = |running: &Running, window| {
        let asked = running.store(window).shell().project_commands();
        asked.with(Option::is_some)
    };
    let lists_it = |running: &Running, window| {
        let servers = running.store(window).settings().mcp_servers();
        servers.with(|rows| rows.iter().any(|row| row.name == "tools"))
    };
    running.turn_until("the second window lists the server", |running| {
        lists_it(running, other)
    });
    assert!(asks(&running, other));
    running.turn_for(Duration::from_millis(500));
    assert_eq!(running.active(), ids[0]);
    assert!(!asks(&running, main) && !lists_it(&running, main));
}

#[test]
fn run_states_reach_every_window_once() {
    let (mut running, ids) = Running::open(&[
        ("统一写入入口", &[(QUESTION, REPLY)]),
        ("命名约定", &[("怎么命名？", "照旧。")]),
    ]);
    let main = WindowId::PRIMARY;
    let other = running.open_window(&ids[1]);
    running.turn_for(Duration::from_secs(1));
    let shown = running.active();
    let request = running.store(main).shell().selection_request();
    let before = request.get_untracked();
    for window in [main, other] {
        let rows = running.store(window).shell().conversations();
        rows.update(|rows| {
            for row in rows {
                row.run_state = ConversationRunState::Running;
            }
        });
    }

    running.host.update(ShellMsg::RunStatesChanged.into());
    // Every turn has work for as long as the windows go on telling each other.
    let quiet = running.host.turn_until_quiescent(Duration::ZERO, 200);
    assert!(quiet.settled);
    for window in [main, other] {
        let rows = running.store(window).shell().conversations();
        let is_idle = |row: &ConversationRow| row.run_state == ConversationRunState::Idle;
        assert!(rows.with(|rows| rows.iter().all(is_idle)));
    }
    running.turn_for(Duration::from_millis(500));
    assert!(
        running
            .host
            .turn_until_quiescent(Duration::ZERO, 200)
            .settled
    );
    assert_eq!(running.active(), shown);
    assert_eq!(request.get_untracked(), before + 1);
}

#[test]
fn closing_a_window_saves_its_text_and_leaves_the_main_one_alone() {
    let (mut running, ids) = Running::open(&[("统一写入入口", &[(QUESTION, REPLY)])]);
    let main = WindowId::PRIMARY;
    let harness = running.host.program().state.inner.harness_arc();
    let (project, tasks) = {
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        (project, std::sync::Arc::clone(harness.product_service()))
    };
    let command = ProductCommand::CreateTask(NewTask::new(project.clone(), "旧标题"));
    let task = run(&tasks, Actor::User, None, command).unwrap();
    let other = running.open_window(&ids[0]);
    running.send(other, ProjectPageMsg::Open(project.as_str().to_owned()));
    let store = running.store(other);
    store.project_page().tasks().set(vec![task.clone()]);
    let id = task.id.as_str();
    running.send(other, ProjectPageMsg::Select(id.to_owned()));
    edit_draft(store, id, |draft| {
        draft.title = Some(String::from("新标题"))
    });
    let app = &running.host.program().state.inner;
    let dispatcher = app.window_session(other).unwrap().dispatcher.clone();

    let close = WindowEvent::CloseRequested { id: other };
    running.host.window_event(close);
    running.turn_until("the text is saved", |_| {
        tasks.task(&task.id).unwrap().title == "新标题"
    });
    running.host.apply_update(RuntimeProgramUpdate {
        window_commands: vec![WindowCommand::Close(other)],
        ..RuntimeProgramUpdate::default()
    });
    assert_eq!(running.host.windows().count(), 1);

    dispatcher.dispatch(ShellMsg::ToggleSidebarSearch.into());
    running.turn_for(Duration::from_millis(100));
    let shell = running.store(main).shell();
    assert!(!shell.sidebar_search_open().get_untracked());
}

#[test]
fn letters_typed_faster_than_the_search_keep_their_order() {
    let (mut running, _) = Running::open(&[("统一写入入口", &[(QUESTION, REPLY)])]);
    let main = WindowId::PRIMARY;
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.turn();
    let shell = running.store(main).shell();
    for keys in ["lo", "ck", "ed"] {
        running.host.type_text(main, keys).unwrap();
        running.turn();
    }
    assert_eq!(shell.sidebar_search().get_untracked(), "locked");
    running.turn_until("the search answers", |running| {
        running.hits(main).query == "locked"
    });

    // Closing the search still empties the field.
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.send(main, ShellMsg::ToggleSidebarSearch);
    running.turn();
    running.host.type_text(main, "ab").unwrap();
    running.turn();
    assert_eq!(shell.sidebar_search().get_untracked(), "ab");
}

#[test]
fn an_answer_to_an_older_search_is_dropped() {
    let mut desk = Conversations::open();
    let id = desk.add("统一写入入口", &[(QUESTION, REPLY)]);
    desk.search("写入锁");
    assert_eq!(desk.hits(&id).len(), 2);
    let (seq, late) = {
        let query = TextQuery::new("写入锁").unwrap();
        let search = desk.desk.app.harness_read().message_search();
        let found = search.search(&query, || true).unwrap().unwrap();
        let session = desk.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let seq = session.sidebar_search.number();
        let query = String::from("写入锁");
        (seq, MessageHits { query, found })
    };
    desk.search("没有这个词");
    desk.desk.send(ShellMsg::SidebarMessageSearchCompleted {
        seq,
        hits: late.clone(),
    });
    assert!(desk.hits(&id).is_empty());
    assert!(!desk.is_listed(&id));

    desk.desk.send(ShellMsg::ToggleSidebarSearch);
    desk.desk
        .send(ShellMsg::SidebarMessageSearchCompleted { seq, hits: late });
    assert!(desk.hits(&id).is_empty());
    assert!(desk.is_listed(&id));
}

#[test]
fn labels_are_ticked_and_added_in_a_menu_that_stays_open() {
    let mut desk = Conversations::open();
    let one = desk.add("统一写入入口", &[(QUESTION, REPLY)]);
    let other = desk.add("桌面与服务互斥", &[("你好", "好的。")]);
    desk.label(&other, &["存储", "调研"]);

    desk.open_label_menu(&one);
    assert_eq!(desk.mark("存储"), MenuItemMark::Check(false));
    let choice = target_ids::conversation_label_choice_target_id("存储");
    desk.desk.emit::<ActionMenuItem, _>(&choice, Activate);
    assert_eq!(desk.mark("存储"), MenuItemMark::Check(true));
    assert_eq!(desk.mark("调研"), MenuItemMark::Check(false));
    assert!(desk.read::<ActionMenuItem, _>(&choice, |item| item.keep_open));
    desk.desk.emit::<ActionMenuItem, _>(&choice, Activate);
    assert_eq!(desk.mark("存储"), MenuItemMark::Check(false));
    desk.desk.emit::<ActionMenuItem, _>(&choice, Activate);

    // Nobody has it any more, so it is gone.
    desk.label(&other, &["调研"]);
    assert!(!desk.is_mounted(&target_ids::conversation_label_choice_target_id("调研")));

    let shell = desk.desk.store().shell();
    let labels = |id: &str| {
        shell.conversations().with(|rows| {
            let row = rows.iter().find(|row| row.id == id).unwrap();
            row.labels.clone()
        })
    };
    assert_eq!(labels(&one), ["存储"]);
    desk.label(&one, &["  "]);
    assert_eq!(labels(&one), ["存储"]);
    let id = ConversationId::new(&one).unwrap();
    let harness = desk.desk.app.harness_arc();
    let stored = harness.read().unwrap().product_service().conversation(&id);
    assert_eq!(stored.unwrap().labels, ["存储"]);
}

#[test]
fn entering_a_label_only_adds_it() {
    let mut desk = Conversations::open();
    let id = desk.add("统一写入入口", &[(QUESTION, REPLY)]);
    desk.label(&id, &["存储"]);
    desk.open_label_menu(&id);
    let mut enter = |label: &str| {
        let document = desk.desk.document.document();
        let cx = desk.desk.document.context_mut();
        let field = cx.world().focused(document).unwrap();
        let field = Entity::<TextInput>::from_stable_id(field);
        let typed = TextChanged {
            value: label.into(),
            selection: TextSelection::default(),
        };
        let entered = TextSubmitted {
            value: label.to_owned(),
        };
        cx.update_component(field, |_, cx| cx.emit(typed)).unwrap();
        cx.update_component(field, |_, cx| cx.emit(entered))
            .unwrap();
        let session = desk.desk.app.window_session(WindowId::PRIMARY).unwrap();
        for message in session.dispatcher.take_pending() {
            desk.desk.send(message);
        }
        let conversation = ConversationId::new(&id).unwrap();
        let harness = desk.desk.app.harness_read();
        let stored = harness.product_service().conversation(&conversation);
        stored.unwrap().labels
    };
    assert_eq!(enter("存储"), ["存储"]);
    assert_eq!(enter("待跟进"), ["存储", "待跟进"]);
    assert_eq!(enter(" 待跟进 "), ["存储", "待跟进"]);
}

#[test]
fn chosen_tags_leave_the_conversations_that_have_all_of_them() {
    let mut desk = Conversations::open();
    let both = desk.add("统一写入入口", &[(QUESTION, REPLY)]);
    let one = desk.add("桌面与服务互斥", &[("你好", REPLY)]);
    let none = desk.add("别的", &[("你好", REPLY)]);
    desk.search("");
    assert!(!desk.is_mounted(&target_ids::sidebar_tag_target_id("存储")));
    desk.label(&both, &["存储", "待跟进"]);
    desk.label(&one, &["存储"]);

    let press = |desk: &mut Conversations, tag: &str| {
        let target = target_ids::sidebar_tag_target_id(tag);
        desk.desk.emit::<Chip, _>(&target, Activate);
    };
    let listed = |desk: &Conversations| [&both, &one, &none].map(|id| desk.is_listed(id));
    assert_eq!(listed(&desk), [true, true, true]);
    press(&mut desk, "存储");
    assert_eq!(listed(&desk), [true, true, false]);
    press(&mut desk, "待跟进");
    assert_eq!(listed(&desk), [true, false, false]);
    press(&mut desk, "待跟进");
    desk.search("你好");
    assert_eq!(listed(&desk), [false, true, false]);

    // Archived with the search still on, the chosen tag can be taken back.
    desk.desk
        .send(ShellMsg::ToggleArchiveConversation(both.clone()));
    desk.desk
        .send(ShellMsg::ToggleArchiveConversation(one.clone()));
    assert_eq!(listed(&desk), [false, false, false]);
    assert!(!desk.is_mounted(&target_ids::sidebar_tag_target_id("待跟进")));
    press(&mut desk, "存储");
    assert_eq!(listed(&desk), [false, false, true]);
    desk.desk.send(ShellMsg::ToggleSidebarSearch);
    assert_eq!(listed(&desk), [false, false, true]);
}

#[test]
fn a_long_list_of_found_conversations_comes_in_parts() {
    let mut desk = Conversations::open();
    let ids: Vec<String> = {
        let harness = desk.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let add = |at: usize| {
            let title = format!("会话 {at}");
            let made = harness.create_conversation(Some(&project), &title);
            made.unwrap().id.as_str().to_owned()
        };
        (0..30).map(add).collect()
    };
    desk.open_conversation(&ids[0]);
    let count = |desk: &Conversations| ids.iter().filter(|id| desk.is_listed(id)).count();
    desk.search("会话");
    assert_eq!(count(&desk), 20);
    let project = desk.desk.store().shell().active_project_id();
    let more = target_ids::project_show_more_target_id(&project.get_untracked());
    let label = desk.read::<SidebarRow, _>(&more, |row| row.label.to_string());
    assert_eq!(label, "展开其余 10 个会话");
    desk.desk.emit::<SidebarRow, _>(&more, Activate);
    desk.desk.layout();
    assert_eq!(count(&desk), 30);
    assert!(!desk.is_mounted(&more));
    desk.search("会话 ");
    assert_eq!(count(&desk), 20);
}

#[test]
fn a_fork_shows_where_it_comes_from_and_where_its_own_part_begins() {
    let mut desk = Conversations::open();
    let source = desk.add(
        "统一写入入口",
        &[(QUESTION, REPLY), ("然后呢？", "没有了。")],
    );
    assert!(!desk.is_mounted(target_ids::CONVERSATION_SOURCE));
    desk.label(&source, &["存储"]);
    let fork = desk.fork(&source);
    let own = desk.desk.store().shell().conversations();
    let labels = own.with(|rows| {
        let row = rows.iter().find(|row| row.id == fork).unwrap();
        row.labels.clone()
    });
    assert!(labels.is_empty());

    let divider = |desk: &Conversations| {
        desk.is_mounted(target_ids::CONVERSATION_FORK_DIVIDER)
            .then(|| {
                let target = target_ids::CONVERSATION_FORK_DIVIDER;
                desk.read::<Text, _>(target, |text| text.value.clone())
            })
    };
    assert_eq!(
        divider(&desk).as_deref(),
        Some("以上内容来自“统一写入入口”")
    );
    // Its place among the rows, counted in messages above it.
    let above = |desk: &Conversations| {
        let timeline = desk.desk.store().conversation().timeline();
        let turn = timeline.last_copied_turn().get_untracked()?;
        timeline.timeline_entries().with(|rows| {
            let last = crate::timeline::end_of_turn(rows, &turn)?.id.clone();
            Some(rows.iter().position(|row| row.id == last).unwrap() + 1)
        })
    };
    assert_eq!(above(&desk), Some(4));
    desk.send_prompt(&fork, "换个办法");
    assert_eq!(above(&desk), Some(4));

    // Another answer to the last copied question belongs to the fork.
    {
        let harness = desk.desk.app.harness_arc();
        let id = ConversationId::new(&fork).unwrap();
        let harness = harness.read().unwrap();
        harness.regenerate_from_user_turn(&id, 1).unwrap();
    }
    desk.open_conversation(&fork);
    assert_eq!(above(&desk), Some(2));

    desk.desk.press(target_ids::CONVERSATION_SOURCE);
    assert_eq!(desk.active(), source);
    assert!(!desk.is_mounted(target_ids::CONVERSATION_SOURCE));
    assert_eq!(divider(&desk), None);

    {
        let harness = desk.desk.app.harness_arc();
        let id = ConversationId::new(&source).unwrap();
        harness.read().unwrap().delete_conversation(&id).unwrap();
    }
    desk.open_conversation(&fork);
    let said = desk.read::<Text, _>(target_ids::CONVERSATION_SOURCE, |text| text.value.clone());
    assert_eq!(said, "分叉自已删除的会话");
    assert_eq!(divider(&desk).as_deref(), Some("以上内容来自已删除的会话"));
}

#[test]
fn snapshots_of_labels_found_messages_and_forks() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut desk = Conversations::open();
    let source = desk.add(
        "统一写入入口",
        &[
            (
                "写入入口合并了吗？",
                "写入入口已经合并到一处，旧的直接写入都移除了。",
            ),
            (QUESTION, REPLY),
            (
                "写入锁会残留吗？",
                "写入锁由操作系统释放，进程崩溃后不会残留。",
            ),
        ],
    );
    let other = desk.add(
        "桌面与服务互斥",
        &[(
            "崩溃以后呢？",
            "放心，写入锁由操作系统释放，进程崩溃后不会残留在磁盘上。",
        )],
    );
    desk.add("提示缓存命中率", &[("现在是多少？", "大约八成。")]);
    desk.label(&source, &["存储", "待跟进"]);
    desk.label(&other, &["存储"]);
    let labeled = desk.add("命名约定", &[("怎么命名？", "照旧。")]);
    desk.label(
        &labeled,
        &["调研", "发布准备", "需要讨论的很长的标签", "性能"],
    );
    let long_label = "三十二个字的标签".repeat(4);
    let long_title = desk.add(
        "一个很长的会话标题，在窄窗口里放不下",
        &[("你好", "好的。")],
    );

    for (appearance, name) in [
        (ThemeAppearance::Dark, "dark"),
        (ThemeAppearance::Light, "light"),
    ] {
        desk.desk.send(ShellMsg::SetTheme(appearance));
        let mut snapshots = OffscreenSnapshots::new().expect("GPU snapshots");
        for width in [1280, 700, 520] {
            desk.desk.viewport = Size::new(width, 800);
            desk.desk.send(ShellMsg::ViewportResized {
                width: width as f32,
                height: 800.0,
            });
            let mut shot = |desk: &mut Conversations, state: &str| {
                let name = format!("{state}-{name}-{width}");
                snapshot(&mut desk.desk, &mut snapshots, "LILIA_TAGS_SHOTS", &name);
            };
            desk.open_conversation(&other);
            desk.search("写入锁");
            shot(&mut desk, "search");
            let hit = desk.hits(&source)[0].clone();
            let hit = target_ids::message_hit_target_id(&source, &hit);
            desk.desk.emit::<ListItem, _>(&hit, Activate);
            shot(&mut desk, "search-opened");
            let tag = target_ids::sidebar_tag_target_id("存储");
            desk.desk.emit::<Chip, _>(&tag, Activate);
            shot(&mut desk, "search-tag");
            desk.desk.emit::<nana_ui::runtime::Popover, _>(
                target_ids::SIDEBAR_MORE_TAGS,
                nana_ui::runtime::PopoverToggled { open: true },
            );
            shot(&mut desk, "search-more-tags");
            desk.desk.send(ShellMsg::ToggleSidebarSearch);
            desk.desk.send(ConversationMsg::CloseConversationSearch);
            desk.open_label_menu(&source);
            shot(&mut desk, "label-menu");
            desk.desk.send(ShellMsg::CloseSidebarContextMenu);
        }
    }
    let fork = desk.fork(&source);
    desk.send_prompt(&fork, "换个办法试试");
    let long_fork = desk.fork(&long_title);
    desk.label(&long_fork, &[&long_label, "存储"]);
    for (appearance, name) in [
        (ThemeAppearance::Dark, "dark"),
        (ThemeAppearance::Light, "light"),
    ] {
        desk.desk.send(ShellMsg::SetTheme(appearance));
        let mut snapshots = OffscreenSnapshots::new().expect("GPU snapshots");
        for width in [1280, 700, 520] {
            desk.desk.viewport = Size::new(width, 800);
            desk.desk.send(ShellMsg::ViewportResized {
                width: width as f32,
                height: 800.0,
            });
            for (state, id) in [("fork", &fork), ("fork-long", &long_fork)] {
                desk.open_conversation(id);
                let name = format!("{state}-{name}-{width}");
                snapshot(&mut desk.desk, &mut snapshots, "LILIA_TAGS_SHOTS", &name);
            }
        }
    }
}
