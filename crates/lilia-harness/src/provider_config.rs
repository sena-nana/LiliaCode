use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use lilia_platform::credential::{
    DEFAULT_CREDENTIAL_SERVICE, delete_secret, has_secret, has_secret_in, read_secret,
    read_secret_in, store_secret,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{CredentialRef, ProtocolError, ProtocolErrorClass};
use serde::{Deserialize, Serialize};

use crate::HarnessError;
use crate::engine::LiliaProviderConfig;
use crate::gemini::GEMINI_PROTOCOL;

pub const PROVIDERS_FILE_NAME: &str = "providers.json";
pub const CREDENTIAL_SERVICE: &str = DEFAULT_CREDENTIAL_SERVICE;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedEnvProvider {
    pub env_var: String,
    pub provider_id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub default_model: String,
    pub masked_preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub status_code: Option<u16>,
    pub message: String,
}

/// Non-secret provider metadata persisted in `$LILIA_HOME/providers.json`.
///
/// Secrets are never stored in this struct or on disk in JSON; only a keychain
/// reference key (`credential_key`) is kept here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaProviderProfile {
    pub id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub model: String,
    pub credential_key: String,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_override: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_limits: BTreeMap<String, LiliaModelLimits>,
    /// Provider that takes over when this one is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider_id: Option<String>,
}

/// Per-model token limits; unset values fall back to the built-in model table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaModelLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

/// Model entry discovered from a provider's `/models` endpoint along with optional limits metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredProviderModel {
    pub id: String,
    #[serde(default)]
    pub limits: LiliaModelLimits,
}

impl LiliaModelLimits {
    fn normalized(self) -> Option<Self> {
        let limits = Self {
            context_window: self.context_window.filter(|&n| n > 0),
            max_output_tokens: self.max_output_tokens.filter(|&n| n > 0),
        };
        (limits != Self::default()).then_some(limits)
    }
}

/// Wire protocol selected by a profile's `protocol_family`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderProtocol {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

impl ProviderProtocol {
    fn of(protocol_family: &str) -> Self {
        let family = protocol_family.trim().to_ascii_lowercase();
        if family.starts_with("anthropic") {
            Self::Anthropic
        } else if family.starts_with("google") || family.starts_with("gemini") {
            Self::Gemini
        } else if family.starts_with("openai.responses") {
            Self::OpenAiResponses
        } else {
            Self::OpenAiChat
        }
    }

    /// Whether loopback endpoints may be used without a key.
    fn allows_keyless_local(self) -> bool {
        matches!(self, Self::OpenAiChat | Self::OpenAiResponses)
    }

    fn models_url(self, endpoint: &str) -> String {
        match self {
            Self::Anthropic if !endpoint.ends_with("/v1") => format!("{endpoint}/v1/models"),
            Self::Gemini => format!("{endpoint}/models?pageSize=200"),
            _ => format!("{endpoint}/models"),
        }
    }

    fn authorize(
        self,
        request: reqwest::blocking::RequestBuilder,
        secret: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        let Some(key) = secret else {
            return request;
        };
        match self {
            Self::Anthropic => request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            Self::Gemini => request.header("x-goog-api-key", key),
            Self::OpenAiChat | Self::OpenAiResponses => request.bearer_auth(key),
        }
    }
}

/// Built-in provider preset metadata for quick setup in UI or CLI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaProviderPreset {
    pub id: String,
    pub profile_id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub default_model: String,
    pub models: Vec<String>,
    pub env_var: Option<String>,
    pub base_url_env_var: Option<String>,
}

impl LiliaProviderProfile {
    fn normalized(self) -> Result<Self, HarnessError> {
        let id = self.id.trim().to_owned();
        if id.is_empty() {
            return Err(HarnessError::Agent(
                "provider profile `id` must not be empty".into(),
            ));
        }
        let protocol_family = self.protocol_family.trim().to_owned();
        if protocol_family.is_empty() {
            return Err(HarnessError::Agent(
                "provider profile `protocol_family` must not be empty".into(),
            ));
        }
        let endpoint = self.endpoint.trim().to_owned();
        if endpoint.is_empty() {
            return Err(HarnessError::Agent(
                "provider profile `endpoint` must not be empty".into(),
            ));
        }
        let model = self.model.trim().to_owned();
        if model.is_empty() {
            return Err(HarnessError::Agent(
                "provider profile `model` must not be empty".into(),
            ));
        }
        let label_trimmed = self.label.trim();
        let label = if label_trimmed.is_empty() {
            id.clone()
        } else {
            label_trimmed.to_owned()
        };
        let credential_key = self.credential_key.trim().to_owned();
        validate_credential_key(&credential_key)?;

        let mut seen_models = BTreeSet::new();
        let mut models = Vec::new();
        for item in self.models {
            let trimmed = item.trim();
            if !trimmed.is_empty() && seen_models.insert(trimmed.to_owned()) {
                models.push(trimmed.to_owned());
            }
        }
        if !models.is_empty() && !seen_models.contains(&model) {
            models.insert(0, model.clone());
        }

        let proxy_url = match self.proxy_url.map(|s| s.trim().to_owned()) {
            Some(url) if !url.is_empty() => {
                validate_proxy_url(&url)?;
                Some(url)
            }
            _ => None,
        };

        let mut custom_headers = BTreeMap::new();
        for (k, v) in self.custom_headers {
            let key = k.trim();
            let val = v.trim();
            if key.is_empty() || val.is_empty() {
                continue;
            }
            if key.contains('\r')
                || key.contains('\n')
                || key.contains('\0')
                || val.contains('\r')
                || val.contains('\n')
                || val.contains('\0')
            {
                return Err(HarnessError::Agent(format!(
                    "custom header `{key}` contains invalid control characters"
                )));
            }
            HeaderName::from_bytes(key.as_bytes()).map_err(|err| {
                HarnessError::Agent(format!("invalid custom header name `{key}`: {err}"))
            })?;
            HeaderValue::from_str(val).map_err(|err| {
                HarnessError::Agent(format!("invalid custom header value for `{key}`: {err}"))
            })?;
            custom_headers.insert(key.to_owned(), val.to_owned());
        }

        let context_window_override = self.context_window_override.filter(|&n| n > 0);
        let fallback_provider_id = self
            .fallback_provider_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty() && *value != id);

