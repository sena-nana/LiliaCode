use std::sync::mpsc;
use std::time::Duration;

use lilia_contracts::AgentSessionRef;
use lilia_product::{NewMilestone, NewMilestoneNote, note_basis};

use super::*;

impl LiliaDesktopApp {
    /// Work of the main window now really runs in the background and answers here.
    pub(crate) fn run_in_background(&self) -> mpsc::Receiver<DesktopMessage> {
        let (tell, heard) = mpsc::channel();
        self.tasks.attach(WindowId::PRIMARY, move |message| {
            let _ = tell.send(message);
        });
        heard
    }

    /// Changes of the tasks of `project` wait until the answer is used or dropped.
    pub(crate) fn hold_task_changes(&self, project: &str) -> mpsc::Sender<()> {
        self.hold_changes(TaskKey::project(project, "tasks.change"))
    }

    pub(crate) fn hold_memory_changes(&self) -> mpsc::Sender<()> {
        self.hold_changes(crate::app::memories::change_key())
    }

    pub(crate) fn hold_automation_changes(&self) -> mpsc::Sender<()> {
        self.hold_changes(super::automations::change_key())
    }

    fn hold_changes(&self, key: TaskKey) -> mpsc::Sender<()> {
        let (release, gate) = mpsc::channel();
        self.tasks.hold(Task::new(
            WindowId::PRIMARY,
            key,
            Policy::Queue,
            move |_| {
                let _ = gate.recv_timeout(Duration::from_secs(60));
                TaskOutcome::default()
            },
        ));
        release
    }

    /// Follows the event log, as the running app does.
    pub(crate) fn follow_event_log(&mut self) {
        self.follow_tasks();
    }

    pub(crate) fn has_background_work(&self) -> bool {
        self.tasks.has_work()
    }
}

#[test]
fn windows_hear_of_changes_by_others_until_the_home_is_closed() {
    let home = tempfile::tempdir().unwrap();
    let mode = lilia_harness::LiliaMode::Standard;
    let harness = crate::tests::open_runtime(home.path(), mode).unwrap();
    let project = harness.create_project("demo", None).unwrap().id;
    let conversation = harness.create_conversation(Some(&project), "看看进展");
    let conversation = conversation.unwrap().id;
    let service = Arc::clone(harness.product_service());
    let mut app = LiliaDesktopApp::from_harness(harness).unwrap();
    let (tell, heard) = mpsc::channel();
    app.tasks.attach(WindowId::PRIMARY, move |message| {
        let _ = tell.send(message);
    });
    app.follow_tasks();
    let next = || heard.recv_timeout(Duration::from_secs(20));
    assert!(matches!(
        next(),
        Ok(DesktopMessage::ProjectPage(ProjectPageMsg::Reload))
    ));

    let mut meta = user_command().unwrap();
    meta.actor = Some(Actor::Workflow {
        run: lilia_contracts::WorkflowRunId::new("run").unwrap(),
    });
    let command = ProductCommand::CreateTask(NewTask::new(project.clone(), "统一写入入口"));
    let task = service
        .execute(&meta, &command)
        .unwrap()
        .task()
        .unwrap()
        .id
        .clone();
    let changed = || match next() {
        Ok(DesktopMessage::ProjectPage(ProjectPageMsg::Changed(changed))) => changed,
        _ => panic!("the window did not hear of a change"),
    };
    assert_eq!(changed(), [(task.as_str().to_owned(), false)]);

    let command = ProductCommand::CreateMilestone(NewMilestone::new(project, "统一写入"));
    let created = service.execute(&user_command().unwrap(), &command).unwrap();
    let milestone = created.milestone().unwrap();
    assert_eq!(changed(), [(milestone.id.as_str().to_owned(), false)]);
    let mut meta = user_command().unwrap();
    meta.actor = Some(Actor::Agent {
        session: AgentSessionRef::new("another").unwrap(),
    });
    let note = NewMilestoneNote {
        milestone_id: milestone.id.clone(),
        text: "刚开始。".into(),
        basis: note_basis(milestone, &[]),
        conversation,
    };
    let command = ProductCommand::SaveMilestoneNote(note);
    service.execute(&meta, &command).unwrap();
    // There is something to read anew, but the agent did not change the milestone.
    assert_eq!(changed(), []);

    drop((app, service));
    assert_eq!(next().err(), Some(mpsc::RecvTimeoutError::Disconnected));
}
