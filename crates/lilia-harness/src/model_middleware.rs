//! Shared request pipeline in front of every provider adapter: denial reasons, intra-turn context
//! budget, tool media, cost limits and provider fallback.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::UNIX_EPOCH;

use lilia_plugin_browser::BrowserSessionManager;
use lilia_plugin_workspace::WorkspaceResolver;
use lilia_storage::SqliteProductStore;
use mutsuki_agent_adapter_api::{
    MAX_INLINE_MEDIA_BYTES, ModelAdapterFuture, ModelProtocolAdapter, ModelStreamFuture,
    ModelStreamSink,
};
use mutsuki_agent_contracts::{
    AgentContentPart, AgentMessage, AgentRole, AgentToolCall, AgentUsage, ModelGenerateRequest,
    ModelGenerateResult, ModelProtocolAdapterDescriptor, ModelStreamEvent, ProtocolError,
    ProtocolErrorClass, ProviderInstanceDescriptor,
};
use mutsuki_runtime_contracts::{
    ResourceAccess, ResourceId, ResourceLifetime, ResourceRef, ResourceSealState, ResourceSemantic,
};
use serde_json::{Value, json};

use crate::answered_by::{AnsweredBy, AnsweringModels};
use crate::compact::{
    ContextBudgetPlan, estimate_messages_tokens, estimate_prompt_overhead_tokens,
    micro_compact_request_messages,
};
use crate::engine::{
    ConversationLiveStreamHub, ConversationModelSettingsRegistry, StepContextAnchor,
    main_session_of, opencode_session_header_value, resolve_limits_and_protocol_from_maps,
};
use crate::mcp_directories::McpDirectories;
use crate::pricing::{
    estimate_usage_cost_usd_for_protocol, input_tokens_exclude_cache_for_protocol,
    model_accepts_images,
};
use crate::provided_memories::MemoriesInRequests;
use crate::provider_config::LiliaModelLimits;
use crate::waiting_approval::{APPROVAL_DENIED_CODE, Denial};

const MAX_FALLBACK_HOPS: usize = 3;
const MAX_REQUEST_MEDIA: usize = 4;
const MAX_PDF_TEXT_CHARS: usize = 60_000;
const PDF_TEXT_CACHE_ENTRIES: usize = 8;
const COST_LIMIT_ERROR_CODE: &str = "agent.budget.cost_limit_reached";
const COST_UNKNOWN_ERROR_CODE: &str = "agent.budget.cost_unknown";

/// Whether a limit of the user kept a request from being sent.
pub(crate) fn is_cost_refusal(error: &str) -> bool {
    [COST_LIMIT_ERROR_CODE, COST_UNKNOWN_ERROR_CODE]
        .iter()
        .any(|code| error.contains(code))
}

/// What such a refusal says to the user.
pub(crate) fn cost_refusal(error: &str) -> Option<&str> {
    let codes = [COST_LIMIT_ERROR_CODE, COST_UNKNOWN_ERROR_CODE].into_iter();
    let mut said = codes.filter_map(|code| error.split_once(code));
    let (_, said) = said.next()?;
    let said = said.trim_start_matches([':', ' ']);
    (!said.is_empty()).then_some(said)
}

/// By session, the refused calls of the run in progress.
pub(crate) type PendingDenials = Arc<Mutex<HashMap<String, HashMap<String, Denial>>>>;

/// A registered provider as the middleware dispatches to it.
#[derive(Clone)]
struct ProviderRoute {
    descriptor: ProviderInstanceDescriptor,
    adapter: Arc<dyn ModelProtocolAdapter>,
    model: String,
    inject_opencode_session: bool,
}

#[derive(Default)]
struct ProviderRoutes {
    routes: BTreeMap<String, ProviderRoute>,
    fallbacks: BTreeMap<String, String>,
}

/// Accumulated spend per conversation, including subagents and failed-over requests. A conversation
/// has no entry until the persisted total is loaded.
#[derive(Default)]
pub(crate) struct CostLedger {
    spent_usd: Mutex<HashMap<String, f64>>,
    run_limits: Mutex<HashMap<String, RunLimit>>,
    listener: Mutex<Option<SpendListener>>,
}

