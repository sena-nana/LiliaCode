//! What the agent is told in later conversations, and what the window shows and edits of it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use lilia_contracts::{
    ConversationId, MemoryAuthor, MemoryContent, MemoryScope, MemoryState, MemoryVersion,
    ProductMemory,
};
use lilia_product::{
    MEMORIES_PER_MESSAGE, MEMORY_MAX_CHARS, MEMORY_TITLE_MAX_CHARS, MemoryChange, MemoryLikeness,
    MemoryPairs, MemoryPatch, MemoryPlace, are_kept_apart, is_memory_unused,
    memory_use_unknown_since,
};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{ShellStoreStoreFields, VersionHistory, WorkbenchStore, WorkbenchStoreStoreFields};

/// The key of the memory that is being written.
pub const NEW_MEMORY: &str = "new:memory";
/// How many memories are listed at a time.
pub const MEMORIES_AT_ONCE: usize = 50;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MemoryTab {
    #[default]
    Active,
    /// What the user may want to merge or put away.
    Tidy,
    Disabled,
    Archived,
}

impl MemoryTab {
    pub const ALL: [Self; 4] = [Self::Active, Self::Tidy, Self::Disabled, Self::Archived];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Active => "有效",
            Self::Tidy => "待整理",
            Self::Disabled => "已停用",
            Self::Archived => "已归档",
        }
    }

    /// Where memories of this state are listed.
    pub const fn of(state: MemoryState) -> Self {
        match state {
            MemoryState::Active => Self::Active,
            MemoryState::Disabled => Self::Disabled,
            MemoryState::Archived => Self::Archived,
        }
    }

    /// The state of what it lists.
    const fn state(self) -> Option<MemoryState> {
        match self {
            Self::Active => Some(MemoryState::Active),
            Self::Tidy => None,
            Self::Disabled => Some(MemoryState::Disabled),
            Self::Archived => Some(MemoryState::Archived),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryFilter {
    pub place: Option<PlaceFilter>,
    pub source: Option<MemoryAuthor>,
    pub updated: Option<UpdatedFilter>,
    pub provided: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaceFilter {
    Global,
    Project(String),
    Conversations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatedFilter {
    Week,
    Month,
    Earlier,
}

impl UpdatedFilter {
    pub const ALL: [Self; 3] = [Self::Week, Self::Month, Self::Earlier];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Week => "最近 7 天",
            Self::Month => "最近 30 天",
            Self::Earlier => "更早",
        }
    }

    fn holds(self, updated_at: i64, now: i64) -> bool {
        let days = (now - updated_at).div_euclid(DAY_MS);
        match self {
            Self::Week => days < 7,
            Self::Month => days < 30,
            Self::Earlier => days >= 30,
        }
    }
}

impl MemoryFilter {
    /// How many of them are set.
    pub fn count(&self) -> usize {
        [
            self.place.is_some(),
            self.source.is_some(),
            self.updated.is_some(),
            self.provided.is_some(),
        ]
        .into_iter()
        .filter(|set| *set)
        .count()
    }

    fn holds(&self, memory: &ProductMemory, now: i64) -> bool {
        let place = self.place.as_ref().is_none_or(|place| match place {
            PlaceFilter::Global => memory.scope == MemoryScope::Global,
            PlaceFilter::Project(id) => {
                let own = memory.project_id.as_ref();
                memory.scope == MemoryScope::Project && own.is_some_and(|own| own.as_str() == id)
            }
            PlaceFilter::Conversations => memory.scope == MemoryScope::Conversation,
        });
        place
            && self.source.is_none_or(|source| source == memory.origin)
            && self
                .updated
                .is_none_or(|updated| updated.holds(memory.updated_at, now))
            && self
                .provided
                .is_none_or(|provided| provided == (memory.provided_count > 0))
    }
}

pub const MEMORY_SOURCES: [MemoryAuthor; 4] = [
    MemoryAuthor::Manual,
    MemoryAuthor::Agent,
    MemoryAuthor::AutoExtracted,
    MemoryAuthor::Imported,
];

pub const fn memory_source(author: MemoryAuthor) -> &'static str {
    match author {
        MemoryAuthor::Manual => "手动添加",
        MemoryAuthor::Agent => "代理添加",
        MemoryAuthor::AutoExtracted => "自动提取",
        MemoryAuthor::Imported => "旧版导入",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct MemoriesStore {
    /// Of every state, the last changed first.
    pub all: Vec<ProductMemory>,
    pub loaded: bool,
    pub read_failed: bool,
    pub search: String,
    pub filter: MemoryFilter,
    pub tab: MemoryTab,
    /// How many times the user asked for more of the list.
    pub more: usize,
    /// The id of a memory, or [`NEW_MEMORY`].
    pub selected: String,
    /// What the user entered and is not saved, by the same keys.
    pub drafts: BTreeMap<String, MemoryDraft>,
    pub origin: Option<MemoryOrigin>,
    /// The versions of the selected memory, while they are shown in place of it.
    pub history: Option<MemoryHistory>,
    /// The button that shows the versions is to get the focus.
    pub history_button_takes_focus: bool,
    /// `None` until the memories were compared.
    pub pairs: Option<MemoryPairs>,
    pub tidied: Option<Tidied>,
    pub merging: Option<MemoryMerging>,
    /// The dialog may be closed while the text in it is kept.
    pub merging_open: bool,
    /// Those of other pairs that are on their way or that the user wrote a text for.
    pub merges_aside: Vec<MemoryMerging>,
    pub merged: Option<MemoryMerged>,
    /// The turns below whose answer the memories are listed.
    pub open_uses: HashSet<String>,
    /// Where the text of that time is shown.
    pub shown_texts: HashSet<MemoryUse>,
    /// What the user wanted from there and could not be saved, by the memory.
    pub failed_uses: HashMap<String, MemoryChange>,
}

/// A memory below the answer of a turn.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MemoryUse {
    pub turn: String,
    pub id: String,
}

/// What the user last decided on in the list of what may need tidying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tidied {
    pub at: Instant,
    /// The answer did not come yet.
    pub is_waiting: bool,
    /// The key of what is shown in its place afterwards.
    pub next: Option<String>,
}

impl Tidied {
    /// A second press right after the first is meant for the same thing, but the next one has
    /// moved there.
    pub fn is_double(&self, limit: Duration) -> bool {
        self.at.elapsed() < limit
    }
}

pub type MemoryHistory = VersionHistory<MemoryVersion>;

/// What the versions of the selected memory tell about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryOrigin {
    pub id: String,
    pub current: MemoryVersion,
    /// The conversation it was first written in.
    pub conversation: Option<ConversationId>,
}

