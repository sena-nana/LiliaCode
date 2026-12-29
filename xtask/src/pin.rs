use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use walkdir::WalkDir;

use crate::{Result, XtaskError, command, output, repo_root};

const UPSTREAM_BRANCH: &str = "main";

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitPin {
    source: String,
    revision: String,
    location: String,
}

pub fn check() -> Result {
    let root = repo_root()?;
    let pins = collect_manifest_pins(&root)?;
    validate_pins(&pins)?;
    validate_lockfile(&root.join("Cargo.lock"), &pins)?;
    println!("pin-check: ok ({} immutable git dependencies)", pins.len());
    Ok(())
}

/// Needs the network, unlike [`check`].
pub fn check_upstream() -> Result {
    check()?;
    let pins = collect_manifest_pins(&repo_root()?)?;
    let count = validate_upstream(&pins)?;
    println!("pin-check: ok ({count} repositories have the pinned commit on {UPSTREAM_BRANCH})");
    Ok(())
}

/// Returns how many repositories were asked.
fn validate_upstream(pins: &[GitPin]) -> Result<usize> {
    let pinned: BTreeSet<(&str, &str)> = pins
        .iter()
        .map(|pin| (pin.source.as_str(), pin.revision.as_str()))
        .collect();
    let mut unreachable = Vec::new();
    for (source, revision) in &pinned {
        if !upstream_commits(source)?
            .lines()
            .any(|commit| commit.eq_ignore_ascii_case(revision))
        {
            unreachable.push(format!("{source}#{revision}"));
        }
    }
    if unreachable.is_empty() {
        return Ok(pinned.len());
    }
    Err(XtaskError::failure(
        "git_pin_unreachable",
        format!(
            "not on {UPSTREAM_BRANCH} of the upstream repository: {}",
            unreachable.join(", ")
        ),
    ))
}

/// Fetches the history of the main branch without its files.
fn upstream_commits(source: &str) -> Result<String> {
    let dir = tempfile::tempdir()
        .map_err(|error| XtaskError::io("pin_upstream_failed", "create directory", error))?;
    let git = |arguments: &[&str]| {
        output(
            command("git")
                .env("GIT_TERMINAL_PROMPT", "0")
                .arg("-C")
                .arg(dir.path())
                .args(arguments),
            &format!("git {} for {source}", arguments[0]),
        )
    };
    git(&["init", "--bare", "--quiet"])?;
    git(&["remote", "add", "origin", source])?;
    let branch = format!("+refs/heads/{UPSTREAM_BRANCH}:refs/heads/{UPSTREAM_BRANCH}");
    git(&[
        "fetch",
        "--quiet",
        "--no-tags",
        "--filter=tree:0",
        "origin",
        &branch,
    ])?;
    git(&["rev-list", &format!("refs/heads/{UPSTREAM_BRANCH}")])
}

fn collect_manifest_pins(root: &Path) -> Result<Vec<GitPin>> {
    let mut pins = Vec::new();
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != "target" && entry.file_name() != ".git")
    {
        let entry =
            entry.map_err(|error| XtaskError::failure("pin_walk_failed", error.to_string()))?;
        if entry.file_name() != "Cargo.toml" {
            continue;
        }
        let source = fs::read_to_string(entry.path()).map_err(|error| {
            XtaskError::io("manifest_read_failed", "read Cargo manifest", error)
        })?;
        let document: toml::Value = toml::from_str(&source)
            .map_err(|error| XtaskError::failure("manifest_parse_failed", error.to_string()))?;
        collect_value_pins(&document, entry.path(), &mut pins);
    }
    Ok(pins)
}

