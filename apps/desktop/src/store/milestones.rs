//! What the milestones page shows and what the user edits there.

use std::collections::BTreeMap;

use lilia_contracts::{
    LocalDate, MilestoneId, ProductMilestone, ProductMilestoneStatus, ProductTask,
};
use lilia_harness::automation_service::local_timezone_offset_secs;
use lilia_product::{
    MilestoneChange, MilestoneOverview, MilestonePatch, accepts_tasks, milestone_overview,
    tasks_to_add,
};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::project_page::{shortened, sort_choices};
use super::{
    ProjectPageStoreStoreFields, ShellStoreStoreFields, TaskChoice, WorkbenchStore,
    WorkbenchStoreStoreFields,
};

#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct NewMilestoneDraft {
    pub title: String,
    pub description: String,
    pub start_date: Option<LocalDate>,
    pub due_date: Option<LocalDate>,
    /// The creation is under way.
    pub creating: bool,
}

/// What the user typed or chose for a milestone and is not saved.
#[derive(Clone, Debug, PartialEq)]
pub struct MilestoneDraft {
    /// The milestone as the user saw it.
    pub base: ProductMilestone,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Changes other than text that came too late.
    pub refused: Vec<MilestoneChange>,
    /// Saving the text failed.
    pub unsaved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MilestoneField {
    Title,
    Description,
}

impl MilestoneField {
    const fn name(self) -> &'static str {
        match self {
            Self::Title => "标题",
            Self::Description => "说明",
        }
    }
}

impl NewMilestoneDraft {
    pub fn has_text(&self) -> bool {
        !self.title.trim().is_empty() || !self.description.trim().is_empty()
    }
}

