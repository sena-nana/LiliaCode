//! JSON files below `$LILIA_HOME/config/` that remember decisions of the user.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

/// A file that does not exist reads as the default, a damaged one as [`io::ErrorKind::InvalidData`].
pub(crate) fn read<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(err),
    }
}

/// Replaces the file as a whole. Callers keep others in this process from writing it meanwhile.
pub(crate) fn write(path: &Path, content: &impl Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(format!("{}\n", serde_json::to_string_pretty(content)?).as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// Stands for `text` where that is not to be stored.
pub(crate) fn digest(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
