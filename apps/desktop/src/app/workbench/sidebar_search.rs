use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use lilia_contracts::ExpectedRevision;
use lilia_harness::{ConversationId, LiliaHarnessRuntime, MessageSearch, TextQuery};
use lilia_product::{
    CommandError, ConversationChange, ProductCommand, ProductService, clean_label, same_label,
};
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::project_page::user_command;
use crate::app::turn::search_matches_for_entries;
use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{DesktopMessage, ShellMsg};
use crate::store::{
    AwaitedMessage, ConversationStoreStoreFields, MessageHits, ShellStoreStoreFields,
    TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};

/// How long the user has to pause before a search starts.
const TYPING_PAUSE: Duration = Duration::from_millis(180);
/// How long a change to the conversations waits for more of them.
const CHANGE_PAUSE: Duration = Duration::from_millis(500);

struct PendingSearch {
    query: String,
    at: Instant,
}

/// The search for messages in the sidebar of one window.
#[derive(Default)]
pub struct SidebarSearch {
    pending: Option<PendingSearch>,
    is_running: bool,
    /// An answer with another number is not wanted any more.
    number: Arc<AtomicU64>,
    /// Keeps the texts it read while the search is open.
    texts: Option<Arc<MessageSearch>>,
}

impl SidebarSearch {
    fn due_at(&self) -> Option<Instant> {
        let pending = self.pending.as_ref().filter(|_| !self.is_running)?;
        Some(pending.at)
    }

    fn cancel(&mut self) {
        self.pending = None;
        self.is_running = false;
        self.number.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn number(&self) -> u64 {
        self.number.load(Ordering::Acquire)
    }

    fn texts(&mut self, harness: &RwLock<LiliaHarnessRuntime>) -> Arc<MessageSearch> {
        let open = || {
            let harness = harness.read().unwrap_or_else(|error| error.into_inner());
            Arc::new(harness.message_search())
        };
        Arc::clone(self.texts.get_or_insert_with(open))
    }
}

impl Drop for SidebarSearch {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LabelEdit {
    Toggle,
    Add,
}

fn hits_for(
    search: &MessageSearch,
    query: &str,
    is_wanted: impl Fn() -> bool + Sync,
) -> Option<MessageHits> {
    let found = match TextQuery::new(query) {
        Some(text) => search
            .search(&text, is_wanted)
            .unwrap_or_else(|_| Some(Default::default()))?,
        None => Default::default(),
    };
    Some(MessageHits {
        query: query.to_owned(),
        found,
    })
}

/// With the revision of right now: another writer only gets in between by chance.
fn edit_label(
    service: &ProductService,
    id: &ConversationId,
    label: &str,
    edit: LabelEdit,
) -> Result<Vec<String>, CommandError> {
    let mut seen = service.conversation(id)?;
    loop {
        let mut labels = seen.labels.clone();
        labels.retain(|own| !same_label(own, label));
        if labels.len() == seen.labels.len() {
            labels.push(label.to_owned());
        } else if edit == LabelEdit::Add {
            return Ok(seen.labels);
        }
        let mut meta = user_command()?;
        meta.expected_revision = Some(ExpectedRevision::from(seen.revision));
        let command = ProductCommand::ChangeConversation {
            id: id.clone(),
            change: ConversationChange::SetLabels(labels),
        };
        match service.execute(&meta, &command) {
            Ok(_) => return Ok(service.conversation(id)?.labels),
            Err(CommandError::Stale { .. }) => seen = service.conversation(id)?,
            Err(error) => return Err(error),
        }
    }
}

impl LiliaDesktopApp {
    pub(super) fn toggle_sidebar_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let opens = !shell.sidebar_search_open().get_untracked();
        shell.sidebar_search_open().set(opens);
        if !opens {
            shell.sidebar_search().set(String::new());
            shell.sidebar_message_matches().set(Arc::default());
            shell.sidebar_tags().set(Vec::new());
            session.sidebar_search.cancel();
            session.sidebar_search.texts = None;
        }
        cx.flush_reactive()?;
        if opens
            && let Some(session) = self.windows.get(&window_id)
            && let Some(node) = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::SIDEBAR_SEARCH)
        {
            let _ = cx.focus_node(session.document, node);
        }
        Ok(())
    }