        let model_limits = self
            .model_limits
            .into_iter()
            .filter_map(|(name, limits)| {
                let name = name.trim().to_owned();
                let known = name == model || models.contains(&name);
                if !known {
                    return None;
                }
                limits.normalized().map(|limits| (name, limits))
            })
            .collect();

        Ok(Self {
            id,
            label,
            protocol_family,
            endpoint,
            model,
            credential_key,
            is_default: self.is_default,
            models,
            proxy_url,
            custom_headers,
            fallback_provider_id,
            context_window_override,
            model_limits,
        })
    }
}

pub(crate) fn validate_proxy_url(raw: &str) -> Result<(), HarnessError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("socks5://")
        || lower.starts_with("socks5h://"))
    {
        return Err(HarnessError::Agent(format!(
            "proxy_url `{trimmed}` must start with http://, https://, socks5://, or socks5h://"
        )));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|err| HarnessError::Agent(format!("invalid proxy_url `{trimmed}`: {err}")))?;
    if parsed.host_str().is_none() {
        return Err(HarnessError::Agent(format!(
            "proxy_url `{trimmed}` is missing a host"
        )));
    }
    reqwest::Proxy::all(trimmed)
        .map_err(|err| HarnessError::Agent(format!("invalid proxy_url `{trimmed}`: {err}")))?;
    Ok(())
}

fn validate_credential_key(key: &str) -> Result<(), HarnessError> {
    if key.is_empty() {
        return Ok(());
    }
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("bearer ")
        || key.chars().any(char::is_whitespace)
    {
        return Err(HarnessError::Agent(
            "credential_key must be a keychain reference name, never a raw API secret".into(),
        ));
    }
    Ok(())
}

pub fn providers_file_path(paths: &LiliaDataPaths) -> PathBuf {
    paths.home().join(PROVIDERS_FILE_NAME)
}

/// Loads persisted non-secret provider profiles from `$LILIA_HOME/providers.json`.
pub fn load_provider_profiles(
    paths: &LiliaDataPaths,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    let path = providers_file_path(paths);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let profiles: Vec<LiliaProviderProfile> = serde_json::from_str(&raw)?;
    Ok(profiles)
}

fn write_provider_profiles(
    paths: &LiliaDataPaths,
    profiles: &[LiliaProviderProfile],
) -> Result<(), HarnessError> {
    std::fs::create_dir_all(paths.home())?;
    let path = providers_file_path(paths);
    let tmp_path = paths.home().join(format!(".{PROVIDERS_FILE_NAME}.tmp"));
    let encoded = serde_json::to_string_pretty(profiles)?;
    std::fs::write(&tmp_path, encoded)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(())
}

pub fn default_credential_key_for_provider(provider_id: &str) -> String {
    let sanitized: String = provider_id
        .trim()
        .chars()
        .map(|ch| if ch.is_whitespace() { '-' } else { ch })
        .collect();
    if sanitized.is_empty() {
        String::from("provider.default")
    } else {
        format!("provider.{sanitized}")
    }
}

pub fn is_local_keyless_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|p| p.eq_ignore_ascii_case("http://"))
                .and(Some(&trimmed[7..]))
        })
        .or_else(|| {
            trimmed
                .get(..8)
                .filter(|p| p.eq_ignore_ascii_case("https://"))
                .and(Some(&trimmed[8..]))
        })
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, right)| right);
    let host = if let Some(inner) = host_port.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

pub fn store_provider_secret(credential_key: &str, secret: &str) -> Result<(), HarnessError> {
    let trimmed_key = credential_key.trim();
    if trimmed_key.is_empty() {
        return Err(HarnessError::Agent(
            "credential_key must not be empty when storing a secret".into(),
        ));
    }
    validate_credential_key(trimmed_key)?;
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        return Err(HarnessError::Agent("API secret must not be empty".into()));
    }
    store_secret(trimmed_key, trimmed_secret).map_err(|err| HarnessError::Agent(err.to_string()))
}

pub fn store_provider_secret_with_rotation(
    provider_id: &str,
    credential_key: &str,
    secret: &str,
) -> Result<String, HarnessError> {
    let primary_key = if credential_key.trim().is_empty() {
        default_credential_key_for_provider(provider_id)
    } else {
        credential_key.trim().to_owned()
    };
    validate_credential_key(&primary_key)?;
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        return Err(HarnessError::Agent("API secret must not be empty".into()));
    }
    match store_secret(&primary_key, trimmed_secret) {
        Ok(()) => Ok(primary_key),
        Err(err) if err.code == "credential_owner_mismatch" => {
            let base = default_credential_key_for_provider(provider_id);
            let uuid_hex = uuid::Uuid::new_v4().simple().to_string();
            let rotated_key = format!("{base}.{}", &uuid_hex[..8]);
            store_secret(&rotated_key, trimmed_secret)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
            Ok(rotated_key)
        }
        Err(err) => Err(HarnessError::Agent(err.to_string())),
    }
}

pub fn delete_provider_secret(credential_key: &str) -> Result<(), HarnessError> {
    let trimmed_key = credential_key.trim();
    if trimmed_key.is_empty() {
        return Ok(());
    }
    validate_credential_key(trimmed_key)?;
    delete_secret(trimmed_key).map_err(|err| HarnessError::Agent(err.to_string()))
}

pub fn has_provider_credential(credential_key: &str) -> bool {
    has_secret(credential_key)
}

/// Validates and atomically persists a non-secret [`LiliaProviderProfile`] in `$LILIA_HOME/providers.json`.
pub fn save_provider_profile(
    paths: &LiliaDataPaths,
    profile: LiliaProviderProfile,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    let profile = profile.normalized()?;
    let mut profiles = load_provider_profiles(paths)?;
    if profile.is_default {
        for existing in &mut profiles {
            existing.is_default = false;
        }
    }
    if let Some(slot) = profiles.iter_mut().find(|item| item.id == profile.id) {
        *slot = profile;
    } else {
        profiles.push(profile);
    }
    if !profiles.is_empty() && !profiles.iter().any(|item| item.is_default) {
        profiles[0].is_default = true;
    }

    write_provider_profiles(paths, &profiles)?;
    Ok(profiles)
}

