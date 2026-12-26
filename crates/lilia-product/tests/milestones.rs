use std::sync::{Arc, Barrier};

use ProductMilestoneStatus::{Active, Cancelled, Completed, Planned};
use lilia_contracts::{
    Actor, AssetContent, AssetUsage, ConversationId, DesignPrinciple, ExpectedRevision,
    IdempotencyKey, LocalDate, MilestoneId, MilestoneNote, ProductCommandMeta, ProductConversation,
    ProductEntity, ProductError, ProductEventSequence, ProductMilestone, ProductMilestoneStatus,
    ProductTask, ProductTaskStatus, Project, ProjectArchiveState, ProjectAsset, ProjectId, TaskId,
    default_workspace_project_id,
};
use lilia_product::{
    AssetChange, CommandError, CommandOutcome, CommandResult, MILESTONE_NOTE_MAX_CHARS,
    MilestoneChange, MilestoneOverview, MilestonePatch, NewAsset, NewMilestone, NewMilestoneNote,
    NewTask, NoteState, ProductCommand, ProductService, TaskChange, TaskCounts, milestone_prompt,
    note_basis, note_state, tasks_to_add,
};
use lilia_storage::{HomeWriter, LiliaDataPaths, SqliteProductStore, WriterRole};

struct Bench {
    store: Arc<SqliteProductStore>,
    service: ProductService,
}

fn project_id(id: &str) -> ProjectId {
    ProjectId::new(id).unwrap()
}

fn date(text: &str) -> LocalDate {
    text.parse().unwrap()
}

fn status(status: ProductMilestoneStatus) -> MilestoneChange {
    MilestoneChange::SetStatus {
        status,
        despite_unfinished: false,
    }
}

fn after(milestone: Option<&ProductMilestone>) -> MilestoneChange {
    MilestoneChange::Reorder {
        after: milestone.map(|milestone| milestone.id.clone()),
    }
}

fn into(milestone: &ProductMilestone) -> TaskChange {
    TaskChange::SetMilestone(Some(milestone.id.clone()))
}

fn task_status(status: ProductTaskStatus) -> TaskChange {
    TaskChange::SetStatus {
        status,
        blocked_reason: None,
    }
}

fn milestone_of(outcome: &CommandOutcome) -> ProductMilestone {
    outcome.milestone().expect("a milestone").clone()
}

fn product_error<T: std::fmt::Debug>(result: Result<T, CommandError>) -> ProductError {
    match result.unwrap_err() {
        CommandError::Product(error) => error,
        error => panic!("{error}"),
    }
}

impl Bench {
    fn new() -> Self {
        Self::on(Arc::new(SqliteProductStore::open_in_memory().unwrap()))
    }

    fn on(store: Arc<SqliteProductStore>) -> Self {
        for id in ["p-1", "p-2"] {
            store
                .upsert_project(&Project::new(project_id(id), id).unwrap())
                .unwrap();
        }
        Self {
            service: ProductService::new(store.clone()),
            store,
        }
    }

    fn execute(
        &self,
        command: ProductCommand,
        expected: Option<ExpectedRevision>,
    ) -> CommandResult {
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.expected_revision = expected;
        meta.actor = Some(Actor::User);
        self.service.execute(&meta, &command)
    }

    fn milestone(&self, title: &str) -> ProductMilestone {
        self.milestone_in("p-1", title)
    }

    fn milestone_in(&self, project: &str, title: &str) -> ProductMilestone {
        let new = NewMilestone::new(project_id(project), title);
        milestone_of(
            &self
                .execute(ProductCommand::CreateMilestone(new), None)
                .unwrap(),
        )
    }

    fn try_change(&self, milestone: &ProductMilestone, change: MilestoneChange) -> CommandResult {
        let id = milestone.id.clone();
        self.execute(
            ProductCommand::ChangeMilestone { id, change },
            Some(milestone.revision.into()),
        )
    }

    fn change(&self, milestone: &ProductMilestone, change: MilestoneChange) -> ProductMilestone {
        milestone_of(&self.try_change(milestone, change).unwrap())
    }

    fn task(&self, title: &str) -> ProductTask {
        let new = NewTask::new(project_id("p-1"), title);
        let outcome = self.execute(ProductCommand::CreateTask(new), None).unwrap();
        outcome.task().unwrap().clone()
    }

    fn try_change_task(&self, task: &ProductTask, change: TaskChange) -> CommandResult {
        let id = task.id.clone();
        self.execute(
            ProductCommand::ChangeTask { id, change },
            Some(task.revision.into()),
        )
    }

    fn change_task(&self, task: &ProductTask, change: TaskChange) -> ProductTask {
        let outcome = self.try_change_task(task, change).unwrap();
        outcome.task().unwrap().clone()
    }

