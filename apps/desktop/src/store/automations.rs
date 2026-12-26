//! The automations a project shows, how their runs went, and what the user edits of them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use lilia_contracts::{AgentStep, WorkflowAction, WorkflowDefinition, WorkflowStep};
use lilia_harness::{
    AgentProblem, AutomationSpec, LiliaPermissionMode, RunView, SaveAutomationInput,
};
use lilia_product::workflow::check_definition;
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::automation_runs::is_unfinished;
use super::automation_steps::{
    agent_label, agent_problem, agent_step, step_permission, without_unused,
};
use super::project_overview::failure_kind_label;
use super::schedule::{Rhythm, Schedule, StoredSchedule, schedule_text};
use super::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, ProjectPageStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, current_unix_ms,
    parse_cost_limit_cents,
};

/// The automations of all projects.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct AutomationsStore {
    pub loaded: bool,
    pub failed: bool,
    pub all: Vec<AutomationSpec>,
    /// Those of all projects that can be looked at, the most recent first.
    pub runs: Vec<RunView>,
    /// The runs that go on, wait or need the user in the project `active_in`.
    pub active: Vec<String>,
    pub active_in: String,
    /// The automation that is shown, unless a run is.
    pub selected: String,
    pub shown_run: String,
    /// Automations the user started, until their runs are over or wait.
    pub starting: BTreeSet<String>,
    /// Runs about which something is being recorded that the user decided.
    pub changing: BTreeSet<String>,
    /// Those of them where it is recorded, but `runs` does not show it yet.
    pub recorded: BTreeSet<String>,
    /// What the user writes to send a result back, by [`attempt_key`]. It is there while the field is.
    pub comments: BTreeMap<String, String>,
    /// What the user was writing when the run went on without it, by [`step_key`].
    pub late_comments: BTreeMap<String, String>,
    /// What the user enters as the limit of a run. It is there while the field is.
    pub limits: BTreeMap<String, String>,
    pub editor_open: bool,
    pub draft: AutomationDraft,
    /// Closed drafts that say something else than what is saved, by automation. That of a new one
    /// has no id.
    pub kept_drafts: BTreeMap<String, AutomationDraft>,
    /// The draft shows since then what the user has to see before it is saved.
    pub shown_first_at: Option<Instant>,
    /// The step in the editor that is to come into view.
    pub revealed_step: String,
    /// How often something was saved.
    pub saves: u64,
    /// What a step may do that has no permission of its own.
    pub default_permission: LiliaPermissionMode,
    /// The agents that cannot work, by name.
    pub agent_problems: BTreeMap<String, AgentProblem>,
}

/// A draft on its way to be saved.
#[derive(Clone, Debug, PartialEq)]
pub struct SentDraft {
    pub number: u64,
    pub draft: AutomationDraft,
}

/// An automation in the editor.
#[derive(Clone, Debug, PartialEq, Store)]
pub struct AutomationDraft {
    /// Empty for a new one.
    pub id: String,
    /// The project where a new one was begun.
    pub begun_in: String,
    pub name: String,
    pub steps: Vec<WorkflowStep>,
    /// The step whose details are shown.
    pub open_step: String,
    /// It has one step that always goes on in the same conversation, as older versions made it.
    pub shares_conversation: bool,
    /// What the agent may do in that conversation, as far as it is known.
    pub conversation_permission: Option<LiliaPermissionMode>,
    /// Whether the step has it as its own now, because it does not go on in the conversation.
    pub took_permission: bool,
    pub schedule: Schedule,
    pub skip_missed: bool,
    /// Empty if it follows the current project.
    pub project_id: String,
    pub cost_limit: String,
    pub saving: Option<Arc<SentDraft>>,
    /// What was saved when it was opened.
    pub opened_from: Option<AutomationSpec>,
    /// The deleted automation it was written for, if it is to be a new one instead.
    pub copy_of: Option<AutomationSpec>,
}

impl Default for AutomationDraft {
    fn default() -> Self {
        Self {
            id: String::new(),
            begun_in: String::new(),
            name: String::new(),
            steps: vec![agent_step(
                FIRST_STEP.into(),
                String::new(),
                Some(LiliaPermissionMode::Ask),
            )],
            open_step: FIRST_STEP.into(),
            shares_conversation: false,
            conversation_permission: None,
            took_permission: false,
            schedule: Schedule::default(),
            skip_missed: false,
            project_id: String::new(),
            cost_limit: String::new(),
            saving: None,
            opened_from: None,
            copy_of: None,
        }
    }
}