/// Gets the conversation and what it cost until now.
pub(crate) type SpendListener = Arc<dyn Fn(&str, f64) + Send + Sync>;

/// What a turn of a run may cost.
#[derive(Clone, Copy)]
pub(crate) struct RunCostLimit {
    pub(crate) left_usd: f64,
    /// What the user allowed for the whole run.
    pub(crate) of_run_usd: f64,
}

#[derive(Clone, Copy)]
struct RunLimit {
    of_run_usd: f64,
    /// `None` if it was not known what was spent before.
    ceiling_usd: Option<f64>,
}

/// Lifts the run limit it stands for when dropped.
pub(crate) struct RunLimitGuard {
    ledger: Arc<CostLedger>,
    conversation_id: String,
}

impl Drop for RunLimitGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.ledger.run_limits.lock() {
            guard.remove(&self.conversation_id);
        }
    }
}

impl CostLedger {
    /// Loads the persisted total unless it is known. It stays unknown if `total_usd` is `None`, so
    /// that the next run tries again.
    pub(crate) fn seed(&self, conversation_id: &str, total_usd: impl FnOnce() -> Option<f64>) {
        if self.spent(conversation_id).is_some() {
            return;
        }
        let Some(total) = total_usd() else {
            return;
        };
        if let Ok(mut guard) = self.spent_usd.lock() {
            guard.entry(conversation_id.to_owned()).or_insert(total);
        }
    }

    pub(crate) fn spent(&self, conversation_id: &str) -> Option<f64> {
        self.spent_usd.lock().ok()?.get(conversation_id).copied()
    }

    /// Caps what `conversation_id` may spend from now on, until the guard drops.
    pub(crate) fn limit_run(
        self: &Arc<Self>,
        conversation_id: &str,
        limit: RunCostLimit,
    ) -> RunLimitGuard {
        let spent = self.spent(conversation_id);
        let ceiling_usd = spent.map(|spent| spent + limit.left_usd);
        if let Ok(mut guard) = self.run_limits.lock() {
            guard.insert(
                conversation_id.to_owned(),
                RunLimit {
                    of_run_usd: limit.of_run_usd,
                    ceiling_usd,
                },
            );
        }
        RunLimitGuard {
            ledger: Arc::clone(self),
            conversation_id: conversation_id.to_owned(),
        }
    }

    fn run_limit(&self, conversation_id: &str) -> Option<RunLimit> {
        self.run_limits.lock().ok()?.get(conversation_id).copied()
    }

    fn add(&self, conversation_id: &str, usd: f64) {
        let mut total = None;
        if let Ok(mut guard) = self.spent_usd.lock()
            && let Some(spent) = guard.get_mut(conversation_id)
        {
            *spent += usd;
            total = Some(*spent);
        }
        let listener = self.listener.lock().ok().and_then(|guard| guard.clone());
        if let (Some(total), Some(listener)) = (total, listener) {
            listener(conversation_id, total);
        }
    }

    pub(crate) fn set_listener(&self, listener: SpendListener) {
        if let Ok(mut guard) = self.listener.lock() {
            *guard = Some(listener);
        }
    }
}

type PdfCacheKey = (PathBuf, u128, u64);

/// Resolves the images and PDFs that tool results refer to.
pub(crate) struct ToolMediaSources {
    browser: Arc<BrowserSessionManager>,
    workspace: Option<Arc<dyn WorkspaceResolver>>,
    pdf_texts: Mutex<VecDeque<(PdfCacheKey, Arc<str>)>>,
}

impl ToolMediaSources {
    pub(crate) fn new(
        browser: Arc<BrowserSessionManager>,
        workspace: Option<Arc<dyn WorkspaceResolver>>,
    ) -> Self {
        Self {
            browser,
            workspace,
            pdf_texts: Mutex::default(),
        }
    }

