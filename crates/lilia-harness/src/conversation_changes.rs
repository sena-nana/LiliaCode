//! 一个会话造成的文件变更，见 `docs/design/v1-product-plan.md` 第 3.2 节。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use lilia_contracts::{ConversationId, ConversationWorkspace, ConversationWorktree};
use lilia_plugin_coding::{
    DiffFile, DiffLine, GitCommitResult, UncommittedPaths, git_commit_paths, git_diff_since,
    git_ignored_paths, git_uncommitted_paths, parse_unified_diff,
};
use lilia_plugin_workspace::WorkspaceSandbox;
use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope};

use crate::checkpoint::{MAX_CHECKPOINT_FILE_BYTES, render_unified_diff};
use crate::conversation_workspace::{load_workspace, open_worktree};
use crate::{ConversationWorkspaces, HarnessError, sent_message};

const MAX_WORKTREE_DIFF_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeScope {
    Conversation,
    /// The newest turn, even when it changed nothing.
    LastTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationChange {
    pub kind: ChangeKind,
    pub added_lines: usize,
    pub removed_lines: usize,
    /// Another conversation in the same directory changed the file too, so lines may be mixed.
    pub shared: bool,
    /// The file differs from the last commit. Always false outside a repository.
    pub uncommitted: bool,
    pub diff: DiffFile,
}

/// Changes from the content before the first touch to the current file. Edits made by hand after
/// that first touch are included, because the directory does not tell them apart. In a worktree of
/// its own, a conversation accounts for everything that differs from the commit it started from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationChanges {
    pub files: Vec<ConversationChange>,
    /// Some files were too large or too many to follow, so changes may be missing.
    pub incomplete: bool,
}

/// A line of a change as someone saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineAnchor {
    pub path: String,
    /// In the old file for a removed line, otherwise in the new one.
    pub line: u32,
    pub removed: bool,
    pub text: String,
    /// The lines around it where they were shown, to tell repeated lines apart.
    pub before: Option<String>,
    pub after: Option<String>,
}

impl ConversationWorkspaces {
    pub fn conversation_changes(
        &self,
        conversation: &ConversationId,
        scope: ChangeScope,
    ) -> Result<ConversationChanges, HarnessError> {
        let Some(session_id) = self.bound_session(conversation)? else {
            return Ok(ConversationChanges::default());
        };
        if scope == ChangeScope::Conversation
            && let ConversationWorkspace::Worktree(worktree) =
                load_workspace(&self.store, conversation)?
        {
            return worktree_changes(&worktree);
        }
        let engine = &self.engine;
        let sandbox = engine.resolve_workspace_sandbox(Some(&session_id))?;
        let turn = match scope {
            ChangeScope::Conversation => None,
            ChangeScope::LastTurn => {
                let Some(turn) = self.latest_conversation_turn(conversation)? else {
                    return Ok(ConversationChanges::default());
                };
                Some(turn)
            }
        };
        let store = engine.checkpoint_store();
        let (touches, mut incomplete) = store.first_touches(&session_id, turn.as_deref())?;

        let mut files = Vec::new();
        let mut first_touch_at = BTreeMap::new();
        for (path, touch) in touches {
            let after = match read_current(&sandbox, &path) {
                Ok(after) => after,
                Err(_) => {
                    incomplete = true;
                    continue;
                }
            };
            if touch.before == after {
                continue;
            }
            let kind = match (&touch.before, &after) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Deleted,
                _ => ChangeKind::Modified,
            };
            let diff = diff_file(&path, touch.before.as_deref(), after.as_deref());
            first_touch_at.insert(path, touch.at_unix_ms);
            files.push(change(kind, diff));
        }

        // Files a command generated under an ignored path are not the result of the conversation.
        let created = files
            .iter()
            .filter(|file| file.kind == ChangeKind::Added)
            .map(|file| file.diff.path.as_str());
        let ignored = git_ignored_paths(&sandbox, created).unwrap_or_default();
        files.retain(|file| !ignored.contains(&file.diff.path));

