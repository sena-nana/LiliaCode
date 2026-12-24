//! Finds text in the messages of all conversations.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lilia_contracts::{ConversationId, ProjectArchiveState};
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::AgentSession;
use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::engine::LiliaAgentEngine;
use crate::runtime::LiliaHarnessRuntime;
use crate::session_store::SessionSince;
use crate::{HarnessError, LiliaTrajectoryView, project_trajectory_to_timeline_events};

/// Threads that read logs at the same time.
const MOST_WORKERS: usize = 4;

/// Text to look for, whatever its case.
#[derive(Clone, Debug)]
pub struct TextQuery(Regex);

/// The line around a match, cut off with `…` where it goes on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Excerpt {
    pub before: String,
    pub found: String,
    pub after: String,
}

impl TextQuery {
    /// `None` if there is nothing to look for.
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        // Only fails for a text of megabytes.
        let query = RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build();
        query.ok().map(Self)
    }

    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        self.0.find(text).map(|found| found.range())
    }

    pub fn matches(&self, text: &str) -> bool {
        self.0.is_match(text)
    }

    /// With at most so many characters around the first match.
    pub fn excerpt(&self, text: &str, before: usize, after: usize) -> Option<Excerpt> {
        let found = self.find(text)?;
        let line_start = text[..found.start].rfind('\n').map_or(0, |at| at + 1);
        let line_end = text[found.end..]
            .find('\n')
            .map_or(text.len(), |at| found.end + at);
        let head = text[line_start..found.start].trim_start();
        let tail = text[found.end..line_end].trim_end();
        let head = match head.char_indices().rev().nth(before) {
            Some((at, cut)) => format!("…{}", &head[at + cut.len_utf8()..]),
            None => head.to_owned(),
        };
        let tail = match tail.char_indices().nth(after) {
            Some((at, _)) => format!("{}…", &tail[..at]),
            None => tail.to_owned(),
        };
        Some(Excerpt {
            before: head,
            found: text[found].to_owned(),
            after: tail,
        })
    }
}

#[derive(Debug)]
struct Message {
    /// The id of the message in the timeline.
    id: String,
    from_user: bool,
    text: String,
}

/// The messages of one conversation that contain the text, oldest first.
#[derive(Clone, Debug)]
pub struct FoundMessages {
    messages: Arc<[Message]>,
    found: Arc<[usize]>,
    query: TextQuery,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FoundMessage {
    /// The id of the message in the timeline.
    pub id: String,
    pub from_user: bool,
    pub excerpt: Excerpt,
}

impl PartialEq for FoundMessages {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.messages, &other.messages)
            && self.found == other.found
            && self.query.0.as_str() == other.query.0.as_str()
    }
}

impl Eq for FoundMessages {}

impl FoundMessages {
    pub fn count(&self) -> usize {
        self.found.len()
    }

    /// The first `count` of them, each with so many characters around the match.
    pub fn first(&self, count: usize, before: usize, after: usize) -> Vec<FoundMessage> {
        let messages = self.found.iter().take(count).map(|at| &self.messages[*at]);
        messages
            .filter_map(|message| {
                Some(FoundMessage {
                    id: message.id.clone(),
                    from_user: message.from_user,
                    excerpt: self.query.excerpt(&message.text, before, after)?,
                })
            })
            .collect()
    }
}

/// Searches what the timelines of all conversations show of the user's messages and the replies.
#[derive(Clone)]
struct ReadLog {
    /// Of its last event then.
    sequence: i64,
    messages: Arc<[Message]>,
}

/// Keeps the text it read: a later search reads only the logs that grew. Drop it to free that.
///
/// Not for the UI thread: the first search reads every log.
pub struct MessageSearch {
    store: Arc<SqliteProductStore>,
    engine: Arc<LiliaAgentEngine>,
    read: Mutex<HashMap<String, ReadLog>>,
}

