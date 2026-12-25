//! What the overview of a project shows beyond its tasks and milestones: the conversations that
//! need the user, and what they used.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lilia_contracts::{
    ConversationId, LocalDate, ProductConversation, ProductWorkflowRun, ProjectId, WorkflowRunId,
};
use lilia_product::{
    Attention, AttentionReason, AttentionSubject, ProjectOverview, RunFailure, project_overview,
    visible_excerpt, visible_line,
};
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::AgentUsage;

use crate::answered_by::PricedModel;
use crate::conversation_bridge::now_unix_ms;
use crate::engine::LiliaAgentEngine;
use crate::runtime::LiliaHarnessRuntime;
use crate::session_digest::{SessionDigest, TurnEnd};
use crate::turn_summary::command_of_call;
use crate::usage_stats::{add_usage, local_day_from_unix_ms, usage_cost_usd, usage_tokens};
use crate::{ConversationRunState, HarnessError};

const MAX_REASON_CHARS: usize = 200;
const UNREADABLE_QUESTION: &str = "等待你的批准或回答";

/// Local days, today included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UsageRange {
    Today,
    #[default]
    Last7Days,
    Last30Days,
    All,
}

impl UsageRange {
    fn first_day(self, today: i64) -> Option<i64> {
        match self {
            Self::Today => Some(today),
            Self::Last7Days => Some(today - 6),
            Self::Last30Days => Some(today - 29),
            Self::All => None,
        }
    }
}

/// What a conversation and its subagents used.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversationUsage {
    pub conversation_id: ConversationId,
    pub title: String,
    pub tokens: u64,
    /// `None` if the price of a model it used is not known.
    pub cost_usd: Option<f64>,
    /// More was used in the range, or may have been: a provider or an older version did not record
    /// it or not when, or a session cannot be read. `tokens` can be 0 then.
    pub incomplete: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectUsage {
    /// Those with usage in the range, the most tokens first.
    pub conversations: Vec<ConversationUsage>,
    pub tokens: u64,
    /// Without the conversations that have no price; `None` if none has one.
    pub cost_usd: Option<f64>,
    /// How many conversations `cost_usd` leaves out because they have no price.
    pub unpriced: usize,
    pub incomplete: usize,
}

/// Reads what the conversations of a project used. Hosts can keep it without the runtime and must
/// not call it on the UI thread: a session that changed since the last call is read whole.
#[derive(Clone)]
pub struct ProjectUsageReader {
    store: Arc<SqliteProductStore>,
    engine: Arc<LiliaAgentEngine>,
}

impl ProjectUsageReader {
    /// Usage counts in the conversation that caused it and on the day it happened. A fork starts
    /// at zero although it holds a copy of the log. Replies that were regenerated and turns that
    /// were compacted away still count; deleted conversations do not.
    pub fn read(
        &self,
        project_id: &ProjectId,
        range: UsageRange,
    ) -> Result<ProjectUsage, HarnessError> {
        let utc_offset = self.engine.persistence().local_utc_offset_secs();
        let day = |at_ms| local_day_from_unix_ms(at_ms, utc_offset);
        let first_day = range.first_day(day(now_unix_ms()));
        let mut sessions: HashMap<String, Vec<String>> = HashMap::new();
        for (conversation, session) in self.store.sessions_in_project(project_id)? {
            sessions.entry(conversation).or_default().push(session);
        }
        let mut project = ProjectUsage::default();
        for conversation in self.store.list_conversations()? {
            let Some(own) = sessions.remove(conversation.id.as_str()) else {
                continue;
            };
            // What has no time was used no later than the last turn.
            let may_be_in_range =
                first_day.is_none_or(|first| day(conversation.updated_at) >= first);
            let is_in_range = |at_ms: i64| match first_day {
                None => true,
                Some(first) => at_ms > 0 && day(at_ms) >= first,
            };
            let used = self.conversation_usage(&conversation, own, may_be_in_range, is_in_range);
            if used.tokens == 0 && !used.incomplete {
                continue;
            }
            project.tokens = project.tokens.saturating_add(used.tokens);
            project.incomplete += usize::from(used.incomplete);
            match used.cost_usd {
                Some(cost) => *project.cost_usd.get_or_insert(0.0) += cost,
                None => project.unpriced += usize::from(used.tokens > 0),
            }
            project.conversations.push(used);
        }
        project
            .conversations
            .sort_by_key(|used| std::cmp::Reverse(used.tokens));
        Ok(project)
    }

