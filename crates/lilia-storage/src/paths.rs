//! Shared Lilia data-path assembly for Desktop / Service (#56 / #47).
//!
//! All hosts that open the product projection DB must resolve through this
//! module so Embedded Desktop and Service authority share one file layout.

use std::env;
use std::path::{Path, PathBuf};

/// Environment override for the product data home (same as Desktop `LILIA_HOME`).
pub const LILIA_HOME_ENV: &str = "LILIA_HOME";

pub const PRODUCT_PROJECTIONS_DB_FILE: &str = "product_projections.db";
pub const PRODUCT_DB_FILE: &str = "product.db";
pub const AGENT_RUNTIME_DB_FILE: &str = "agent_runtime.db";
pub const LEGACY_DESKTOP_DB_FILE: &str = "lilia.db";

/// Canonical on-disk layout under a Lilia home directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiliaDataPaths {
    home: PathBuf,
    user_home: Option<PathBuf>,
}

impl LiliaDataPaths {
    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            user_home: None,
        }
    }

    /// Resolve home from `LILIA_HOME`, else `~/.lilia`, else `./.lilia`.
    pub fn resolve() -> Self {
        Self::resolve_with_env(env::var(LILIA_HOME_ENV).ok().as_deref(), dirs_next_home())
    }

    pub(crate) fn resolve_with_env(env_override: Option<&str>, user_home: Option<PathBuf>) -> Self {
        let home = env_override
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| user_home.as_ref().map(|dir| dir.join(".lilia")))
            .unwrap_or_else(|| PathBuf::from(".lilia"));
        Self { home, user_home }
    }

    /// The user's profile directory, known only for paths from [`Self::resolve`]. An explicit
    /// home stays self-contained.
    pub fn user_home(&self) -> Option<&Path> {
        self.user_home.as_deref()
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn db_dir(&self) -> PathBuf {
        self.home.join("db")
    }

    /// Product Agent-event projection store (timeline / todo / artifact / pending).
    pub fn product_projections_db(&self) -> PathBuf {
        self.db_dir().join(PRODUCT_PROJECTIONS_DB_FILE)
    }

    /// Product domain store (Project / Task / Binding).
    pub fn product_db(&self) -> PathBuf {
        self.db_dir().join(PRODUCT_DB_FILE)
    }

    /// Native AgentKit execution facts (session/Wire/recovery state).
    pub fn agent_runtime_db(&self) -> PathBuf {
        self.db_dir().join(AGENT_RUNTIME_DB_FILE)
    }

    /// Legacy Desktop SQLite (`apps/desktop` historical cache / UI store).
    pub fn legacy_desktop_db(&self) -> PathBuf {
        self.db_dir().join(LEGACY_DESKTOP_DB_FILE)
    }

    /// Product artifact materializations under the shared LILIA_HOME.
    pub fn product_artifacts_root(&self) -> PathBuf {
        self.home.join("artifacts")
    }

    /// Default workspace root used for conversations without an explicit local project.
    pub fn default_workspace_dir(&self) -> PathBuf {
        self.home.join("workspace")
    }

    /// OS lock file of the single writer. See [`crate::HomeWriter`].
    pub fn writer_lock(&self) -> PathBuf {
        self.home.join("run").join("writer.lock")
    }

    /// Who currently holds [`Self::writer_lock`], for messages only.
    pub fn writer_holder(&self) -> PathBuf {
        self.home.join("run").join("writer.json")
    }

    pub fn ensure_layout(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.home())?;
        for sub in ["config", "db", "cache", "artifacts", "workspace"] {
            std::fs::create_dir_all(self.home.join(sub))?;
        }
        Ok(())
    }
}

fn dirs_next_home() -> Option<PathBuf> {
    // Avoid a new workspace dep: mirror Desktop's `dirs::home_dir` via env only.
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_and_service_resolve_same_projection_path_under_home() {
        let home = std::env::temp_dir().join("lilia-paths-shared-home");
        let desktop = LiliaDataPaths::from_home(&home);
        let service = LiliaDataPaths::from_home(&home);
        assert_eq!(
            desktop.product_projections_db(),
            service.product_projections_db()
        );
        assert_eq!(
            desktop.product_projections_db(),
            home.join("db").join(PRODUCT_PROJECTIONS_DB_FILE)
        );
        assert_eq!(desktop.product_db(), home.join("db").join(PRODUCT_DB_FILE));
        assert_eq!(
            desktop.agent_runtime_db(),
            home.join("db").join(AGENT_RUNTIME_DB_FILE)
        );
        assert_eq!(
            desktop.legacy_desktop_db(),
            home.join("db").join(LEGACY_DESKTOP_DB_FILE)
        );
    }

    #[test]
    fn env_override_wins() {
        let custom = std::env::temp_dir().join("lilia-paths-env-home");
        let fallback_home = std::env::temp_dir().join("lilia-paths-user-home");
        let paths = LiliaDataPaths::resolve_with_env(
            Some(custom.to_string_lossy().as_ref()),
            Some(fallback_home.clone()),
        );
        assert_eq!(paths.home(), custom.as_path());

        let fallback = LiliaDataPaths::resolve_with_env(Some("   "), Some(fallback_home.clone()));
        assert_eq!(fallback.home(), fallback_home.join(".lilia").as_path());
    }

    /// #46 / #56 — legacy `lilia.db` is Desktop cache only; product facts live elsewhere.
    #[test]
    fn legacy_desktop_db_is_not_product_fact_store() {
        let home = std::env::temp_dir().join("lilia-paths-legacy-isolation");
        let paths = LiliaDataPaths::from_home(&home);
        let legacy = paths.legacy_desktop_db();
        let projections = paths.product_projections_db();
        let product = paths.product_db();
        assert_ne!(legacy, projections);
        assert_ne!(legacy, product);
        assert_eq!(
            legacy.file_name().and_then(|n| n.to_str()),
            Some(LEGACY_DESKTOP_DB_FILE)
        );
        assert_eq!(
            projections.file_name().and_then(|n| n.to_str()),
            Some(PRODUCT_PROJECTIONS_DB_FILE)
        );
        assert_eq!(
            product.file_name().and_then(|n| n.to_str()),
            Some(PRODUCT_DB_FILE)
        );
    }
}