    /// Appends the most recent tool media as user content right after its tool-result block, since
    /// tool messages themselves are text-only on every supported protocol.
    fn attach(
        &self,
        session_id: Option<&str>,
        accepts_images: bool,
        messages: &mut Vec<AgentMessage>,
    ) {
        let mut insertions: Vec<(usize, Vec<AgentContentPart>)> = Vec::new();
        let mut remaining = MAX_REQUEST_MEDIA;
        let mut block_end = messages.len();
        for index in (0..messages.len()).rev() {
            if remaining == 0 {
                break;
            }
            if messages[index].role != AgentRole::Tool {
                block_end = index;
                continue;
            }
            let Some(parts) = self.media_parts(
                session_id,
                accepts_images,
                &messages[..index],
                &messages[index],
            ) else {
                continue;
            };
            remaining -= 1;
            match insertions.last_mut() {
                Some((at, existing)) if *at == block_end => {
                    existing.splice(0..0, parts);
                }
                _ => insertions.push((block_end, parts)),
            }
        }
        for (at, parts) in insertions {
            let mut message = AgentMessage::user("");
            message.parts = parts;
            messages.insert(at, message);
        }
    }

    fn media_parts(
        &self,
        session_id: Option<&str>,
        accepts_images: bool,
        earlier: &[AgentMessage],
        message: &AgentMessage,
    ) -> Option<Vec<AgentContentPart>> {
        let tool = message.name.as_deref()?;
        let from_browser = tool.starts_with("browser.");
        if !from_browser && tool != "workspace.read_file" {
            return None;
        }
        let output: Value = serde_json::from_str(&message.content).ok()?;
        if from_browser {
            if !accepts_images {
                return None;
            }
            let reference = output.pointer("/page/screenshot_artifact")?.as_str()?;
            // Later page states keep naming the last screenshot; only its first mention is new.
            let already_shown = earlier.iter().any(|message| {
                message.role == AgentRole::Tool && message.content.contains(reference)
            });
            if already_shown {
                return None;
            }
            let path = self
                .browser
                .artifacts()
                .resolve_screenshot_path(reference)
                .ok()?;
            return Some(vec![
                text_part("Browser screenshot:".into()),
                image_part(&path, "image/png")?,
            ]);
        }
        if output.get("is_binary").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let relative = output.get("path")?.as_str()?;
        let mime_type = output.get("mime_type")?.as_str()?;
        let path = self
            .workspace
            .as_ref()?
            .resolve_workspace(session_id)
            .ok()?
            .resolve_existing(relative)
            .ok()?;
        match output.get("file_kind")?.as_str()? {
            "image" if accepts_images => Some(vec![
                text_part(format!("Contents of `{relative}`:")),
                image_part(&path, mime_type)?,
            ]),
            "pdf" => {
                let text = self.pdf_text(&path)?;
                Some(vec![text_part(format!(
                    "Text extracted from `{relative}`:\n{text}"
                ))])
            }
            _ => None,
        }
    }

    fn pdf_text(&self, path: &Path) -> Option<Arc<str>> {
        let metadata = std::fs::metadata(path).ok()?;
        if metadata.len() > MAX_INLINE_MEDIA_BYTES as u64 {
            return None;
        }
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_nanos());
        let key = (path.to_owned(), modified, metadata.len());
        if let Ok(cache) = self.pdf_texts.lock()
            && let Some((_, text)) = cache.iter().find(|(cached, _)| *cached == key)
        {
            return Some(Arc::clone(text));
        }
        let (_, extracted) = lilia_plugin_web::extract_pdf_text(&std::fs::read(path).ok()?);
        let extracted = extracted.trim();
        let mut text: String = extracted.chars().take(MAX_PDF_TEXT_CHARS).collect();
        if text.is_empty() {
            text.push_str("[This PDF has no extractable text.]");
        } else if text.len() < extracted.len() {
            text.push_str("\n[Text truncated.]");
        }
        let text: Arc<str> = text.into();
        if let Ok(mut cache) = self.pdf_texts.lock() {
            if cache.len() >= PDF_TEXT_CACHE_ENTRIES {
                cache.pop_front();
            }
            cache.push_back((key, Arc::clone(&text)));
        }
        Some(text)
    }
}

