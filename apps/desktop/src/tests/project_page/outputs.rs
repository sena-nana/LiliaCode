use lilia_contracts::{BrowserOperation, BrowserPage, BrowserScope};
use lilia_harness::{
    BrowserBackend, BrowserBackendOutcome, BrowserError, CheckOutcome, LiliaPermissionMode,
    OutputsOf, TaskOutputs, TestCount,
};
use serde_json::json;

use super::super::support::{Reply, tool_call};
use super::*;
use crate::messages::OutputsMsg;
use crate::store::{
    Answer, ConversationOverlaysStoreStoreFields, FilesStoreStoreFields, OUTPUTS_AT_FIRST,
    OutputAct, OutputGroup, OutputsStoreStoreFields, TimelineStoreStoreFields,
    ToolsStoreStoreFields, is_dock_pane_front_untracked,
};
use crate::timeline::{TimelineEntryRow, TimelineRole};

struct Browser;

impl Browser {
    fn page() -> BrowserPage {
        BrowserPage {
            url: "https://example.test/".into(),
            title: "任务页".into(),
            targets: Vec::new(),
            screenshot_artifact: None,
            screenshot_bytes: None,
        }
    }
}

impl BrowserBackend for Browser {
    fn backend_name(&self) -> &'static str {
        "test"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn open_scope(&self, _: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        Ok(Self::page())
    }

    fn execute(
        &self,
        _: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let mut page = Self::page();
        if *op == BrowserOperation::Screenshot {
            page.screenshot_bytes = Some(png());
        }
        Ok(BrowserBackendOutcome::with_host_requests(page, Vec::new()))
    }

    fn close_scope(&self, _: &BrowserScope) -> Result<(), BrowserError> {
        Ok(())
    }
}

fn png() -> Vec<u8> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shot.png");
    let size = Size::new(8, 8);
    nana_ui_devtools::offscreen::write_png(&path, size, &[128; 8 * 8 * 4]).unwrap();
    std::fs::read(path).unwrap()
}

pub(super) fn write(path: &str, content: &str) -> Reply {
    let input = json!({ "path": path, "content": content });
    tool_call(&format!("write-{path}"), "workspace.write_file", input)
}

fn read(path: &str) -> Reply {
    let input = json!({ "path": path });
    tool_call(&format!("read-{path}"), "workspace.read_file", input)
}

pub(super) fn open_page() -> Reply {
    let scope = json!({ "projectId": "p", "taskId": "c", "tabId": "t" });
    tool_call("open", "browser.observe", json!({ "scope": scope }))
}

pub(super) fn screenshot() -> Reply {
    let scope = json!({ "projectId": "p", "taskId": "c", "tabId": "t" });
    let input = json!({ "scope": scope, "action": "screenshot" });
    tool_call("shot", "browser.act", input)
}

impl Page {
    pub(super) fn open_with_browser(adapter: &Arc<ScriptedAdapter>) -> Self {
        Self::open_with(adapter, |options| {
            options.browser_backend = Some(Arc::new(Browser));
        })
    }

    /// A conversation with one turn in which the agent makes `calls`.
    pub(super) fn work(
        &mut self,
        adapter: &ScriptedAdapter,
        title: &str,
        calls: Vec<Reply>,
    ) -> String {
        let id = self.with_harness(|harness| {
            let conversation = harness.create_conversation(Some(&self.project), title);
            let id = conversation.unwrap().id;
            harness
                .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
                .unwrap();
            id
        });
        self.work_on(adapter, id.as_str(), calls);
        id.as_str().to_owned()
    }

    fn work_on(&mut self, adapter: &ScriptedAdapter, conversation: &str, calls: Vec<Reply>) {
        let mut calls = calls.into_iter();
        adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
        self.with_harness(|harness| {
            let id = ConversationId::new(conversation).unwrap();
            harness.run_conversation_prompt(&id, "继续").unwrap();
        });
        self.sync_conversations();
    }

    pub(super) fn task_of(&mut self, conversations: &[&str]) -> ProductTask {
        let task = self.add("统一写入入口", |_| {});
        for conversation in conversations {
            let id = ConversationId::new(*conversation).unwrap();
            self.change(&task.id, TaskChange::LinkConversation(id));
        }
        self.desk.send(ProjectPageMsg::Reload);
        self.task(&task.id)
    }

    fn converse_in(&mut self, conversation: &str) {
        self.desk
            .send(ShellMsg::SelectConversation(conversation.to_owned()));
        self.handle_program_messages();
    }

