use std::sync::mpsc;
use std::time::Duration;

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
    let command = ProductCommand::CreateTask(NewTask::new(project, "统一写入入口"));
    let task = service
        .execute(&meta, &command)
        .unwrap()
        .task()
        .unwrap()
        .id
        .clone();
    let Ok(DesktopMessage::ProjectPage(ProjectPageMsg::Changed(changed))) = next() else {
        panic!("the window did not hear of the task");
    };
    assert_eq!(changed, [(task.as_str().to_owned(), false)]);

    drop((app, service));
    assert_eq!(next().err(), Some(mpsc::RecvTimeoutError::Disconnected));
}