/// What the user can change of a memory and saves together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryForm {
    pub content: MemoryContent,
    /// `None` if it belongs to something that nobody knows any more.
    pub place: Option<MemoryPlace>,
    pub always: bool,
}

impl MemoryForm {
    pub fn of(memory: &ProductMemory) -> Self {
        Self {
            content: memory.content.clone(),
            place: place_of(memory),
            always: memory.always,
        }
    }

    fn blank() -> Self {
        Self {
            place: Some(MemoryPlace::Global),
            always: true,
            ..Self::default()
        }
    }

    /// The names of what differs, in the order of the detail.
    fn differences(&self, other: &Self) -> Vec<&'static str> {
        [
            ("标题", self.content.title != other.content.title),
            ("内容", self.content.text != other.content.text),
            ("范围", self.place != other.place),
            ("标签", self.content.tags != other.content.tags),
            ("始终提供", self.always != other.always),
        ]
        .into_iter()
        .filter_map(|(name, differs)| differs.then_some(name))
        .collect()
    }

    /// What the user changed since `seen`, on top of `now`.
    fn put_on(&self, seen: &Self, now: &Self) -> Self {
        fn pick<T: PartialEq + Clone>(own: &T, seen: &T, now: &T) -> T {
            if own == seen { now } else { own }.clone()
        }
        Self {
            content: MemoryContent {
                title: pick(&self.content.title, &seen.content.title, &now.content.title),
                text: pick(&self.content.text, &seen.content.text, &now.content.text),
                tags: pick(&self.content.tags, &seen.content.tags, &now.content.tags),
            },
            place: pick(&self.place, &seen.place, &now.place),
            always: pick(&self.always, &seen.always, &now.always),
        }
    }
}

