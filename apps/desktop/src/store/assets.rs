//! The design principles and diagrams of the projects, and what the window shows and edits of them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use lilia_contracts::{
    AssetContent, AssetKind, AssetUsage, AssetVersion, DesignPrinciple, Diagram, ProductTask,
    ProjectAsset, ProjectAssetId,
};
use lilia_product::{
    ASSET_TITLE_MAX_CHARS, AssetField, AssetPatch, PRINCIPLE_MAX_CHARS, asset_changes,
    principle_chars,
};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::diagrams::{DiagramPart, diagram_problem, merged_diagram, name_parts, parts_left_out};
use super::{ProjectPageStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields};

const NEW_PRINCIPLE: &str = "new:principle:";
const NEW_DIAGRAM: &str = "new:diagram:";

pub const PRINCIPLE_USAGES: [AssetUsage; 3] = [
    AssetUsage::Always,
    AssetUsage::WithTask,
    AssetUsage::Disabled,
];

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct AssetsStore {
    /// Those of all projects, the ones of a project in their order.
    pub all: Vec<ProjectAsset>,
    /// Projects whose assets could not be read.
    pub failed_projects: BTreeSet<String>,
    /// Those of the projects of `drafts` that were deleted.
    pub deleted_projects: BTreeSet<String>,
    /// The id of an asset, or the [`new_asset_key`] of one that is being written.
    pub selected: String,
    /// What the user entered and is not saved, by the same keys.
    pub drafts: BTreeMap<String, AssetDraft>,
    /// The versions of the selected asset, while they are shown in place of it.
    pub history: Option<AssetHistory>,
    /// The button that shows the versions is to get the focus.
    pub history_button_takes_focus: bool,
    /// The commit a diagram was written at, if the code has newer ones.
    pub outdated_commit: Option<String>,
    /// The picture of the selected diagram is shown in its full size, at first with this node in the
    /// middle.
    pub enlarged: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssetDraft {
    /// The asset as the user saw it. `None` for a new one.
    pub base: Option<ProjectAsset>,
    pub content: AssetContent,
    pub usage: AssetUsage,
    /// What is on its way to be saved.
    pub sent: Option<(AssetContent, AssetUsage)>,
    /// Why saving failed.
    pub failed: Option<String>,
    /// What others wrote in `base` and the draft leaves out since the user kept their edits.
    pub lost: Vec<DiagramPart>,
    /// A new one whose project was deleted. It was disabled, like the stored ones that moved.
    pub moved: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AssetHistory {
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

/// The one asset of a kind that is being written for a project has this key.
pub fn new_asset_key(kind: AssetKind, project: &str) -> String {
    let new = match kind {
        AssetKind::Principle => NEW_PRINCIPLE,
        AssetKind::Diagram => NEW_DIAGRAM,
    };
    format!("{new}{project}")
}

/// The project of an asset that is being written.
pub fn project_of_new(key: &str) -> Option<&str> {
    key.strip_prefix(NEW_PRINCIPLE)
        .or_else(|| key.strip_prefix(NEW_DIAGRAM))
}

/// What the user calls one of them.
pub const fn asset_kind_name(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Principle => "原则",
        AssetKind::Diagram => "架构图",
    }
}

pub const fn this_asset(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Principle => "这条原则",
        AssetKind::Diagram => "这张架构图",
    }
}

/// Where what belonged to `project` is now. That of a deleted one goes to the default workspace.
pub fn home_of_assets(store: Store<WorkbenchStore>, project: &str) -> String {
    let deleted = store.project_page().assets().deleted_projects();
    if deleted.with(|deleted| deleted.contains(project)) {
        lilia_contracts::default_workspace_project_id()
            .as_str()
            .to_owned()
    } else {
        project.to_owned()
    }
}

/// A field that both kinds or only principles have. The parts of a diagram are none.
pub fn asset_text(content: &AssetContent, field: AssetField) -> &str {
    match (content, field) {
        (_, AssetField::Title) => content.title(),
        (AssetContent::DesignPrinciple(principle), field) => match field {
            AssetField::Text => &principle.text,
            AssetField::Scope => &principle.scope,
            AssetField::Examples => &principle.examples,
            AssetField::Counterexamples => &principle.counterexamples,
            _ => "",
        },
        (AssetContent::Diagram(diagram), AssetField::Note) => &diagram.note,
        _ => "",
    }
}

pub fn set_asset_text(content: &mut AssetContent, field: AssetField, text: String) {
    let place = match (content, field) {
        (AssetContent::DesignPrinciple(principle), field) => match field {
            AssetField::Title => &mut principle.title,
            AssetField::Text => &mut principle.text,
            AssetField::Scope => &mut principle.scope,
            AssetField::Examples => &mut principle.examples,
            AssetField::Counterexamples => &mut principle.counterexamples,
            _ => return,
        },
        (AssetContent::Diagram(diagram), AssetField::Title) => &mut diagram.title,
        (AssetContent::Diagram(diagram), AssetField::Note) => &mut diagram.note,
        _ => return,
    };
    *place = text;
}

pub const fn asset_field_name(field: AssetField) -> &'static str {
    match field {
        AssetField::Title => "标题",
        AssetField::Text => "原则",
        AssetField::Scope => "适用范围",
        AssetField::Examples => "示例",
        AssetField::Counterexamples => "反例",
        AssetField::Node => "节点",
        AssetField::Edge => "连线",
        AssetField::Note => "说明",
    }
}

