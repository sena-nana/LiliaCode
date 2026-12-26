use lilia_contracts::{
    AgentStep, ConfirmStep, LocalDate, ProductWorkflowRun, ProductWorkflowRunStatus,
    WorkflowAction, WorkflowDefinition, WorkflowId, WorkflowRunId, WorkflowStep,
};
use lilia_harness::{ConversationUsage, ProjectUsage, SaveAutomationInput, UsageRange};
use lilia_product::workflow::{self, WorkflowClock};
use lilia_product::{AttentionReason, NewMilestone, readiness};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use nana_ui::runtime::{SegmentedOption, SegmentedOptionChosen};
use serde_json::json;

use super::super::support::tool_call;
use super::*;
use crate::app::tray::TrayEvent;
use crate::store::{Answer, ConversationRow, SessionStoreStoreFields, SubagentApprovalRow, today};

impl Page {
    fn attention(&self) -> Vec<(String, AttentionReason)> {
        let overview = self.desk.store().project_page().overview().get_untracked();
        let found = overview.unwrap().found.unwrap();
        let items = found.attention.into_iter();
        items.map(|item| (item.title, item.reason)).collect()
    }

    fn converse(&mut self, title: &str) -> String {
        let id = self.with_harness(|harness| {
            let conversation = harness.create_conversation(Some(&self.project), title);
            conversation.unwrap().id
        });
        self.run(id.as_str());
        id.as_str().to_owned()
    }

    /// Runs the conversation as another window would, and tells this one.
    fn run(&mut self, conversation: &str) {
        self.with_harness(|harness| {
            let id = ConversationId::new(conversation).unwrap();
            let _ = harness.run_conversation_prompt(&id, "继续");
        });
        self.sync_conversations();
    }

    pub(super) fn sync_conversations(&mut self) {
        let rows = self.with_harness(|harness| {
            let all = harness.list_conversations().unwrap();
            let states = harness.run_states();
            all.iter()
                .map(|one| ConversationRow::from_conversation(one, states))
                .collect::<Vec<_>>()
        });
        self.desk.store().shell().conversations().set(rows);
        self.desk.send(ShellMsg::RunStatesChanged);
        self.handle_program_messages();
    }

    fn tray(&mut self, event: TrayEvent) {
        let cx = self.desk.document.context_mut();
        let app = &mut self.desk.app;
        app.handle_tray_event(WindowId::PRIMARY, cx, event).unwrap();
    }

    fn overview_tab(&mut self) {
        self.desk
            .emit::<SegmentedOption, _>(target_ids::OVERVIEW_TAB, SegmentedOptionChosen);
        self.handle_program_messages();
    }

    fn show_usage(&mut self, usage: ProjectUsage) {
        let range = self.desk.store().project_page().usage_range();
        let answer = Answer {
            of: (self.project.as_str().to_owned(), range.get_untracked()),
            found: Some(usage),
        };
        self.desk.send(ProjectPageMsg::UsageRead(Box::new(answer)));
    }

    fn overdue_milestone(&mut self, title: &str) -> lilia_contracts::ProductMilestone {
        let store = self.desk.store();
        let now = untrack(|| today(store));
        let days = LocalDate::from_unix_days(0).unwrap().days_until(now);
        let due = LocalDate::from_unix_days(days - 4).unwrap();
        self.add_milestone(title, |new: &mut NewMilestone| new.due_date = Some(due))
    }
}

pub(in crate::tests) fn refused() -> super::super::support::Reply {
    Err(ProtocolError {
        code: "agent.adapter.timeout".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "the service\ndid not answer".into(),
        retry_after_ms: None,
    })
}

fn of_conversation(id: &str) -> String {
    target_ids::overview_attention_target_id("conversation", id)
}

fn of_task(task: &ProductTask) -> String {
    target_ids::overview_attention_target_id("task", task.id.as_str())
}

fn used(id: &str, tokens: u64, cost_usd: Option<f64>, incomplete: bool) -> ConversationUsage {
    ConversationUsage {
        conversation_id: ConversationId::new(id).unwrap(),
        title: format!("会话 {id}"),
        tokens,
        cost_usd,
        incomplete,
    }
}

