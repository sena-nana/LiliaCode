//! Credentials that people keep in the addresses of their remotes and that programs repeat.

use std::ops::Range;

const HIDDEN: &str = "***";
/// Shorter ones would hide ordinary words and protect nothing.
const MIN_PASSWORD_BYTES: usize = 4;
/// A password shorter than this may be part of an ordinary word.
const MIN_DISTINCT_BYTES: usize = 8;
/// A name this long in front of a host is an access token.
const MIN_TOKEN_BYTES: usize = 16;

/// `text` without the user info of every URL and the parameters that carry credentials, and without
/// the credentials in `configured`, the output of `git config --list -z`, wherever they stand.
pub(crate) fn conceal(text: &str, configured: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut kept = 0;
    for UrlSecrets { user_info, query } in urls(text) {
        let parameters = parameters(text, query)
            .into_iter()
            .filter(|(name, _)| names_credential(name))
            .map(|(_, value)| value);
        for secret in std::iter::once(user_info).chain(parameters) {
            if !secret.is_empty() {
                shown.push_str(&text[kept..secret.start]);
                shown.push_str(HIDDEN);
                kept = secret.end;
            }
        }
    }
    shown.push_str(&text[kept..]);

    let mut credentials: Vec<String> = configured
        .split('\0')
        .flat_map(credentials_of_setting)
        .flat_map(|raw| [percent_decoded(raw), raw.to_owned()])
        .collect();
    // One may contain another.
    credentials.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    credentials.dedup();
    for credential in credentials {
        shown = hide(&shown, &credential);
    }
    shown
}

fn hide(text: &str, credential: &str) -> String {
    if credential.len() >= MIN_DISTINCT_BYTES {
        return text.replace(credential, HIDDEN);
    }
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '\\');
    let mut shown = String::with_capacity(text.len());
    let mut kept = 0;
    for (at, _) in text.match_indices(credential) {
        let end = at + credential.len();
        if !text[..at].ends_with(in_word) && !text[end..].starts_with(in_word) {
            shown.push_str(&text[kept..at]);
            shown.push_str(HIDDEN);
            kept = end;
        }
    }
    shown.push_str(&text[kept..]);
    shown
}

struct UrlSecrets {
    user_info: Range<usize>,
    query: Range<usize>,
}

fn urls(text: &str) -> Vec<UrlSecrets> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("://") {
        let mut start = from + at + "://".len();
        // curl goes on to the host after any number of slashes; after `file` a path follows.
        if !text[..from + at].to_ascii_lowercase().ends_with("file") {
            start += text[start..].len() - text[start..].trim_start_matches('/').len();
        }
        let ends = |c: char| c.is_whitespace() || c.is_control();
        let end_of = |start: usize, ends: &dyn Fn(char) -> bool| {
            text[start..].find(ends).map_or(text.len(), |at| start + at)
        };
        let authority = end_of(start, &|c| c == '/' || ends(c));
        let host = text[start..authority]
            .rfind('@')
            .map_or(start, |at| start + at);
        let end = end_of(host, &|c| {
            ends(c) || matches!(c, '\'' | '"' | '<' | '>' | '`')
        });
        let query = text[host..end].find('?').map_or(end, |at| host + at + 1);
        found.push(UrlSecrets {
            user_info: start..host,
            query: query..end,
        });
        from = end;
    }
    found
}

/// The names and the places of the values in `query`, which may end with a fragment.
fn parameters(text: &str, query: Range<usize>) -> Vec<(&str, Range<usize>)> {
    let mut at = query.start;
    text[query]
        .split(['&', ';', '#'])
        .map(|pair| {
            let end = at + pair.len();
            let name = pair.split_once('=').map(|(name, _)| name);
            let value = name.map_or(at, |name| at + name.len() + 1)..end;
            at = end + 1;
            (name.unwrap_or_default(), value)
        })
        .collect()
}

fn names_credential(parameter: &str) -> bool {
    let name = parameter.to_ascii_lowercase();
    [
        "token",
        "secret",
        "passw",
        "signature",
        "credential",
        "apikey",
    ]
    .iter()
    .any(|part| name.contains(part))
        || name
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| matches!(word, "key" | "auth" | "pass" | "pwd" | "sig" | "jwt"))
}

/// The credentials in one setting: a line with its key and then its value.
fn credentials_of_setting(setting: &str) -> Vec<&str> {
    let (key, value) = setting.split_once('\n').unwrap_or((setting, ""));
    let mut found = Vec::new();
    for url in urls(setting) {
        found.extend(credentials_of_user(&setting[url.user_info]));
        found.extend(
            parameters(setting, url.query)
                .into_iter()
                .map(|(_, value)| &setting[value])
                .filter(|value| value.len() >= MIN_TOKEN_BYTES),
        );
    }
    let replacement = key
        .strip_prefix("url.")
        .and_then(|key| key.rsplit_once('.'))
        .map(|(address, _)| address);
    for address in [Some(value), replacement].into_iter().flatten() {
        found.extend(
            user_of_address(address)
                .into_iter()
                .flat_map(credentials_of_user),
        );
    }
    if key.starts_with("http.") && key.ends_with(".extraheader") {
        let header = value.split_once(':').map_or(value, |(_, header)| header);
        let header = header.trim();
        let last = header.rsplit(' ').next().unwrap_or_default();
        found.extend(
            [header, last]
                .into_iter()
                .filter(|part| part.len() >= MIN_DISTINCT_BYTES),
        );
    }
    found
}