impl MilestoneDraft {
    pub fn of(milestone: &ProductMilestone) -> Self {
        Self {
            base: milestone.clone(),
            title: None,
            description: None,
            refused: Vec::new(),
            unsaved: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.typed().is_empty() && self.refused.is_empty()
    }

    pub fn conflicts_with(&self, current: &ProductMilestone) -> bool {
        !self.is_empty()
            && self.base.revision != current.revision
            && !(self.refused.is_empty() && differs_only_in_place(&self.base, current))
    }

    pub fn text(&self, field: MilestoneField) -> Option<&String> {
        match field {
            MilestoneField::Title => self.title.as_ref(),
            MilestoneField::Description => self.description.as_ref(),
        }
    }

    pub fn set_text(&mut self, field: MilestoneField, text: Option<String>) {
        self.unsaved &= text.is_none();
        match field {
            MilestoneField::Title => self.title = text,
            MilestoneField::Description => self.description = text,
        }
    }

    /// The fields with text that is not saved.
    pub fn typed(&self) -> Vec<MilestoneField> {
        let mut fields = vec![MilestoneField::Title, MilestoneField::Description];
        fields.retain(|field| self.text(*field).is_some());
        fields
    }

    /// The edits now stand on `milestone`. Text it already says is done.
    pub fn rebase(&mut self, milestone: &ProductMilestone) {
        for field in self.typed() {
            let saved = saved_milestone_text(milestone, field);
            if self.text(field).map(|text| text.trim()) == Some(saved.trim()) {
                self.set_text(field, None);
            }
        }
        self.base = milestone.clone();
    }

    /// Leaves out of a conflict what the user changed from `before` to `after` meanwhile.
    pub fn follow(&mut self, before: &ProductMilestone, after: &ProductMilestone) {
        let base = &mut self.base;
        if before.title != after.title {
            base.title = after.title.clone();
        }
        if before.description != after.description {
            base.description = after.description.clone();
        }
        if before.status != after.status {
            base.status = after.status;
        }
        if before.start_date != after.start_date {
            base.start_date = after.start_date;
        }
        if before.due_date != after.due_date {
            base.due_date = after.due_date;
        }
    }

    /// The change that saves `field`. `None` if there is nothing to save.
    pub fn change_for(&self, field: MilestoneField) -> Option<MilestoneChange> {
        let text = self.text(field)?.trim();
        if text == saved_milestone_text(&self.base, field).trim() {
            return None;
        }
        self.change_to(field)
    }

    /// The change that gives `field` the typed text, whatever the milestone says.
    pub fn change_to(&self, field: MilestoneField) -> Option<MilestoneChange> {
        let text = self.text(field)?.trim();
        let given = (!text.is_empty()).then(|| text.to_owned());
        Some(MilestoneChange::Edit(match field {
            MilestoneField::Title => MilestonePatch {
                title: Some(given?),
                ..MilestonePatch::default()
            },
            MilestoneField::Description => MilestonePatch {
                description: Some(given),
                ..MilestonePatch::default()
            },
        }))
    }

    /// `milestone` with the text as the user sees it.
    pub fn applied_to(&self, mut milestone: ProductMilestone) -> ProductMilestone {
        if let Some(title) = self.title.as_ref().filter(|title| !title.trim().is_empty()) {
            milestone.title = title.trim().to_owned();
        }
        if let Some(description) = &self.description {
            milestone.description = Some(description.trim().to_owned());
        }
        milestone
    }

    pub fn unsaved_text(&self) -> String {
        format!("你对{}的修改还没保存。", self.edited_names().join("、"))
    }

    /// What others changed since the user looked, and what of the user is waiting.
    pub fn conflict_text(&self, current: &ProductMilestone) -> String {
        let (old, new) = (&self.base, current);
        let mut parts = Vec::new();
        if old.title != new.title {
            parts.push(format!("标题改为“{}”", new.title));
        }
        if old.status != new.status {
            parts.push(format!(
                "状态由“{}”改为“{}”",
                milestone_status_label(old.status),
                milestone_status_label(new.status)
            ));
        }
        let changed: Vec<&str> = [
            (
                "日期",
                (old.start_date, old.due_date) != (new.start_date, new.due_date),
            ),
            ("说明", old.description != new.description),
        ]
        .into_iter()
        .filter_map(|(name, differs)| differs.then_some(name))
        .collect();
        if !changed.is_empty() {
            parts.push(format!("{}有改动", changed.join("、")));
        }
        if parts.is_empty() {
            parts.push(String::from("内容有更新"));
        }
        format!("{}。{}", parts.join("，"), self.unsaved_text())
    }

    fn edited_names(&self) -> Vec<&'static str> {
        let refused = self.refused.iter().map(|change| match change {
            MilestoneChange::Edit(_) => "日期",
            MilestoneChange::SetStatus { .. } => "状态",
            MilestoneChange::Reorder { .. } | MilestoneChange::Delete => "里程碑",
        });
        let typed = self.typed().into_iter().map(MilestoneField::name);
        let mut names: Vec<&str> = Vec::new();
        for name in refused.chain(typed) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}

/// Whether at most the order of the milestones changed between the two versions.
pub fn differs_only_in_place(before: &ProductMilestone, after: &ProductMilestone) -> bool {
    let moved = ProductMilestone {
        sort_order: after.sort_order,
        revision: after.revision,
        ..before.clone()
    };
    moved == *after
}

/// A milestone to choose, or none.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MilestoneChoice {
    pub id: Option<MilestoneId>,
    pub title: String,
    /// It is what holds now.
    pub chosen: bool,
}

/// The milestones whose title contains `search`, the open ones first. Without a search `none`
/// leads them.
pub fn milestone_choices<'a>(
    none: &str,
    milestones: impl Iterator<Item = &'a ProductMilestone>,
    chosen: Option<&str>,
    search: &str,
) -> Vec<MilestoneChoice> {
    let search = search.trim().to_lowercase();
    let mut found: Vec<&ProductMilestone> = milestones
        .filter(|one| one.title.to_lowercase().contains(&search))
        .collect();
    found.sort_by_key(|one| !accepts_tasks(one));
    let none = search.is_empty().then(|| MilestoneChoice {
        id: None,
        title: none.to_owned(),
        chosen: chosen.is_none(),
    });
    let found = found.into_iter().map(|one| MilestoneChoice {
        id: Some(one.id.clone()),
        title: one.title.clone(),
        chosen: chosen == Some(one.id.as_str()),
    });
    none.into_iter().chain(found).collect()
}

