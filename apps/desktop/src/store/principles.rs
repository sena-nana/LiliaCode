//! The design principles of the projects, and what the window shows and edits of them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use lilia_contracts::{
    AssetContent, AssetUsage, AssetVersion, DesignPrinciple, ProductTask, ProjectAsset,
    ProjectAssetId,
};
use lilia_product::{
    AssetField, AssetPatch, PRINCIPLE_MAX_CHARS, PRINCIPLE_TITLE_MAX_CHARS, asset_changes,
    principle_chars,
};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{ProjectPageStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields};

const NEW: &str = "new:";

pub const PRINCIPLE_USAGES: [AssetUsage; 3] = [
    AssetUsage::Always,
    AssetUsage::WithTask,
    AssetUsage::Disabled,
];

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct PrinciplesStore {
    /// Those of all projects, the ones of a project in their order.
    pub all: Vec<ProjectAsset>,
    /// Projects whose principles could not be read.
    pub failed_projects: BTreeSet<String>,
    /// Those of the projects of `drafts` that were deleted.
    pub deleted_projects: BTreeSet<String>,
    /// The id of a principle, or the [`new_principle_key`] of one that is being written.
    pub selected: String,
    /// What the user entered and is not saved, by the same keys.
    pub drafts: BTreeMap<String, PrincipleDraft>,
    /// The versions of the selected principle, while they are shown in place of it.
    pub history: Option<PrincipleHistory>,
    /// The button that shows the versions is to get the focus.
    pub history_button_takes_focus: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrincipleDraft {
    /// The principle as the user saw it. `None` for a new one.
    pub base: Option<ProjectAsset>,
    pub content: DesignPrinciple,
    pub usage: AssetUsage,
    /// What is on its way to be saved.
    pub sent: Option<(DesignPrinciple, AssetUsage)>,
    /// Why saving failed.
    pub failed: Option<String>,
    /// A new one whose project was deleted. It was disabled, like the stored ones that moved.
    pub moved: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrincipleHistory {
    pub id: String,
    /// The newest first.
    pub versions: Vec<AssetVersion>,
    pub has_older: bool,
    pub reading: bool,
    pub read_failed: bool,
    pub chosen: Option<AssetVersion>,
    /// The number of the current version the user compares with.
    pub compared_with: u32,
    /// When another version took the place of that one.
    pub moved_on: Option<Instant>,
    pub restoring: bool,
    pub restore_failed: bool,
    /// The user moves by keyboard, so the focus has to go on from somewhere.
    pub by_keyboard: bool,
    /// The row of the current version is to get the focus.
    pub takes_focus: bool,
}

/// The one principle being written for a project has this key.
pub fn new_principle_key(project: &str) -> String {
    format!("{NEW}{project}")
}

/// The project of a principle that is being written.
pub fn project_of_new(key: &str) -> Option<&str> {
    key.strip_prefix(NEW)
}

/// Where what belonged to `project` is now. That of a deleted one goes to the default workspace.
pub fn home_of_principles(store: Store<WorkbenchStore>, project: &str) -> String {
    let deleted = store.project_page().principles().deleted_projects();
    if deleted.with(|deleted| deleted.contains(project)) {
        lilia_contracts::default_workspace_project_id()
            .as_str()
            .to_owned()
    } else {
        project.to_owned()
    }
}

pub fn principle(asset: &ProjectAsset) -> &DesignPrinciple {
    principle_of(&asset.current)
}

pub fn principle_of(version: &AssetVersion) -> &DesignPrinciple {
    let AssetContent::DesignPrinciple(principle) = &version.content;
    principle
}

pub fn principle_text(principle: &DesignPrinciple, field: AssetField) -> &str {
    match field {
        AssetField::Title => &principle.title,
        AssetField::Text => &principle.text,
        AssetField::Scope => &principle.scope,
        AssetField::Examples => &principle.examples,
        AssetField::Counterexamples => &principle.counterexamples,
    }
}

pub fn set_principle_text(principle: &mut DesignPrinciple, field: AssetField, text: String) {
    *match field {
        AssetField::Title => &mut principle.title,
        AssetField::Text => &mut principle.text,
        AssetField::Scope => &mut principle.scope,
        AssetField::Examples => &mut principle.examples,
        AssetField::Counterexamples => &mut principle.counterexamples,
    } = text;
}

pub const fn asset_field_name(field: AssetField) -> &'static str {
    match field {
        AssetField::Title => "标题",
        AssetField::Text => "原则",
        AssetField::Scope => "适用范围",
        AssetField::Examples => "示例",
        AssetField::Counterexamples => "反例",
    }
}

pub const fn usage_label(usage: AssetUsage) -> &'static str {
    match usage {
        AssetUsage::Always => "始终提供",
        AssetUsage::WithTask => "任务选中时提供",
        AssetUsage::Disabled => "已停用",
    }
}