pub fn delete_provider_profile(
    paths: &LiliaDataPaths,
    provider_id: &str,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    let target = provider_id.trim();
    let mut profiles = load_provider_profiles(paths)?;
    let before = profiles.len();
    profiles.retain(|item| item.id != target);
    if profiles.len() == before {
        return Err(HarnessError::Agent(format!(
            "provider profile `{target}` was not found"
        )));
    }
    if !profiles.is_empty() && !profiles.iter().any(|item| item.is_default) {
        profiles[0].is_default = true;
    }
    write_provider_profiles(paths, &profiles)?;
    Ok(profiles)
}

pub fn set_default_provider_profile(
    paths: &LiliaDataPaths,
    provider_id: &str,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    set_default_provider_profile_and_model(paths, provider_id, None)
}

pub fn set_default_provider_profile_and_model(
    paths: &LiliaDataPaths,
    provider_id: &str,
    model: Option<&str>,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    let target = provider_id.trim();
    let cleaned_model = model.map(str::trim).filter(|m| !m.is_empty());
    let mut profiles = load_provider_profiles(paths)?;
    let mut found = false;
    for profile in &mut profiles {
        if profile.id == target {
            profile.is_default = true;
            if let Some(next_model) = cleaned_model {
                profile.model = next_model.to_owned();
                if !profile.models.is_empty()
                    && !profile.models.iter().any(|item| item == next_model)
                {
                    profile.models.insert(0, next_model.to_owned());
                }
            }
            found = true;
        } else {
            profile.is_default = false;
        }
    }
    if !found {
        return Err(HarnessError::Agent(format!(
            "provider profile `{target}` was not found"
        )));
    }
    write_provider_profiles(paths, &profiles)?;
    Ok(profiles)
}

/// Renames an existing provider profile `old_id` to `new_profile` atomically, preserving
/// `is_default` status and migrating any stored keychain credential when `credential_key` changes.
pub fn rename_provider_profile(
    paths: &LiliaDataPaths,
    old_id: &str,
    new_profile: LiliaProviderProfile,
) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
    let old_target = old_id.trim();
    if old_target.is_empty() {
        return Err(HarnessError::Agent(
            "existing provider profile `old_id` must not be empty".into(),
        ));
    }
    let mut updated = new_profile.normalized()?;
    let mut profiles = load_provider_profiles(paths)?;
    let Some(old_idx) = profiles.iter().position(|item| item.id == old_target) else {
        return Err(HarnessError::Agent(format!(
            "provider profile `{old_target}` was not found"
        )));
    };
    if updated.id != old_target && profiles.iter().any(|item| item.id == updated.id) {
        return Err(HarnessError::Agent(format!(
            "provider profile `{}` already exists",
            updated.id
        )));
    }

    let old_profile = profiles[old_idx].clone();
    if old_profile.is_default && !updated.is_default {
        updated.is_default = true;
    }
    if updated.is_default {
        for existing in &mut profiles {
            existing.is_default = false;
        }
    }

    if old_profile.credential_key != updated.credential_key
        && !old_profile.credential_key.is_empty()
        && !updated.credential_key.is_empty()
        && !has_provider_credential(&updated.credential_key)
        && let Ok(Some(secret)) = resolve_provider_credential(&old_profile.credential_key)
    {
        let _ = store_provider_secret(&updated.credential_key, &secret);
    }

    profiles[old_idx] = updated.clone();
    if !profiles.is_empty() && !profiles.iter().any(|item| item.is_default) {
        profiles[0].is_default = true;
    }
    write_provider_profiles(paths, &profiles)?;

    if old_profile.credential_key != updated.credential_key
        && !old_profile.credential_key.is_empty()
        && !profiles
            .iter()
            .any(|item| item.credential_key == old_profile.credential_key)
    {
        let _ = delete_provider_secret(&old_profile.credential_key);
    }
    Ok(profiles)
}

/// Resolves a secret from the OS keychain via [`lilia_platform::credential`].
///
/// Returns `Ok(None)` when `credential_key` is empty or no entry is stored.
pub fn resolve_provider_credential(credential_key: &str) -> Result<Option<String>, HarnessError> {
    read_secret(credential_key).map_err(|err| HarnessError::Agent(err.to_string()))
}

/// OS keychain-backed [`CredentialBroker`] using `lilia_platform::credential`.
#[derive(Clone, Debug)]
pub struct KeychainCredentialBroker {
    service: String,
}

impl Default for KeychainCredentialBroker {
    fn default() -> Self {
        Self {
            service: CREDENTIAL_SERVICE.to_owned(),
        }
    }
}