    /// Searches for the text that the search field has now.
    pub(super) fn search_as_typed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let text = shell.sidebar_search().with(|query| query.trim().to_owned());
        let search = &mut session.sidebar_search;
        search.cancel();
        if text.is_empty() {
            shell.sidebar_message_matches().set(Arc::default());
        } else if session.program_context.is_some() {
            search.pending = Some(PendingSearch {
                query: text,
                at: Instant::now() + TYPING_PAUSE,
            });
        } else if let Some(hits) = hits_for(&search.texts(&harness), &text, || true) {
            shell.sidebar_message_matches().set(Arc::new(hits));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn show_message_hits(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        seq: u64,
        hits: MessageHits,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let is_asked = |query: &String| query.trim() == hits.query;
        if seq != session.sidebar_search.number() || !shell.sidebar_search().with(is_asked) {
            return Ok(());
        }
        session.sidebar_search.is_running = false;
        shell.sidebar_message_matches().set(Arc::new(hits));
        cx.flush_reactive()?;
        Ok(())
    }

    /// The conversations changed, and with them perhaps what the open searches find.
    pub(super) fn search_again_soon(&mut self) {
        let at = Instant::now() + CHANGE_PAUSE;
        for session in self.windows.values_mut() {
            let query = session.store.shell().sidebar_search().get_untracked();
            let query = query.trim();
            if !query.is_empty() {
                let search = PendingSearch {
                    query: query.to_owned(),
                    at,
                };
                session.sidebar_search.pending.get_or_insert(search);
            }
        }
    }

    pub(in crate::app) fn next_sidebar_search(&self) -> Option<Instant> {
        let searches = self.windows.values().map(|session| &session.sidebar_search);
        searches.filter_map(SidebarSearch::due_at).min()
    }

    pub(in crate::app) fn start_due_sidebar_searches(&mut self, now: Instant) {
        let harness = self.harness_arc();
        for session in self.windows.values_mut() {
            let search = &mut session.sidebar_search;
            if search.due_at().is_none_or(|at| now < at) {
                continue;
            }
            let Some(PendingSearch { query, .. }) = search.pending.take() else {
                continue;
            };
            let Some(context) = session.program_context.clone() else {
                continue;
            };
            search.is_running = true;
            let texts = search.texts(&harness);
            let (seq, latest) = (search.number(), Arc::clone(&search.number));
            std::thread::spawn(move || {
                let is_wanted = || latest.load(Ordering::Acquire) == seq;
                if let Some(hits) = hits_for(&texts, &query, is_wanted) {
                    let answer = ShellMsg::SidebarMessageSearchCompleted { seq, hits };
                    let answer = Box::new(answer.into());
                    context.dispatch(DesktopMessage::ForWindow(context.window_id(), answer));
                }
            });
        }
    }

    pub(super) fn toggle_sidebar_tag(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tag: String,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id) {
            session.store.shell().sidebar_tags().update(|tags| {
                let before = tags.len();
                tags.retain(|other| !same_label(other, &tag));
                if tags.len() == before {
                    tags.push(tag);
                }
            });
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn change_label(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        label: &str,
        edit: LabelEdit,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        if clean_label(label).is_none() {
            return Ok(());
        }
        let id = ConversationId::new(conversation_id).map_err(lilia_harness::HarnessError::from)?;
        let service = Arc::clone(self.harness_read().product_service());
        match edit_label(&service, &id, label, edit) {
            Ok(labels) => {
                for session in self.windows.values() {
                    session.store.shell().conversations().update(|rows| {
                        if let Some(row) = rows.iter_mut().find(|row| row.id == conversation_id) {
                            row.labels = labels.clone();
                        }
                    });
                }
            }
            Err(_) => {
                self.show_toast(store, "error", "标签没有保存，请重试");
                self.sync_window_toast(window_id, cx)?;
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    /// Opens the conversation at a message, with the search that found it.
    pub(super) fn open_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        message: AwaitedMessage,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let shell = store.shell();
        let conversation_id = message.conversation_id.clone();
        let is_shown = shell.active_conversation_id().get_untracked() == conversation_id
            && shell.active_tab().get_untracked() == WorkbenchTab::Conversation;
        let awaited = store.conversation().timeline().awaited_message();
        if is_shown && go_to_message(store, &message) {
            awaited.set(None);
            cx.flush_reactive()?;
            return Ok(());
        }
        // What the window shows may be older than what was found.
        awaited.set(Some(message));
        self.select_conversation(window_id, cx, &conversation_id)
    }

    /// Goes to the message the user chose if its conversation is the one that was loaded now.
    /// Another one that was opened since takes precedence.
    pub(super) fn show_awaited_message(&mut self, store: Store<WorkbenchStore>) {
        let awaited = store.conversation().timeline().awaited_message();
        let Some(message) = awaited.get_untracked() else {
            return;
        };
        awaited.set(None);
        let active = store.shell().active_conversation_id().get_untracked();
        if active == message.conversation_id && !go_to_message(store, &message) {
            self.show_toast(store, "info", "这条消息已不在会话中");
        }
    }
}

/// Whether the conversation that is shown has the message.
fn go_to_message(store: Store<WorkbenchStore>, message: &AwaitedMessage) -> bool {
    let timeline = store.conversation().timeline();
    let matches = timeline
        .timeline_entries()
        .with(|entries| search_matches_for_entries(entries, &message.query));
    let Some(at) = matches.iter().position(|id| *id == message.message_id) else {
        return false;
    };
    timeline.search_query().set(message.query.clone());
    timeline.search_match_ids().set(matches);
    timeline.search_active_index().set(at);
    timeline.search_open().set(true);
    true
}