fn text_part(text: String) -> AgentContentPart {
    AgentContentPart::Text { text }
}

fn image_part(path: &Path, mime_type: &str) -> Option<AgentContentPart> {
    let size = std::fs::metadata(path).ok()?.len();
    if size == 0 || size > MAX_INLINE_MEDIA_BYTES as u64 {
        return None;
    }
    let slot = path.to_string_lossy().into_owned();
    let kind = String::from("tool.image");
    Some(AgentContentPart::Image {
        resource: ResourceRef {
            ref_id: format!("tool-media:{slot}").into(),
            resource_id: ResourceId {
                kind_id: kind.clone(),
                slot_id: slot.clone(),
                generation: 1,
                version: 1,
            },
            semantic: ResourceSemantic::FrozenValue,
            provider_id: String::from("lilia.harness.tool-media"),
            resource_kind: kind,
            schema: mime_type.to_owned(),
            version: 1,
            generation: 1,
            access: ResourceAccess::MmapFile {
                path: slot,
                offset: 0,
                len: size,
                readonly: true,
            },
            size_hint: Some(size),
            content_hash: None,
            lifetime: ResourceLifetime::Persistent,
            lease: None,
            seal_state: ResourceSealState::Sealed,
        },
        mime_type: mime_type.to_owned(),
        width: None,
        height: None,
        size_bytes: Some(size),
        provenance: Some(String::from("tool")),
    })
}

#[derive(Clone)]
pub(crate) struct AdapterMiddlewareContext {
    pub(crate) pending_denials: PendingDenials,
    pub(crate) session_context_anchors: Arc<Mutex<HashMap<String, StepContextAnchor>>>,
    pub(crate) provider_protocols: Arc<Mutex<BTreeMap<String, String>>>,
    pub(crate) provider_context_windows: Arc<Mutex<BTreeMap<String, u64>>>,
    pub(crate) provider_model_limits:
        Arc<Mutex<BTreeMap<String, BTreeMap<String, LiliaModelLimits>>>>,
    pub(crate) conversation_overrides: Arc<ConversationModelSettingsRegistry>,
    pub(crate) product_store: Option<Arc<SqliteProductStore>>,
    pub(crate) subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    pub(crate) stream_hub: Arc<ConversationLiveStreamHub>,
    pub(crate) cost_ledger: Arc<CostLedger>,
    pub(crate) answering_models: Arc<AnsweringModels>,
    pub(crate) memories: Arc<MemoriesInRequests>,
    pub(crate) tool_media: Arc<ToolMediaSources>,
    /// The callback of the servers keeps the adapters alive, so this must not keep the servers.
    mcp: Weak<McpDirectories>,
    routes: Arc<RwLock<ProviderRoutes>>,
}