fn place_of(memory: &ProductMemory) -> Option<MemoryPlace> {
    match memory.scope {
        MemoryScope::Global => Some(MemoryPlace::Global),
        MemoryScope::Project => memory.project_id.clone().map(MemoryPlace::Project),
        MemoryScope::Conversation => {
            let conversation = memory.conversation_id.clone();
            conversation.map(MemoryPlace::Conversation)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryDraft {
    /// The memory as the user saw it. `None` for a new one.
    pub base: Option<ProductMemory>,
    pub form: MemoryForm,
    /// What is on its way to be saved.
    pub sent: Option<MemoryForm>,
    /// Why saving failed.
    pub failed: Option<String>,
}

impl MemoryDraft {
    fn of(memory: &ProductMemory) -> Self {
        Self {
            base: Some(memory.clone()),
            form: MemoryForm::of(memory),
            sent: None,
            failed: None,
        }
    }

    pub fn blank() -> Self {
        Self {
            base: None,
            form: MemoryForm::blank(),
            sent: None,
            failed: None,
        }
    }

    fn start(&self) -> MemoryForm {
        let base = self.base.as_ref();
        base.map_or_else(MemoryForm::blank, MemoryForm::of)
    }

    /// Whether the user would lose anything without the draft.
    pub fn is_edited(&self) -> bool {
        self.form != self.start()
    }

    pub fn conflicts_with(&self, current: &ProductMemory) -> bool {
        let base = self.base.as_ref();
        self.sent.is_none()
            && base.is_some_and(|base| MemoryForm::of(base) != MemoryForm::of(current))
    }

    /// What the user has to change before this can be saved. Older homes have longer texts, which
    /// may stay.
    pub fn problem(&self) -> Option<&'static str> {
        let start = self.start().content;
        let is_long = |text: &str, before: &str, limit| {
            text.trim() != before.trim() && text.trim().chars().count() > limit
        };
        let own = &self.form.content;
        if is_long(&own.title, &start.title, MEMORY_TITLE_MAX_CHARS) {
            Some("标题太长，请缩短")
        } else if is_long(&own.text, &start.text, MEMORY_MAX_CHARS) {
            Some("内容太长，请缩短")
        } else {
            None
        }
    }

    /// `current` is the memory as it is stored.
    pub fn can_save(&self, current: Option<&ProductMemory>) -> bool {
        let is_free = match (&self.base, current) {
            (Some(_), Some(current)) => !self.conflicts_with(current),
            (Some(_), None) => false,
            (None, _) => true,
        };
        let content = &self.form.content;
        is_free
            && self.sent.is_none()
            && self.is_edited()
            && self.problem().is_none()
            && !content.title.trim().is_empty()
            && !content.text.trim().is_empty()
    }

    /// Only what the user changed.
    pub fn patch(&self) -> MemoryPatch {
        let start = self.start();
        let form = &self.form;
        MemoryPatch {
            content: (form.content != start.content).then(|| form.content.clone()),
            place: form.place.clone().filter(|_| form.place != start.place),
            always: (form.always != start.always).then_some(form.always),
            feedback: None,
        }
    }

    /// The edits now stand on `memory`.
    pub fn rebase(&mut self, memory: &ProductMemory) {
        let start = self.start();
        self.stand_on(&start, memory);
    }

    /// What was sent is stored as `memory`. What the user entered meanwhile stays.
    pub fn after_save(&mut self, memory: &ProductMemory) {
        if let Some(sent) = self.sent.take() {
            self.stand_on(&sent, memory);
        }
    }

    fn stand_on(&mut self, seen: &MemoryForm, memory: &ProductMemory) {
        self.form = self.form.put_on(seen, &MemoryForm::of(memory));
        self.base = Some(memory.clone());
        self.failed = None;
    }

    pub fn unsaved_text(&self) -> String {
        let names = self.start().differences(&self.form).join("、");
        if self.base.is_none() || names.is_empty() {
            return String::from("你写的内容还没保存。");
        }
        format!("你对{names}的修改还没保存。")
    }

    /// What others changed since the user looked, and what of the user is waiting.
    pub fn conflict_text(&self, current: &ProductMemory) -> String {
        let changed = self.start().differences(&MemoryForm::of(current));
        format!("{}有改动。{}", changed.join("、"), self.unsaved_text())
    }
}

/// The memory as it is stored.
pub fn find_memory(store: Store<WorkbenchStore>, id: &str) -> Option<ProductMemory> {
    let all = store.memories().all();
    all.with(|all| all.iter().find(|one| one.id.as_str() == id).cloned())
}

pub fn memory_untracked(store: Store<WorkbenchStore>, id: &str) -> Option<ProductMemory> {
    untrack(|| find_memory(store, id))
}

/// Opens the memory with this key, or none.
pub fn show_memory(store: Store<WorkbenchStore>, key: String) {
    let memories = store.memories();
    memories.history().set(None);
    memories.selected().set(key);
}

/// Changes what the user entered, beginning with what is stored. A draft that says nothing new
/// ends.
pub fn edit_memory(store: Store<WorkbenchStore>, key: &str, edit: impl FnOnce(&mut MemoryDraft)) {
    let current = memory_untracked(store, key);
    store.memories().drafts().update(|drafts| {
        if !drafts.contains_key(key) {
            let Some(current) = &current else {
                return;
            };
            drafts.insert(key.to_owned(), MemoryDraft::of(current));
        }
        if let Some(draft) = drafts.get_mut(key) {
            edit(draft);
            if draft.base.is_some() && draft.sent.is_none() && !draft.is_edited() {
                drafts.remove(key);
            }
        }
    });
}

/// Moves a draft on whose memory changed only in what the draft does not show, or to what the user
/// entered.
pub fn settle_memory(store: Store<WorkbenchStore>, id: &str) {
    let Some(current) = memory_untracked(store, id) else {
        return;
    };
    let drafts = store.memories().drafts();
    if !drafts.with(|drafts| drafts.get(id).is_some_and(|draft| draft.sent.is_none())) {
        return;
    }
    edit_memory(store, id, |draft| {
        if !draft.conflicts_with(&current) || draft.form == MemoryForm::of(&current) {
            draft.base = Some(current);
        }
    });
}

/// What the user calls the place where a memory applies.
pub fn place_name(store: Store<WorkbenchStore>, place: Option<&MemoryPlace>) -> String {
    match place {
        Some(MemoryPlace::Global) => String::from("全局"),
        Some(MemoryPlace::Conversation(_)) => String::from("会话"),
        Some(MemoryPlace::Project(id)) => store
            .shell()
            .projects()
            .with(|projects| {
                let own = projects.iter().find(|one| one.id == id.as_str());
                own.map(|own| own.name.clone())
            })
            .unwrap_or_else(|| String::from("项目已删除")),
        None => String::from("项目已删除"),
    }
}

/// Whether more memories are always provided where one of `place` applies than fit in a message.
/// It counts as one of them.
pub fn has_too_many_always(all: &[ProductMemory], key: &str, place: Option<&MemoryPlace>) -> bool {
    let others = || {
        let others = all.iter().filter(|one| one.id.as_str() != key);
        others.filter(|one| one.always && one.state == MemoryState::Active)
    };
    let of_project = |project: &str| {
        let in_project = |one: &&ProductMemory| {
            let own = one.project_id.as_ref();
            one.scope == MemoryScope::Project && own.is_some_and(|own| own.as_str() == project)
        };
        others().filter(in_project).count()
    };
    let global = others().filter(|one| one.scope == MemoryScope::Global);
    let beside = match place {
        Some(MemoryPlace::Project(id)) => of_project(id.as_str()),
        Some(MemoryPlace::Global) => {
            let projects = others().filter_map(|one| one.project_id.as_ref());
            let counts = projects.map(|project| of_project(project.as_str()));
            counts.max().unwrap_or(0)
        }
        _ => 0,
    };
    global.count() + beside + 1 > MEMORIES_PER_MESSAGE
}

/// A memory as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MemoryRow {
    pub key: String,
    pub title: String,
    /// The first line of the content.
    pub line: String,
    pub place: String,
    pub source: &'static str,
    pub updated_at: Option<i64>,
    pub usage: Option<MemoryUsage>,
    pub always: bool,
    pub unsaved: bool,
}

/// How often a memory was provided, or since when that is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryUsage {
    Provided { count: u64, last: Option<i64> },
    NotSince(i64),
}

