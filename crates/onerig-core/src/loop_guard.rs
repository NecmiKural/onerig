//! Stuck-worker guards: repeated identical tool calls and runaway repeating
//! arguments or output.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::Value;

use crate::runner::HarnessEvent;

pub const DEFAULT_REPEAT_LIMIT: usize = 20;
pub const RUNAWAY_WINDOW: usize = 16 * 1024;
pub const RUNAWAY_MAX_PERIOD: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallKey {
    name: String,
    detail: String,
    args_hash: Option<u64>,
}

pub struct LoopGuard {
    repeat_limit: usize,
    runaway_window: usize,
    last_key: Option<CallKey>,
    streak: usize,
    text_tail: Vec<u8>,
    tripped: Option<String>,
}

impl LoopGuard {
    pub fn new() -> LoopGuard {
        LoopGuard::with_limits(DEFAULT_REPEAT_LIMIT, RUNAWAY_WINDOW)
    }

    pub fn with_limits(repeat_limit: usize, runaway_window: usize) -> LoopGuard {
        LoopGuard {
            repeat_limit,
            runaway_window,
            last_key: None,
            streak: 0,
            text_tail: Vec::new(),
            tripped: None,
        }
    }

    pub fn tripped(&self) -> Option<&str> {
        self.tripped.as_deref()
    }

    pub fn observe_line(&mut self, events: &[HarnessEvent], raw_line: &str) -> Option<&str> {
        if self.tripped.is_some() {
            return self.tripped.as_deref();
        }
        let has_tool = events
            .iter()
            .any(|event| matches!(event, HarnessEvent::Tool { .. }));
        let parsed = has_tool
            .then(|| serde_json::from_str::<Value>(raw_line).ok())
            .flatten();
        let inputs = tool_inputs(events, parsed.as_ref());
        let mut next_input = 0;
        for event in events {
            if self.tripped.is_some() {
                break;
            }
            match event {
                HarnessEvent::Tool { name, detail } => {
                    let input = inputs.get(next_input).copied();
                    next_input += 1;
                    self.observe_tool(name, detail, input);
                }
                HarnessEvent::Blocked { command } => self.observe_blocked(command),
                HarnessEvent::Text { text } => self.observe_text(text),
                HarnessEvent::Started { .. }
                | HarnessEvent::Session { .. }
                | HarnessEvent::Usage(_)
                | HarnessEvent::Quota(_) => {}
            }
        }
        self.tripped.as_deref()
    }

    fn observe_tool(&mut self, name: &str, detail: &str, input: Option<&Value>) {
        self.text_tail.clear();
        let period =
            Self::periodic_repeat_len(detail.as_bytes(), self.runaway_window, RUNAWAY_MAX_PERIOD)
                .or_else(|| {
                    input.and_then(|value| find_runaway_in_value(value, self.runaway_window))
                });
        if let Some(period) = period {
            self.tripped = Some(format!(
                "stuck worker loop: runaway repeating input in tool `{}` (period {period} bytes over {} bytes)",
                name.trim(),
                self.runaway_window
            ));
            return;
        }
        let name = name.trim();
        let detail = detail.trim();
        if name.is_empty() {
            return;
        }
        let args_hash = input.map(hash_value);
        if detail.is_empty() && args_hash.is_none() {
            return;
        }
        let key = CallKey {
            name: name.to_string(),
            detail: detail.to_string(),
            args_hash,
        };
        self.count_call(key);
    }

    fn observe_blocked(&mut self, command: &str) {
        self.text_tail.clear();
        if let Some(period) =
            Self::periodic_repeat_len(command.as_bytes(), self.runaway_window, RUNAWAY_MAX_PERIOD)
        {
            self.tripped = Some(format!(
                "stuck worker loop: runaway repeating input in tool `blocked` (period {period} bytes over {} bytes)",
                self.runaway_window
            ));
            return;
        }
        let command = command.trim();
        if !command.is_empty() {
            self.count_call(CallKey {
                name: "blocked".to_string(),
                detail: command.to_string(),
                args_hash: None,
            });
        }
    }