    fn principle(&self, title: &str) -> ProjectAsset {
        let content = DesignPrinciple {
            title: title.into(),
            text: "text".into(),
            ..DesignPrinciple::default()
        };
        let new = NewAsset {
            project_id: project_id("p-1"),
            content: AssetContent::DesignPrinciple(content),
            usage: AssetUsage::WithTask,
        };
        let made = self.execute(ProductCommand::CreateAsset(new), None);
        made.unwrap().asset().unwrap().clone()
    }

    fn task_in(&self, milestone: &ProductMilestone, title: &str) -> ProductTask {
        self.change_task(&self.task(title), into(milestone))
    }

    fn milestones(&self) -> Vec<ProductMilestone> {
        self.service
            .milestones_in_project(&project_id("p-1"))
            .unwrap()
    }

    fn titles(&self) -> Vec<String> {
        self.milestones().into_iter().map(|one| one.title).collect()
    }

    fn overview(&self, milestone: &ProductMilestone, today: &str) -> MilestoneOverview {
        self.service
            .milestone_overviews(&project_id("p-1"), date(today))
            .unwrap()
            .into_iter()
            .find(|one| one.milestone.id == milestone.id)
            .unwrap()
    }

    /// A note written from what is stored now.
    fn note(&self, milestone: &ProductMilestone, text: &str) -> NewMilestoneNote {
        let conversation = ConversationId::new("chat").unwrap();
        if self.store.get_conversation(&conversation).is_err() {
            let project = milestone.project_id.clone();
            let chat = ProductConversation::new(conversation.clone(), project, "Chat").unwrap();
            self.store.create_conversation(chat).unwrap();
        }
        let milestones = self.service.milestones_in_project(&milestone.project_id);
        let mut milestones = milestones.unwrap().into_iter();
        let current = milestones.find(|one| one.id == milestone.id).unwrap();
        let tasks = self.service.tasks_in_project(&milestone.project_id);
        NewMilestoneNote {
            milestone_id: milestone.id.clone(),
            text: text.into(),
            basis: note_basis(&current, &tasks.unwrap()),
            conversation,
        }
    }

    fn save(&self, note: NewMilestoneNote) -> CommandResult {
        self.execute(ProductCommand::SaveMilestoneNote(note), None)
    }

    fn notes(&self, project: &ProjectId) -> Vec<MilestoneNote> {
        self.service.milestone_notes(project).unwrap()
    }

    /// Of the only milestone with a note.
    fn note_state(&self, project: &ProjectId) -> NoteState {
        let note = &self.notes(project)[0];
        let milestones = self.service.milestones_in_project(project).unwrap();
        let milestone = milestones.iter().find(|one| one.id == note.milestone_id);
        let tasks = self.service.tasks_in_project(project).unwrap();
        note_state(note, milestone.unwrap(), &tasks)
    }

    fn events(&self) -> usize {
        let all = self.service.events_after(ProductEventSequence::ORIGIN, 500);
        all.unwrap().items.len()
    }
}

#[test]
fn a_milestone_keeps_what_was_edited_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let open = || {
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        (Arc::new(SqliteProductStore::open(&writer).unwrap()), writer)
    };
    let (store, writer) = open();
    let bench = Bench::on(store);
    let mut new = NewMilestone::new(project_id("p-1"), " First ");
    new.description = Some("  ".into());
    new.start_date = Some(date("2026-01-01"));
    let first = milestone_of(
        &bench
            .execute(ProductCommand::CreateMilestone(new), None)
            .unwrap(),
    );
    assert_eq!((&*first.title, &first.description), ("First", &None));
    assert_eq!(first.status, Planned);
    let edited = bench.change(
        &first,
        MilestoneChange::Edit(MilestonePatch {
            description: Some(Some("Why".into())),
            due_date: Some(Some(date("2026-02-01"))),
            ..MilestonePatch::default()
        }),
    );
    assert_eq!(edited.start_date, first.start_date);
    let last = bench.milestone("Last");
    let last = bench.change(&last, after(None));
    let task = bench.task_in(&edited, "Task");

    drop((bench, writer));
    let (store, _writer) = open();
    let service = ProductService::new(store);
    let stored = service.milestones_in_project(&project_id("p-1")).unwrap();
    assert_eq!(stored[0], last);
    assert_eq!(stored[1].id, edited.id);
    assert_eq!(stored[1].revision, edited.revision);
    assert_eq!(stored[1].description.as_deref(), Some("Why"));
    assert_eq!(stored[1].due_date, Some(date("2026-02-01")));
    assert_eq!(service.task(&task.id).unwrap().milestone_id, Some(first.id));
}