#[test]
fn a_project_opens_on_the_overview_first_and_then_on_the_tab_used_last() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    assert_eq!(page.tab(), ProjectPageView::Overview);
    assert!(!page.is_shown(target_ids::TASKS_NEW));
    let first = page.project.clone();
    page.desk
        .emit::<SegmentedOption, _>(target_ids::MILESTONES_TAB, SegmentedOptionChosen);
    page.handle_program_messages();

    page.project = page.with_harness(|harness| harness.create_project("另一个", None).unwrap().id);
    page.show();
    assert_eq!(page.tab(), ProjectPageView::Overview);
    page.project = first;
    page.show();
    assert_eq!(page.tab(), ProjectPageView::Milestones);
}

#[test]
fn every_row_opens_what_it_is_about() {
    let adapter = ScriptedAdapter::with_script(|_| {
        tool_call(
            "call",
            "workspace.write_file",
            json!({ "path": "a.txt", "content": "x" }),
        )
    });
    let mut page = Page::open_first(&adapter);
    let conversation = page.converse("改文件");
    let blocked = page.add("受阻的", |_| {});
    page.change(&blocked.id, status(ProductTaskStatus::Blocked));
    let milestone = page.overdue_milestone("统一写入");
    page.handle_program_messages();

    let kinds: Vec<_> = page
        .attention()
        .into_iter()
        .map(|(title, _)| title)
        .collect();
    assert_eq!(kinds, ["改文件", "受阻的", "统一写入"]);
    let reason = page.attention().remove(0).1;
    assert!(
        matches!(reason, AttentionReason::Approval { .. }),
        "{reason:?}"
    );
    page.click(&of_task(&blocked));
    assert_eq!(page.tab(), ProjectPageView::Tasks);
    assert!(page.is_shown(target_ids::TASK_DETAIL));

    page.overview_tab();
    page.click(&target_ids::overview_attention_target_id(
        "milestone",
        milestone.id.as_str(),
    ));
    let store = page.desk.store();
    assert_eq!(page.tab(), ProjectPageView::Milestones);
    let selected = store.project_page().selected_milestone().get_untracked();
    assert_eq!(selected, milestone.id.as_str());

    page.overview_tab();
    page.click(&of_conversation(&conversation));
    let shell = store.shell();
    assert_eq!(shell.active_conversation_id().get_untracked(), conversation);
    assert_eq!(
        shell.active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );
}

#[test]
fn a_count_opens_the_tasks_at_its_status() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    for index in 0..40 {
        page.add(&format!("待办 {index}"), |_| {});
    }
    let done: Vec<_> = (0..40)
        .map(|index| page.add(&format!("做完 {index}"), |_| {}))
        .collect();
    for task in &done {
        page.change(&task.id, status(ProductTaskStatus::Done));
    }
    page.handle_program_messages();
    let store = page.desk.store().project_page();
    store.search().set(String::from("待办"));
    let count = target_ids::overview_count_target_id(ProductTaskStatus::Done);
    assert!(page.name(&count).contains("40"));

    page.click(&count);

    assert_eq!(page.tab(), ProjectPageView::Tasks);
    let first = target_ids::task_row_target_id(done[0].id.as_str());
    assert!(page.is_in_view(&first));
}

#[test]
fn a_failure_leaves_the_overview_once_it_was_seen() {
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let mut page = Page::open_first(&adapter);
    let conversation = page.converse("桌面与服务互斥");
    let row = of_conversation(&conversation);
    let shown = page.name(&row);
    assert!(shown.contains("模型请求失败"), "{shown}");
    assert!(!shown.contains("did not answer"), "{shown}");

    page.click(&row);
    page.show();
    page.handle_program_messages();
    assert!(!page.is_shown(&row));

    // It fails again while the user looks at the overview.
    page.run(&conversation);
    assert!(page.is_shown(&row));

    // It fails on screen: first while the user is elsewhere, then in front of them.
    page.click(&row);
    page.desk.app.note_window_focus(WindowId::PRIMARY, false);
    page.run(&conversation);
    page.show();
    page.handle_program_messages();
    assert!(page.is_shown(&row));
    page.desk.app.note_window_focus(WindowId::PRIMARY, true);
    page.tray(TrayEvent::HideWindow);
    page.click(&row);
    page.show();
    page.handle_program_messages();
    assert!(page.is_shown(&row));
    page.tray(TrayEvent::ShowWindow);
    page.click(&row);
    page.desk.send(ProjectPageMsg::WindowFocused);
    page.show();
    page.handle_program_messages();
    assert!(!page.is_shown(&row));
}

