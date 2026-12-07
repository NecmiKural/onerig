//! The plain-text phrase matcher the adapters share for context overflow.
//! A phrase is a list of pieces that must appear in that order, lower-cased:
//! onerig has no regex dependency, so an upstream `.*` or number becomes a
//! split between pieces.

/// Whether every piece of `phrase` appears in `lower`, in order, each one
/// searched after the end of the one before it.
pub(crate) fn has_phrase(lower: &str, pieces: &[&str]) -> bool {
    let mut rest = lower;
    for piece in pieces {
        let Some(at) = rest.find(piece) else {
            return false;
        };
        rest = &rest[at + piece.len()..];
    }
    true
}

/// Whether one of `phrases` is in `lower`.
pub(crate) fn matches_any(lower: &str, phrases: &[&[&str]]) -> bool {
    phrases.iter().any(|phrase| has_phrase(lower, phrase))
}

/// Throttling, never an overflow, in both OpenCode 2.4.1's `Un` list and
/// pi-ai 0.73.1's `NON_OVERFLOW_PATTERNS`.
const THROTTLING_PREFIXES: [&str; 2] = ["throttling error:", "service unavailable:"];

/// Whether `message`, lower-cased, holds one of `overflow` and none of
/// `not_overflow`, and does not start as a throttling message.
pub(crate) fn is_overflow(message: &str, overflow: &[&[&str]], not_overflow: &[&[&str]]) -> bool {
    let lower = message.to_lowercase();
    let throttled = THROTTLING_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    !throttled && !matches_any(&lower, not_overflow) && matches_any(&lower, overflow)
}

/// Every phrase of an adapter's lists has pieces, none empty or with an
/// upper-case letter, since messages are matched lower-cased.
#[cfg(test)]
pub(crate) fn check_phrases(lists: &[&[&[&str]]]) {
    for phrase in lists.iter().flat_map(|list| list.iter()) {
        assert!(!phrase.is_empty(), "{phrase:?}");
        for piece in *phrase {
            assert!(!piece.is_empty(), "{phrase:?}");
            assert_eq!(*piece, piece.to_lowercase(), "{phrase:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_phrase_needs_every_piece_in_order() {
        assert!(has_phrase("xa yb", &["a", "b"]));
        assert!(!has_phrase("a yb", &["b", "a"]));
        assert!(has_phrase(
            "maximum context length is 42 tokens",
            &["maximum context length is ", " tokens"]
        ));
        assert!(!has_phrase(
            "maximum context length is 42",
            &["maximum context length is ", " tokens"]
        ));
        assert!(has_phrase("a piece", &["a piece"]));
        assert!(!has_phrase("a  piece", &["a piece"]));
    }

    #[test]
    fn an_overflow_needs_a_phrase_and_no_exclusion_or_throttling_prefix() {
        let overflow: &[&[&str]] = &[&["too many tokens"]];
        let not_overflow: &[&[&str]] = &[&["rate limit"]];

        assert!(is_overflow("Too Many Tokens", overflow, not_overflow));
        assert!(!is_overflow(
            "rate limit: too many tokens",
            overflow,
            not_overflow
        ));
        assert!(!is_overflow(
            "Throttling error: too many tokens",
            overflow,
            not_overflow
        ));
        assert!(!is_overflow(
            "Service unavailable: too many tokens",
            overflow,
            not_overflow
        ));
        assert!(is_overflow(
            "x throttling error: too many tokens",
            overflow,
            not_overflow
        ));
        assert!(!is_overflow("too few tokens", overflow, not_overflow));
    }

    #[test]
    fn matches_any_accepts_one_of_the_phrases() {
        let phrases: &[&[&str]] = &[&["nothing"], &["a", "b"]];

        assert!(matches_any("x a y b", phrases));
        assert!(!matches_any("x b y a", phrases));
    }
}
