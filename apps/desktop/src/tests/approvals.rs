//! 代理要改动任务时的审批卡片。

use std::sync::Arc;

use lilia_contracts::{
    Actor, AssetContent, AssetUsage, DesignPrinciple, Diagram, DiagramEdge, DiagramNode,
    IdempotencyKey, ProductCommandMeta, ProductRevision, ProductTask, ProductTaskStatus,
    ProjectAsset,
};
use lilia_harness::LiliaPermissionMode;
use lilia_product::{
    AssetChange, NewAsset, NewMilestone, NewTask, ProductCommand, ProductService, TaskChange,
    TaskPatch, note_basis,
};
use mutsuki_agent_contracts::{AgentToolCall, AgentUsage};
use nana_ui::runtime::view::StorePath;
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::{InputModifiers, KeyInput, KeyState, LogicalKey, PhysicalKey, WindowId};
use serde_json::{Value, json};

use super::desk::{Desk, snapshot};
use super::support::{ScriptedAdapter, reply, text};
use crate::messages::ConversationMsg;
use crate::store::{
    ApprovalRow, ConversationStoreStoreFields, InteractionsStoreStoreFields, ShellStoreStoreFields,
    TimelineStoreStoreFields, WorkbenchStoreStoreFields,
};
use crate::target_ids;
use crate::timeline::{StepKind, TimelineRole};

struct Card {
    desk: Desk,
    adapter: Arc<ScriptedAdapter>,
    task: ProductTask,
    _dirs: [tempfile::TempDir; 2],
}

impl Card {
    fn open(tool: &'static str, input: impl Fn(&ProductTask) -> Value) -> Self {
        Self::with_calls(|task| vec![(tool, input(task))])
    }