impl AdapterMiddlewareContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        pending_denials: PendingDenials,
        session_context_anchors: Arc<Mutex<HashMap<String, StepContextAnchor>>>,
        provider_protocols: Arc<Mutex<BTreeMap<String, String>>>,
        provider_context_windows: Arc<Mutex<BTreeMap<String, u64>>>,
        provider_model_limits: Arc<Mutex<BTreeMap<String, BTreeMap<String, LiliaModelLimits>>>>,
        conversation_overrides: Arc<ConversationModelSettingsRegistry>,
        product_store: Option<Arc<SqliteProductStore>>,
        subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
        stream_hub: Arc<ConversationLiveStreamHub>,
        tool_media: ToolMediaSources,
        mcp: Arc<McpDirectories>,
    ) -> Self {
        Self {
            pending_denials,
            session_context_anchors,
            provider_protocols,
            provider_context_windows,
            provider_model_limits,
            conversation_overrides,
            product_store,
            subagent_parent_sessions,
            stream_hub,
            cost_ledger: Arc::default(),
            answering_models: Arc::default(),
            memories: Arc::default(),
            tool_media: Arc::new(tool_media),
            mcp: Arc::downgrade(&mcp),
            routes: Arc::default(),
        }
    }

    /// Registers `adapter` as a fallback target and returns it wrapped in the request pipeline.
    pub(crate) fn wrap_provider(
        &self,
        descriptor: &ProviderInstanceDescriptor,
        model: &str,
        adapter: Arc<dyn ModelProtocolAdapter>,
        inject_opencode_session: bool,
    ) -> Arc<dyn ModelProtocolAdapter> {
        let route = ProviderRoute {
            descriptor: descriptor.clone(),
            adapter: Arc::clone(&adapter),
            model: model.to_owned(),
            inject_opencode_session,
        };
        if let Ok(mut guard) = self.routes.write() {
            guard.routes.insert(descriptor.provider_id.clone(), route);
        }
        Arc::new(MiddlewareAdapter {
            inner: adapter,
            context: self.clone(),
            inject_opencode_session,
        })
    }

    pub(crate) fn remove_provider(&self, provider_id: &str) {
        if let Ok(mut guard) = self.routes.write() {
            guard.routes.remove(provider_id);
            guard.fallbacks.remove(provider_id);
        }
    }

    pub(crate) fn set_fallback(&self, provider_id: &str, fallback: Option<&str>) {
        if let Ok(mut guard) = self.routes.write() {
            match fallback.map(str::trim).filter(|id| !id.is_empty()) {
                Some(id) => guard
                    .fallbacks
                    .insert(provider_id.to_owned(), id.to_owned()),
                None => guard.fallbacks.remove(provider_id),
            };
        }
    }

    fn fallback_route(&self, provider_id: &str, tried: &[String]) -> Option<ProviderRoute> {
        let guard = self.routes.read().ok()?;
        let next = guard.fallbacks.get(provider_id)?;
        if tried.iter().any(|id| id == next) {
            return None;
        }
        guard.routes.get(next).cloned()
    }

    fn protocol_of(&self, provider_id: &str) -> Option<String> {
        self.provider_protocols
            .lock()
            .ok()
            .and_then(|guard| guard.get(provider_id.trim()).cloned())
    }

    fn conversation_for_session(&self, session_id: Option<&str>) -> Option<String> {
        let store = self.product_store.as_deref()?;
        let session = main_session_of(self.subagent_parent_sessions.as_ref(), session_id?);
        // A subagent goes on when the session it was started in is compacted or replaced.
        store
            .find_conversation_by_session(&session)
            .ok()
            .flatten()
            .or_else(|| store.find_conversation_by_replaced_session(&session).ok()?)
            .map(|id| id.as_str().to_owned())
    }

    fn check_cost_limit(&self, conversation_id: Option<&str>) -> Result<(), ProtocolError> {
        let Some(conversation_id) = conversation_id else {
            return Ok(());
        };
        let run = self.cost_ledger.run_limit(conversation_id);
        let total = self.conversation_overrides.cost_limit_usd(conversation_id);
        if run.is_none() && total.is_none() {
            return Ok(());
        }
        let spent = self.cost_ledger.spent(conversation_id);
        let is_unknown = spent.is_none() || run.is_some_and(|run| run.ceiling_usd.is_none());
        let is_reached = |limit: &f64| spent.is_some_and(|spent| spent >= *limit);
        let (code, message) = if is_unknown {
            let message = "无法读取本会话已用的费用，为避免超出费用上限，没有继续运行。取消费用上限后可以继续。";
            (COST_UNKNOWN_ERROR_CODE, message.to_owned())
        } else if let Some(run) = run.filter(|run| run.ceiling_usd.as_ref().is_some_and(is_reached))
        {
            let limit = run.of_run_usd;
            (
                COST_LIMIT_ERROR_CODE,
                format!("已达到本次运行的费用上限 ${limit:.2}"),
            )
        } else if let Some(limit) = total.filter(is_reached) {
            (
                COST_LIMIT_ERROR_CODE,
                format!("已达到本会话的费用上限 ${limit:.2}"),
            )
        } else {
            return Ok(());
        };
        Err(ProtocolError {
            code: code.into(),
            class: ProtocolErrorClass::NonRetryable,
            message,
            retry_after_ms: None,
        })
    }

    fn apply_denials(&self, request: &mut ModelGenerateRequest) {
        if let Some(session_id) = request.request.session_id.as_deref()
            && let Ok(guard) = self.pending_denials.lock()
            && let Some(denials) = guard.get(session_id)
        {
            apply_denials(&mut request.request.messages, denials);
        }
    }

    fn apply_context_budget(&self, provider_id: &str, request: &mut ModelGenerateRequest) {
        let Some(session_id) = tracked_session(request) else {
            return;
        };
        let (limits, _) = resolve_limits_and_protocol_from_maps(
            &self.provider_protocols,
            &self.provider_context_windows,
            &self.provider_model_limits,
            Some(provider_id),
            Some(&request.request.model),
        );
        let plan = ContextBudgetPlan::for_limits(limits.context_window, limits.max_output_tokens);
        let tool_tokens = estimate_prompt_overhead_tokens(&[], &request.request.tools);
        let mut current =
            estimate_messages_tokens(&request.request.messages).saturating_add(tool_tokens);
        let anchor = self
            .session_context_anchors
            .lock()
            .ok()
            .and_then(|guard| guard.get(&session_id).copied());
        if let Some(anchor) = anchor
            && anchor.session_message_count.is_none()
            && anchor.model_message_count <= request.request.messages.len()
        {
            let delta =
                estimate_messages_tokens(&request.request.messages[anchor.model_message_count..]);
            current = current.max(anchor.input_tokens.saturating_add(delta));
        }
        if current > plan.intra_turn_guard_threshold {
            micro_compact_request_messages(
                &mut request.request.messages,
                current,
                plan.intra_turn_guard_threshold,
                2,
            );
        }
    }

    /// Dispatches one attempt; the returned flag tells whether output already reached the sink.
    async fn attempt(
        &self,
        route: &ProviderRoute,
        mut request: ModelGenerateRequest,
        conversation_id: Option<&str>,
        sink: Option<ModelStreamSink>,
    ) -> (Result<ModelGenerateResult, ProtocolError>, bool) {
        let mut provider = route.descriptor.clone();
        let provider_id = provider.provider_id.clone();
        let protocol = self.protocol_of(&provider_id);
        self.apply_denials(&mut request);
        if let Some(session_id) = tracked_session(&request) {
            let messages = &mut request.request.messages;
            self.memories.settle(&session_id, messages);
        }
        self.apply_context_budget(&provider_id, &mut request);
        let tracked = tracked_session(&request);
        let message_count = request.request.messages.len();
        let model = request.request.model.clone();
        // Only a session has a log that can tell it.
        let logged_turn = request
            .request
            .session_id
            .clone()
            .zip(request.request.turn_id.clone());
        self.tool_media.attach(
            request.request.session_id.as_deref(),
            model_accepts_images(&model),
            &mut request.request.messages,
        );
        if protocol.as_deref() == Some("openai.responses")
            && let Some(Value::String(effort)) = &request.reasoning
        {
            request.reasoning = Some(json!({ "effort": effort }));
        }
        if route.inject_opencode_session
            && !provider
                .headers
                .keys()
                .any(|key| key.eq_ignore_ascii_case("x-opencode-session"))
        {
            let value =
                opencode_session_header_value(request.request.session_id.as_deref(), &provider_id);
            provider.headers.insert("x-opencode-session".into(), value);
        }

        let emitted = Arc::new(AtomicBool::new(false));
        let result = match sink {
            None => route.adapter.generate(provider, request).await,
            Some(sink) => {
                let flag = Arc::clone(&emitted);
                let tracking: ModelStreamSink = Arc::new(move |event| {
                    flag.store(true, Ordering::Relaxed);
                    sink(event);
                });
                route
                    .adapter
                    .stream_with_sink(provider, request, tracking)
                    .await
            }
        };
        if let Ok(out) = &result {
            if let Some(session_id) = tracked {
                self.record_anchor(
                    &session_id,
                    protocol.as_deref(),
                    &model,
                    message_count,
                    &out.usage,
                );
            }
            if let Some((session_id, turn_id)) = logged_turn {
                let by = AnsweredBy {
                    model: model.clone(),
                    provider: Some(provider_id),
                    protocol: protocol.clone(),
                };
                self.answering_models
                    .add(&session_id, &turn_id, by, &out.usage);
            }
            if let Some(conversation_id) = conversation_id {
                let cost = estimate_usage_cost_usd_for_protocol(
                    protocol.as_deref(),
                    Some(&model),
                    &out.usage,
                );
                self.cost_ledger.add(conversation_id, cost);
            }
        }
        (result, emitted.load(Ordering::Relaxed))
    }

    fn record_anchor(
        &self,
        session_id: &str,
        protocol: Option<&str>,
        model: &str,
        message_count: usize,
        usage: &AgentUsage,
    ) {
        let input_tokens = if input_tokens_exclude_cache_for_protocol(protocol, Some(model), usage)
        {
            usage
                .input_tokens
                .saturating_add(usage.cache_read_tokens)
                .saturating_add(usage.cache_creation_tokens)
        } else {
            usage.input_tokens
        };
        if input_tokens == 0 {
            return;
        }
        if let Ok(mut guard) = self.session_context_anchors.lock() {
            guard.insert(
                session_id.to_owned(),
                StepContextAnchor {
                    input_tokens,
                    model_message_count: message_count,
                    session_message_count: None,
                },
            );
        }
    }

    async fn run(
        self,
        mut route: ProviderRoute,
        mut request: ModelGenerateRequest,
        sink: Option<ModelStreamSink>,
    ) -> Result<ModelGenerateResult, ProtocolError> {
        let conversation_id = self.conversation_for_session(request.request.session_id.as_deref());
        if let Some(mcp) = self.mcp.upgrade() {
            mcp.scope_tools(request.request.session_id.as_deref(), &mut request.tools);
        }
        let mut tried = Vec::new();
        loop {
            self.check_cost_limit(conversation_id.as_deref())?;
            let (result, emitted) = self
                .attempt(
                    &route,
                    request.clone(),
                    conversation_id.as_deref(),
                    sink.clone(),
                )
                .await;
            let error = match result {
                Ok(mut out) => {
                    make_call_ids_unique(&request.request.messages, &mut out.tool_calls);
                    return Ok(out);
                }
                Err(error) => error,
            };
            if emitted || !allows_fallback(&error) || tried.len() >= MAX_FALLBACK_HOPS {
                return Err(error);
            }
            tried.push(route.descriptor.provider_id.clone());
            let Some(next) = self.fallback_route(&route.descriptor.provider_id, &tried) else {
                return Err(error);
            };
            request.request.model.clone_from(&next.model);
            request.request.provider_hint = Some(next.descriptor.provider_id.clone());
            let (limits, _) = resolve_limits_and_protocol_from_maps(
                &self.provider_protocols,
                &self.provider_context_windows,
                &self.provider_model_limits,
                Some(&next.descriptor.provider_id),
                Some(&next.model),
            );
            request.request.max_output_tokens = request
                .request
                .max_output_tokens
                .map(|requested| requested.min(limits.max_output_tokens));
            if let Some(conversation_id) = conversation_id.as_deref() {
                self.stream_hub.push_status_note(
                    conversation_id,
                    format!("当前模型暂不可用，已改用 {}", next.model),
                );
            }
            route = next;
        }
    }
}

