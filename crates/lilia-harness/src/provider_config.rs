use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_platform::credential::CredentialEntry;
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{CredentialRef, ProtocolError, ProtocolErrorClass};
use serde::{Deserialize, Serialize};

use crate::HarnessError;
use crate::engine::LiliaProviderConfig;

pub const PROVIDERS_FILE_NAME: &str = "providers.json";
pub const CREDENTIAL_SERVICE: &str = "liliacode";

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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaProviderProfile {
    pub id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub model: String,
    pub credential_key: String,
    pub is_default: bool,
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

        Ok(Self {
            id,
            label,
            protocol_family,
            endpoint,
            model,
            credential_key,
            is_default: self.is_default,
        })
    }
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
    let entry = CredentialEntry::open(CREDENTIAL_SERVICE, trimmed_key)
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    entry
        .write(trimmed_secret.as_bytes())
        .map_err(|err| HarnessError::Agent(err.to_string()))
}

pub fn delete_provider_secret(credential_key: &str) -> Result<(), HarnessError> {
    let trimmed_key = credential_key.trim();
    if trimmed_key.is_empty() {
        return Ok(());
    }
    validate_credential_key(trimmed_key)?;
    let entry = CredentialEntry::open(CREDENTIAL_SERVICE, trimmed_key)
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    entry
        .delete()
        .map_err(|err| HarnessError::Agent(err.to_string()))
}

pub fn has_provider_credential(credential_key: &str) -> bool {
    resolve_provider_credential(credential_key)
        .ok()
        .flatten()
        .is_some()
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
    let target = provider_id.trim();
    let mut profiles = load_provider_profiles(paths)?;
    let mut found = false;
    for profile in &mut profiles {
        if profile.id == target {
            profile.is_default = true;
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

/// Resolves a secret from the OS keychain via [`lilia_platform::credential::CredentialEntry`].
///
/// Returns `Ok(None)` when `credential_key` is empty or no entry is stored.
pub fn resolve_provider_credential(credential_key: &str) -> Result<Option<String>, HarnessError> {
    let trimmed_key = credential_key.trim();
    if trimmed_key.is_empty() {
        return Ok(None);
    }
    let entry = CredentialEntry::open(CREDENTIAL_SERVICE, trimmed_key)
        .map_err(|err| HarnessError::Agent(err.to_string()))?;
    let Some(bytes) = entry
        .read()
        .map_err(|err| HarnessError::Agent(err.to_string()))?
    else {
        return Ok(None);
    };
    let secret = String::from_utf8(bytes)
        .map_err(|_| HarnessError::Agent("keychain credential is not valid UTF-8".into()))?;
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed_secret.to_owned()))
    }
}

/// OS keychain-backed [`CredentialBroker`] using `lilia_platform::credential::CredentialEntry`.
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
            let entry =
                CredentialEntry::open(&service, &credential.credential_id).map_err(|e| {
                    ProtocolError {
                        code: "agent.credential.unavailable".into(),
                        class: ProtocolErrorClass::NonRetryable,
                        message: e.to_string(),
                        retry_after_ms: None,
                    }
                })?;
            let bytes = entry
                .read()
                .map_err(|e| ProtocolError {
                    code: "agent.credential.unavailable".into(),
                    class: ProtocolErrorClass::Retryable,
                    message: e.to_string(),
                    retry_after_ms: None,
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
            let secret = String::from_utf8(bytes).map_err(|_| ProtocolError {
                code: "agent.credential.invalid".into(),
                class: ProtocolErrorClass::NonRetryable,
                message: "stored credential is not valid UTF-8".into(),
                retry_after_ms: None,
            })?;
            CredentialValue::new(secret.trim().to_owned())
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
    provider_id: &'static str,
    label: &'static str,
    protocol_family: &'static str,
    endpoint: &'static str,
    default_model: &'static str,
}

const ENV_PROVIDER_SPECS: [EnvProviderSpec; 3] = [
    EnvProviderSpec {
        env_var: "DEEPSEEK_API_KEY",
        provider_id: "deepseek-env",
        label: "DeepSeek",
        protocol_family: "openai.chat-completions",
        endpoint: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
    },
    EnvProviderSpec {
        env_var: "OPENAI_API_KEY",
        provider_id: "openai-env",
        label: "OpenAI",
        protocol_family: "openai.chat-completions",
        endpoint: "https://api.openai.com/v1",
        default_model: "gpt-4o-mini",
    },
    EnvProviderSpec {
        env_var: "ANTHROPIC_API_KEY",
        provider_id: "anthropic-env",
        label: "Anthropic",
        protocol_family: "anthropic.messages",
        endpoint: "https://api.anthropic.com",
        default_model: "claude-sonnet-4-20250514",
    },
];

pub fn detect_env_providers() -> Vec<DetectedEnvProvider> {
    ENV_PROVIDER_SPECS
        .iter()
        .filter_map(|spec| {
            let value = std::env::var(spec.env_var).ok()?;
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return None;
            }
            Some(DetectedEnvProvider {
                env_var: spec.env_var.to_owned(),
                provider_id: spec.provider_id.to_owned(),
                label: spec.label.to_owned(),
                protocol_family: spec.protocol_family.to_owned(),
                endpoint: spec.endpoint.to_owned(),
                default_model: spec.default_model.to_owned(),
                masked_preview: mask_secret_preview(trimmed),
            })
        })
        .collect()
}