impl AutomationDraft {
    pub fn new_in(project_id: String) -> Self {
        Self {
            begun_in: project_id.clone(),
            project_id,
            ..Self::default()
        }
    }

    /// Names what is edited: an automation, or the new one of a project.
    pub fn key(&self) -> String {
        if self.id.is_empty() {
            format!("new/{}", self.begun_in)
        } else {
            self.id.clone()
        }
    }

    /// Why it cannot be saved, in words for the user.
    pub fn refusal(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("请填写名称".into());
        }
        if parse_cost_limit_cents(&self.cost_limit).is_err() {
            return Some("费用上限应是一个金额，例如 5 或 0.50".into());
        }
        self.schedule
            .problem()
            .map(str::to_owned)
            .or_else(|| self.problem())
    }

    pub fn of(automation: &AutomationSpec) -> Self {
        let steps = automation_steps(automation);
        Self {
            id: automation.id.clone(),
            begun_in: String::new(),
            name: automation.name.clone(),
            open_step: steps
                .first()
                .map(|step| step.id.clone())
                .unwrap_or_default(),
            steps,
            shares_conversation: automation.steps.is_empty(),
            conversation_permission: None,
            took_permission: false,
            schedule: match (automation.on_event, automation.once_at_ms) {
                (Some(event), _) => Schedule::on(event),
                (None, Some(at)) => Schedule::once(at),
                (None, None) => Schedule::of(
                    automation.interval_secs,
                    automation.cron_expr.as_deref(),
                    automation.timezone.as_deref(),
                ),
            },
            skip_missed: automation.skip_missed,
            project_id: automation.project_id.clone().unwrap_or_default(),
            cost_limit: automation
                .cost_limit_cents
                .map(cents_text)
                .unwrap_or_default(),
            saving: None,
            opened_from: Some(automation.clone()),
            copy_of: None,
        }
    }

    pub fn has_task(&self) -> bool {
        self.schedule.rhythm.event().is_some()
    }

    /// Why the steps cannot be used, in words for the user.
    pub fn problem(&self) -> Option<String> {
        let steps = self.steps_to_save();
        check_definition(&WorkflowDefinition { steps }, self.has_task()).err()
    }

    /// The steps without the roles and agents that do not apply.
    fn steps_to_save(&self) -> Vec<WorkflowStep> {
        without_unused(&self.steps, self.has_task())
    }

    /// Its only step if it goes on in the same conversation after it is saved. There is no place for
    /// more than the prompt and the permission then.
    fn step_in_conversation(&self) -> Option<AgentStep> {
        let mut steps = self.steps_to_save();
        let step = steps.pop().filter(|_| steps.is_empty())?;
        let WorkflowAction::Agent(agent) = step.action.clone() else {
            return None;
        };
        let plain = agent_step(
            step.id.clone(),
            agent.prompt.clone(),
            step_permission(&agent),
        );
        (self.shares_conversation && step == plain).then_some(agent)
    }

    pub fn keeps_conversation(&self) -> bool {
        self.step_in_conversation().is_some()
    }

    /// Whether it says the same as `other`, whatever is shown of its steps and saved now.
    pub fn is_same_text(&self, other: &Self) -> bool {
        let text = |draft: &Self| Self {
            open_step: String::new(),
            conversation_permission: None,
            took_permission: false,
            saving: None,
            ..draft.clone()
        };
        text(self) == text(other)
    }

    /// Whether the user sees the same in the editor, except which step is open.
    pub fn shows_same(&self, other: &Self) -> bool {
        let shown = |draft: &Self| Self {
            open_step: String::new(),
            conversation_permission: draft
                .conversation_permission
                .filter(|_| draft.steps.iter().any(says_no_permission)),
            took_permission: false,
            saving: None,
            opened_from: None,
            copy_of: None,
            ..draft.clone()
        };
        self.was_on() == other.was_on() && shown(self) == shown(other)
    }

    /// Whether the automation was on when it was opened.
    pub(super) fn was_on(&self) -> bool {
        self.opened_from.as_ref().is_none_or(|saved| saved.enabled)
    }

    /// `steps`, where those without a permission of their own have that of the conversation.
    pub(super) fn with_permission_of_conversation(
        &self,
        steps: &[WorkflowStep],
    ) -> Vec<WorkflowStep> {
        let mut steps = steps.to_vec();
        if let Some(mode) = self.conversation_permission {
            for step in &mut steps {
                if let WorkflowAction::Agent(agent) = &mut step.action
                    && step_permission(agent).is_none()
                {
                    agent.permission_mode = Some(mode.as_str().to_owned());
                }
            }
        }
        steps
    }

    /// What is left to save after it was `saved` as it was sent.
    pub fn after_save(self, saved: &AutomationSpec) -> Self {
        Self {
            id: saved.id.clone(),
            begun_in: String::new(),
            shares_conversation: saved.steps.is_empty(),
            took_permission: false,
            saving: None,
            opened_from: Some(saved.clone()),
            copy_of: None,
            ..self
        }
    }

    /// Whether what is saved goes on in a conversation. Its step can do what it can do there.
    fn is_of_conversation(&self) -> bool {
        let saved = self.opened_from.as_ref();
        saved.is_some_and(|saved| saved.steps.is_empty() && saved.conversation_id.is_some())
    }

    /// The same for a new automation, begun in the project `begun_in`, if it cannot be saved to
    /// its own.
    pub fn as_new(self, begun_in: String) -> Self {
        let steps = if self.is_of_conversation() {
            self.with_permission_of_conversation(&self.steps)
        } else {
            self.steps.clone()
        };
        Self {
            steps,
            id: String::new(),
            begun_in,
            shares_conversation: false,
            conversation_permission: None,
            took_permission: false,
            opened_from: None,
            copy_of: self.opened_from,
            ..self
        }
    }

    /// Whether the automation is on after it is saved.
    pub fn is_on(&self, now: u64) -> bool {
        let once_at = match self.schedule.stored() {
            Some(StoredSchedule::Once(at)) => Some(at),
            _ => None,
        };
        let saved = self.opened_from.as_ref().or(self.copy_of.as_ref());
        saved.is_none_or(|saved| is_on_after_save(saved, once_at, now))
    }

    /// What to save, and in which time zone. `None` while something is missing or wrong.
    pub fn stored(&self) -> Option<(SaveAutomationInput, Option<String>)> {
        if self.name.trim().is_empty() || self.problem().is_some() {
            return None;
        }
        let mut input = SaveAutomationInput {
            id: (!self.id.is_empty()).then(|| self.id.clone()),
            name: self.name.clone(),
            interval_secs: 3_600,
            skip_missed: self.skip_missed,
            cost_limit_cents: parse_cost_limit_cents(&self.cost_limit).ok()?,
            project_id: (!self.project_id.is_empty()).then(|| self.project_id.clone()),
            enabled: self.is_on(current_unix_ms() as u64),
            ..SaveAutomationInput::default()
        };
        match self.step_in_conversation() {
            Some(agent) => {
                input.permission_mode = step_permission(&agent);
                input.prompt = agent.prompt;
            }
            None => {
                // Every step says itself what it may do.
                input.steps = self.steps_to_save();
            }
        }
        let mut zone = None;
        match self.schedule.stored()? {
            StoredSchedule::Interval(secs) => input.interval_secs = secs,
            StoredSchedule::Once(at) => input.once_at_ms = Some(at),
            StoredSchedule::Event(event) => input.on_event = Some(event),
            StoredSchedule::Rule { rule, timezone } => {
                input.cron_expr = Some(rule);
                zone = timezone;
            }
        }
        Some((input, zone))
    }
}

