//! The panel with what a task or a conversation left behind.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lilia_contracts::ConversationId;
use lilia_harness::HarnessError;
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use super::tasks::{Policy, Task, TaskKey, TaskOutcome};
use super::turn::decode_image_rgba8_bytes;
use super::workbench::hide_all_dock_panes_in_store;
use super::{DesktopError, LiliaDesktopApp};
use crate::composer::append_mention;
use crate::messages::{ConversationMsg, DesktopMessage, OutputsMsg};
use crate::store::{
    Answer, ComposerStoreStoreFields, ConversationStoreStoreFields, OutputAct,
    OutputsStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, wanted_outputs_untracked,
};
use crate::timeline::rows_leading_to;

const FILE_GONE: &str = "文件已不在";

fn within(root: &Path, location: &Path) -> Option<String> {
    let root = std::fs::canonicalize(root).ok()?;
    let location = std::fs::canonicalize(location).ok()?;
    let path = location.strip_prefix(root).ok()?;
    Some(path.to_str()?.replace('\\', "/"))
}

impl LiliaDesktopApp {
    pub(super) fn handle_outputs_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: OutputsMsg,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let outputs = store.outputs();
        match message {
            OutputsMsg::Open => {
                outputs.whole_groups().set(Vec::new());
                self.show_outputs_beside_conversation(window_id, cx, store)?;
                self.refresh_outputs(window_id, cx, context)?;
            }
            OutputsMsg::OpenInTask(task) => {
                outputs.whole_groups().set(Vec::new());
                outputs.in_task().set(Some(task));
                self.refresh_outputs(window_id, cx, context)?;
            }
            OutputsMsg::LeftTask(task) => {
                if outputs
                    .in_task()
                    .with(|shown| shown.as_ref() == Some(&task))
                {
                    outputs.in_task().set(None);
                }
            }
            OutputsMsg::Refresh => self.refresh_outputs(window_id, cx, context)?,
            OutputsMsg::Read(answer) => {
                if wanted_outputs_untracked(store).as_ref() == Some(&answer.of) {
                    let is_other = |shown: &Option<Answer<_, _>>| {
                        shown.as_ref().is_some_and(|shown| shown.of != answer.of)
                    };
                    if outputs.answer().with(is_other) {
                        outputs.whole_groups().set(Vec::new());
                    }
                    outputs
                        .answer()
                        .update(|shown| Answer::replace(shown, *answer));
                }
            }
            OutputsMsg::ShowWhole(group) => outputs.whole_groups().update(|whole| {
                if !whole.contains(&group) {
                    whole.push(group);
                }
            }),
            OutputsMsg::OpenScreenshot { location, title } => {
                self.open_screenshot(window_id, cx, context, location, title)?;
            }
            OutputsMsg::ScreenshotUnreadable => {
                self.show_toast(store, "error", "截图打不开");
                self.sync_window_toast(window_id, cx)?;
            }
            OutputsMsg::Act {
                conversation_id,
                act,
            } => self.act_on_output(window_id, cx, context, store, conversation_id, act)?,
            OutputsMsg::Arrived => self.act_on_arrival(window_id, cx, context, store, true)?,
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_outputs_beside_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        hide_all_dock_panes_in_store(store);
        store.outputs().beside_conversation().set(true);
        self.settle_dock(window_id, cx, store)
    }