/// The user info of an address that is known to be one. People leave a `/` in a password or mistype
/// what stands around the scheme, and git repeats such an address as it is.
fn user_of_address(address: &str) -> Option<&str> {
    let (scheme, rest) = address.split_once("//")?;
    let scheme = scheme.trim_end_matches([':', ';']);
    if scheme.eq_ignore_ascii_case("file")
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = rest.trim_start_matches('/');
    let user_info = &rest[..rest.rfind('@')?];
    // Without a scheme it may also be a path.
    let is_user = !scheme.is_empty() || (user_info.contains(':') && !user_info.contains('/'));
    is_user.then_some(user_info)
}

fn credentials_of_user(user_info: &str) -> impl Iterator<Item = &str> {
    let (user, password) = user_info.split_once(':').unwrap_or((user_info, ""));
    [(user, MIN_TOKEN_BYTES), (password, MIN_PASSWORD_BYTES)]
        .into_iter()
        .filter(|(credential, least)| credential.len() >= *least)
        .map(|(credential, _)| credential)
}

fn percent_decoded(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let [first, others @ ..] = rest {
        let code = others
            .first_chunk::<2>()
            .filter(|_| *first == b'%')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &others[2..] } else { others };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_lose_their_credentials_and_keep_the_rest() {
        for (text, shown) in [
            (
                "fatal: unable to access 'https://sena:pw@github.com/a/b.git/': no route",
                "fatal: unable to access 'https://***@github.com/a/b.git/': no route",
            ),
            (
                "could not read Password for 'https://sena@github.com'",
                "could not read Password for 'https://***@github.com'",
            ),
            (
                "https://u:p@x@host:8443/a?token=1&b=2#part and ssh://git@host/a",
                "https://***@host:8443/a?token=***&b=2#part and ssh://***@host/a",
            ),
            (
                "see https://github.com/a/b/pull/new/x, sena@example.com",
                "see https://github.com/a/b/pull/new/x, sena@example.com",
            ),
            (
                "https://a?x=1&author=me&X-Amz-Signature=2f\nhttps://b:c@d",
                "https://a?x=1&author=me&X-Amz-Signature=***\nhttps://***@d",
            ),
            (
                "'https:///sena:pw@host/a' and file:///home/a@b/c",
                "'https:///***@host/a' and file:///home/a@b/c",
            ),
            ("git@github.com:a/b://", "git@github.com:a/b://"),
        ] {
            assert_eq!(conceal(text, ""), shown);
        }
    }

    #[test]
    fn configured_credentials_are_hidden_anywhere() {
        let configured = "remote.origin.url\nhttps://sena:p%40ss%2Fword@github.com/a\0\
             remote.origin.pushurl\nhttps://ghp_0123456789abcdef@github.com/a\0\
             url.https://x:insteadof-pass@host/.insteadof\nhost:\0\
             remote.lab.url\nhttps://git@lab.example/a?private_token=glpat-0123456789\0";
        let text = "p@ss/word p%40ss%2Fword ghp_0123456789abcdef insteadof-pass glpat-0123456789, \
             git and sena stay";
        assert_eq!(
            conceal(text, configured),
            "*** *** *** *** ***, git and sena stay"
        );
    }

    #[test]
    fn a_mistyped_address_still_hides_its_password() {
        for address in [
            "https:///sena:s3cret-pass@host/a",
            "https//sena:s3cret-pass@host/a",
            "https;//sena:s3cret-pass@host/a",
            "//sena:s3cret-pass@host/a",
        ] {
            let configured = format!("remote.origin.url\n{address}\0");
            let shown = conceal(&format!("unable to access '{address}/'"), &configured);
            assert!(!shown.contains("s3cret-pass"), "{shown}");
            assert!(shown.contains("@host/a"), "{shown}");
        }
    }

    #[test]
    fn a_configured_header_is_hidden_with_and_without_its_scheme() {
        let configured = "http.https://github.com/.extraheader\nAUTHORIZATION: basic eDpzM2NyZXQ=\0\
             http.extraheader\nAccept: json\0";
        assert_eq!(
            conceal(
                "AUTHORIZATION: basic eDpzM2NyZXQ= or eDpzM2NyZXQ=, json",
                configured
            ),
            "AUTHORIZATION: *** or ***, json"
        );
    }

    #[test]
    fn a_short_password_is_hidden_only_as_a_word_of_its_own() {
        let configured = "remote.origin.url\nhttps://sena:test@host/a\0";
        assert_eq!(
            conceal(
                "sena:test 'test' src/tests/a.rs src/test/b.rs latest",
                configured
            ),
            "sena:*** '***' src/tests/a.rs src/test/b.rs latest"
        );
    }

    #[test]
    fn a_configured_path_or_plain_address_hides_nothing() {
        let configured = "remote.a.url\nfile:///home/someone/work/a@b.git\0\
             remote.b.url\ngit@github.com:acme/a-long-name-of-an-app.git\0\
             remote.c.url\n/srv//repositories/someone@host/app.git\0\
             remote.d.url\n//server/share/someone-with-a-name@host/app.git\0";
        let text = "/home/someone/work/a@b.git git@github.com:acme/a-long-name-of-an-app.git \
             /srv//repositories/someone@host/app.git //server/share/someone-with-a-name@host/app.git";
        assert_eq!(conceal(text, configured), text);
    }
}