#[test]
fn a_run_cut_off_before_its_turn_leaves_the_overview_once_it_was_seen() {
    let page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    let run = page.with_harness(|harness| {
        let conversation = harness.create_conversation(Some(&page.project), "每日整理");
        let conversation = conversation.unwrap().id;
        let input = SaveAutomationInput {
            id: Some("daily".into()),
            name: "每日整理".into(),
            prompt: "整理".into(),
            interval_secs: 86_400,
            project_id: Some(page.project.as_str().into()),
            enabled: true,
            ..Default::default()
        };
        harness.save_automation(input).unwrap();
        record_start(harness, "daily", conversation)
    });

    let mut page = page.restart();
    page.show_tab(ProjectPageView::Overview);

    let row = target_ids::overview_attention_target_id("run", run.as_str());
    assert!(page.is_shown(&row));
    page.click(&row);
    page.show();
    page.handle_program_messages();
    assert!(!page.is_shown(&row));
}

/// Leaves the automation as if it was about to send its prompt.
fn record_start(
    harness: &LiliaHarnessRuntime,
    automation: &str,
    conversation: ConversationId,
) -> WorkflowRunId {
    let id = WorkflowRunId::new("run-cut-off").unwrap();
    let run = ProductWorkflowRun {
        id: id.clone(),
        workflow_id: WorkflowId::new(automation).unwrap(),
        workflow_version: 1,
        name: "每日整理".into(),
        status: ProductWorkflowRunStatus::Running,
        project_id: None,
        task_id: None,
        permission_mode: None,
        cost_limit_cents: None,
        agents: Default::default(),
        step_agents: Default::default(),
        chain_depth: 0,
        steps: Vec::new(),
    };
    let agent = WorkflowStep {
        id: "agent".into(),
        name: String::new(),
        action: WorkflowAction::Agent(AgentStep::default()),
    };
    let definition = WorkflowDefinition { steps: vec![agent] };
    let clock = WorkflowClock {
        now: 1,
        next_minute_of_day: &|_, _| None,
    };
    let begun = harness.product_store().transact(|tx| {
        let run = workflow::start_run(tx, &clock, run, &definition, Some(conversation))?;
        workflow::begin_step(tx, &clock, (&run.id, &run.steps[0]), None)
    });
    assert!(begun.unwrap().is_some());
    id
}

#[test]
fn a_failure_is_not_seen_while_another_conversation_loads() {
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let mut page = Page::open_first(&adapter);
    let shown = page.converse("还在屏幕上");
    let wanted = page.converse("正在载入");
    page.click(&of_conversation(&shown));
    page.show();
    page.run(&shown);
    assert!(page.is_shown(&of_conversation(&shown)));

    // Between the click and what the background loaded, the conversation before is still active.
    let store = page.desk.store();
    store.shell().active_tab().set(WorkbenchTab::Conversation);
    page.desk.app.begin_conversation_selection(store);
    page.desk.send(ProjectPageMsg::WindowFocused);
    page.show();
    page.handle_program_messages();
    assert!(page.is_shown(&of_conversation(&shown)));

    page.click(&of_conversation(&wanted));
    page.show();
    page.handle_program_messages();
    assert!(!page.is_shown(&of_conversation(&wanted)));
    assert!(page.is_shown(&of_conversation(&shown)));
}