impl KeychainCredentialBroker {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

impl CredentialBroker for KeychainCredentialBroker {
    fn resolve(&self, credential: CredentialRef) -> CredentialFuture {
        let service = self.service.clone();
        Box::pin(async move {
            let secret = read_secret_in(&service, &credential.credential_id)
                .map_err(|err| {
                    let code = if err.code == "credential_invalid_utf8" {
                        "agent.credential.invalid"
                    } else {
                        "agent.credential.unavailable"
                    };
                    let class = if err.retryable {
                        ProtocolErrorClass::Retryable
                    } else {
                        ProtocolErrorClass::NonRetryable
                    };
                    ProtocolError {
                        code: code.into(),
                        class,
                        message: err.to_string(),
                        retry_after_ms: None,
                    }
                })?
                .ok_or_else(|| ProtocolError {
                    code: "agent.credential.unavailable".into(),
                    class: ProtocolErrorClass::NonRetryable,
                    message: format!(
                        "no credential stored for key `{}`",
                        credential.credential_id
                    ),
                    retry_after_ms: None,
                })?;
            CredentialValue::new(secret)
        })
    }
}

fn mask_secret_preview(secret: &str) -> String {
    let trimmed = secret.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return String::from("****");
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

struct EnvProviderSpec {
    env_var: &'static str,
    base_url_env_var: &'static str,
    provider_id: &'static str,
    label: &'static str,
    protocol_family: &'static str,
    endpoint: &'static str,
    default_model: &'static str,
    models: &'static [&'static str],
}

const ENV_PROVIDER_SPECS: [EnvProviderSpec; 6] = [
    EnvProviderSpec {
        env_var: "DEEPSEEK_API_KEY",
        base_url_env_var: "DEEPSEEK_BASE_URL",
        provider_id: "deepseek-env",
        label: "DeepSeek",
        protocol_family: "openai.chat-completions",
        endpoint: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        models: &["deepseek-chat", "deepseek-reasoner"],
    },
    EnvProviderSpec {
        env_var: "OPENAI_API_KEY",
        base_url_env_var: "OPENAI_BASE_URL",
        provider_id: "openai-env",
        label: "OpenAI",
        protocol_family: "openai.chat-completions",
        endpoint: "https://api.openai.com/v1",
        default_model: "gpt-4o-mini",
        models: &["gpt-4o-mini", "gpt-4o", "gpt-4.1", "o4-mini"],
    },
    EnvProviderSpec {
        env_var: "ANTHROPIC_API_KEY",
        base_url_env_var: "ANTHROPIC_BASE_URL",
        provider_id: "anthropic-env",
        label: "Anthropic",
        protocol_family: "anthropic.messages",
        endpoint: "https://api.anthropic.com",
        default_model: "claude-sonnet-4-20250514",
        models: &[
            "claude-sonnet-4-20250514",
            "claude-opus-4-20250514",
            "claude-3-5-haiku-20241022",
        ],
    },
    EnvProviderSpec {
        env_var: "GEMINI_API_KEY",
        base_url_env_var: "GEMINI_BASE_URL",
        provider_id: "gemini-env",
        label: "Gemini",
        protocol_family: GEMINI_PROTOCOL,
        endpoint: "https://generativelanguage.googleapis.com/v1beta",
        default_model: "gemini-2.5-flash",
        models: &["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.0-flash"],
    },
    EnvProviderSpec {
        env_var: "OPENROUTER_API_KEY",
        base_url_env_var: "OPENROUTER_BASE_URL",
        provider_id: "openrouter-env",
        label: "OpenRouter",
        protocol_family: "openai.chat-completions",
        endpoint: "https://openrouter.ai/api/v1",
        default_model: "anthropic/claude-sonnet-4",
        models: &[
            "anthropic/claude-sonnet-4",
            "openai/gpt-4o",
            "google/gemini-2.5-pro",
            "deepseek/deepseek-r1",
        ],
    },
    EnvProviderSpec {
        env_var: "OPENCODE_API_KEY",
        base_url_env_var: "OPENCODE_BASE_URL",
        provider_id: "opencode-go-env",
        label: "OpenCode Go",
        protocol_family: "openai.chat-completions",
        endpoint: "https://opencode.ai/inference/go/openai/v1",
        default_model: "deepseek-v4.1-flash",
        models: &[
            "deepseek-v4.1-flash",
            "deepseek-v4-pro",
            "kimi-k3",
            "glm-5.3",
            "minimax-m3",
            "qwen3.8-max",
        ],
    },
];

/// Returns the built-in provider catalog used for quick setup.
pub fn builtin_provider_presets() -> Vec<LiliaProviderPreset> {
    let mut presets: Vec<LiliaProviderPreset> = ENV_PROVIDER_SPECS
        .iter()
        .map(|spec| {
            let id = spec.provider_id.trim_end_matches("-env").to_owned();
            LiliaProviderPreset {
                profile_id: format!("{id}-main"),
                id,
                label: spec.label.to_owned(),
                protocol_family: spec.protocol_family.to_owned(),
                endpoint: spec.endpoint.to_owned(),
                default_model: spec.default_model.to_owned(),
                models: spec.models.iter().map(|s| (*s).to_owned()).collect(),
                env_var: Some(spec.env_var.to_owned()),
                base_url_env_var: Some(spec.base_url_env_var.to_owned()),
            }
        })
        .collect();
    presets.push(LiliaProviderPreset {
        id: "ollama".to_owned(),
        profile_id: "ollama-local".to_owned(),
        label: "Ollama 本地".to_owned(),
        protocol_family: "openai.chat-completions".to_owned(),
        endpoint: "http://127.0.0.1:11434/v1".to_owned(),
        default_model: "qwen2.5-coder:7b".to_owned(),
        models: vec!["qwen2.5-coder:7b".to_owned(), "deepseek-r1:8b".to_owned()],
        env_var: None,
        base_url_env_var: Some("OLLAMA_HOST".to_owned()),
    });
    presets.push(LiliaProviderPreset {
        id: "lmstudio".to_owned(),
        profile_id: "lmstudio-local".to_owned(),
        label: "LM Studio 本地".to_owned(),
        protocol_family: "openai.chat-completions".to_owned(),
        endpoint: "http://127.0.0.1:1234/v1".to_owned(),
        default_model: "local-model".to_owned(),
        models: vec!["local-model".to_owned()],
        env_var: None,
        base_url_env_var: None,
    });
    presets
}

pub fn detect_env_providers() -> Vec<DetectedEnvProvider> {
    detect_env_providers_with(|key| std::env::var(key).ok())
}

pub(crate) fn detect_env_providers_with<F>(get_env: F) -> Vec<DetectedEnvProvider>
where
    F: Fn(&str) -> Option<String>,
{
    ENV_PROVIDER_SPECS
        .iter()
        .filter_map(|spec| {
            let value = get_env(spec.env_var)?;
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return None;
            }
            let endpoint = get_env(spec.base_url_env_var)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| spec.endpoint.to_owned());
            Some(DetectedEnvProvider {
                env_var: spec.env_var.to_owned(),
                provider_id: spec.provider_id.to_owned(),
                label: spec.label.to_owned(),
                protocol_family: spec.protocol_family.to_owned(),
                endpoint,
                default_model: spec.default_model.to_owned(),
                masked_preview: mask_secret_preview(trimmed),
            })
        })
        .collect()
}

pub fn env_provider_template(env_var: &str) -> Option<(LiliaProviderProfile, String)> {
    env_provider_template_with(env_var, |key| std::env::var(key).ok())
}

pub(crate) fn env_provider_template_with<F>(
    env_var: &str,
    get_env: F,
) -> Option<(LiliaProviderProfile, String)>
where
    F: Fn(&str) -> Option<String>,
{
    let target = env_var.trim();
    let spec = ENV_PROVIDER_SPECS
        .iter()
        .find(|item| item.env_var == target)?;
    let value = get_env(spec.env_var)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let endpoint = get_env(spec.base_url_env_var)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| spec.endpoint.to_owned());
    let profile = LiliaProviderProfile {
        id: spec.provider_id.to_owned(),
        label: spec.label.to_owned(),
        protocol_family: spec.protocol_family.to_owned(),
        endpoint,
        model: spec.default_model.to_owned(),
        credential_key: default_credential_key_for_provider(spec.provider_id),
        is_default: false,
        models: spec.models.iter().map(|s| (*s).to_owned()).collect(),
        proxy_url: None,
        custom_headers: BTreeMap::new(),
        context_window_override: None,
        model_limits: Default::default(),
        fallback_provider_id: None,
    };
    Some((profile, trimmed.to_owned()))
}