/// Adds the reason of each refused call, by its call id, to its result. Older results may carry the
/// same id, so only the last result of an id can belong to the call that was just refused.
pub(crate) fn apply_denials(messages: &mut [AgentMessage], denials: &HashMap<String, Denial>) {
    let mut left: HashMap<&str, &Denial> = denials
        .iter()
        .map(|(call_id, denial)| (call_id.as_str(), denial))
        .collect();
    for message in messages.iter_mut().rev() {
        if left.is_empty() {
            break;
        }
        let Some(denial) = tool_result_call_id(message).and_then(|id| left.remove(id)) else {
            continue;
        };
        let error = denial.error(message.name.as_deref().unwrap_or("tool"));
        let Some(metadata) = message.metadata.as_mut().filter(|metadata| {
            metadata.pointer("/error/code").and_then(Value::as_str) == Some(APPROVAL_DENIED_CODE)
        }) else {
            continue;
        };
        if let Ok(content) = serde_json::to_string(&error) {
            message.content = content;
        }
        metadata["error"] = json!(error);
    }
}

fn tool_result_call_id(message: &AgentMessage) -> Option<&str> {
    if message.role != AgentRole::Tool {
        return None;
    }
    let metadata = message.metadata.as_ref()?;
    metadata
        .get("call_id")
        .or_else(|| metadata.get("tool_call_id"))?
        .as_str()
}

