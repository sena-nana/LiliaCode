use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use lilia_contracts::{
    Actor, AgentSessionRef, IdempotencyKey, ProductCommandMeta, ProductTask, ProductTaskPriority,
    ProductTaskStatus, ProjectId, TaskId,
};
use lilia_harness::{
    ConversationId, ConversationRunState, LiliaHarnessOptions, LiliaHarnessRuntime,
};
use lilia_product::{NewTask, ProductCommand, ProductService, TaskChange, TaskPatch};
use nana_ui::runtime::view::{StorePath, untrack};
use nana_ui::runtime::{Checkbox, Entity, ScrollView, ToggleChanged};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui::{HeadlessInput, InputPayload};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{
    InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey, QuitReason, QuitReply, WindowId,
};

use super::desk::{Desk, snapshot};
use super::support::{ScriptedAdapter, text};
use crate::messages::{ConversationMsg, DesktopMessage, ProjectPageMsg, ShellMsg};
use crate::store::{
    ApprovalRow, ComposerStoreStoreFields, ConversationStoreStoreFields,
    InteractionsStoreStoreFields, LiveStreamStoreStoreFields, ProjectPageStoreStoreFields,
    ProjectPageView, ShellStoreStoreFields, SidebarMenuKind, TaskDraft, TaskField,
    WorkbenchStoreStoreFields, WorkbenchTab, project_view, show_project_view,
};
use crate::target_ids;

mod automations;
mod diagrams;
mod memories;
mod milestones;
mod outputs;
pub(super) mod overview;
mod principles;
mod together;
mod used_memories;

struct Page {
    desk: Desk,
    project: ProjectId,
    _home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
}

pub(super) fn run(
    service: &ProductService,
    actor: Actor,
    seen: Option<&ProductTask>,
    command: ProductCommand,
) -> Option<ProductTask> {
    let key = uuid::Uuid::new_v4().to_string();
    let mut meta =
        ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
    meta.actor = Some(actor);
    meta.expected_revision = seen.map(|task| task.revision.into());
    let outcome = service.execute(&meta, &command).unwrap();
    outcome.task().cloned()
}

impl Page {
    fn open() -> Self {
        let mut page = Self::open_first(&ScriptedAdapter::new(vec![text("完成")]));
        page.show_tab(ProjectPageView::Tasks);
        page
    }

    /// The page of a project that was never looked at.
    fn open_first(adapter: &Arc<ScriptedAdapter>) -> Self {
        Self::open_with(adapter, |_| {})
    }

    fn open_with(
        adapter: &Arc<ScriptedAdapter>,
        edit: impl FnOnce(&mut LiliaHarnessOptions),
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let desk = Desk::open_with(home.path(), workspace.path(), adapter, edit);
        let project = {
            let harness = desk.app.harness_arc();
            let harness = harness.read().unwrap();
            let directory = workspace.path().display().to_string();
            harness
                .create_project("LiliaCode", Some(&directory))
                .unwrap()
                .id
        };
        let mut page = Self {
            desk,
            project,
            _home: home,
            _workspace: workspace,
        };
        page.show();
        page.handle_program_messages();
        page
    }

    /// Closes the window and opens the same home again.
    fn restart(self) -> Self {
        let Self {
            desk,
            project,
            _home,
            _workspace,
        } = self;
        drop(desk);
        let adapter = ScriptedAdapter::new(vec![text("完成")]);
        let desk = Desk::open(_home.path(), _workspace.path(), &adapter);
        let mut page = Self {
            desk,
            project,
            _home,
            _workspace,
        };
        page.show();
        page.show_tab(ProjectPageView::Tasks);
        page
    }

    fn show(&mut self) {
        let project = self.project.as_str().to_owned();
        self.desk.send(ProjectPageMsg::Open(project));
    }

    fn show_tab(&mut self, view: ProjectPageView) {
        show_project_view(self.desk.store(), view);
        self.handle_program_messages();
    }

    fn tab(&self) -> ProjectPageView {
        let store = self.desk.store();
        untrack(|| project_view(store))
    }

    fn with_harness<T>(&self, read: impl FnOnce(&LiliaHarnessRuntime) -> T) -> T {
        let harness = self.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        read(&harness)
    }

    fn service(&self) -> Arc<ProductService> {
        self.with_harness(|harness| Arc::clone(harness.product_service()))
    }

    fn add(&mut self, title: &str, edit: impl FnOnce(&mut NewTask)) -> ProductTask {
        let mut task = NewTask::new(self.project.clone(), title);
        edit(&mut task);
        let command = ProductCommand::CreateTask(task);
        let task = run(&self.service(), Actor::User, None, command).unwrap();
        self.desk.send(ProjectPageMsg::Reload);
        task
    }

    /// A change of an agent, as the event log reports it to the window.
    fn agent(&mut self, task: &TaskId, change: TaskChange) {
        let service = self.service();
        let seen = service.task(task).unwrap();
        let session = AgentSessionRef::new("another").unwrap();
        let command = ProductCommand::ChangeTask {
            id: task.clone(),
            change,
        };
        run(&service, Actor::Agent { session }, Some(&seen), command);
        let changed = vec![(task.as_str().to_owned(), true)];
        self.desk.send(ProjectPageMsg::Changed(changed));
    }

    fn task(&self, id: &TaskId) -> ProductTask {
        self.service().task(id).unwrap()
    }

    fn select(&mut self, task: &ProductTask) {
        self.desk
            .send(ProjectPageMsg::Select(task.id.as_str().to_owned()));
        self.handle_program_messages();
    }

    /// Chooses how to begin the task that is shown.
    fn start(&mut self, how: &str) {
        self.handle_program_messages();
        self.desk.click(target_ids::TASK_START);
        self.handle_program_messages();
        self.desk.click(how);
        self.handle_program_messages();
    }

    fn change(&mut self, id: &TaskId, change: TaskChange) {
        self.desk.send(ProjectPageMsg::Change {
            task_id: id.as_str().to_owned(),
            change,
        });
    }

    fn handle_program_messages(&mut self) {
        self.desk.layout();
        let messages = self.desk.document.context_mut().take_program_messages();
        for message in messages {
            self.desk
                .send(*message.downcast::<DesktopMessage>().unwrap());
        }
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        for message in session.dispatcher.take_pending() {
            self.desk.send(message);
        }
    }

    /// Handles what the background answers until nothing is left to do.
    fn settle(&mut self, inbox: &Receiver<DesktopMessage>) -> Vec<WindowCommand> {
        let mut commands = Vec::new();
        self.handle_program_messages();
        while self.desk.app.has_background_work() {
            let message = inbox.recv_timeout(Duration::from_secs(60)).unwrap();
            let cx = self.desk.document.context_mut();
            let answer =
                self.desk
                    .app
                    .process_desktop_message(WindowId::PRIMARY, cx, None, message);
            commands.append(&mut answer.unwrap());
            let windows = [(WindowId::PRIMARY, self.desk.document.context_mut())];
            self.desk.app.save_before_quit(windows.into_iter());
            self.handle_program_messages();
        }
        commands
    }

