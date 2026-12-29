use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use lilia_plugin_extensions::{
    ExtensionsError, HOOK_PROMPT_SYSTEM_PROMPT, HookConfigStore, HookEngine, HookEvent,
    HookHandler, HookPromptEvaluator, HookPromptVerdict, SkillDiscoveryReport, SkillRegistry,
    SkillRoots,
};
use lilia_storage::ProjectConsent;
use mutsuki_agent_bundle::ModelGateway;
use mutsuki_agent_contracts::{AgentMessage, AgentModelGenerateRequest};

use crate::change_recorder::ChangeRecorder;
use crate::project_commands::SessionProjects;

const PROMPT_HOOK_MAX_OUTPUT_TOKENS: u64 = 2_048;

/// Where hooks and skills are read from, and how prompt hooks reach a model.
#[derive(Clone)]
pub(crate) struct ExtensionSources {
    pub(crate) lilia_home: PathBuf,
    pub(crate) user_home: Option<PathBuf>,
    pub(crate) prompt_evaluator: Option<HookPromptEvaluator>,
    pub(crate) projects: Arc<SessionProjects>,
    pub(crate) recorder: Arc<ChangeRecorder>,
    pub(crate) hook_effects: Arc<HookEffects>,
}

/// The sessions in which hooks did something nobody can tell the effect of.
#[derive(Default)]
pub(crate) struct HookEffects(Mutex<HashSet<String>>);

impl HookEffects {
    fn note(&self, session_id: &str) {
        let mut sessions = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.insert(session_id.to_owned());
    }

    /// Whether there was one since the last call.
    pub(crate) fn take(&self, session_id: &str) -> bool {
        let mut sessions = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.remove(session_id)
    }
}

impl ExtensionSources {
    pub(crate) fn skill_roots<'a>(&'a self, workspace: Option<&'a Path>) -> SkillRoots<'a> {
        SkillRoots {
            user_home: self.user_home.as_deref(),
            lilia_home: Some(&self.lilia_home),
            workspace_root: workspace,
        }
    }

    pub(crate) fn discover_skills(
        &self,
        workspace: Option<&Path>,
    ) -> Result<SkillDiscoveryReport, ExtensionsError> {
        SkillRegistry::discover_in(&self.skill_roots(workspace))
    }

    /// The hooks of `workspace` that a session runs.
    pub(crate) fn hook_engine(
        &self,
        workspace: Option<PathBuf>,
        session_id: Option<&str>,
    ) -> Result<HookEngine, ExtensionsError> {
        let consent = self
            .projects
            .of_session(session_id)
            .map(|project| ProjectConsent::new(&self.lilia_home, project));
        let engine = HookEngine::from_store(
            &HookConfigStore::new(&self.lilia_home, workspace),
            consent.as_ref(),
        )?;
        let recorder = Arc::clone(&self.recorder);
        let effects = Arc::clone(&self.hook_effects);
        let session = session_id.map(str::to_owned);
        let engine = engine.with_observer(Arc::new(move |rule, event, run| {
            // These two are told of each attempt that ends.
            let tells_of_end = matches!(event.event, HookEvent::Notification | HookEvent::TurnEnd);
            let only_judges = matches!(rule.handler, HookHandler::Prompt { .. });
            if let Some(session) = session.as_deref().filter(|_| !tells_of_end && !only_judges) {
                effects.note(session);
            }
            match rule.handler {
                HookHandler::Command => recorder.run_hook(event, run),
                _ => run(),
            }
        }));
        Ok(match &self.prompt_evaluator {
            Some(evaluator) => engine.with_prompt_evaluator(Arc::clone(evaluator)),
            None => engine,
        })
    }
}

/// Asks the active provider's model to judge a prompt hook.
pub(crate) fn model_prompt_evaluator(
    gateway: ModelGateway,
    provider_models: Arc<Mutex<BTreeMap<String, String>>>,
) -> HookPromptEvaluator {
    Arc::new(move |request| {
        let provider_id = gateway.default_provider();
        let model = request
            .model
            .clone()
            .or_else(|| {
                provider_models
                    .lock()
                    .ok()
                    .and_then(|models| models.get(&provider_id).cloned())
            })
            .filter(|model| !model.trim().is_empty())
            .ok_or_else(|| "no model is configured for prompt hooks".to_owned())?;
        let mut generate = AgentModelGenerateRequest::new(
            model,
            vec![
                AgentMessage::system(HOOK_PROMPT_SYSTEM_PROMPT),
                AgentMessage::user(request.prompt.clone()),
            ],
        );
        generate.provider_hint = Some(provider_id);
        generate.max_output_tokens = Some(PROMPT_HOOK_MAX_OUTPUT_TOKENS);
        let response = gateway.generate(generate).map_err(|err| err.to_string())?;
        HookPromptVerdict::parse(&response.message.content)
    })
}