    fn conversation_usage(
        &self,
        conversation: &ProductConversation,
        sessions: Vec<String>,
        may_be_in_range: bool,
        is_in_range: impl Fn(i64) -> bool,
    ) -> ConversationUsage {
        let used = usage_by_model(
            &self.engine,
            conversation,
            sessions,
            may_be_in_range,
            is_in_range,
        );
        let costs = used.by_model.iter().map(|((model, protocol), usage)| {
            usage_cost_usd(protocol.as_deref(), model.as_deref(), usage)
        });
        ConversationUsage {
            conversation_id: conversation.id.clone(),
            title: visible_line(&conversation.title),
            tokens: used.by_model.values().map(usage_tokens).sum(),
            cost_usd: (!used.by_model.is_empty()).then(|| costs.sum()).flatten(),
            incomplete: used.incomplete,
        }
    }
}

/// What is known of the cost of a conversation until now. What a fork copied cost nothing. Fails if
/// a part cannot be read.
pub(crate) fn spent_usd(
    engine: &LiliaAgentEngine,
    conversation_id: &ConversationId,
) -> Result<f64, HarnessError> {
    let Some(store) = engine.product_store() else {
        return Ok(0.0);
    };
    let conversation = store.get_conversation(conversation_id)?;
    let sessions = store
        .sessions_in_project(&conversation.project_id)?
        .into_iter()
        .filter(|(owner, _)| owner == conversation_id.as_str())
        .map(|(_, session)| session)
        .collect();
    let used = usage_by_model(engine, &conversation, sessions, true, |_| true);
    if let Some(error) = used.unreadable {
        return Err(error);
    }
    let costs = used
        .by_model
        .iter()
        .filter_map(|((model, protocol), usage)| {
            usage_cost_usd(protocol.as_deref(), model.as_deref(), usage)
        });
    Ok(costs.sum())
}

struct UsageByModel {
    by_model: HashMap<PricedModel, AgentUsage>,
    incomplete: bool,
    /// Why a session is missing, if one is.
    unreadable: Option<HarnessError>,
}

fn usage_by_model(
    engine: &LiliaAgentEngine,
    conversation: &ProductConversation,
    sessions: Vec<String>,
    may_be_in_range: bool,
    is_in_range: impl Fn(i64) -> bool,
) -> UsageByModel {
    // A fork copies the log of its source, which is older than the fork.
    let is_copy = |at_ms: i64| match at_ms {
        0 => conversation.forked_from.is_some(),
        at_ms => at_ms < conversation.created_at,
    };
    let overrides = engine.conversation_overrides();
    let own_model = overrides.model_override(conversation.id.as_str());
    let own_provider = overrides.provider_override(conversation.id.as_str());
    let is_running = engine.run_states().state(&conversation.id) == ConversationRunState::Running;

    let (mut incomplete, mut unreadable) = (false, None);
    let mut by_model: HashMap<PricedModel, AgentUsage> = HashMap::new();
    let mut counted = HashSet::new();
    let mut visited = HashSet::new();
    // Each with the model of its parent and its protocol if it is a subagent.
    let mut open: Vec<(String, Option<PricedModel>)> = sessions
        .into_iter()
        .map(|session| (session, None))
        .collect();
    while let Some((session_id, parent)) = open.pop() {
        if !visited.insert(session_id.clone()) {
            continue;
        }
        let digest = match engine.persistence().digest(&session_id) {
            Ok(Some(digest)) => digest,
            // A session is stored with its first event.
            Ok(None) => continue,
            Err(error) => {
                incomplete |= may_be_in_range;
                unreadable = Some(error);
                continue;
            }
        };
        // The price of what the log does not say more about.
        let model = match &parent {
            // The profiles name a model even if none is set up.
            _ if !engine.has_registered_provider() => (None, None),
            None => {
                engine.priced_model(&digest.profile_id, own_model.clone(), own_provider.clone())
            }
            Some(parent) => engine.priced_subagent_model(&digest.subagent_model, parent.clone()),
        };
        let copies = digest.compacted_from.iter().cloned();
        open.extend(copies.map(|session| (session, parent.clone())));
        // One that was started before the fork belongs to the source, however long it runs.
        let subagents = digest.subagent_sessions.iter();
        open.extend(
            subagents
                .filter(|(_, started_at)| !is_copy(*started_at))
                .map(|(session, _)| (session.clone(), Some(model.clone()))),
        );

        // What a fork did itself cannot be told from what it copied if it has no time.
        if parent.is_none() && conversation.forked_from.is_some() {
            incomplete |= may_be_in_range && digest.usage.iter().any(|entry| entry.at_ms == 0);
        }
        // What a subagent did is never a copy.
        let is_own = |at_ms| parent.is_some() || !is_copy(at_ms);
        for entry in digest.usage.iter().filter(|entry| is_own(entry.at_ms)) {
            if !counted.insert((entry.turn_id.clone(), entry.event_id.clone(), entry.at_ms)) {
                continue;
            }
            if is_in_range(entry.at_ms) {
                for (answered_by, usage) in &entry.usage {
                    let model = engine.answering_model(answered_by.as_ref(), &model);
                    add_usage(by_model.entry(model).or_default(), usage);
                }
            } else {
                incomplete |= entry.at_ms == 0 && may_be_in_range;
            }
        }
        incomplete |= digest.unreported.iter().any(|(turn_id, at_ms)| {
            let is_going_on = is_running && digest.open_turn.as_ref() == Some(turn_id);
            is_own(*at_ms)
                && !is_going_on
                && (is_in_range(*at_ms) || *at_ms == 0 && may_be_in_range)
        });
    }
    UsageByModel {
        by_model,
        incomplete,
        unreadable,
    }
}