pub fn saved_milestone_text(milestone: &ProductMilestone, field: MilestoneField) -> String {
    match field {
        MilestoneField::Title => milestone.title.clone(),
        MilestoneField::Description => milestone.description.clone().unwrap_or_default(),
    }
}

pub const fn milestone_status_label(status: ProductMilestoneStatus) -> &'static str {
    match status {
        ProductMilestoneStatus::Planned => "计划中",
        ProductMilestoneStatus::Active => "进行中",
        ProductMilestoneStatus::Completed => "已完成",
        ProductMilestoneStatus::Cancelled => "已取消",
    }
}

/// The date where the user is. It moves on by itself while the window is open.
pub fn today(store: Store<WorkbenchStore>) -> LocalDate {
    local_date(store.shell().now_unix_ms().get())
}

pub fn local_date(at_ms: i64) -> LocalDate {
    const LAST_DAY: i64 = 2_932_896;
    let seconds = at_ms.div_euclid(1000);
    let local = seconds + i64::from(local_timezone_offset_secs(seconds));
    let day = local.div_euclid(86_400).clamp(0, LAST_DAY);
    LocalDate::from_unix_days(day).expect("the calendar has this day")
}

/// The hour and minute on the clock of the user.
pub fn local_time(at_ms: i64) -> (u8, u8) {
    let seconds = at_ms.div_euclid(1000);
    let local = seconds + i64::from(local_timezone_offset_secs(seconds));
    let minutes = local.rem_euclid(86_400) / 60;
    ((minutes / 60) as u8, (minutes % 60) as u8)
}

fn find_milestone(store: Store<WorkbenchStore>, id: &str) -> Option<ProductMilestone> {
    let milestones = store.project_page().milestones();
    milestones.with(|all| all.iter().find(|one| one.id.as_str() == id).cloned())
}

pub fn milestone_untracked(store: Store<WorkbenchStore>, id: &str) -> Option<ProductMilestone> {
    untrack(|| find_milestone(store, id))
}

/// The milestone as the page shows it. A deleted one stays while the user has unsaved text for it.
pub fn shown_milestone(store: Store<WorkbenchStore>, id: &str) -> Option<ProductMilestone> {
    find_milestone(store, id).or_else(|| {
        let drafts = store.project_page().milestone_drafts();
        drafts.with(|drafts| drafts.get(id).map(|draft| draft.base.clone()))
    })
}

/// The milestones of the page in their order, then deleted ones the user still has text for.
pub fn listed_milestones(store: Store<WorkbenchStore>) -> Vec<ProductMilestone> {
    let page = store.project_page();
    let project = page.project_id().get();
    let mut listed: Vec<ProductMilestone> = page.milestones().get();
    page.milestone_drafts().with(|drafts| {
        for draft in drafts.values() {
            if !listed.iter().any(|other| other.id == draft.base.id) {
                listed.push(draft.base.clone());
            }
        }
    });
    listed.retain(|milestone| milestone.project_id.as_str() == project);
    listed
}

/// Tasks of the milestone, cancelled ones included.
pub fn tasks_of<'a>(
    id: &'a str,
    tasks: &'a [ProductTask],
) -> impl Iterator<Item = &'a ProductTask> {
    tasks.iter().filter(move |task| {
        let own = task.milestone_id.as_ref();
        own.is_some_and(|own| own.as_str() == id)
    })
}

pub fn overview_of(
    store: Store<WorkbenchStore>,
    id: &str,
    today: LocalDate,
) -> Option<MilestoneOverview> {
    let milestone = shown_milestone(store, id)?;
    let tasks = store.project_page().tasks();
    Some(tasks.with(|tasks| milestone_overview(milestone, tasks, today)))
}

