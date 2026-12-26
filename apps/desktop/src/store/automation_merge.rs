//! Brings what the user changed of an automation together with what was changed elsewhere.

use std::mem::discriminant;

use lilia_contracts::{ConditionOutcome, StepCondition, WorkflowAction, WorkflowStep};
use lilia_harness::AutomationSpec;
use serde_json::{Map, Value};

use super::automation_steps::{free_step_id, step_title};
use super::automations::{AutomationDraft, says_no_permission};
use super::schedule::Schedule;

/// How much of the title of a step is said.
const TITLE_CHARS: usize = 24;
/// How many changes are named.
const NAMED_CHANGES: usize = 3;

impl AutomationDraft {
    /// The same changes, made to what is `saved` now. What the user did not change is as it is
    /// there. If both changed the steps in ways that do not go together, says to the user where.
    pub fn onto(&self, saved: &AutomationSpec) -> Result<Self, String> {
        let mut yours = self.clone();
        let Some(opened_from) = &self.opened_from else {
            return Ok(yours);
        };
        let (mut before, now) = (Self::of(opened_from), Self::of(saved));
        if self.took_permission {
            // The user did not choose the permission of the conversation.
            before.steps = self.with_permission_of_conversation(&before.steps);
        }
        yours.give_way_to(&before.steps, &now.steps);
        let draft = Self {
            id: now.id,
            begun_in: now.begun_in,
            name: changed(&yours.name, &before.name, now.name),
            steps: merged_steps(&yours.steps, &before.steps, &now.steps)?,
            open_step: yours.open_step.clone(),
            shares_conversation: now.shares_conversation,
            conversation_permission: self
                .conversation_permission
                .filter(|_| opened_from.conversation_id == saved.conversation_id),
            took_permission: false,
            schedule: changed(&yours.schedule, &before.schedule, now.schedule),
            skip_missed: changed(&yours.skip_missed, &before.skip_missed, now.skip_missed),
            project_id: changed(&yours.project_id, &before.project_id, now.project_id),
            cost_limit: changed(&yours.cost_limit, &before.cost_limit, now.cost_limit),
            saving: None,
            opened_from: now.opened_from,
            copy_of: None,
        };
        if yours.problem().is_none()
            && let Some(conflict) = draft.conflict()
        {
            return Err(conflict);
        }
        Ok(draft)
    }

    /// Why the steps cannot be used after they were brought together.
    fn conflict(&self) -> Option<String> {
        let problem = self.problem()?;
        let is_wrong = |count: &usize| {
            let steps = self.steps[..*count].to_vec();
            let first = Self {
                steps,
                ..self.clone()
            };
            first.problem().is_some()
        };
        let wrong = (1..=self.steps.len()).find(is_wrong);
        Some(match (wrong, problem.split_once('：')) {
            (Some(count), Some((_, why))) => {
                let title = short_title(&self.steps, &self.steps[count - 1].id);
                format!("和别处的修改合在一起后，步骤“{title}”不能使用：{why}")
            }
            _ => format!("和别处的修改合在一起后，步骤不能使用：{problem}"),
        })
    }

    /// Gives the steps the user added other ids where theirs were taken elsewhere.
    fn give_way_to(&mut self, before: &[WorkflowStep], now: &[WorkflowStep]) {
        let taken: Vec<String> = self
            .steps
            .iter()
            .filter(|step| find(before, &step.id).is_none() && find(now, &step.id).is_some())
            .map(|step| step.id.clone())
            .collect();
        for id in taken {
            let free = free_step_id(&[&self.steps, before, now]);
            for step in &mut self.steps {
                rename(step, &id, &free);
            }
            if self.open_step == id {
                self.open_step = free;
            }
        }
    }
}

/// A part of the editor besides the steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftField {
    Name,
    Time,
    IsOn,
    Missed,
    CostLimit,
    Project,
    Timezone,
}

impl DraftField {
    const fn label(self) -> &'static str {
        match self {
            Self::Name => "名称",
            Self::Time => "运行时间",
            Self::IsOn => "启用状态",
            Self::Missed => "错过的运行",
            Self::CostLimit => "费用上限",
            Self::Project => "项目",
            Self::Timezone => "时区",
        }
    }
}