impl LiliaHarnessRuntime {
    pub fn project_usage_reader(&self) -> ProjectUsageReader {
        ProjectUsageReader {
            store: self.shared_product_store(),
            engine: self.shared_engine(),
        }
    }

    /// `today` is the date where the user is. `asked_elsewhere` are the conversations that wait
    /// for an answer only the host knows of, as those of subagents and MCP servers. Not for the UI
    /// thread: it reads the sessions of the conversations that need the user.
    pub fn project_overview(
        &self,
        project_id: &ProjectId,
        today: LocalDate,
        asked_elsewhere: Vec<Attention>,
    ) -> Result<ProjectOverview, HarnessError> {
        let store = self.product_store();
        let seen = store.conversations_with_seen_failure(project_id)?;
        let (runs, said) = self.interrupted_runs(project_id)?;
        let mut conversations = asked_elsewhere;
        conversations.extend(runs);
        for conversation in store.list_conversations()? {
            let subject = AttentionSubject::Conversation(conversation.id.clone());
            if conversation.archived
                || &conversation.project_id != project_id
                || conversations.iter().any(|known| known.subject == subject)
            {
                continue;
            }
            let reason = match self.run_states().state(&conversation.id) {
                ConversationRunState::WaitingUser => Some(self.question_of(&conversation.id)),
                ConversationRunState::Failed
                    if !seen.contains(&conversation.id) && !said.contains(&conversation.id) =>
                {
                    Some(self.failure_of(&conversation))
                }
                _ => None,
            };
            if let Some(reason) = reason {
                let stopped_at = conversation.interrupted_at.or_else(|| {
                    let digest = self.last_run_digest(&conversation.id)?;
                    (digest.last_event_at > 0).then_some(digest.last_event_at)
                });
                conversations.push(Attention {
                    subject,
                    title: conversation.title,
                    reason,
                    since: Some(stopped_at.unwrap_or(conversation.updated_at)),
                });
            }
        }
        let products = self.product_service();
        Ok(project_overview(
            conversations,
            &products.tasks_in_project(project_id)?,
            products.milestone_overviews(project_id, today)?,
        ))
    }