#[test]
fn a_milestone_cannot_end_before_it_starts() {
    let bench = Bench::new();
    let refused = |result: CommandResult| {
        let ProductError::InvalidInput { field, message } = product_error(result) else {
            panic!("another error");
        };
        assert_eq!(field, "due_date");
        assert!(message.contains("2026-01-31") && message.contains("2026-02-01"));
    };
    let mut new = NewMilestone::new(project_id("p-1"), "One");
    new.start_date = Some(date("2026-02-01"));
    new.due_date = Some(date("2026-01-31"));
    refused(bench.execute(ProductCommand::CreateMilestone(new.clone()), None));
    new.due_date = new.start_date;
    let one = milestone_of(
        &bench
            .execute(ProductCommand::CreateMilestone(new), None)
            .unwrap(),
    );
    let due = |date| MilestonePatch {
        due_date: Some(date),
        ..MilestonePatch::default()
    };
    refused(bench.try_change(&one, MilestoneChange::Edit(due(Some(date("2026-01-31"))))));
    assert_eq!(bench.milestones(), std::slice::from_ref(&one));
    let one = bench.change(&one, MilestoneChange::Edit(due(None)));
    assert_eq!(one.due_date, None);
}

#[test]
fn a_stale_change_writes_nothing_and_returns_the_current_milestone() {
    let bench = Bench::new();
    let read = bench.milestone("First");
    let current = bench.change(&read, status(Active));
    let events = bench.events();
    for change in [
        status(Cancelled),
        after(None),
        MilestoneChange::Delete,
        MilestoneChange::Edit(MilestonePatch::default()),
    ] {
        let stale = bench.try_change(&read, change).unwrap_err();
        assert_eq!(stale.current_milestone(), Some(&current));
        assert_eq!(stale.current_task(), None);
    }
    let id = read.id.clone();
    let change = MilestoneChange::Delete;
    let unnamed = bench.execute(ProductCommand::ChangeMilestone { id, change }, None);
    assert!(matches!(
        product_error(unnamed),
        ProductError::InvalidInput { .. }
    ));
    assert_eq!(bench.events(), events);

    let same = bench.try_change(&current, status(Active)).unwrap();
    assert_eq!((same.events.len(), milestone_of(&same)), (0, current));
}

#[test]
fn a_moved_milestone_changes_place_without_disturbing_the_others() {
    let bench = Bench::new();
    let elsewhere = bench.milestone_in("p-2", "Elsewhere");
    let [a, b, c] = ["A", "B", "C"].map(|title| bench.milestone(title));
    let b = bench.change(&b, status(Cancelled));
    let a = bench.change(&a, after(Some(&c)));
    assert_eq!(bench.titles(), ["B", "C", "A"]);
    let c = bench.change(&c, after(None));
    assert_eq!(bench.titles(), ["C", "B", "A"]);
    assert_eq!(bench.milestones()[1].revision, b.revision);
    bench.milestone("D");
    assert_eq!(bench.titles(), ["C", "B", "A", "D"]);

    assert!(bench.try_change(&c, after(None)).unwrap().events.is_empty());
    for wrong in [&elsewhere, &a] {
        let refused = bench.try_change(&a, after(Some(wrong)));
        assert!(matches!(
            product_error(refused),
            ProductError::InvalidInput { .. }
        ));
    }
}

#[test]
fn only_the_user_completes_a_milestone_and_its_tasks_stay_as_they_are() {
    let bench = Bench::new();
    let milestone = bench.milestone("Release");
    let done = bench.task_in(&milestone, "Done");
    bench.change_task(&done, task_status(ProductTaskStatus::Done));
    assert_eq!(bench.milestones(), std::slice::from_ref(&milestone));
    assert!(bench.overview(&milestone, "2026-01-01").can_complete);

    let open = bench.task_in(&milestone, "Open");
    let given_up = bench.task_in(&milestone, "Given up");
    bench.change_task(&given_up, task_status(ProductTaskStatus::Cancelled));
    match bench.try_change(&milestone, status(Completed)).unwrap_err() {
        CommandError::UnfinishedTasks { tasks } => {
            assert_eq!(tasks.len(), 1);
            assert_eq!((&tasks[0].id, &*tasks[0].title), (&open.id, "Open"));
        }
        error => panic!("{error}"),
    }
    let anyway = MilestoneChange::SetStatus {
        status: Completed,
        despite_unfinished: true,
    };
    let outcome = bench.try_change(&milestone, anyway).unwrap();
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(bench.service.task(&open.id).unwrap(), open);
    let completed = milestone_of(&outcome);
    assert_eq!(completed.status, Completed);
    assert!(!bench.overview(&completed, "2026-01-01").can_complete);

    let refused = bench.try_change(&completed, status(Cancelled));
    assert!(matches!(
        product_error(refused),
        ProductError::InvalidState { .. }
    ));
    let reopened = bench.change(&completed, status(Active));
    let cancelled = bench.change(&reopened, status(Cancelled));
    assert_eq!(bench.change(&cancelled, status(Planned)).status, Planned);
    assert_eq!(bench.service.task(&open.id).unwrap(), open);
}