/// Where the user finds the first thing that is new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstChange {
    Step(String),
    Field(DraftField),
    /// Something is gone or was moved here.
    BesideStep(String),
}

/// What a merge changed of what the user saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeChanges {
    /// In words for the user. Empty if nothing changed.
    pub said: String,
    pub first: Option<FirstChange>,
}

/// Compares `merged` with what was `shown` before.
pub fn merge_changes(shown: &AutomationDraft, merged: &AutomationDraft) -> MergeChanges {
    let mut shown = shown.clone();
    if let (Some(before), Some(now)) = (shown.opened_from.clone(), &merged.opened_from) {
        let steps = |saved| AutomationDraft::of(saved).steps;
        shown.give_way_to(&steps(&before), &steps(now));
    }
    let time = |draft: &AutomationDraft| Schedule {
        timezone: String::new(),
        ..draft.schedule.clone()
    };
    let zone = |draft: &AutomationDraft| draft.schedule.timezone.clone();
    let fields: Vec<DraftField> = [
        (DraftField::Name, shown.name != merged.name),
        (DraftField::Time, time(&shown) != time(merged)),
        (DraftField::IsOn, shown.was_on() != merged.was_on()),
        (DraftField::Missed, shown.skip_missed != merged.skip_missed),
        (DraftField::CostLimit, shown.cost_limit != merged.cost_limit),
        (DraftField::Project, shown.project_id != merged.project_id),
        (DraftField::Timezone, zone(&shown) != zone(merged)),
    ]
    .into_iter()
    .filter_map(|(field, is_new)| is_new.then_some(field))
    .collect();

    // Those without a permission of their own show that of the conversation.
    let of_conversation = shown.conversation_permission != merged.conversation_permission;
    let is_new = |step: &WorkflowStep| {
        find(&shown.steps, &step.id) != Some(step) || of_conversation && says_no_permission(step)
    };
    let places = merged.steps.iter().enumerate();
    let changed: Vec<usize> = places
        .filter_map(|(at, step)| is_new(step).then_some(at))
        .collect();
    let gone: Vec<usize> = (0..shown.steps.len())
        .filter(|at| find(&merged.steps, &shown.steps[*at].id).is_none())
        .collect();
    let kept = |steps: &[WorkflowStep], others: &[WorkflowStep]| -> Vec<String> {
        let kept = steps.iter().filter(|step| find(others, &step.id).is_some());
        kept.map(|step| step.id.clone()).collect()
    };
    let old_order = kept(&shown.steps, &merged.steps);
    let order = kept(&merged.steps, &shown.steps);
    let moved = order.iter().zip(&old_order).find(|(id, old)| id != old);

    let count = fields.len() + changed.len() + gone.len() + usize::from(moved.is_some());
    let (and, more) = if count > NAMED_CHANGES {
        ("、", "等")
    } else {
        (" 和 ", "")
    };
    let mut left = NAMED_CHANGES;
    let mut take = |count: usize| {
        let taken = count.min(left);
        left -= taken;
        taken
    };
    let mut said: Vec<String> = Vec::new();
    let named = take(fields.len());
    said.extend(fields[..named].iter().map(|field| field.label().to_owned()));
    let named = take(changed.len());
    if let Some((last, others)) = changed[..named].split_last() {
        let others: Vec<String> = others.iter().map(|at| (at + 1).to_string()).collect();
        said.push(match others.join("、") {
            others if others.is_empty() => format!("步骤 {}", last + 1),
            others => format!("步骤 {others}{and}{}", last + 1),
        });
    }
    let named = take(gone.len());
    said.extend(gone[..named].iter().map(|at| {
        let title = short_title(&shown.steps, &shown.steps[*at].id);
        format!("删除了步骤“{title}”")
    }));
    if moved.is_some() && take(1) == 1 {
        said.push("步骤的顺序".into());
    }

    // The step that stands there now, or the last one.
    let at_gone = || {
        let at = *gone.first()?;
        let mut later = shown.steps[at..].iter();
        let next = later.find_map(|step| find(&merged.steps, &step.id));
        next.or(merged.steps.last()).map(|step| step.id.clone())
    };
    let first = changed
        .first()
        .map(|at| FirstChange::Step(merged.steps[*at].id.clone()))
        .or_else(|| fields.first().copied().map(FirstChange::Field))
        .or_else(|| at_gone().map(FirstChange::BesideStep))
        .or_else(|| moved.map(|(id, _)| FirstChange::BesideStep(id.clone())));
    MergeChanges {
        said: said.join("、") + more,
        first,
    }
}

