use lilia_contracts::{
    ConversationId, MilestoneId, ProductMilestone, ProductMilestoneStatus, ProductTask,
    ProductTaskStatus, ProjectId, TaskId,
};
use lilia_product::{
    Attention, AttentionReason, AttentionSubject, StatusCounts, milestone_overview,
    project_overview,
};

fn project() -> ProjectId {
    ProjectId::new("p").unwrap()
}

fn task(id: &str, status: ProductTaskStatus, updated_at: i64) -> ProductTask {
    let mut task = ProductTask::new(TaskId::new(id).unwrap(), project(), id).unwrap();
    task.status = status;
    task.updated_at = updated_at;
    task
}

fn milestone(id: &str, status: ProductMilestoneStatus, due: &str) -> ProductMilestone {
    let id = MilestoneId::new(id).unwrap();
    let mut milestone = ProductMilestone::new(id.clone(), project(), id.as_str()).unwrap();
    milestone.status = status;
    milestone.due_date = Some(due.parse().unwrap());
    milestone
}

fn conversation(id: &str, reason: AttentionReason, since: i64) -> Attention {
    Attention {
        subject: AttentionSubject::Conversation(ConversationId::new(id).unwrap()),
        title: id.into(),
        reason,
        since: Some(since),
    }
}

#[test]
fn what_needs_the_user_comes_by_urgency_and_the_latest_first() {
    use ProductMilestoneStatus::{Active, Completed, Planned};
    use ProductTaskStatus::{Blocked, Cancelled, Done, InProgress, Todo};
    let mut blocked = task("blocked", Blocked, 5);
    blocked.blocked_reason = Some("no key".into());
    let mut waits = task("waits", Todo, 6);
    waits.depends_on = ["done", "blocked", "lost"]
        .map(|id| TaskId::new(id).unwrap())
        .into();
    waits.milestone_id = Some(MilestoneId::new("late").unwrap());
    let mut waits_no_more = task("cancelled", Cancelled, 9);
    waits_no_more.depends_on = waits.depends_on.clone();
    let mut put_away = task("archived", Blocked, 99);
    put_away.archived = true;
    let tasks = [
        blocked,
        task("blocked later", Blocked, 8),
        waits,
        task("runs", InProgress, 1),
        task("done", Done, 1),
        waits_no_more,
        put_away,
    ];
    let today = "2026-12-24".parse().unwrap();
    let milestones = [
        milestone("later", Planned, "2026-12-23"),
        milestone("late", Active, "2026-12-20"),
        milestone("on time", Active, "2026-12-24"),
        milestone("over", Completed, "2026-12-01"),
    ]
    .map(|one| milestone_overview(one, &tasks, today));
    let question = AttentionReason::Question("Which?".into());

    let overview = project_overview(
        vec![
            conversation("failed", AttentionReason::Failed(None), 50),
            conversation("asks", question.clone(), 10),
            conversation("asks later", question, 20),
        ],
        &tasks,
        milestones.into(),
    );

    let titles: Vec<_> = overview.attention.iter().map(|it| &*it.title).collect();
    assert_eq!(
        titles,
        [
            "asks later",
            "asks",
            "failed",
            "blocked later",
            "blocked",
            "waits",
            "later",
            "late"
        ]
    );
    assert_eq!(
        overview.attention[4].reason,
        AttentionReason::Blocked(Some("no key".into()))
    );
    let AttentionReason::WaitsFor(waits_for) = &overview.attention[5].reason else {
        panic!("{:?}", overview.attention[5]);
    };
    let names: Vec<_> = waits_for.iter().map(|task| &*task.title).collect();
    assert_eq!(names, ["blocked", "无法读取的任务"]);
    let AttentionReason::Overdue {
        days, unfinished, ..
    } = overview.attention[7].reason
    else {
        panic!("{:?}", overview.attention[7]);
    };
    assert_eq!((days, unfinished), (4, 1));

    let expected = StatusCounts {
        todo: 1,
        in_progress: 1,
        blocked: 2,
        done: 1,
        cancelled: 1,
    };
    assert_eq!(overview.tasks, expected);
    let active = overview.active_milestones.iter();
    let active: Vec<_> = active.map(|one| &*one.milestone.title).collect();
    assert_eq!(active, ["late", "on time"]);
}

#[test]
fn titles_and_reasons_show_no_hidden_characters() {
    let hidden = "a\u{202e}b\n\u{200b}c";
    let renamed = |id: &str, status| {
        let mut task = task(id, status, 1);
        task.title = hidden.into();
        task
    };
    let mut blocked = renamed("blocked", ProductTaskStatus::Blocked);
    blocked.blocked_reason = Some(hidden.into());
    let mut waits = renamed("waits", ProductTaskStatus::Todo);
    waits.depends_on = [blocked.id.clone()].into();
    let mut late = milestone("late", ProductMilestoneStatus::Active, "2026-12-20");
    late.title = hidden.into();
    let mut asks = conversation("asks", AttentionReason::LimitReached, 1);
    asks.title = hidden.into();
    let late = milestone_overview(late, &[], "2026-12-24".parse().unwrap());

    let attention = project_overview(vec![asks], &[blocked, waits], vec![late]).attention;

    let titles: Vec<_> = attention.iter().map(|it| &*it.title).collect();
    assert_eq!(titles, ["ab c"; 4]);
    let reason = AttentionReason::Blocked(Some("ab c".into()));
    assert_eq!(attention[1].reason, reason);
    let AttentionReason::WaitsFor(names) = &attention[2].reason else {
        panic!("{:?}", attention[2]);
    };
    assert_eq!(names[0].title, "ab c");
}