    /// A conversation about a task whose agent makes `calls` in one answer and now waits.
    fn with_calls(calls: impl Fn(&ProductTask) -> Vec<(&'static str, Value)>) -> Self {
        Self::prepared(|_, task| calls(task))
    }

    /// The agent wants to change a design principle that it works with.
    fn principle(title: &str, scope: &str, new_scope: &str) -> Self {
        Self::prepared(|service, task| {
            let content = AssetContent::DesignPrinciple(DesignPrinciple {
                title: title.into(),
                text: "超过一秒的工作可以取消，界面不等待它。".into(),
                scope: scope.into(),
                ..DesignPrinciple::default()
            });
            let asset = add_asset(service, task, content, AssetUsage::Always);
            let input = json!({
                "principle_id": asset.id, "revision": asset.revision, "scope": new_scope
            });
            vec![("principle.update", input)]
        })
    }

    /// The agent suggests what a milestone needs.
    fn several_tasks() -> Self {
        Self::open("task.create_many", |_| {
            json!({ "tasks": [
                {
                    "title": "统一读取入口",
                    "description": "所有读取经过同一个服务，旧的直接读取全部移除。",
                    "completion_criteria": ["没有直接读取", "测试通过"],
                },
                { "title": "拒绝过期的修改", "description": "把当前内容交给代理。" },
                { "title": "补上迁移测试", "priority": "high" },
                { "title": "更新文档" },
            ] })
        })
    }

    /// The agent explains how a milestone with the task is going.
    fn milestone_note() -> Self {
        Self::prepared(|service, task| {
            let run = |key: &str, revision: Option<ProductRevision>, command: &ProductCommand| {
                let key = IdempotencyKey::new(key).unwrap();
                let mut meta = ProductCommandMeta::create(key.as_str(), key.clone()).unwrap();
                meta.actor = Some(Actor::User);
                meta.expected_revision = revision.map(Into::into);
                service.execute(&meta, command).unwrap()
            };
            let new = NewMilestone::new(task.project_id.clone(), "统一写入");
            let created = run("milestone", None, &ProductCommand::CreateMilestone(new));
            let milestone = created.milestone().unwrap();
            let into = ProductCommand::ChangeTask {
                id: task.id.clone(),
                change: TaskChange::SetMilestone(Some(milestone.id.clone())),
            };
            run("into", Some(task.revision), &into);
            let tasks = service.tasks_in_project(&task.project_id).unwrap();
            let input = json!({
                "milestone_id": milestone.id,
                "basis": note_basis(milestone, &tasks),
                "text": "写入入口已经合并，还差移除旧的调用。\n没有受阻的任务。",
            });
            vec![("task.save_milestone_note", input)]
        })
    }

    /// The agent wants to change some parts of a diagram, take some away and add some.
    fn diagram() -> Self {
        Self::prepared(|service, task| {
            let node = |id: &str, name: &str, note: &str| DiagramNode {
                id: id.into(),
                name: name.into(),
                note: note.into(),
                path: String::new(),
            };
            let edge = |from: &str, to: &str, note: &str| DiagramEdge {
                from: from.into(),
                to: to.into(),
                note: note.into(),
            };
            let content = AssetContent::Diagram(Diagram {
                title: "写入流程".into(),
                nodes: vec![
                    node("in", "写入入口", "检查版本"),
                    node("ui", "界面", ""),
                    node("old", "旧的直接写入", ""),
                    node("db", "数据库", ""),
                ],
                edges: vec![
                    edge("ui", "in", "修改任务"),
                    edge("ui", "old", ""),
                    edge("old", "db", ""),
                    edge("in", "db", ""),
                ],
                ..Diagram::default()
            });
            let asset = add_asset(service, task, content, AssetUsage::Disabled);
            let input = json!({
                "diagram_id": asset.id, "revision": asset.revision,
                "nodes": [
                    { "id": "in", "name": "写入入口", "note": "检查版本和权限" },
                    { "id": "ui", "name": "界面" },
                    { "id": "ai", "name": "代理", "note": "修改前需要批准" },
                    { "id": "auto", "name": "自动化", "path": "crates/lilia-harness" },
                    { "id": "db", "name": "数据库" }
                ],
                "edges": [
                    { "from": "ui", "to": "in", "note": "修改任务" },
                    { "from": "ai", "to": "in" },
                    { "from": "auto", "to": "in" },
                    { "from": "in", "to": "db" }
                ],
                "note": "所有修改都经过同一个入口。"
            });
            vec![("diagram.update", input)]
        })
    }

    fn prepared(
        calls: impl Fn(&ProductService, &ProductTask) -> Vec<(&'static str, Value)>,
    ) -> Self {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let adapter = ScriptedAdapter::new(vec![text("完成")]);
        let mut desk = Desk::open(dirs[0].path(), dirs[1].path(), &adapter);
        let harness = desk.app.harness_arc();
        let (conversation, task) = {
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let conversation = harness
                .create_conversation(Some(&project), "统一写入入口")
                .unwrap()
                .id;
            let mut new = NewTask::new(project, "统一写入入口");
            new.completion_criteria = vec![
                "代理修改任务前需要批准".into(),
                "移除旧的直接写入调用".into(),
            ];
            new.conversation = Some(conversation.clone());
            let mut meta =
                ProductCommandMeta::create("user", IdempotencyKey::new("user").unwrap()).unwrap();
            meta.actor = Some(Actor::User);
            let command = ProductCommand::CreateTask(new);
            let outcome = harness.product_service().execute(&meta, &command).unwrap();
            let task = outcome.task().unwrap().clone();
            harness
                .set_conversation_lilia_permission_mode(&conversation, LiliaPermissionMode::Ask)
                .unwrap();
            let calls = calls(harness.product_service(), &task)
                .into_iter()
                .enumerate();
            let calls = calls.map(|(index, (name, input))| AgentToolCall {
                call_id: format!("call-{index}"),
                name: name.into(),
                input,
            });
            let mut batch = Some(reply("", calls.collect(), AgentUsage::new(1, 1)));
            adapter.set_script(move |_| batch.take().unwrap_or_else(|| text("完成")));
            harness
                .run_conversation_prompt(&conversation, "把旧的写入调用都移除，然后收尾。")
                .unwrap();
            (conversation, task)
        };
        desk.app
            .select_conversation(
                WindowId::PRIMARY,
                desk.document.context_mut(),
                conversation.as_str(),
            )
            .unwrap();
        desk.layout();
        Self {
            desk,
            adapter,
            task,
            _dirs: dirs,
        }
    }

    fn finish() -> Self {
        Self::open("task.set_progress", finish_input)
    }

    fn rows(&self) -> Vec<ApprovalRow> {
        let approvals = self.desk.store().conversation().interactions().approvals();
        approvals.get_untracked()
    }

    fn row(&self) -> Option<ApprovalRow> {
        self.rows().into_iter().next()
    }

    fn mounted(&self, target: &str) -> bool {
        self.desk
            .app
            .window_session(WindowId::PRIMARY)
            .unwrap()
            .targets
            .mounted_node_id(self.desk.document.context().world(), target)
            .is_some()
    }

    fn press(&mut self, target: fn(&str) -> String) {
        let action_id = self.row().expect("an approval").action_id;
        self.desk.press(&target(&action_id));
        assert_eq!(self.row(), None);
    }

    fn approve_with_the_keyboard(&mut self) -> bool {
        let key = KeyInput {
            logical: LogicalKey("Enter".into()),
            physical: PhysicalKey("Enter".into()),
            state: KeyState::Pressed,
            repeat: false,
            modifiers: InputModifiers {
                control: true,
                ..InputModifiers::default()
            },
        };
        let cx = self.desk.document.context_mut();
        self.desk
            .app
            .handle_key_shortcut(WindowId::PRIMARY, cx, None, &key, false)
            .unwrap()
    }

    /// Opens the line in the conversation that tells which principles the turn worked with.
    fn show_principles(&mut self) -> String {
        let entries = self.desk.store().conversation().timeline();
        let entries = entries.timeline_entries().get_untracked();
        let mut lines = entries
            .into_iter()
            .filter(|row| row.role == TimelineRole::Step(StepKind::Principles));
        let line = lines.next().unwrap();
        assert!(lines.next().is_none());
        self.desk
            .send(ConversationMsg::TimelineToggleExpand(line.id.clone()));
        self.desk.layout();
        line.id
    }

    fn has(&self, file: &str) -> bool {
        self.workspace().join(file).exists()
    }

    fn workspace(&self) -> &std::path::Path {
        self._dirs[1].path()
    }

    /// The status of the task and how many of its criteria are checked.
    fn stored(&self) -> (ProductTaskStatus, usize) {
        let harness = self.desk.app.harness_arc();
        let service = harness.read().unwrap().product_service().clone();
        let task = service.task(&self.task.id).unwrap();
        let checked = task.completion_criteria.iter();
        let checked = checked.filter(|c| c.checked_at.is_some()).count();
        (task.status, checked)
    }
}

fn add_asset(
    service: &ProductService,
    task: &ProductTask,
    content: AssetContent,
    usage: AssetUsage,
) -> ProjectAsset {
    let command = ProductCommand::CreateAsset(NewAsset {
        project_id: task.project_id.clone(),
        content,
        usage,
    });
    let mut meta =
        ProductCommandMeta::create("asset", IdempotencyKey::new("asset").unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    let outcome = service.execute(&meta, &command).unwrap();
    outcome.asset().unwrap().clone()
}

fn finish_input(task: &ProductTask) -> Value {
    let ids: Vec<_> = task.completion_criteria.iter().map(|c| &c.id).collect();
    json!({ "task_id": task.id, "revision": task.revision, "check": ids, "status": "done" })
}

fn write(path: &str) -> (&'static str, Value) {
    let input = json!({ "path": path, "content": "x" });
    ("workspace.write_file", input)
}

#[test]
fn approving_everything_leaves_finishing_a_task_to_its_own_card() {
    let in_words = |task: &ProductTask| {
        vec![
            write("a.txt"),
            write("b.txt"),
            ("task.set_progress", finish_input(task)),
        ]
    };
    // The task is finished as the edit before leaves it, which cannot be put into words yet.
    let raw = |task: &ProductTask| {
        let edit = json!({
            "task_id": task.id, "revision": task.revision, "action": "edit", "title": "改名"
        });
        let mut finish = finish_input(task);
        finish["revision"] = json!(task.revision.next());
        vec![
            write("a.txt"),
            ("task.update", edit),
            ("task.set_progress", finish),
        ]
    };
    for (mut card, has_words) in [
        (Card::with_calls(in_words), true),
        (Card::with_calls(raw), false),
    ] {
        assert_eq!(card.rows()[2].task.is_some(), has_words);
        card.desk.press(target_ids::APPROVAL_APPROVE_ALL);
        let left = card.rows();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].tool, "task.set_progress");
        assert_eq!(card.stored(), (ProductTaskStatus::Todo, 0));

        card.press(target_ids::approval_deny_target_id);
        assert!(card.has("a.txt"));
        assert_eq!(card.stored(), (ProductTaskStatus::Todo, 0));
    }

    let mut card =
        Card::with_calls(|task| vec![write("a.txt"), ("task.set_progress", finish_input(task))]);
    assert!(!card.mounted(target_ids::APPROVAL_APPROVE_ALL));
    card.desk.send(ConversationMsg::ApproveAllPending);
    assert_eq!(card.rows().len(), 1);
    card.press(target_ids::approval_approve_target_id);
    assert!(card.has("a.txt"));
    assert_eq!(card.stored(), (ProductTaskStatus::Done, 2));
}

#[test]
fn the_approve_shortcut_leaves_finishing_a_task_to_its_card() {
    let mut card = Card::with_calls(|task| {
        vec![
            ("task.set_progress", finish_input(task)),
            write("a.txt"),
            write("b.txt"),
        ]
    });
    for waiting in [2, 1, 1] {
        assert!(card.approve_with_the_keyboard());
        assert_eq!(card.rows().len(), waiting);
        assert_eq!(card.rows()[0].tool, "task.set_progress");
    }
    assert_eq!(card.stored(), (ProductTaskStatus::Todo, 0));

    card.press(target_ids::approval_deny_target_id);
    assert!(card.has("a.txt") && card.has("b.txt"));
    assert_eq!(card.stored(), (ProductTaskStatus::Todo, 0));
}

#[test]
fn a_card_whose_task_changed_can_only_be_dismissed() {
    let mut card = Card::finish();
    let before = card.row().unwrap();
    let shell = card.desk.store().shell();
    let conversation = shell.active_conversation_id().get_untracked();
    {
        let harness = card.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let mut meta =
            ProductCommandMeta::create("edit", IdempotencyKey::new("edit").unwrap()).unwrap();
        meta.actor = Some(Actor::User);
        meta.expected_revision = Some(card.task.revision.into());
        let change = TaskChange::Edit(TaskPatch {
            title: Some("改名".into()),
            ..TaskPatch::default()
        });
        let id = card.task.id.clone();
        let command = ProductCommand::ChangeTask { id, change };
        harness.product_service().execute(&meta, &command).unwrap();
    }
    let cx = card.desk.document.context_mut();
    card.desk
        .app
        .select_conversation(WindowId::PRIMARY, cx, &conversation)
        .unwrap();
    card.desk.layout();

    // A press on the card as it was before does not count for the new one.
    card.desk.send(ConversationMsg::AnswerTaskApproval {
        session_id: before.session_id.clone(),
        turn_id: before.turn_id.clone(),
        action_id: before.action_id.clone(),
        version: before.version,
        approved: true,
        shown: before.shown_digest(),
    });
    let row = card.row().unwrap();
    assert!(row.task.unwrap().shown.outdated.is_some());
    for target in [
        target_ids::approval_approve_target_id,
        target_ids::approval_criteria_only_target_id,
    ] {
        assert!(!card.mounted(&target(&row.action_id)));
    }

    card.press(target_ids::approval_deny_target_id);
    assert_eq!(card.stored(), (ProductTaskStatus::Todo, 0));
    let requests = card.adapter.requests();
    let heard = serde_json::to_string(&requests.last().unwrap().request.messages).unwrap();
    assert!(heard.contains("the task was changed since you read it"));
}

#[test]
fn each_button_does_what_it_says_about_finishing_a_task() {
    for (target, expected) in [
        (
            target_ids::approval_approve_target_id as fn(&str) -> String,
            (ProductTaskStatus::Done, 2),
        ),
        (
            target_ids::approval_criteria_only_target_id,
            (ProductTaskStatus::Todo, 2),
        ),
        (
            target_ids::approval_deny_target_id,
            (ProductTaskStatus::Todo, 0),
        ),
    ] {
        let mut card = Card::finish();
        card.press(target);
        assert_eq!(card.stored(), expected);
        assert_eq!(card.adapter.requests().len(), 2, "the turn goes on");
    }
}

#[test]
fn a_card_offers_only_what_its_call_allows() {
    let offered = |card: &Card| {
        let action_id = card.row().unwrap().action_id;
        [
            target_ids::approval_criteria_only_target_id(&action_id),
            target_ids::approval_allow_session_target_id(&action_id),
            target_ids::approval_allow_durable_target_id(&action_id),
        ]
        .map(|target| card.mounted(&target))
    };
    assert_eq!(offered(&Card::finish()), [true, false, false]);
    let create = Card::open("task.create", |_| json!({ "title": "新任务" }));
    assert_eq!(offered(&create), [false, false, false]);
    let write = Card::open(
        "workspace.write_file",
        |_| json!({ "path": "a.txt", "content": "x" }),
    );
    assert_eq!(offered(&write), [false, true, true]);
    let run = |args: &'static [&'static str]| {
        Card::open(
            "terminal.exec",
            move |_| json!({ "program": "git", "args": args }),
        )
    };
    let push = run(&["push", "origin", "x"]);
    assert_eq!(offered(&push), [false, true, true]);
    // A rule for pushing would not cover it.
    let force = run(&["push", "--force", "origin", "x"]);
    assert_eq!(offered(&force), [false, true, false]);
}