/// Whether an agent step has the permission of its conversation or the default one.
pub(super) fn says_no_permission(step: &WorkflowStep) -> bool {
    match &step.action {
        WorkflowAction::Agent(agent) => step_permission(agent).is_none(),
        _ => false,
    }
}

/// The step of an automation that only has a prompt.
const FIRST_STEP: &str = "agent";

/// Each agent step with what it may do, or `None` if that is decided when a run starts.
pub fn automation_steps(automation: &AutomationSpec) -> Vec<WorkflowStep> {
    let of_automation = automation.permission_mode;
    if automation.steps.is_empty() {
        let prompt = automation.prompt.clone();
        return vec![agent_step(FIRST_STEP.into(), prompt, of_automation)];
    }
    let mut steps = automation.steps.clone();
    for step in &mut steps {
        if let WorkflowAction::Agent(agent) = &mut step.action
            && agent.permission_mode.is_none()
        {
            agent.permission_mode = of_automation.map(|mode| mode.as_str().to_owned());
        }
    }
    steps
}

/// What the agent steps of an automation may do. `None` if it has no agent steps. Tracked.
pub fn automation_permission(
    store: Store<WorkbenchStore>,
    automation: &AutomationSpec,
) -> Option<String> {
    let draft = AutomationDraft::of(automation);
    let mut texts = draft.steps.iter().filter_map(|step| match &step.action {
        WorkflowAction::Agent(agent) => Some(step_permission_text(store, &draft, agent)),
        _ => None,
    });
    let first = texts.next()?;
    if texts.any(|text| text != first) {
        return Some("按每一步的设置".into());
    }
    Some(first)
}