impl MemoryUsage {
    pub fn of(memory: &ProductMemory) -> Self {
        match memory.provided_count {
            0 => Self::NotSince(memory.counted_since),
            count => Self::Provided {
                count,
                last: memory.last_provided_at,
            },
        }
    }
}

fn first_line(text: &str) -> String {
    let mut lines = text.lines().map(str::trim);
    lines.find(|line| !line.is_empty()).unwrap_or("").to_owned()
}

fn row_of(
    store: Store<WorkbenchStore>,
    key: &str,
    form: &MemoryForm,
    source: MemoryAuthor,
) -> MemoryRow {
    MemoryRow {
        key: key.to_owned(),
        title: form.content.title.clone(),
        line: first_line(&form.content.text),
        place: place_name(store, form.place.as_ref()),
        source: memory_source(source),
        updated_at: None,
        usage: None,
        always: form.always,
        unsaved: false,
    }
}

pub fn row_of_memory(store: Store<WorkbenchStore>, memory: &ProductMemory) -> MemoryRow {
    MemoryRow {
        updated_at: Some(memory.updated_at),
        usage: Some(MemoryUsage::of(memory)),
        ..row_of(
            store,
            memory.id.as_str(),
            &MemoryForm::of(memory),
            memory.origin,
        )
    }
}

