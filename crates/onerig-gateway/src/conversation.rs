//! Conversations and the member each one stays on (design section 4.2).
//!
//! A conversation is one harness session talking to one group: Claude Code
//! sends the same `metadata.user_id` for a whole session, Codex a
//! `prompt_cache_key` (or a `session_id` header), and when neither is there
//! the identity is a SHA-256 of the system text and the first user message.
//! The gateway keeps the member that answered its last request in memory,
//! per group and conversation, so the vendor's prompt cache keeps paying
//! off. The map holds at most [`MAX_CONVERSATIONS`] entries, forgets an
//! entry unused for [`UNUSED_MS`], and a restart loses it (which only costs
//! one cache miss per conversation).

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::config::Api;
use crate::state::MemberId;
use crate::verdict::header_value;

/// The most conversations the map keeps.
pub const MAX_CONVERSATIONS: usize = 10_000;

/// How long an entry may go unused before it is dropped.
pub const UNUSED_MS: u64 = 24 * 60 * 60 * 1000;

/// The body fields a conversation needs, each kept borrowed and parsed on
/// its own, so a field of an unexpected type only counts as missing.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(default, borrow)]
    metadata: Option<&'a RawValue>,
    #[serde(default, borrow)]
    system: Option<&'a RawValue>,
    #[serde(default, borrow)]
    instructions: Option<&'a RawValue>,
    #[serde(default, borrow)]
    messages: Option<&'a RawValue>,
    #[serde(default, borrow)]
    input: Option<&'a RawValue>,
    #[serde(default, borrow)]
    prompt_cache_key: Option<&'a RawValue>,
}

/// One message of `messages` or `input`: its role and its raw content.
#[derive(Deserialize)]
struct Message<'a> {
    #[serde(default)]
    role: Option<String>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
}

/// One block of a content array: the `text` a text block carries.
#[derive(Deserialize)]
struct Block<'a> {
    #[serde(default, borrow)]
    text: Option<&'a RawValue>,
}

/// The conversation a request belongs to (design section 4.2).
pub fn key(api: Api, headers: &[(String, String)], body: &[u8]) -> String {
    let Ok(envelope) = serde_json::from_slice::<Envelope<'_>>(body) else {
        return hashed("", "");
    };
    match api {
        Api::Messages => {
            if let Some(user_id) = envelope.metadata.and_then(metadata_user_id) {
                return format!("user:{user_id}");
            }
            hashed(
                &envelope.system.map(content_text).unwrap_or_default(),
                &first_message_text(envelope.messages, &["user"]),
            )
        }
        Api::Responses => {
            if let Some(cache_key) = envelope.prompt_cache_key.and_then(string_value) {
                return format!("cache:{cache_key}");
            }
            if let Some(session) = header_value(headers, "session_id") {
                return format!("session:{session}");
            }
            hashed(
                &envelope.instructions.map(content_text).unwrap_or_default(),
                &first_input_text(envelope.input),
            )
        }
        Api::Chat => hashed(
            &first_message_text(envelope.messages, &["system", "developer"]),
            &first_message_text(envelope.messages, &["user"]),
        ),
    }
}

/// The `metadata.user_id` of a Messages body, when it is a string.
fn metadata_user_id(metadata: &RawValue) -> Option<String> {
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(default)]
        user_id: Option<String>,
    }
    serde_json::from_str::<Metadata>(metadata.get())
        .ok()?
        .user_id
}

/// A JSON string value; anything else is missing.
fn string_value(raw: &RawValue) -> Option<String> {
    serde_json::from_str::<String>(raw.get()).ok()
}

/// The text of a content value (design section 4.2): a string is itself, an
/// array concatenates its string elements and its blocks' string `text`, and
/// anything else is empty.
fn content_text(raw: &RawValue) -> String {
    match first_byte(raw) {
        b'"' => string_value(raw).unwrap_or_default(),
        b'[' => serde_json::from_str::<Vec<&RawValue>>(raw.get())
            .unwrap_or_default()
            .iter()
            .map(|element| element_text(element))
            .collect(),
        _ => String::new(),
    }
}