#[test]
fn a_row_of_something_deleted_says_so_and_stays() {
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let mut page = Page::open_first(&adapter);
    let conversation = page.converse("已删除");
    let task = page.add("受阻的", |_| {});
    page.change(&task.id, status(ProductTaskStatus::Blocked));
    let milestone = page.overdue_milestone("统一写入");
    page.handle_program_messages();
    page.with_harness(|harness| {
        let id = ConversationId::new(&conversation).unwrap();
        harness.delete_conversation(&id).unwrap();
    });
    // The page knows already, the overview does not yet.
    let store = page.desk.store().project_page();
    store.tasks().set(Vec::new());
    store.milestones().set(Vec::new());

    let milestone = target_ids::overview_attention_target_id("milestone", milestone.id.as_str());
    for (row, said) in [
        (of_task(&task), "任务已不存在"),
        (milestone, "里程碑已不存在"),
        (of_conversation(&conversation), "会话已不存在"),
    ] {
        page.click(&row);
        assert_eq!(page.toast(), said);
        let tab = page.desk.store().shell().active_tab().get_untracked();
        assert_eq!(tab, WorkbenchTab::Tasks);
        assert_eq!(page.tab(), ProjectPageView::Overview);
    }
}

#[test]
fn the_range_menu_keeps_the_focus() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    page.converse("聊天");
    let range = page.desk.store().project_page().usage_range();
    let before = range.get_untracked();
    page.desk.layout();
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let world = page.desk.document.context().world();
    let menu = target_ids::OVERVIEW_USAGE_RANGE;
    let node = session.targets.mounted_node_id(world, menu).unwrap();
    let document = session.document;
    let cx = page.desk.document.context_mut();
    cx.focus_node(document, node).unwrap();
    for key in ["Enter", "ArrowDown", "Enter"] {
        page.route(key, false);
        page.desk.layout();
    }
    assert_ne!(range.get_untracked(), before);
    assert!(page.is_focused(target_ids::OVERVIEW_USAGE_RANGE));
}

#[test]
fn news_do_not_move_the_overview_or_the_focus() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    let tasks: Vec<_> = (0..40)
        .map(|index| page.add(&format!("任务 {index}"), |_| {}))
        .collect();
    for task in &tasks[..39] {
        page.change(&task.id, status(ProductTaskStatus::Blocked));
    }
    page.handle_program_messages();
    let last = of_task(&tasks[0]);
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let world = page.desk.document.context().world();
    let node = session.targets.mounted_node_id(world, &last).unwrap();
    let document = session.document;
    let cx = page.desk.document.context_mut();
    cx.focus_node(document, node).unwrap();
    assert!(page.is_in_view(&last));
    assert!(!page.is_in_view(&of_task(&tasks[38])));

    page.agent(&tasks[39].id, status(ProductTaskStatus::Blocked));
    page.handle_program_messages();
    assert!(page.is_shown(&of_task(&tasks[39])));

    assert!(page.is_focused(&last));
    assert!(!page.is_in_view(&of_task(&tasks[39])));
}

#[test]
fn an_approval_of_a_subagent_is_listed_until_it_is_answered() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    let conversation = page.converse("分头检查");
    assert!(page.attention().is_empty());
    let approvals = page.desk.store().conversation().session();
    approvals.subagent_approvals().set(vec![
        SubagentApprovalRow {
            id: 1,
            conversation_id: conversation.clone(),
            tool: "shell.exec".into(),
            detail: format!("cargo test\u{202e}\n--all {}", "x".repeat(200)),
        },
        SubagentApprovalRow {
            id: 2,
            conversation_id: "elsewhere".into(),
            tool: "shell.exec".into(),
            detail: "ls".into(),
        },
    ]);
    page.handle_program_messages();
    let shown = page.name(&of_conversation(&conversation));
    assert!(shown.contains("cargo test --all"), "{shown}");
    assert!(shown.contains("x…"), "{shown}");
    assert_eq!(page.attention().len(), 1);

    approvals.subagent_approvals().set(Vec::new());
    page.handle_program_messages();
    assert!(!page.is_shown(&of_conversation(&conversation)));
}

#[test]
fn usage_that_is_missing_is_marked() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    let conversation = page.converse("聊天");
    let row = target_ids::overview_usage_target_id;
    assert!(page.is_shown(&row(&conversation)));
    page.show_usage(ProjectUsage {
        conversations: vec![
            used("full", 1_840_000, Some(12.4), false),
            used("unpriced", 82_000, None, false),
            used("partly", 5_000, Some(0.5), true),
            used("unknown", 0, None, true),
        ],
        tokens: 1_927_000,
        cost_usd: Some(12.9),
        unpriced: 1,
        incomplete: 2,
    });
    let shown = ["full", "unpriced", "partly", "unknown"].map(|id| page.name(&row(id)));
    assert_eq!(
        shown,
        [
            "会话 full，词元 1.8M，费用 $12.40",
            "会话 unpriced，词元 82k，费用 没有价格",
            "会话 partly，词元 至少 5k，费用 至少 $0.50",
            "会话 unknown，词元 没有记录，费用 没有记录",
        ]
    );

    page.desk
        .send(ProjectPageMsg::SetUsageRange(UsageRange::Today));
    page.handle_program_messages();
    assert!(page.is_shown(&row(&conversation)) && !page.is_shown(&row("full")));
}