/// Whether at most the place of the principle changed between the two.
pub fn says_the_same(before: &ProjectAsset, after: &ProjectAsset) -> bool {
    before.current.content == after.current.content && before.usage == after.usage
}

/// The names of what differs, in the order of the detail.
fn differences(
    (before, usage_before): (&DesignPrinciple, AssetUsage),
    (after, usage_after): (&DesignPrinciple, AssetUsage),
) -> Vec<&'static str> {
    let content = |principle: &DesignPrinciple| AssetContent::DesignPrinciple(principle.clone());
    let fields = asset_changes(&content(before), &content(after));
    let fields = fields.iter().map(|change| asset_field_name(change.field));
    let usage = (usage_before != usage_after).then_some("使用方式");
    fields.chain(usage).collect()
}

impl PrincipleDraft {
    pub fn of(asset: &ProjectAsset) -> Self {
        Self {
            base: Some(asset.clone()),
            content: principle(asset).clone(),
            usage: asset.usage,
            sent: None,
            failed: None,
            moved: false,
        }
    }

    /// For a principle that is still to be written.
    pub fn blank() -> Self {
        Self {
            base: None,
            content: DesignPrinciple::default(),
            usage: AssetUsage::Always,
            sent: None,
            failed: None,
            moved: false,
        }
    }