#[test]
fn a_task_belongs_to_one_open_milestone_of_its_project() {
    let bench = Bench::new();
    let (one, two) = (bench.milestone("One"), bench.milestone("Two"));
    let elsewhere = bench.milestone_in("p-2", "Elsewhere");
    let closed = bench.change(&bench.milestone("Closed"), status(Cancelled));
    let mut missing = one.clone();
    missing.id = MilestoneId::new("missing").unwrap();
    let task = bench.task_in(&one, "Task");
    let events = bench.events();
    for (wrong, is_expected) in [
        (
            &elsewhere,
            (|e| matches!(e, ProductError::InvalidInput { .. })) as fn(&_) -> bool,
        ),
        (&closed, |e| matches!(e, ProductError::InvalidState { .. })),
        (&missing, |e| matches!(e, ProductError::NotFound { .. })),
    ] {
        let changed = product_error(bench.try_change_task(&task, into(wrong)));
        assert!(is_expected(&changed), "{changed}");
        let mut new = NewTask::new(project_id("p-1"), "New");
        new.milestone_id = Some(wrong.id.clone());
        let created = product_error(bench.execute(ProductCommand::CreateTask(new), None));
        assert!(is_expected(&created), "{created}");
    }
    assert_eq!(bench.events(), events);

    let task = bench.change_task(&task, into(&two));
    assert_eq!(bench.overview(&one, "2026-01-01").progress.counts, None);
    let two = bench.change(
        &two,
        MilestoneChange::SetStatus {
            status: Completed,
            despite_unfinished: true,
        },
    );
    // It stays in the closed one until it is taken out.
    let same = bench.try_change_task(&task, into(&two)).unwrap();
    assert!(same.events.is_empty());
    let task = bench.change_task(&task, TaskChange::SetMilestone(None));
    assert_eq!(task.milestone_id, None);
}

#[test]
fn deleting_a_milestone_only_unlinks_its_tasks() {
    let bench = Bench::new();
    let (gone, kept) = (bench.milestone("Gone"), bench.milestone("Kept"));
    let inside = bench.task_in(&gone, "Inside");
    let archived = bench.task_in(&gone, "Archived");
    let archived = bench.change_task(&archived, TaskChange::SetArchived(true));
    let other = bench.task_in(&kept, "Other");

    let outcome = bench.try_change(&gone, MilestoneChange::Delete).unwrap();

    let mut touched: Vec<_> = outcome.events.iter().map(|e| &*e.entity_id).collect();
    assert_eq!(touched.remove(0), gone.id.as_str());
    let mut unlinked = [inside.id.as_str(), archived.id.as_str()];
    unlinked.sort_unstable();
    assert_eq!(touched, unlinked);
    for before in [inside, archived] {
        let mut expected = before.clone();
        expected.milestone_id = None;
        expected.revision = before.revision.next();
        assert_eq!(bench.service.task(&before.id).unwrap(), expected);
    }
    assert_eq!(bench.service.task(&other.id).unwrap(), other);
    assert_eq!(bench.milestones(), [kept]);
}

#[test]
fn a_task_never_points_to_a_milestone_deleted_at_the_same_time() {
    for _ in 0..20 {
        let bench = Bench::new();
        let milestone = bench.milestone("Milestone");
        let task = bench.task("Task");
        let start = Barrier::new(2);
        let (linked, deleted) = std::thread::scope(|scope| {
            let link = scope.spawn(|| {
                start.wait();
                bench.try_change_task(&task, into(&milestone))
            });
            start.wait();
            let deleted = bench.try_change(&milestone, MilestoneChange::Delete);
            (link.join().unwrap(), deleted)
        });
        deleted.unwrap();
        if let Err(error) = linked {
            let error = product_error::<()>(Err(error));
            assert!(matches!(error, ProductError::NotFound { .. }));
        }
        assert_eq!(bench.service.task(&task.id).unwrap().milestone_id, None);
    }
}