#[test]
fn a_tag_far_down_the_filter_can_be_found_and_chosen() {
    let mut page = Page::open();
    let tasks: Vec<_> = (0..60)
        .map(|index| {
            page.add(&format!("任务 {index}"), |task| {
                task.tags = vec![format!("标签 {index:02}")]
            })
        })
        .collect();
    let shown = |page: &Page, task: &ProductTask| {
        page.is_shown(&target_ids::task_row_target_id(task.id.as_str()))
    };
    page.click(target_ids::TASKS_TAG_FILTER);
    page.type_text("59");
    page.press("Enter");
    assert!(shown(&page, &tasks[59]) && !shown(&page, &tasks[0]));

    page.click(target_ids::TASKS_TAG_FILTER);
    let chosen = target_ids::tasks_tag_filter_choice_target_id("标签 59");
    assert!(page.is_in_view(&chosen));
    page.click(&target_ids::tasks_tag_filter_choice_target_id(""));
    assert!(shown(&page, &tasks[0]));
}

#[test]
fn overview_snapshots() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shoot = |page: &mut Page, what: &str| {
        for (name, theme) in [
            ("dark", ThemeAppearance::Dark),
            ("light", ThemeAppearance::Light),
        ] {
            let cx = page.desk.document.context_mut();
            cx.set_theme_tokens(builtin_theme_arc(theme)).unwrap();
            for width in [1280, 860, 700] {
                page.desk.viewport = Size::new(width, 800);
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("overview-{what}-{width}-{name}"),
                );
            }
        }
    };
    let adapter = ScriptedAdapter::with_script(|_| {
        tool_call(
            "call",
            "terminal.exec",
            json!({ "program": "cargo", "args": ["test"] }),
        )
    });
    let mut page = Page::open_first(&adapter);
    page.add("一", |_| {});
    page.add("二", |_| {});
    page.handle_program_messages();
    shoot(&mut page, "quiet");

    let waiting = page.converse("桌面与服务互斥");
    adapter.set_script(|_| refused());
    let failed = page.converse("统一写入入口");
    let milestone = page.overdue_milestone("统一写入");
    page.milestone_command(
        Actor::User,
        ProductCommand::ChangeMilestone {
            id: milestone.id.clone(),
            change: lilia_product::MilestoneChange::SetStatus {
                status: lilia_contracts::ProductMilestoneStatus::Active,
                despite_unfinished: false,
            },
        },
    );
    page.add_milestone("还没有任务的", |_| {});
    let blocked = page.add_to("桌面与服务互斥", &milestone);
    page.change(
        &blocked.id,
        TaskChange::SetStatus {
            status: ProductTaskStatus::Blocked,
            blocked_reason: Some("等上游修复锁文件问题".into()),
        },
    );
    let later = page.add("旧调用方改用新入口", |task| {
        task.depends_on = vec![blocked.id.clone()];
    });
    assert!(!readiness(&page.task(&later.id), &[page.task(&blocked.id)]).can_start);
    let done = page.add_to("整理接口", &milestone);
    page.change(&done.id, status(ProductTaskStatus::Done));
    page.handle_program_messages();
    let named = |title: &str, used: ConversationUsage| ConversationUsage {
        title: title.into(),
        ..used
    };
    page.show_usage(ProjectUsage {
        conversations: vec![
            named("统一写入入口", used(&failed, 1_840_000, Some(12.4), false)),
            named("桌面与服务互斥", used(&waiting, 960_000, Some(6.85), false)),
            named("解释时间线折叠逻辑", used("c", 82_000, None, false)),
        ],
        tokens: 2_882_000,
        cost_usd: Some(19.25),
        unpriced: 1,
        incomplete: 0,
    });
    let shown = page.name(&of_conversation(&waiting));
    assert!(shown.contains("会话等你批准：运行 cargo test"), "{shown}");
    shoot(&mut page, "some");
    page.click(target_ids::OVERVIEW_USAGE_RANGE);
    shoot(&mut page, "range");
    page.click(target_ids::OVERVIEW_USAGE_RANGE);

    for index in 0..40 {
        let task = page.add(
            &format!("第 {index} 件很长很长的事情，要把标题写到放不下为止，看看会不会挤掉时间"),
            |_| {},
        );
        page.change(&task.id, status(ProductTaskStatus::Blocked));
    }
    page.handle_program_messages();
    shoot(&mut page, "many");
    let conversations: Vec<_> = (0..60)
        .map(|index| {
            let cost = (index % 5 != 0).then_some(1234.5);
            let used = used(&format!("many-{index}"), 123_456_789, cost, index % 7 == 0);
            named(
                "一个标题很长的会话，用来看看放不下的时候怎么显示，数字应该还在",
                used,
            )
        })
        .collect();
    page.show_usage(ProjectUsage {
        tokens: 7_407_000_000,
        cost_usd: Some(59_256.0),
        unpriced: 12,
        incomplete: 9,
        conversations,
    });
    let last = target_ids::overview_usage_target_id("many-59");
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let world = page.desk.document.context().world();
    let node = session.targets.mounted_node_id(world, &last).unwrap();
    let document = session.document;
    page.desk
        .document
        .context_mut()
        .focus_node(document, node)
        .unwrap();
    shoot(&mut page, "many-usage");
}