    fn hold(&self) -> Sender<()> {
        self.desk.app.hold_task_changes(self.project.as_str())
    }

    fn request_close(&mut self) -> Vec<WindowCommand> {
        let cx = self.desk.document.context_mut();
        let app = &mut self.desk.app;
        app.handle_close_requested(WindowId::PRIMARY, Some(cx))
            .window_commands
    }

    fn asks(&self) -> bool {
        self.desk.store().shell().confirm_open().get_untracked()
    }

    /// The name of the control at `target` for a screen reader.
    fn name(&mut self, target: &str) -> String {
        self.desk.layout();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let nodes = world.project_accessibility_nodes(&[node]);
        nodes[0].label.as_deref().unwrap_or_default().into()
    }

    /// Replaces what is in the text field at `target`, like a user who types there.
    fn type_into(&mut self, target: &str, text: &str) {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let (document, node) = (
            session.document,
            session
                .targets
                .mounted_node_id(self.desk.document.context().world(), target)
                .unwrap_or_else(|| panic!("{target} is not mounted")),
        );
        let cx = self.desk.document.context_mut();
        cx.focus_node(document, node).unwrap();
        cx.select_all_focused_text(document).unwrap();
        assert!(cx.replace_focused_text(document, text).unwrap());
        self.handle_program_messages();
    }

    /// Replaces what is in the field that has the focus.
    fn type_text(&mut self, text: &str) {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let document = session.document;
        let cx = self.desk.document.context_mut();
        cx.select_all_focused_text(document).unwrap();
        assert!(cx.replace_focused_text(document, text).unwrap());
        self.handle_program_messages();
    }

    fn press(&mut self, name: &'static str) {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let document = session.document;
        let cx = self.desk.document.context_mut();
        assert!(cx.dispatch_focused_key(document, &key(name, false)));
        self.handle_program_messages();
    }

    /// A key on the way it takes from the window, where the framework looks at it first.
    fn route(&mut self, name: &'static str, alt: bool) {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let document = session.document;
        let mut key = key(name, false);
        key.modifiers.alt = alt;
        let cx = self.desk.document.context_mut();
        let mut input = HeadlessInput::bind(cx, document);
        assert!(input.route(cx, InputPayload::Key(key)).unwrap().handled);
        self.handle_program_messages();
    }

    /// Whether the control at `target` has the focus.
    fn is_focused(&self, target: &str) -> bool {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        world.focused(session.document) == session.targets.mounted_node_id(world, target)
    }

    fn toast(&self) -> String {
        self.desk.store().shell().toast_message().get_untracked()
    }

    fn leave_field(&mut self) {
        let document = self
            .desk
            .app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .document;
        self.desk
            .document
            .context_mut()
            .clear_focus(document)
            .unwrap();
        self.handle_program_messages();
    }

    /// Escape in the field that has the focus.
    fn escape(&mut self) {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let document = session.document;
        let key = key("Escape", false);
        let cx = self.desk.document.context_mut();
        assert!(cx.dispatch_focused_key(document, &key));
        self.handle_program_messages();
    }

    fn is_shown(&self, target: &str) -> bool {
        self.desk
            .app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .targets
            .mounted_node_id(self.desk.document.context().world(), target)
            .is_some()
    }

    /// Whether the scrolled list around the control at `target` shows it whole.
    fn is_in_view(&mut self, target: &str) -> bool {
        self.desk.layout();
        let context = self.desk.document.context();
        let world = context.world();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let at = world.layout_box(node).unwrap();
        let mut scroll = world.parent_id(node).unwrap();
        let is_scroll = |node| {
            let view = Entity::<ScrollView>::from_stable_id(node);
            context.read(view, |_| ()).is_ok()
        };
        while !is_scroll(scroll) {
            scroll = world.parent_id(scroll).unwrap();
        }
        let port = world.layout_box(scroll).unwrap();
        let top = at.y - world.scroll_offset(scroll).unwrap().y;
        top >= port.y - 0.5 && top + at.height <= port.y + port.height + 0.5
    }

    fn draft_text(&self, id: &TaskId, field: &TaskField) -> Option<String> {
        self.desk.store().project_page().drafts().with(|drafts| {
            let draft = drafts.get(id.as_str());
            draft.and_then(|draft| draft.text(field).cloned())
        })
    }
}

fn key(name: &'static str, control: bool) -> KeyInput {
    KeyInput {
        physical: PhysicalKey(name.into()),
        logical: LogicalKey(name.into()),
        state: KeyState::Pressed,
        repeat: false,
        modifiers: InputModifiers {
            control,
            ..InputModifiers::default()
        },
    }
}

fn high_priority() -> TaskChange {
    TaskChange::Edit(TaskPatch {
        priority: Some(ProductTaskPriority::High),
        ..TaskPatch::default()
    })
}

fn status(status: ProductTaskStatus) -> TaskChange {
    TaskChange::SetStatus {
        status,
        blocked_reason: None,
    }
}

#[test]
fn text_is_saved_when_the_field_is_left() {
    let mut page = Page::open();
    let task = page.add("旧标题", |_| {});
    page.select(&task);

    page.type_into(target_ids::TASK_TITLE, "新标题");
    assert_eq!(page.task(&task.id).title, "旧标题");
    page.escape();
    page.leave_field();
    assert_eq!(page.task(&task.id).title, "旧标题");
    page.type_into(target_ids::TASK_TITLE, "新标题");
    page.leave_field();
    page.type_into(target_ids::TASK_DESCRIPTION, "第一行\n第二行");
    page.leave_field();

    let saved = page.task(&task.id);
    assert_eq!(saved.title, "新标题");
    assert_eq!(saved.description.as_deref(), Some("第一行\n第二行"));
    assert_eq!(page.draft_text(&task.id, &TaskField::Title), None);
}