    /// The project it was written for. `key` is that of the draft.
    pub fn project<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        let base = self.base.as_ref();
        base.map_or_else(
            || project_of_new(key),
            |base| Some(base.project_id.as_str()),
        )
    }

    /// Whether the user would lose anything without the draft.
    pub fn is_edited(&self) -> bool {
        match &self.base {
            Some(base) => !self.says(base),
            None => self.content != DesignPrinciple::default(),
        }
    }

    fn says(&self, asset: &ProjectAsset) -> bool {
        &self.content == principle(asset) && self.usage == asset.usage
    }

    pub fn conflicts_with(&self, current: &ProjectAsset) -> bool {
        let base = self.base.as_ref();
        self.sent.is_none() && base.is_some_and(|base| !says_the_same(base, current))
    }

    /// What the user has to change before this can be saved.
    pub fn problem(&self) -> Option<&'static str> {
        if self.content.title.trim().chars().count() > PRINCIPLE_TITLE_MAX_CHARS {
            Some("标题太长，请缩短")
        } else if principle_chars(&self.content) > PRINCIPLE_MAX_CHARS {
            Some("内容太长，请缩短")
        } else {
            None
        }
    }

    /// `current` is the principle as it is stored.
    pub fn can_save(&self, current: Option<&ProjectAsset>) -> bool {
        let is_free = match (&self.base, current) {
            (Some(_), Some(current)) => !self.conflicts_with(current),
            (Some(_), None) => false,
            (None, _) => true,
        };
        is_free
            && self.sent.is_none()
            && self.is_edited()
            && self.problem().is_none()
            && !self.content.title.trim().is_empty()
            && !self.content.text.trim().is_empty()
    }

    /// Only what the user changed.
    pub fn patch(&self) -> AssetPatch {
        let base = self.base.as_ref();
        let content = base.is_none_or(|base| principle(base) != &self.content);
        AssetPatch {
            content: content.then(|| AssetContent::DesignPrinciple(self.content.clone())),
            usage: Some(self.usage).filter(|usage| base.is_none_or(|base| base.usage != *usage)),
        }
    }

    /// Puts what the user changed since `seen` on top of `asset`.
    fn put_on(&mut self, (seen, seen_usage): (&DesignPrinciple, AssetUsage), asset: &ProjectAsset) {
        let mut merged = principle(asset).clone();
        let content =
            |principle: &DesignPrinciple| AssetContent::DesignPrinciple(principle.clone());
        for change in asset_changes(&content(seen), &content(&self.content)) {
            set_principle_text(&mut merged, change.field, change.after);
        }
        self.content = merged;
        if self.usage == seen_usage {
            self.usage = asset.usage;
        }
        self.base = Some(asset.clone());
        self.failed = None;
    }

    /// The edits now stand on `asset`.
    pub fn rebase(&mut self, asset: &ProjectAsset) {
        if let Some(base) = self.base.clone() {
            self.put_on((principle(&base), base.usage), asset);
        }
    }

    /// What was sent is stored as `asset`. What the user entered meanwhile stays.
    pub fn after_save(&mut self, asset: &ProjectAsset) {
        if let Some((content, usage)) = self.sent.take() {
            self.put_on((&content, usage), asset);
        }
    }

    pub fn unsaved_text(&self) -> String {
        let empty = DesignPrinciple::default();
        let base = match &self.base {
            Some(base) => (principle(base), base.usage),
            None => (&empty, self.usage),
        };
        let names = differences(base, (&self.content, self.usage)).join("、");
        if self.base.is_none() || names.is_empty() {
            return String::from("你写的内容还没保存。");
        }
        format!("你对{names}的修改还没保存。")
    }

    /// What others changed since the user looked, and what of the user is waiting.
    pub fn conflict_text(&self, current: &ProjectAsset) -> String {
        let changed = self.base.as_ref().map(|base| {
            differences(
                (principle(base), base.usage),
                (principle(current), current.usage),
            )
        });
        let changed = changed.unwrap_or_default().join("、");
        format!("{changed}有改动。{}", self.unsaved_text())
    }
}

/// The principle as it is stored.
pub fn find_principle(store: Store<WorkbenchStore>, id: &str) -> Option<ProjectAsset> {
    let all = store.project_page().principles().all();
    all.with(|all| all.iter().find(|one| one.id.as_str() == id).cloned())
}

pub fn principle_untracked(store: Store<WorkbenchStore>, id: &str) -> Option<ProjectAsset> {
    untrack(|| find_principle(store, id))
}

/// How many principles the project of the page has.
pub fn count_principles(store: Store<WorkbenchStore>) -> usize {
    let page = store.project_page();
    let project = page.project_id().get();
    page.principles().all().with(|all| {
        let own = all.iter().filter(|one| one.project_id.as_str() == project);
        own.count()
    })
}

/// Opens the principle with this key, or none.
pub fn show_principle(store: Store<WorkbenchStore>, key: String) {
    let principles = store.project_page().principles();
    principles.history().set(None);
    principles.selected().set(key);
}

/// Changes what the user entered, beginning with what is stored. A draft that says nothing new
/// ends.
pub fn edit_principle(
    store: Store<WorkbenchStore>,
    key: &str,
    edit: impl FnOnce(&mut PrincipleDraft),
) {
    let current = principle_untracked(store, key);
    store.project_page().principles().drafts().update(|drafts| {
        if !drafts.contains_key(key) {
            let Some(current) = &current else {
                return;
            };
            drafts.insert(key.to_owned(), PrincipleDraft::of(current));
        }
        if let Some(draft) = drafts.get_mut(key) {
            edit(draft);
            if draft.base.is_some() && draft.sent.is_none() && !draft.is_edited() {
                drafts.remove(key);
            }
        }
    });
}