fn build_blocking_client(
    profile: &LiliaProviderProfile,
) -> Result<reqwest::blocking::Client, HarnessError> {
    let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(10));
    if let Some(proxy_raw) = profile
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_proxy_url(proxy_raw)?;
        let proxy = reqwest::Proxy::all(proxy_raw)
            .map_err(|err| HarnessError::Agent(format!("invalid proxy_url: {err}")))?;
        builder = builder.proxy(proxy);
    }
    if !profile.custom_headers.is_empty() {
        let mut headers = HeaderMap::new();
        for (name, val) in &profile.custom_headers {
            let hname = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|err| {
                HarnessError::Agent(format!("invalid custom header `{name}`: {err}"))
            })?;
            let hval = HeaderValue::from_str(val.trim()).map_err(|err| {
                HarnessError::Agent(format!("invalid custom header value for `{name}`: {err}"))
            })?;
            headers.insert(hname, hval);
        }
        builder = builder.default_headers(headers);
    }
    builder
        .build()
        .map_err(|err| HarnessError::Agent(err.to_string()))
}

pub fn test_provider_connection(
    profile: &LiliaProviderProfile,
    secret_override: Option<&str>,
) -> Result<ProviderConnectionTestResult, HarnessError> {
    let resolved_override = secret_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let secret = match resolved_override {
        Some(value) => Some(value),
        None => resolve_provider_credential(&profile.credential_key)?,
    };

    let endpoint = profile.endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return Ok(ProviderConnectionTestResult {
            ok: false,
            latency_ms: 0,
            status_code: None,
            message: String::from("接口地址不能为空"),
        });
    }

    let protocol = ProviderProtocol::of(&profile.protocol_family);
    if secret.is_none() && (!protocol.allows_keyless_local() || !is_local_keyless_endpoint(endpoint)) {
        return Ok(ProviderConnectionTestResult {
            ok: false,
            latency_ms: 0,
            status_code: None,
            message: String::from("未配置 API 密钥"),
        });
    }

    let client = build_blocking_client(profile)?;

    let probe_url = protocol.models_url(endpoint);

    let req = protocol.authorize(client.get(&probe_url), secret.as_deref());

    let started = Instant::now();
    match req.send() {
        Ok(response) => {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let status = response.status();
            let code = status.as_u16();
            if status.is_success() {
                Ok(ProviderConnectionTestResult {
                    ok: true,
                    latency_ms,
                    status_code: Some(code),
                    message: format!("连接成功 (HTTP {code}, {latency_ms}ms)"),
                })
            } else {
                Ok(ProviderConnectionTestResult {
                    ok: false,
                    latency_ms,
                    status_code: Some(code),
                    message: format!("服务返回 HTTP {code}"),
                })
            }
        }
        Err(err) => {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            Ok(ProviderConnectionTestResult {
                ok: false,
                latency_ms,
                status_code: None,
                message: format!("连接失败: {err}"),
            })
        }
    }
}

fn positive_u64_field(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_i64()
                .and_then(|v| (v > 0).then_some(v as u64))
        })
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .filter(|&v| v > 0)
}

fn extract_discovered_model_limits(item: &serde_json::Value) -> LiliaModelLimits {
    let context_window = [
        item.get("context_window"),
        item.get("context_length"),
        item.get("max_context_length"),
        item.get("max_model_len"),
        item.get("input_token_limit"),
        item.get("inputTokenLimit"),
        item.get("top_provider").and_then(|p| p.get("context_length")),
        item.get("limits").and_then(|l| l.get("context_window")),
        item.get("limit").and_then(|l| l.get("context")),
    ]
    .into_iter()
    .flatten()
    .find_map(positive_u64_field);

    let max_output_tokens = [
        item.get("max_output_tokens"),
        item.get("max_completion_tokens"),
        item.get("output_token_limit"),
        item.get("outputTokenLimit"),
        item.get("top_provider")
            .and_then(|p| p.get("max_completion_tokens")),
        item.get("limits").and_then(|l| l.get("max_output_tokens")),
        item.get("limit").and_then(|l| l.get("output")),
    ]
    .into_iter()
    .flatten()
    .find_map(positive_u64_field);

    LiliaModelLimits {
        context_window,
        max_output_tokens,
    }
}

fn merge_discovered_model(
    discovered: &mut BTreeMap<String, LiliaModelLimits>,
    id: String,
    limits: LiliaModelLimits,
) {
    let entry = discovered.entry(id).or_default();
    if entry.context_window.is_none() {
        entry.context_window = limits.context_window;
    }
    if entry.max_output_tokens.is_none() {
        entry.max_output_tokens = limits.max_output_tokens;
    }
}

/// Parses model IDs and optional token limits metadata from standard OpenAI (`{ data: [{ id }] }`),
/// Anthropic (`{ data: [{ id }] }`), OpenRouter, Gemini, or Ollama (`{ models: [{ name | model }] }`) JSON responses.
pub fn parse_discovered_models_response_json(
    body: &serde_json::Value,
) -> Vec<DiscoveredProviderModel> {
    let mut discovered: BTreeMap<String, LiliaModelLimits> = BTreeMap::new();

    if let Some(items) = body.get("data").and_then(serde_json::Value::as_array) {
        for item in items {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                merge_discovered_model(
                    &mut discovered,
                    id.to_owned(),
                    extract_discovered_model_limits(item),
                );
            } else if let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                merge_discovered_model(&mut discovered, raw.to_owned(), LiliaModelLimits::default());
            }
        }
    }

    if let Some(items) = body.get("models").and_then(serde_json::Value::as_array) {
        for item in items {
            let generates_text = item
                .get("supportedGenerationMethods")
                .and_then(serde_json::Value::as_array)
                .is_none_or(|methods| methods.iter().any(|method| method == "generateContent"));
            if !generates_text {
                continue;
            }
            if let Some(name) = item
                .get("name")
                .or_else(|| item.get("model"))
                .or_else(|| item.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(|name| name.trim().trim_start_matches("models/"))
                .filter(|s| !s.is_empty())
            {
                merge_discovered_model(
                    &mut discovered,
                    name.to_owned(),
                    extract_discovered_model_limits(item),
                );
            } else if let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                merge_discovered_model(&mut discovered, raw.to_owned(), LiliaModelLimits::default());
            }
        }
    }

    if discovered.is_empty()
        && let Some(items) = body.as_array()
    {
        for item in items {
            if let Some(name) = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            {
                merge_discovered_model(&mut discovered, name, LiliaModelLimits::default());
            } else if let Some(name) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                merge_discovered_model(
                    &mut discovered,
                    name.to_owned(),
                    extract_discovered_model_limits(item),
                );
            }
        }
    }

    discovered
        .into_iter()
        .map(|(id, limits)| DiscoveredProviderModel { id, limits })
        .collect()
}