#[test]
fn closing_waits_until_what_was_typed_is_saved() {
    let mut page = Page::open();
    let task = page.add("旧标题", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    page.type_into(target_ids::TASK_TITLE, "新标题");
    assert_eq!(page.request_close(), []);
    assert!(!page.asks());
    let shell = page.desk.store().shell();
    assert!(shell.toast_visible().get_untracked());
    assert_eq!(page.task(&task.id).title, "旧标题");
    drop(release);
    let commands = page.settle(&inbox);

    assert_eq!(commands, [WindowCommand::Close(WindowId::PRIMARY)]);
    assert!(!page.asks());
    assert_eq!(page.task(&task.id).title, "新标题");
}

#[test]
fn the_end_of_the_session_waits_until_everything_typed_is_saved() {
    let mut page = Page::open();
    let task = page.add("旧标题", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    page.type_into(target_ids::TASK_TITLE, "新标题");
    let windows = [(WindowId::PRIMARY, page.desk.document.context_mut())];
    let app = &mut page.desk.app;
    app.begin_quit(QuitReason::SessionEnd, windows.into_iter());
    assert!(matches!(app.quit_answer(), QuitReply::Later { .. }));
    page.type_into(target_ids::TASK_TITLE, "更新的标题");
    drop(release);
    assert_eq!(page.settle(&inbox), []);
    assert!(!page.asks());
    assert_eq!(page.desk.app.quit_answer(), QuitReply::Proceed);
    assert_eq!(page.task(&task.id).title, "更新的标题");
}

#[test]
fn closing_asks_about_text_that_only_the_user_can_decide_on() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();

    page.type_into(target_ids::TASK_TITLE, "我的标题");
    page.agent(&task.id, high_priority());
    page.settle(&inbox);
    assert_eq!(page.request_close(), []);
    assert!(page.asks());
    page.desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
    page.desk.click(target_ids::TASK_DROP_EDITS);

    page.desk.click(target_ids::TASKS_NEW);
    page.type_into(target_ids::NEW_TASK_TITLE, "还没创建");
    assert_eq!(page.request_close(), []);
    assert!(page.asks());
    page.desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
    page.desk.send(ProjectPageMsg::CancelNewTask);

    // A text that can be saved but then turns out to be too late.
    page.type_into(target_ids::TASK_TITLE, "我的标题");
    let release = page.hold();
    assert_eq!(page.request_close(), []);
    assert!(!page.asks());
    let service = page.service();
    let session = AgentSessionRef::new("another").unwrap();
    let command = ProductCommand::ChangeTask {
        id: task.id.clone(),
        change: status(ProductTaskStatus::InProgress),
    };
    let seen = page.task(&task.id);
    run(&service, Actor::Agent { session }, Some(&seen), command);
    drop(release);
    assert_eq!(page.settle(&inbox), []);
    assert!(page.asks());
    let kept = page.draft_text(&task.id, &TaskField::Title);
    assert_eq!(kept.as_deref(), Some("我的标题"));
}

#[test]
fn text_is_saved_when_its_field_disappears() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    let other = page.add("固定字段名", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();

    page.type_into(target_ids::TASK_DESCRIPTION, "切到设置");
    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.type_into(target_ids::TASK_NEW_CRITERION, "没按回车");
    page.desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    assert!(!page.is_shown(target_ids::TASK_DETAIL));
    page.settle(&inbox);
    let saved = page.task(&task.id);
    assert_eq!(saved.description.as_deref(), Some("切到设置"));
    assert_eq!(saved.completion_criteria.len(), 1);

    page.show();
    page.type_into(target_ids::TASK_TITLE, "切到别的任务");
    page.select(&other);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).title, "切到别的任务");
}

#[test]
fn text_that_could_not_be_saved_is_offered_again() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();

    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.type_into(target_ids::TASK_NEW_CRITERION, "只有一个入口");
    let service = page.service();
    let archive = |archived: bool| {
        let session = AgentSessionRef::new("another").unwrap();
        let seen = service.task(&task.id).unwrap();
        let command = ProductCommand::ChangeTask {
            id: task.id.clone(),
            change: TaskChange::SetArchived(archived),
        };
        run(&service, Actor::Agent { session }, Some(&seen), command);
    };
    archive(true);
    page.desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    page.settle(&inbox);
    assert!(page.task(&task.id).completion_criteria.is_empty());

    page.show();
    page.settle(&inbox);
    assert!(page.is_shown(target_ids::TASK_SAVE_EDITS));
    archive(false);
    page.desk.click(target_ids::TASK_SAVE_EDITS);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).completion_criteria.len(), 1);
    assert!(!page.is_shown(target_ids::TASK_SAVE_EDITS));
}

#[test]
fn text_for_a_deleted_task_can_be_found_again() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    let other = page.add("固定字段名", |_| {});
    page.select(&task);
    page.type_into(target_ids::TASK_DESCRIPTION, "还没保存的说明");
    page.agent(&task.id, TaskChange::Delete);
    page.select(&other);

    page.desk
        .click(&target_ids::task_row_target_id(task.id.as_str()));
    assert!(page.is_shown(target_ids::TASK_DROP_EDITS));
    page.desk.click(target_ids::TASK_DROP_EDITS);
    assert!(!page.is_shown(&target_ids::task_row_target_id(task.id.as_str())));
}

#[test]
fn saving_the_same_text_twice_adds_one_criterion() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    let save = || ProjectPageMsg::Save {
        task_id: task.id.as_str().to_owned(),
        field: TaskField::NewCriterion,
    };
    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.type_into(target_ids::TASK_NEW_CRITERION, "只有一个入口");
    page.desk.send(save());
    page.desk.send(save());
    page.leave_field();
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).completion_criteria.len(), 1);

    // Once saved, the same text is a new wish.
    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.type_into(target_ids::TASK_NEW_CRITERION, "只有一个入口");
    page.leave_field();
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).completion_criteria.len(), 2);
}

#[test]
fn going_back_to_the_old_text_wins_over_a_save_on_its_way() {
    let mut page = Page::open();
    let task = page.add("旧标题", |_| {});
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    page.type_into(target_ids::TASK_TITLE, "新标题");
    page.leave_field();
    page.type_into(target_ids::TASK_TITLE, "旧标题");
    page.leave_field();
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).title, "旧标题");
    assert_eq!(page.draft_text(&task.id, &TaskField::Title), None);
}

#[test]
fn removing_two_tags_at_once_removes_both() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.tags = vec!["甲".into(), "乙".into(), "丙".into()];
    });
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    for tag in ["甲", "乙"] {
        page.desk.send(ProjectPageMsg::RemoveTag {
            task_id: task.id.as_str().to_owned(),
            tag: tag.into(),
        });
    }
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).tags, ["丙"]);
}

#[test]
fn a_new_tag_is_added_on_enter_and_when_its_field_disappears() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| task.tags = vec!["甲".into()]);
    page.select(&task);
    let inbox = page.desk.app.run_in_background();
    let document = page
        .desk
        .app
        .window_session(WindowId::PRIMARY)
        .unwrap()
        .document;
    for (tag, by_key) in [("乙", true), ("丙", false)] {
        page.desk.click(target_ids::TASK_ADD_TAG);
        let cx = page.desk.document.context_mut();
        assert!(cx.replace_focused_text(document, tag).unwrap());
        page.handle_program_messages();
        if by_key {
            let cx = page.desk.document.context_mut();
            cx.submit_focused_text_input(document).unwrap();
        } else {
            page.desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
        }
        page.settle(&inbox);
    }
    assert_eq!(page.task(&task.id).tags, ["甲", "乙", "丙"]);
}

#[test]
fn a_refused_check_is_taken_back() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.completion_criteria = vec!["只有一个入口".into()];
    });
    page.select(&task);
    let target = target_ids::task_criterion_target_id(&task.completion_criteria[0].id);
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    let is_checked = |page: &Page| {
        let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let cx = page.desk.document.context();
        let node = session.targets.mounted_node_id(cx.world(), &target);
        let check = Entity::<Checkbox>::from_stable_id(node.unwrap());
        cx.read(check, |check| check.checked).unwrap()
    };

    page.desk.click(&target);
    assert!(is_checked(&page));
    let session = AgentSessionRef::new("another").unwrap();
    let command = ProductCommand::ChangeTask {
        id: task.id.clone(),
        change: high_priority(),
    };
    run(
        &page.service(),
        Actor::Agent { session },
        Some(&task),
        command,
    );
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.task(&task.id).completion_criteria[0].checked_at, None);
    assert!(!is_checked(&page));
}

