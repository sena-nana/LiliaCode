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

const SECRET_SUBSTRINGS: &[&str] = &[
    "API_KEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "CREDENTIAL",
    "PRIVATE_KEY",
    "COOKIE",
    "AUTH_KEY",
    "ACCESS_KEY",
    "SESSION_KEY",
    "CONNECTION_STRING",
];

const SECRET_EXACT: &[&str] = &[
    "DATABASE_URL",
    "REDIS_URL",
    "SSH_AUTH_SOCK",
    "PGPASSWORD",
    "MYSQL_PWD",
    "DOCKER_AUTH_CONFIG",
    "NETRC",
];

const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "GEMINI_",
    "OPENROUTER_",
    "GH_",
    "GITHUB_",
    "AZURE_",
    "GCP_",
    "GOOGLE_",
    "NPM_CONFIG_",
    "HF_",
    "STRIPE_",
    "SLACK_",
    "TWILIO_",
    "SENDGRID_",
];

/// Returns `true` if `key` matches any secret/credential pattern that must be stripped.
pub fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_EXACT.iter().any(|exact| upper == *exact)
        || SECRET_SUBSTRINGS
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

/// Encodes `vars` as a Windows `CREATE_UNICODE_ENVIRONMENT` UTF-16 block (case-insensitively sorted,
/// NUL-delimited pairs with a trailing NUL terminator).
#[cfg(windows)]
pub(crate) fn encode_windows_utf16_env_block(vars: &BTreeMap<String, String>) -> Vec<u16> {
    let mut pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.sort_by_key(|a| a.0.to_ascii_uppercase());
    let mut block = Vec::new();
    for (k, v) in pairs {
        if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
            continue;
        }
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}
