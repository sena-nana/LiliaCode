use std::path::PathBuf;

use lilia_storage::LiliaDataPaths;

use crate::HarnessError;
use crate::mode::{LiliaMode, LiliaProfileSpec};

const PROFILES_DIR_NAME: &str = "profiles";

pub fn profiles_dir(paths: &LiliaDataPaths) -> PathBuf {
    paths.home().join(PROFILES_DIR_NAME)
}

pub fn profile_override_path(paths: &LiliaDataPaths, mode: LiliaMode) -> PathBuf {
    profiles_dir(paths).join(format!("{}.json", mode.as_str()))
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
    let spec: LiliaProfileSpec = serde_json::from_str(&raw)?;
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
    spec.compile_agent_profile()
        .map_err(|err| HarnessError::Profile(err.message))?;
    let dir = profiles_dir(paths);
    std::fs::create_dir_all(&dir)?;
    let path = profile_override_path(paths, spec.mode);
    let tmp_path = dir.join(format!(".{}.json.tmp", spec.mode.as_str()));
    let encoded = serde_json::to_string_pretty(spec)?;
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
