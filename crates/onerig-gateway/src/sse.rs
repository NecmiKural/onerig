//! The server-sent events of a streamed answer: one event's bytes, the
//! API's pings and its final event, and the error event written when a
//! stream from an upstream ends early (design section 4.3).

use serde_json::{Value, json};

use crate::config::Api;

/// The bytes of one unfinished event kept while following a stream.
const PENDING_CAP: usize = 1024 * 1024;

/// One server-sent event: its `event:` name (if any) and its data lines
/// joined with `\n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub name: Option<String>,
    pub data: String,
}

/// The byte offset just past the first complete event in `buffer` (an event
/// ends at a blank line: `\n\n` or `\r\n\r\n`), or None when no event is
/// complete yet.
pub fn event_end(buffer: &[u8]) -> Option<usize> {
    for (index, _) in buffer.iter().enumerate() {
        let rest = &buffer[index..];
        if rest.starts_with(b"\r\n\r\n") {
            return Some(index + 4);
        }
        if rest.starts_with(b"\n\n") {
            return Some(index + 2);
        }
    }
    None
}

/// One event's bytes: `event:` and `data:` lines (one optional space after
/// the colon), `:` comment lines and other fields ignored, lossy UTF-8.
pub fn parse(bytes: &[u8]) -> Event {
    let text = String::from_utf8_lossy(bytes);
    let mut name = None;
    let mut data = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with(':') {
            continue;
        }
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => name = Some(value.to_string()),
            "data" => data.push(value.to_string()),
            _ => {}
        }
    }
    Event {
        name,
        data: data.join("\n"),
    }
}

/// `event: ping`, or an event with no name and no data (comments only, a
/// keep-alive).
pub fn is_ping(event: &Event) -> bool {
    event.name.as_deref() == Some("ping") || (event.name.is_none() && event.data.is_empty())
}

/// The error type when the event is an error, per API; None otherwise.
pub fn error_kind(api: Api, event: &Event) -> Option<String> {
    match api {
        Api::Messages => messages_error(event),
        Api::Responses => responses_error(event),
        Api::Chat => chat_error(event),
    }
}