    fn count_call(&mut self, key: CallKey) {
        if self.repeat_limit == 0 {
            return;
        }
        if self.last_key.as_ref() == Some(&key) {
            self.streak += 1;
        } else {
            self.streak = 1;
            self.last_key = Some(key);
        }
        if self.streak >= self.repeat_limit
            && let Some(last) = &self.last_key
        {
            let label = format_call_label(&last.name, &last.detail);
            self.tripped = Some(format!(
                "stuck worker loop: repeated tool call `{label}` {} times in a row",
                self.streak
            ));
        }
    }

    fn observe_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text_tail.extend_from_slice(text.as_bytes());
        let excess = self.text_tail.len().saturating_sub(self.runaway_window);
        self.text_tail.drain(..excess);
        if let Some(period) =
            Self::periodic_repeat_len(&self.text_tail, self.runaway_window, RUNAWAY_MAX_PERIOD)
        {
            self.tripped = Some(format!(
                "stuck worker loop: runaway repeating output (period {period} bytes over {} bytes)",
                self.runaway_window
            ));
        }
    }

    pub(crate) fn periodic_repeat_len(
        bytes: &[u8],
        window: usize,
        max_period: usize,
    ) -> Option<usize> {
        if window < 2 || bytes.len() < window {
            return None;
        }
        let tail = &bytes[bytes.len() - window..];
        if tail.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        let upper = max_period.min(window / 2);
        (1..=upper).find(|&period| tail[..window - period] == tail[period..])
    }
}

impl Default for LoopGuard {
    fn default() -> LoopGuard {
        LoopGuard::new()
    }
}

fn tool_inputs<'a>(events: &[HarnessEvent], parsed: Option<&'a Value>) -> Vec<&'a Value> {
    let tool_count = events
        .iter()
        .filter(|event| matches!(event, HarnessEvent::Tool { .. }))
        .count();
    let Some(value) = parsed.filter(|_| tool_count > 0) else {
        return Vec::new();
    };
    let mut inputs = Vec::new();
    find_tool_inputs(value, &mut inputs);
    if inputs.len() == tool_count {
        inputs
    } else {
        Vec::new()
    }
}

fn find_tool_inputs<'a>(val: &'a Value, out: &mut Vec<&'a Value>) {
    match val {
        Value::Object(map) => {
            let found = ["input", "arguments", "args"]
                .into_iter()
                .find_map(|key| map.get(key));
            if let Some(inner) = found
                && matches!(inner, Value::Object(_) | Value::String(_))
            {
                out.push(inner);
                return;
            }
            for inner in map.values() {
                find_tool_inputs(inner, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                find_tool_inputs(item, out);
            }
        }
        _ => {}
    }
}

fn is_volatile_key(key: &str) -> bool {
    key == "timestamp"
        || key.ends_with("Ms")
        || key.ends_with("At")
        || key.ends_with("_ms")
        || key.ends_with("_at")
}

fn hash_value(val: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    write_canonical(val, &mut hasher);
    hasher.finish()
}

fn write_canonical(val: &Value, state: &mut DefaultHasher) {
    match val {
        Value::Null => state.write_u8(0),
        Value::Bool(flag) => {
            state.write_u8(1);
            flag.hash(state);
        }
        Value::Number(number) => {
            state.write_u8(2);
            number.to_string().hash(state);
        }
        Value::String(text) => {
            state.write_u8(3);
            text.hash(state);
        }
        Value::Array(items) => {
            state.write_u8(4);
            items.len().hash(state);
            for item in items {
                write_canonical(item, state);
            }
        }
        Value::Object(map) => {
            state.write_u8(5);
            let mut entries: Vec<(&String, &Value)> = map
                .iter()
                .filter(|(key, _)| !is_volatile_key(key))
                .collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            entries.len().hash(state);
            for (key, value) in entries {
                key.hash(state);
                write_canonical(value, state);
            }
        }
    }
}

fn find_runaway_in_value(val: &Value, window: usize) -> Option<usize> {
    match val {
        Value::String(text) => {
            LoopGuard::periodic_repeat_len(text.as_bytes(), window, RUNAWAY_MAX_PERIOD)
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_runaway_in_value(item, window)),
        Value::Object(map) => map
            .values()
            .find_map(|value| find_runaway_in_value(value, window)),
        _ => None,
    }
}