/// Who does the agent steps of an automation, if that is not always the default one. Tracked.
pub fn automation_agent(
    store: Store<WorkbenchStore>,
    automation: &AutomationSpec,
) -> Option<String> {
    let steps = automation
        .steps
        .iter()
        .filter_map(|step| match &step.action {
            WorkflowAction::Agent(agent) => Some(agent.agent.as_deref()),
            _ => None,
        });
    let agents: BTreeSet<Option<&str>> = steps.collect();
    match agents.into_iter().collect::<Vec<_>>().as_slice() {
        [] | [None] => None,
        [Some(name)] => Some(agent_label(store, name)),
        _ => Some("按每一步的设置".into()),
    }
}

/// Which steps have an agent that cannot work, in words for the user. Tracked.
pub fn automation_agent_problems(
    store: Store<WorkbenchStore>,
    automation: &AutomationSpec,
) -> Vec<String> {
    let steps = automation.steps.iter().enumerate();
    let problems = steps.filter_map(|(at, step)| {
        let WorkflowAction::Agent(agent) = &step.action else {
            return None;
        };
        let problem = agent_problem(store, agent.agent.as_deref()?)?.user_message();
        Some(match automation.steps.len() {
            1 => problem.to_owned(),
            _ => format!("第 {} 步：{problem}", at + 1),
        })
    });
    problems.collect()
}

/// What `agent`, a step of `draft`, may do if it has no permission of its own. Tracked.
pub fn unset_permission_text(
    store: Store<WorkbenchStore>,
    draft: &AutomationDraft,
    agent: &AgentStep,
) -> String {
    if goes_on_in_conversation(store, draft) {
        return "与会话相同".into();
    }
    let default = store.project_page().automations().default_permission();
    let default = default.get();
    let name = agent.agent.as_deref().filter(|_| !draft.has_task());
    let own = name.and_then(|name| {
        let agents = store.conversation().composer().custom_profiles();
        agents.with(|agents| agents.iter().find(|one| one.name == name)?.permission_mode)
    });
    match own {
        Some(own) if own.at_most(default) != default => {
            format!("代理的权限（{}）", permission_label(own.at_most(default)))
        }
        _ => format!("默认权限（{}）", permission_label(default)),
    }
}

/// What `agent`, a step of `draft`, may do, in words. Tracked.
pub fn step_permission_text(
    store: Store<WorkbenchStore>,
    draft: &AutomationDraft,
    agent: &AgentStep,
) -> String {
    match step_permission(agent) {
        Some(mode) => permission_label(mode).to_owned(),
        None => unset_permission_text(store, draft, agent),
    }
}

/// `draft` with the permission of its conversation written into the step that had no other, if it
/// does not go on there. `None` if there is nothing to write.
fn with_taken_permission(
    store: Store<WorkbenchStore>,
    draft: &AutomationDraft,
) -> Option<AutomationDraft> {
    if !draft.is_of_conversation() || draft.conversation_permission.is_none() {
        return None;
    }
    let steps = draft.with_permission_of_conversation(&draft.steps);
    if steps == draft.steps || untrack(|| goes_on_in_conversation(store, draft)) {
        return None;
    }
    Some(AutomationDraft {
        steps,
        took_permission: true,
        ..draft.clone()
    })
}

/// `draft` without the permission that its step took from the conversation, if it goes on there
/// again. `None` if there is nothing to take out.
fn with_returned_permission(
    store: Store<WorkbenchStore>,
    draft: &AutomationDraft,
) -> Option<AutomationDraft> {
    if !draft.took_permission || !untrack(|| goes_on_in_conversation(store, draft)) {
        return None;
    }
    let mut returned = draft.clone();
    let step = returned
        .steps
        .iter_mut()
        .find(|step| step.id == FIRST_STEP)?;
    if let WorkflowAction::Agent(agent) = &mut step.action {
        agent.permission_mode = None;
    }
    returned.took_permission = false;
    Some(returned)
}

