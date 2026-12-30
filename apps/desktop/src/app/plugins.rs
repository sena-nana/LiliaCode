//! What plugins add to the windows, and whether they may run, see `docs/design/user-plugins.md`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::ComposedPrompt;
use lilia_harness::{
    AgentMessage, ConversationId, HarnessError, LiliaTrajectoryView, PluginStart, ReloadOptions,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{AppContext, Entity, TextArea, TextSelection};
use nana_ui_platform::WindowId;

use super::{DesktopError, LiliaDesktopApp};
use crate::messages::{DesktopMessage, PluginMsg, SettingsMsg};
use crate::plugin_results::PanelKey;
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, OfferedPlugin, OutputAct, PluginOffer,
    PluginsStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, has_blocking_interaction_untracked,
    is_dock_pane_open_untracked,
};
use crate::timeline::{TimelineEntryRow, timeline_entries_with_cards, timeline_events};

/// Whoever pressed a key within this time may be typing.
const TYPING: Duration = Duration::from_secs(5);

impl LiliaDesktopApp {
    pub(super) fn handle_plugin_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: PluginMsg,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        match message {
            PluginMsg::AnswerOffer { allowed } => {
                self.answer_plugin_offer(window_id, cx, store, allowed)
            }
            PluginMsg::ShowInterface { plugin_id, shown } => {
                self.show_plugin_interface(window_id, cx, store, plugin_id, shown)
            }
            PluginMsg::InterfaceChosen(plugin_id) => {
                store.plugins().switching().update(|switching| {
                    switching.remove(&plugin_id);
                });
                Ok(cx.flush_reactive()?)
            }
            PluginMsg::RunCommand { plugin_id, command } => {
                let plugins = store.plugins().interfaces().get_untracked();
                let plugin = plugins.iter().find(|it| it.plugin_id == plugin_id);
                let composed = plugin.and_then(|plugin| {
                    let mut commands = plugin.ui.commands.iter();
                    Some(commands.find(|it| it.name == command)?.compose(""))
                });
                let Some(ComposedPrompt { text, cursor }) = composed else {
                    return Ok(());
                };
                let draft = store.conversation().composer().draft_prompt();
                let draft = draft.get_untracked();
                if draft.trim_start().starts_with('/') {
                    // The text would become a part of that command.
                    self.show_toast(store, "info", "请先发送或清空输入框中的命令");
                    return self.sync_window_toast(window_id, cx);
                }
                let before = match draft.trim_end() {
                    "" => String::new(),
                    draft => format!("{draft}\n\n"),
                };
                let composed = ComposedPrompt {
                    cursor: before.len() + cursor,
                    text: before + &text,
                };
                self.put_into_composer(window_id, cx, store, composed)
            }
            PluginMsg::Refreshed => {
                self.offer_new_plugins(window_id, cx, true)?;
                Ok(cx.flush_reactive()?)
            }
            PluginMsg::OpenPanel(key) => self.open_plugin_panel(window_id, cx, store, key),
            PluginMsg::ShowPanelStep => {
                let Some(last) = store.plugins().panel_result().get_untracked().last else {
                    return Ok(());
                };
                let conversation = store.shell().active_conversation_id().get_untracked();
                let act = OutputAct::ShowStep(last.row.clone());
                self.act_on_output(window_id, cx, context, store, conversation, act)?;
                Ok(cx.flush_reactive()?)
            }
        }
    }

    /// Takes over what the plugins that are switched on add now. What is no longer there goes away in
    /// every window: panels close, and cards become ordinary steps.
    pub(super) fn refresh_plugin_interfaces(
        &mut self,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let active = self.harness_read().active_plugin_interfaces();
        self.plugin_layouts.borrow_mut().set_interfaces(active);
        let interfaces = self.plugin_layouts.borrow().interfaces().clone();
        let windows: Vec<_> = self
            .windows
            .iter()
            .map(|(id, session)| (*id, session.store))
            .collect();
        for (window_id, store) in windows {
            let plugins = store.plugins();
            let is_new = plugins.interfaces().get_untracked() != interfaces;
            if is_new {
                plugins.interfaces().set(interfaces.clone());
            }
            let panel = plugins.panel().get_untracked();
            let is_there = panel.is_some_and(|key| key.find(&interfaces).is_some());
            if !is_there {
                set_if_changed(plugins.panel(), None);
                if is_dock_pane_open_untracked(store, WorkbenchTab::PluginPanel) {
                    self.toggle_right_panel(window_id, cx, WorkbenchTab::PluginPanel)?;
                }
            }
            if is_new {
                self.project_shown_conversation(store);
            }
        }
        Ok(cx.flush_reactive()?)
    }

    fn project_shown_conversation(&self, store: Store<WorkbenchStore>) {
        let shown = store.shell().active_conversation_id().get_untracked();
        let Ok(conversation) = ConversationId::new(&shown) else {
            return;
        };
        let harness = self.harness_read();
        let messages = harness.conversation_messages(&conversation);
        let trajectory = harness.conversation_trajectory(&conversation);
        drop(harness);
        if let (Ok(messages), Ok(trajectory)) = (messages, trajectory) {
            self.project_timeline(store, &messages, &trajectory);
        }
    }

    /// The timeline of the conversation `store` shows. The panel follows it.
    pub(super) fn timeline_rows(
        &self,
        store: Store<WorkbenchStore>,
        messages: &[AgentMessage],
        trajectory: Option<&LiliaTrajectoryView>,
    ) -> Vec<TimelineEntryRow> {
        let expanded = &self.composer.expanded_timeline_ids;
        self.timeline_rows_with(store, messages, trajectory, expanded)
    }

    pub(super) fn timeline_rows_with(
        &self,
        store: Store<WorkbenchStore>,
        messages: &[AgentMessage],
        trajectory: Option<&LiliaTrajectoryView>,
        expanded: &HashSet<String>,
    ) -> Vec<TimelineEntryRow> {
        let events = timeline_events(messages, trajectory);
        let panel = store.plugins().panel().get_untracked();
        let mut layouts = self.plugin_layouts.borrow_mut();
        let (cards, in_panel) = layouts.lay_out(messages, trajectory, &events, panel.as_ref());
        set_if_changed(store.plugins().panel_result(), in_panel);
        timeline_entries_with_cards(&events, expanded, &cards)
    }

    fn open_plugin_panel(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        key: PanelKey,
    ) -> Result<(), DesktopError> {
        let plugins = store.plugins();
        if key.find(&plugins.interfaces().get_untracked()).is_none() {
            return Ok(());
        }
        set_if_changed(plugins.panel(), Some(key));
        self.project_shown_conversation(store);
        self.open_activity_detail(window_id, cx, WorkbenchTab::PluginPanel, None)
    }

    fn show_plugin_interface(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        plugin_id: String,
        shown: bool,
    ) -> Result<(), DesktopError> {
        const FAILED: &str = "没有保存成功，请看过现在的内容后再试一次";
        let switching = store.plugins().switching();
        if switching.get_untracked().contains_key(&plugin_id) {
            return Ok(());
        }
        let rows = store.settings().user_plugins().get_untracked();
        let plugin = rows.iter().find(|row| row.plugin_id == plugin_id);
        let seen = plugin.and_then(|row| row.contents.interface.clone()?.ok());
        let seen = seen.filter(|_| shown);
        if let Some(context) = self.dispatch_context_for(window_id, None) {
            switching.update(|switching| {
                switching.insert(plugin_id.clone(), shown);
            });
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let harness = harness.read().unwrap_or_else(|err| err.into_inner());
                let chosen = harness.choose_plugin_interface(&plugin_id, seen.as_ref());
                let introspection = harness.inspect_runtime().ok();
                drop(harness);
                let completed = SettingsMsg::PluginOperationCompleted {
                    toast_tone: "info",
                    toast_msg: String::new(),
                    introspection,
                    error: chosen.is_err().then(|| String::from(FAILED)),
                };
                context.dispatch(completed.into());
                context.dispatch(PluginMsg::InterfaceChosen(plugin_id).into());
            });
            return Ok(cx.flush_reactive()?);
        }
        let chosen = self
            .harness_read()
            .choose_plugin_interface(&plugin_id, seen.as_ref());
        if chosen.is_err() {
            // The switch goes back.
            store.settings().user_plugins().set(rows);
            self.show_toast(store, "error", FAILED);
        }
        self.sync_runtime_introspection(store)?;
        self.refresh_plugin_interfaces(cx)?;
        self.sync_window_toast(window_id, cx)
    }

    /// Puts the composed text of a plugin's command into the composer, for the user to send. Returns
    /// whether `input` was one.
    pub(super) fn take_plugin_command(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        input: &str,
    ) -> Result<bool, DesktopError> {
        let interfaces = store.plugins().interfaces().get_untracked();
        let Some(composed) = crate::composer::composed_plugin_command(input, &interfaces) else {
            return Ok(false);
        };
        self.put_into_composer(window_id, cx, store, composed)?;
        Ok(true)
    }

    fn put_into_composer(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        composed: ComposedPrompt,
    ) -> Result<(), DesktopError> {
        let shown = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &shown)? {
            return Ok(());
        }
        self.set_active_draft_prompt(window_id, cx, composed.text);
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
        let composer = self.windows.get(&window_id).and_then(|session| {
            let targets = &session.targets;
            targets.mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
        });
        if let Some(composer) = composer {
            let composer = Entity::<TextArea>::from_stable_id(composer);
            cx.update_component(composer, |area, _| {
                area.state.selection = TextSelection::caret(composed.cursor);
            })?;
        }
        Ok(cx.flush_reactive()?)
    }

    pub(super) fn note_typing(&mut self, window_id: WindowId) {
        if let Some(session) = self.windows.get_mut(&window_id) {
            session.typed_at = Some(Instant::now());
        }
    }

    /// Asks about plugins that the user has not decided about, or does so later if that would get in
    /// the way of something. One window asks for all. `asked`: the user just looked for them.
    pub(super) fn offer_new_plugins(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        asked: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let is_asked = self
            .windows
            .values()
            .any(|session| session.store.plugins().offer().get_untracked().is_some());
        if is_asked {
            return Ok(());
        }
        // Shows what was just asked, which the offer then waits for.
        cx.flush_reactive()?;
        let is_typing = !asked && session.typed_at.is_some_and(|at| at.elapsed() < TYPING);
        let in_the_way = is_typing
            || has_blocking_interaction_untracked(store)
            || self.modal_overlay(window_id, cx).is_some();
        let is_due = store.plugins().offer_is_due();
        set_if_changed(is_due, in_the_way);
        if in_the_way {
            return Ok(());
        }
        let found = self.harness_read().list_user_plugins().unwrap_or_default();
        let plugins: Vec<_> = found
            .iter()
            .filter_map(OfferedPlugin::from_summary)
            .collect();
        if !plugins.is_empty() {
            store.plugins().offer().set(Some(PluginOffer {
                plugins,
                ..PluginOffer::default()
            }));
        }
        Ok(())
    }

    pub(super) fn offer_due_plugins(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let session = self.windows.get(&window_id);
        if session.is_some_and(|it| it.store.plugins().offer_is_due().get_untracked()) {
            self.offer_new_plugins(window_id, cx, false)?;
        }
        Ok(())
    }

    pub(super) fn answer_plugin_offer(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        allowed: bool,
    ) -> Result<(), DesktopError> {
        let offer = store.plugins().offer();
        let Some(PluginOffer { plugins, ticked }) = offer.get_untracked() else {
            return Ok(());
        };
        let (allow, decline): (Vec<_>, Vec<_>) = plugins
            .into_iter()
            .partition(|plugin| allowed && ticked.contains(&plugin.start.plugin_id));
        if allowed && allow.is_empty() {
            return Ok(());
        }
        offer.set(None);
        let decline: Vec<_> = decline
            .into_iter()
            .map(|plugin| (plugin.start, plugin.version))
            .collect();
        let remembered = match decline.is_empty() {
            true => Ok(()),
            false => self.harness_read().decline_user_plugins(&decline),
        };
        if remembered.is_err() {
            self.show_toast(store, "error", "没有保存成功，下次启动时会再次询问");
        } else if !allowed {
            self.show_toast(store, "info", "以后可以在设置的“本地扩展”中允许运行");
        }
        if !allow.is_empty() {
            let allow = allow.into_iter().map(|plugin| plugin.start).collect();
            self.allow_plugins(window_id, cx, allow)?;
        }
        // The project may have come to run something meanwhile.
        self.refresh_project_commands(store);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)
    }

    /// Allows and starts plugins as they were seen.
    pub fn allow_plugins(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        seen: Vec<PluginStart>,
    ) -> Result<(), DesktopError> {
        self.start_plugin(window_id, cx, move |harness| {
            let mut started = Vec::new();
            let mut failed = Vec::new();
            for start in &seen {
                match harness.allow_user_plugin(start, &ReloadOptions::default()) {
                    Ok(receipt) => started.push(format!("`{}`", receipt.plugin_id)),
                    Err(err) => {
                        failed.push(format!(
                            "扩展 `{}`：{}",
                            start.plugin_id,
                            err.user_message()
                        ));
                    }
                }
            }
            if failed.is_empty() {
                Ok(format!("已允许并启用扩展 {}", started.join("、")))
            } else {
                Err(HarnessError::Agent(failed.join("；")))
            }
        })
    }

    /// A window is gone, and perhaps was the one that asked. What it showed can no longer be read.
    pub(super) fn hand_on_plugin_offer(&self) {
        if let Some(session) = self.windows.values().next() {
            session.store.plugins().offer_is_due().set(true);
        }
    }

    pub(super) fn plugin_panel_title(&self, store: Store<WorkbenchStore>) -> Option<Arc<str>> {
        let key = store.plugins().panel().get_untracked()?;
        let interfaces = store.plugins().interfaces().get_untracked();
        let (plugin, panel) = key.find(&interfaces)?;
        Some(Arc::from(format!("{} · {}", plugin.name, panel.title)))
    }
}

fn set_if_changed<P: StorePath<Value: PartialEq + Clone>>(path: P, value: P::Value) {
    if path.get_untracked() != value {
        path.set(value);
    }
}
