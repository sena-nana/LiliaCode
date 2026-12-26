use std::sync::{Arc, Barrier};

use lilia_contracts::{
    Actor, AgentSessionRef, ConflictKind, ConversationId, ExpectedRevision, IdempotencyKey,
    ProductCommandMeta, ProductConversation, ProductEntityKind, ProductError, ProductEventSequence,
    ProductTask, ProductTaskPriority, ProductTaskStatus, Project, ProjectArchiveState, ProjectId,
    TaskId, WorkflowRunId,
};
use lilia_product::{
    CommandError, CommandOutcome, CommandResult, CommandValue, NEW_TASKS_MAX, NEW_TASKS_MAX_CHARS,
    NewTask, ProductCommand, ProductService, TaskChange, TaskPatch, readiness, waiting_tasks,
};
use lilia_storage::{HomeWriter, LiliaDataPaths, SqliteProductStore, WriterRole};

struct Bench {
    store: Arc<SqliteProductStore>,
    service: Arc<ProductService>,
}

fn project_id(id: &str) -> ProjectId {
    ProjectId::new(id).unwrap()
}

fn meta(key: &str, expected: Option<ExpectedRevision>) -> ProductCommandMeta {
    let key = IdempotencyKey::new(key).unwrap();
    let mut meta = ProductCommandMeta::create(format!("command-{}", key.as_str()), key).unwrap();
    meta.expected_revision = expected;
    meta.actor = Some(Actor::User);
    meta
}

fn unique() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn change_of(task: &ProductTask, change: TaskChange) -> ProductCommand {
    ProductCommand::ChangeTask {
        id: task.id.clone(),
        change,
    }
}

fn title(title: &str) -> TaskChange {
    TaskChange::Edit(TaskPatch {
        title: Some(title.into()),
        ..TaskPatch::default()
    })
}

fn status(status: ProductTaskStatus) -> TaskChange {
    TaskChange::SetStatus {
        status,
        blocked_reason: None,
    }
}

fn task_of(outcome: CommandOutcome) -> ProductTask {
    outcome.task().expect("a task").clone()
}

fn assert_stale(error: CommandError, current: &ProductTask) {
    assert!(matches!(error, CommandError::Stale { .. }));
    assert_eq!(error.current_task(), Some(current));
}

/// The entity, its id and its revision for every event.
fn touched(outcome: &CommandOutcome) -> Vec<(&str, &str, Option<u64>)> {
    outcome
        .events
        .iter()
        .map(|event| (&*event.entity, &*event.entity_id, event.revision))
        .collect()
}

fn product_error(result: CommandResult) -> ProductError {
    match result.unwrap_err() {
        CommandError::Product(error) => error,
        error => panic!("{error}"),
    }
}

fn cycle(result: CommandResult) -> Vec<String> {
    match result.unwrap_err() {
        CommandError::DependencyCycle { tasks } => tasks.into_iter().map(|t| t.title).collect(),
        error => panic!("{error}"),
    }
}

impl Bench {
    fn new() -> Self {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        for id in ["p-1", "p-2"] {
            store
                .upsert_project(&Project::new(project_id(id), id).unwrap())
                .unwrap();
        }
        Self {
            service: Arc::new(ProductService::new(store.clone())),
            store,
        }
    }

    fn create(&self, title: &str) -> ProductTask {
        self.create_with(NewTask::new(project_id("p-1"), title))
            .unwrap()
    }

    fn create_with(&self, new: NewTask) -> Result<ProductTask, CommandError> {
        self.service
            .execute(&meta(&unique(), None), &ProductCommand::CreateTask(new))
            .map(task_of)
    }

    /// Changes the task from the revision `task` has.
    fn try_change(&self, task: &ProductTask, change: TaskChange) -> CommandResult {
        self.service.execute(
            &meta(&unique(), Some(task.revision.into())),
            &change_of(task, change),
        )
    }

    fn change(&self, task: &ProductTask, change: TaskChange) -> ProductTask {
        task_of(self.try_change(task, change).unwrap())
    }

    fn conversation(&self, id: &str, project: &str) -> ProductConversation {
        let id = ConversationId::new(id).unwrap();
        self.store
            .create_conversation(ProductConversation::new(id, project_id(project), "Chat").unwrap())
            .unwrap()
    }

    fn events(&self) -> usize {
        self.service
            .events_after(ProductEventSequence::ORIGIN, 500)
            .unwrap()
            .items
            .len()
    }
}

#[test]
fn a_stale_change_writes_nothing_and_returns_the_current_task() {
    let bench = Bench::new();
    let read = bench.create("First");
    let current = bench.change(&read, title("Second"));
    let events = bench.events();

    let stale = bench.try_change(&read, title("Third")).unwrap_err();

    assert_stale(stale, &current);
    assert_eq!(bench.service.task(&read.id).unwrap(), current);
    assert_eq!(bench.events(), events);
    let unnamed = bench
        .service
        .execute(&meta("no-revision", None), &change_of(&current, title("x")));
    assert!(matches!(
        product_error(unnamed),
        ProductError::InvalidInput { field, .. } if field == "expected_revision"
    ));
}