fn is_found(content: &MemoryContent, search: &str) -> bool {
    search.is_empty()
        || [&content.title, &content.text]
            .into_iter()
            .chain(&content.tags)
            .any(|text| text.to_lowercase().contains(search))
}

/// What the tab holds that fits the search and the filter, before it first what is not stored.
pub fn listed_memories(store: Store<WorkbenchStore>) -> Vec<MemoryRow> {
    let memories = store.memories();
    let search = memories.search().get().trim().to_lowercase();
    let filter = memories.filter().get();
    let tab = memories.tab().get();
    // The filter looks at days, not at the running time.
    let now = store.shell().now_unix_ms().get();
    memories.drafts().with(|drafts| {
        memories.all().with(|all| {
            let is_stored = |key: &str| all.iter().any(|one| one.id.as_str() == key);
            let unstored = drafts.iter().filter(|(key, draft)| {
                tab == MemoryTab::Active && draft.is_edited() && !is_stored(key)
            });
            let unstored = unstored.map(|(key, draft)| {
                let mut row = row_of(store, key, &draft.form, MemoryAuthor::Manual);
                row.unsaved = true;
                if row.title.trim().is_empty() {
                    row.title = String::from("没有标题的记忆");
                }
                row
            });
            let wanted = all.iter().filter(|one| {
                Some(one.state) == tab.state()
                    && filter.holds(one, now)
                    && is_found(&one.content, &search)
            });
            let wanted = wanted.map(|one| MemoryRow {
                unsaved: drafts
                    .get(one.id.as_str())
                    .is_some_and(MemoryDraft::is_edited),
                ..row_of_memory(store, one)
            });
            unstored.chain(wanted).collect()
        })
    })
}

pub fn count_memories(store: Store<WorkbenchStore>, tab: MemoryTab) -> usize {
    let Some(state) = tab.state() else {
        return tidying(store, |_| true).count();
    };
    let all = store.memories().all();
    all.with(|all| all.iter().filter(|one| one.state == state).count())
}

/// What the user may want to tidy up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tidying {
    pub duplicates: Vec<[ProductMemory; 2]>,
    pub conflicts: Vec<[ProductMemory; 2]>,
    pub unused: Vec<ProductMemory>,
    /// Since when the use is counted, if nothing is known yet about the use of any memory.
    pub unknown_since: Option<i64>,
}

