use std::collections::BTreeMap;

/// Safe OS and toolchain environment variables explicitly expected to survive filtering.
pub const SAFE_ENV_VARS: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "PATHEXT",
    "COMSPEC",
    "TEMP",
    "TMP",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
];

const SECRET_SUBSTRINGS: &[&str] = &["API_KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"];

const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "GH_",
    "GITHUB_",
];

/// Returns `true` if `key` matches any secret/credential pattern that must be stripped.
pub fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_SUBSTRINGS
        .iter()
        .any(|needle| upper.contains(needle))
        || SECRET_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// Filters an arbitrary sequence of `(key, value)` environment pairs, stripping secret/credential
/// variables while preserving safe OS and toolchain variables.
pub fn filter_environment<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut filtered = BTreeMap::new();
    for (key, value) in vars {
        let key = key.into();
        if key.is_empty() || key.contains('=') || is_secret_env_key(&key) {
            continue;
        }
        filtered.insert(key, value.into());
    }
    filtered
}

/// Captures the current process environment with secret and credential variables stripped.
pub fn filtered_environment() -> BTreeMap<String, String> {
    filter_environment(std::env::vars())
}