        let shared =
            self.changed_elsewhere(conversation, &session_id, &sandbox, &first_touch_at)?;
        for file in &mut files {
            file.shared = shared.contains(&file.diff.path);
        }
        mark_uncommitted(
            &mut files,
            &git_uncommitted_paths(&sandbox).unwrap_or_default(),
        );
        Ok(ConversationChanges { files, incomplete })
    }

    /// The turn [`ChangeScope::LastTurn`] covers.
    pub fn latest_conversation_turn(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<String>, HarnessError> {
        let Some(session_id) = self.bound_session(conversation)? else {
            return Ok(None);
        };
        let events = self.engine.get_session(&session_id)?.events;
        Ok(events.iter().rev().find_map(turn_of).map(str::to_owned))
    }

    /// The turns that messages of the user began, oldest first.
    pub fn user_turns(&self, conversation: &ConversationId) -> Result<Vec<String>, HarnessError> {
        let Some(session_id) = self.bound_session(conversation)? else {
            return Ok(Vec::new());
        };
        let events = self.engine.get_session(&session_id)?.events;
        let of_user = events
            .into_iter()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::UserMessage { turn_id, .. } => Some(turn_id),
                _ => None,
            });
        Ok(of_user.collect())
    }

    /// Whether the message of this name is part of the conversation. Other turns than the one that it
    /// began may have answered it.
    pub fn has_message(
        &self,
        conversation: &ConversationId,
        id: &str,
    ) -> Result<bool, HarnessError> {
        let Some(session_id) = self.bound_session(conversation)? else {
            return Ok(false);
        };
        let session = self.engine.get_session(&session_id)?;
        Ok(sent_message::has_message(&session, id))
    }

    /// Every turn of the conversation, oldest first.
    pub(crate) fn conversation_turns(
        &self,
        conversation: &ConversationId,
    ) -> Result<Vec<String>, HarnessError> {
        let Some(session_id) = self.bound_session(conversation)? else {
            return Ok(Vec::new());
        };
        let events = self.engine.get_session(&session_id)?.events;
        let mut turns: Vec<String> = Vec::new();
        for turn in events.iter().filter_map(turn_of) {
            if !turns.iter().any(|seen| seen == turn) {
                turns.push(turn.to_owned());
            }
        }
        Ok(turns)
    }

    /// The current line number of each anchor. When its text or the lines around it do not single
    /// out one line, the answer is `None` rather than a guess.
    pub fn locate_lines(
        &self,
        conversation: &ConversationId,
        anchors: &[LineAnchor],
    ) -> Result<Vec<Option<u32>>, HarnessError> {
        let session_id = self.bound_session(conversation)?;
        let sandbox = self
            .engine
            .resolve_workspace_sandbox(session_id.as_deref())?;
        // Old line numbers differ between the two scopes, and the anchor may stem from either.
        let old_sides = if anchors.iter().any(|anchor| anchor.removed) {
            [ChangeScope::Conversation, ChangeScope::LastTurn]
                .into_iter()
                .map(|scope| self.conversation_changes(conversation, scope))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        Ok(anchors
            .iter()
            .map(|anchor| {
                if anchor.removed {
                    let sides: Vec<Vec<(u32, &str)>> = old_sides
                        .iter()
                        .map(|changes| removed_lines(changes, &anchor.path))
                        .collect();
                    return sides
                        .iter()
                        .find(|lines| lines.contains(&(anchor.line, anchor.text.as_str())))
                        .map(|_| anchor.line)
                        .or_else(|| sides.iter().find_map(|lines| find_line(lines, anchor)));
                }
                let content = read_current(&sandbox, &anchor.path).ok()??;
                let content = String::from_utf8_lossy(&content);
                let lines: Vec<(u32, &str)> = (1..).zip(content.lines()).collect();
                find_line(&lines, anchor)
            })
            .collect())
    }

    /// Commits `paths` in the directory `conversation` works in and leaves other changes alone.
    pub fn commit_conversation_files(
        &self,
        conversation: &ConversationId,
        paths: &[String],
        message: &str,
    ) -> Result<GitCommitResult, HarnessError> {
        let session_id = self.bound_session(conversation)?;
        let sandbox = self
            .engine
            .resolve_workspace_sandbox(session_id.as_deref())?;
        git_commit_paths(&sandbox, paths, message)
            .map_err(|error| HarnessError::Agent(error.to_string()))
    }

    fn bound_session(&self, conversation: &ConversationId) -> Result<Option<String>, HarnessError> {
        Ok(self
            .store
            .list_bindings_for_conversation(conversation)?
            .first()
            .map(|binding| binding.agent_session.as_str().to_owned()))
    }

    /// Paths of `first_touch_at` that another conversation in `sandbox` recorded since then.
    fn changed_elsewhere(
        &self,
        conversation: &ConversationId,
        own_session: &str,
        sandbox: &WorkspaceSandbox,
        first_touch_at: &BTreeMap<String, u64>,
    ) -> Result<BTreeSet<String>, HarnessError> {
        let mut shared = BTreeSet::new();
        let Some(&since) = first_touch_at.values().min() else {
            return Ok(shared);
        };
        let engine = &self.engine;
        let store = engine.checkpoint_store();
        // A forked conversation starts with copies of these turns.
        let own_turns = store.touched_since(own_session, 0)?;
        for other in self.store.list_conversations()? {
            if other.id == *conversation {
                continue;
            }
            let Some(session) = self.bound_session(&other.id)? else {
                continue;
            };
            let touched = store.touched_since(&session, since)?;
            if touched.is_empty()
                || !engine
                    .resolve_workspace_sandbox(Some(&session))
                    .is_ok_and(|resolved| resolved.root() == sandbox.root())
            {
                continue;
            }
            for (turn, files) in touched {
                if !own_turns.contains_key(&turn) {
                    shared.extend(
                        files
                            .into_iter()
                            .filter(|path| first_touch_at.contains_key(path)),
                    );
                }
            }
        }
        Ok(shared)
    }
}