impl Tidying {
    pub fn count(&self) -> usize {
        self.duplicates.len() + self.conflicts.len() + self.unused.len()
    }

    /// The keys of all of them in the order they are shown in.
    pub fn keys(&self) -> Vec<String> {
        let pairs = self.duplicates.iter().chain(&self.conflicts);
        let unused = self.unused.iter().map(|one| one.id.as_str().to_owned());
        pairs.map(pair_key).chain(unused).collect()
    }
}

pub fn pair_key([a, b]: &[ProductMemory; 2]) -> String {
    format!("{}.{}", a.id.as_str(), b.id.as_str())
}

/// What was found when it was last looked for, as far as that still holds, and of that what is
/// `wanted`.
fn tidying(store: Store<WorkbenchStore>, wanted: impl Fn(&ProductMemory) -> bool) -> Tidying {
    let memories = store.memories();
    let now = store.shell().now_unix_ms().get();
    memories.all().with(|all| {
        let active: HashMap<_, _> = all
            .iter()
            .filter(|memory| memory.state == MemoryState::Active)
            .map(|memory| (&memory.id, memory))
            .collect();
        let mut tidying = Tidying {
            unused: all
                .iter()
                .filter(|memory| is_memory_unused(memory, now) && wanted(memory))
                .cloned()
                .collect(),
            unknown_since: memory_use_unknown_since(all, now),
            ..Tidying::default()
        };
        memories.pairs().with(|pairs| {
            for pair in pairs.iter().flat_map(|pairs| &pairs.items) {
                let both = active.get(&pair.newer).zip(active.get(&pair.older));
                let Some((newer, older)) = both.filter(|(a, b)| !are_kept_apart(a, b)) else {
                    continue;
                };
                if wanted(newer) || wanted(older) {
                    let group = match pair.likeness {
                        MemoryLikeness::Duplicate => &mut tidying.duplicates,
                        MemoryLikeness::Conflict => &mut tidying.conflicts,
                    };
                    group.push([(*newer).clone(), (*older).clone()]);
                }
            }
        });
        tidying
    })
}

/// What of it fits the search and the filter.
pub fn listed_tidying(store: Store<WorkbenchStore>) -> Tidying {
    let memories = store.memories();
    let search = memories.search().get().trim().to_lowercase();
    let filter = memories.filter().get();
    let now = store.shell().now_unix_ms().get();
    tidying(store, |memory| {
        filter.holds(memory, now) && is_found(&memory.content, &search)
    })
}

pub const MERGE_CHANGED: &str = "其中一条刚有新的修改，请再看一次";

/// Two memories that the user is about to merge.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryMerging {
    /// As the user sees them.
    pub pair: [ProductMemory; 2],
    /// Which of them stays.
    pub kept: usize,
    /// What that one is to say.
    pub text: String,
    /// It is on its way to be saved.
    pub sent: bool,
    /// It was sent with the keyboard.
    pub by_keyboard: bool,
    /// Why it was not merged, or what the user has to look at again before.
    pub notice: Option<String>,
    /// What became of the two does not let them be merged. Only the text of the user is left.
    pub is_stranded: bool,
    /// When a text that the user has not seen came in place of the one before.
    pub moved_on: Option<Instant>,
}

impl MemoryMerging {
    pub fn new(pair: [ProductMemory; 2]) -> Self {
        Self {
            text: pair[0].content.text.clone(),
            pair,
            kept: 0,
            sent: false,
            by_keyboard: false,
            notice: None,
            is_stranded: false,
            moved_on: None,
        }
    }

    pub fn ids(&self) -> [String; 2] {
        self.pair.each_ref().map(|one| one.id.as_str().to_owned())
    }

    /// Whether it is about these two, in whatever order.
    pub fn is_of(&self, ids: &[String; 2]) -> bool {
        let [a, b] = self.ids();
        *ids == [a.clone(), b.clone()] || *ids == [b, a]
    }

    /// Whether something would be lost without it.
    pub fn is_needed(&self) -> bool {
        self.sent || self.is_edited()
    }