/// What a step does, in few words for the user.
fn short_title(steps: &[WorkflowStep], id: &str) -> String {
    let at = steps.iter().position(|step| step.id == id);
    let title = at.map(|at| step_title(steps, at)).unwrap_or_default();
    match title.char_indices().nth(TITLE_CHARS) {
        Some((end, _)) => format!("{}…", &title[..end]),
        None => title,
    }
}

fn find<'a>(steps: &'a [WorkflowStep], id: &str) -> Option<&'a WorkflowStep> {
    steps.iter().find(|step| step.id == id)
}

fn rename(step: &mut WorkflowStep, id: &str, free: &str) {
    let rename = |one: &mut String| {
        if one == id {
            free.clone_into(one);
        }
    };
    rename(&mut step.id);
    match &mut step.action {
        WorkflowAction::Condition(condition) => {
            if let StepCondition::Result { step, .. } = &mut condition.when {
                rename(step);
            }
            if let ConditionOutcome::GoBack { step, .. } = &mut condition.then {
                rename(step);
            }
        }
        WorkflowAction::Confirm(confirm) => {
            confirm.send_back_to.iter_mut().for_each(rename);
        }
        WorkflowAction::Agent(_) | WorkflowAction::Wait(_) => {}
    }
}

/// What the user chose, or what is there `now` if they left it as it was `before`.
fn changed<T: Clone + PartialEq>(chosen: &T, before: &T, now: T) -> T {
    if chosen == before {
        now
    } else {
        chosen.clone()
    }
}

/// The same for steps. Refused if a step was changed on one side and removed on the other, if both
/// sides moved steps, or if steps were moved on one side and others put between them on the other:
/// nobody saw where those would stand then.
fn merged_steps(
    chosen: &[WorkflowStep],
    before: &[WorkflowStep],
    now: &[WorkflowStep],
) -> Result<Vec<WorkflowStep>, String> {
    let mut stay = Vec::new();
    for old in before {
        let id = &old.id;
        match (find(chosen, id), find(now, id)) {
            (Some(yours), Some(theirs)) => {
                let merged = merged_step(yours, old, theirs).ok_or_else(|| {
                    let title = short_title(chosen, id);
                    format!("步骤“{title}”在别处也修改过，和你的改动无法合并")
                });
                stay.push(merged?);
            }
            (Some(left), None) if left != old => {
                let title = short_title(chosen, id);
                return Err(format!("你修改的步骤“{title}”在别处已经删除，无法合并"));
            }
            (None, Some(left)) if left != old => {
                let title = short_title(now, id);
                return Err(format!("你删除的步骤“{title}”在别处修改过，无法合并"));
            }
            _ => {}
        }
    }
    let order = |steps: &[WorkflowStep]| -> Vec<String> {
        let kept = steps.iter().filter(|step| find(&stay, &step.id).is_some());
        kept.map(|step| step.id.clone()).collect()
    };
    let puts_between = |steps: &[WorkflowStep]| {
        let kept = steps
            .iter()
            .rposition(|step| find(&stay, &step.id).is_some());
        let mut between = steps[..kept.unwrap_or_default()].iter();
        between.any(|step| find(before, &step.id).is_none())
    };
    let (yours, old, theirs) = (order(chosen), order(before), order(now));
    let has_moved = |side: &[String], other: &[String]| side != old && side != other;
    let does_not_fit = |steps: &[WorkflowStep], side: &[String]| {
        let moved = side.iter().zip(&old).find(|(id, old)| id != old);
        let title = moved.map(|(id, _)| short_title(steps, id));
        let title = title.unwrap_or_default();
        Err(format!(
            "步骤“{title}”的位置改变了，和另一处对步骤的修改无法合并"
        ))
    };
    let order = match (has_moved(&yours, &theirs), has_moved(&theirs, &yours)) {
        (true, true) => return does_not_fit(chosen, &yours),
        (true, false) if puts_between(now) => return does_not_fit(chosen, &yours),
        (false, true) if puts_between(chosen) => return does_not_fit(now, &theirs),
        (true, false) => yours,
        _ => theirs,
    };
    // Each added step follows the one it was put behind, or stays at the end. Those of the user
    // come last, so that what was put in between to ask first still does.
    let added = |steps: &[WorkflowStep], behind: Option<&str>| -> Vec<WorkflowStep> {
        let kept = steps
            .iter()
            .rev()
            .find(|step| find(&stay, &step.id).is_some());
        let own_last = kept.map(|step| step.id.as_str());
        let last_place = order.last().map(String::as_str);
        let behind = match behind {
            _ if behind == last_place => own_last,
            _ if behind == own_last => return Vec::new(),
            _ => behind,
        };
        let mut last = None;
        let mut added = Vec::new();
        for step in steps {
            if find(&stay, &step.id).is_some() {
                last = Some(step.id.as_str());
            } else if find(before, &step.id).is_none() && last == behind {
                added.push(step.clone());
            }
        }
        added
    };
    let mut merged = Vec::new();
    for id in std::iter::once(None).chain(order.iter().map(|id| Some(id.as_str()))) {
        merged.extend(id.and_then(|id| find(&stay, id)).cloned());
        merged.extend(added(now, id));
        merged.extend(added(chosen, id));
    }
    Ok(merged)
}

