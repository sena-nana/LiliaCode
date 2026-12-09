use std::path::PathBuf;

use lilia_storage::LiliaDataPaths;

use crate::HarnessError;
use crate::mode::{
    CURRENT_PROFILE_SCHEMA_VERSION, LiliaMode, LiliaProfileSpec, dedup_context_providers,
    normalize_context_providers,
};

const PROFILES_DIR_NAME: &str = "profiles";

pub fn profiles_dir(paths: &LiliaDataPaths) -> PathBuf {
    paths.home().join(PROFILES_DIR_NAME)
}

pub fn profile_override_path(paths: &LiliaDataPaths, mode: LiliaMode) -> PathBuf {
    profiles_dir(paths).join(format!("{}.json", mode.as_str()))
}

fn migrate_loaded_profile_spec(mut spec: LiliaProfileSpec) -> LiliaProfileSpec {
    if spec.schema_version < CURRENT_PROFILE_SCHEMA_VERSION {
        spec.enabled_context_providers =
            normalize_context_providers(&spec.enabled_context_providers);
        spec.schema_version = CURRENT_PROFILE_SCHEMA_VERSION;
    } else {
        spec.enabled_context_providers = dedup_context_providers(&spec.enabled_context_providers);
    }
    spec
}

/// Loads `$LILIA_HOME/profiles/<mode>.json` when present, otherwise returns the mode default.
pub fn load_profile_spec(
    paths: &LiliaDataPaths,
    mode: LiliaMode,
) -> Result<LiliaProfileSpec, HarnessError> {
    let path = profile_override_path(paths, mode);
    if !path.exists() {
        return Ok(LiliaProfileSpec::default_for_mode(mode));
    }
    let raw = std::fs::read_to_string(&path)?;
    let spec: LiliaProfileSpec = migrate_loaded_profile_spec(serde_json::from_str(&raw)?);
    if spec.mode != mode {
        return Err(HarnessError::Profile(format!(
            "profile override `{}` declares mode `{}` instead of `{}`",
            path.display(),
            spec.mode.as_str(),
            mode.as_str()
        )));
    }
    spec.compile_agent_profile()
        .map_err(|err| HarnessError::Profile(err.message))?;
    Ok(spec)
}

/// Validates and persists a [`LiliaProfileSpec`] override to `$LILIA_HOME/profiles/<mode>.json`.
pub fn save_profile_spec(
    paths: &LiliaDataPaths,
    spec: &LiliaProfileSpec,
) -> Result<PathBuf, HarnessError> {
    let mut normalized = spec.clone();
    normalized.schema_version = CURRENT_PROFILE_SCHEMA_VERSION;
    normalized.enabled_context_providers =
        dedup_context_providers(&normalized.enabled_context_providers);
    normalized
        .compile_agent_profile()
        .map_err(|err| HarnessError::Profile(err.message))?;
    let dir = profiles_dir(paths);
    std::fs::create_dir_all(&dir)?;
    let path = profile_override_path(paths, normalized.mode);
    let tmp_path = dir.join(format!(".{}.json.tmp", normalized.mode.as_str()));
    let encoded = serde_json::to_string_pretty(&normalized)?;
    std::fs::write(&tmp_path, encoded)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(path)
}

/// Loads all four mode specs with any persisted `$LILIA_HOME/profiles/<mode>.json` overrides.
pub fn load_all_profile_specs(
    paths: &LiliaDataPaths,
) -> Result<Vec<LiliaProfileSpec>, HarnessError> {
    LiliaMode::ALL
        .into_iter()
        .map(|mode| load_profile_spec(paths, mode))
        .collect()
}

/// Named custom profile persisted at `$LILIA_HOME/profiles/<name>.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NamedCustomProfile {
    pub name: String,
    pub spec: LiliaProfileSpec,
}

const MAX_CUSTOM_PROFILE_NAME_LEN: usize = 64;

/// Validates a custom profile name (`[a-z0-9][a-z0-9_-]{0,63}`) and rejects path traversal or
/// reserved built-in mode names (`minimal`, `standard`, `code`, `creator`).
pub fn validate_custom_profile_name(name: &str) -> Result<String, HarnessError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CUSTOM_PROFILE_NAME_LEN {
        return Err(HarnessError::Profile(format!(
            "custom profile name `{trimmed}` must be 1..={MAX_CUSTOM_PROFILE_NAME_LEN} characters"
        )));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(HarnessError::Profile(format!(
            "custom profile name `{trimmed}` must not contain path separators or `..`"
        )));
    }
    let normalized = trimmed.to_ascii_lowercase();
    let mut chars = normalized.chars();
    let first_ok = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let rest_ok =
        chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_'));
    if !first_ok || !rest_ok {
        return Err(HarnessError::Profile(format!(
            "custom profile name `{trimmed}` must match [a-z0-9][a-z0-9_-]*"
        )));
    }
    if LiliaMode::ALL
        .iter()
        .any(|mode| mode.as_str() == normalized.as_str())
    {
        return Err(HarnessError::Profile(format!(
            "custom profile name `{normalized}` is reserved for built-in modes"
        )));
    }
    Ok(normalized)
}