/// Parses model IDs from standard OpenAI (`{ data: [{ id }] }`), Anthropic (`{ data: [{ id }] }`),
/// or Ollama (`{ models: [{ name | model }] }`) JSON responses.
pub fn parse_models_response_json(body: &serde_json::Value) -> Vec<String> {
    parse_discovered_models_response_json(body)
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

fn ollama_tags_fallback_url(endpoint: &str) -> Option<String> {
    if !is_local_keyless_endpoint(endpoint) {
        return None;
    }
    let trimmed = endpoint.trim().trim_end_matches('/');
    let base = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    if base.is_empty() {
        None
    } else {
        Some(format!("{base}/api/tags"))
    }
}

/// Discovers available models and optional token limits metadata from `GET {endpoint}/models`
/// (or `/v1/models` for Anthropic, with automatic `/api/tags` fallback for local Ollama endpoints).
pub fn list_provider_models_with_metadata(
    profile: &LiliaProviderProfile,
    secret_override: Option<&str>,
) -> Result<Vec<DiscoveredProviderModel>, HarnessError> {
    let resolved_override = secret_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let secret = match resolved_override {
        Some(value) => Some(value),
        None => resolve_provider_credential(&profile.credential_key)?,
    };

    let endpoint = profile.endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return Err(HarnessError::Agent("接口地址不能为空".into()));
    }

    let protocol = ProviderProtocol::of(&profile.protocol_family);
    if secret.is_none() && (!protocol.allows_keyless_local() || !is_local_keyless_endpoint(endpoint)) {
        return Err(HarnessError::Agent("未配置 API 密钥".into()));
    }

    let client = build_blocking_client(profile)?;

    let probe_url = protocol.models_url(endpoint);

    let fetch_models = |url: &str| -> Result<Vec<DiscoveredProviderModel>, HarnessError> {
        let response = protocol
            .authorize(client.get(url), secret.as_deref())
            .send()
            .map_err(|err| HarnessError::Agent(format!("获取模型列表失败: {err}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(HarnessError::Agent(format!(
                "获取模型列表失败 (HTTP {})",
                status.as_u16()
            )));
        }
        let body: serde_json::Value = response
            .json()
            .map_err(|err| HarnessError::Agent(format!("解析模型列表响应失败: {err}")))?;
        Ok(parse_discovered_models_response_json(&body))
    };

    match fetch_models(&probe_url) {
        Ok(models) if !models.is_empty() => Ok(models),
        primary_result => {
            if protocol == ProviderProtocol::OpenAiChat
                && let Some(tags_url) = ollama_tags_fallback_url(endpoint)
                && let Ok(models) = fetch_models(&tags_url)
                && !models.is_empty()
            {
                return Ok(models);
            }
            primary_result
        }
    }
}

/// Discovers available model IDs from `GET {endpoint}/models` (or `/v1/models` for Anthropic,
/// with automatic `/api/tags` fallback for local Ollama endpoints).
pub fn list_provider_models(
    profile: &LiliaProviderProfile,
    secret_override: Option<&str>,
) -> Result<Vec<String>, HarnessError> {
    list_provider_models_with_metadata(profile, secret_override)
        .map(|models| models.into_iter().map(|entry| entry.id).collect())
}

/// Converts a persisted [`LiliaProviderProfile`] into a live [`LiliaProviderConfig`] when
/// a keychain credential exists, or when an OpenAI-compatible provider targets a loopback endpoint.
pub fn profile_to_provider_config(
    profile: &LiliaProviderProfile,
) -> Result<Option<LiliaProviderConfig>, HarnessError> {
    let protocol = ProviderProtocol::of(&profile.protocol_family);
    let has_secret = match has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &profile.credential_key) {
        Ok(has_secret) => has_secret,
        // Each request reads the key again, so the provider works once the keyring is back.
        Err(err) if err.retryable => true,
        Err(err) => return Err(HarnessError::Agent(err.to_string())),
    };
    let keyless_local = protocol.allows_keyless_local() && is_local_keyless_endpoint(&profile.endpoint);
    if !has_secret && !keyless_local {
        return Ok(None);
    }
    let credential = if has_secret {
        CredentialRef {
            credential_id: profile.credential_key.clone(),
            revision: 1,
        }
    } else {
        CredentialRef {
            credential_id: String::new(),
            revision: 0,
        }
    };
    Ok(Some(provider_config_with(
        profile,
        credential,
        Arc::new(KeychainCredentialBroker::default()),
    )))
}

struct StaticCredentialBroker(String);

impl CredentialBroker for StaticCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        let secret = self.0.clone();
        Box::pin(async move { CredentialValue::new(secret) })
    }
}

/// The provider whose key is in the environment variable `env_var`, with its id. The key is used
/// from memory and never stored.
pub fn env_provider_config(
    env_var: &str,
    model: Option<&str>,
) -> Result<Option<(String, LiliaProviderConfig)>, HarnessError> {
    let Some((mut profile, secret)) = env_provider_template(env_var) else {
        return Ok(None);
    };
    if let Some(model) = model {
        profile.model = model.to_owned();
    }
    let profile = profile.normalized()?;
    let config = provider_config_with(
        &profile,
        CredentialRef {
            credential_id: profile.credential_key.clone(),
            revision: 1,
        },
        Arc::new(StaticCredentialBroker(secret)),
    );
    Ok(Some((profile.id, config)))
}

