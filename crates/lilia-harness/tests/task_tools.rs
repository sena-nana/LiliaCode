//! An agent works with the tasks of its project under the same approvals as everywhere else.

mod support;

use std::sync::Arc;

use lilia_contracts::{
    Actor, AssetContent, AssetKind, AssetUsage, ConversationId, DesignPrinciple, ExpectedRevision,
    IdempotencyKey, ProductCommandMeta, ProductTask, ProductTaskStatus, ProjectAsset,
    TimelineDisplayPayload,
};
use lilia_harness::{
    AgentRunResult, AgentRunStatus, ApprovalAnswer, ApprovalDescription, ContextCompactionOptions,
    HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode,
    LiliaProviderConfig, Outdated, PendingApproval, PermissionDecisionKind, PermissionRule,
    PermissionRuleAction, RemoteCommandHandler, SaveAutomationInput,
};
use lilia_product::{
    AssetChange, AssetPatch, CommandOutcome, MilestoneChange, NewAsset, NewMilestone, NewTask,
    ProductCommand, TaskChange, TaskPatch, note_basis,
};
use mutsuki_agent_contracts::{
    AgentEvent, AgentToolCall, AgentUsage, ModelGenerateRequest, ProtocolError, ProtocolErrorClass,
};
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, reply, text, tool_call};

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    conversation: ConversationId,
    task: ProductTask,
}

fn open(
    home: &std::path::Path,
    workspace: &std::path::Path,
    adapter: &Arc<ScriptedAdapter>,
) -> LiliaHarnessRuntime {
    open_with(
        home,
        workspace,
        adapter.config("scripted", "scripted-model"),
    )
}

fn open_with(
    home: &std::path::Path,
    workspace: &std::path::Path,
    provider: LiliaProviderConfig,
) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            default_provider_id: Some(match &provider {
                LiliaProviderConfig::Adapter { descriptor, .. } => descriptor.provider_id.clone(),
                _ => unreachable!("tests use scripted adapters"),
            }),
            providers: vec![provider],
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    /// A conversation about a task with two open criteria. `replies` gets that task.
    fn new(mode: LiliaPermissionMode, replies: impl Fn(&ProductTask) -> Vec<Reply>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let adapter = ScriptedAdapter::new(vec![text("unused")]);
        let runtime = open(home.path(), workspace.path(), &adapter);
        let conversation = runtime.create_conversation(None, "chat").unwrap();
        runtime
            .set_conversation_lilia_permission_mode(&conversation.id, mode)
            .unwrap();
        let mut new = NewTask::new(conversation.project_id, "统一写入入口");
        new.completion_criteria = vec!["旧调用已移除".into(), "测试通过".into()];
        new.conversation = Some(conversation.id.clone());
        let task = execute(&runtime, ProductCommand::CreateTask(new), None);
        let mut replies = replies(&task);
        adapter.set_script(move |_| {
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies[0].clone()
            }
        });
        Self {
            home,
            workspace,
            adapter,
            runtime,
            conversation: conversation.id,
            task,
        }
    }

    fn prompt(&self) -> AgentRunResult {
        self.runtime
            .run_conversation_prompt(&self.conversation, "go")
            .unwrap()
    }

    fn restart(&mut self) {
        // The old runtime has to let go of the home first.
        let elsewhere = tempfile::tempdir().unwrap();
        self.runtime = open(elsewhere.path(), elsewhere.path(), &self.adapter);
        self.runtime = open(self.home.path(), self.workspace.path(), &self.adapter);
    }

    fn pending(&self) -> Vec<PendingApproval> {
        self.runtime
            .conversation_pending_approvals(&self.conversation)
            .unwrap()
    }

    fn answer(&self, pending: &PendingApproval, shown: String) -> AgentRunResult {
        self.submit(pending, PermissionDecisionKind::Approved, Some(shown))
    }

    fn submit(
        &self,
        pending: &PendingApproval,
        decision: PermissionDecisionKind,
        shown: Option<String>,
    ) -> AgentRunResult {
        let answer = ApprovalAnswer {
            decision: pending.decision(decision),
            shown,
            reason: None,
        };
        self.runtime
            .answer_conversation_approvals(
                &self.conversation,
                &pending.request.turn_id,
                vec![answer],
            )
            .unwrap()
    }

    fn stored(&self) -> ProductTask {
        self.runtime.product_service().task(&self.task.id).unwrap()
    }

    fn checked(&self) -> usize {
        let criteria = self.stored().completion_criteria;
        criteria.iter().filter(|c| c.checked_at.is_some()).count()
    }

    fn last_request(&self) -> String {
        dump(self.adapter.requests().last().unwrap())
    }

    fn last_given(&self, text: &str) -> usize {
        given(self.adapter.requests().last().unwrap(), text)
    }

    fn started_inputs(&self, tool: &str) -> Vec<Value> {
        self.runtime
            .conversation_events(&self.conversation)
            .unwrap()
            .into_iter()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::ToolCallStarted { name, input, .. } if name == tool => Some(input),
                _ => None,
            })
            .collect()
    }
}

fn execute(
    runtime: &LiliaHarnessRuntime,
    command: ProductCommand,
    task: Option<&ProductTask>,
) -> ProductTask {
    let revision = task.map(|task| task.revision.into());
    run(runtime, command, revision).task().unwrap().clone()
}

fn run(
    runtime: &LiliaHarnessRuntime,
    command: ProductCommand,
    revision: Option<ExpectedRevision>,
) -> CommandOutcome {
    let key = format!("user-{:?}", runtime.product_service().cursor().unwrap());
    let mut meta =
        ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    meta.expected_revision = revision;
    runtime.product_service().execute(&meta, &command).unwrap()
}