pub const fn usage_label(usage: AssetUsage) -> &'static str {
    match usage {
        AssetUsage::Always => "始终提供",
        AssetUsage::WithTask => "任务选中时提供",
        AssetUsage::Disabled => "已停用",
    }
}

/// Whether at most the place of the asset changed between the two.
pub fn says_the_same(before: &ProjectAsset, after: &ProjectAsset) -> bool {
    before.current.content == after.current.content && before.usage == after.usage
}

/// The names of what differs, in the order of the detail.
fn differences(
    (before, usage_before): (&AssetContent, AssetUsage),
    (after, usage_after): (&AssetContent, AssetUsage),
) -> Vec<&'static str> {
    let fields = asset_changes(before, after);
    let fields = fields.iter().map(|change| asset_field_name(change.field));
    let usage = (usage_before != usage_after).then_some("使用方式");
    let mut names: Vec<_> = fields.chain(usage).collect();
    // One for all nodes, and one for all edges.
    names.dedup();
    names
}

fn blank(kind: AssetKind) -> AssetContent {
    match kind {
        AssetKind::Principle => AssetContent::DesignPrinciple(DesignPrinciple::default()),
        AssetKind::Diagram => AssetContent::Diagram(Diagram::default()),
    }
}

impl AssetDraft {
    pub fn of(asset: &ProjectAsset) -> Self {
        Self {
            base: Some(asset.clone()),
            content: asset.current.content.clone(),
            usage: asset.usage,
            sent: None,
            failed: None,
            lost: Vec::new(),
            moved: false,
        }
    }

    /// For an asset that is still to be written.
    pub fn blank(kind: AssetKind) -> Self {
        Self {
            base: None,
            content: blank(kind),
            usage: match kind {
                AssetKind::Principle => AssetUsage::Always,
                AssetKind::Diagram => AssetUsage::Disabled,
            },
            sent: None,
            failed: None,
            lost: Vec::new(),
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
            None => self.content != blank(self.content.kind()),
        }
    }

    fn says(&self, asset: &ProjectAsset) -> bool {
        self.content.says_the_same(&asset.current.content) && self.usage == asset.usage
    }

    pub fn conflicts_with(&self, current: &ProjectAsset) -> bool {
        let base = self.base.as_ref();
        self.sent.is_none() && base.is_some_and(|base| !says_the_same(base, current))
    }

    /// What the user has to change before this can be saved.
    pub fn problem(&self) -> Option<String> {
        if self.content.title().trim().chars().count() > ASSET_TITLE_MAX_CHARS {
            return Some("标题太长，请缩短".into());
        }
        match &self.content {
            AssetContent::DesignPrinciple(principle) => (principle_chars(principle)
                > PRINCIPLE_MAX_CHARS)
                .then(|| "内容太长，请缩短".into()),
            AssetContent::Diagram(diagram) => diagram_problem(diagram),
        }
    }

    fn has_what_it_needs(&self) -> bool {
        let has_content = match &self.content {
            AssetContent::DesignPrinciple(principle) => !principle.text.trim().is_empty(),
            AssetContent::Diagram(diagram) => !diagram.nodes.is_empty(),
        };
        has_content && !self.content.title().trim().is_empty()
    }