fn collect_value_pins(value: &toml::Value, location: &Path, pins: &mut Vec<GitPin>) {
    match value {
        toml::Value::Table(table) => {
            if let Some(source) = table.get("git").and_then(toml::Value::as_str) {
                pins.push(GitPin {
                    source: source.trim_end_matches('/').to_owned(),
                    revision: table
                        .get("rev")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    location: location.display().to_string(),
                });
            }
            for child in table.values() {
                collect_value_pins(child, location, pins);
            }
        }
        toml::Value::Array(values) => {
            for child in values {
                collect_value_pins(child, location, pins);
            }
        }
        _ => {}
    }
}

fn validate_pins(pins: &[GitPin]) -> Result {
    let mut revisions = BTreeMap::<&str, &str>::new();
    for pin in pins {
        if pin.revision.len() != 40 || !pin.revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(XtaskError::failure(
                "git_dependency_not_immutable",
                format!(
                    "{} pins {} without a full 40-character revision",
                    pin.location, pin.source
                ),
            ));
        }
        if let Some(previous) = revisions.insert(&pin.source, &pin.revision)
            && previous != pin.revision
        {
            return Err(XtaskError::failure(
                "git_dependency_revision_mismatch",
                format!("{} uses both {previous} and {}", pin.source, pin.revision),
            ));
        }
    }
    Ok(())
}

fn validate_lockfile(path: &Path, pins: &[GitPin]) -> Result {
    let lock = fs::read_to_string(path)
        .map_err(|error| XtaskError::io("lockfile_read_failed", "read Cargo.lock", error))?;
    for pin in pins {
        if !lock.contains(&format!("#{}", pin.revision)) {
            return Err(XtaskError::failure(
                "git_pin_missing_from_lockfile",
                format!("{}#{} is absent from Cargo.lock", pin.source, pin.revision),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_every_repository_whose_pin_is_not_on_its_main_branch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = |repository: &str, arguments: &[&str]| {
            let identity = [
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "commit.gpgsign=false",
            ];
            let mut git = command("git");
            git.arg("-C").arg(dir.path().join(repository));
            let text = output(git.args(identity).args(arguments), "git").expect("git");
            text.trim().to_owned()
        };
        let mut pins = Vec::new();
        for repository in ["one", "two"] {
            fs::create_dir(dir.path().join(repository)).expect("directory");
            git(repository, &["init", "--quiet", "--initial-branch=main"]);
            for message in ["pinned", "later"] {
                git(
                    repository,
                    &["commit", "--quiet", "--allow-empty", "-m", message],
                );
            }
            pins.push(GitPin {
                source: dir.path().join(repository).display().to_string(),
                revision: git(repository, &["rev-parse", "main~1"]),
                location: "Cargo.toml".into(),
            });
        }
        assert_eq!(validate_upstream(&pins).expect("reachable"), 2);

        git("two", &["checkout", "--quiet", "-b", "topic"]);
        git(
            "two",
            &["commit", "--quiet", "--allow-empty", "-m", "topic"],
        );
        pins[1].revision = git("two", &["rev-parse", "topic"]);
        let error = validate_upstream(&pins).unwrap_err();
        assert_eq!(error.code, "git_pin_unreachable");
        assert!(error.message.contains(&pins[1].source));
        assert!(!error.message.contains(&pins[0].source));
    }

    #[test]
    fn rejects_floating_and_conflicting_git_dependencies() {
        let floating = GitPin {
            source: "https://example.test/repo".into(),
            revision: "main".into(),
            location: "Cargo.toml".into(),
        };
        assert_eq!(
            validate_pins(&[floating]).unwrap_err().code,
            "git_dependency_not_immutable"
        );
        let one = "a".repeat(40);
        let two = "b".repeat(40);
        let pins = [
            GitPin {
                source: "https://example.test/repo".into(),
                revision: one,
                location: "a".into(),
            },
            GitPin {
                source: "https://example.test/repo".into(),
                revision: two,
                location: "b".into(),
            },
        ];
        assert_eq!(
            validate_pins(&pins).unwrap_err().code,
            "git_dependency_revision_mismatch"
        );
    }
}