fn dump(request: &ModelGenerateRequest) -> String {
    serde_json::to_string(&request.request.messages).unwrap()
}

/// How often the model of `request` is given `text`.
fn given(request: &ModelGenerateRequest, text: &str) -> usize {
    let messages = request.request.messages.iter();
    messages.map(|one| one.content.matches(text).count()).sum()
}

fn tools(request: &ModelGenerateRequest) -> Vec<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

fn finish(task: &ProductTask) -> Value {
    let ids: Vec<&String> = task.completion_criteria.iter().map(|c| &c.id).collect();
    json!({ "task_id": task.id, "revision": task.revision, "check": ids, "status": "done" })
}

fn finish_and_write(task: &ProductTask) -> Reply {
    let call = |call_id: &str, name: &str, input| AgentToolCall {
        call_id: call_id.into(),
        name: name.into(),
        input,
    };
    let write = json!({ "path": "made.txt", "content": "x" });
    let calls = vec![
        call("finish", "task.set_progress", finish(task)),
        call("write", "workspace.write_file", write),
    ];
    reply("", calls, AgentUsage::new(1, 1))
}

#[test]
fn a_person_reads_what_would_change_before_a_task_is_finished() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![
            tool_call("finish", "task.set_progress", finish(task)),
            text("done"),
        ]
    });
    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    let request = &fixture.adapter.requests()[0];
    assert!(dump(request).contains(fixture.task.id.as_str()));
    assert!(tools(request).contains(&"task.set_progress".to_owned()));

    let pending = fixture.pending().remove(0);
    let shown = &pending.task.as_ref().unwrap().shown;
    assert_eq!(shown.title, "完成任务“统一写入入口”？");
    assert!(!pending.grant_can_last());

    // The phone has no other place for the changes than the text.
    let phone = fixture
        .runtime
        .remote_handler()
        .handle(
            "phone",
            json!({ "type": "interaction.pending.read", "taskId": fixture.conversation.as_str() }),
        )
        .unwrap();
    let description = &phone["interactions"][0]["payload"]["description"];
    assert_eq!(description, &json!(shown.to_text()));

    let result = fixture.answer(&pending, pending.digest());
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
    assert_eq!(fixture.checked(), 2);

    // The timeline keeps the question.
    let events = fixture
        .runtime
        .conversation_timeline_projection(&fixture.conversation)
        .unwrap();
    let asked = events.iter().find(|event| event.kind == "ask_user");
    assert_eq!(
        asked.unwrap().summary.as_deref(),
        Some("完成任务“统一写入入口”？")
    );
}

#[test]
fn approving_only_the_criteria_never_finishes_the_task() {
    for restart in [false, true] {
        let mut fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
            vec![finish_and_write(task), text("done")]
        });
        fixture.prompt();
        let pending = fixture.pending();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[1].criteria_only_digest(), None);
        let finish = &pending[0];
        let result = fixture.answer(finish, finish.criteria_only_digest().unwrap());
        // The other call still waits, so nothing ran yet.
        assert_eq!(result.status, AgentRunStatus::WaitingApproval);
        assert_eq!(fixture.checked(), 0);

        if restart {
            fixture.restart();
            let again = fixture.pending().remove(0);
            assert_eq!(again.criteria_only_digest(), None);
            assert!(again.input.as_ref().unwrap().get("status").is_none());
            assert!(!again.description().contains("已完成"));
        }
        // An answer to the first card is worth nothing now, and neither does the mode bring the
        // whole call back.
        let full = fixture.answer(finish, finish.digest());
        assert_eq!(full.status, AgentRunStatus::WaitingApproval);
        fixture
            .runtime
            .set_conversation_lilia_permission_mode(
                &fixture.conversation,
                LiliaPermissionMode::Bypass,
            )
            .unwrap();
        let result = fixture.submit(&pending[1], PermissionDecisionKind::Approved, None);

        assert_eq!(result.status, AgentRunStatus::Completed, "{restart}");
        assert_eq!(fixture.checked(), 2);
        assert_eq!(fixture.stored().status, ProductTaskStatus::Todo);
        assert!(
            fixture
                .last_request()
                .contains("only the completion criteria")
        );
        let logged = fixture.started_inputs("task.set_progress");
        assert_eq!(logged.len(), 1);
        assert!(logged[0].get("status").is_none(), "{logged:?}");
        assert!(logged[0].get("check").is_some());
    }
}

#[test]
fn an_answer_counts_only_for_what_its_card_offered() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        let mut nothing_to_check = finish(task);
        nothing_to_check.as_object_mut().unwrap().remove("check");
        vec![
            tool_call("finish", "task.set_progress", nothing_to_check),
            text("closed"),
            tool_call("finish-2", "task.set_progress", finish(task)),
            text("done"),
        ]
    });
    fixture.prompt();
    let bare = fixture.pending().remove(0);
    assert_eq!(bare.criteria_only_digest(), None);
    fixture.submit(&bare, PermissionDecisionKind::Rejected, None);

    fixture.prompt();
    let old = fixture.pending().remove(0);
    let title = Some("改名".into());
    let patch = TaskPatch {
        title,
        ..TaskPatch::default()
    };
    let id = fixture.task.id.clone();
    let change = TaskChange::Edit(patch);
    execute(
        &fixture.runtime,
        ProductCommand::ChangeTask { id, change },
        Some(&fixture.task),
    );
    for shown in [old.digest(), old.criteria_only_digest().unwrap()] {
        let result = fixture.answer(&old, shown);
        assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    }
    let new = fixture.pending().remove(0);
    assert!(new.task.unwrap().shown.outdated.is_some());
    assert_eq!(fixture.checked(), 0);
}