    /// Reads what the window shows of the outputs again.
    pub(super) fn refresh_outputs(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let Some(of) = wanted_outputs_untracked(session.store) else {
            return Ok(());
        };
        let reader = match &self.outputs_reader {
            Some(reader) => reader.clone(),
            None => {
                let reader = self.harness_read().task_outputs_reader();
                self.outputs_reader.insert(reader).clone()
            }
        };
        let key = TaskKey::window(window_id, "outputs.read");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let found = reader.read(&of).ok();
            TaskOutcome::done(OutputsMsg::Read(Box::new(Answer { of, found })))
        });
        self.run_task(cx, context, work)
    }

    /// The conversation that is shown was loaded again.
    pub(super) fn follow_outputs(&self, store: Store<WorkbenchStore>) {
        let outputs = store.outputs();
        let is_awaited = outputs.awaited().with(Option::is_some);
        let is_wanted = wanted_outputs_untracked(store).is_some();
        let window = self
            .windows
            .iter()
            .find(|(_, session)| session.store.store() == store.store());
        let Some((window, _)) = window else {
            return;
        };
        if is_awaited {
            self.tasks.dispatch(*window, OutputsMsg::Arrived);
        }
        if is_wanted {
            self.tasks.dispatch(*window, OutputsMsg::Refresh);
        }
    }

    fn open_screenshot(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        location: PathBuf,
        title: String,
    ) -> Result<(), DesktopError> {
        let key = TaskKey::window(window_id, "outputs.screenshot");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let image = std::fs::read(&location)
                .ok()
                .and_then(|bytes| decode_image_rgba8_bytes(&bytes).ok());
            match image {
                Some((width, height, rgba)) => {
                    TaskOutcome::done(ConversationMsg::MarkdownImageLightboxReady {
                        title,
                        width,
                        height,
                        rgba,
                    })
                }
                // The list then says so if it was cleaned up.
                None => {
                    TaskOutcome::done(OutputsMsg::ScreenshotUnreadable).with(OutputsMsg::Refresh)
                }
            }
        });
        self.run_task(cx, context, work)
    }

    pub(super) fn act_on_output(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        conversation_id: String,
        act: OutputAct,
    ) -> Result<(), DesktopError> {
        let shell = store.shell();
        let outputs = store.outputs();
        let is_beside = !shell.active_tab().get_untracked().is_full_page();
        let fits_any_conversation = !matches!(act, OutputAct::ShowStep(_));
        let is_own = shell.active_conversation_id().get_untracked() == conversation_id;
        if is_beside
            && (is_own || fits_any_conversation)
            && self.act_here(window_id, cx, context, store, &act)?
        {
            return Ok(());
        }
        // What the window shows may be older than the list.
        outputs.awaited().set(Some((conversation_id.clone(), act)));
        self.select_conversation(window_id, cx, &conversation_id)?;
        if outputs.awaited().with(Option::is_none) {
            return Ok(());
        }
        if !is_beside && !outputs.covers().get_untracked() {
            self.show_outputs_beside_conversation(window_id, cx, store)?;
        }
        let is_loaded = self.dispatch_context_for(window_id, context).is_none();
        self.act_on_arrival(window_id, cx, context, store, is_loaded)
    }

    /// Another conversation that was opened since takes precedence.
    fn act_on_arrival(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        is_loaded: bool,
    ) -> Result<(), DesktopError> {
        let awaited = store.outputs().awaited();
        let Some((conversation, act)) = awaited.get_untracked() else {
            return Ok(());
        };
        let is_shown = store.shell().active_conversation_id().get_untracked() == conversation
            && !store.shell().active_tab().get_untracked().is_full_page();
        if !is_shown && !is_loaded {
            return Ok(());
        }
        awaited.set(None);
        if !is_shown || self.act_here(window_id, cx, context, store, &act)? {
            return Ok(());
        }
        if !is_loaded {
            awaited.set(Some((conversation, act)));
            return Ok(());
        }
        let message = match &act {
            OutputAct::ShowStep(_) => "这个步骤已不在会话中",
            OutputAct::OpenFile(location) if location.is_file() => "文件不在这个会话的工作区里",
            _ => FILE_GONE,
        };
        self.show_toast(store, "info", message);
        self.sync_window_toast(window_id, cx)
    }

    /// In the conversation that is shown. Returns whether it could be done there.
    fn act_here(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        act: &OutputAct,
    ) -> Result<bool, DesktopError> {
        let own_path = |app: &Self, location: &Path| -> Result<Option<String>, DesktopError> {
            let root = app.active_workspace_root(store)?;
            Ok(root.and_then(|root| within(&root, location)))
        };
        match act {
            OutputAct::ShowStep(step) => {
                if !self.show_step(store, step)? {
                    return Ok(false);
                }
            }
            OutputAct::OpenFile(location) => {
                let Some(path) = own_path(self, location)? else {
                    return Ok(false);
                };
                self.open_activity_detail(window_id, cx, WorkbenchTab::Files, None)?;
                self.select_workspace_file_with_ctx(window_id, cx, context, &path)?;
                return Ok(true);
            }
            OutputAct::QuoteFile(location) => {
                let active = store.shell().active_conversation_id().get_untracked();
                if self.guard_conversation_writable(window_id, cx, &active)? {
                    return Ok(true);
                }
                let path = own_path(self, location)?;
                let path = path.unwrap_or_else(|| location.display().to_string());
                let draft = store.conversation().composer().draft_prompt();
                let draft = append_mention(&draft.get_untracked(), &path);
                self.set_active_draft_prompt(window_id, cx, draft);
                self.tell_quoted(window_id, cx, store)?;
            }
            OutputAct::QuoteScreenshot(location) => {
                let paths = vec![location.clone()];
                self.attach_composer_files_with_ctx(window_id, cx, context, paths)?;
                self.focus_composer(window_id, cx);
            }
            OutputAct::QuoteTest(text) => {
                let active = store.shell().active_conversation_id().get_untracked();
                if !self.guard_conversation_writable(window_id, cx, &active)? {
                    self.quote_in_draft(window_id, cx, text)?;
                }
            }
        }
        // What it led to would be under the panel.
        if store.outputs().covers().get_untracked() {
            store.outputs().beside_conversation().set(false);
        }
        Ok(true)
    }

    fn show_step(
        &mut self,
        store: Store<WorkbenchStore>,
        step: &str,
    ) -> Result<bool, DesktopError> {
        let active = store.shell().active_conversation_id().get_untracked();
        let conversation = ConversationId::new(&active).map_err(HarnessError::from)?;
        let (messages, trajectory) = {
            let harness = self.harness_read();
            (
                harness.conversation_messages(&conversation)?,
                harness.conversation_trajectory(&conversation)?,
            )
        };
        let rows_with = |expanded: &HashSet<String>| {
            self.timeline_rows_with(store, &messages, Some(&trajectory), expanded)
        };
        let Some(rows) = rows_leading_to(rows_with, step) else {
            return Ok(false);
        };
        self.composer.expanded_timeline_ids.extend(rows);
        self.project_timeline(store, &messages, &trajectory);
        let shown = store.conversation().timeline().timeline_entries();
        if !shown.with(|rows| rows.iter().any(|row| row.id == step)) {
            return Ok(false);
        }
        store.outputs().step_to_show().set(Some(step.to_owned()));
        Ok(true)
    }
}