fn worktree_changes(worktree: &ConversationWorktree) -> Result<ConversationChanges, HarnessError> {
    let sandbox = open_worktree(worktree)?;
    let tracked = git_diff_since(&sandbox, &worktree.base_commit, MAX_WORKTREE_DIFF_BYTES)?;
    let mut incomplete = tracked.truncated;
    let mut files: Vec<ConversationChange> = tracked
        .files
        .into_iter()
        .map(|diff| {
            let kind = match (&diff.old_path, &diff.new_path) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Deleted,
                _ => ChangeKind::Modified,
            };
            change(kind, diff)
        })
        .collect();
    let status = git_uncommitted_paths(&sandbox)?;
    for path in &status.untracked {
        match read_current(&sandbox, path) {
            Ok(Some(after)) => {
                let diff = diff_file(path, None, Some(&after));
                files.push(change(ChangeKind::Added, diff));
            }
            Ok(None) => {}
            Err(_) => incomplete = true,
        }
    }
    files.sort_by(|a, b| a.diff.path.cmp(&b.diff.path));
    mark_uncommitted(&mut files, &status);
    Ok(ConversationChanges { files, incomplete })
}

fn change(kind: ChangeKind, diff: DiffFile) -> ConversationChange {
    let count = |wanted: fn(&DiffLine) -> bool| {
        diff.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| wanted(line))
            .count()
    };
    ConversationChange {
        kind,
        added_lines: count(|line| matches!(line, DiffLine::Added(_))),
        removed_lines: count(|line| matches!(line, DiffLine::Removed(_))),
        shared: false,
        uncommitted: false,
        diff,
    }
}

fn mark_uncommitted(files: &mut [ConversationChange], status: &UncommittedPaths) {
    for file in files {
        let path = &file.diff.path;
        file.uncommitted = status.tracked.contains(path) || status.untracked.contains(path);
    }
}

fn removed_lines<'a>(changes: &'a ConversationChanges, path: &str) -> Vec<(u32, &'a str)> {
    let mut removed = Vec::new();
    let file = changes.files.iter().find(|file| file.diff.path == path);
    for hunk in file.iter().flat_map(|file| &file.diff.hunks) {
        let mut number = hunk.old_start as u32;
        for line in &hunk.lines {
            match line {
                DiffLine::Added(_) => continue,
                DiffLine::Removed(text) => removed.push((number, text.as_str())),
                DiffLine::Context(_) => {}
            }
            number += 1;
        }
    }
    removed
}

fn find_line(lines: &[(u32, &str)], anchor: &LineAnchor) -> Option<u32> {
    let same_text: Vec<usize> = (0..lines.len())
        .filter(|&at| lines[at].1 == anchor.text)
        .collect();
    let number = |at: usize| lines[at].0;
    let only = |found: &[usize]| match found {
        [at] => Some(number(*at)),
        _ => None,
    };
    if anchor.before.is_none() && anchor.after.is_none() {
        return same_text
            .iter()
            .map(|&at| number(at))
            .find(|found| *found == anchor.line)
            .or_else(|| only(&same_text).filter(|_| !anchor.text.trim().is_empty()));
    }
    let fits = |expected: &Option<String>, at: Option<usize>| {
        expected.as_deref().is_none_or(|text| {
            at.and_then(|at| lines.get(at))
                .is_some_and(|line| line.1 == text)
        })
    };
    let around: Vec<usize> = same_text
        .iter()
        .copied()
        .filter(|&at| fits(&anchor.before, at.checked_sub(1)) && fits(&anchor.after, Some(at + 1)))
        .collect();
    around
        .iter()
        .map(|&at| number(at))
        .find(|found| *found == anchor.line)
        .or_else(|| only(&around))
        .or_else(|| only(&same_text).filter(|_| !anchor.text.trim().is_empty()))
}

fn turn_of(envelope: &AgentEventEnvelope) -> Option<&str> {
    match &envelope.event {
        AgentEvent::UserMessage { turn_id, .. } | AgentEvent::TurnState { turn_id, .. } => {
            Some(turn_id)
        }
        _ => envelope.meta.turn_id.as_deref(),
    }
}

/// `None` when the file does not exist.
pub(crate) fn read_current(
    sandbox: &WorkspaceSandbox,
    path: &str,
) -> Result<Option<Vec<u8>>, HarnessError> {
    let target = sandbox.root().join(path);
    match fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_CHECKPOINT_FILE_BYTES => {
            return Err(HarnessError::Agent(format!("`{path}` cannot be compared")));
        }
        Ok(_) => {}
    }
    let target = sandbox
        .resolve_existing(path)
        .map_err(|error| HarnessError::Agent(error.to_string()))?;
    Ok(Some(fs::read(target)?))
}

fn diff_file(path: &str, before: Option<&[u8]>, after: Option<&[u8]>) -> DiffFile {
    parse_unified_diff(&render_unified_diff(path, before, after))
        .into_iter()
        .next()
        .map_or_else(
            || DiffFile {
                old_path: before.map(|_| path.to_owned()),
                new_path: after.map(|_| path.to_owned()),
                path: path.to_owned(),
                is_binary: false,
                hunks: Vec::new(),
            },
            |file| DiffFile {
                path: path.to_owned(),
                ..file
            },
        )
}
