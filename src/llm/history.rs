use std::collections::{BTreeMap, BTreeSet};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::ids::{AccountId, NpcId};

use super::error::LlmError;

/// Identifies one NPC/player conversation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ConversationKey {
    pub npc: NpcId,
    pub account: AccountId,
}

impl ConversationKey {
    pub fn new(npc: impl Into<NpcId>, account: impl Into<AccountId>) -> Self {
        Self {
            npc: npc.into(),
            account: account.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmTurn {
    pub role: LlmRole,
    pub content: String,
}

impl LlmTurn {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: LlmRole::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: LlmRole::Assistant,
            content: content.into(),
        }
    }
}

/// Selects between runtime-managed history and caller-provided history.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LlmHistory {
    /// Stored per `(npc, account)` in the runtime and updated after each turn.
    #[default]
    Managed,
    /// Used only for this request; never read from or written to the store.
    Explicit(Vec<LlmTurn>),
}

/// In-memory conversation store with in-flight reservations and LRU eviction.
pub(crate) struct HistoryStore {
    inner: Mutex<Inner>,
    max_conversations: usize,
}

#[derive(Default)]
struct Inner {
    conversations: BTreeMap<ConversationKey, Entry>,
    in_flight: BTreeSet<ConversationKey>,
    tick: u64,
}

struct Entry {
    turns: Vec<LlmTurn>,
    last_used: u64,
}

pub(crate) struct HistoryGuard<'a> {
    store: &'a HistoryStore,
    key: ConversationKey,
}

impl Drop for HistoryGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.store.inner.lock();
        inner.in_flight.remove(&self.key);
        let tick = inner.tick;
        inner.tick = inner.tick.wrapping_add(1);
        if let Some(entry) = inner.conversations.get_mut(&self.key) {
            entry.last_used = tick;
        }
    }
}

impl HistoryStore {
    pub(crate) fn new(max_conversations: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            max_conversations,
        }
    }

    /// Reserve a conversation for a turn. The reservation is released when the
    /// returned guard is dropped, including on error or cancellation.
    pub(crate) fn reserve(&self, key: ConversationKey) -> Result<HistoryGuard<'_>, LlmError> {
        let mut inner = self.inner.lock();
        if inner.in_flight.contains(&key) {
            return Err(LlmError::ConversationBusy(key));
        }
        inner.in_flight.insert(key.clone());
        Ok(HistoryGuard { store: self, key })
    }

    pub(crate) fn get(&self, key: &ConversationKey, window: usize) -> Vec<LlmTurn> {
        let inner = self.inner.lock();
        let Some(entry) = inner.conversations.get(key) else {
            return Vec::new();
        };
        let start = entry.turns.len().saturating_sub(window);
        trim_turns(entry.turns[start..].to_vec(), window, usize::MAX)
    }

    pub(crate) fn commit(
        &self,
        key: &ConversationKey,
        turns: Vec<LlmTurn>,
        max_messages: usize,
        max_chars: usize,
    ) {
        let mut inner = self.inner.lock();
        let tick = inner.tick;
        inner.tick = inner.tick.wrapping_add(1);
        {
            let entry = inner.conversations.entry(key.clone()).or_insert(Entry {
                turns: Vec::new(),
                last_used: 0,
            });
            entry.turns.extend(turns);
            entry.turns = trim_turns(std::mem::take(&mut entry.turns), max_messages, max_chars);
            entry.last_used = tick;
        }
        evict(&mut inner, self.max_conversations);
    }

    pub(crate) fn clear(&self, key: &ConversationKey) -> bool {
        self.inner.lock().conversations.remove(key).is_some()
    }

    pub(crate) fn clear_all(&self) {
        self.inner.lock().conversations.clear();
    }

    pub(crate) fn clear_npc(&self, npc: &NpcId) {
        self.inner
            .lock()
            .conversations
            .retain(|key, _| &key.npc != npc);
    }

    pub(crate) fn len(&self) -> usize {
        self.inner.lock().conversations.len()
    }
}

fn evict(inner: &mut Inner, max_conversations: usize) {
    while inner.conversations.len() > max_conversations {
        let victim = inner
            .conversations
            .iter()
            .filter(|(key, _)| !inner.in_flight.contains(*key))
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone());
        match victim {
            Some(key) => {
                inner.conversations.remove(&key);
            }
            None => break,
        }
    }
}

fn trim_turns(mut turns: Vec<LlmTurn>, max_messages: usize, max_chars: usize) -> Vec<LlmTurn> {
    let mut chars: usize = turns.iter().map(|turn| turn.content.chars().count()).sum();
    while turns.len() > max_messages || chars > max_chars {
        if turns.is_empty() {
            break;
        }
        let removed = turns.remove(0);
        chars = chars.saturating_sub(removed.content.chars().count());
    }
    while turns
        .first()
        .is_some_and(|turn| turn.role == LlmRole::Assistant)
    {
        turns.remove(0);
    }
    turns
}

/// Trim caller-provided history to the same limits as managed history.
pub(crate) fn trim_explicit(
    turns: Vec<LlmTurn>,
    max_messages: usize,
    max_chars: usize,
) -> Vec<LlmTurn> {
    trim_turns(turns, max_messages, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(account: &str) -> ConversationKey {
        ConversationKey::new("bot", account)
    }

    #[test]
    fn reservation_is_exclusive() {
        let store = HistoryStore::new(8);
        let guard = store.reserve(key("alice")).unwrap();
        assert!(matches!(
            store.reserve(key("alice")),
            Err(LlmError::ConversationBusy(_))
        ));
        drop(guard);
        assert!(store.reserve(key("alice")).is_ok());
    }

    #[test]
    fn commit_trims_oldest_and_leading_assistant() {
        let store = HistoryStore::new(8);
        let k = key("alice");
        let _guard = store.reserve(k.clone()).unwrap();
        store.commit(
            &k,
            vec![
                LlmTurn::assistant("old"),
                LlmTurn::user("u1"),
                LlmTurn::assistant("a1"),
                LlmTurn::user("u2"),
            ],
            2,
            1_000,
        );
        let history = store.get(&k, 10);
        assert_eq!(history, vec![LlmTurn::user("u2")]);
    }

    #[test]
    fn evicts_least_recently_used_conversation() {
        let store = HistoryStore::new(1);
        let first = key("alice");
        let second = key("bob");
        store.commit(&first, vec![LlmTurn::user("a")], 10, 100);
        store.commit(&second, vec![LlmTurn::user("b")], 10, 100);
        assert!(store.get(&first, 10).is_empty());
        assert_eq!(store.get(&second, 10), vec![LlmTurn::user("b")]);
    }
}