/// Some providers count their call ids from zero in every answer. Approvals, results and denials
/// are matched by call id, so an id that `history` already used gets a suffix; an id that is new
/// stays as the provider sent it, because the provider may expect it back.
fn make_call_ids_unique(history: &[AgentMessage], calls: &mut [AgentToolCall]) {
    if calls.is_empty() {
        return;
    }
    let mut used: HashSet<String> = history
        .iter()
        .flat_map(|message| {
            let calls = message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("tool_calls"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            calls
                .iter()
                .filter_map(|call| call.get("call_id")?.as_str())
                .chain(tool_result_call_id(message))
        })
        .map(str::to_owned)
        .collect();
    for call in calls {
        if used.contains(&call.call_id) {
            // Leaves room for the suffix within the 40 characters that some providers accept.
            let base: String = call.call_id.chars().take(32).collect();
            let mut number = 2;
            while used.contains(&format!("{base}-{number}")) {
                number += 1;
            }
            call.call_id = format!("{base}-{number}");
        }
        used.insert(call.call_id.clone());
    }
}

/// Session whose context usage should be tracked; compaction requests are excluded.
fn tracked_session(request: &ModelGenerateRequest) -> Option<String> {
    let is_compaction = request
        .request
        .metadata
        .as_ref()
        .is_some_and(|meta| meta.get("context_compaction").is_some());
    request
        .request
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && !is_compaction)
        .map(str::to_owned)
}