/// To be called after something changed that can take the automation in the editor away from its
/// conversation or back to it. What may be done there has to be known.
pub fn take_permission_of_conversation(store: Store<WorkbenchStore>) {
    let draft = store.project_page().automations().draft();
    let changed = untrack(|| {
        draft.with(|draft| {
            with_returned_permission(store, draft).or_else(|| with_taken_permission(store, draft))
        })
    });
    if let Some(changed) = changed {
        draft.steps().set(changed.steps);
        draft.took_permission().set(changed.took_permission);
    }
}

/// The user chose what the step may do. It is not that of the conversation then.
pub fn keep_chosen_permission(store: Store<WorkbenchStore>, step: &str) {
    if step == FIRST_STEP {
        let draft = store.project_page().automations().draft();
        draft.took_permission().set(false);
    }
}

/// Whether a run takes place in a conversation that is there already, once `draft` is saved. Tracked.
pub fn goes_on_in_conversation(store: Store<WorkbenchStore>, draft: &AutomationDraft) -> bool {
    let Some(saved) = &draft.opened_from else {
        return false;
    };
    let is_moved = saved.project_id.as_deref().unwrap_or_default() != draft.project_id;
    draft.keeps_conversation()
        && !is_deleted(store, draft)
        && !is_refused(store, draft)
        && store.shell().conversations().with(|rows| {
            let row = rows
                .iter()
                .find(|row| saved.conversation_id.as_deref() == Some(row.id.as_str()));
            row.is_some_and(|row| !is_moved || row.project_id == draft.project_id)
        })
}

/// Why the conversation of an automation cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchivedPart {
    Conversation,
    Project,
}

/// What is archived, so that `automation` cannot go on in its conversation. Tracked.
pub fn archived_part(
    store: Store<WorkbenchStore>,
    automation: &AutomationSpec,
) -> Option<ArchivedPart> {
    let id = automation.conversation_id.as_deref()?;
    let shell = store.shell();
    let project = shell.conversations().with(|rows| {
        let row = rows.iter().find(|row| row.id == id);
        row.map(|row| row.project_id.clone())
    })?;
    let is_listed = |ids: Vec<String>, id: &str| ids.iter().any(|one| one == id);
    if !automation.steps.is_empty() {
        None
    } else if is_listed(shell.archived_conversation_ids().get(), id) {
        Some(ArchivedPart::Conversation)
    } else {
        is_listed(shell.archived_project_ids().get(), &project).then_some(ArchivedPart::Project)
    }
}

/// Whether the user would see the same in the editor.
pub fn has_same_settings(one: &AutomationSpec, other: &AutomationSpec) -> bool {
    AutomationDraft::of(one).shows_same(&AutomationDraft::of(other))
}

/// Whether the automation is on after it is saved with `once_at` as its only time. One that ran at
/// its only time is off, and on again when the user gives it another time.
pub fn is_on_after_save(saved: &AutomationSpec, once_at: Option<u64>, now: u64) -> bool {
    let is_over = saved.once_at_ms.is_some_and(|at| at <= now) && once_at != saved.once_at_ms;
    saved.enabled || is_over
}

pub fn cents_text(cents: u64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

pub const PERMISSIONS: [LiliaPermissionMode; 4] = [
    LiliaPermissionMode::Ask,
    LiliaPermissionMode::AutoEdit,
    LiliaPermissionMode::Bypass,
    LiliaPermissionMode::ReadOnly,
];

pub const fn permission_label(mode: LiliaPermissionMode) -> &'static str {
    match mode {
        LiliaPermissionMode::Ask => "每次确认",
        LiliaPermissionMode::AutoEdit => "自动编辑",
        LiliaPermissionMode::Bypass => "自动放行",
        LiliaPermissionMode::ReadOnly => "仅只读",
    }
}