#[test]
fn a_repeated_key_returns_the_first_result_and_leaves_one_event() {
    let bench = Bench::new();
    let create = ProductCommand::CreateTask(NewTask::new(project_id("p-1"), "Once"));
    let meta = meta("key", None);
    let first = bench.service.execute(&meta, &create).unwrap();
    let task = task_of(first.clone());
    bench.change(&task, title("Renamed"));

    let again = bench.service.execute(&meta, &create).unwrap();

    assert!(again.duplicate);
    assert_eq!((again.value, again.events), (first.value, first.events));
    assert_eq!(bench.events(), 2);
    let other = ProductCommand::CreateTask(NewTask::new(project_id("p-1"), "Other"));
    let mut other_actor = meta.clone();
    other_actor.actor = Some(Actor::Remote {
        device_id: "phone".into(),
    });
    for reused in [
        bench.service.execute(&meta, &other),
        bench.service.execute(&other_actor, &create),
    ] {
        assert!(matches!(
            product_error(reused),
            ProductError::Conflict {
                conflict: ConflictKind::DuplicateIdempotency,
                ..
            }
        ));
    }
    assert_eq!(
        bench
            .service
            .tasks_in_project(&project_id("p-1"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_repeated_deletion_succeeds_and_a_rejected_command_does_not_use_up_its_key() {
    let bench = Bench::new();
    let task = bench.create("Gone soon");
    let delete = change_of(&task, TaskChange::Delete);
    let outdated = bench.change(&task, title("Renamed"));
    assert!(
        bench
            .service
            .execute(&meta("delete", Some(task.revision.into())), &delete)
            .is_err()
    );

    let meta = meta("delete", Some(outdated.revision.into()));
    let deleted = bench.service.execute(&meta, &delete).unwrap();

    assert_eq!(
        deleted.value,
        CommandValue::Deleted {
            kind: ProductEntityKind::Task,
            id: task.id.as_str().into()
        }
    );
    assert!(bench.service.execute(&meta, &delete).unwrap().duplicate);
}

#[test]
fn a_checked_command_is_judged_like_a_real_one_and_leaves_no_trace() {
    let bench = Bench::new();
    let task = bench.create("Task");
    let chat = bench.conversation("c-1", "p-1");
    let trace = || {
        (
            bench.service.tasks_in_project(&task.project_id).unwrap(),
            bench.store.get_conversation(&chat.id).unwrap(),
            bench.events(),
        )
    };
    let before = trace();

    let mut new = NewTask::new(project_id("p-1"), "New");
    new.conversation = Some(chat.id.clone());
    new.depends_on = vec![task.id.clone()];
    let create = ProductCommand::CreateTask(new);
    let created = meta("create", None);
    let deleted = meta("delete", Some(task.revision.into()));
    let delete = change_of(&task, TaskChange::Delete);
    for (meta, command) in [(&created, &create), (&deleted, &delete)] {
        bench.service.check(meta, command).unwrap();
        assert_eq!(trace(), before);
    }
    let itself = change_of(&task, TaskChange::SetDependencies(vec![task.id.clone()]));
    assert_eq!(
        bench.service.check(&deleted, &itself).unwrap_err(),
        bench.service.execute(&deleted, &itself).unwrap_err()
    );
    let mut anonymous = created.clone();
    anonymous.actor = None;
    assert!(bench.service.check(&anonymous, &create).is_err());

    // The key is still free, and the next event has the next number.
    let done = bench.service.execute(&created, &create).unwrap();
    assert!(!done.duplicate);
    assert_eq!(done.events[0].sequence.get(), before.2 as u64 + 1);
}

#[test]
fn a_failure_after_the_change_leaves_no_trace() {
    let bench = Bench::new();
    let task = bench.create("Stays");
    let events = bench.events();
    bench
        .store
        .db()
        .lock()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON product_command_results
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();

    assert!(bench.try_change(&task, title("Lost")).is_err());

    assert_eq!(bench.service.task(&task.id).unwrap(), task);
    assert_eq!(bench.events(), events);
    bench
        .store
        .db()
        .lock()
        .execute_batch("DROP TRIGGER fail")
        .unwrap();
    bench.change(&task, title("Works again"));
}

#[test]
fn one_of_two_concurrent_editors_wins() {
    let bench = Bench::new();
    let task = bench.create("Contended");
    let barrier = Barrier::new(2);

    let results = std::thread::scope(|scope| {
        ["a", "b"]
            .map(|name| {
                let (bench, task, barrier) = (&bench, &task, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    bench.try_change(task, title(name))
                })
            })
            .map(|editor| editor.join().unwrap())
    });

    let stored = bench.service.task(&task.id).unwrap();
    assert_eq!(stored.revision, task.revision.next());
    let (won, lost): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
    assert_eq!(task_of(won.into_iter().next().unwrap().unwrap()), stored);
    assert_stale(lost.into_iter().next().unwrap().unwrap_err(), &stored);
    assert_eq!(bench.events(), 2);
}

#[test]
fn dependencies_stay_within_the_project_and_never_form_a_cycle() {
    let bench = Bench::new();
    let [a, b, c] = ["a", "b", "c"].map(|name| bench.create(name));
    let elsewhere = bench
        .create_with(NewTask::new(project_id("p-2"), "elsewhere"))
        .unwrap();
    let on = |task: &ProductTask| TaskChange::SetDependencies(vec![task.id.clone()]);
    let b = bench.change(&b, on(&a));
    bench.change(&c, on(&b));

    assert_eq!(cycle(bench.try_change(&a, on(&c))), ["a", "c", "b"]);
    for wrong in [&a, &elsewhere] {
        assert!(matches!(
            product_error(bench.try_change(&a, on(wrong))),
            ProductError::InvalidInput { .. }
        ));
    }
    assert_eq!(bench.service.task(&a.id).unwrap(), a);

    for wrong in [elsewhere.id.clone(), TaskId::new("missing").unwrap()] {
        let mut new = NewTask::new(project_id("p-1"), "d");
        new.depends_on = vec![wrong];
        assert!(bench.create_with(new).is_err());
    }
    let mut new = NewTask::new(project_id("p-1"), "d");
    new.depends_on = vec![b.id.clone(), a.id.clone(), b.id.clone()];
    let d = bench.create_with(new).unwrap();
    assert_eq!(d.depends_on.len(), 2);
    assert_eq!(bench.service.task(&d.id).unwrap(), d);
}

#[test]
fn concurrent_dependency_edits_cannot_close_a_cycle() {
    let bench = Bench::new();
    let [a, b] = ["a", "b"].map(|name| bench.create(name));
    let barrier = Barrier::new(2);

    let results = std::thread::scope(|scope| {
        [(&a, &b), (&b, &a)]
            .map(|(task, on)| {
                let (bench, barrier) = (&bench, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    bench.try_change(task, TaskChange::SetDependencies(vec![on.id.clone()]))
                })
            })
            .map(|editor| editor.join().unwrap())
    });

    let (won, lost): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
    assert_eq!(won.len(), 1);
    assert_eq!(cycle(lost.into_iter().next().unwrap()).len(), 2);
}

#[test]
fn a_task_can_start_once_everything_it_depends_on_is_done() {
    let bench = Bench::new();
    let first = bench.create("first");
    let second = bench.create("second");
    let second = bench.change(&second, TaskChange::SetDependencies(vec![first.id.clone()]));
    let readiness_now = || {
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        readiness(&bench.service.task(&second.id).unwrap(), &tasks)
    };
    assert_eq!(readiness_now().waiting_for, std::slice::from_ref(&first.id));
    assert!(!readiness_now().can_start);

    let first = bench.change(&first, status(ProductTaskStatus::Cancelled));
    assert!(!readiness_now().can_start);
    let first = bench.change(&first, status(ProductTaskStatus::InProgress));
    bench.change(&first, status(ProductTaskStatus::Done));

    assert!(readiness_now().waiting_for.is_empty());
    assert!(readiness_now().can_start);
    assert_eq!(bench.service.task(&second.id).unwrap(), second);
    let archived = bench.change(&second, TaskChange::SetArchived(true));
    assert!(!readiness_now().can_start);
    let second = bench.change(&archived, TaskChange::SetArchived(false));
    bench.change(&second, status(ProductTaskStatus::Blocked));
    assert!(!readiness_now().can_start);
}

#[test]
fn a_task_that_became_ready_is_announced_until_the_user_knows() {
    let bench = Bench::new();
    let first = bench.create("first");
    let done = bench.create("done");
    bench.change(&done, status(ProductTaskStatus::Done));
    let new = |depends_on: &[&ProductTask]| NewTask {
        depends_on: depends_on.iter().map(|task| task.id.clone()).collect(),
        ..NewTask::new(project_id("p-1"), "waiting")
    };
    let waiting = bench.create_with(new(&[&first, &done])).unwrap();
    let never_waited = bench.create_with(new(&[&done])).unwrap();
    let now = |task: &ProductTask| bench.service.task(&task.id).unwrap();
    let remind = |task: &ProductTask| {
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        readiness(&now(task), &tasks).remind
    };
    let see = |task: &ProductTask| {
        let command = change_of(task, TaskChange::SeeReady);
        bench
            .service
            .execute(&meta(&unique(), None), &command)
            .unwrap()
    };
    let set_first = |wanted| bench.change(&now(&first), status(wanted));
    assert!(!remind(&never_waited));

    // Seeing a task that waits does not use up its notice.
    assert!(see(&waiting).events.is_empty());
    assert!(!remind(&waiting));
    set_first(ProductTaskStatus::Done);
    assert!(remind(&waiting));
    bench.change(&now(&waiting), title("renamed"));
    let before = now(&waiting);
    assert_eq!(see(&waiting).events.len(), 1);
    assert!(!remind(&waiting));
    assert_eq!(now(&waiting).revision, before.revision);
    assert_eq!(now(&waiting).updated_at, before.updated_at);

    // Once more after it had to wait again, unless the user does not want it.
    set_first(ProductTaskStatus::InProgress);
    set_first(ProductTaskStatus::Done);
    assert!(remind(&waiting));
    bench.change(&now(&waiting), TaskChange::SetReadyReminder(false));
    assert!(!remind(&waiting));
    bench.change(&now(&waiting), TaskChange::SetReadyReminder(true));
    assert!(remind(&waiting));

    // A started task was noticed, also when it goes back.
    bench.change(&now(&waiting), status(ProductTaskStatus::InProgress));
    bench.change(&now(&waiting), status(ProductTaskStatus::Todo));
    assert!(!remind(&waiting));
}

#[test]
fn a_task_started_early_is_announced_only_after_another_wait() {
    let bench = Bench::new();
    let [first, second, other] = ["first", "second", "other"].map(|t| bench.create(t));
    let task = bench.create("waiting");
    let on = |ids: &[&ProductTask]| {
        TaskChange::SetDependencies(ids.iter().map(|task| task.id.clone()).collect())
    };
    bench.change(&task, on(&[&first, &second]));
    let now = |task: &ProductTask| bench.service.task(&task.id).unwrap();
    let remind = || {
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        readiness(&now(&task), &tasks).remind
    };
    let start_early = || {
        let command = change_of(&task, TaskChange::ForgoReadyNotice);
        let meta = meta(&unique(), None);
        bench.service.execute(&meta, &command).unwrap();
    };

    start_early();
    for wanted in [ProductTaskStatus::InProgress, ProductTaskStatus::Todo] {
        bench.change(&now(&task), status(wanted));
    }
    bench.change(&second, status(ProductTaskStatus::Done));
    bench.change(&first, status(ProductTaskStatus::Done));
    assert!(!remind());

    bench.change(&now(&first), status(ProductTaskStatus::Todo));
    bench.change(&now(&first), status(ProductTaskStatus::Done));
    assert!(remind());

    bench.change(&now(&first), status(ProductTaskStatus::Todo));
    start_early();
    bench.change(&now(&task), on(&[&first, &second, &other]));
    bench.change(&now(&first), status(ProductTaskStatus::Done));
    bench.change(&now(&other), status(ProductTaskStatus::Done));
    assert!(remind());
}

#[test]
fn only_an_agent_that_deletes_the_last_open_dependency_makes_news_of_it() {
    let bench = Bench::new();
    let agent = Actor::Agent {
        session: AgentSessionRef::new("s-1").unwrap(),
    };
    for (actor, news) in [(Actor::User, false), (agent, true)] {
        let open = bench.create("open");
        let task = bench.create("waiting");
        bench.change(&task, TaskChange::SetDependencies(vec![open.id.clone()]));
        let mut by = meta(&unique(), Some(open.revision.into()));
        by.actor = Some(actor);
        let command = change_of(&open, TaskChange::Delete);
        bench.service.execute(&by, &command).unwrap();
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        let task = bench.service.task(&task.id).unwrap();
        assert!(readiness(&task, &tasks).can_start);
        assert_eq!(readiness(&task, &tasks).remind, news);
    }
}

#[test]
fn only_an_agent_that_removes_the_last_open_dependency_makes_news_of_it() {
    let bench = Bench::new();
    let open = bench.create("open");
    let agent = Actor::Agent {
        session: AgentSessionRef::new("s-1").unwrap(),
    };
    for (actor, news) in [(Actor::User, false), (agent, true)] {
        let task = bench.create("waiting");
        let task = bench.change(&task, TaskChange::SetDependencies(vec![open.id.clone()]));
        let mut by = meta(&unique(), Some(task.revision.into()));
        by.actor = Some(actor);
        let command = change_of(&task, TaskChange::SetDependencies(Vec::new()));
        let task = task_of(bench.service.execute(&by, &command).unwrap());
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        assert_eq!(readiness(&task, &tasks).remind, news);
    }
}

#[test]
fn what_cannot_be_depended_on_is_known_before_it_is_refused() {
    let bench = Bench::new();
    let [first, second, third, free] =
        ["first", "second", "third", "free"].map(|t| bench.create(t));
    bench.change(&second, TaskChange::SetDependencies(vec![first.id.clone()]));
    bench.change(&third, TaskChange::SetDependencies(vec![second.id.clone()]));
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    let waiting = waiting_tasks(&first.id, &tasks);
    let through = |task: &ProductTask| {
        let next = waiting.get(&task.id)?;
        Some(next.map(|task| task.title.as_str()))
    };
    assert_eq!(through(&second), Some(None));
    assert_eq!(through(&third), Some(Some("second")));
    assert_eq!(through(&free), None);
    for dependency in [&second, &third, &free] {
        let change = TaskChange::SetDependencies(vec![dependency.id.clone()]);
        let refused = bench.service.check(
            &meta(&unique(), Some(first.revision.into())),
            &change_of(&first, change),
        );
        assert_eq!(refused.is_err(), through(dependency).is_some());
    }
}

#[test]
fn dependencies_and_a_blocked_reason_are_the_same_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let open = || {
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        let store = Arc::new(SqliteProductStore::open(&writer).unwrap());
        let bench = Bench {
            service: Arc::new(ProductService::new(store.clone())),
            store,
        };
        (bench, writer)
    };
    let (bench, writer) = open();
    bench
        .store
        .upsert_project(&Project::new(project_id("p-1"), "p-1").unwrap())
        .unwrap();
    let first = bench.create("first");
    let waiting = bench.create("waiting");
    let waiting = bench.change(
        &waiting,
        TaskChange::SetDependencies(vec![first.id.clone()]),
    );
    let blocked = bench.create("blocked");
    let blocked = bench.change(
        &blocked,
        TaskChange::SetStatus {
            status: ProductTaskStatus::Blocked,
            blocked_reason: Some("没有权限".into()),
        },
    );

    drop((bench, writer));
    let (bench, _writer) = open();

    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    assert_eq!(bench.service.task(&waiting.id).unwrap(), waiting);
    assert_eq!(bench.service.task(&blocked.id).unwrap(), blocked);
    assert_eq!(blocked.blocked_reason.as_deref(), Some("没有权限"));
    let waits = readiness(&waiting, &tasks);
    assert!(!waits.can_start);
    assert_eq!(waits.waiting_for, std::slice::from_ref(&first.id));
    let back = bench.try_change(
        &first,
        TaskChange::SetDependencies(vec![waiting.id.clone()]),
    );
    assert_eq!(cycle(back).len(), 2);

    bench.change(&first, status(ProductTaskStatus::Done));
    drop((bench, _writer));
    let (bench, _writer) = open();
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    assert!(readiness(&waiting, &tasks).can_start);
    assert!(readiness(&waiting, &tasks).remind);
}

#[test]
fn a_blocked_reason_exists_only_while_blocked_and_closed_tasks_are_reopened_first() {
    let bench = Bench::new();
    let task = bench.create("Task");
    let blocked = |status| TaskChange::SetStatus {
        status,
        blocked_reason: Some("Waiting for the key".into()),
    };
    assert!(matches!(
        product_error(bench.try_change(&task, blocked(ProductTaskStatus::InProgress))),
        ProductError::InvalidInput { .. }
    ));
    let task = bench.change(&task, blocked(ProductTaskStatus::Blocked));
    assert_eq!(task.blocked_reason.as_deref(), Some("Waiting for the key"));

    let done = bench.change(&task, status(ProductTaskStatus::Done));

    assert_eq!(done.blocked_reason, None);
    for refused in [ProductTaskStatus::Blocked, ProductTaskStatus::Cancelled] {
        assert!(matches!(
            product_error(bench.try_change(&done, status(refused))),
            ProductError::InvalidState { .. }
        ));
    }
    bench.change(&done, status(ProductTaskStatus::Todo));
}

#[test]
fn criteria_keep_their_ids_and_a_new_text_must_be_checked_again() {
    let bench = Bench::new();
    let mut new = NewTask::new(project_id("p-1"), "Task");
    new.completion_criteria = vec!["Tests pass".into(), "Docs updated".into()];
    let task = bench.create_with(new).unwrap();
    let ids = task
        .completion_criteria
        .iter()
        .map(|c| c.id.clone())
        .collect::<Vec<_>>();
    let agent = Actor::Agent {
        session: AgentSessionRef::new("session-1").unwrap(),
    };
    let mut by_agent = meta("check", Some(task.revision.into()));
    by_agent.actor = Some(agent.clone());
    let check = |id: &str| TaskChange::SetCriterionChecked {
        id: id.into(),
        checked: true,
    };
    let edit = |text: &str| TaskChange::EditCriterion {
        id: ids[0].clone(),
        text: text.into(),
    };

    let checked = task_of(
        bench
            .service
            .execute(&by_agent, &change_of(&task, check(&ids[0])))
            .unwrap(),
    );
    assert_eq!(checked.completion_criteria[0].checked_by, Some(agent));
    let again = bench.try_change(&checked, check(&ids[0])).unwrap();
    assert!(again.events.is_empty());
    assert_eq!(task_of(again), checked);

    let checked = bench.change(&checked, check(&ids[1]));
    assert_eq!(checked.status, ProductTaskStatus::Todo);
    let same_text = bench.try_change(&checked, edit(" Tests pass ")).unwrap();
    assert!(same_text.events.is_empty());
    let edited = bench.change(&checked, edit("All tests pass"));
    let kept = edited
        .completion_criteria
        .iter()
        .map(|c| c.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(kept, ids);
    assert_eq!(edited.completion_criteria[0].checked_at, None);
    assert_eq!(edited.completion_criteria[0].checked_by, None);
    assert!(edited.completion_criteria[1].checked_at.is_some());

    let removed = bench.change(&edited, TaskChange::RemoveCriterion { id: ids[0].clone() });
    assert_eq!(removed.completion_criteria, edited.completion_criteria[1..]);
    assert!(matches!(
        product_error(bench.try_change(&removed, check(&ids[0]))),
        ProductError::NotFound { .. }
    ));
    assert_eq!(bench.service.task(&task.id).unwrap(), removed);
}

#[test]
fn progress_happens_as_a_whole_or_not_at_all() {
    let bench = Bench::new();
    let mut new = NewTask::new(project_id("p-1"), "Task");
    new.completion_criteria = vec!["a".into(), "b".into()];
    let task = bench.create_with(new).unwrap();
    let ids: Vec<String> = task
        .completion_criteria
        .iter()
        .map(|c| c.id.clone())
        .collect();
    let progress = |check: &[&String], uncheck: &[&String], status, reason: Option<&str>| {
        TaskChange::SetProgress {
            check: check.iter().map(|id| (*id).clone()).collect(),
            uncheck: uncheck.iter().map(|id| (*id).clone()).collect(),
            status,
            blocked_reason: reason.map(Into::into),
        }
    };
    let done = Some(ProductTaskStatus::Done);

    let all = bench
        .try_change(&task, progress(&[&ids[0], &ids[1]], &[], done, None))
        .unwrap();
    assert_eq!(all.events.len(), 1);
    let finished = task_of(all);
    assert_eq!(finished.revision, task.revision.next());
    assert_eq!(finished.status, ProductTaskStatus::Done);
    assert!(
        finished
            .completion_criteria
            .iter()
            .all(|c| c.checked_at.is_some())
    );

    let blocked = Some(ProductTaskStatus::Blocked);
    let unknown = "unknown".to_owned();
    for refused in [
        progress(&[], &[&ids[0], &unknown], None, None),
        progress(&[&ids[0]], &[&ids[0]], None, None),
        progress(&[], &[&ids[0]], blocked, None),
        progress(&[], &[&ids[0]], None, Some("why")),
        progress(&[], &[&ids[0]], Some(ProductTaskStatus::Todo), Some("why")),
    ] {
        product_error(bench.try_change(&finished, refused));
        assert_eq!(bench.service.task(&task.id).unwrap(), finished);
    }

    let unchecked = bench.change(&finished, progress(&[], &[&ids[0]], None, None));
    assert_eq!(unchecked.status, ProductTaskStatus::Done);
    assert_eq!(unchecked.completion_criteria[0].checked_at, None);
    let again = bench
        .try_change(&unchecked, progress(&[], &[&ids[0]], done, None))
        .unwrap();
    assert!(again.events.is_empty());
}

#[test]
fn editing_touches_only_the_given_fields_and_needs_a_title() {
    let bench = Bench::new();
    let mut new = NewTask::new(project_id("p-1"), " Task ");
    new.description = Some("Details".into());
    new.priority = ProductTaskPriority::Urgent;
    let task = bench.create_with(new).unwrap();
    assert_eq!(task.title, "Task");
    assert_eq!(bench.service.task(&task.id).unwrap(), task);
    assert!(matches!(
        product_error(bench.try_change(&task, title("  "))),
        ProductError::InvalidInput { .. }
    ));

    let tagged = bench.change(
        &task,
        TaskChange::Edit(TaskPatch {
            tags: Some(vec!["ui".into(), " ui".into(), String::new()]),
            ..TaskPatch::default()
        }),
    );
    assert_eq!(tagged.tags, ["ui"]);
    assert_eq!(tagged.description.as_deref(), Some("Details"));

    // Clearing a field and leaving it alone are different commands under one key.
    let meta = meta("clear", Some(tagged.revision.into()));
    let patch = |description| {
        change_of(
            &tagged,
            TaskChange::Edit(TaskPatch {
                description,
                ..TaskPatch::default()
            }),
        )
    };
    let cleared = task_of(bench.service.execute(&meta, &patch(Some(None))).unwrap());
    assert_eq!(cleared.description, None);
    assert!(bench.service.execute(&meta, &patch(None)).is_err());
}

#[test]
fn a_moved_task_changes_place_without_disturbing_the_others() {
    let bench = Bench::new();
    let [a, b, c] = ["a", "b", "c"].map(|name| bench.create(name));
    let order = || {
        let mut tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        tasks.retain(|task| task.status == ProductTaskStatus::Todo);
        tasks.into_iter().map(|task| task.title).collect::<Vec<_>>()
    };
    let after = |task: &ProductTask| TaskChange::Reorder {
        after: Some(task.id.clone()),
    };

    bench.change(&c, TaskChange::Reorder { after: None });
    assert_eq!(order(), ["c", "a", "b"]);
    for task in [&a, &b] {
        assert_eq!(
            &bench.service.task(&task.id).unwrap().revision,
            &task.revision
        );
    }
    let a = bench.change(&a, after(&b));
    assert_eq!(order(), ["c", "b", "a"]);
    assert!(bench.try_change(&a, after(&b)).unwrap().events.is_empty());
    let b = bench.change(&b, status(ProductTaskStatus::InProgress));
    assert!(bench.try_change(&a, after(&b)).is_err());
    bench.change(&b, status(ProductTaskStatus::Todo));
    assert_eq!(order(), ["c", "a", "b"]);
}

#[test]
fn a_conversation_belongs_to_one_task_of_its_project() {
    let bench = Bench::new();
    let [a, b] = ["a", "b"].map(|name| bench.create(name));
    let chat = bench.conversation("chat", "p-1");
    let foreign = bench.conversation("foreign", "p-2");
    let link = |chat: &ProductConversation| TaskChange::LinkConversation(chat.id.clone());
    let unlink = TaskChange::UnlinkConversation(chat.id.clone());

    // Linking changes the conversation and not the task, so it needs no revision.
    let linked = bench
        .service
        .execute(&meta("link", None), &change_of(&a, link(&chat)))
        .unwrap();
    assert_eq!(touched(&linked), [("conversation", "chat", Some(2))]);
    assert_eq!(task_of(linked), a);
    let stored = bench.store.get_conversation(&chat.id).unwrap();
    assert_eq!(stored.task_id, Some(a.id.clone()));
    assert_eq!(stored.revision, chat.revision.next());
    assert_eq!(
        bench.service.conversations_of_task(&a.id).unwrap(),
        [stored]
    );
    assert!(bench.try_change(&a, link(&chat)).unwrap().events.is_empty());

    for refused in [
        bench.try_change(&b, link(&chat)),
        bench.try_change(&b, unlink.clone()),
        bench.try_change(&a, link(&foreign)),
    ] {
        assert!(matches!(
            product_error(refused),
            ProductError::InvalidState { .. }
        ));
    }

    assert!(bench.try_change(&a, unlink.clone()).unwrap().events.len() == 1);
    assert!(bench.try_change(&a, unlink).unwrap().events.is_empty());
    bench.try_change(&b, link(&chat)).unwrap();
    assert!(
        bench
            .service
            .conversations_of_task(&a.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_task_made_from_a_conversation_exists_only_together_with_the_link() {
    let bench = Bench::new();
    let chat = bench.conversation("chat", "p-1");
    let mut new = NewTask::new(project_id("p-1"), "From the chat");
    new.conversation = Some(chat.id.clone());

    let created = bench
        .service
        .execute(
            &meta("make", None),
            &ProductCommand::CreateTask(new.clone()),
        )
        .unwrap();

    let task = task_of(created.clone());
    assert_eq!(
        touched(&created),
        [
            ("task", task.id.as_str(), Some(1)),
            ("conversation", "chat", Some(2))
        ]
    );
    let linked = bench.service.conversations_of_task(&task.id).unwrap();
    assert_eq!(linked[0].id, chat.id);
    assert!(bench.create_with(new).is_err());
    assert_eq!(
        bench.service.tasks_in_project(&project_id("p-1")).unwrap(),
        [task]
    );
}

#[test]
fn deleting_a_task_keeps_what_referred_to_it() {
    let bench = Bench::new();
    let task = bench.create("Deleted");
    let dependent = bench.create("Dependent");
    let dependent = bench.change(
        &dependent,
        TaskChange::SetDependencies(vec![task.id.clone()]),
    );
    let chat = bench.conversation("chat", "p-1");
    bench
        .try_change(&task, TaskChange::LinkConversation(chat.id.clone()))
        .unwrap();
    let chat = bench.store.get_conversation(&chat.id).unwrap();

    let deleted = bench.try_change(&task, TaskChange::Delete).unwrap();

    assert_eq!(
        touched(&deleted),
        [
            ("task", task.id.as_str(), None),
            ("conversation", "chat", Some(chat.revision.get() + 1)),
            (
                "task",
                dependent.id.as_str(),
                Some(dependent.revision.get() + 1)
            ),
        ]
    );
    let logged = bench
        .service
        .events_after(ProductEventSequence::ORIGIN, 500)
        .unwrap();
    assert!(logged.items.ends_with(&deleted.events));

    assert!(bench.service.task(&task.id).is_err());
    assert_eq!(
        bench.store.get_conversation(&chat.id).unwrap(),
        ProductConversation {
            task_id: None,
            revision: chat.revision.next(),
            ..chat
        }
    );
    let kept = bench.service.task(&dependent.id).unwrap();
    assert!(kept.depends_on.is_empty());
    assert_eq!(kept.revision, dependent.revision.next());
}

#[test]
fn an_archived_task_can_only_be_restored_or_deleted() {
    let bench = Bench::new();
    let task = bench.create("Old");
    let archived = bench.change(&task, TaskChange::SetArchived(true));
    assert!(matches!(
        product_error(bench.try_change(&archived, title("New"))),
        ProductError::InvalidState { .. }
    ));
    let chat = bench.conversation("chat", "p-1");
    assert!(
        bench
            .try_change(&archived, TaskChange::LinkConversation(chat.id))
            .is_err()
    );
    let restored = bench.change(&archived, TaskChange::SetArchived(false));
    bench.change(&restored, title("New"));

    let mut project = Project::new(project_id("p-1"), "p-1").unwrap();
    project.archive = ProjectArchiveState::Archived;
    bench.store.upsert_project(&project).unwrap();
    assert!(
        bench
            .create_with(NewTask::new(project_id("p-1"), "Too late"))
            .is_err()
    );
}

#[test]
fn events_are_read_in_pages_across_gaps() {
    let bench = Bench::new();
    let tasks = [0; 5].map(|_| bench.create("Task"));
    bench
        .store
        .db()
        .lock()
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             DELETE FROM product_events WHERE sequence IN (2, 3);
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    let run = WorkflowRunId::new("run-1").unwrap();
    let mut by_workflow = meta("workflow", Some(tasks[4].revision.into()));
    by_workflow.actor = Some(Actor::Workflow { run: run.clone() });
    bench
        .service
        .execute(&by_workflow, &change_of(&tasks[4], title("Renamed")))
        .unwrap();

    let mut cursor = ProductEventSequence::ORIGIN;
    let mut read = Vec::new();
    loop {
        let page = bench.service.events_after(cursor, 2).unwrap();
        assert!(page.items.len() <= 2);
        read.extend(page.items);
        match page.next {
            Some(next) => cursor = next,
            None => break,
        }
    }

    let sequences = read.iter().map(|event| event.sequence.get());
    assert_eq!(sequences.collect::<Vec<_>>(), [1, 4, 5, 6]);
    let last = read.last().unwrap();
    assert_eq!(last.sequence, bench.service.cursor().unwrap());
    assert_eq!(last.entity_id, tasks[4].id.as_str());
    assert_eq!(last.revision, Some(2));
    assert_eq!(last.caused_by_run, Some(run));
    assert!(last.occurred_at.is_some());
    assert!(
        bench
            .service
            .events_after(last.sequence, 2)
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn a_subscriber_gets_every_event_once_and_cannot_hold_up_writers() {
    let bench = Bench::new();
    let before = bench.create("before");
    let _idle = bench.service.subscribe(ProductEventSequence::ORIGIN);
    let mut crashing = bench.service.subscribe(ProductEventSequence::ORIGIN);
    let mut following = bench.service.subscribe(ProductEventSequence::ORIGIN);
    let crashed = std::thread::spawn(move || {
        let _news = crashing.next();
        panic!("subscriber failed");
    });
    let follower = std::thread::spawn(move || {
        let mut read = Vec::new();
        while let Some(news) = following.next() {
            read.extend(news.unwrap().events);
        }
        read
    });
    assert!(crashed.join().is_err());

    for _ in 0..150 {
        bench.create("more");
    }
    bench.change(&before, title("after"));
    let mut late = bench.service.subscribe(ProductEventSequence::new(151));
    let last = late.next().unwrap().unwrap();
    assert_eq!(last.events.len(), 1);
    assert_eq!(last.events[0].entity_id, before.id.as_str());
    let mut everything = bench.service.subscribe(ProductEventSequence::ORIGIN);
    let mut count = 0;
    while count < 152 {
        count += everything.next().unwrap().unwrap().events.len();
    }
    drop((last, bench));

    let read = follower.join().unwrap();
    let numbers = read.iter().map(|event| event.sequence.get());
    assert!(numbers.eq(1..=read.len() as u64));
    assert!(late.next().is_none());
}

#[test]
fn a_waiting_subscriber_does_not_keep_the_home() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
    let store = Arc::new(SqliteProductStore::open(&writer).unwrap());
    store
        .upsert_project(&Project::new(project_id("p-1"), "p-1").unwrap())
        .unwrap();
    let bench = Bench {
        service: Arc::new(ProductService::new(store.clone())),
        store,
    };
    let (seen, was_seen) = std::sync::mpsc::channel();
    let mut subscription = bench.service.subscribe(bench.service.cursor().unwrap());
    let follower = std::thread::spawn(move || {
        while let Some(news) = subscription.next() {
            let tasks = news.unwrap().service.tasks_in_project(&project_id("p-1"));
            seen.send(tasks.unwrap().len()).unwrap();
        }
    });
    bench.create("Task");
    assert_eq!(was_seen.recv().unwrap(), 1);

    drop((bench, writer));
    follower.join().unwrap();

    HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
}

#[test]
fn writers_on_several_connections_wait_for_each_other() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
    let open = || {
        let store = Arc::new(SqliteProductStore::open(&writer).unwrap());
        Bench {
            service: Arc::new(ProductService::new(store.clone())),
            store,
        }
    };
    let benches = [open(), open(), open(), open()];
    benches[0]
        .store
        .upsert_project(&Project::new(project_id("p-1"), "p-1").unwrap())
        .unwrap();

    std::thread::scope(|scope| {
        for bench in &benches {
            scope.spawn(|| {
                for _ in 0..25 {
                    bench.create("Task");
                }
            });
        }
    });

    let tasks = benches[0].service.tasks_in_project(&project_id("p-1"));
    let mut places: Vec<i64> = tasks.unwrap().iter().map(|task| task.sort_order).collect();
    places.dedup();
    assert_eq!(places.len(), 100);
}

#[test]
fn a_command_that_changed_nothing_does_not_act_when_it_is_repeated() {
    let bench = Bench::new();
    let task = bench.create("Task");
    let chat = bench.conversation("chat", "p-1");
    let unlink = change_of(&task, TaskChange::UnlinkConversation(chat.id.clone()));
    let first = bench
        .service
        .execute(&meta("unlink", None), &unlink)
        .unwrap();
    assert!(first.events.is_empty());
    bench
        .try_change(&task, TaskChange::LinkConversation(chat.id.clone()))
        .unwrap();

    let again = bench
        .service
        .execute(&meta("unlink", None), &unlink)
        .unwrap();

    assert!(again.duplicate);
    assert_eq!(
        bench.service.conversations_of_task(&task.id).unwrap().len(),
        1
    );
}

#[test]
fn old_command_results_are_forgotten_and_recent_ones_are_not() {
    let bench = Bench::new();
    let create = |key: &str| {
        let new = NewTask::new(project_id("p-1"), "Task");
        bench
            .service
            .execute(&meta(key, None), &ProductCommand::CreateTask(new))
            .unwrap()
    };
    create("oldest");
    create("second");
    bench
        .store
        .db()
        .lock()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 4094)
             INSERT INTO product_command_results(
               idempotency_key, command_id, event_sequence, result_json
             ) SELECT 'filler-' || i, 'filler', 1, '{}' FROM n;",
        )
        .unwrap();

    create("newest");

    assert!(create("second").duplicate);
    assert!(create("newest").duplicate);
    assert!(!create("oldest").duplicate);
}

#[test]
fn an_unreadable_task_stands_alone_and_can_be_deleted() {
    let bench = Bench::new();
    let [a, broken, c] = ["a", "broken", "c"].map(|name| bench.create(name));
    let broken = bench.change(&broken, TaskChange::SetDependencies(vec![a.id.clone()]));
    let c = bench.change(&c, TaskChange::SetDependencies(vec![broken.id.clone()]));
    bench
        .store
        .db()
        .lock()
        .execute_batch("UPDATE tasks SET completion_criteria_json = '{' WHERE title = 'broken'")
        .unwrap();
    let order = || {
        let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
        tasks.into_iter().map(|task| task.title).collect::<Vec<_>>()
    };
    assert_eq!(order(), ["a", "c"]);
    let unreadable = bench
        .service
        .unreadable_tasks_in_project(&project_id("p-1"))
        .unwrap();
    assert_eq!(unreadable.len(), 1);
    assert_eq!(unreadable[0].id, broken.id.as_str());

    let a = bench.change(
        &a,
        TaskChange::Reorder {
            after: Some(c.id.clone()),
        },
    );
    assert_eq!(order(), ["c", "a"]);
    // Its dependencies still count.
    let closing = TaskChange::SetDependencies(vec![c.id.clone()]);
    assert_eq!(cycle(bench.try_change(&a, closing)), ["a", "c", "broken"]);

    let outdated = ProductTask {
        revision: a.revision.next().next().next(),
        ..broken.clone()
    };
    assert!(bench.try_change(&outdated, TaskChange::Delete).is_err());
    let known = ProductTask {
        revision: unreadable[0].revision,
        ..broken
    };
    bench.try_change(&known, TaskChange::Delete).unwrap();
    assert!(
        bench
            .service
            .unreadable_tasks_in_project(&project_id("p-1"))
            .unwrap()
            .is_empty()
    );
    assert!(bench.service.task(&c.id).unwrap().depends_on.is_empty());
}

#[test]
fn a_change_is_recorded_as_activity_even_if_the_place_keeps_its_number() {
    let bench = Bench::new();
    for name in ["a", "b"] {
        bench.create(name);
    }
    bench
        .store
        .db()
        .lock()
        .execute_batch("UPDATE tasks SET sort_order = 0, updated_at = 1")
        .unwrap();
    // With equal numbers the id decides which one is last.
    let last = bench
        .service
        .tasks_in_project(&project_id("p-1"))
        .unwrap()
        .pop()
        .unwrap();

    let moved = bench
        .try_change(&last, TaskChange::Reorder { after: None })
        .unwrap();

    assert_eq!(moved.events.len(), 1);
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    assert_eq!(tasks[0], task_of(moved));
    assert_eq!(tasks[0].id, last.id);
    assert_eq!(tasks[0].revision, last.revision.next());
    assert!(tasks[0].updated_at > 1);
}

#[test]
fn a_command_without_an_actor_is_refused() {
    let bench = Bench::new();
    let mut meta = meta("nobody", None);
    meta.actor = None;
    let create = ProductCommand::CreateTask(NewTask::new(project_id("p-1"), "Task"));

    let refused = bench.service.execute(&meta, &create);

    assert!(matches!(
        product_error(refused),
        ProductError::InvalidInput { field, .. } if field == "actor"
    ));
    let missing = TaskId::new("missing").unwrap();
    assert!(bench.service.task(&missing).is_err());
    assert_eq!(bench.events(), 0);
}

#[test]
fn several_tasks_are_created_together_or_not_at_all() {
    let bench = Bench::new();
    let before = bench.create("Before");
    let new = |title: &str| NewTask::new(project_id("p-1"), title);
    let mut last = new("Last");
    last.depends_on = vec![before.id.clone()];
    let command = ProductCommand::CreateTasks(vec![new("First"), last.clone()]);
    let key = meta("several", None);
    let outcome = bench.service.execute(&key, &command).unwrap();

    let created: Vec<ProductTask> = outcome.tasks().into_iter().cloned().collect();
    let titles: Vec<&str> = created.iter().map(|task| &*task.title).collect();
    assert_eq!(titles, ["First", "Last"]);
    assert_eq!(created[1].depends_on, std::slice::from_ref(&before.id));
    let stored = || bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    assert_eq!(stored()[1..], created);
    let ids: Vec<_> = outcome
        .events
        .iter()
        .map(|event| &event.entity_id)
        .collect();
    assert_eq!(ids, [created[0].id.as_str(), created[1].id.as_str()]);
    let again = bench.service.execute(&key, &command).unwrap();
    assert!(again.duplicate);
    assert_eq!(again.tasks(), outcome.tasks());
    assert_eq!(stored().len(), 3);

    let events = bench.events();
    let try_create = |new: Vec<NewTask>| {
        let command = ProductCommand::CreateTasks(new);
        bench.service.execute(&meta(&unique(), None), &command)
    };
    last.depends_on = vec![TaskId::new("missing").unwrap()];
    try_create(vec![new("Good"), last]).unwrap_err();
    let mut long = new("Long");
    long.description = Some("x".repeat(NEW_TASKS_MAX_CHARS - 5));
    for refused in [
        Vec::new(),
        vec![new("One"); NEW_TASKS_MAX + 1],
        vec![long.clone(), new("Two")],
    ] {
        assert!(matches!(
            product_error(try_create(refused)),
            ProductError::InvalidInput { field, .. } if field == "tasks"
        ));
    }
    assert_eq!((stored().len(), bench.events()), (3, events));
    try_create(vec![long, new("2")]).unwrap();
}
