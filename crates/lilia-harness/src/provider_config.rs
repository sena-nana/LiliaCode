use std::path::PathBuf;
use std::sync::Arc;

use lilia_platform::credential::CredentialEntry;
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{CredentialRef, ProtocolError, ProtocolErrorClass};
use serde::{Deserialize, Serialize};

use crate::HarnessError;
use crate::engine::LiliaProviderConfig;

pub const PROVIDERS_FILE_NAME: &str = "providers.json";
pub const CREDENTIAL_SERVICE: &str = "liliacode";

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

    std::fs::create_dir_all(paths.home())?;
    let path = providers_file_path(paths);
    let tmp_path = paths.home().join(format!(".{PROVIDERS_FILE_NAME}.tmp"));
    let encoded = serde_json::to_string_pretty(&profiles)?;
    std::fs::write(&tmp_path, encoded)?;
    std::fs::rename(&tmp_path, &path)?;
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

/// Converts a persisted [`LiliaProviderProfile`] into a live [`LiliaProviderConfig`] only when
/// an actual keychain credential exists for `profile.credential_key`.
pub fn profile_to_provider_config(
    profile: &LiliaProviderProfile,
) -> Result<Option<LiliaProviderConfig>, HarnessError> {
    if resolve_provider_credential(&profile.credential_key)?.is_none() {
        return Ok(None);
    }
    let credential = CredentialRef {
        credential_id: profile.credential_key.clone(),
        revision: 1,
    };
    let credentials: Arc<dyn CredentialBroker> = Arc::new(KeychainCredentialBroker::default());
    let family = profile.protocol_family.to_ascii_lowercase();
    let cfg = if family.starts_with("anthropic") {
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