#[test]
fn a_press_on_a_card_that_is_gone_makes_no_rule() {
    let mut card = Card::open("terminal.exec", |_| json!({ "program": "ls", "args": [] }));
    let row = card.row().unwrap();
    card.press(target_ids::approval_deny_target_id);
    let late = ConversationMsg::AllowToolDurablyAndApprove {
        session_id: row.session_id,
        turn_id: row.turn_id,
        action_id: row.action_id,
        version: row.version,
        tool: row.tool,
        pattern: None,
    };
    card.desk.try_send(late).expect_err("the card is gone");
    let harness = card.desk.app.harness_arc();
    assert!(harness.read().unwrap().list_permission_rules().is_empty());
}

/// Set `LILIA_APPROVAL_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_card_fits_wide_and_narrow_windows_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let long = "把界面和代理对任务的修改收到同一个入口，过期的修改要拒绝并把当前内容交给代理。";
    let edit = Card::open("task.update", |task| {
        json!({
            "task_id": task.id, "revision": task.revision,
            "action": "edit", "title": long.repeat(2), "description": long.repeat(12),
        })
    });
    let mut principle = Card::principle("后台工作可以取消", "超过一秒的操作", &long.repeat(2));
    principle.show_principles();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let cards = [
        ("finish", Card::finish()),
        ("edit", edit),
        ("principle", principle),
        ("tasks", Card::several_tasks()),
        ("note", Card::milestone_note()),
        ("diagram", Card::diagram()),
    ];
    for (name, mut card) in cards {
        assert!(card.row().unwrap().task.is_some());
        for (theme_name, theme) in [
            ("dark", ThemeAppearance::Dark),
            ("light", ThemeAppearance::Light),
        ] {
            card.desk
                .document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(theme))
                .unwrap();
            for width in [1280, 720, 560] {
                card.desk.viewport = Size { width, height: 800 };
                card.desk.layout();
                snapshot(
                    &mut card.desk,
                    &mut snapshots,
                    "LILIA_APPROVAL_SNAPSHOT_DIR",
                    &format!("{name}-{theme_name}-{width}"),
                );
            }
        }
    }
}