/// Provider-side failures are worth another provider; a request the provider rejects as malformed
/// or cancelled is not.
fn allows_fallback(error: &ProtocolError) -> bool {
    match error.class {
        ProtocolErrorClass::Retryable
        | ProtocolErrorClass::Authentication
        | ProtocolErrorClass::RateLimited
        | ProtocolErrorClass::Timeout
        | ProtocolErrorClass::Protocol => true,
        ProtocolErrorClass::NonRetryable => ["HTTP 402", "HTTP 404"]
            .iter()
            .any(|status| error.message.contains(status)),
        ProtocolErrorClass::Cancelled => false,
    }
}

struct MiddlewareAdapter {
    inner: Arc<dyn ModelProtocolAdapter>,
    context: AdapterMiddlewareContext,
    inject_opencode_session: bool,
}

impl MiddlewareAdapter {
    fn run(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        sink: Option<ModelStreamSink>,
    ) -> ModelAdapterFuture {
        let route = ProviderRoute {
            descriptor: provider,
            adapter: Arc::clone(&self.inner),
            model: request.request.model.clone(),
            inject_opencode_session: self.inject_opencode_session,
        };
        Box::pin(self.context.clone().run(route, request, sink))
    }
}

impl ModelProtocolAdapter for MiddlewareAdapter {
    fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
        self.inner.descriptor()
    }

    fn generate(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelAdapterFuture {
        self.run(provider, request, None)
    }

    fn stream(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelStreamFuture {
        let events = Arc::new(Mutex::new(Vec::<ModelStreamEvent>::new()));
        let collector = Arc::clone(&events);
        let sink: ModelStreamSink = Arc::new(move |event| {
            if let Ok(mut guard) = collector.lock() {
                guard.push(event);
            }
        });
        let run = self.run(provider, request, Some(sink));
        Box::pin(async move {
            run.await?;
            Ok(events.lock().map(|guard| guard.clone()).unwrap_or_default())
        })
    }

    fn stream_with_sink(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        sink: ModelStreamSink,
    ) -> ModelAdapterFuture {
        self.run(provider, request, Some(sink))
    }
}