    fn outputs(&self) -> TaskOutputs {
        let answer = self.desk.store().outputs().answer().get_untracked();
        answer.unwrap().found.unwrap()
    }

    fn shown_conversation(&self) -> String {
        self.desk
            .store()
            .shell()
            .active_conversation_id()
            .get_untracked()
    }

    fn draft(&self) -> String {
        let store = self.desk.store();
        store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked()
    }

    fn output(&self, group: OutputGroup, name: &str, part: &str) -> String {
        let outputs = self.outputs();
        let key = match group {
            OutputGroup::Files => {
                let file = outputs.files.iter().find(|file| file.path == name);
                file.unwrap().location.display().to_string()
            }
            OutputGroup::Screenshots => outputs.screenshots[0].reference.clone(),
            OutputGroup::Tests => {
                let test = outputs.tests.iter().find(|test| test.check.command == name);
                let origin = &test.unwrap().origin;
                let place = test.unwrap().directory.as_deref().unwrap_or_default();
                format!("{}:{place}:{name}", origin.conversation_id.as_str())
            }
        };
        target_ids::output_target_id(group, &key, part)
    }

    /// Handles what the window is told and what the background answers.
    fn follow(&mut self, inbox: &Receiver<DesktopMessage>) {
        self.settle(inbox);
        while let Ok(message) = inbox.try_recv() {
            self.desk.send(message);
            self.settle(inbox);
        }
    }

    /// Chooses `part` in the menu of the output.
    fn choose_for(&mut self, group: OutputGroup, name: &str, part: &str) {
        let (menu, part) = (
            self.output(group, name, "menu"),
            self.output(group, name, part),
        );
        self.click(&menu);
        self.click(&part);
    }
}

#[test]
fn a_task_shows_its_outputs_and_leads_to_a_step_in_another_folded_conversation() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let mut calls = vec![write("shared.txt", "first")];
    for i in 0..12 {
        let path = format!("n{i}.txt");
        calls.extend([write(&path, "1"), read(&path)]);
    }
    let first = page.work(&adapter, "first", calls);
    let second = page.work(
        &adapter,
        "second",
        vec![write("shared.txt", "second"), open_page(), screenshot()],
    );
    let task = page.task_of(&[&first, &second]);
    page.show();
    page.show_tab(ProjectPageView::Tasks);
    page.select(&task);

    // Twelve files, one that both wrote, and the screenshot.
    assert_eq!(page.outputs().count(), 14);
    assert!(page.name(target_ids::TASK_OUTPUTS).contains("产物"));
    page.click(target_ids::TASK_OUTPUTS);
    assert!(page.is_shown(target_ids::OUTPUTS_TITLE));
    assert!(!page.is_shown(target_ids::TASK_TITLE));

    page.choose_for(OutputGroup::Files, "n1.txt", "step");
    assert_eq!(page.shown_conversation(), first);
    let file = page.outputs().files.into_iter();
    let step = file
        .filter(|file| file.path == "n1.txt")
        .find_map(|file| file.origin.step);
    let step = step.unwrap();
    let rows = page
        .desk
        .store()
        .conversation()
        .timeline()
        .timeline_entries();
    let rows = rows.get_untracked();
    let row = rows.iter().find(|row| row.id == step).unwrap();
    assert!(row.expanded || !row.can_expand);
    let open = |row: &&TimelineEntryRow| row.role == TimelineRole::Group && row.expanded;
    assert_eq!(rows.iter().filter(open).count(), 1, "only its own group");
    assert!(page.is_in_view(&target_ids::timeline_inspect_target_id(&step)));
    // The list stays beside the conversation.
    assert!(page.is_shown(target_ids::OUTPUTS_TITLE));

    page.choose_for(OutputGroup::Screenshots, "", "step");
    assert_eq!(page.shown_conversation(), second);

    // The user can go on from there without being sent back.
    page.converse_in(&first);
    assert_eq!(page.shown_conversation(), first);
    let wanted = page.desk.store().outputs().step_to_show();
    assert!(wanted.get_untracked().is_none());

    page.show();
    page.handle_program_messages();
    assert!(page.is_shown(target_ids::TASK_TITLE), "the detail is back");
}