#[test]
fn criteria_are_told_apart_by_name() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.completion_criteria = vec!["只有一个入口".into(), "过期的修改被拒绝".into()];
    });
    page.select(&task);
    let ids = task.completion_criteria.iter().map(|c| c.id.as_str());
    let (checks, texts): (Vec<_>, Vec<_>) = ids
        .map(|id| {
            (
                page.name(&target_ids::task_criterion_target_id(id)),
                page.name(&target_ids::task_criterion_text_target_id(id)),
            )
        })
        .unzip();
    assert_eq!(checks, ["只有一个入口", "过期的修改被拒绝"]);
    assert_ne!(texts[0], texts[1]);
}

#[test]
fn a_change_by_an_agent_does_not_lose_what_is_being_typed() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);

    page.type_into(target_ids::TASK_DESCRIPTION, "我的说明");
    page.agent(&task.id, high_priority());
    assert!(page.is_shown(target_ids::TASK_KEEP_EDITS));
    page.leave_field();
    assert_eq!(page.task(&task.id).description, None);

    // Neither another task nor another page drops the text.
    page.desk.send(ProjectPageMsg::Select(String::new()));
    let project = page.project.as_str().to_owned();
    page.desk.send(ShellMsg::SelectProject(project));
    assert!(!page.is_shown(target_ids::TASKS_PAGE));
    page.show();
    page.select(&task);
    assert!(page.is_shown(target_ids::TASK_KEEP_EDITS));

    page.desk.click(target_ids::TASK_KEEP_EDITS);
    let saved = page.task(&task.id);
    assert_eq!(saved.description.as_deref(), Some("我的说明"));
    assert_eq!(saved.priority, ProductTaskPriority::High);
    assert!(!page.is_shown(target_ids::TASK_KEEP_EDITS));
}

#[test]
fn text_for_a_criterion_that_an_agent_removed_waits_for_the_user() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.completion_criteria = vec!["只有一个入口".into()];
    });
    page.select(&task);
    let id = task.completion_criteria[0].id.clone();
    page.type_into(
        &target_ids::task_criterion_text_target_id(&id),
        "只有两个入口",
    );
    page.agent(&task.id, TaskChange::RemoveCriterion { id });
    page.desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    page.handle_program_messages();
    assert!(page.task(&task.id).completion_criteria.is_empty());

    page.show();
    page.desk.click(target_ids::TASK_KEEP_EDITS);
    let criteria = page.task(&task.id).completion_criteria;
    assert_eq!(criteria[0].text, "只有两个入口");
}

#[test]
fn giving_up_the_edits_shows_the_version_of_the_agent() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);

    page.type_into(target_ids::TASK_TITLE, "我的标题");
    let theirs = TaskPatch {
        title: Some("代理的标题".into()),
        ..TaskPatch::default()
    };
    page.agent(&task.id, TaskChange::Edit(theirs));
    page.desk.click(target_ids::TASK_DROP_EDITS);

    assert!(!page.is_shown(target_ids::TASK_KEEP_EDITS));
    assert_eq!(page.draft_text(&task.id, &TaskField::Title), None);
    assert_eq!(page.task(&task.id).title, "代理的标题");
}

#[test]
fn own_changes_beside_an_open_edit_are_no_conflict() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);

    page.type_into(target_ids::TASK_TITLE, "写入只有一个入口");
    page.change(&task.id, high_priority());
    page.change(&task.id, status(ProductTaskStatus::InProgress));
    assert!(!page.is_shown(target_ids::TASK_KEEP_EDITS));
    page.leave_field();

    let saved = page.task(&task.id);
    assert_eq!(saved.title, "写入只有一个入口");
    assert_eq!(saved.priority, ProductTaskPriority::High);
    assert_eq!(saved.status, ProductTaskStatus::InProgress);
}

#[test]
fn a_change_that_came_too_late_waits_for_the_decision_of_the_user() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);

    // The agent was faster and the window does not know yet.
    let service = page.service();
    let command = ProductCommand::ChangeTask {
        id: task.id.clone(),
        change: status(ProductTaskStatus::InProgress),
    };
    let session = AgentSessionRef::new("another").unwrap();
    run(&service, Actor::Agent { session }, Some(&task), command);
    page.change(&task.id, high_priority());

    assert_eq!(page.task(&task.id).priority, ProductTaskPriority::Normal);
    page.desk.click(target_ids::TASK_KEEP_EDITS);
    let saved = page.task(&task.id);
    assert_eq!(saved.priority, ProductTaskPriority::High);
    assert_eq!(saved.status, ProductTaskStatus::InProgress);
}

#[test]
fn text_of_a_task_that_an_agent_deleted_stays_until_the_user_gives_it_up() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.select(&task);

    page.type_into(target_ids::TASK_DESCRIPTION, "还没保存的说明");
    page.agent(&task.id, TaskChange::Delete);
    let kept = page.draft_text(&task.id, &TaskField::Description);
    assert_eq!(kept.as_deref(), Some("还没保存的说明"));
    assert!(page.is_shown(target_ids::TASK_DESCRIPTION));

    page.desk.click(target_ids::TASK_DROP_EDITS);
    assert!(!page.is_shown(target_ids::TASK_DETAIL));
}

#[test]
fn meeting_all_criteria_only_offers_to_complete_the_task() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.completion_criteria = vec!["只有一个入口".into()];
    });
    page.change(&task.id, status(ProductTaskStatus::InProgress));
    page.select(&task);

    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.escape();
    assert!(!page.is_shown(target_ids::TASK_NEW_CRITERION));
    page.desk.click(target_ids::TASK_ADD_CRITERION);
    page.type_into(target_ids::TASK_NEW_CRITERION, "过期的修改被拒绝");
    page.leave_field();
    let criteria = page.task(&task.id).completion_criteria;
    assert_eq!(criteria.len(), 2);
    assert!(!page.is_shown(target_ids::TASK_COMPLETE));

    for criterion in &criteria {
        page.desk.emit::<Checkbox, _>(
            &target_ids::task_criterion_target_id(&criterion.id),
            ToggleChanged { checked: true },
        );
    }
    assert_eq!(page.task(&task.id).status, ProductTaskStatus::InProgress);
    page.desk.click(target_ids::TASK_COMPLETE);
    assert_eq!(page.task(&task.id).status, ProductTaskStatus::Done);
}