/// What to say of `error`, which is that of a run that failed.
pub fn run_error_text(error: &str) -> &str {
    let said: [(&[&str], &str); 5] = [
        (&["agent.budget.cost_limit_reached"], "已达到费用上限"),
        (
            &["agent.budget.cost_unknown"],
            "无法读取已用的费用，没有继续运行",
        ),
        (
            &["agent.provider_unavailable"],
            "没有可用的模型，请先在设置中添加模型服务",
        ),
        (
            &["agent.adapter.rate_limited", "HTTP 429"],
            "模型服务的请求过多，请稍后再试",
        ),
        (
            &[
                "agent.adapter.timeout",
                "agent.adapter.transport",
                "agent.adapter.retry_exhausted",
                "agent.turn_timeout",
                "timed out",
                "HTTP 5",
            ],
            "模型服务没有回应",
        ),
    ];
    let known = said
        .into_iter()
        .find(|(marks, _)| marks.iter().any(|mark| error.contains(mark)));
    if let Some((_, text)) = known {
        return text;
    }
    let kind = error
        .find("agent.")
        .and_then(|at| failure_kind_label(&error[at..]));
    let is_in_words = error.starts_with(|first: char| !first.is_ascii());
    kind.unwrap_or(if is_in_words { error } else { "没有完成" })
}

pub fn took_text(ms: u64) -> String {
    match ms / 1000 {
        0 => String::from("不到 1 秒"),
        secs @ 1..60 => format!("{secs} 秒"),
        secs @ 60..3_600 => format!("{} 分钟", secs / 60),
        secs => match secs % 3_600 / 60 {
            0 => format!("{} 小时", secs / 3_600),
            minutes => format!("{} 小时 {minutes} 分钟", secs / 3_600),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutomationGroup {
    /// Runs, not automations.
    Active,
    Enabled,
    Disabled,
}

impl AutomationGroup {
    pub const ALL: [Self; 3] = [Self::Active, Self::Enabled, Self::Disabled];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "正在进行",
            Self::Enabled => "已启用",
            Self::Disabled => "已停用",
        }
    }
}

/// Why an automation shows in projects other than its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Homeless {
    /// It follows the project the user is in.
    Follows,
    Deleted,
}

impl Homeless {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Follows => "跟随当前项目",
            Self::Deleted => "项目已删除",
        }
    }
}

/// Tracked.
pub fn homeless(store: Store<WorkbenchStore>, automation: &AutomationSpec) -> Option<Homeless> {
    let Some(project) = automation.project_id.as_deref() else {
        return Some(Homeless::Follows);
    };
    let exists = store
        .shell()
        .projects()
        .with(|projects| projects.iter().any(|one| one.id == project));
    (!exists).then_some(Homeless::Deleted)
}

/// The automations the project page lists. Tracked.
pub fn listed_automations(store: Store<WorkbenchStore>) -> Vec<AutomationSpec> {
    let page = store.project_page();
    let project = page.project_id().get();
    let mut listed = page.automations().all().get();
    listed.retain(|one| {
        one.project_id.as_deref() == Some(project.as_str()) || homeless(store, one).is_some()
    });
    listed
}

/// The runs that go on, wait or need the user. Tracked.
pub fn active_runs(store: Store<WorkbenchStore>) -> Vec<RunView> {
    let page = store.project_page();
    let automations = page.automations();
    if automations.active_in().get() != page.project_id().get() {
        return Vec::new();
    }
    let active = automations.active().get();
    automations.runs().with(|runs| {
        let run = |id: &String| runs.iter().find(|run| run.id.as_str() == id).cloned();
        active.iter().filter_map(run).collect()
    })
}

/// Tracked.
pub fn last_run(store: Store<WorkbenchStore>, id: &str) -> Option<RunView> {
    let runs = store.project_page().automations().runs();
    runs.with(|runs| {
        let of_automation = |run: &&RunView| run.automation_id.as_deref() == Some(id);
        runs.iter().find(of_automation).cloned()
    })
}

/// The last run that is not over. Tracked.
pub fn open_run(store: Store<WorkbenchStore>, id: &str) -> Option<RunView> {
    last_run(store, id).filter(is_unfinished)
}

/// Tracked.
pub fn find_run(store: Store<WorkbenchStore>, id: &str) -> Option<RunView> {
    let runs = store.project_page().automations().runs();
    runs.with(|runs| runs.iter().find(|run| run.id.as_str() == id).cloned())
}

/// The runs of a task, the most recent first. Tracked.
pub fn runs_of_task(store: Store<WorkbenchStore>, task: &str) -> Vec<RunView> {
    let runs = store.project_page().automations().runs();
    let of_task = |run: &&RunView| run.task.as_ref().is_some_and(|one| one.id.as_str() == task);
    runs.with(|runs| runs.iter().filter(of_task).cloned().collect())
}