#[test]
fn outputs_are_opened_and_quoted_in_the_conversation() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let test = tool_call(
        "test",
        "terminal.exec",
        json!({ "program": "cargo", "args": ["test"] }),
    );
    let calls = vec![write("src/a #1.txt", "1"), test, open_page(), screenshot()];
    let id = page.work(&adapter, "alone", calls);
    page.converse_in(&id);
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    let outputs = page.outputs();
    assert_eq!((outputs.files.len(), outputs.screenshots.len()), (1, 1));

    page.choose_for(OutputGroup::Files, "src/a #1.txt", "quote");
    assert!(page.draft().contains("src/a #1.txt"), "{}", page.draft());
    let command = outputs.tests[0].check.command.clone();
    page.choose_for(OutputGroup::Tests, &command, "quote");
    assert!(page.draft().contains(&format!("> {command}")));
    page.choose_for(OutputGroup::Screenshots, "", "quote");
    let store = page.desk.store();
    let attached = store.conversation().composer().composer_attachments();
    assert_eq!(attached.with(Vec::len), 1);

    let open = page.output(OutputGroup::Screenshots, "", "open");
    page.click(&open);
    let lightbox = store.conversation().overlays().markdown_lightbox_open();
    assert!(lightbox.get_untracked());
    page.desk.send(ConversationMsg::CloseMarkdownLightbox);

    // One panel at a time.
    let open = page.output(OutputGroup::Files, "src/a #1.txt", "open");
    page.click(&open);
    assert!(is_dock_pane_front_untracked(store, WorkbenchTab::Files));
    let selected = store.tools().files().selected_file_path();
    assert_eq!(selected.get_untracked(), "src/a #1.txt");
    assert!(!page.is_shown(target_ids::OUTPUTS_TITLE));
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    assert!(page.is_shown(target_ids::OUTPUTS_TITLE));
    assert!(!is_dock_pane_front_untracked(store, WorkbenchTab::Files));
}

#[test]
fn a_file_of_another_workspace_opens_in_the_conversation_that_made_it() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let id = page.work(&adapter, "maker", vec![write("made.txt", "1")]);
    let task = page.task_of(&[&id]);
    page.show();
    page.show_tab(ProjectPageView::Tasks);
    page.select(&task);
    page.click(target_ids::TASK_OUTPUTS);
    let open = page.output(OutputGroup::Files, "made.txt", "open");
    page.click(&open);
    let store = page.desk.store();
    assert_eq!(page.shown_conversation(), id);
    let selected = store.tools().files().selected_file_path();
    assert_eq!(selected.get_untracked(), "made.txt");
    assert!(is_dock_pane_front_untracked(store, WorkbenchTab::Files));
}

#[test]
fn what_is_gone_can_not_be_opened_and_what_can_not_be_found_leads_nowhere() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let calls = vec![
        write("kept.txt", "1"),
        write("gone.txt", "1"),
        open_page(),
        screenshot(),
    ];
    let id = page.work(&adapter, "alone", calls);
    page.converse_in(&id);
    std::fs::remove_file(page._workspace.path().join("gone.txt")).unwrap();
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    let open = |page: &Page, group, name| page.is_shown(&page.output(group, name, "open"));
    assert!(open(&page, OutputGroup::Files, "kept.txt"));
    assert!(!open(&page, OutputGroup::Files, "gone.txt"));
    assert!(open(&page, OutputGroup::Screenshots, ""));

    // It is cleaned up while the list is open.
    let shot = page.outputs().screenshots[0].clone();
    std::fs::remove_file(&shot.location).unwrap();
    let press = page.output(OutputGroup::Screenshots, "", "open");
    page.click(&press);
    assert_eq!(page.toast(), "截图打不开");
    assert!(!open(&page, OutputGroup::Screenshots, ""));

    let mut outputs = page.outputs();
    for file in &mut outputs.files {
        file.origin.step = None;
    }
    page.answer(&id, Some(outputs));
    let menu = page.output(OutputGroup::Files, "kept.txt", "menu");
    page.click(&menu);
    assert!(page.is_shown(&page.output(OutputGroup::Files, "kept.txt", "quote")));
    assert!(!page.is_shown(&page.output(OutputGroup::Files, "kept.txt", "step")));

    // The step went away after the list was read.
    page.desk.send(OutputsMsg::Act {
        conversation_id: id,
        act: OutputAct::ShowStep("step:none".into()),
    });
    assert_eq!(page.toast(), "这个步骤已不在会话中");
}

impl Page {
    fn answer(&mut self, conversation: &str, found: Option<TaskOutputs>) {
        let of = OutputsOf::Conversation(ConversationId::new(conversation).unwrap());
        let answer = Box::new(Answer { of, found });
        self.desk.send(OutputsMsg::Read(answer));
        self.handle_program_messages();
    }
}