#[test]
fn deleting_a_prerequisite_names_the_tasks_that_can_start_then() {
    let mut page = Page::open();
    let first = page.add("统一写入入口", |_| {});
    let other = page.add("固定字段名", |_| {});
    let next = page.add("任务依赖", |task| {
        task.depends_on = vec![first.id.clone()]
    });
    page.add("项目页", |task| {
        task.depends_on = vec![first.id.clone(), other.id.clone()];
    });

    page.desk
        .send(ProjectPageMsg::Delete(first.id.as_str().to_owned()));
    let shell = page.desk.store().shell();
    assert!(shell.confirm_open().get_untracked());
    let message = shell.confirm_message().get_untracked();
    let (start, wait) = message
        .split_once("可以直接开始")
        .expect("a task that can start");
    assert!(start.contains(&next.title) && !start.contains("项目页"));
    assert!(wait.contains("项目页"));

    assert!(page.service().task(&first.id).is_ok());
    page.desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(page.service().task(&first.id).is_err());
    assert!(page.task(&next.id).depends_on.is_empty());
}

#[test]
fn the_effect_of_a_deletion_stays_in_view_with_many_tasks() {
    let mut page = Page::open();
    let first = page.add(&"很长的标题".repeat(20), |_| {});
    for index in 0..60 {
        page.add(
            &format!("第 {index} 个{}", "很长的标题".repeat(20)),
            |task| {
                task.depends_on = vec![first.id.clone()];
            },
        );
    }
    page.desk
        .send(ProjectPageMsg::Delete(first.id.as_str().to_owned()));
    let message = page.desk.store().shell().confirm_message().get_untracked();
    assert!(message.contains("60") && message.ends_with("可以直接开始。"));
    assert!(message.chars().count() < 200, "{message}");
}

#[test]
fn a_new_task_starts_an_agent_conversation_only_when_asked() {
    let mut page = Page::open();
    page.desk.click(target_ids::TASKS_NEW);
    page.type_into(target_ids::NEW_TASK_TITLE, "修复主干测试");
    page.desk.click(target_ids::NEW_TASK_CREATE);
    let tasks = page.service().tasks_in_project(&page.project).unwrap();
    assert_eq!(tasks.len(), 1);
    let service = page.service();
    assert!(
        service
            .conversations_of_task(&tasks[0].id)
            .unwrap()
            .is_empty()
    );
    let shell = page.desk.store().shell();
    assert_eq!(shell.active_tab().get_untracked(), WorkbenchTab::Tasks);

    page.start(target_ids::TASK_START_CONVERSATION);
    let started = service.conversations_of_task(&tasks[0].id).unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(page.desk.active(), started[0].id.as_str());
    assert_eq!(
        shell.active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );

    // The task leads back to the conversation.
    page.show();
    page.desk.click(&target_ids::task_conversation_target_id(
        started[0].id.as_str(),
    ));
    assert_eq!(
        shell.active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );
}

#[test]
fn another_creation_leaves_the_new_task_dialog_alone() {
    let mut page = Page::open();
    let project = page.project.clone();
    let conversation = page.with_harness(|harness| {
        let created = harness.create_conversation(Some(&project), "解释折叠");
        created.unwrap().id
    });
    let id = conversation.as_str();
    page.desk
        .app
        .select_conversation(WindowId::PRIMARY, page.desk.document.context_mut(), id)
        .unwrap();
    page.show();
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();

    page.desk
        .send(ProjectPageMsg::TaskFromConversation(id.to_owned()));
    page.desk.click(target_ids::TASKS_NEW);
    page.type_into(target_ids::NEW_TASK_TITLE, "修复主干测试");
    drop(release);
    page.settle(&inbox);
    let store = page.desk.store().project_page();
    assert!(store.new_task_open().get_untracked());
    assert_eq!(store.new_task().get_untracked().title, "修复主干测试");

    // Hidden while it creates the task, the dialog does not create it again.
    let release = page.hold();
    page.desk.click(target_ids::NEW_TASK_CREATE);
    page.desk.send(ProjectPageMsg::HideNewTask);
    page.desk.click(target_ids::TASKS_NEW);
    let create = ProjectPageMsg::CreateTask {
        start_conversation: false,
    };
    page.desk.send(create);
    drop(release);
    page.settle(&inbox);
    let tasks = page.service().tasks_in_project(&page.project).unwrap();
    let mut titles: Vec<&str> = tasks.iter().map(|task| task.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["修复主干测试", "解释折叠"]);
    assert_eq!(store.new_task().get_untracked().title, "");
}

#[test]
fn two_tasks_can_start_a_conversation_at_once() {
    let mut page = Page::open();
    let first = page.add("统一写入入口", |_| {});
    let second = page.add("固定字段名", |_| {});
    let inbox = page.desk.app.run_in_background();
    for task in [&first, &second, &first] {
        page.desk.send(ProjectPageMsg::StartConversation(
            task.id.as_str().to_owned(),
        ));
    }
    page.settle(&inbox);
    let service = page.service();
    for task in [&first, &second] {
        assert_eq!(service.conversations_of_task(&task.id).unwrap().len(), 1);
    }
}

#[test]
fn a_conversation_from_a_task_begins_with_what_the_task_says() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |task| {
        task.description = Some("所有写入走同一个入口。\n".into());
        task.completion_criteria = vec!["旧入口删除".into(), "测试通过".into()];
    });
    let bare = page.add("固定字段名", |_| {});
    let done = task.completion_criteria[0].id.clone();
    page.change(
        &task.id,
        TaskChange::SetCriterionChecked {
            id: done,
            checked: true,
        },
    );
    let start = |page: &mut Page, task: &ProductTask| {
        page.desk.send(ProjectPageMsg::StartConversation(
            task.id.as_str().to_owned(),
        ));
        let composer = page.desk.store().conversation().composer();
        composer.draft_prompt().get_untracked()
    };
    assert_eq!(
        start(&mut page, &task),
        "所有写入走同一个入口。\n\n完成条件：\n- 测试通过"
    );
    let first = page.desk.active();
    let edited = String::from("先看旧入口");
    page.desk
        .send(ConversationMsg::DraftPromptChanged(edited.clone()));
    assert_eq!(start(&mut page, &bare), "");
    page.desk.send(ShellMsg::SelectConversation(first.clone()));
    let composer = page.desk.store().conversation().composer();
    assert_eq!(composer.draft_prompt().get_untracked(), edited);
    let first = ConversationId::new(first).unwrap();
    let messages = page.with_harness(|harness| harness.conversation_messages(&first).unwrap());
    assert!(messages.is_empty());
}