    /// `current` is the asset as it is stored.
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
            && self.has_what_it_needs()
    }

    /// Only what the user changed.
    pub fn patch(&self) -> AssetPatch {
        let base = self.base.as_ref();
        let content = base.is_none_or(|base| !self.content.says_the_same(&base.current.content));
        AssetPatch {
            content: content.then(|| self.content.clone()),
            usage: Some(self.usage).filter(|usage| base.is_none_or(|base| base.usage != *usage)),
        }
    }

    /// Puts what the user changed since `seen` on top of `asset`.
    fn put_on(&mut self, (seen, seen_usage): (&AssetContent, AssetUsage), asset: &ProjectAsset) {
        let mut merged = asset.current.content.clone();
        match (seen, &self.content, &mut merged) {
            (
                AssetContent::Diagram(seen),
                AssetContent::Diagram(own),
                AssetContent::Diagram(merged),
            ) => *merged = merged_diagram(seen, own, merged),
            _ => {
                for change in asset_changes(seen, &self.content) {
                    set_asset_text(&mut merged, change.field, change.after);
                }
            }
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
        let Some(base) = self.base.clone() else {
            return;
        };
        self.put_on((&base.current.content, base.usage), asset);
        if let (Some(seen), Some(merged), Some(theirs)) = (
            base.current.content.as_diagram(),
            self.content.as_diagram(),
            asset.current.content.as_diagram(),
        ) {
            self.lost
                .retain(|part| part.is_in(theirs) && !part.is_in(merged));
            for part in parts_left_out(seen, merged, theirs) {
                if !self.lost.contains(&part) {
                    self.lost.push(part);
                }
            }
        }
    }

    /// Names what of others is left out.
    pub fn lost_text(&self) -> Option<String> {
        let base = self.base.as_ref()?.current.content.as_diagram()?;
        let names = (!self.lost.is_empty()).then(|| name_parts(base, &self.lost))?;
        Some(format!("你删除了相关的节点或连线，所以没有保留：{names}。"))
    }

    /// What was sent is stored as `asset`. What the user entered meanwhile stays.
    pub fn after_save(&mut self, asset: &ProjectAsset) {
        if let Some((content, usage)) = self.sent.take() {
            self.lost.clear();
            self.put_on((&content, usage), asset);
        }
    }

    pub fn unsaved_text(&self) -> String {
        let empty = blank(self.content.kind());
        let base = match &self.base {
            Some(base) => (&base.current.content, base.usage),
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
                (&base.current.content, base.usage),
                (&current.current.content, current.usage),
            )
        });
        let changed = changed.unwrap_or_default().join("、");
        format!("{changed}有改动。{}", self.unsaved_text())
    }
}

/// The asset as it is stored.
pub fn find_asset(store: Store<WorkbenchStore>, id: &str) -> Option<ProjectAsset> {
    let all = store.project_page().assets().all();
    all.with(|all| all.iter().find(|one| one.id.as_str() == id).cloned())
}

pub fn asset_untracked(store: Store<WorkbenchStore>, id: &str) -> Option<ProjectAsset> {
    untrack(|| find_asset(store, id))
}

/// The diagram with what the user changed.
pub fn edited_diagram(store: Store<WorkbenchStore>, key: &str) -> Option<Diagram> {
    let drafts = store.project_page().assets().drafts();
    let edited = drafts.with(|drafts| drafts.get(key).map(|draft| draft.content.clone()));
    let content = edited.or_else(|| Some(find_asset(store, key)?.current.content));
    content?.as_diagram().cloned()
}

pub fn edited_diagram_untracked(store: Store<WorkbenchStore>, key: &str) -> Option<Diagram> {
    untrack(|| edited_diagram(store, key))
}

/// How many principles and diagrams the project of the page has.
pub fn count_assets(store: Store<WorkbenchStore>) -> usize {
    let page = store.project_page();
    let project = page.project_id().get();
    page.assets().all().with(|all| {
        let own = all.iter().filter(|one| one.project_id.as_str() == project);
        own.count()
    })
}

/// Opens the asset with this key, or none.
pub fn show_asset(store: Store<WorkbenchStore>, key: String) {
    let assets = store.project_page().assets();
    assets.history().set(None);
    assets.enlarged().set(None);
    assets.selected().set(key);
}