#[test]
fn one_of_two_concurrent_editors_wins() {
    let bench = Bench::new();
    let milestone = bench.milestone("Milestone");
    let start = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let edits = [Active, Cancelled].map(|next| {
            let (bench, milestone, start) = (&bench, &milestone, &start);
            scope.spawn(move || {
                start.wait();
                bench.try_change(milestone, status(next))
            })
        });
        edits.map(|edit| edit.join().unwrap())
    });
    let (won, lost): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
    let stored = &bench.milestones()[0];
    assert_eq!(&milestone_of(won[0].as_ref().unwrap()), stored);
    assert_eq!(
        lost[0].as_ref().unwrap_err().current_milestone(),
        Some(stored)
    );
}

#[test]
fn progress_and_risks_follow_from_the_tasks_and_the_date() {
    let bench = Bench::new();
    let milestone = bench.milestone("Release");
    let due = MilestonePatch {
        due_date: Some(Some(date("2026-02-28"))),
        ..MilestonePatch::default()
    };
    let milestone = bench.change(&milestone, MilestoneChange::Edit(due));
    let look = || bench.overview(&milestone, "2026-02-28");
    let empty = look();
    assert_eq!((empty.progress.counts, empty.can_complete), (None, false));
    let cancelled = bench.task_in(&milestone, "Cancelled");
    bench.change_task(&cancelled, task_status(ProductTaskStatus::Cancelled));
    assert_eq!(look(), empty);

    let outside = bench.task("Outside");
    let blocked = bench.task_in(&milestone, "Blocked");
    let blocked = bench.change_task(&blocked, task_status(ProductTaskStatus::Blocked));
    let waiting = bench.task_in(&milestone, "Waiting");
    let depends = TaskChange::SetDependencies(vec![outside.id.clone()]);
    let waiting = bench.change_task(&waiting, depends);
    let done = bench.task_in(&milestone, "Done");
    let done = bench.change_task(&done, task_status(ProductTaskStatus::Done));
    let shown = look();
    let counts = |done, total| Some(TaskCounts { done, total });
    assert_eq!(shown.progress.counts, counts(1, 3));
    let ids = |tasks: &[&ProductTask]| -> Vec<TaskId> {
        tasks.iter().map(|task| task.id.clone()).collect()
    };
    assert_eq!(shown.progress.blocked, ids(&[&blocked]));
    assert_eq!(shown.progress.waiting, ids(&[&waiting]));

    // Out of sight is neither done nor given up.
    bench.change_task(&done, TaskChange::SetArchived(true));
    let waiting = bench.change_task(&waiting, TaskChange::SetArchived(true));
    assert_eq!(look().progress.counts, counts(1, 3));
    assert_eq!(look().progress.waiting, ids(&[&waiting]));

    let days = |today| bench.overview(&milestone, today).overdue_days;
    assert_eq!(days("2026-02-27"), None);
    assert_eq!(days("2026-02-28"), None);
    assert_eq!(days("2026-03-01"), Some(1));
    bench.change(&milestone, status(Cancelled));
    assert_eq!(days("2026-03-01"), None);
}

#[test]
fn what_belongs_to_a_deleted_project_stays_together() {
    let bench = Bench::new();
    let milestone = bench.milestone("Milestone");
    let task = bench.task_in(&milestone, "Task");
    let second = bench.milestone("Second");
    let elsewhere = bench.milestone_in("p-2", "Elsewhere");
    let home = default_workspace_project_id();
    bench.store.ensure_default_workspace_project(None).unwrap();
    let at_home = ["A", "B"].map(|title| bench.milestone_in(home.as_str(), title));

    bench.store.delete_project(&project_id("p-1")).unwrap();

    let mut moved = bench.service.milestones_in_project(&home).unwrap();
    let ids: Vec<_> = moved.iter().map(|one| &one.id).collect();
    let [a, b] = &at_home;
    assert_eq!(ids, [&a.id, &b.id, &milestone.id, &second.id]);
    assert_eq!(moved[..2], at_home);
    moved.drain(..2);
    assert_eq!((&moved[0].id, &moved[0].project_id), (&milestone.id, &home));
    assert_eq!(moved[0].revision, milestone.revision.next());
    let task = bench.service.task(&task.id).unwrap();
    assert_eq!(task.project_id, home);
    assert_eq!(task.milestone_id, Some(milestone.id));
    // Both can be changed as before.
    let task = bench.change_task(&task, TaskChange::SetMilestone(None));
    bench.change_task(&task, into(&moved[0]));
    let other = bench.service.milestones_in_project(&project_id("p-2"));
    assert_eq!(other.unwrap(), [elsewhere]);
}