/// Disables one that is being written once its project was deleted. The user can still choose.
fn settle_new_principle(store: Store<WorkbenchStore>, key: &str, project: &str) {
    if untrack(|| home_of_principles(store, project)) == project {
        return;
    }
    edit_principle(store, key, |draft| {
        if draft.sent.is_none() && !draft.moved {
            draft.moved = true;
            draft.usage = AssetUsage::Disabled;
        }
    });
}

/// Moves a draft on whose principle changed at most its place, or to what the user entered.
pub fn settle_principle(store: Store<WorkbenchStore>, id: &str) {
    if let Some(project) = project_of_new(id) {
        settle_new_principle(store, id, project);
        return;
    }
    let Some(current) = principle_untracked(store, id) else {
        return;
    };
    let drafts = store.project_page().principles().drafts();
    let is_free = drafts.with(|drafts| drafts.get(id).is_some_and(|draft| draft.sent.is_none()));
    if !is_free {
        return;
    }
    edit_principle(store, id, |draft| {
        let moved = draft
            .base
            .as_ref()
            .is_some_and(|base| says_the_same(base, &current));
        if moved || draft.says(&current) {
            draft.base = Some(current);
        }
    });
}

/// A principle as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PrincipleRow {
    pub key: String,
    pub title: String,
    pub scope: String,
    pub usage: AssetUsage,
    pub unsaved: bool,
}

/// The principles of the page in their order, then deleted ones the user still has text for and
/// the one being written.
pub fn listed_principles(store: Store<WorkbenchStore>) -> Vec<PrincipleRow> {
    let page = store.project_page();
    let project = page.project_id().get();
    let row = |key: &str, content: &DesignPrinciple, usage, unsaved| PrincipleRow {
        key: key.to_owned(),
        title: content.title.clone(),
        scope: content.scope.clone(),
        usage,
        unsaved,
    };
    page.principles().drafts().with(|drafts| {
        let is_edited = |key: &str| drafts.get(key).is_some_and(PrincipleDraft::is_edited);
        page.principles().all().with(|all| {
            let is_stored = |key: &str| all.iter().any(|one| one.id.as_str() == key);
            let stored = all
                .iter()
                .filter(|one| one.project_id.as_str() == project)
                .map(|one| {
                    let id = one.id.as_str();
                    row(id, principle(one), one.usage, is_edited(id))
                });
            let mut listed: Vec<PrincipleRow> = stored.collect();
            for (key, draft) in drafts {
                let own = draft.project(key);
                let own = own.is_some_and(|own| home_of_principles(store, own) == project);
                if own && draft.is_edited() && !is_stored(key) {
                    let mut content = draft.content.clone();
                    if content.title.trim().is_empty() {
                        content.title = String::from("没有标题的原则");
                    }
                    listed.push(row(key, &content, draft.usage, true));
                }
            }
            listed
        })
    })
}

/// A principle as a task shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TaskPrinciple {
    pub id: ProjectAssetId,
    pub title: String,
    pub usage: AssetUsage,
}

/// What the agent is given for `task`, first what it always gets, and what can be chosen for it.
pub fn principles_of_task(
    store: Store<WorkbenchStore>,
    task: &ProductTask,
) -> (Vec<TaskPrinciple>, Vec<TaskPrinciple>) {
    let shown = |one: &ProjectAsset| TaskPrinciple {
        id: one.id.clone(),
        title: one.title().to_owned(),
        usage: one.usage,
    };
    store.project_page().principles().all().with(|all| {
        let with_usage = |usage| {
            let own = all.iter().filter(|one| one.project_id == task.project_id);
            own.filter(move |one| one.usage == usage).map(shown)
        };
        let chosen = task
            .principle_ids
            .iter()
            .filter_map(|id| all.iter().find(|one| &one.id == id))
            .filter(|one| one.usage != AssetUsage::Always)
            .map(shown);
        (
            with_usage(AssetUsage::Always).chain(chosen).collect(),
            with_usage(AssetUsage::WithTask).collect(),
        )
    })
}