#[test]
fn the_model_hears_that_the_user_does_not_want_to_finish_yet() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![
            tool_call("finish", "task.set_progress", finish(task)),
            text("ok"),
        ]
    });
    fixture.prompt();
    let pending = fixture.pending().remove(0);
    fixture.submit(&pending, PermissionDecisionKind::Rejected, None);
    assert!(
        fixture
            .last_request()
            .contains("does not want to finish the task yet")
    );
    assert_eq!(fixture.stored(), fixture.task);
}

#[test]
fn nobody_is_asked_about_a_call_that_cannot_succeed() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        let missing = json!({
            "task_id": task.id, "revision": task.revision, "check": ["missing"]
        });
        // The second call may only work after the first one, so it is asked about.
        let after = |call_id: &str, input: &Value| AgentToolCall {
            call_id: call_id.into(),
            name: "task.set_progress".into(),
            input: input.clone(),
        };
        let both = vec![after("first", &finish(task)), after("second", &missing)];
        vec![
            tool_call("missing", "task.set_progress", missing.clone()),
            text("ok"),
            reply("", both, AgentUsage::new(1, 1)),
            text("ok"),
        ]
    });
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(
        fixture
            .last_request()
            .contains("the call cannot succeed: not found")
    );

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 2);
    assert!(pending[1].task.is_none());
    assert!(pending[1].description().contains("missing"));
}

#[test]
fn an_approval_to_finish_a_task_does_not_last_unless_the_user_writes_a_rule() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![
            tool_call("finish", "task.set_progress", finish(task)),
            text("ok"),
        ]
    });
    let runtime = &fixture.runtime;
    let rule = PermissionRule {
        id: "finish".into(),
        tool: "task.set_progress".into(),
        command_prefix: None,
        path_glob: None,
        action: PermissionRuleAction::Allow,
        enabled: true,
    };
    let conversation = &fixture.conversation;
    assert!(
        runtime
            .allow_tool_for_session(conversation, "task.set_progress")
            .is_err()
    );
    assert!(
        runtime
            .add_permission_rule_from_approval(rule.clone())
            .is_err()
    );
    runtime
        .allow_tool_for_session(conversation, "task.update")
        .unwrap();

    runtime.upsert_permission_rule(rule).unwrap();
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
}

#[test]
fn programs_and_subagents_do_not_change_tasks_even_without_approvals() {
    let fixture = Fixture::new(LiliaPermissionMode::Bypass, |task| {
        let script = format!("return tools.task.set_progress({});", finish(task));
        vec![
            tool_call("program", "run_tool_program", json!({ "script": script })),
            tool_call(
                "spawn",
                "subagent.spawn",
                json!({ "prompt": "look around" }),
            ),
            text("child finished"),
            text("done"),
        ]
    });
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert_eq!(fixture.stored(), fixture.task);
    let requests = fixture.adapter.requests();
    let child = &requests[2];
    assert!(dump(child).contains("child subagent"));
    assert!(
        tools(child)
            .iter()
            .any(|tool| tool == "workspace.read_file")
    );
    assert!(tools(child).iter().all(|tool| !tool.starts_with("task.")));
    assert!(!dump(child).contains(fixture.task.id.as_str()));

    // The agent itself may, because skipping approvals counts as one.
    let input = finish(&fixture.task);
    let mut replies = vec![tool_call("finish", "task.set_progress", input), text("ok")];
    fixture.adapter.set_script(move |_| {
        if replies.len() > 1 {
            replies.remove(0)
        } else {
            text("ok")
        }
    });
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
}

#[test]
fn a_change_between_approval_and_last_answer_does_not_let_a_call_write() {
    let edit = |fixture: &Fixture, title: &str| {
        let patch = TaskPatch {
            title: Some(title.into()),
            ..TaskPatch::default()
        };
        let change = TaskChange::Edit(patch);
        let id = fixture.task.id.clone();
        let command = ProductCommand::ChangeTask { id, change };
        execute(&fixture.runtime, command, Some(&fixture.stored()));
    };
    let ahead = Fixture::new(LiliaPermissionMode::Ask, |task| {
        let mut guessed = task.clone();
        guessed.revision = task.revision.next();
        vec![finish_and_write(&guessed), text("done")]
    });
    ahead.prompt();
    // Nobody is asked about a revision that does not exist, and it stays refused once it does.
    let open = ahead.pending();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].request.tool, "workspace.write_file");
    edit(&ahead, "改名");
    ahead.submit(&open[0], PermissionDecisionKind::Approved, None);
    assert_eq!(ahead.stored().status, ProductTaskStatus::Todo);
    assert_eq!(ahead.checked(), 0);

    let outdated = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![finish_and_write(task), text("done")]
    });
    edit(&outdated, "改名");
    outdated.prompt();
    let open = outdated.pending();
    assert!(open[0].task.as_ref().unwrap().shown.outdated.is_some());
    outdated.answer(&open[0], open[0].digest());
    edit(&outdated, "再改名");
    outdated.submit(&open[1], PermissionDecisionKind::Approved, None);
    assert_eq!(outdated.stored().status, ProductTaskStatus::Todo);
    let heard = outdated.last_request();
    assert!(heard.contains("the task was changed since you read it, so nothing was written"));
}