/// The text of one element of a content array: the string itself, or a
/// block's string `text`.
fn element_text(raw: &RawValue) -> String {
    match first_byte(raw) {
        b'"' => string_value(raw).unwrap_or_default(),
        b'{' => serde_json::from_str::<Block<'_>>(raw.get())
            .ok()
            .and_then(|block| block.text)
            .and_then(string_value)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The first byte of a raw JSON value, past whitespace.
fn first_byte(raw: &RawValue) -> u8 {
    raw.get()
        .trim_start()
        .as_bytes()
        .first()
        .copied()
        .unwrap_or(0)
}

/// The content text of the first item of `messages` whose role is one of
/// `roles`, parsed one item at a time so one bad item does not lose the
/// rest.
fn first_message_text(list: Option<&RawValue>, roles: &[&str]) -> String {
    let Some(list) = list else {
        return String::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(list.get()) else {
        return String::new();
    };
    for item in items {
        let Ok(message) = serde_json::from_str::<Message<'_>>(item.get()) else {
            continue;
        };
        let wanted = message
            .role
            .as_deref()
            .is_some_and(|role| roles.contains(&role));
        if wanted {
            return message.content.map(content_text).unwrap_or_default();
        }
    }
    String::new()
}

/// The first user text of a Responses `input`: a plain string is itself, an
/// array gives the first user message's content.
fn first_input_text(input: Option<&RawValue>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    if first_byte(input) == b'"' {
        return string_value(input).unwrap_or_default();
    }
    first_message_text(Some(input), &["user"])
}

/// `hash:` plus the first 16 bytes of the SHA-256 of the system text, a zero
/// byte and the first user text.
fn hashed(system: &str, user: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(system.as_bytes());
    hasher.update([0u8]);
    hasher.update(user.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(5 + 32);
    out.push_str("hash:");
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The member each conversation stayed on, and when it was last used, in
/// memory only (a restart forgets it).
#[derive(Debug, Default)]
pub struct Conversations {
    entries: HashMap<(String, String), Entry>,
}

#[derive(Debug)]
struct Entry {
    member: MemberId,
    last_used_ms: u64,
}

impl Conversations {
    /// The member of this conversation, or None when it is absent or has
    /// not been used for [`UNUSED_MS`]; a hit refreshes its time.
    pub fn member(&mut self, group: &str, conversation: &str, now_ms: u64) -> Option<MemberId> {
        let key = (group.to_string(), conversation.to_string());
        let entry = self.entries.get_mut(&key)?;
        if now_ms.saturating_sub(entry.last_used_ms) >= UNUSED_MS {
            self.entries.remove(&key);
            return None;
        }
        entry.last_used_ms = now_ms;
        Some(entry.member.clone())
    }

    /// Sets the member of this conversation, keeping the map bounded.
    pub fn record(&mut self, group: &str, conversation: &str, member: MemberId, now_ms: u64) {
        self.entries.insert(
            (group.to_string(), conversation.to_string()),
            Entry {
                member,
                last_used_ms: now_ms,
            },
        );
        if self.entries.len() <= MAX_CONVERSATIONS {
            return;
        }
        self.entries
            .retain(|_, entry| now_ms.saturating_sub(entry.last_used_ms) < UNUSED_MS);
        while self.entries.len() > MAX_CONVERSATIONS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_ms)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(oldest) => {
                    self.entries.remove(&oldest);
                }
                None => break,
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body_key(api: Api, body: &str) -> String {
        key(api, &[], body.as_bytes())
    }

    fn with_header(name: &str, value: &str) -> Vec<(String, String)> {
        vec![(name.to_string(), value.to_string())]
    }

    fn member(upstream: &str) -> MemberId {
        MemberId {
            upstream: upstream.to_string(),
            model: "m".to_string(),
        }
    }

    fn assert_hash(key: &str) {
        assert!(key.starts_with("hash:"), "{key}");
        let hex = &key[5..];
        assert_eq!(hex.len(), 32, "{key}");
        assert!(
            hex.chars()
                .all(|digit| digit.is_ascii_hexdigit() && !digit.is_ascii_uppercase()),
            "{key}"
        );
    }

    #[test]
    fn a_messages_user_id_is_the_conversation() {
        let key = body_key(Api::Messages, r#"{"metadata":{"user_id":"u1"}}"#);

        assert_eq!(key, "user:u1");
    }

    #[test]
    fn messages_without_metadata_falls_back_to_the_hash() {
        let key = body_key(
            Api::Messages,
            r#"{"system":"be terse","messages":[{"role":"user","content":"hi"}]}"#,
        );

        assert_hash(&key);
    }

    #[test]
    fn a_responses_prompt_cache_key_is_the_conversation() {
        let key = body_key(Api::Responses, r#"{"prompt_cache_key":"k1"}"#);

        assert_eq!(key, "cache:k1");
    }

    #[test]
    fn a_responses_session_id_header_is_the_conversation() {
        let key = key(
            Api::Responses,
            &with_header("session_id", "s1"),
            br#"{"instructions":"be terse"}"#,
        );

        assert_eq!(key, "session:s1");
    }

    #[test]
    fn responses_with_neither_falls_back_to_the_hash() {
        let key = body_key(
            Api::Responses,
            r#"{"instructions":"be terse","input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        );

        assert_hash(&key);
    }

    #[test]
    fn chat_always_uses_the_hash() {
        let with_metadata = body_key(
            Api::Chat,
            r#"{"metadata":{"user_id":"u1"},"messages":[{"role":"user","content":"hi"}]}"#,
        );
        let without = body_key(
            Api::Chat,
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        );

        assert_hash(&with_metadata);
        assert_eq!(with_metadata, without);
    }

    #[test]
    fn the_same_system_and_first_user_text_hash_the_same() {
        let first = body_key(
            Api::Messages,
            r#"{"system":"be terse","messages":[{"role":"user","content":"hi"}]}"#,
        );
        let same = body_key(
            Api::Messages,
            r#"{"system":"be terse","messages":[{"role":"user","content":"hi"}]}"#,
        );
        let different = body_key(
            Api::Messages,
            r#"{"system":"be terse","messages":[{"role":"user","content":"bye"}]}"#,
        );

        assert_eq!(first, same);
        assert_ne!(first, different);
    }

    #[test]
    fn a_cache_control_mark_keeps_the_hash() {
        let plain = body_key(
            Api::Messages,
            r#"{"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]}"#,
        );
        let marked = body_key(
            Api::Messages,
            r#"{"messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]}"#,
        );
        let string = body_key(
            Api::Messages,
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        );

        assert_eq!(plain, marked);
        assert_eq!(plain, string);
    }

    #[test]
    fn a_later_user_message_does_not_change_the_hash() {
        let first = body_key(
            Api::Messages,
            r#"{"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"}]}"#,
        );
        let later = body_key(
            Api::Messages,
            r#"{"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"},{"role":"user","content":"more"}]}"#,
        );

        assert_eq!(first, later);
    }

    #[test]
    fn a_body_that_is_not_json_is_hashed() {
        let key = body_key(Api::Messages, "not json at all");

        assert_hash(&key);
    }

    #[test]
    fn a_plain_string_responses_input_is_the_first_user_text() {
        let plain = body_key(Api::Responses, r#"{"input":"hi"}"#);
        let list = body_key(
            Api::Responses,
            r#"{"input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        );
        let different = body_key(Api::Responses, r#"{"input":"bye"}"#);

        assert_hash(&plain);
        assert_eq!(plain, list);
        assert_ne!(plain, different);
    }

    #[test]
    fn a_recorded_member_comes_back() {
        let mut conversations = Conversations::default();

        assert!(conversations.is_empty());
        conversations.record("g", "c", member("a"), 1_000);

        assert_eq!(conversations.member("g", "c", 1_000), Some(member("a")));
        assert_eq!(conversations.len(), 1);
    }

    #[test]
    fn another_group_with_the_same_conversation_key_is_separate() {
        let mut conversations = Conversations::default();
        conversations.record("g", "c", member("a"), 1_000);
        conversations.record("h", "c", member("b"), 1_000);

        assert_eq!(conversations.member("g", "c", 1_000), Some(member("a")));
        assert_eq!(conversations.member("h", "c", 1_000), Some(member("b")));
        assert_eq!(conversations.member("other", "c", 1_000), None);
    }

    #[test]
    fn an_entry_unused_for_exactly_twenty_four_hours_is_gone() {
        let mut conversations = Conversations::default();
        conversations.record("g", "c", member("a"), 1_000);

        assert_eq!(conversations.member("g", "c", 1_000 + UNUSED_MS), None);
        assert!(conversations.is_empty());
    }

    #[test]
    fn an_entry_unused_just_short_of_twenty_four_hours_is_still_there() {
        let mut conversations = Conversations::default();
        conversations.record("g", "c", member("a"), 1_000);

        assert_eq!(
            conversations.member("g", "c", 1_000 + UNUSED_MS - 1),
            Some(member("a"))
        );
    }

    #[test]
    fn a_use_refreshes_the_time() {
        let mut conversations = Conversations::default();
        conversations.record("g", "c", member("a"), 1_000);

        assert_eq!(conversations.member("g", "c", 5_000), Some(member("a")));
        assert_eq!(
            conversations.member("g", "c", 5_000 + UNUSED_MS - 1),
            Some(member("a"))
        );
        assert_eq!(
            conversations.member("g", "c", 5_000 + UNUSED_MS - 1 + UNUSED_MS),
            None
        );
    }

    #[test]
    fn one_more_than_the_maximum_drops_the_oldest_used() {
        let mut conversations = Conversations::default();
        for i in 0..MAX_CONVERSATIONS + 1 {
            conversations.record("g", &i.to_string(), member("a"), i as u64);
        }

        assert_eq!(conversations.len(), MAX_CONVERSATIONS);
        assert_eq!(conversations.member("g", "0", 0), None);
        assert_eq!(
            conversations.member("g", "1", MAX_CONVERSATIONS as u64 + 1),
            Some(member("a"))
        );
        assert_eq!(
            conversations.member("g", &MAX_CONVERSATIONS.to_string(), 0),
            Some(member("a"))
        );
    }

    #[test]
    fn expired_entries_go_first_and_a_recently_used_old_one_survives() {
        let mut conversations = Conversations::default();
        conversations.record("g", "kept", member("a"), 0);
        for i in 0..MAX_CONVERSATIONS - 1 {
            conversations.record("g", &format!("expired-{i}"), member("b"), 0);
        }
        assert_eq!(conversations.len(), MAX_CONVERSATIONS);

        assert_eq!(
            conversations.member("g", "kept", UNUSED_MS - 1),
            Some(member("a"))
        );
        conversations.record("g", "new", member("c"), UNUSED_MS);

        assert_eq!(conversations.len(), 2);
        assert_eq!(
            conversations.member("g", "kept", UNUSED_MS),
            Some(member("a"))
        );
        assert_eq!(
            conversations.member("g", "new", UNUSED_MS),
            Some(member("c"))
        );
        assert_eq!(conversations.member("g", "expired-0", UNUSED_MS), None);
    }

    #[test]
    fn a_map_at_exactly_the_maximum_keeps_its_expired_entries() {
        let mut conversations = Conversations::default();
        for i in 0..MAX_CONVERSATIONS - 1 {
            conversations.record("g", &i.to_string(), member("a"), 0);
        }
        conversations.record("g", "last", member("b"), UNUSED_MS);

        assert_eq!(conversations.len(), MAX_CONVERSATIONS);
    }
}