#[test]
fn an_unreadable_milestone_stands_alone() {
    let bench = Bench::new();
    let [_, unknown, _] = ["a", "unknown", "c"].map(|title| bench.milestone(title));
    bench.milestone_in("p-2", "garbled");
    bench.milestone_in("p-2", "whole");
    let payloads = || {
        let db = bench.store.db();
        let db = db.lock();
        let read = "SELECT payload_json FROM product_entities WHERE payload_json LIKE '%later%'";
        db.query_row(read, [], |row| row.get::<_, String>(0))
            .unwrap()
    };
    bench
        .store
        .db()
        .lock()
        .execute_batch(
            "UPDATE product_entities SET payload_json = '{' WHERE payload_json LIKE '%garbled%';
             UPDATE product_entities SET payload_json =
               json_set(payload_json, '$.value.status', 'later')
             WHERE payload_json LIKE '%unknown%'",
        )
        .unwrap();
    assert_eq!(bench.titles(), ["a", "c"]);
    let other = bench.service.milestones_in_project(&project_id("p-2"));
    let other: Vec<_> = other.unwrap().into_iter().map(|one| one.title).collect();
    assert_eq!(other, ["whole"]);

    bench.store.delete_project(&project_id("p-1")).unwrap();
    let home = default_workspace_project_id();
    let moved = bench.service.milestones_in_project(&home).unwrap();
    assert_eq!(moved.len(), 2);
    // It can be read again where the others are, once this version knows its status.
    let readable = payloads().replace("later", "active");
    let back: ProductEntity = serde_json::from_str(&readable).unwrap();
    let ProductEntity::Milestone(back) = back else {
        panic!("{back:?}")
    };
    assert_eq!((&back.id, &back.project_id), (&unknown.id, &home));
    assert_eq!(back.revision, unknown.revision.next());
    bench.store.delete_project(&project_id("p-2")).unwrap();
}

#[test]
fn an_archived_project_takes_no_new_milestones() {
    let bench = Bench::new();
    let mut project = bench.store.get_project(&project_id("p-1")).unwrap();
    project.archive = ProjectArchiveState::Archived;
    bench.store.upsert_project(&project).unwrap();
    let new = |project| ProductCommand::CreateMilestone(NewMilestone::new(project, "New"));
    let refused = bench.execute(new(project_id("p-1")), None);
    assert!(matches!(
        product_error(refused),
        ProductError::InvalidState { .. }
    ));
    let nowhere = bench.execute(new(project_id("p-3")), None);
    assert!(matches!(
        product_error(nowhere),
        ProductError::NotFound { .. }
    ));
}

#[test]
fn the_picker_offers_tasks_that_can_come_in() {
    let bench = Bench::new();
    let (one, two) = (bench.milestone("One"), bench.milestone("Two"));
    bench.task_in(&one, "Inside");
    bench.task_in(&two, "In another");
    bench.task("Free");
    bench.change_task(&bench.task("Archived"), TaskChange::SetArchived(true));
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    let offered: Vec<&str> = tasks_to_add(&one.id, &tasks)
        .iter()
        .map(|t| &*t.title)
        .collect();
    assert_eq!(offered, ["In another", "Free"]);
}

#[test]
fn the_prompt_says_what_is_planned_and_what_already_exists() {
    let bench = Bench::new();
    let milestone = bench.milestone("首个\n版本");
    let request =
        "把里程碑“首个 版本”拆成可以分别完成的任务，放进这个里程碑，并写明每项的完成条件。";
    assert_eq!(milestone_prompt(&milestone, &[]), request);

    let edit = MilestonePatch {
        description: Some(Some("能安装，\n能更新。".into())),
        start_date: Some(Some(date("2026-01-01"))),
        due_date: Some(Some(date("2026-02-01"))),
        ..MilestonePatch::default()
    };
    let milestone = bench.change(&milestone, MilestoneChange::Edit(edit));
    let done = bench.task_in(&milestone, "安装包");
    bench.change_task(&done, task_status(ProductTaskStatus::Done));
    bench.task_in(&milestone, "更新");
    bench.task("无关");
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    let text = milestone_prompt(&milestone, &tasks);
    let parts: Vec<&str> = text.split("\n\n").collect();
    assert_eq!(
        parts[..3],
        [
            request,
            "能安装，\n能更新。",
            "日期：2026-01-01 至 2026-02-01"
        ]
    );
    let mut lines: Vec<&str> = parts[3].lines().collect();
    assert_eq!(lines.remove(0), "已有任务：");
    lines.sort_unstable();
    assert_eq!(lines, ["- 安装包（已完成）", "- 更新（待开始）"]);
}