#[test]
fn a_waiting_card_and_the_model_hear_that_the_milestone_is_gone() {
    for restart in [false, true] {
        let mut fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("unused")]);
        let project = fixture.task.project_id.clone();
        let new = ProductCommand::CreateMilestone(NewMilestone::new(project, "首个版本"));
        let milestone = run(&fixture.runtime, new, None)
            .milestone()
            .unwrap()
            .clone();
        let input = json!({ "title": "打包", "milestone_id": milestone.id });
        let mut calls = vec![tool_call("create", "task.create", input)];
        fixture
            .adapter
            .set_script(move |_| calls.pop().unwrap_or_else(|| text("ok")));
        assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
        let before = fixture.pending().remove(0);
        assert!(before.task.as_ref().unwrap().shown.outdated.is_none());

        let delete = ProductCommand::ChangeMilestone {
            id: milestone.id.clone(),
            change: MilestoneChange::Delete,
        };
        run(&fixture.runtime, delete, Some(milestone.revision.into()));
        if restart {
            fixture.restart();
        }
        let card = fixture.pending().remove(0);
        let shown = &card.task.as_ref().unwrap().shown;
        assert!(shown.outdated.is_some());
        let seen = Some(card.digest());
        let result = fixture.submit(&card, PermissionDecisionKind::Rejected, seen);
        assert_eq!(result.status, AgentRunStatus::Completed, "{restart}");
        let heard = fixture.last_request();
        assert!(heard.contains("it was deleted, completed or cancelled"));
    }
}

/// An edit, and a finish that expects the task as the edit leaves it.
fn edit_then_finish() -> Fixture {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        let next = task.revision.next();
        let call = |call_id: &str, name: &str, input| AgentToolCall {
            call_id: call_id.into(),
            name: name.into(),
            input,
        };
        let edit = json!({
            "task_id": task.id, "revision": task.revision, "action": "edit", "title": "改名"
        });
        let mut finish = finish(task);
        finish["revision"] = json!(next);
        let calls = vec![
            call("edit", "task.update", edit),
            call("finish", "task.set_progress", finish),
        ];
        vec![reply("", calls, AgentUsage::new(1, 1)), text("done")]
    });
    fixture.prompt();
    fixture
}

#[test]
fn an_approved_plain_input_is_asked_about_again_without_the_call_it_counted_on() {
    let fixture = edit_then_finish();
    let open = fixture.pending();
    fixture.answer(&open[1], open[1].digest());
    // The revision the call expects comes from somebody else in the end.
    let change = TaskChange::Edit(TaskPatch {
        title: Some("别的名字".into()),
        ..TaskPatch::default()
    });
    let id = fixture.task.id.clone();
    let command = ProductCommand::ChangeTask { id, change };
    execute(&fixture.runtime, command, Some(&fixture.stored()));

    let result = fixture.submit(&open[0], PermissionDecisionKind::Rejected, None);
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Todo);
    let open = fixture.pending();
    assert_eq!(open.len(), 1);
    assert!(open[0].task.as_ref().unwrap().finishes);
    let result = fixture.answer(&open[0], open[0].digest());
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
}

#[test]
fn a_call_that_counts_on_the_one_before_shows_its_plain_input() {
    let fixture = edit_then_finish();
    let open = fixture.pending();
    assert!(open[0].task.is_some());
    assert!(open[1].task.is_none());
    assert!(open[1].description().contains("done"));

    // Without the first call the second one cannot work any more.
    let result = fixture.submit(&open[0], PermissionDecisionKind::Rejected, None);
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert!(fixture.last_request().contains("does not exist yet"));
    assert_eq!(fixture.stored(), fixture.task);
}

#[test]
fn a_finished_run_leaves_the_status_of_its_task() {
    let fixture = Fixture::new(LiliaPermissionMode::Bypass, |_| {
        let write = json!({ "path": "made.txt", "content": "x" });
        vec![
            tool_call("write", "workspace.write_file", write),
            text("The task is done."),
        ]
    });
    let start = TaskChange::SetStatus {
        status: ProductTaskStatus::InProgress,
        blocked_reason: None,
    };
    let id = fixture.task.id.clone();
    let command = ProductCommand::ChangeTask { id, change: start };
    let started = execute(&fixture.runtime, command, Some(&fixture.task));

    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(fixture.workspace.path().join("made.txt").exists());
    assert_eq!(fixture.stored(), started);

    fixture.adapter.set_script(|_| {
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::NonRetryable,
            message: "refused".into(),
            retry_after_ms: None,
        })
    });
    let failed = fixture
        .runtime
        .run_conversation_prompt(&fixture.conversation, "go");
    assert!(failed.is_err_and(|error| !error.is_cancelled()));
    assert_eq!(fixture.stored(), started);
}

#[test]
fn a_task_does_not_depend_on_the_model_that_works_on_it() {
    let mut fixture = Fixture::new(LiliaPermissionMode::Bypass, |_| vec![text("ok")]);
    fixture.prompt();

    // The provider the conversation used so far is gone.
    let elsewhere = tempfile::tempdir().unwrap();
    fixture.runtime = open(elsewhere.path(), elsewhere.path(), &fixture.adapter);
    let mut replies = vec![
        tool_call("finish", "task.set_progress", finish(&fixture.task)),
        text("ok"),
    ];
    let other = ScriptedAdapter::with_script(move |_| {
        if replies.len() > 1 {
            replies.remove(0)
        } else {
            replies[0].clone()
        }
    });
    fixture.runtime = open_with(
        fixture.home.path(),
        fixture.workspace.path(),
        other.config("other", "other-model"),
    );
    assert_eq!(fixture.stored(), fixture.task);

    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(dump(&other.requests()[0]).contains(fixture.task.id.as_str()));
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
}