impl MessageSearch {
    /// By conversation, without the archived ones and those of archived projects. A conversation
    /// that cannot be read is left out. `None` as soon as `is_wanted` says no.
    pub fn search(
        &self,
        query: &TextQuery,
        is_wanted: impl Fn() -> bool + Sync,
    ) -> Result<Option<BTreeMap<String, FoundMessages>>, HarnessError> {
        let archived: HashSet<_> = self
            .store
            .list_projects()?
            .into_iter()
            .filter(|project| project.archive == ProjectArchiveState::Archived)
            .map(|project| project.id)
            .collect();
        let mut sessions: HashMap<ConversationId, String> = HashMap::new();
        for binding in self.store.list_all_bindings()? {
            sessions
                .entry(binding.conversation_id)
                .or_insert_with(|| binding.agent_session.as_str().to_owned());
        }
        let wanted: Vec<(ConversationId, String)> = self
            .store
            .list_conversations()?
            .into_iter()
            .filter(|conversation| {
                !conversation.archived && !archived.contains(&conversation.project_id)
            })
            .filter_map(|conversation| {
                let session = sessions.remove(&conversation.id)?;
                Some((conversation.id, session))
            })
            .collect();

        let next = AtomicUsize::new(0);
        let search_some = || {
            let mut hits = Vec::new();
            while let Some((id, session)) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                if !is_wanted() {
                    return None;
                }
                let Ok(messages) = self.messages(session) else {
                    continue;
                };
                let found: Arc<[usize]> = messages
                    .iter()
                    .enumerate()
                    .filter(|(_, message)| query.matches(&message.text))
                    .map(|(at, _)| at)
                    .collect();
                if !found.is_empty() {
                    let query = query.clone();
                    let found = FoundMessages {
                        messages,
                        found,
                        query,
                    };
                    hits.push((id.as_str().to_owned(), found));
                }
            }
            Some(hits)
        };
        let workers = std::thread::available_parallelism().map_or(1, |count| count.get());
        let parts: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..workers.min(MOST_WORKERS))
                .map(|_| scope.spawn(search_some))
                .collect();
            let parts = workers.into_iter().map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            });
            parts.collect()
        });
        // One that stopped leaves the answer incomplete.
        let hits: Option<Vec<_>> = parts.into_iter().collect();
        Ok(hits.map(|hits| hits.into_iter().flatten().collect()))
    }

    fn messages(&self, session_id: &str) -> Result<Arc<[Message]>, HarnessError> {
        let read = || self.read.lock().unwrap_or_else(PoisonError::into_inner);
        let known = read().get(session_id).cloned();
        let sequence = known.as_ref().map(|log| log.sequence);
        let persistence = self.engine.persistence();
        match persistence.session_after(session_id, sequence)? {
            SessionSince::Missing => Ok(Arc::default()),
            SessionSince::Same => Ok(known.map(|log| log.messages).unwrap_or_default()),
            SessionSince::Changed { sequence, session } => {
                let messages = shown_messages(&session)?;
                let log = ReadLog {
                    sequence,
                    messages: Arc::clone(&messages),
                };
                read().insert(session_id.to_owned(), log);
                Ok(messages)
            }
        }
    }
}

/// Goes through the timeline, so that the ids and the texts are those it shows.
fn shown_messages(session: &AgentSession) -> Result<Arc<[Message]>, HarnessError> {
    let trajectory = LiliaTrajectoryView::from_events(&session.session_id, &session.events);
    let events = project_trajectory_to_timeline_events(
        &ConversationId::new("search")?,
        &lilia_contracts::AgentSessionRef::new(session.session_id.clone())?,
        &session.messages,
        Some(&trajectory),
    );
    Ok(events
        .into_iter()
        .filter_map(|mut event| {
            let from_user = match event.kind.as_str() {
                "user_message" => true,
                "assistant_message" => false,
                _ => return None,
            };
            match event.payload.get_mut("markdown").map(Value::take) {
                Some(Value::String(text)) => Some(Message {
                    id: event.id.as_str().to_owned(),
                    from_user,
                    text,
                }),
                _ => None,
            }
        })
        .collect())
}

impl LiliaHarnessRuntime {
    pub fn message_search(&self) -> MessageSearch {
        MessageSearch {
            store: self.shared_product_store(),
            engine: self.shared_engine(),
            read: Mutex::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_cut_out_of_the_line_of_the_match() {
        let query = TextQuery::new(" Lock ").unwrap();
        let text = "上一行\n  一二三四五LOCK六七八九十  \n下一行 lock";
        assert_eq!(
            query.excerpt(text, 3, 2).unwrap(),
            Excerpt {
                before: "…三四五".into(),
                found: "LOCK".into(),
                after: "六七…".into(),
            }
        );
        assert_eq!(
            query.excerpt(text, 5, 5).unwrap(),
            Excerpt {
                before: "一二三四五".into(),
                found: "LOCK".into(),
                after: "六七八九十".into(),
            }
        );
        assert!(TextQuery::new("a.c").unwrap().find("abc").is_none());
        assert!(TextQuery::new("  ").is_none());
    }
}