#[test]
fn a_conversation_shows_its_principles_and_the_user_decides_about_a_change() {
    let mut card = Card::principle("可以取消", "超过一秒", "访问网络");
    let line = card.show_principles();
    let timeline = card.desk.store().conversation().timeline();
    let entries = timeline.timeline_entries().get_untracked();
    let row = entries.into_iter().find(|row| row.id == line).unwrap();
    assert_eq!(row.title, "使用了 1 条设计原则");
    assert!(row.body_visible());
    let used = &row.used_principles[0];
    assert_eq!((used.title.as_str(), used.version), ("可以取消", 1));

    let project = card.task.project_id.clone();
    card.press(target_ids::approval_approve_target_id);
    let harness = card.desk.app.harness_arc();
    let harness = harness.read().unwrap();
    let assets = harness
        .product_service()
        .assets_in_project(&project)
        .unwrap();
    let now = assets[0].current.content.as_principle().unwrap();
    assert_eq!(
        (assets[0].current.number, now.scope.as_str()),
        (2, "访问网络")
    );
}

#[test]
fn a_card_whose_principle_was_deleted_can_only_be_dismissed() {
    let mut card = Card::principle("可以取消", "超过一秒", "访问网络");
    let shell = card.desk.store().shell();
    let conversation = shell.active_conversation_id().get_untracked();
    {
        let harness = card.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let service = harness.product_service();
        let assets = service.assets_in_project(&card.task.project_id).unwrap();
        let mut meta =
            ProductCommandMeta::create("delete", IdempotencyKey::new("delete").unwrap()).unwrap();
        meta.actor = Some(Actor::User);
        meta.expected_revision = Some(assets[0].revision.into());
        let id = assets[0].id.clone();
        let change = AssetChange::Delete;
        let command = ProductCommand::ChangeAsset { id, change };
        service.execute(&meta, &command).unwrap();
    }
    let cx = card.desk.document.context_mut();
    card.desk
        .app
        .select_conversation(WindowId::PRIMARY, cx, &conversation)
        .unwrap();
    card.desk.layout();

    let row = card.row().unwrap();
    assert!(row.task.unwrap().shown.changes.is_empty());
    assert!(!card.mounted(&target_ids::approval_approve_target_id(&row.action_id)));
    card.press(target_ids::approval_deny_target_id);
}

#[test]
fn several_tasks_and_a_note_are_each_decided_with_one_press() {
    let mut card = Card::several_tasks();
    let project = card.task.project_id.clone();
    card.press(target_ids::approval_approve_target_id);
    let service = |card: &Card| {
        let harness = card.desk.app.harness_arc();
        let harness = harness.read().unwrap();
        Arc::clone(harness.product_service())
    };
    let tasks = service(&card).tasks_in_project(&project).unwrap();
    let titles: Vec<&str> = tasks[1..].iter().map(|task| &*task.title).collect();
    assert_eq!(
        titles,
        ["统一读取入口", "拒绝过期的修改", "补上迁移测试", "更新文档"]
    );

    let mut card = Card::milestone_note();
    let project = card.task.project_id.clone();
    for lasting in [
        target_ids::approval_allow_session_target_id,
        target_ids::approval_allow_durable_target_id,
    ] {
        let action = card.row().unwrap().action_id;
        assert!(!card.mounted(&lasting(&action)));
    }
    card.press(target_ids::approval_approve_target_id);
    let notes = service(&card).milestone_notes(&project).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].conversation_id.as_str(), card.desk.active());
}