#[test]
fn a_plain_input_is_asked_about_again_once_the_call_it_counted_on_is_outdated() {
    let fixture = edit_then_finish();
    let open = fixture.pending();
    fixture.answer(&open[0], open[0].digest());
    let change = TaskChange::Edit(TaskPatch {
        title: Some("别的名字".into()),
        ..TaskPatch::default()
    });
    let id = fixture.task.id.clone();
    let command = ProductCommand::ChangeTask { id, change };
    execute(&fixture.runtime, command, Some(&fixture.stored()));

    let result = fixture.answer(&open[1], open[1].digest());
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert_eq!(fixture.stored().status, ProductTaskStatus::Todo);
    let open = fixture.pending();
    assert_eq!(open.len(), 1);
    assert!(open[0].task.as_ref().unwrap().finishes);
    fixture.answer(&open[0], open[0].digest());
    assert_eq!(fixture.stored().title, "别的名字");
    assert_eq!(fixture.stored().status, ProductTaskStatus::Done);
}

#[test]
fn a_fork_does_not_claim_what_was_only_approved_in_its_source() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![finish_and_write(task), text("done")]
    });
    let shown = |conversation: &ConversationId| -> (bool, Vec<String>) {
        let events = fixture
            .runtime
            .conversation_timeline_projection(conversation)
            .unwrap();
        let says_so = serde_json::to_string(&events)
            .unwrap()
            .contains("只批准了完成条件");
        let phone = fixture
            .runtime
            .remote_handler()
            .handle(
                "phone",
                json!({ "type": "timeline.snapshot", "taskId": conversation.as_str() }),
            )
            .unwrap();
        assert_eq!(phone.to_string().contains("只批准了完成条件"), says_so);
        // The note itself is one of these as well.
        let asked = events.into_iter().filter(|event| event.kind == "ask_user");
        (says_so, asked.map(|event| event.status).collect())
    };
    fixture.prompt();
    let pending = fixture.pending();
    let choice = pending[0].criteria_only_digest().unwrap();
    fixture.answer(&pending[0], choice);
    let fork = fixture
        .runtime
        .fork_conversation(&fixture.conversation, None)
        .unwrap()
        .id;
    assert!(shown(&fixture.conversation).0);
    assert_eq!(shown(&fork), (false, vec!["info".into(), "info".into()]));

    fixture.submit(&pending[1], PermissionDecisionKind::Rejected, None);
    assert_eq!(
        shown(&fixture.conversation),
        (
            true,
            vec!["success".into(), "info".into(), "success".into()]
        )
    );
}

fn principle(title: &str, text: &str) -> AssetContent {
    AssetContent::DesignPrinciple(DesignPrinciple {
        title: title.into(),
        text: text.into(),
        ..DesignPrinciple::default()
    })
}

impl Fixture {
    fn add_principle(&self, title: &str, text: &str, usage: AssetUsage) -> ProjectAsset {
        let new = NewAsset {
            project_id: self.task.project_id.clone(),
            content: principle(title, text),
            usage,
        };
        let outcome = run(&self.runtime, ProductCommand::CreateAsset(new), None);
        outcome.asset().unwrap().clone()
    }

    fn rewrite(&self, asset: &ProjectAsset, title: &str, text: &str) -> ProjectAsset {
        let change = AssetChange::Edit(AssetPatch {
            content: Some(principle(title, text)),
            usage: None,
        });
        let id = asset.id.clone();
        let revision = Some(asset.revision.into());
        let command = ProductCommand::ChangeAsset { id, change };
        run(&self.runtime, command, revision)
            .asset()
            .unwrap()
            .clone()
    }

    /// The agent makes one call that waits for the user.
    fn wait_with(&self, tool: &'static str, input: Value) {
        let mut call = Some(tool_call("waits", tool, input));
        let script = move |_: &_| call.take().unwrap_or_else(|| text("ok"));
        self.adapter.set_script(script);
        assert_eq!(self.prompt().status, AgentRunStatus::WaitingApproval);
    }

    fn shown(&self) -> ApprovalDescription {
        self.pending().remove(0).task.unwrap().shown
    }

    fn read_principle(&self, asset: &ProjectAsset) -> ProjectAsset {
        self.runtime.product_service().asset(&asset.id).unwrap()
    }
}

/// The titles and versions that the timeline shows, turn by turn.
fn used(runtime: &LiliaHarnessRuntime, conversation: &ConversationId) -> Vec<Vec<(String, u32)>> {
    let events = runtime
        .conversation_timeline_projection(conversation)
        .unwrap();
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("to be followed")
    );
    events
        .iter()
        .map(|event| TimelineDisplayPayload::from_projection_event(event).used_principles)
        .filter(|used| !used.is_empty())
        .map(|used| {
            used.into_iter()
                .map(|one| (one.title, one.version))
                .collect()
        })
        .collect()
}

#[test]
fn every_turn_gets_the_principles_of_its_time_once() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text(&"ok ".repeat(300))]);
    let runtime = &fixture.runtime;
    let first = fixture.add_principle("一个入口", "旧的说法", AssetUsage::Always);
    fixture.prompt();
    let second = fixture.rewrite(&first, "一个入口", "新的说法");
    fixture.prompt();
    assert_eq!(fixture.last_given("新的说法"), 1);
    assert_eq!(fixture.last_given("旧的说法"), 0);
    let version = |number| vec![("一个入口".to_owned(), number)];
    let id = &fixture.conversation;
    assert_eq!(used(runtime, id), [version(1), version(2)]);

    // A copy keeps what its turns worked with, new turns in it get the current version.
    fixture.rewrite(&second, "一个入口", "第三种说法");
    let fork = runtime.fork_conversation(id, None).unwrap().id;
    assert_eq!(used(runtime, &fork), [version(1), version(2)]);
    runtime.run_conversation_prompt(&fork, "go on").unwrap();
    assert_eq!(fixture.last_given("第三种说法"), 1);
    assert_eq!(used(runtime, &fork), [version(1), version(2), version(3)]);

    runtime.regenerate_last_reply(id).unwrap();
    assert_eq!(fixture.last_given("第三种说法"), 1);
    assert_eq!(used(runtime, id), [version(1), version(3)]);

    for _ in 0..3 {
        fixture.prompt();
    }
    let options = ContextCompactionOptions {
        keep_recent_turns: 1,
        use_model_summary: false,
        ..Default::default()
    };
    runtime
        .compact_conversation_session_with_options(id, options)
        .unwrap();
    fixture.prompt();
    assert_eq!(fixture.last_given("第三种说法"), 1);
}