#[test]
fn dependencies_are_found_by_name_and_never_form_a_cycle() {
    let mut page = Page::open();
    let first = page.add("统一写入入口", |_| {});
    let second = page.add("旧调用方改用新入口", |_| {});
    let third = page.add("移除旧的写入代码", |task| {
        task.depends_on = vec![second.id.clone()];
    });
    page.select(&second);

    page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
    page.handle_program_messages();
    let choice =
        |task: &ProductTask| target_ids::task_dependency_choice_target_id(task.id.as_str());
    assert!(page.is_shown(&choice(&first)));
    assert!(page.name(&choice(&third)).contains("不能互相依赖"));
    page.type_text("旧的");
    assert!(!page.is_shown(&choice(&first)));
    page.press("Enter");
    assert!(page.task(&second.id).depends_on.is_empty());
    page.type_text("写入");
    page.press("Enter");
    assert_eq!(
        page.task(&second.id).depends_on,
        std::slice::from_ref(&first.id)
    );
    assert!(!page.is_shown(&choice(&third)));

    // The rule itself refuses what the picker would not offer.
    let fourth = page.add("固定字段名", |_| {});
    let refused = ProjectPageMsg::AddDependency {
        task_id: second.id.as_str().to_owned(),
        dependency: third.id.clone(),
    };
    page.desk.send(refused);
    assert_eq!(page.task(&second.id).depends_on.len(), 1);
    assert!(page.toast().contains("不能互相依赖"));
    page.agent(&second.id, high_priority());
    page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
    page.handle_program_messages();
    page.desk.click(&choice(&fourth));
    page.handle_program_messages();
    assert_eq!(page.task(&second.id).depends_on.len(), 2);

    page.desk
        .click(&target_ids::task_dependency_remove_target_id(
            first.id.as_str(),
        ));
    page.handle_program_messages();
    assert_eq!(
        page.task(&second.id).depends_on,
        std::slice::from_ref(&fourth.id)
    );
    page.desk
        .click(&target_ids::task_related_target_id(third.id.as_str()));
    let selected = page.desk.store().project_page().selected();
    assert_eq!(selected.get_untracked(), third.id.as_str());
}

#[test]
fn the_highlighted_choice_stays_in_view_and_the_focus_returns_to_the_button() {
    let mut page = Page::open();
    let task = page.add("旧调用方改用新入口", |_| {});
    let others: Vec<ProductTask> = (0..40)
        .map(|index| page.add(&format!("后续任务 {index}"), |_| {}))
        .collect();
    page.select(&task);
    let visible = |page: &mut Page, task: &ProductTask| {
        page.is_in_view(&target_ids::task_dependency_choice_target_id(
            task.id.as_str(),
        ))
    };
    page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
    page.handle_program_messages();
    assert!(visible(&mut page, &others[0]));
    assert!(!visible(&mut page, &others[20]));
    for _ in 0..20 {
        page.press("ArrowDown");
        page.desk.layout();
    }
    assert!(visible(&mut page, &others[20]));
    page.type_text("后续");
    assert!(visible(&mut page, &others[0]));
    page.press("ArrowDown");
    page.press("Enter");
    assert_eq!(
        page.task(&task.id).depends_on,
        std::slice::from_ref(&others[1].id)
    );
    assert!(page.is_focused(target_ids::TASK_ADD_DEPENDENCY));

    page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
    page.handle_program_messages();
    assert!(!page.is_focused(target_ids::TASK_ADD_DEPENDENCY));
    page.type_text("没有的任务");
    page.route("Escape", false);
    assert!(!page.is_shown(target_ids::TASK_DEPENDENCY_SEARCH));
    assert!(page.is_focused(target_ids::TASK_ADD_DEPENDENCY));
}

#[test]
fn starting_before_the_dependencies_are_done_is_asked_about_and_stays_possible() {
    let mut page = Page::open();
    let first = page.add("统一写入入口", |_| {});
    let second = page.add("旧调用方改用新入口", |task| {
        task.depends_on = vec![first.id.clone()];
    });
    page.select(&second);
    let conversations = |page: &Page| {
        let service = page.service();
        service.conversations_of_task(&second.id).unwrap().len()
    };

    // A cancelled dependency is not done.
    page.change(&first.id, status(ProductTaskStatus::Cancelled));
    page.start(target_ids::TASK_START_CONVERSATION);
    page.handle_program_messages();
    page.desk.click(target_ids::START_EARLY_CANCEL);
    assert_eq!(conversations(&page), 0);
    page.start(target_ids::TASK_START_CONVERSATION);
    page.handle_program_messages();
    page.desk.click(target_ids::START_EARLY_CONFIRM);
    page.handle_program_messages();
    assert_eq!(conversations(&page), 1);
    assert_eq!(page.task(&second.id).depends_on.len(), 1);
    // The user already works on it when the wait ends.
    page.agent(&first.id, status(ProductTaskStatus::Todo));
    page.show();
    page.start(target_ids::TASK_START_CONVERSATION);
    page.handle_program_messages();
    page.desk.click(target_ids::START_EARLY_CONFIRM);
    page.handle_program_messages();
    page.agent(&first.id, status(ProductTaskStatus::Done));
    page.handle_program_messages();
    let entry = target_ids::sidebar_activity_target_id(second.id.as_str());
    assert!(!page.is_shown(&entry));
    page.agent(&first.id, status(ProductTaskStatus::Todo));
    page.agent(&first.id, status(ProductTaskStatus::Done));
    page.handle_program_messages();
    assert!(page.is_shown(&entry));
    page.agent(&first.id, status(ProductTaskStatus::Todo));

    page.show();
    page.change(&second.id, status(ProductTaskStatus::InProgress));
    assert!(page.toast().contains("1 个依赖没有完成"));
    assert_eq!(page.task(&second.id).status, ProductTaskStatus::InProgress);
}

#[test]
fn a_task_that_became_ready_is_announced_once_also_after_a_restart() {
    let mut page = Page::open();
    let first = page.add("统一写入入口", |_| {});
    let second = page.add("旧调用方改用新入口", |task| {
        task.depends_on = vec![first.id.clone()];
    });
    let quiet = page.add("移除旧的写入代码", |task| {
        task.depends_on = vec![first.id.clone()];
    });
    page.select(&quiet);
    page.desk.click(target_ids::TASK_READY_REMINDER);
    page.desk
        .click(&target_ids::task_ready_reminder_choice_target_id(false));
    page.handle_program_messages();
    let entry = |task: &ProductTask| target_ids::sidebar_activity_target_id(task.id.as_str());
    let done = |page: &mut Page, wanted| {
        page.agent(&first.id, status(wanted));
        page.handle_program_messages();
    };
    done(&mut page, ProductTaskStatus::Done);
    assert!(page.is_shown(&entry(&second)));
    assert!(!page.is_shown(&entry(&quiet)));

    let mut page = page.restart();
    page.handle_program_messages();
    assert!(page.is_shown(&entry(&second)));
    done(&mut page, ProductTaskStatus::InProgress);
    assert!(!page.is_shown(&entry(&second)));
    done(&mut page, ProductTaskStatus::Done);
    page.desk.click(&entry(&second));
    page.handle_program_messages();
    let selected = page.desk.store().project_page().selected();
    assert_eq!(selected.get_untracked(), second.id.as_str());
    assert!(!page.is_shown(&entry(&second)));

    let mut page = page.restart();
    page.handle_program_messages();
    assert!(!page.is_shown(&entry(&second)));
    // Opening it in the list counts as well.
    done(&mut page, ProductTaskStatus::InProgress);
    done(&mut page, ProductTaskStatus::Done);
    assert!(page.is_shown(&entry(&second)));
    page.select(&second);
    page.handle_program_messages();
    assert!(!page.is_shown(&entry(&second)));
}

