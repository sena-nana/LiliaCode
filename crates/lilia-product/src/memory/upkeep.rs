//! What the user may want to tidy up among the memories. These are guesses made without a model,
//! and nothing is changed by them.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use lilia_contracts::{MemoryId, MemoryState, ProductMemory};

use super::likeness::{Compared, MemoryLikeness};
use super::place_of;

/// How long a memory has to be without use before it is offered for tidying.
pub const MEMORY_UNUSED_DAYS: i64 = 90;
/// Of more memories only the last changed ones are compared.
pub const MEMORIES_COMPARED: usize = 1_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryPair {
    /// The one that was changed last.
    pub newer: MemoryId,
    pub older: MemoryId,
    pub likeness: MemoryLikeness,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryPairs {
    /// Those with the last changed memories first. If many are alike, each is the older one of at
    /// most one pair of duplicates and one of opposites.
    pub items: Vec<MemoryPair>,
    /// There were too many memories to compare them all.
    pub is_partial: bool,
}

/// Active memories of the same place that seem to say the same or the opposite. `None` once
/// `is_cancelled` says so.
pub fn memory_pairs(
    memories: &[ProductMemory],
    is_cancelled: impl Fn() -> bool,
) -> Option<MemoryPairs> {
    let mut active: Vec<_> = memories
        .iter()
        .filter(|memory| memory.state == MemoryState::Active)
        .collect();
    active.sort_by_key(|memory| Reverse(memory.updated_at));
    let is_partial = active.len() > MEMORIES_COMPARED;
    active.truncate(MEMORIES_COMPARED);
    let mut words = HashMap::new();
    let compared: Vec<_> = active
        .iter()
        .map(|memory| Compared::new(&memory.content, &mut words))
        .collect();
    let mut items = Vec::new();
    let mut paired = HashSet::new();
    for (at, newer) in active.iter().enumerate() {
        if is_cancelled() {
            return None;
        }
        for (other, older) in active.iter().enumerate().skip(at + 1) {
            if place_of(newer) != place_of(older) || are_kept_apart(newer, older) {
                continue;
            }
            let Some(likeness) = compared[at].likeness(&compared[other]) else {
                continue;
            };
            if paired.insert((other, likeness)) {
                items.push(MemoryPair {
                    newer: newer.id.clone(),
                    older: older.id.clone(),
                    likeness,
                });
            }
        }
    }
    Some(MemoryPairs { items, is_partial })
}

/// Whether the user said that they are no duplicates.
pub fn are_kept_apart(a: &ProductMemory, b: &ProductMemory) -> bool {
    a.kept_apart.contains(&b.id) || b.kept_apart.contains(&a.id)
}

/// Whether the use of a memory tells anything about it: the user wants the others to be provided
/// with every message or not at all.
fn is_judged_by_use(memory: &ProductMemory) -> bool {
    memory.state == MemoryState::Active && !memory.always
}

fn is_long_ago(at: i64, now: i64) -> bool {
    now - at >= MEMORY_UNUSED_DAYS * DAY_MS
}

/// Whether the memory was not provided to the agent for so long that the user may not need it.
pub fn is_memory_unused(memory: &ProductMemory, now: i64) -> bool {
    is_judged_by_use(memory)
        && [
            Some(memory.counted_since),
            memory.last_provided_at,
            memory.kept_at,
        ]
        .into_iter()
        .flatten()
        .all(|at| is_long_ago(at, now))
}

/// Since when the use is counted, if that is too short to know of any memory that it is not used.
pub fn memory_use_unknown_since(memories: &[ProductMemory], now: i64) -> Option<i64> {
    let judged = memories.iter().filter(|memory| is_judged_by_use(memory));
    let since = judged.map(|memory| memory.counted_since).min();
    since.filter(|since| !is_long_ago(*since, now))
}