#[test]
fn the_list_follows_the_conversation_and_late_answers_do_not_replace_it() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let first = page.work(&adapter, "first", vec![write("a.txt", "1")]);
    let second = page.work(&adapter, "second", vec![write("b.txt", "1")]);
    page.converse_in(&first);
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    let of_first = page.outputs();
    assert_eq!(of_first.files[0].path, "a.txt");

    let inbox = page.desk.app.run_in_background();
    page.converse_in(&second);
    page.follow(&inbox);
    assert_eq!(page.outputs().files[0].path, "b.txt");
    page.answer(&first, Some(of_first));
    assert_eq!(page.outputs().files[0].path, "b.txt");

    // Of two that run at once only the newer one is used.
    page.desk.send(OutputsMsg::Refresh);
    page.work_on(&adapter, &second, vec![write("c.txt", "1")]);
    page.follow(&inbox);
    assert_eq!(page.outputs().files.len(), 2, "a finished turn is taken in");

    // What was read stays if it cannot be read again.
    page.answer(&second, None);
    assert_eq!(page.outputs().files.len(), 2);
}

#[test]
fn what_could_not_be_read_is_said_and_can_be_read_again() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let id = page.work(&adapter, "alone", vec![write("a.txt", "1")]);
    page.converse_in(&id);
    page.desk.store().outputs().beside_conversation().set(true);
    page.answer(&id, None);
    assert!(page.is_shown(target_ids::OUTPUTS_RETRY));
    page.click(target_ids::OUTPUTS_RETRY);
    assert!(!page.is_shown(target_ids::OUTPUTS_RETRY));
    assert_eq!(page.outputs().count(), 1);

    let mut partly = page.outputs();
    partly.unreadable = 1;
    page.answer(&id, Some(partly));
    assert!(page.is_shown(target_ids::OUTPUTS_RETRY));
}

#[test]
fn a_long_group_is_listed_whole_on_request() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let count = OUTPUTS_AT_FIRST + 2;
    let calls = (0..count)
        .map(|i| write(&format!("{i}.txt"), "1"))
        .collect();
    let id = page.work(&adapter, "alone", calls);
    page.converse_in(&id);
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    let listed = |page: &Page| {
        let is_listed = |i: &usize| {
            page.is_shown(&page.output(OutputGroup::Files, &format!("{i}.txt"), "open"))
        };
        (0..count).filter(is_listed).count()
    };
    assert_eq!(listed(&page), OUTPUTS_AT_FIRST);
    let whole = target_ids::outputs_whole_target_id(OutputGroup::Files);
    page.click(&whole);
    assert_eq!(listed(&page), count);
    assert!(!page.is_shown(&whole));
}

/// Set `LILIA_OUTPUTS_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_panel_fits_wide_and_narrow_windows_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let first = page.work(
        &adapter,
        "收到同一个入口",
        vec![
            write("docs/写入入口说明.md", "1"),
            read("docs/写入入口说明.md"),
            write("src/commands.rs", "1"),
            open_page(),
            write(
                "crates/lilia-storage/src/unified/writer/entry_point.rs",
                "1",
            ),
            open_page(),
            screenshot(),
            write("report.html", "1"),
            tool_call(
                "test",
                "terminal.exec",
                json!({ "program": "cargo", "args": ["test"] }),
            ),
        ],
    );
    let second = page.work(&adapter, "审查", vec![open_page(), screenshot()]);
    let task = page.task_of(&[&first, &second]);
    std::fs::remove_file(page._workspace.path().join("report.html")).unwrap();
    page.converse_in(&first);
    page.desk.send(OutputsMsg::Open);
    let shot = page.outputs().screenshots.pop().unwrap();
    std::fs::remove_file(shot.location).unwrap();

    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        for width in [1280, 560] {
            page.set_theme(theme);
            page.desk.viewport = Size::new(width, 800);
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_OUTPUTS_SNAPSHOT_DIR",
                    &format!("outputs-{step}-{width}-{name}"),
                );
            };
            page.converse_in(&first);
            page.desk.store().outputs().beside_conversation().set(false);
            shot(&mut page, "card");
            page.desk.send(OutputsMsg::Open);
            let mut passed = page.outputs();
            passed.tests[0].check.outcome = CheckOutcome::Passed;
            passed.tests[0].check.count = Some(TestCount {
                passed: 84,
                failed: 0,
            });
            let mut in_directory = passed.tests[0].clone();
            in_directory.directory = Some("crates/lilia-storage".into());
            passed.tests.push(in_directory);
            let of = Answer {
                of: OutputsOf::Task(task.id.clone()),
                found: Some(passed),
            };
            page.desk.send(OutputsMsg::Read(Box::new(of)));
            shot(&mut page, "list");
            let menu = page.output(OutputGroup::Files, "src/commands.rs", "menu");
            page.click(&menu);
            shot(&mut page, "menu");
            page.click(&page.output(OutputGroup::Files, "src/commands.rs", "step"));
            shot(&mut page, "step");
            page.show();
            page.show_tab(ProjectPageView::Tasks);
            page.select(&task);
            shot(&mut page, "task");
            page.click(target_ids::TASK_OUTPUTS);
            shot(&mut page, "in-task");
            for (step, unreadable) in [("unread", 1), ("empty", 0)] {
                let of = Answer {
                    of: OutputsOf::Task(task.id.clone()),
                    found: Some(TaskOutputs {
                        files: Vec::new(),
                        screenshots: Vec::new(),
                        tests: Vec::new(),
                        unreadable,
                        ..page.outputs()
                    }),
                };
                page.desk.send(OutputsMsg::Read(Box::new(of)));
                shot(&mut page, step);
            }
            page.converse_in(&second);
            page.desk.store().outputs().beside_conversation().set(false);
            shot(&mut page, "only-screenshot");
        }
    }
}