/// Each field for itself, also one that is added to steps later. `None` if both sides made
/// something else of the step.
fn merged_step(
    chosen: &WorkflowStep,
    before: &WorkflowStep,
    now: &WorkflowStep,
) -> Option<WorkflowStep> {
    if chosen == before {
        return Some(now.clone());
    }
    if now == before || now == chosen {
        return Some(chosen.clone());
    }
    let kind = discriminant(&now.action);
    if [chosen, before].map(|step| discriminant(&step.action)) != [kind; 2] {
        return None;
    }
    if matches!(now.action, WorkflowAction::Wait(_)) {
        // What it waits for is one choice.
        return Some(WorkflowStep {
            id: now.id.clone(),
            name: changed(&chosen.name, &before.name, now.name.clone()),
            action: changed(&chosen.action, &before.action, now.action.clone()),
        });
    }
    let [chosen, before, mut merged] = [fields(chosen)?, fields(before)?, fields(now)?];
    merged.retain(|field, _| chosen.contains_key(field) || !before.contains_key(field));
    for (field, value) in chosen {
        if before.get(&field) != Some(&value) {
            merged.insert(field, value);
        }
    }
    serde_json::from_value(Value::Object(merged)).ok()
}

fn fields(step: &WorkflowStep) -> Option<Map<String, Value>> {
    match serde_json::to_value(step) {
        Ok(Value::Object(fields)) => Some(fields),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use lilia_contracts::ConfirmStep;
    use lilia_harness::LiliaPermissionMode;

    use super::super::automation_steps::agent_step;
    use super::*;

    struct Random(u64);

    impl Random {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % end
        }

        fn permission(&mut self) -> LiliaPermissionMode {
            use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
            [Ask, Bypass, ReadOnly][self.below(3)]
        }

        fn step(&mut self, id: String, prompt: String) -> WorkflowStep {
            if self.below(3) > 0 {
                return agent_step(id, prompt, Some(self.permission()));
            }
            let confirm = ConfirmStep {
                question: prompt,
                send_back_to: None,
            };
            WorkflowStep {
                id,
                name: String::new(),
                action: WorkflowAction::Confirm(confirm),
            }
        }

        /// What `who` makes of `before`.
        fn edited(&mut self, before: &[WorkflowStep], who: &str) -> Vec<WorkflowStep> {
            let mut steps = before.to_vec();
            for change in 0..self.below(4) {
                let at = self.below(steps.len());
                let text = format!("{who} {change}");
                let is_alone = steps.len() == 1;
                match (self.below(5), &mut steps[at].action) {
                    (0, WorkflowAction::Agent(agent)) => agent.prompt = text,
                    (1, WorkflowAction::Agent(agent)) => {
                        agent.permission_mode = Some(self.permission().as_str().into());
                    }
                    (2, _) => {
                        let id = free_step_id(&[&steps, before]);
                        let new = self.step(id, text);
                        steps.insert(at, new);
                    }
                    (3, _) if !is_alone => drop(steps.remove(at)),
                    (4, _) => {
                        let step = steps.remove(at);
                        steps.insert(self.below(steps.len() + 1), step);
                    }
                    _ => steps[at].name = text,
                }
            }
            steps
        }
    }

    #[test]
    fn no_change_of_either_side_is_lost() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut merged_count = 0;
        for _ in 0..5_000 {
            let mut before = Vec::new();
            for number in 1..=1 + random.below(4) {
                before.push(random.step(format!("step-{number}"), format!("{number}")));
            }
            let now = random.edited(&before, "别处");
            let saved = |steps: &[WorkflowStep]| AutomationSpec {
                steps: steps.to_vec(),
                ..AutomationSpec::default()
            };
            let mut draft = AutomationDraft::of(&saved(&before));
            draft.steps = random.edited(&before, "用户");
            let merged = draft.onto(&saved(&now));
            let only_one_changed = now == before || draft.steps == before;
            let merged = match merged {
                Ok(merged) => merged,
                Err(conflict) => {
                    assert!(
                        !only_one_changed,
                        "{conflict}: {before:?} {draft:?} {now:?}"
                    );
                    continue;
                }
            };
            merged_count += 1;
            draft.give_way_to(&before, &now);
            let (yours, steps) = (&draft.steps, &merged.steps);
            let seen = format!("{before:?}\n{yours:?}\n{now:?}\n{steps:?}");
            if only_one_changed {
                assert_eq!(steps, if now == before { yours } else { &now }, "{seen}");
            }
            for step in steps {
                let count = steps.iter().filter(|one| one.id == step.id).count();
                assert_eq!(count, 1, "{seen}");
            }
            for step in yours.iter().chain(&now) {
                let (in_yours, in_now) = (find(yours, &step.id), find(&now, &step.id));
                let expected = match (in_yours, find(&before, &step.id), in_now) {
                    (Some(yours), Some(old), Some(now)) => merged_step(yours, old, now),
                    // Removed on one side.
                    (_, Some(_), _) => None,
                    (yours, None, now) => yours.or(now).cloned(),
                };
                assert_eq!(find(steps, &step.id), expected.as_ref(), "{seen}");
            }
        }
        assert!(merged_count > 2_000, "{merged_count}");
    }

    #[test]
    fn each_field_of_a_step_is_merged_for_itself() {
        let before = agent_step("a".into(), "看看".into(), Some(LiliaPermissionMode::Bypass));
        let (mut yours, mut now) = (before.clone(), before.clone());
        if let WorkflowAction::Agent(agent) = &mut yours.action {
            agent.prompt = "仔细看看".into();
            agent.role = Some(lilia_contracts::ProductRole::Review);
        }
        if let WorkflowAction::Agent(agent) = &mut now.action {
            agent.permission_mode = Some(LiliaPermissionMode::ReadOnly.as_str().into());
            agent.asks_for_problems = true;
        }
        now.name = "检查".into();
        let mut expected = now.clone();
        if let WorkflowAction::Agent(agent) = &mut expected.action {
            agent.prompt = "仔细看看".into();
            agent.role = Some(lilia_contracts::ProductRole::Review);
        }
        assert_eq!(merged_step(&yours, &before, &now), Some(expected.clone()));
        // Back again: a field that is not stored when it is empty.
        let mut plain = expected.clone();
        if let WorkflowAction::Agent(agent) = &mut plain.action {
            agent.role = None;
        }
        let mut renamed = expected.clone();
        renamed.name = "复查".into();
        let merged = merged_step(&plain, &expected, &renamed).unwrap();
        plain.name = "复查".into();
        assert_eq!(merged, plain);
    }
}