/// Changes what the user entered, beginning with what is stored. A draft that says nothing new
/// ends.
pub fn edit_asset(store: Store<WorkbenchStore>, key: &str, edit: impl FnOnce(&mut AssetDraft)) {
    let current = asset_untracked(store, key);
    store.project_page().assets().drafts().update(|drafts| {
        if !drafts.contains_key(key) {
            let Some(current) = &current else {
                return;
            };
            drafts.insert(key.to_owned(), AssetDraft::of(current));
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
fn settle_new_asset(store: Store<WorkbenchStore>, key: &str, project: &str) {
    if untrack(|| home_of_assets(store, project)) == project {
        return;
    }
    edit_asset(store, key, |draft| {
        if draft.sent.is_none() && !draft.moved {
            draft.moved = true;
            draft.usage = AssetUsage::Disabled;
        }
    });
}

/// Moves a draft on whose asset changed at most its place, or to what the user entered.
pub fn settle_asset(store: Store<WorkbenchStore>, id: &str) {
    if let Some(project) = project_of_new(id) {
        settle_new_asset(store, id, project);
        return;
    }
    let Some(current) = asset_untracked(store, id) else {
        return;
    };
    let drafts = store.project_page().assets().drafts();
    let is_free = drafts.with(|drafts| drafts.get(id).is_some_and(|draft| draft.sent.is_none()));
    if !is_free {
        return;
    }
    edit_asset(store, id, |draft| {
        let moved = draft
            .base
            .as_ref()
            .is_some_and(|base| says_the_same(base, &current));
        if moved || draft.says(&current) {
            draft.base = Some(current);
        }
    });
}

/// An asset as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssetRow {
    pub key: String,
    pub kind: AssetKind,
    pub title: String,
    /// What the second line says.
    pub details: Vec<String>,
    pub usage: AssetUsage,
    /// `None` if it is not stored.
    pub version: Option<u32>,
    pub unsaved: bool,
}

impl AssetRow {
    fn new(key: &str, content: &AssetContent, usage: AssetUsage) -> Self {
        let details = match content {
            AssetContent::DesignPrinciple(principle) => vec![principle.scope.clone()],
            AssetContent::Diagram(diagram) => {
                let commit = diagram.commit.as_deref().map(written_at);
                let parts = format!("{} 个部分", diagram.nodes.len());
                std::iter::once(parts).chain(commit).collect()
            }
        };
        Self {
            key: key.to_owned(),
            kind: content.kind(),
            title: content.title().to_owned(),
            details: details
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect(),
            usage,
            version: None,
            unsaved: false,
        }
    }
}

/// Tells which code a diagram describes.
pub fn written_at(commit: &str) -> String {
    let short: String = commit.chars().take(7).collect();
    format!("对应提交 {short}")
}

/// The assets of the page in their order, then deleted ones the user still has text for and those
/// being written.
pub fn listed_assets(store: Store<WorkbenchStore>) -> Vec<AssetRow> {
    let page = store.project_page();
    let project = page.project_id().get();
    page.assets().drafts().with(|drafts| {
        let is_edited = |key: &str| drafts.get(key).is_some_and(AssetDraft::is_edited);
        page.assets().all().with(|all| {
            let is_stored = |key: &str| all.iter().any(|one| one.id.as_str() == key);
            let stored = all
                .iter()
                .filter(|one| one.project_id.as_str() == project)
                .map(|one| {
                    let id = one.id.as_str();
                    AssetRow {
                        version: Some(one.current.number),
                        unsaved: is_edited(id),
                        ..AssetRow::new(id, &one.current.content, one.usage)
                    }
                });
            let mut listed: Vec<AssetRow> = stored.collect();
            for (key, draft) in drafts {
                let own = draft.project(key);
                let own = own.is_some_and(|own| home_of_assets(store, own) == project);
                if own && draft.is_edited() && !is_stored(key) {
                    let mut row = AssetRow::new(key, &draft.content, draft.usage);
                    row.unsaved = true;
                    if row.title.trim().is_empty() {
                        row.title = format!("没有标题的{}", asset_kind_name(row.kind));
                    }
                    listed.push(row);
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
    store.project_page().assets().all().with(|all| {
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
