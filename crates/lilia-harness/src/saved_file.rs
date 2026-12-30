use std::fs::File;
use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::HarnessError;

/// Replaces the file as a whole, so that it is never found empty or half written, not even after a
/// power loss. `name` says to the user what it holds. One call at a time for each file.
pub(crate) fn save(
    path: &Path,
    name: &'static str,
    content: &impl Serialize,
) -> Result<(), HarnessError> {
    let content = serde_json::to_string_pretty(content)?;
    let written = path.with_extension("json.tmp");
    let write = || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = File::create(&written)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&written, path)
    };
    write().map_err(|source| {
        let _ = std::fs::remove_file(&written);
        HarnessError::NotSaved { name, source }
    })
}
