use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Files the user has edited and not saved yet, by resolved path. The agent must not write them,
/// because the user would then have to give up one of the two versions.
#[derive(Clone, Default)]
pub(crate) struct UnsavedFiles(Arc<RwLock<BTreeSet<PathBuf>>>);

impl UnsavedFiles {
    pub(crate) fn replace(&self, files: BTreeSet<PathBuf>) {
        *self
            .0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = files;
    }

    /// Whether `path` is such a file or a directory that holds one.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|file| file.starts_with(path))
    }
}