#[test]
fn the_prompt_stays_short_and_hides_nothing() {
    let bench = Bench::new();
    let milestone = bench.milestone("首\u{202e}个\u{200b}版本⚠\u{fe0f}");
    let edit = MilestonePatch {
        description: Some(Some("能\u{e0041}安装".into())),
        ..MilestonePatch::default()
    };
    let milestone = bench.change(&milestone, MilestoneChange::Edit(edit));
    for index in 0..21 {
        bench.task_in(&milestone, &format!("任务\u{2066} {index}"));
    }
    let tasks = bench.service.tasks_in_project(&project_id("p-1")).unwrap();
    let text = milestone_prompt(&milestone, &tasks);
    assert!(text.starts_with("把里程碑“首个版本⚠\u{fe0f}”拆成"));
    assert!(text.contains("\n\n能安装\n\n"));
    let lines: Vec<&str> = text.lines().filter(|line| line.contains("任务 ")).collect();
    assert_eq!(lines.len(), 20);
    assert!(lines[0].starts_with("- 任务 "));
    assert!(text.ends_with("\n等 21 个"));
}

#[test]
fn a_milestone_keeps_its_last_note_and_stays_as_it_is() {
    let bench = Bench::new();
    let project = project_id("p-1");
    let milestone = bench.milestone("Release");
    let task = bench.task_in(&milestone, "Inside");
    bench.task("Outside");

    let saved = bench.save(bench.note(&milestone, "  First  ")).unwrap();

    assert_eq!(milestone_of(&saved), milestone);
    assert_eq!(saved.events.len(), 1);
    assert_eq!(bench.milestones(), std::slice::from_ref(&milestone));
    assert_eq!(bench.service.task(&task.id).unwrap(), task);
    let notes = bench.notes(&project);
    assert_eq!(notes[0].text, "First");
    assert_eq!(notes[0].conversation_id.as_str(), "chat");
    let based_on = &notes[0].tasks;
    assert_eq!(based_on.len(), 1);
    assert_eq!((&based_on[0].id, &*based_on[0].title), (&task.id, "Inside"));

    bench.save(bench.note(&milestone, "Second")).unwrap();
    let texts: Vec<_> = bench.notes(&project).into_iter().map(|n| n.text).collect();
    assert_eq!(texts, ["Second"]);
    assert!(bench.notes(&project_id("p-2")).is_empty());

    let fits = "x".repeat(MILESTONE_NOTE_MAX_CHARS);
    for wrong in [String::from(" "), format!("{fits}x")] {
        assert!(matches!(
            product_error(bench.save(bench.note(&milestone, &wrong))),
            ProductError::InvalidInput { field, .. } if field == "text"
        ));
    }
    let elsewhere = bench.milestone_in("p-2", "Elsewhere");
    let foreign = bench.note(&elsewhere, "From another project");
    assert!(matches!(
        product_error(bench.save(foreign)),
        ProductError::InvalidInput { field, .. } if field == "conversation"
    ));
    assert_eq!(bench.notes(&project)[0].text, "Second");
    bench.save(bench.note(&milestone, &fits)).unwrap();
}

#[test]
fn a_note_is_only_saved_for_what_its_author_read() {
    let bench = Bench::new();
    let milestone = bench.milestone("Release");
    let task = bench.task_in(&milestone, "Task");
    let note = bench.note(&milestone, "Read before");
    let task = bench.change_task(&task, task_status(ProductTaskStatus::Done));
    assert_eq!(bench.save(note), Err(CommandError::NoteOutdated));
    assert!(bench.notes(&project_id("p-1")).is_empty());

    let note = bench.note(&milestone, "Read before");
    bench.change(&milestone, status(Active));
    assert_eq!(bench.save(note), Err(CommandError::NoteOutdated));

    // The same call again gets its first answer, whatever happened since.
    let command = ProductCommand::SaveMilestoneNote(bench.note(&milestone, "Read now"));
    let key = IdempotencyKey::new("call").unwrap();
    let mut meta = ProductCommandMeta::create("call", key).unwrap();
    meta.actor = Some(Actor::User);
    let first = bench.service.execute(&meta, &command).unwrap();
    bench.change_task(&task, TaskChange::SetMilestone(None));
    let again = bench.service.execute(&meta, &command).unwrap();
    assert!(again.duplicate);
    assert_eq!(again.value, first.value);
}

