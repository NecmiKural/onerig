//! `/queue` and `/mute` (step 41): work lined up behind what a tab is doing,
//! and a tab whose messages reach the phone without a sound. Both work while
//! the tab is busy, on the screen and from the phone.
//!
//! Plain words sent to a busy tab steer the work in progress; `/queue` never
//! does. Each queued message gets a turn of its own, in order.

use onerig_core::store::local_time_text;

use super::state::Chat;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const MUTE_USAGE: &str = "usage: /mute [<n>m|<n>h|<n>d|off], up to 365 days";

impl Chat {
    /// Handles `/queue` and `/mute`; false for any other line.
    pub(super) fn queue_or_mute_line(&mut self, raw: &str, now: u64) -> bool {
        let (name, rest) = crate::remote::split_head(raw);
        let answer = match name {
            "/queue" => self.queue_line(rest),
            "/mute" => self.mute_line(rest, now),
            _ => return false,
        };
        self.push_system(&answer);
        true
    }

    fn queue_line(&mut self, rest: &str) -> String {
        match rest {
            "" => self.queue_text(),
            "clear" => {
                let dropped = std::mem::take(&mut self.later).len();
                format!("queue cleared: {dropped} message(s) dropped")
            }
            // A command would run later, when the owner is not looking.
            _ if rest.starts_with(['/', '@']) => {
                "only a message can wait: /queue <message>".to_string()
            }
            _ => {
                self.later.push(rest.to_string());
                format!("queued as {} — {}", self.later.len(), self.queue_state())
            }
        }
    }

    fn queue_text(&self) -> String {
        if self.later.is_empty() {
            return "the queue is empty — /queue <message> lines up work".to_string();
        }
        let mut text = format!("queue — {}", self.queue_state());
        for (index, message) in self.later.iter().enumerate() {
            text.push_str(&format!("\n  {}. {message}", index + 1));
        }
        text.push_str("\n/queue clear drops them");
        text
    }

    fn queue_state(&self) -> String {
        self.queue_waits()
            .unwrap_or_else(|| "starts now".to_string())
    }

    /// Why the first queued message does not start yet. After a failure or a
    /// pause the queue waits for the owner: the next message would meet the
    /// same quota or error, and one after another they would all be spent.
    pub(super) fn queue_waits(&self) -> Option<String> {
        if let Some(busy) = &self.main_busy {
            return Some(format!("goes on when {busy} finishes"));
        }
        if self.waiting_plan.is_some() {
            return Some("waits for the plan: /go approves it".to_string());
        }
        self.work_failed.then(|| {
            "waits: the last work did not finish; it goes on after the next that does".to_string()
        })
    }

    fn mute_line(&mut self, rest: &str, now: u64) -> String {
        let until = match rest {
            "off" => Some(0),
            "" => Some(u64::MAX),
            _ => span_ms(rest).map(|span| now.saturating_add(span)),
        };
        let Some(until) = until else {
            return MUTE_USAGE.to_string();
        };
        self.muted_until = until;
        let end = match until {
            0 => return "not muted: this tab's messages ring the phone again".to_string(),
            u64::MAX => "/mute off".to_string(),
            _ => local_time_text(until),
        };
        format!("muted until {end}: this tab's messages reach the phone without a sound")
    }

    /// Whether this tab's messages reach the phone without a sound at `now`.
    pub(super) fn is_muted(&self, now: u64) -> bool {
        now < self.muted_until
    }
}

/// `45m`, `2h` or `1d` in milliseconds, up to a year.
fn span_ms(text: &str) -> Option<u64> {
    let (count, unit) = [("m", 60 * 1000), ("h", 60 * 60 * 1000), ("d", DAY_MS)]
        .into_iter()
        .find_map(|(suffix, unit)| Some((text.strip_suffix(suffix)?, unit)))?;
    let span = count.parse::<u64>().ok()?.checked_mul(unit)?;
    (1..=365 * DAY_MS).contains(&span).then_some(span)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{EXAMPLE, parse};

    const NOW: u64 = 1_700_000_000_000;

    fn said(chat: &mut Chat, line: &str) -> String {
        let before = chat.lines.len();
        assert!(chat.queue_or_mute_line(line, NOW), "{line}");
        chat.lines[before..].join("\n")
    }

    fn chat() -> Chat {
        Chat::new(&parse(EXAMPLE, false).unwrap())
    }

    #[test]
    fn the_queue_takes_messages_lists_them_and_can_be_cleared() {
        let mut chat = chat();
        assert!(said(&mut chat, "/queue").contains("the queue is empty"));
        assert!(said(&mut chat, "/queue add tests").contains("queued as 1 — starts now"));

        chat.main_busy = Some("lead".into());
        let second = said(&mut chat, "/queue then the docs");
        assert!(
            second.contains("queued as 2 — goes on when lead finishes"),
            "{second}"
        );
        assert_eq!(chat.later, ["add tests", "then the docs"]);
        let list = said(&mut chat, "/queue");
        assert!(list.contains("1. add tests"), "{list}");
        assert!(list.contains("2. then the docs"), "{list}");

        assert!(said(&mut chat, "/queue clear").contains("2 message(s) dropped"));
        assert!(chat.later.is_empty());
    }

    #[test]
    fn a_command_cannot_wait_in_the_queue() {
        let mut chat = chat();
        for line in ["/queue /go", "/queue @w1 fix it"] {
            assert!(said(&mut chat, line).contains("only a message can wait"));
        }
        assert!(chat.later.is_empty());
        assert!(!chat.queue_or_mute_line("/queued", NOW));
        assert!(!chat.queue_or_mute_line("queue this", NOW));
    }

    #[test]
    fn a_mute_ends_by_itself_or_with_off() {
        let mut chat = chat();
        assert!(!chat.is_muted(NOW));

        assert!(said(&mut chat, "/mute").contains("muted until /mute off"));
        assert!(chat.is_muted(NOW + 400 * DAY_MS));
        assert!(said(&mut chat, "/mute off").contains("not muted"));
        assert!(!chat.is_muted(NOW));

        let answer = said(&mut chat, "/mute 2h");
        assert!(
            answer.contains(&local_time_text(NOW + 7_200_000)),
            "{answer}"
        );
        assert!(chat.is_muted(NOW + 7_199_999));
        assert!(!chat.is_muted(NOW + 7_200_000));
    }

    #[test]
    fn a_mute_that_is_not_a_time_changes_nothing() {
        let mut chat = chat();
        for line in [
            "/mute 0m",
            "/mute soon",
            "/mute 2",
            "/mute 2ğ",
            "/mute -1h",
            "/mute 366d",
            "/mute 99999999999999999999d",
        ] {
            assert!(said(&mut chat, line).contains(MUTE_USAGE), "{line}");
        }
        assert!(!chat.is_muted(NOW));
        assert_eq!(span_ms("45m"), Some(2_700_000));
        assert_eq!(span_ms("365d"), Some(365 * DAY_MS));
    }
}