#[test]
fn escape_in_the_settings_leaves_the_running_conversation_alone() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.desk.send(ProjectPageMsg::StartConversation(
        task.id.as_str().to_owned(),
    ));
    let generating = page
        .desk
        .store()
        .conversation()
        .live()
        .generating_conversation_ids();
    let active = vec![page.desk.active()];
    generating.set(active.clone());
    page.desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));

    let cx = page.desk.document.context_mut();
    let handled = page.desk.app.handle_key_shortcut(
        WindowId::PRIMARY,
        cx,
        None,
        &key("Escape", false),
        false,
    );
    assert!(handled.unwrap());
    let shell = page.desk.store().shell();
    assert_eq!(
        shell.active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );
    assert_eq!(generating.get_untracked(), active);
}

#[test]
fn keys_on_the_page_do_not_answer_the_hidden_conversation() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    page.desk.send(ProjectPageMsg::StartConversation(
        task.id.as_str().to_owned(),
    ));
    let interactions = page.desk.store().conversation().interactions();
    interactions.approvals().set(vec![ApprovalRow {
        session_id: "session".into(),
        turn_id: "turn".into(),
        action_id: "action".into(),
        tool: "workspace.write_file".into(),
        summary: "src/a.rs".into(),
        input: None,
        version: 1,
        task: None,
    }]);
    page.show();

    for key in [key("Escape", false), key("Enter", true)] {
        let cx = page.desk.document.context_mut();
        let handled = page
            .desk
            .app
            .handle_key_shortcut(WindowId::PRIMARY, cx, None, &key, false);
        assert!(!handled.unwrap(), "{key:?}");
    }
}

#[test]
fn a_conversation_becomes_a_task_and_then_stays_in_its_project() {
    let mut page = Page::open();
    let existing = page.add("统一写入入口", |_| {});
    let project = page.project.clone();
    let (conversation, elsewhere) = page.with_harness(|harness| {
        (
            harness
                .create_conversation(Some(&project), "解释折叠")
                .unwrap()
                .id,
            harness.create_project("other", None).unwrap().id,
        )
    });
    let id = conversation.as_str().to_owned();
    page.desk
        .app
        .select_conversation(WindowId::PRIMARY, page.desk.document.context_mut(), &id)
        .unwrap();
    let menu = |page: &mut Page| {
        page.desk.send(ShellMsg::OpenSidebarContextMenu {
            kind: SidebarMenuKind::Conversation,
            target_id: id.clone(),
            anchor: Some((40.0, 200.0)),
        });
    };
    let linked = |page: &Page| {
        page.with_harness(|harness| {
            let store = harness.product_store();
            store.get_conversation(&conversation).unwrap().task_id
        })
    };

    menu(&mut page);
    page.desk
        .click(&target_ids::conversation_to_task_target_id(&id));
    let task = linked(&page).expect("a task");
    assert_eq!(page.task(&task).title, "解释折叠");

    page.desk
        .app
        .move_conversation_to_project(
            WindowId::PRIMARY,
            page.desk.document.context_mut(),
            &id,
            elsewhere.as_str(),
        )
        .unwrap();
    let shell = page.desk.store().shell();
    assert_eq!(shell.toast_tone().get_untracked(), "warning");
    let message = shell.toast_message().get_untracked();
    assert!(!message.contains("invalid state"), "{message}");
    let stayed = page.with_harness(|harness| {
        let store = harness.product_store();
        store.get_conversation(&conversation).unwrap().project_id
    });
    assert_eq!(stayed, project);

    menu(&mut page);
    page.desk
        .click(&target_ids::conversation_unlink_task_target_id(&id));
    assert_eq!(linked(&page), None);

    menu(&mut page);
    page.desk
        .click(&target_ids::conversation_link_task_target_id(&id));
    page.desk.click(&target_ids::link_task_choice_target_id(
        existing.id.as_str(),
    ));
    assert_eq!(linked(&page), Some(existing.id));
}