#[test]
fn a_turn_that_waits_goes_on_with_the_principles_it_began_with() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |task| {
        vec![
            tool_call("finish", "task.set_progress", finish(task)),
            text("done"),
        ]
    });
    let asset = fixture.add_principle("一个入口", "旧的说法", AssetUsage::Always);
    fixture.prompt();
    fixture.rewrite(&asset, "一个入口", "新的说法");
    let runtime = &fixture.runtime;
    let id = &fixture.conversation;
    let before = runtime.ensure_conversation_session(id).unwrap();
    // Another mode moves the conversation to a session with another profile.
    runtime
        .set_conversation_mode_override(id, Some(LiliaMode::Standard))
        .unwrap();
    let moved = runtime.ensure_conversation_session(id).unwrap();
    assert_ne!(moved.profile_id, before.profile_id);
    let pending = fixture.pending().remove(0);
    fixture.answer(&pending, pending.digest());
    assert_eq!(fixture.last_given("旧的说法"), 1);
    assert_eq!(fixture.last_given("新的说法"), 0);
    let turns = used(runtime, id);
    assert_eq!(turns, [[("一个入口".to_owned(), 1)]]);
}

#[test]
fn the_user_decides_about_each_change_of_a_principle() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("unused")]);
    let runtime = &fixture.runtime;
    let asset = fixture.add_principle("可以取消", "超过一秒", AssetUsage::Always);
    let change = |asset: &ProjectAsset, scope: &str| {
        let revision = asset.revision;
        let input = json!({ "principle_id": asset.id, "revision": revision, "scope": scope });
        let mut replies = vec![tool_call("change", "principle.update", input), text("ok")];
        fixture.adapter.set_script(move |_| {
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                text("ok")
            }
        });
        fixture.prompt();
    };
    for tool in ["principle.update", "principle.create"] {
        assert!(
            runtime
                .allow_tool_for_session(&fixture.conversation, tool)
                .is_err()
        );
    }

    change(&asset, "访问网络的操作");
    let pending = fixture.pending().remove(0);
    assert_eq!(
        pending.task.as_ref().unwrap().shown.title,
        "修改设计原则：可以取消"
    );
    fixture.submit(&pending, PermissionDecisionKind::Rejected, None);
    assert_eq!(fixture.read_principle(&asset), asset);

    change(&asset, "访问网络的操作");
    let pending = fixture.pending().remove(0);
    fixture.answer(&pending, pending.digest());
    let changed = fixture.read_principle(&asset);
    assert_eq!(changed.current.number, 2);

    // An answer to a card that got old does not write.
    change(&changed, "所有操作");
    let pending = fixture.pending().remove(0);
    let newer = fixture.rewrite(&changed, "可以取消", "超过两秒");
    fixture.answer(&pending, pending.digest());
    assert_eq!(fixture.read_principle(&asset), newer);

    // Skipping approvals counts as one.
    let left = fixture.pending();
    for pending in &left {
        fixture.submit(pending, PermissionDecisionKind::Rejected, None);
    }
    runtime
        .set_conversation_lilia_permission_mode(&fixture.conversation, LiliaPermissionMode::Bypass)
        .unwrap();
    change(&newer, "所有操作");
    assert_eq!(fixture.read_principle(&asset).current.number, 4);
}

#[test]
fn a_waiting_card_and_the_model_hear_that_the_principle_is_gone() {
    for restart in [false, true] {
        let mut fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("unused")]);
        let asset = fixture.add_principle("可以取消", "超过一秒", AssetUsage::Always);
        fixture.wait_with(
            "principle.update",
            json!({ "principle_id": asset.id, "revision": asset.revision, "text": "新的说法" }),
        );
        assert!(fixture.shown().outdated.is_none());
        let delete = ProductCommand::ChangeAsset {
            id: asset.id.clone(),
            change: AssetChange::Delete,
        };
        run(&fixture.runtime, delete, Some(asset.revision.into()));
        if restart {
            fixture.restart();
        }
        assert_eq!(
            fixture.shown().outdated,
            Some(Outdated::AssetDeleted(AssetKind::Principle))
        );
        let card = fixture.pending().remove(0);
        let seen = Some(card.digest());
        fixture.submit(&card, PermissionDecisionKind::Rejected, seen);
        let heard = fixture.last_request();
        assert!(heard.contains("the user deleted this design principle"));
    }
}