pub fn custom_profile_path(paths: &LiliaDataPaths, name: &str) -> Result<PathBuf, HarnessError> {
    let safe_name = validate_custom_profile_name(name)?;
    Ok(profiles_dir(paths).join(format!("{safe_name}.json")))
}

/// Lists all named custom profiles under `$LILIA_HOME/profiles/*.json` (excluding built-in modes).
pub fn list_custom_profiles(
    paths: &LiliaDataPaths,
) -> Result<Vec<NamedCustomProfile>, HarnessError> {
    let dir = profiles_dir(paths);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.starts_with('.') {
            continue;
        }
        let Ok(safe_name) = validate_custom_profile_name(stem) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(spec) = serde_json::from_str::<LiliaProfileSpec>(&raw) else {
            continue;
        };
        out.push(NamedCustomProfile {
            name: safe_name,
            spec: migrate_loaded_profile_spec(spec),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Loads a named custom profile from `$LILIA_HOME/profiles/<name>.json`.
pub fn load_custom_profile(
    paths: &LiliaDataPaths,
    name: &str,
) -> Result<LiliaProfileSpec, HarnessError> {
    let path = custom_profile_path(paths, name)?;
    if !path.exists() {
        return Err(HarnessError::Profile(format!(
            "custom profile `{name}` does not exist"
        )));
    }
    let raw = std::fs::read_to_string(&path)?;
    let spec: LiliaProfileSpec = migrate_loaded_profile_spec(serde_json::from_str(&raw)?);
    spec.compile_agent_profile()
        .map_err(|err| HarnessError::Profile(err.message))?;
    Ok(spec)
}

/// Validates and atomically persists a named custom profile to `$LILIA_HOME/profiles/<name>.json`.
pub fn save_custom_profile(
    paths: &LiliaDataPaths,
    name: &str,
    spec: &LiliaProfileSpec,
) -> Result<PathBuf, HarnessError> {
    let safe_name = validate_custom_profile_name(name)?;
    let mut normalized = spec.clone();
    normalized.schema_version = CURRENT_PROFILE_SCHEMA_VERSION;
    normalized.enabled_context_providers =
        dedup_context_providers(&normalized.enabled_context_providers);
    let expected_profile_id = format!("lilia.profile.custom.{safe_name}");
    if normalized.profile_id.trim().is_empty()
        || LiliaMode::ALL
            .iter()
            .any(|m| normalized.profile_id == format!("lilia.profile.{}", m.as_str()))
    {
        normalized.profile_id = expected_profile_id;
    }
    normalized
        .compile_agent_profile()
        .map_err(|err| HarnessError::Profile(err.message))?;
    let dir = profiles_dir(paths);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{safe_name}.json"));
    let tmp_path = dir.join(format!(".{safe_name}.json.tmp"));
    let encoded = serde_json::to_string_pretty(&normalized)?;
    std::fs::write(&tmp_path, encoded)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(path)
}

/// Deletes `$LILIA_HOME/profiles/<name>.json`. Returns `true` if the profile existed.
pub fn delete_custom_profile(paths: &LiliaDataPaths, name: &str) -> Result<bool, HarnessError> {
    let path = custom_profile_path(paths, name)?;
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_profile_crud_and_safe_name_validation_work() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = LiliaDataPaths::from_home(temp.path());

        assert!(validate_custom_profile_name("../evil").is_err());
        assert!(validate_custom_profile_name("a/b").is_err());
        assert!(validate_custom_profile_name("standard").is_err());
        assert!(validate_custom_profile_name("").is_err());
        assert_eq!(
            validate_custom_profile_name("Rust-Reviewer_1").expect("valid name"),
            "rust-reviewer_1"
        );

        let mut spec = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
        spec.system_instructions
            .push("Focus on unsafe Rust and clippy hygiene.".into());
        let saved_path =
            save_custom_profile(&paths, "rust-reviewer", &spec).expect("save custom profile");
        assert!(saved_path.exists());

        let loaded = load_custom_profile(&paths, "rust-reviewer").expect("load custom profile");
        assert_eq!(loaded.profile_id, "lilia.profile.custom.rust-reviewer");
        assert!(
            loaded
                .system_instructions
                .iter()
                .any(|line| line.contains("clippy hygiene"))
        );

        let listed = list_custom_profiles(&paths).expect("list custom profiles");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "rust-reviewer");

        assert!(delete_custom_profile(&paths, "rust-reviewer").expect("delete"));
        assert!(!delete_custom_profile(&paths, "rust-reviewer").expect("delete again"));
        assert!(list_custom_profiles(&paths).expect("list empty").is_empty());
    }
}