    pub fn keep(&mut self, kept: usize) {
        self.replace_text(|merging| merging.kept = kept);
    }

    /// Runs `change` and begins with the new text of the one that stays if the user did not write
    /// anything yet.
    fn replace_text(&mut self, change: impl FnOnce(&mut Self)) {
        let is_edited = self.is_edited();
        change(self);
        if !is_edited {
            self.text.clone_from(&self.pair[self.kept].content.text);
        }
    }

    pub fn is_edited(&self) -> bool {
        self.text != self.pair[self.kept].content.text
    }

    pub fn problem(&self) -> Option<&'static str> {
        let is_kept = self.text.trim() == self.pair[self.kept].content.text.trim();
        let is_long = !is_kept && self.text.trim().chars().count() > MEMORY_MAX_CHARS;
        is_long.then_some("内容太长，请缩短")
    }

    /// The second press of a double click does not take what just appeared.
    pub fn was_seen(&self, double_click: Duration) -> bool {
        self.moved_on.is_none_or(|at| at.elapsed() >= double_click)
    }

    pub fn can_merge(&self) -> bool {
        !self.sent && !self.is_stranded && !self.text.trim().is_empty() && self.problem().is_none()
    }

    /// Takes in what became of the two. Returns whether they can still be merged.
    pub fn follow(&mut self, current: &[ProductMemory]) -> bool {
        let find = |seen: &ProductMemory| current.iter().find(|one| one.id == seen.id);
        let found = self.pair.each_ref().map(find);
        let has = |state| found.iter().flatten().any(|memory| memory.state == state);
        let obstacle = match found {
            [None, _] | [_, None] => Some("被删除"),
            _ if has(MemoryState::Archived) => Some("归档"),
            _ if has(MemoryState::Disabled) => Some("停用"),
            [Some(a), Some(b)] if place_of(a) != place_of(b) => Some("移到别的范围"),
            _ => None,
        };
        if let Some(obstacle) = obstacle {
            self.is_stranded = true;
            self.notice = Some(format!(
                "其中一条已{obstacle}，不能合并。你写的内容还在，可以复制"
            ));
            return false;
        }
        let [Some(first), Some(second)] = found else {
            return false;
        };
        if std::mem::take(&mut self.is_stranded) {
            self.notice = None;
        }
        let now = [first.clone(), second.clone()];
        let says_else = |(now, seen): (&ProductMemory, &ProductMemory)| now.content != seen.content;
        if now.iter().zip(&self.pair).any(says_else) {
            self.notice = Some(MERGE_CHANGED.into());
            self.moved_on = Some(Instant::now());
        }
        self.replace_text(|merging| merging.pair = now);
        true
    }
}

/// Whether the user wrote a text for a merge that was not made yet.
pub fn is_merge_edited(store: Store<WorkbenchStore>) -> bool {
    let memories = store.memories();
    let merging = memories.merging();
    merging.with(|merging| merging.as_ref().is_some_and(MemoryMerging::is_edited))
        || memories
            .merges_aside()
            .with(|aside| aside.iter().any(MemoryMerging::is_edited))
}

/// The merges that the user wrote a text for and that the list does not offer any more.
pub fn unlisted_merges(store: Store<WorkbenchStore>) -> Vec<[ProductMemory; 2]> {
    let memories = store.memories();
    let offered = tidying(store, |_| true).duplicates;
    let is_open = memories.merging_open().get();
    let mut unlisted = memories.merges_aside().get();
    unlisted.extend(memories.merging().get().filter(|_| !is_open));
    unlisted.retain(|merging| {
        let mut pairs = offered.iter();
        let is_offered = pairs
            .any(|[a, b]| merging.is_of(&[a.id.as_str().to_owned(), b.id.as_str().to_owned()]));
        !merging.sent && merging.is_edited() && !is_offered
    });
    unlisted.into_iter().map(|merging| merging.pair).collect()
}

/// The merge that the user can undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryMerged {
    pub kept: String,
    /// The version that the merge wrote.
    pub version: u32,
    pub undoing: bool,
}