#[test]
fn deleting_the_project_leaves_its_page_and_keeps_its_tasks() {
    let mut page = Page::open();
    let task = page.add("统一写入入口", |_| {});
    let project = page.project.as_str().to_owned();
    page.desk
        .app
        .delete_project(
            WindowId::PRIMARY,
            page.desk.document.context_mut(),
            &project,
        )
        .unwrap();

    let store = page.desk.store();
    assert_eq!(
        store.shell().active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );
    let moved = page.task(&task.id);
    assert_ne!(moved.project_id, page.project);
    let shown = store.project_page().tasks().get_untracked();
    assert_eq!(shown[0].project_id, moved.project_id);
}

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_page_fits_wide_and_narrow_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open();
    let criteria = |task: &mut NewTask, texts: &[&str]| {
        task.completion_criteria = texts.iter().map(|text| (*text).into()).collect();
    };
    page.add("后台任务统一入口", |task| criteria(task, &["一"]));
    page.add("整理过期设计文档", |task| {
        task.priority = ProductTaskPriority::Low;
        criteria(task, &["一"]);
    });
    page.add("旧版本打开新数据库时拒绝写入", |task| {
        criteria(task, &["一", "二"]);
    });
    let done = page.add("修复主干测试", |task| {
        task.priority = ProductTaskPriority::High;
    });
    let blocked = page.add("桌面与服务互斥", |task| {
        task.priority = ProductTaskPriority::High;
        criteria(task, &["一", "二", "三"]);
    });
    let main = page.add("统一写入入口", |task| {
        task.priority = ProductTaskPriority::High;
        task.tags = vec!["存储".into(), "架构".into()];
        task.description =
            Some("把界面、代理和自动化对任务的修改收到同一个入口，避免互相覆盖。".into());
        criteria(
            task,
            &[
                "所有任务修改只经过一个入口",
                "过期版本的修改被拒绝并提示",
                "代理修改任务前需要批准",
                "移除旧的直接写入调用",
            ],
        );
    });
    page.change(&done.id, status(ProductTaskStatus::InProgress));
    page.change(&done.id, status(ProductTaskStatus::Done));
    page.change(
        &blocked.id,
        TaskChange::SetStatus {
            status: ProductTaskStatus::Blocked,
            blocked_reason: Some("等存储改动合并".into()),
        },
    );
    page.change(&main.id, status(ProductTaskStatus::InProgress));
    for criterion in &main.completion_criteria[..2] {
        page.change(
            &main.id,
            TaskChange::SetCriterionChecked {
                id: criterion.id.clone(),
                checked: true,
            },
        );
    }
    let conversations: Vec<ConversationId> = ["收口任务写入", "补充拒绝过期修改的提示"]
        .map(|title| {
            let project = page.project.clone();
            page.with_harness(|h| h.create_conversation(Some(&project), title).unwrap().id)
        })
        .into();
    for conversation in &conversations {
        let command = ProductCommand::ChangeTask {
            id: main.id.clone(),
            change: TaskChange::LinkConversation(conversation.clone()),
        };
        run(&page.service(), Actor::User, None, command);
    }
    let loose = page.with_harness(|harness| {
        let loose = harness.create_conversation(Some(&page.project), "解释时间线折叠逻辑");
        loose.unwrap().id.as_str().to_owned()
    });
    let first = conversations[0].as_str().to_owned();
    page.desk
        .app
        .select_conversation(WindowId::PRIMARY, page.desk.document.context_mut(), &first)
        .unwrap();

    page.desk.store().shell().conversations().update(|rows| {
        let row = rows.iter_mut().find(|row| row.id == first).unwrap();
        row.run_state = ConversationRunState::Running;
    });
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.desk
            .document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        let mut shot = |page: &mut Page, step: &str| {
            page.desk.layout();
            snapshot(
                &mut page.desk,
                &mut snapshots,
                "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                &format!("{step}-{name}"),
            );
        };
        page.desk.viewport = Size::new(1280, 800);
        page.show();
        page.desk.send(ProjectPageMsg::Select(String::new()));
        shot(&mut page, "list");
        page.select(&main);
        shot(&mut page, "detail");
        page.desk.click(target_ids::TASK_STATUS);
        shot(&mut page, "status-menu");
        page.desk.click(target_ids::TASK_STATUS);
        page.select(&blocked);
        shot(&mut page, "blocked");
        page.select(&main);

        let drafts = page.desk.store().project_page().drafts();
        let mut draft = TaskDraft::of(&page.task(&main.id));
        draft.new_tag = Some("发布".into());
        draft.unsaved = true;
        drafts.update(|drafts| {
            drafts.insert(main.id.as_str().to_owned(), draft);
        });
        shot(&mut page, "unsaved");
        page.desk.click(target_ids::TASK_DROP_EDITS);

        page.type_into(target_ids::TASK_DESCRIPTION, "所有修改都经过同一个入口。");
        let next = if name == "dark" {
            ProductTaskPriority::Urgent
        } else {
            ProductTaskPriority::High
        };
        page.agent(
            &main.id,
            TaskChange::Edit(TaskPatch {
                priority: Some(next),
                ..TaskPatch::default()
            }),
        );
        shot(&mut page, "conflict");
        page.desk.viewport = Size::new(860, 700);
        shot(&mut page, "narrow-conflict");
        page.desk.click(target_ids::TASK_DROP_EDITS);
        page.desk.send(ProjectPageMsg::Select(String::new()));
        shot(&mut page, "narrow-list");
        page.desk.viewport = Size::new(1280, 800);
        page.desk.click(target_ids::TASKS_NEW);
        shot(&mut page, "new-task");
        page.desk.click(target_ids::NEW_TASK_CANCEL);
        page.desk.send(ShellMsg::OpenSidebarContextMenu {
            kind: SidebarMenuKind::Conversation,
            target_id: first.clone(),
            anchor: Some((190.0, 312.0)),
        });
        shot(&mut page, "menu-linked");
        page.desk.send(ShellMsg::OpenSidebarContextMenu {
            kind: SidebarMenuKind::Conversation,
            target_id: loose.clone(),
            anchor: Some((190.0, 312.0)),
        });
        shot(&mut page, "menu-loose");
        page.desk
            .click(&target_ids::conversation_link_task_target_id(&loose));
        shot(&mut page, "menu-choose");
        let shown = page.desk.store().project_page().tasks();
        let few = shown.get_untracked();
        shown.update(|tasks| {
            for index in 0..60 {
                let mut task = main.clone();
                task.id = TaskId::new(format!("extra-{index}")).unwrap();
                task.title = format!("后续任务 {index}");
                task.depends_on = vec![main.id.clone()];
                tasks.push(task);
            }
        });
        shot(&mut page, "menu-many");
        page.desk
            .send(ProjectPageMsg::Delete(main.id.as_str().to_owned()));
        shot(&mut page, "delete-many");
        page.desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
        page.desk
            .send(ProjectPageMsg::Delete(done.id.as_str().to_owned()));
        shot(&mut page, "delete-one");
        page.desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
        let files: Vec<String> = (0..200).map(|i| format!("src/part_{i}/mod.rs")).collect();
        let shell = page.desk.store().shell();
        shell.confirm_message().set(format!(
            "确定恢复吗？\n\n受影响文件：{}\n\n当前未提交的对应修改将被覆盖或移除。",
            files.join("、")
        ));
        shell.confirm_open().set(true);
        shot(&mut page, "confirm-long");
        shell.confirm_open().set(false);
        shown.set(few);
        page.desk.send(ShellMsg::OpenSidebarContextMenu {
            kind: SidebarMenuKind::Conversation,
            target_id: loose.clone(),
            anchor: Some((190.0, 312.0)),
        });
        page.desk.send(ShellMsg::CloseSidebarContextMenu);
    }
}

#[test]
fn dependencies_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open();
    let shared = page.add("后台任务统一入口", |_| {});
    let main = page.add("统一写入入口", |_| {});
    let blocked = page.add("桌面与服务互斥", |_| {});
    let archived = page.add(
        "清理早已不用的旧写入开关以及所有仍在读取它们的设置页面",
        |_| {},
    );
    page.change(&archived.id, TaskChange::SetArchived(true));
    let task = page.add("旧调用方改用新入口", |task| {
        task.depends_on = [&main, &blocked, &shared, &archived]
            .map(|t| t.id.clone())
            .into();
        task.completion_criteria = vec!["手机端也走新入口".into(), "旧入口不再有调用".into()];
    });
    page.add("移除旧的写入代码", |new| {
        new.depends_on = vec![task.id.clone()]
    });
    let long = "让每一个仍在直接写入数据库的旧调用方都改用新的统一写入入口并补上测试";
    page.add(long, |_| {});
    page.change(&shared.id, status(ProductTaskStatus::Done));
    page.change(&main.id, status(ProductTaskStatus::InProgress));
    page.change(&blocked.id, status(ProductTaskStatus::Blocked));
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.desk
            .document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        let mut shot = |page: &mut Page, step: &str| {
            page.handle_program_messages();
            page.desk.layout();
            snapshot(
                &mut page.desk,
                &mut snapshots,
                "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                &format!("{step}-{name}"),
            );
        };
        page.desk.viewport = Size::new(1280, 800);
        page.change(&main.id, status(ProductTaskStatus::InProgress));
        page.select(&task);
        shot(&mut page, "dependencies");
        page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
        shot(&mut page, "add-dependency");
        page.desk.click(target_ids::TASK_ADD_DEPENDENCY);
        page.start(target_ids::TASK_START_CONVERSATION);
        shot(&mut page, "start-early");
        page.desk.click(target_ids::START_EARLY_CANCEL);
        page.change(&blocked.id, status(ProductTaskStatus::Cancelled));
        shot(&mut page, "cancelled-dependency");
        page.desk.viewport = Size::new(860, 700);
        shot(&mut page, "narrow-dependencies");
        page.desk.viewport = Size::new(1280, 800);
        page.change(&blocked.id, status(ProductTaskStatus::Todo));
        page.change(&blocked.id, status(ProductTaskStatus::Done));
        page.change(&main.id, status(ProductTaskStatus::Done));
        shot(&mut page, "ready");
        page.change(&blocked.id, status(ProductTaskStatus::Todo));
        page.change(&blocked.id, status(ProductTaskStatus::Blocked));
    }
}