fn provider_config_with(
    profile: &LiliaProviderProfile,
    credential: CredentialRef,
    credentials: Arc<dyn CredentialBroker>,
) -> LiliaProviderConfig {
    let protocol = ProviderProtocol::of(&profile.protocol_family);
    let provider_id = profile.id.clone();
    let endpoint = profile.endpoint.clone();
    let model = profile.model.clone();
    let set_as_default = profile.is_default;
    let base = match protocol {
        ProviderProtocol::OpenAiChat => LiliaProviderConfig::OpenAi {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            set_as_default,
        },
        ProviderProtocol::OpenAiResponses => LiliaProviderConfig::OpenAiResponses {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            set_as_default,
        },
        ProviderProtocol::Anthropic => LiliaProviderConfig::Anthropic {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            set_as_default,
        },
        ProviderProtocol::Gemini => LiliaProviderConfig::Gemini {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            set_as_default,
        },
    };
    if profile.models.is_empty()
        && profile.proxy_url.is_none()
        && profile.custom_headers.is_empty()
        && profile.context_window_override.is_none()
        && profile.model_limits.is_empty()
    {
        base
    } else {
        LiliaProviderConfig::WithOptions {
            base: Box::new(base),
            models: profile.models.clone(),
            proxy_url: profile.proxy_url.clone(),
            custom_headers: profile.custom_headers.clone(),
            context_window_override: profile.context_window_override,
            model_limits: profile.model_limits.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_profiles_persist_non_secret_metadata_and_manage_default() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = LiliaDataPaths::from_home(temp.path());

        let first = LiliaProviderProfile {
            id: "openai-main".into(),
            label: "OpenAI Main".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            credential_key: "provider.openai-main".into(),
            is_default: true,
            models: vec!["gpt-4o-mini".into(), "gpt-4o".into()],
            proxy_url: Some("http://127.0.0.1:7890".into()),
            custom_headers: BTreeMap::from([("X-Org-Id".into(), "org-1".into())]),
            context_window_override: Some(128_000),
            model_limits: Default::default(),
            ..Default::default()
        };
        let saved = save_provider_profile(&paths, first.clone()).expect("save first");
        assert_eq!(saved, vec![first]);

        let second = LiliaProviderProfile {
            id: "anthropic-main".into(),
            label: "Anthropic Main".into(),
            protocol_family: "anthropic.messages".into(),
            endpoint: "https://api.anthropic.com".into(),
            model: "claude-sonnet-4-20250514".into(),
            credential_key: "provider.anthropic-main".into(),
            is_default: true,
            ..Default::default()
        };
        let saved = save_provider_profile(&paths, second.clone()).expect("save second");
        assert_eq!(saved.len(), 2);
        assert!(!saved[0].is_default);
        assert!(saved[1].is_default);

        let raw =
            std::fs::read_to_string(providers_file_path(&paths)).expect("read providers.json");
        assert!(!raw.contains("api_key"));
        assert!(!raw.contains("secret"));
        assert_eq!(load_provider_profiles(&paths).expect("reload"), saved);

        // Rename preserves default flag and avoids duplicates.
        let mut renamed = saved[1].clone();
        renamed.id = "anthropic-prod".into();
        renamed.label = "Anthropic Prod".into();
        let after_rename =
            rename_provider_profile(&paths, "anthropic-main", renamed).expect("rename");
        assert_eq!(after_rename.len(), 2);
        assert!(
            after_rename
                .iter()
                .any(|p| p.id == "anthropic-prod" && p.is_default)
        );
        assert!(!after_rename.iter().any(|p| p.id == "anthropic-main"));
    }

    #[test]
    fn provider_profile_rejects_raw_api_secret_in_credential_key_and_bad_proxy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = LiliaDataPaths::from_home(temp.path());

        let bad = LiliaProviderProfile {
            id: "bad".into(),
            label: "Bad".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            credential_key: "sk-live-secret-12345".into(),
            is_default: false,
            ..Default::default()
        };
        let err = save_provider_profile(&paths, bad).expect_err("must reject raw secret");
        assert!(err.to_string().contains("credential_key"));

        let bad_proxy = LiliaProviderProfile {
            id: "bad-proxy".into(),
            label: "Bad Proxy".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            credential_key: "provider.bad".into(),
            is_default: false,
            proxy_url: Some("ftp://invalid-proxy:21".into()),
            ..Default::default()
        };
        assert!(save_provider_profile(&paths, bad_proxy).is_err());
    }

    #[test]
    fn model_limits_persist_only_for_enabled_models_with_positive_values() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = LiliaDataPaths::from_home(temp.path());
        let limits = |cw, max| LiliaModelLimits {
            context_window: cw,
            max_output_tokens: max,
        };
        let profile = LiliaProviderProfile {
            id: "limits".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model: "a".into(),
            models: vec!["a".into(), "b".into()],
            model_limits: BTreeMap::from([
                ("a".into(), limits(Some(64_000), Some(0))),
                ("b".into(), limits(Some(0), None)),
                ("removed".into(), limits(Some(32_000), Some(1_024))),
            ]),
            ..Default::default()
        };
        save_provider_profile(&paths, profile).expect("save");
        let saved = load_provider_profiles(&paths).expect("load");
        assert_eq!(
            saved[0].model_limits,
            BTreeMap::from([("a".to_owned(), limits(Some(64_000), None))])
        );
    }

    #[test]
    fn env_detection_and_presets_include_gemini_openrouter_and_base_url_overrides() {
        let presets = builtin_provider_presets();
        assert!(presets.iter().any(|p| p.id == "gemini"));
        assert!(presets.iter().any(|p| p.id == "openrouter"));
        assert!(presets.iter().any(|p| {
            p.id == "opencode-go"
                && p.endpoint == "https://opencode.ai/inference/go/openai/v1"
                && p.default_model == "deepseek-v4.1-flash"
        }));

        let env_map = std::collections::HashMap::from([
            ("GEMINI_API_KEY", "AIza-test-gemini-key-9999"),
            (
                "GEMINI_BASE_URL",
                "https://custom-gemini.example.com/v1beta/openai",
            ),
            ("OPENROUTER_API_KEY", "sk-or-v1-test-openrouter-8888"),
            (
                "OPENROUTER_BASE_URL",
                "https://custom-or.example.com/api/v1",
            ),
            ("OPENCODE_API_KEY", "sk-oc-test-opencode-7777"),
            (
                "OPENCODE_BASE_URL",
                "https://custom-oc.example.com/inference/go/openai/v1",
            ),
        ]);
        let detected = detect_env_providers_with(|k| env_map.get(k).map(|v| (*v).to_owned()));
        let gemini = detected
            .iter()
            .find(|d| d.env_var == "GEMINI_API_KEY")
            .expect("gemini");
        assert_eq!(
            gemini.endpoint,
            "https://custom-gemini.example.com/v1beta/openai"
        );
        let openrouter = detected
            .iter()
            .find(|d| d.env_var == "OPENROUTER_API_KEY")
            .expect("openrouter");
        assert_eq!(openrouter.endpoint, "https://custom-or.example.com/api/v1");
        let opencode_go = detected
            .iter()
            .find(|d| d.env_var == "OPENCODE_API_KEY")
            .expect("opencode-go");
        assert_eq!(
            opencode_go.endpoint,
            "https://custom-oc.example.com/inference/go/openai/v1"
        );

        let (or_profile, secret) = env_provider_template_with("OPENROUTER_API_KEY", |k| {
            env_map.get(k).map(|v| (*v).to_owned())
        })
        .expect("openrouter template");
        assert_eq!(secret, "sk-or-v1-test-openrouter-8888");
        assert_eq!(or_profile.endpoint, "https://custom-or.example.com/api/v1");
        assert!(!or_profile.models.is_empty());

        let (oc_profile, oc_secret) = env_provider_template_with("OPENCODE_API_KEY", |k| {
            env_map.get(k).map(|v| (*v).to_owned())
        })
        .expect("opencode template");
        assert_eq!(oc_secret, "sk-oc-test-opencode-7777");
        assert_eq!(
            oc_profile.endpoint,
            "https://custom-oc.example.com/inference/go/openai/v1"
        );
        assert_eq!(oc_profile.model, "deepseek-v4.1-flash");
        assert!(!oc_profile.models.is_empty());
    }

    #[test]
    fn parse_models_response_supports_openai_anthropic_and_ollama_shapes() {
        let openai = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gpt-4o" },
                { "id": "gpt-4o-mini" },
                { "id": "gpt-4o" }
            ]
        });
        assert_eq!(
            parse_models_response_json(&openai),
            vec!["gpt-4o", "gpt-4o-mini"]
        );

        let anthropic = serde_json::json!({
            "data": [
                { "id": "claude-sonnet-4-20250514", "type": "model" },
                { "id": "claude-3-5-haiku-20241022", "type": "model" }
            ]
        });
        assert_eq!(
            parse_models_response_json(&anthropic),
            vec!["claude-3-5-haiku-20241022", "claude-sonnet-4-20250514"]
        );

        let ollama = serde_json::json!({
            "models": [
                { "name": "qwen2.5-coder:14b" },
                { "model": "llama3.2:latest" }
            ]
        });
        assert_eq!(
            parse_models_response_json(&ollama),
            vec!["llama3.2:latest", "qwen2.5-coder:14b"]
        );
    }

    #[test]
    fn list_provider_models_queries_loopback_endpoint_sends_custom_headers_and_falls_back() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let seen_custom_header = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen_flag = std::sync::Arc::clone(&seen_custom_header);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.to_ascii_lowercase().contains("x-lilia-test: ok") {
                    *seen_flag.lock().unwrap() = true;
                }
                if req.starts_with("GET /v1/models") {
                    let resp =
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                } else if req.starts_with("GET /api/tags") {
                    let body =
                        r#"{"models":[{"name":"deepseek-r1:8b"},{"name":"qwen2.5-coder:7b"}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let profile = LiliaProviderProfile {
            id: "ollama-local".into(),
            label: "Ollama".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: format!("http://{addr}/v1"),
            model: "qwen2.5-coder:7b".into(),
            credential_key: String::new(),
            is_default: false,
            custom_headers: BTreeMap::from([("X-Lilia-Test".into(), "ok".into())]),
            ..Default::default()
        };
        let models = list_provider_models(&profile, None).expect("list ollama models");
        assert_eq!(models, vec!["deepseek-r1:8b", "qwen2.5-coder:7b"]);
        let _ = server.join();
        assert!(*seen_custom_header.lock().unwrap());
    }

    #[test]
    fn parse_discovered_models_extracts_context_and_output_limits() {
        let openrouter_and_compat = serde_json::json!({
            "data": [
                {
                    "id": "anthropic/claude-sonnet-4",
                    "context_length": 200000,
                    "top_provider": { "context_length": 200000, "max_completion_tokens": 64000 }
                },
                {
                    "id": "vllm-qwen",
                    "max_model_len": 131072,
                    "max_output_tokens": 16384
                },
                {
                    "id": "custom-oai",
                    "context_window": 256000,
                    "max_completion_tokens": 32768
                }
            ]
        });
        let parsed = parse_discovered_models_response_json(&openrouter_and_compat);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id, "anthropic/claude-sonnet-4");
        assert_eq!(parsed[0].limits.context_window, Some(200_000));
        assert_eq!(parsed[0].limits.max_output_tokens, Some(64_000));
        assert_eq!(parsed[1].id, "custom-oai");
        assert_eq!(parsed[1].limits.context_window, Some(256_000));
        assert_eq!(parsed[1].limits.max_output_tokens, Some(32_768));
        assert_eq!(parsed[2].id, "vllm-qwen");
        assert_eq!(parsed[2].limits.context_window, Some(131_072));
        assert_eq!(parsed[2].limits.max_output_tokens, Some(16_384));

        let gemini_like = serde_json::json!({
            "models": [
                {
                    "name": "gemini-2.5-pro",
                    "inputTokenLimit": 1048576,
                    "outputTokenLimit": 65536
                }
            ]
        });
        let parsed_gemini = parse_discovered_models_response_json(&gemini_like);
        assert_eq!(parsed_gemini.len(), 1);
        assert_eq!(parsed_gemini[0].limits.context_window, Some(1_048_576));
        assert_eq!(parsed_gemini[0].limits.max_output_tokens, Some(65_536));
    }
}