pub fn env_provider_template(env_var: &str) -> Option<(LiliaProviderProfile, String)> {
    let target = env_var.trim();
    let spec = ENV_PROVIDER_SPECS
        .iter()
        .find(|item| item.env_var == target)?;
    let value = std::env::var(spec.env_var).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let profile = LiliaProviderProfile {
        id: spec.provider_id.to_owned(),
        label: spec.label.to_owned(),
        protocol_family: spec.protocol_family.to_owned(),
        endpoint: spec.endpoint.to_owned(),
        model: spec.default_model.to_owned(),
        credential_key: default_credential_key_for_provider(spec.provider_id),
        is_default: false,
    };
    Some((profile, trimmed.to_owned()))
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

    let family = profile.protocol_family.to_ascii_lowercase();
    let is_anthropic = family.starts_with("anthropic");
    if secret.is_none() && (is_anthropic || !is_local_keyless_endpoint(endpoint)) {
        return Ok(ProviderConnectionTestResult {
            ok: false,
            latency_ms: 0,
            status_code: None,
            message: String::from("未配置 API 密钥"),
        });
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| HarnessError::Agent(err.to_string()))?;

    let probe_url = if is_anthropic {
        if endpoint.ends_with("/v1") {
            format!("{endpoint}/models")
        } else {
            format!("{endpoint}/v1/models")
        }
    } else {
        format!("{endpoint}/models")
    };

    let mut req = client.get(&probe_url);
    if is_anthropic {
        if let Some(key) = secret.as_deref() {
            req = req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        }
    } else if let Some(key) = secret.as_deref() {
        req = req.bearer_auth(key);
    }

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

/// Converts a persisted [`LiliaProviderProfile`] into a live [`LiliaProviderConfig`] when
/// a keychain credential exists, or when an OpenAI-compatible provider targets a loopback endpoint.
pub fn profile_to_provider_config(
    profile: &LiliaProviderProfile,
) -> Result<Option<LiliaProviderConfig>, HarnessError> {
    let family = profile.protocol_family.to_ascii_lowercase();
    let is_anthropic = family.starts_with("anthropic");
    let has_secret = resolve_provider_credential(&profile.credential_key)?.is_some();
    let keyless_local = !is_anthropic && is_local_keyless_endpoint(&profile.endpoint);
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
    let credentials: Arc<dyn CredentialBroker> = Arc::new(KeychainCredentialBroker::default());
    let cfg = if is_anthropic {
        LiliaProviderConfig::Anthropic {
            provider_id: profile.id.clone(),
            endpoint: profile.endpoint.clone(),
            model: profile.model.clone(),
            credential,
            credentials,
            set_as_default: profile.is_default,
        }
    } else {
        LiliaProviderConfig::OpenAi {
            provider_id: profile.id.clone(),
            endpoint: profile.endpoint.clone(),
            model: profile.model.clone(),
            credential,
            credentials,
            set_as_default: profile.is_default,
        }
    };
    Ok(Some(cfg))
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
    }

    #[test]
    fn provider_profile_rejects_raw_api_secret_in_credential_key() {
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
        };
        let err = save_provider_profile(&paths, bad).expect_err("must reject raw secret");
        assert!(err.to_string().contains("credential_key"));
    }
}