/// What the tab counts: what is on and what goes on without belonging to that. Tracked.
pub fn count_automations(store: Store<WorkbenchStore>) -> usize {
    let mut listed = listed_automations(store);
    listed.retain(|one| one.enabled);
    let active = active_runs(store).into_iter().filter(|run| {
        let id = run.automation_id.as_deref();
        !listed.iter().any(|one| Some(one.id.as_str()) == id)
    });
    active.count() + listed.len()
}

pub fn show_automation(store: Store<WorkbenchStore>, id: String) {
    let automations = store.project_page().automations();
    automations.shown_run().set(String::new());
    automations.selected().set(id);
}

pub fn show_run(store: Store<WorkbenchStore>, id: String) {
    let automations = store.project_page().automations();
    automations.selected().set(String::new());
    automations.shown_run().set(id);
}

pub fn trigger_text(automation: &AutomationSpec) -> String {
    if let Some(event) = automation.on_event {
        return Schedule::on(event).rhythm.label().to_owned();
    }
    if automation.once_at_ms.is_some() {
        return Rhythm::Once.label().to_owned();
    }
    schedule_text(
        automation.interval_secs,
        automation.cron_expr.as_deref(),
        automation.timezone.as_deref(),
    )
}

/// Tracked.
pub fn find_automation(store: Store<WorkbenchStore>, id: &str) -> Option<AutomationSpec> {
    let all = store.project_page().automations().all();
    all.with(|all| all.iter().find(|one| one.id == id).cloned())
}

/// What is saved now, if that is something else than what `draft` was opened from. Tracked.
pub fn changed_since_opened(
    store: Store<WorkbenchStore>,
    draft: &AutomationDraft,
) -> Option<AutomationSpec> {
    let opened_from = draft.opened_from.as_ref()?;
    find_automation(store, &draft.id).filter(|saved| !has_same_settings(saved, opened_from))
}

/// Whether what `draft` was opened from was deleted meanwhile. Tracked.
pub fn is_deleted(store: Store<WorkbenchStore>, draft: &AutomationDraft) -> bool {
    !draft.id.is_empty()
        && store.project_page().automations().loaded().get()
        && find_automation(store, &draft.id).is_none()
}

/// Whether `draft` can only be saved as a new automation, because it does not go together with what
/// was changed elsewhere. Tracked.
fn is_refused(store: Store<WorkbenchStore>, draft: &AutomationDraft) -> bool {
    changed_since_opened(store, draft).is_some_and(|saved| draft.onto(&saved).is_err())
}

/// Whether the user changed something in `draft` that is not on its way to be saved.
pub fn is_edited(draft: &AutomationDraft) -> bool {
    let mut known = match (&draft.saving, &draft.opened_from) {
        (Some(sent), _) => sent.draft.clone(),
        (None, Some(saved)) => AutomationDraft::of(saved),
        (None, None) => AutomationDraft::new_in(draft.begun_in.clone()),
    };
    if draft.is_same_text(&known) {
        return false;
    }
    if draft.took_permission {
        known.steps = draft.with_permission_of_conversation(&known.steps);
    }
    !draft.is_same_text(&known)
}

pub fn has_unsaved_automation(store: Store<WorkbenchStore>) -> bool {
    let automations = store.project_page().automations();
    untrack(|| {
        let kept = automations.kept_drafts();
        kept.with(|kept| kept.values().any(is_edited))
            || automations.editor_open().get() && automations.draft().with(is_edited)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_of_a_run_is_said_without_its_code() {
        for (error, said) in [
            (
                "agent error: agent.adapter.http_status: provider returned HTTP 503",
                "模型服务没有回应",
            ),
            (
                "mutsuki runtime error: agent turn timed out",
                "模型服务没有回应",
            ),
            (
                "agent error: agent.budget.cost_limit_reached: 已达到本次运行的费用上限 $2.00",
                "已达到费用上限",
            ),
            (
                "agent error: agent.adapter.http_status: provider returned HTTP 401",
                "模型请求失败",
            ),
            (
                "agent error: agent.credential.invalid: no key",
                "凭据配置错误",
            ),
            ("storage error: disk full", "没有完成"),
            ("自动化已删除", "自动化已删除"),
            ("", "没有完成"),
        ] {
            assert_eq!(run_error_text(error), said, "{error}");
        }
    }
}