#[test]
fn a_note_is_outdated_once_its_tasks_or_its_milestone_change_but_not_by_their_order() {
    let bench = Bench::new();
    let project = project_id("p-1");
    let (other, milestone) = (bench.milestone("Other"), bench.milestone("Release"));
    let first = bench.task_in(&milestone, "First");
    let second = bench.task_in(&milestone, "Second");
    let write = || bench.save(bench.note(&milestone, "Note")).unwrap();
    write();

    let second = bench.change_task(&second, TaskChange::Reorder { after: None });
    let second = bench.change_task(
        &second,
        TaskChange::SetReadyReminder(!second.remind_when_ready),
    );
    let rule = bench.principle("Rule");
    let second = bench.change_task(&second, TaskChange::SetPrinciples(vec![rule.id.clone()]));
    let change = AssetChange::Delete;
    let forget = ProductCommand::ChangeAsset {
        id: rule.id,
        change,
    };
    bench.execute(forget, Some(rule.revision.into())).unwrap();
    let mut tasks = bench.service.tasks_in_project(&project).unwrap();
    tasks.retain(|task| task.id == second.id);
    let second = tasks.remove(0);
    let milestone = bench.change(&milestone, after(None));
    bench.change(&other, status(Active));
    let outside = bench.task("Outside");
    assert_eq!(bench.note_state(&project), NoteState::Current);

    let read_before = bench.note(&milestone, "Read before the order changed");
    let second = bench.change_task(&second, TaskChange::Reorder { after: None });
    bench.save(read_before).unwrap();
    // An archived task goes on counting for the progress.
    let second = bench.change_task(&second, TaskChange::SetArchived(true));
    assert_eq!(bench.note_state(&project), NoteState::Current);
    let second = bench.change_task(&second, TaskChange::SetArchived(false));

    let second = bench.change_task(&second, task_status(ProductTaskStatus::Done));
    assert_eq!(bench.note_state(&project), NoteState::TasksChanged);
    write();
    assert_eq!(bench.note_state(&project), NoteState::Current);
    let outside = bench.change_task(&outside, into(&milestone));
    assert_eq!(bench.note_state(&project), NoteState::TasksChanged);
    bench.change_task(&outside, TaskChange::SetMilestone(None));
    assert_eq!(bench.note_state(&project), NoteState::Current);
    bench.try_change_task(&first, TaskChange::Delete).unwrap();
    assert_eq!(bench.note_state(&project), NoteState::TasksChanged);
    assert_eq!(bench.notes(&project)[0].tasks.len(), 2);
    write();
    let milestone = bench.change(&milestone, status(Active));
    assert_eq!(bench.note_state(&project), NoteState::MilestoneChanged);
    write();
    bench.change_task(&second, task_status(ProductTaskStatus::Todo));
    assert_eq!(bench.note_state(&project), NoteState::TasksChanged);

    bench
        .try_change(&milestone, MilestoneChange::Delete)
        .unwrap();
    assert!(bench.notes(&project).is_empty());
}

#[test]
fn a_note_is_outdated_once_a_task_starts_or_stops_waiting_for_one_outside() {
    let bench = Bench::new();
    let project = project_id("p-1");
    let milestone = bench.milestone("Release");
    let outside = bench.task("Outside");
    let inside = bench.task_in(&milestone, "Inside");
    let waits = TaskChange::SetDependencies(vec![outside.id.clone()]);
    bench.change_task(&inside, waits);
    let write = || bench.save(bench.note(&milestone, "Note")).unwrap();
    let is_outdated = || bench.note_state(&project) == NoteState::TasksChanged;

    write();
    let read_before = bench.note(&milestone, "Still waiting");
    let outside = bench.change_task(&outside, task_status(ProductTaskStatus::InProgress));
    assert!(!is_outdated());
    let outside = bench.change_task(&outside, task_status(ProductTaskStatus::Done));
    assert!(is_outdated());
    assert!(matches!(
        bench.save(read_before),
        Err(CommandError::NoteOutdated)
    ));

    write();
    let outside = bench.change_task(&outside, task_status(ProductTaskStatus::Todo));
    assert!(is_outdated());
    write();
    bench.try_change_task(&outside, TaskChange::Delete).unwrap();
    assert!(is_outdated());
}

#[test]
fn notes_go_with_the_milestones_of_a_deleted_project() {
    let bench = Bench::new();
    let (kept, changed) = (bench.milestone("Kept"), bench.milestone("Changed"));
    bench.task_in(&kept, "Task");
    let task = bench.task_in(&changed, "Task");
    for milestone in [&kept, &changed] {
        bench.save(bench.note(milestone, &milestone.title)).unwrap();
    }
    bench.change_task(&task, task_status(ProductTaskStatus::Done));

    bench.store.delete_project(&project_id("p-1")).unwrap();

    let home = default_workspace_project_id();
    let milestones = bench.service.milestones_in_project(&home).unwrap();
    let tasks = bench.service.tasks_in_project(&home).unwrap();
    let notes = bench.notes(&home);
    let state = |text: &str| {
        let note = notes.iter().find(|note| note.text == text).unwrap();
        let mut milestones = milestones.iter();
        let milestone = milestones.find(|one| one.id == note.milestone_id).unwrap();
        note_state(note, milestone, &tasks)
    };
    assert_eq!(state("Kept"), NoteState::Current);
    assert_eq!(state("Changed"), NoteState::TasksChanged);
}