#[test]
fn a_run_that_waits_for_the_user_is_the_way_to_its_conversations() {
    let mut page = Page::open_first(&ScriptedAdapter::new(vec![text("完成")]));
    let agent = WorkflowAction::Agent(AgentStep {
        prompt: "检查".into(),
        ..AgentStep::default()
    });
    let confirm = WorkflowAction::Confirm(ConfirmStep {
        question: "可以吗？".into(),
        send_back_to: None,
    });
    let steps = [("one", agent), ("two", confirm)].map(|(id, action)| WorkflowStep {
        id: id.into(),
        name: "检查".into(),
        action,
    });
    page.with_harness(|harness| {
        let automation = harness.save_automation(SaveAutomationInput {
            name: "每晚".into(),
            steps: steps.into(),
            interval_secs: 86_400,
            project_id: Some(page.project.as_str().into()),
            enabled: true,
            ..Default::default()
        });
        harness.run_automation_now(&automation.unwrap().id).unwrap();
    });
    let run = page.with_harness(|harness| {
        let runs = harness.product_store().list_workflow_runs(None).unwrap();
        runs[0].clone()
    });
    let project = crate::store::ProjectRow {
        id: page.project.as_str().to_owned(),
        name: "LiliaCode".into(),
        workspace_path: String::new(),
    };
    page.desk.store().shell().projects().set(vec![project]);
    page.sync_conversations();
    page.desk.send(ProjectPageMsg::RunsChanged);
    page.handle_program_messages();

    let confirmation = AttentionReason::Confirmation("可以吗？".into());
    assert_eq!(page.attention(), [("每晚".to_owned(), confirmation)]);
    let conversation = run.steps[0].conversation_id.clone().unwrap();
    let in_sidebar = target_ids::conversation_target_id(conversation.as_str());
    assert!(!page.is_shown(&in_sidebar));
    let search = page.desk.store().shell().sidebar_search();
    page.desk.send(ShellMsg::ToggleSidebarSearch);
    search.set("检查".into());
    page.desk.send(ShellMsg::SidebarSearchTyped);
    page.desk.layout();
    assert!(page.is_shown(&in_sidebar));
    search.set(String::new());
    page.click(&target_ids::overview_attention_target_id(
        "run",
        run.id.as_str(),
    ));
    page.click(&target_ids::run_conversation_target_id(
        run.id.as_str(),
        "one",
    ));
    let active = page.desk.store().shell().active_conversation_id();
    assert_eq!(active.get_untracked(), conversation.as_str());
}