/// The tasks whose title contains `search` that the milestone `id` can take in.
pub fn tasks_to_join(store: Store<WorkbenchStore>, id: &str, search: &str) -> Vec<TaskChoice> {
    let page = store.project_page();
    let Some(milestone) = find_milestone(store, id) else {
        return Vec::new();
    };
    let search = search.trim().to_lowercase();
    let note = |task: &ProductTask| {
        let own = find_milestone(store, task.milestone_id.as_ref()?.as_str())?;
        Some(format!("会从“{}”移过来", shortened(&own.title)))
    };
    let mut choices: Vec<TaskChoice> = page.tasks().with(|tasks| {
        tasks_to_add(&milestone.id, tasks)
            .into_iter()
            .filter(|task| {
                task.project_id == milestone.project_id
                    && task.title.to_lowercase().contains(&search)
            })
            .map(|task| TaskChoice {
                id: task.id.clone(),
                title: task.title.clone(),
                status: task.status,
                can_choose: true,
                note: note(task),
            })
            .collect()
    });
    sort_choices(&mut choices);
    choices
}

/// Whether the user has edits for the milestone that will not be saved by themselves.
pub fn milestone_waits_for_user(store: Store<WorkbenchStore>, id: &str) -> bool {
    let current = find_milestone(store, id);
    store.project_page().milestone_drafts().with(|drafts| {
        drafts.get(id).is_some_and(|draft| {
            draft.unsaved
                || current
                    .as_ref()
                    .is_none_or(|current| draft.conflicts_with(current))
        })
    })
}

pub fn edit_milestone_draft(
    store: Store<WorkbenchStore>,
    id: &str,
    edit: impl FnOnce(&mut MilestoneDraft),
) {
    let current = milestone_untracked(store, id);
    let drafts = store.project_page().milestone_drafts();
    drafts.update(|drafts: &mut BTreeMap<String, MilestoneDraft>| {
        if !drafts.contains_key(id) {
            let Some(milestone) = &current else {
                return;
            };
            drafts.insert(id.to_owned(), MilestoneDraft::of(milestone));
        }
        if let Some(draft) = drafts.get_mut(id) {
            edit(draft);
            if draft.is_empty() {
                drafts.remove(id);
            }
        }
    });
}

pub fn delete_milestone_message(
    milestone: &ProductMilestone,
    tasks: &[ProductTask],
    unsaved: &[MilestoneField],
) -> String {
    let kept = match tasks_of(milestone.id.as_str(), tasks).count() {
        0 => String::new(),
        count => format!("里面的 {count} 个任务会保留，不再属于任何里程碑。"),
    };
    let lost = if unsaved.is_empty() {
        String::new()
    } else {
        let names: Vec<_> = unsaved.iter().map(|field| field.name()).collect();
        format!("你对{}的修改还没保存，会一起删除。", names.join("、"))
    };
    format!(
        "确定删除里程碑“{}”吗？{kept}{lost}此操作不可撤销。",
        shortened(&milestone.title)
    )
}

/// What `moved` goes behind when it is put before `before`, or last among those of its status.
pub fn milestone_before(
    milestones: &[ProductMilestone],
    moved: &ProductMilestone,
    before: Option<&str>,
) -> Option<MilestoneId> {
    let others = || {
        milestones
            .iter()
            .filter(|other| other.project_id == moved.project_id && other.id != moved.id)
    };
    match before {
        Some(before) => {
            let earlier = others().take_while(|other| other.id.as_str() != before);
            earlier.last().map(|other| other.id.clone())
        }
        None => {
            let mut same = others().filter(|other| other.status == moved.status);
            same.next_back().map(|other| other.id.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_is_that_of_the_user_and_not_that_of_utc() {
        let midnight = 1_798_675_200_000; // 2026-12-31T00:00:00Z
        let offset = i64::from(local_timezone_offset_secs(midnight / 1000)) * 1000;
        let day = |text: &str| text.parse::<LocalDate>().unwrap();
        assert_eq!(local_date(midnight - offset), day("2026-12-31"));
        assert_eq!(local_date(midnight - offset - 1), day("2026-12-30"));
    }
}