    /// The runs of automations that the exit before this start cut off and nothing followed, with
    /// the conversations they say it for.
    fn interrupted_runs(
        &self,
        project_id: &ProjectId,
    ) -> Result<(Vec<Attention>, HashSet<ConversationId>), HarnessError> {
        let store = self.product_store();
        let (mut attention, mut said) = (Vec::new(), HashSet::new());
        for run in self.automation_service().cut_off_runs()? {
            let is_shown = project_of(store, &run).is_none_or(|id| id == *project_id);
            let latest = store.list_workflow_runs(Some(run.workflow_id.as_str()))?;
            let is_latest = latest.first().is_some_and(|latest| latest.id == run.id);
            let Some(step) = run.steps.last().filter(|_| is_shown && is_latest) else {
                continue;
            };
            said.extend(step.conversation_id.clone());
            attention.push(Attention {
                subject: AttentionSubject::Run(run.id),
                title: visible_line(&run.name),
                reason: AttentionReason::Interrupted,
                since: Some(step.started_at),
            });
        }
        Ok((attention, said))
    }

    /// Takes the failure of the last run, or that it was cut off, from the overview. The next run
    /// that fails is news again.
    /// Returns whether the user had not seen it before.
    pub fn mark_failure_seen(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<bool, HarnessError> {
        let failed = self.run_states().state(conversation_id) == ConversationRunState::Failed;
        let store = self.product_store();
        let is_news = failed && store.set_failure_seen(conversation_id, true)?;
        Ok(self.automation_service().forget_cut_off_in(conversation_id) || is_news)
    }

    /// Takes a run that was cut off from the overview, like looking at its conversation does.
    /// Returns whether the user had not seen it before.
    pub fn mark_run_seen(&self, run: &WorkflowRunId) -> Result<bool, HarnessError> {
        let Some(conversation) = self.automation_service().forget_cut_off(run) else {
            return Ok(false);
        };
        if let Some(conversation) = conversation {
            self.mark_failure_seen(&conversation)?;
        }
        Ok(true)
    }

    fn question_of(&self, conversation_id: &ConversationId) -> AttentionReason {
        let approvals = self
            .conversation_pending_approvals(conversation_id)
            .unwrap_or_default();
        if let Some(first) = approvals.first() {
            let input = first.input.as_ref();
            let command = input.and_then(|input| command_of_call(&first.request.tool, input));
            return AttentionReason::Approval {
                tool: first.request.tool.clone(),
                text: attention_line(&command.unwrap_or_else(|| first.description())),
                more: approvals.len() - 1,
            };
        }
        let questions = self
            .conversation_pending_interactions(conversation_id)
            .unwrap_or_default();
        AttentionReason::Question(match questions.first() {
            Some(first) => attention_line(&first.prompt),
            None => UNREADABLE_QUESTION.into(),
        })
    }

    fn failure_of(&self, conversation: &ProductConversation) -> AttentionReason {
        if conversation.interrupted_at.is_some() {
            return AttentionReason::Interrupted;
        }
        match self
            .last_run_digest(&conversation.id)
            .map(|it| it.end.clone())
        {
            Some(TurnEnd::LimitReached) => AttentionReason::LimitReached,
            Some(TurnEnd::Failed(error)) => {
                AttentionReason::Failed(error.map(|error| RunFailure {
                    message: attention_line(&error.message),
                    ..error
                }))
            }
            Some(TurnEnd::Other) | None => AttentionReason::Failed(None),
        }
    }

    /// `None` if the last run failed before anything of it was recorded.
    fn last_run_digest(&self, conversation_id: &ConversationId) -> Option<Arc<SessionDigest>> {
        let bindings = self
            .product_store()
            .list_bindings_for_conversation(conversation_id);
        let binding = bindings.ok()?.into_iter().next()?;
        let session = binding.agent_session;
        let digest = self
            .engine()
            .persistence()
            .digest(session.as_str())
            .ok()??;
        let started_at = self.run_states().new_turn_started_at(conversation_id);
        (digest.last_turn_at >= started_at).then_some(digest)
    }
}

/// The project of a run, or else that of the conversation it took place in.
fn project_of(store: &SqliteProductStore, run: &ProductWorkflowRun) -> Option<ProjectId> {
    run.project_id.clone().or_else(|| {
        let conversation = run.steps.last()?.conversation_id.as_ref()?;
        Some(store.get_conversation(conversation).ok()?.project_id)
    })
}

/// The words of an approval, a question or an error in the overview.
pub fn attention_line(text: &str) -> String {
    visible_excerpt(text, MAX_REASON_CHARS)
}
