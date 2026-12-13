//! Light markdown for the phone: `**bold**` and `` `code` `` become Telegram
//! `entities` instead of a `parse_mode`.
//!
//! Entities are computed here, in the returned text's UTF-16 units, so a
//! message can never fail to parse on Telegram's side: an unmatched marker
//! stays exactly as it was written. Fenced blocks are left untouched.

use serde_json::{Value, json};

/// The text with the markers removed, plus one MessageEntity per span.
pub(crate) fn entities(text: &str) -> (String, Vec<Value>) {
    let mut out = String::new();
    let mut spans = Vec::new();
    let mut fenced = false;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if is_fence(line) {
            fenced = !fenced;
        }
        if fenced || is_fence(line) {
            out.push_str(line);
        } else {
            scan_line(line, &mut out, &mut spans);
        }
    }
    (out, spans)
}

/// A line that opens or closes a fenced block.
fn is_fence(line: &str) -> bool {
    line.starts_with("```")
}

/// One line: markers become entities, everything else is copied over.
fn scan_line(line: &str, out: &mut String, spans: &mut Vec<Value>) {
    let mut rest = line;
    while let Some(head) = rest.chars().next() {
        match span_at(rest) {
            Some((kind, content, source_len)) => {
                push_entity(spans, kind, utf16_len(out), utf16_len(content));
                out.push_str(content);
                rest = &rest[source_len..];
            }
            None => {
                out.push(head);
                rest = &rest[head.len_utf8()..];
            }
        }
    }
}

/// A marked span at the start of `rest`: its entity kind, its content, and how
/// much of `rest` the construct takes.
fn span_at(rest: &str) -> Option<(&'static str, &str, usize)> {
    if let Some(content) = code_span(rest) {
        return Some(("code", content, content.len() + 2));
    }
    let content = bold_span(rest)?;
    Some(("bold", content, content.len() + 4))
}

/// `` `x` `` on one line with x non-empty.
fn code_span(rest: &str) -> Option<&str> {
    let inner = rest.strip_prefix('`')?;
    let content = &inner[..inner.find('`')?];
    if content.is_empty() {
        return None;
    }
    Some(content)
}

/// `**x**` on one line, x non-empty and neither starting nor ending with
/// whitespace.
fn bold_span(rest: &str) -> Option<&str> {
    let inner = rest.strip_prefix("**")?;
    let content = &inner[..inner.find("**")?];
    let first = content.chars().next()?;
    let last = content.chars().last()?;
    if first.is_whitespace() || last.is_whitespace() {
        return None;
    }
    Some(content)
}

/// Telegram counts offsets and lengths in UTF-16 code units.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn push_entity(spans: &mut Vec<Value>, kind: &str, offset: usize, length: usize) {
    spans.push(json!({
        "type": kind,
        "offset": u16::try_from(offset).unwrap_or(u16::MAX),
        "length": u16::try_from(length).unwrap_or(u16::MAX),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(kind: &str, offset: u16, length: u16) -> Value {
        json!({ "type": kind, "offset": offset, "length": length })
    }

    #[test]
    fn plain_text_is_unchanged_and_has_no_entities() {
        assert_eq!(
            entities("hello there"),
            ("hello there".to_string(), Vec::new())
        );
        assert_eq!(entities(""), (String::new(), Vec::new()));
    }

    #[test]
    fn bold_markers_are_removed() {
        assert_eq!(
            entities("**a**"),
            ("a".to_string(), vec![one("bold", 0, 1)])
        );
    }

    #[test]
    fn code_markers_become_a_code_entity() {
        assert_eq!(
            entities("run `git log` now"),
            ("run git log now".to_string(), vec![one("code", 4, 7)])
        );
    }

    #[test]
    fn bold_and_code_share_a_line() {
        let (text, spans) = entities("**a** and `b`");
        assert_eq!(text, "a and b");
        assert_eq!(spans, vec![one("bold", 0, 1), one("code", 6, 1)]);
    }

    #[test]
    fn markers_inside_a_code_span_stay_literal() {
        assert_eq!(
            entities("`a **b** c`"),
            ("a **b** c".to_string(), vec![one("code", 0, 9)])
        );
    }

    #[test]
    fn unmatched_markers_stay_as_they_are() {
        assert_eq!(entities("a ** b"), ("a ** b".to_string(), Vec::new()));
        assert_eq!(
            entities("src/**/*.rs"),
            ("src/**/*.rs".to_string(), Vec::new())
        );
        assert_eq!(entities("a ` b"), ("a ` b".to_string(), Vec::new()));
        assert_eq!(entities("** x**"), ("** x**".to_string(), Vec::new()));
        assert_eq!(entities("**x **"), ("**x **".to_string(), Vec::new()));
    }

    #[test]
    fn a_pair_spanning_a_newline_stays_as_it_is() {
        assert_eq!(entities("**a\nb**"), ("**a\nb**".to_string(), Vec::new()));
    }

    #[test]
    fn a_fenced_block_is_left_alone() {
        let text = "before\n```\n**not bold** `not code`\n```\nafter";
        assert_eq!(entities(text), (text.to_string(), Vec::new()));
    }

    #[test]
    fn offsets_are_counted_in_utf16_units() {
        let (text, spans) = entities("ğğ **a**");
        assert_eq!(text, "ğğ a");
        assert_eq!(spans, vec![one("bold", 3, 1)]);

        let (text, spans) = entities("🙂 `a`");
        assert_eq!(text, "🙂 a");
        assert_eq!(spans, vec![one("code", 3, 1)]);
    }
}