fn format_call_label(name: &str, detail: &str) -> String {
    if detail.is_empty() {
        crate::prompt::cut_step(name)
    } else {
        crate::prompt::cut_step(&format!("{name}: {}", detail.replace(['\n', '\r'], " ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{QuotaEvent, Usage};

    fn tool(name: &str, detail: &str) -> HarnessEvent {
        HarnessEvent::Tool {
            name: name.to_string(),
            detail: detail.to_string(),
        }
    }

    fn text(content: &str) -> HarnessEvent {
        HarnessEvent::Text {
            text: content.to_string(),
        }
    }

    fn observe(guard: &mut LoopGuard, events: &[HarnessEvent], line: &str) -> Option<String> {
        guard.observe_line(events, line).map(str::to_string)
    }

    fn feed(guard: &mut LoopGuard, name: &str, detail: &str, times: usize) -> Option<String> {
        let mut last = None;
        for _ in 0..times {
            last = observe(guard, &[tool(name, detail)], "");
        }
        last
    }

    #[test]
    fn nineteen_identical_calls_do_not_trip_and_the_twentieth_names_the_call_and_count() {
        let mut guard = LoopGuard::new();

        assert_eq!(feed(&mut guard, "bash", "cargo test", 19), None);

        let message = feed(&mut guard, "bash", "cargo test", 1).unwrap();
        assert!(message.contains("bash: cargo test"), "{message}");
        assert!(message.contains("20 times"), "{message}");
    }

    #[test]
    fn a_different_call_resets_the_streak_and_alternating_calls_never_trip() {
        let mut guard = LoopGuard::new();
        for _ in 0..25 {
            assert_eq!(observe(&mut guard, &[tool("edit", "a.rs")], ""), None);
            assert_eq!(observe(&mut guard, &[tool("bash", "cargo test")], ""), None);
        }
    }

    #[test]
    fn non_tool_events_do_not_reset_the_repeated_call_streak() {
        let mut guard = LoopGuard::new();
        let usage = Usage {
            input: 1,
            output: 1,
            cache_read: 0,
            cache_write: 0,
            cost_micros: None,
        };
        let quota = QuotaEvent {
            windows: Vec::new(),
            overage: false,
        };
        for index in 0..19 {
            assert_eq!(observe(&mut guard, &[tool("bash", "cargo test")], ""), None);
            let events = [
                text(&format!("step {index}")),
                HarnessEvent::Started { model: None },
                HarnessEvent::Session {
                    id: "s1".to_string(),
                },
                HarnessEvent::Usage(usage),
                HarnessEvent::Quota(quota.clone()),
            ];
            assert_eq!(observe(&mut guard, &events, ""), None);
        }
        let message = observe(&mut guard, &[tool("bash", "cargo test")], "").unwrap();
        assert!(message.contains("20 times"), "{message}");
    }

    fn edit_line(old: &str, elapsed: u64) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "name": "Edit",
                    "input": {
                        "file_path": "big.rs",
                        "old_string": old,
                        "new_string": "new",
                        "elapsedMs": elapsed,
                        "createdAt": elapsed,
                        "duration_ms": elapsed,
                        "updated_at": elapsed,
                        "timestamp": elapsed,
                    }
                }]
            }
        })
        .to_string()
    }

    #[test]
    fn json_tool_inputs_distinguish_calls_and_ignore_volatile_timing_keys() {
        let mut guard = LoopGuard::new();
        for index in 0..25 {
            let old = if index % 2 == 0 { "a" } else { "b" };
            assert_eq!(
                observe(
                    &mut guard,
                    &[tool("Edit", "big.rs")],
                    &edit_line(old, index)
                ),
                None
            );
        }

        let mut reads = LoopGuard::new();
        for index in 0..25 {
            let offset = if index % 2 == 0 { 1 } else { 200 };
            let line = serde_json::json!({
                "type": "tool_use",
                "name": "Read",
                "input": {"file_path": "big.rs", "offset": offset}
            })
            .to_string();
            assert_eq!(observe(&mut reads, &[tool("Read", "big.rs")], &line), None);
        }

        let mut same = LoopGuard::new();
        for index in 0..19 {
            assert_eq!(
                observe(&mut same, &[tool("Edit", "big.rs")], &edit_line("a", index)),
                None
            );
        }
        let message = observe(&mut same, &[tool("Edit", "big.rs")], &edit_line("a", 19)).unwrap();
        assert!(message.contains("20 times"), "{message}");
    }

    #[test]
    fn parallel_tool_use_blocks_align_inputs_by_index() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "name": "Edit", "input": {"old_string": "a"}},
                    {"type": "tool_use", "name": "Edit", "input": {"old_string": "b"}}
                ]
            }
        })
        .to_string();
        let events = [tool("Edit", "big.rs"), tool("Edit", "big.rs")];
        let mut guard = LoopGuard::new();

        assert_eq!(observe(&mut guard, &events, &line), None);

        let expected = hash_value(&serde_json::json!({"old_string": "b"}));
        assert_eq!(
            guard.last_key,
            Some(CallKey {
                name: "Edit".to_string(),
                detail: "big.rs".to_string(),
                args_hash: Some(expected),
            })
        );
        for _ in 0..24 {
            assert_eq!(observe(&mut guard, &events, &line), None);
        }
    }

    #[test]
    fn mismatched_input_count_falls_back_instead_of_misaligning() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [{"type": "tool_use", "name": "Edit", "input": {"old_string": "a"}}]
            }
        })
        .to_string();
        let events = [tool("Edit", ""), tool("Edit", "")];
        let mut guard = LoopGuard::new();

        for _ in 0..25 {
            assert_eq!(observe(&mut guard, &events, &line), None);
        }
        assert_eq!(guard.last_key, None);
    }

    #[test]
    fn empty_detail_without_args_is_ignored_while_empty_detail_with_json_args_counts() {
        let mut plain = LoopGuard::new();
        assert_eq!(feed(&mut plain, "glob", "", 25), None);

        let mut with_args = LoopGuard::new();
        let line = serde_json::json!({"input": {"glob": "*.rs"}}).to_string();
        let events = [tool("glob", "")];
        for _ in 0..19 {
            assert_eq!(observe(&mut with_args, &events, &line), None);
        }
        let message = observe(&mut with_args, &events, &line).unwrap();
        assert!(message.contains("20 times"), "{message}");

        let mut no_name = LoopGuard::new();
        assert_eq!(feed(&mut no_name, "", "cargo test", 25), None);
    }

    #[test]
    fn blocked_commands_trip_on_repeats_and_runaway_input() {
        let mut guard = LoopGuard::new();
        let events = [HarnessEvent::Blocked {
            command: "rm -rf /".to_string(),
        }];
        for _ in 0..19 {
            assert_eq!(observe(&mut guard, &events, ""), None);
        }
        let message = observe(&mut guard, &events, "").unwrap();
        assert!(message.contains("blocked"), "{message}");
        assert!(message.contains("20 times"), "{message}");

        let mut runaway = LoopGuard::new();
        let command = "ab".repeat(RUNAWAY_WINDOW / 2);
        let message = observe(&mut runaway, &[HarnessEvent::Blocked { command }], "").unwrap();
        assert!(message.contains("tool `blocked`"), "{message}");
        assert!(message.contains("period 2 bytes"), "{message}");
    }

    #[test]
    fn periodic_repeat_len_checks_window_period_and_whitespace_boundaries() {
        let window = RUNAWAY_WINDOW;
        let ones = vec![b'a'; window];
        assert_eq!(
            LoopGuard::periodic_repeat_len(&ones[..window - 1], window, RUNAWAY_MAX_PERIOD),
            None
        );
        assert_eq!(
            LoopGuard::periodic_repeat_len(&ones, window, RUNAWAY_MAX_PERIOD),
            Some(1)
        );

        let seven: Vec<u8> = b"abcdefg".iter().copied().cycle().take(window).collect();
        assert_eq!(
            LoopGuard::periodic_repeat_len(&seven, window, RUNAWAY_MAX_PERIOD),
            Some(7)
        );

        let pattern: Vec<u8> = (0..=255u8).collect();
        let two_fifty_six: Vec<u8> = pattern.iter().copied().cycle().take(window).collect();
        assert_eq!(
            LoopGuard::periodic_repeat_len(&two_fifty_six, window, RUNAWAY_MAX_PERIOD),
            Some(256)
        );

        let pattern: Vec<u8> = (0..=255u8).chain([0]).collect();
        let two_fifty_seven: Vec<u8> = pattern.iter().copied().cycle().take(window).collect();
        assert_eq!(
            LoopGuard::periodic_repeat_len(&two_fifty_seven, window, RUNAWAY_MAX_PERIOD),
            None
        );

        assert_eq!(
            LoopGuard::periodic_repeat_len(b"aa", 1, RUNAWAY_MAX_PERIOD),
            None
        );
        assert_eq!(
            LoopGuard::periodic_repeat_len(b"aa", 2, RUNAWAY_MAX_PERIOD),
            Some(1)
        );
        assert_eq!(
            LoopGuard::periodic_repeat_len(b"abca", 4, RUNAWAY_MAX_PERIOD),
            None
        );
        assert_eq!(
            LoopGuard::periodic_repeat_len(&vec![b' '; window], window, RUNAWAY_MAX_PERIOD),
            None
        );
    }

    #[test]
    fn streamed_text_chunks_trip_at_the_window_and_a_tool_call_clears_them() {
        let chunk = "ab".repeat(512);
        let mut guard = LoopGuard::new();
        for _ in 0..15 {
            assert_eq!(observe(&mut guard, &[text(&chunk)], ""), None);
        }
        let message = observe(&mut guard, &[text(&chunk)], "").unwrap();
        assert!(message.contains("runaway repeating output"), "{message}");
        assert!(message.contains("period 2 bytes"), "{message}");

        let mut cleared = LoopGuard::new();
        for _ in 0..15 {
            assert_eq!(observe(&mut cleared, &[text(&chunk)], ""), None);
        }
        assert_eq!(
            observe(&mut cleared, &[tool("bash", "cargo test")], ""),
            None
        );
        for _ in 0..15 {
            assert_eq!(observe(&mut cleared, &[text(&chunk)], ""), None);
        }
        assert_eq!(cleared.tripped(), None);
    }

    #[test]
    fn runaway_detail_and_json_input_leaf_trip_naming_tool_and_period() {
        let mut detail = LoopGuard::new();
        let repeating = "xy".repeat(RUNAWAY_WINDOW / 2);
        let message = observe(&mut detail, &[tool("bash", &repeating)], "").unwrap();
        assert!(message.contains("tool `bash`"), "{message}");
        assert!(message.contains("period 2 bytes"), "{message}");

        let mut leaf = LoopGuard::new();
        let line = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "name": "Edit",
                    "input": {
                        "file_path": "big.rs",
                        "new_string": "z".repeat(RUNAWAY_WINDOW)
                    }
                }]
            }
        })
        .to_string();
        let message = observe(&mut leaf, &[tool("Edit", "big.rs")], &line).unwrap();
        assert!(message.contains("tool `Edit`"), "{message}");
        assert!(message.contains("period 1 bytes"), "{message}");
    }

    #[test]
    fn the_first_trip_message_is_preserved_and_zero_limit_disables_counts() {
        let mut guard = LoopGuard::new();
        let original = feed(&mut guard, "bash", "cargo test", 20).unwrap();

        let repeating = "a".repeat(RUNAWAY_WINDOW);
        assert_eq!(
            observe(&mut guard, &[text(&repeating)], ""),
            Some(original.clone())
        );
        assert_eq!(guard.tripped(), Some(original.as_str()));

        let mut disabled = LoopGuard::with_limits(0, RUNAWAY_WINDOW);
        assert_eq!(feed(&mut disabled, "bash", "cargo test", 30), None);
        assert_eq!(disabled.tripped(), None);
    }

    #[test]
    fn hash_value_covers_every_json_kind_and_ignores_object_key_order() {
        use serde_json::json;

        let kinds = [
            json!(null),
            json!(false),
            json!(true),
            json!(0),
            json!(1),
            json!("0"),
            json!([]),
            json!([1, 2]),
            json!([2, 1]),
            json!({}),
        ];
        for (i, left) in kinds.iter().enumerate() {
            for right in &kinds[i + 1..] {
                assert_ne!(hash_value(left), hash_value(right), "{left} vs {right}");
            }
        }
        assert_eq!(
            hash_value(&json!({"b": 2, "a": 1, "createdAt": 10, "duration_ms": 5})),
            hash_value(&json!({"a": 1, "b": 2, "createdAt": 99, "duration_ms": 9}))
        );
    }
}