#[test]
fn quoting_keeps_what_was_typed() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let id = page.work(&adapter, "alone", vec![write("src/a.rs", "1")]);
    page.converse_in(&id);
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    for (typed, quoted) in [
        ("", "@src/a.rs "),
        ("联系 @bob", "联系 @bob @src/a.rs "),
        ("看看 @src/main.rs", "看看 @src/main.rs @src/a.rs "),
        ("第一行\n", "第一行\n@src/a.rs "),
    ] {
        page.desk
            .send(ConversationMsg::DraftPromptChanged(typed.into()));
        page.choose_for(OutputGroup::Files, "src/a.rs", "quote");
        assert_eq!(page.draft(), quoted);
    }
}

#[test]
fn what_changed_while_the_user_was_away_is_shown_on_return() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let id = page.work(&adapter, "alone", vec![write("a.txt", "1")]);
    page.converse_in(&id);
    page.desk.send(OutputsMsg::Open);
    page.handle_program_messages();
    std::fs::remove_file(page._workspace.path().join("a.txt")).unwrap();
    page.desk.send(ShellMsg::WindowFocusChanged(true));
    assert!(page.outputs().files[0].is_missing);
    let open = page.output(OutputGroup::Files, "a.txt", "open");
    assert!(!page.is_shown(&open));
}

#[test]
fn an_output_of_a_deleted_conversation_opens_nothing() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_first(&adapter);
    let kept = page.work(&adapter, "kept", vec![write("a.txt", "1")]);
    let deleted = page.work(&adapter, "deleted", vec![write("b.txt", "1")]);
    let task = page.task_of(&[&kept, &deleted]);
    page.show();
    page.show_tab(ProjectPageView::Tasks);
    page.select(&task);
    page.click(target_ids::TASK_OUTPUTS);
    let id = ConversationId::new(&*deleted).unwrap();
    page.with_harness(|harness| harness.delete_conversation(&id).unwrap());
    page.choose_for(OutputGroup::Files, "b.txt", "step");
    assert_eq!(page.toast(), "会话已不存在");
    page.converse_in(&kept);
    assert!(!page.is_shown(target_ids::OUTPUTS_TITLE));
}

#[test]
fn a_turn_with_only_a_screenshot_leads_to_the_outputs() {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let id = page.work(&adapter, "alone", vec![open_page(), screenshot()]);
    page.converse_in(&id);
    let results = page.desk.store().conversation().turn_results();
    let (turn, result) = results.with(|results| results.clone().pop_first().unwrap());
    let labels: Vec<_> = result.lines.iter().map(|line| &line.label).collect();
    assert_eq!(labels, ["已截图"]);
    page.click(&target_ids::turn_result_outputs_target_id(&turn));
    assert!(page.is_shown(target_ids::OUTPUTS_TITLE));
    assert!(!page.is_shown(&target_ids::turn_result_changes_target_id(&turn)));
}