#[test]
fn a_waiting_principle_does_not_follow_its_conversation_unseen() {
    let mut fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("unused")]);
    fixture.conversation = {
        let runtime = &fixture.runtime;
        let id = runtime.create_conversation(None, "no task").unwrap().id;
        runtime
            .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Ask)
            .unwrap();
        id
    };
    let runtime = &fixture.runtime;
    let old = fixture.task.project_id.clone();
    let new = runtime.create_project("别处", None).unwrap().id;
    let asset = fixture.add_principle("可以取消", "超过一秒", AssetUsage::Always);
    let service = runtime.product_service();

    fixture.wait_with(
        "principle.update",
        json!({ "principle_id": asset.id, "revision": asset.revision, "text": "新的说法" }),
    );
    runtime
        .move_conversation(&fixture.conversation, &new)
        .unwrap();
    assert_eq!(fixture.shown().outdated, Some(Outdated::Elsewhere));
    let card = fixture.pending().remove(0);
    let seen = Some(card.digest());
    fixture.submit(&card, PermissionDecisionKind::Rejected, seen);
    assert!(fixture.last_request().contains("moved to another project"));
    assert_eq!(fixture.read_principle(&asset), asset);

    // A new one goes where the conversation is, but only once the user has seen where that is.
    fixture.wait_with(
        "principle.create",
        json!({ "title": "少用弹窗", "text": "放进页面", "usage": "always" }),
    );
    let before = fixture.pending().remove(0);
    assert!(fixture.shown().title.contains("别处"));
    runtime
        .move_conversation(&fixture.conversation, &old)
        .unwrap();
    fixture.answer(&before, before.digest());
    assert_eq!(service.assets_in_project(&old).unwrap().len(), 1);
    let card = fixture.pending().remove(0);
    fixture.answer(&card, card.digest());
    assert_eq!(service.assets_in_project(&old).unwrap().len(), 2);
    assert!(service.assets_in_project(&new).unwrap().is_empty());
}

#[test]
fn the_other_principles_are_only_named_to_an_agent_that_can_read_them() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("ok")]);
    fixture.add_principle("一个入口", "都走命令", AssetUsage::Always);
    fixture.add_principle("少用弹窗", "放进页面", AssetUsage::WithTask);
    fixture.prompt();
    assert_eq!(fixture.last_given("少用弹窗"), 1);

    fixture
        .runtime
        .set_conversation_mode_override(&fixture.conversation, Some(LiliaMode::Minimal))
        .unwrap();
    fixture.prompt();
    assert_eq!(fixture.last_given("都走命令"), 1);
    assert_eq!(fixture.last_given("principle.get"), 0);
    assert_eq!(fixture.last_given("少用弹窗"), 0);
}

#[test]
fn a_turn_that_goes_on_by_itself_shows_its_principles_only_if_they_changed() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("ok")]);
    let asset = fixture.add_principle("一个入口", "旧的说法", AssetUsage::Always);
    let marker = fixture.home.path().join("asked");
    let script = format!(
        r#"if [ -e '{0}' ]; then echo '{{}}'; else touch '{0}'; echo '{{"decision":"deny","reason":"tests still missing"}}'; fi"#,
        marker.display()
    );
    let rule: HookRule = serde_json::from_value(json!({
        "id": "keep-going", "event": "Stop", "command": "sh", "args": ["-c", script]
    }))
    .unwrap();
    let settings = fixture.runtime.window_settings();
    settings.upsert_hook(HookScope::Global, rule).unwrap();

    let version = |number| vec![("一个入口".to_owned(), number)];
    let shown = || used(&fixture.runtime, &fixture.conversation);
    fixture.prompt();
    assert_eq!(fixture.adapter.requests().len(), 2);
    assert_eq!(fixture.last_given("旧的说法"), 1);
    assert_eq!(shown(), [version(1)]);

    // The user sent the next one.
    fixture.prompt();
    assert_eq!(shown(), [version(1), version(1)]);

    std::fs::remove_file(&marker).unwrap();
    let first = std::cell::Cell::new(true);
    let service = fixture.runtime.product_service().clone();
    fixture.adapter.set_script(move |_| {
        if first.take() {
            let edit = AssetPatch {
                content: Some(principle("一个入口", "新的说法")),
                usage: None,
            };
            let change = ProductCommand::ChangeAsset {
                id: asset.id.clone(),
                change: AssetChange::Edit(edit),
            };
            let key = IdempotencyKey::new("between").unwrap();
            let mut meta = ProductCommandMeta::create("between", key).unwrap();
            meta.actor = Some(Actor::User);
            meta.expected_revision = Some(asset.revision.into());
            service.execute(&meta, &change).unwrap();
        }
        text("ok")
    });
    fixture.prompt();
    assert_eq!(shown(), [version(1), version(1), version(1), version(2)]);
}

#[test]
fn the_user_decides_about_every_set_of_tasks_and_every_note() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("unused")]);
    let runtime = &fixture.runtime;
    let service = runtime.product_service();
    let project = fixture.task.project_id.clone();
    let ask = |tool: &'static str, input: Value| {
        let mut replies = vec![tool_call("call", tool, input), text("ok")];
        fixture.adapter.set_script(move |_| {
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                text("ok")
            }
        });
        fixture.prompt();
    };
    for tool in ["task.create_many", "task.save_milestone_note"] {
        let lasting = runtime.allow_tool_for_session(&fixture.conversation, tool);
        assert!(lasting.is_err());
    }
    let mut meta = ProductCommandMeta::create("m", IdempotencyKey::new("m").unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    let command = ProductCommand::CreateMilestone(NewMilestone::new(project.clone(), "版本"));
    let milestone = service.execute(&meta, &command).unwrap();
    let milestone = milestone.milestone().unwrap().clone();
    let count = || service.tasks_in_project(&project).unwrap().len();
    let note = |text: &str| {
        let tasks = service.tasks_in_project(&project).unwrap();
        let basis = note_basis(&milestone, &tasks);
        json!({ "milestone_id": milestone.id, "basis": basis, "text": text })
    };
    let notes = || {
        let notes = service.milestone_notes(&project).unwrap().into_iter();
        notes.map(|note| note.text).collect::<Vec<_>>()
    };
    let two = json!({
        "milestone_id": milestone.id, "tasks": [{ "title": "甲" }, { "title": "乙" }]
    });

    ask("task.create_many", two.clone());
    let pending = fixture.pending().remove(0);
    assert_eq!(
        pending.task.as_ref().unwrap().shown.title,
        "在项目“默认工作区”中新建 2 个任务"
    );
    fixture.submit(&pending, PermissionDecisionKind::Rejected, None);
    assert_eq!(count(), 1);
    ask("task.create_many", two.clone());
    let pending = fixture.pending().remove(0);
    assert_eq!(count(), 1);
    fixture.answer(&pending, pending.digest());
    assert_eq!(count(), 3);

    ask("task.save_milestone_note", note("刚开始"));
    let pending = fixture.pending().remove(0);
    assert_eq!(pending.task.as_ref().unwrap().shown.title, "保存进展说明");
    assert!(notes().is_empty());
    fixture.answer(&pending, pending.digest());
    assert_eq!(notes(), ["刚开始"]);

    // Skipping approvals counts as one.
    runtime
        .set_conversation_lilia_permission_mode(&fixture.conversation, LiliaPermissionMode::Bypass)
        .unwrap();
    ask("task.create_many", two);
    assert_eq!(count(), 5);
    ask("task.save_milestone_note", note("多了两项"));
    assert_eq!(notes(), ["多了两项"]);
    let milestones = service.milestones_in_project(&project).unwrap();
    assert_eq!(milestones, std::slice::from_ref(&milestone));
}