fn messages_error(event: &Event) -> Option<String> {
    if event.name.as_deref() != Some("error") {
        return None;
    }
    let kind = json_data(event)
        .and_then(|value| {
            value
                .get("error")?
                .get("type")?
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_else(|| "error".to_string());
    Some(kind)
}

fn responses_error(event: &Event) -> Option<String> {
    let is_error = |kind: &str| kind == "response.failed" || kind == "error";
    if let Some(name) = event.name.as_deref()
        && is_error(name)
    {
        return Some(name.to_string());
    }
    let kind =
        json_data(event).and_then(|value| value.get("type")?.as_str().map(str::to_string))?;
    is_error(&kind).then_some(kind)
}

fn chat_error(event: &Event) -> Option<String> {
    let value = json_data(event)?;
    let error = value.as_object()?.get("error")?;
    Some(
        error
            .get("type")
            .and_then(Value::as_str)
            .map_or_else(|| "error".to_string(), str::to_string),
    )
}

fn json_data(event: &Event) -> Option<Value> {
    serde_json::from_str(&event.data).ok()
}

/// The API's last event: Messages `message_stop`; Responses (name or data
/// `type`) `response.completed`, `response.incomplete` or `response.failed`;
/// Chat data `[DONE]`.
pub fn is_final(api: Api, event: &Event) -> bool {
    match api {
        Api::Messages => event.name.as_deref() == Some("message_stop"),
        Api::Responses => {
            let is_final = |kind: &str| {
                matches!(
                    kind,
                    "response.completed" | "response.incomplete" | "response.failed"
                )
            };
            if let Some(name) = event.name.as_deref()
                && is_final(name)
            {
                return true;
            }
            json_data(event)
                .and_then(|value| value.get("type")?.as_str().map(str::to_string))
                .is_some_and(|kind| is_final(&kind))
        }
        Api::Chat => event.data == "[DONE]",
    }
}

/// The error event written when a stream from `upstream` ends early, in the
/// API's own shape and ending with `\n\n`.
pub fn ending(api: Api, upstream: &str) -> Vec<u8> {
    let message = format!("onerig-gateway: the stream from {upstream} ended early");
    let mut bytes = Vec::new();
    match api {
        Api::Messages => {
            bytes.extend_from_slice(b"event: error\ndata: ");
            bytes.extend_from_slice(
                json!({
                    "type": "error",
                    "error": { "type": "overloaded_error", "message": message },
                })
                .to_string()
                .as_bytes(),
            );
        }
        Api::Responses => {
            bytes.extend_from_slice(b"event: response.failed\ndata: ");
            bytes.extend_from_slice(
                json!({
                    "type": "response.failed",
                    "response": {
                        "status": "failed",
                        "error": { "code": "server_error", "message": message },
                    },
                })
                .to_string()
                .as_bytes(),
            );
        }
        Api::Chat => {
            bytes.extend_from_slice(b"data: ");
            bytes.extend_from_slice(
                json!({ "error": { "message": message, "type": "server_error" } })
                    .to_string()
                    .as_bytes(),
            );
        }
    }
    bytes.extend_from_slice(b"\n\n");
    bytes
}

/// What one chunk fed into [`Tracker`] contained.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Feed {
    /// At least one complete non-ping event arrived.
    pub progress: bool,
    /// At least one keepalive (`event: ping` or a comment line) arrived.
    pub keepalive: bool,
}

/// Follows a stream chunk by chunk and remembers whether the API's last
/// event went by and the kind of the first error event it saw.
pub struct Tracker {
    api: Api,
    pending: Vec<u8>,
    saw_final: bool,
    error: Option<String>,
}

impl Tracker {
    pub fn new(api: Api) -> Self {
        Self {
            api,
            pending: Vec::new(),
            saw_final: false,
            error: None,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Feed {
        if self.saw_final {
            return Feed::default();
        }
        self.pending.extend_from_slice(bytes);
        let mut feed = Feed::default();
        let mut consumed = 0;
        while let Some(end) = event_end(&self.pending[consumed..]) {
            let event = parse(&self.pending[consumed..consumed + end]);
            consumed += end;
            if is_ping(&event) {
                feed.keepalive = true;
            } else {
                feed.progress = true;
            }
            if self.error.is_none() {
                self.error = error_kind(self.api, &event);
            }
            if is_final(self.api, &event) {
                self.saw_final = true;
                consumed = self.pending.len();
                break;
            }
        }
        self.pending.drain(..consumed);
        if !self.saw_final && drain_leading_comments(&mut self.pending) {
            feed.keepalive = true;
        }
        if self.pending.len() > PENDING_CAP {
            self.pending.clear();
        }
        feed
    }

    pub fn saw_final(&self) -> bool {
        self.saw_final
    }

    /// The kind of the first error event in the stream, if one went by.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// Drops complete leading comment and blank lines from `pending`, returning
/// whether a comment line was seen. It stops at the first real field so a
/// colon inside a split payload is never mistaken for a comment.
fn drain_leading_comments(pending: &mut Vec<u8>) -> bool {
    let mut saw_comment = false;
    let mut offset = 0;
    while let Some(position) = pending[offset..].iter().position(|byte| *byte == b'\n') {
        let line_start = offset;
        let line_end = line_start + position;
        let line = pending[line_start..line_end]
            .strip_suffix(b"\r")
            .unwrap_or(&pending[line_start..line_end]);
        if line.starts_with(b":") {
            saw_comment = true;
        } else if !line.is_empty() {
            break;
        }
        offset = line_end + 1;
    }
    pending.drain(..offset);
    saw_comment
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(text: &str) -> Event {
        parse(text.as_bytes())
    }

    #[test]
    fn an_event_ends_at_two_newlines() {
        assert_eq!(event_end(b"data: one\n\nrest"), Some(11));
        assert_eq!(event_end(b"data: one\n"), None);
        assert_eq!(event_end(b""), None);
    }

    #[test]
    fn an_event_ends_at_a_crlf_blank_line() {
        assert_eq!(event_end(b"data: one\r\n\r\nrest"), Some(13));
        assert_eq!(event_end(b"data: one\r\n"), None);
    }

    #[test]
    fn parse_joins_data_lines_and_keeps_the_name() {
        let parsed = event("event: message_start\ndata: {\"a\":1}\ndata:{\"b\":2}\n\n");

        assert_eq!(parsed.name.as_deref(), Some("message_start"));
        assert_eq!(parsed.data, "{\"a\":1}\n{\"b\":2}");
    }

    #[test]
    fn parse_ignores_comments_and_other_fields() {
        let parsed = event(": keep-alive\nid: 7\nretry: 10\ndata: hi\n\n");

        assert_eq!(parsed.name, None);
        assert_eq!(parsed.data, "hi");
    }

    #[test]
    fn a_ping_is_the_named_event_or_a_bare_keep_alive() {
        assert!(is_ping(&event("event: ping\n\n")));
        assert!(is_ping(&event(": keep-alive\n\n")));
        assert!(!is_ping(&event("data: hi\n\n")));
        assert!(!is_ping(&event("event: message_start\ndata: {}\n\n")));
    }

    #[test]
    fn a_messages_error_event_names_its_type() {
        let parsed = event(
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
        );

        assert_eq!(
            error_kind(Api::Messages, &parsed),
            Some("overloaded_error".to_string())
        );
    }

    #[test]
    fn a_messages_error_event_without_a_type_is_an_error() {
        assert_eq!(
            error_kind(Api::Messages, &event("event: error\ndata: not json\n\n")),
            Some("error".to_string())
        );
    }

    #[test]
    fn a_responses_failed_event_names_its_type() {
        assert_eq!(
            error_kind(
                Api::Responses,
                &event("event: response.failed\ndata: {}\n\n")
            ),
            Some("response.failed".to_string())
        );
        assert_eq!(
            error_kind(
                Api::Responses,
                &event("data: {\"type\":\"error\",\"message\":\"busy\"}\n\n")
            ),
            Some("error".to_string())
        );
    }

    #[test]
    fn a_chat_error_object_names_its_type() {
        assert_eq!(
            error_kind(
                Api::Chat,
                &event("data: {\"error\":{\"message\":\"busy\",\"type\":\"server_error\"}}\n\n")
            ),
            Some("server_error".to_string())
        );
        assert_eq!(
            error_kind(Api::Chat, &event("data: {\"error\":\"busy\"}\n\n")),
            Some("error".to_string())
        );
    }

    #[test]
    fn a_normal_event_is_no_error_for_any_api() {
        let normal = event("event: message_start\ndata: {\"type\":\"message_start\"}\n\n");

        assert_eq!(error_kind(Api::Messages, &normal), None);
        assert_eq!(error_kind(Api::Responses, &normal), None);
        assert_eq!(error_kind(Api::Chat, &normal), None);
    }

    #[test]
    fn each_api_recognises_its_final_event() {
        assert!(is_final(
            Api::Messages,
            &event("event: message_stop\ndata: {}\n\n")
        ));
        assert!(!is_final(
            Api::Messages,
            &event("event: message_delta\ndata: {}\n\n")
        ));

        assert!(is_final(
            Api::Responses,
            &event("event: response.completed\ndata: {}\n\n")
        ));
        assert!(is_final(
            Api::Responses,
            &event("data: {\"type\":\"response.incomplete\"}\n\n")
        ));
        assert!(!is_final(
            Api::Responses,
            &event("event: response.created\ndata: {}\n\n")
        ));

        assert!(is_final(Api::Chat, &event("data: [DONE]\n\n")));
        assert!(!is_final(Api::Chat, &event("data: {\"choices\":[]}\n\n")));
    }

    #[test]
    fn each_api_ending_parses_back() {
        for api in [Api::Messages, Api::Responses, Api::Chat] {
            let parsed = parse(&ending(api, "member-1"));

            assert!(ending(api, "member-1").ends_with(b"\n\n"));
            assert_eq!(error_kind(api, &parsed), Some(error_of(api)), "{api:?}");
            assert!(
                parsed
                    .data
                    .contains("onerig-gateway: the stream from member-1 ended early"),
                "{api:?}: {}",
                parsed.data
            );
        }
    }

    fn error_of(api: Api) -> String {
        match api {
            Api::Messages => "overloaded_error".to_string(),
            Api::Responses => "response.failed".to_string(),
            Api::Chat => "server_error".to_string(),
        }
    }

    #[test]
    fn a_tracker_sees_a_final_event_split_across_two_feeds() {
        let mut tracker = Tracker::new(Api::Messages);

        tracker.feed(b"event: message_st");
        assert!(!tracker.saw_final());
        tracker.feed(b"op\ndata: {}\n\n");

        assert!(tracker.saw_final());
    }

    #[test]
    fn a_tracker_that_saw_no_final_event_says_so() {
        let mut tracker = Tracker::new(Api::Chat);

        tracker.feed(b"data: {\"choices\":[]}\n\ndata: {\"choices\":[]}\n\n");

        assert!(!tracker.saw_final());
    }

    fn unfinished_final_event(length: usize) -> Vec<u8> {
        let mut held = b"event: message_stop\ndata: ".to_vec();
        held.resize(length, b'x');
        held
    }

    #[test]
    fn a_tracker_keeps_an_unfinished_event_of_exactly_the_cap() {
        let mut tracker = Tracker::new(Api::Messages);

        tracker.feed(&unfinished_final_event(PENDING_CAP));
        assert!(!tracker.saw_final());
        tracker.feed(b"\n\n");

        assert!(tracker.saw_final());
    }

    #[test]
    fn a_tracker_drops_an_unfinished_event_beyond_the_cap() {
        let mut tracker = Tracker::new(Api::Messages);

        tracker.feed(&unfinished_final_event(PENDING_CAP + 1));
        tracker.feed(b"\n\n");

        assert!(!tracker.saw_final());
    }

    #[test]
    fn a_tracker_remembers_a_first_event_that_is_an_error() {
        let mut tracker = Tracker::new(Api::Messages);

        tracker.feed(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
        );

        assert_eq!(tracker.error(), Some("overloaded_error"));
    }

    #[test]
    fn a_tracker_remembers_an_error_after_the_first_event_once() {
        let mut tracker = Tracker::new(Api::Messages);

        tracker.feed(b"event: message_start\ndata: {}\n\n");
        assert_eq!(tracker.error(), None);
        tracker.feed(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
        );
        tracker.feed(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\"}}\n\n",
        );

        assert_eq!(tracker.error(), Some("overloaded_error"));
    }

    #[test]
    fn a_ping_event_is_a_keepalive_and_not_progress() {
        let ping = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";
        let expected = Feed {
            progress: false,
            keepalive: true,
        };
        let mut whole = Tracker::new(Api::Messages);
        assert_eq!(whole.feed(ping), expected);

        let mut split = Tracker::new(Api::Messages);
        assert_eq!(
            split.feed(b"event: ping\ndata: {\"type\":\"pi"),
            Feed::default()
        );
        assert_eq!(split.feed(b"ng\"}\n\n"), expected);
    }

    #[test]
    fn comment_keepalives_do_not_accumulate_in_pending() {
        let expected = Feed {
            progress: false,
            keepalive: true,
        };
        let mut tracker = Tracker::new(Api::Chat);

        assert_eq!(tracker.feed(b": keep-alive\n\n"), expected);
        assert!(tracker.pending.is_empty());
        for _ in 0..3 {
            assert_eq!(tracker.feed(b": keep-alive\n"), expected);
            assert!(tracker.pending.is_empty());
        }
    }

    #[test]
    fn a_split_comment_is_a_keepalive_only_when_its_line_ends() {
        let mut tracker = Tracker::new(Api::Messages);

        assert_eq!(tracker.feed(b": partial"), Feed::default());
        assert_eq!(
            tracker.feed(b" comment\n"),
            Feed {
                progress: false,
                keepalive: true,
            }
        );
        assert!(tracker.pending.is_empty());
    }

    #[test]
    fn a_colon_in_split_data_is_not_a_keepalive() {
        let mut tracker = Tracker::new(Api::Messages);

        assert_eq!(tracker.feed(b"data: {\"a\""), Feed::default());
        assert_eq!(
            tracker.feed(b": 1}\n\n"),
            Feed {
                progress: true,
                keepalive: false,
            }
        );
    }

    #[test]
    fn an_event_and_a_trailing_comment_report_both() {
        let mut tracker = Tracker::new(Api::Messages);

        assert_eq!(
            tracker.feed(b"event: message_start\ndata: {}\n\n: ping\n"),
            Feed {
                progress: true,
                keepalive: true,
            }
        );
        assert!(tracker.pending.is_empty());
    }
}