#[test]
fn a_subagent_follows_the_principles_and_cannot_change_them() {
    let fixture = Fixture::new(LiliaPermissionMode::Bypass, |_| vec![text("unused")]);
    let kept = fixture.add_principle("一个入口", "都走命令", AssetUsage::Always);
    let listed = fixture.add_principle("少用弹窗", "放进页面", AssetUsage::WithTask);
    let read = tool_call(
        "read",
        "principle.get",
        json!({ "principle_id": listed.id }),
    );
    let spawn = tool_call(
        "spawn",
        "subagent.spawn",
        json!({ "prompt": "look around" }),
    );
    let mut replies = vec![spawn, read, text("child finished"), text("done")];
    fixture.adapter.set_script(move |_| {
        if replies.len() > 1 {
            replies.remove(0)
        } else {
            text("done")
        }
    });
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    let requests = fixture.adapter.requests();
    let child = &requests[1];
    assert_eq!(given(child, "都走命令"), 1);
    assert!(dump(child).contains("少用弹窗") && !dump(child).contains("放进页面"));
    let of_principles: Vec<_> = tools(child)
        .into_iter()
        .filter(|tool| tool.starts_with("principle."))
        .collect();
    assert_eq!(of_principles, ["principle.get", "principle.list"]);
    assert!(dump(&requests[2]).contains("放进页面"));
    assert_eq!(fixture.read_principle(&kept), kept);

    // One that only gets other tools is not told to use them.
    let limited = json!({ "prompt": "look", "allowed_tools": ["workspace.read_file"] });
    let mut replies = vec![tool_call("limited", "subagent.spawn", limited)];
    let script = move |_: &_| replies.pop().unwrap_or_else(|| text("done"));
    fixture.adapter.set_script(script);
    fixture.prompt();
    let requests = fixture.adapter.requests();
    let child = &requests[requests.len() - 2];
    assert_eq!(tools(child), ["workspace.read_file"]);
    assert_eq!(given(child, "都走命令"), 1);
    assert_eq!(given(child, "principle.get"), 0);
}

#[test]
fn the_steps_of_an_automation_get_the_principles_as_well() {
    let fixture = Fixture::new(LiliaPermissionMode::Ask, |_| vec![text("ok")]);
    fixture.add_principle("一个入口", "都走命令", AssetUsage::Always);
    let runtime = &fixture.runtime;
    runtime
        .save_automation(SaveAutomationInput {
            id: Some("nightly".into()),
            name: "Nightly".into(),
            prompt: "check".into(),
            interval_secs: 3_600,
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    runtime.run_automation_now("nightly").unwrap();
    assert_eq!(fixture.last_given("都走命令"), 1);
}

#[test]
fn a_diagram_keeps_the_commit_its_agent_worked_at() {
    let fixture = Fixture::new(LiliaPermissionMode::Bypass, |_| vec![text("unused")]);
    let runtime = &fixture.runtime;
    let draw = |title: &str| {
        let input = json!({
            "title": title,
            "nodes": [{ "id": "a", "name": "入口" }],
            "edges": []
        });
        let mut replies = vec![tool_call("draw", "diagram.create", input), text("done")];
        fixture.adapter.set_script(move |_| match replies.len() {
            1 => replies[0].clone(),
            _ => replies.remove(0),
        });
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
        let assets = runtime
            .product_service()
            .assets_in_project(&fixture.task.project_id)
            .unwrap();
        let drawn = assets.iter().find(|asset| asset.title() == title).unwrap();
        drawn.current.content.as_diagram().unwrap().commit.clone()
    };
    assert_eq!(draw("没有仓库"), None);

    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let output = std::process::Command::new("git")
            .args(identity)
            .args(args)
            .current_dir(fixture.workspace.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    assert_eq!(draw("还没有提交"), None);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    assert_eq!(draw("有提交"), Some(git(&["rev-parse", "HEAD"])));
    for tool in ["diagram.create", "diagram.update"] {
        let conversation = &fixture.conversation;
        runtime
            .allow_tool_for_session(conversation, tool)
            .unwrap_err();
    }
    fixture.adapter.set_script(|_| text("done"));
    let other = runtime.create_conversation(None, "other").unwrap();
    assert_eq!(other.project_id, fixture.task.project_id);
    runtime.run_conversation_prompt(&other.id, "go").unwrap();
    assert_eq!(fixture.last_given("入口"), 0, "nothing is given by itself");
}
