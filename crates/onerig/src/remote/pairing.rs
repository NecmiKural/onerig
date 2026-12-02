//! Pairing a phone with the chat screen: a six-digit code shown for five
//! minutes, three tries, private chats only (design section 2.2).

use serde_json::Value;

use super::random_u64;

/// How long a shown code stays valid.
const VALID_MS: u64 = 5 * 60 * 1000;
/// Wrong codes allowed before the attempt ends.
const TRIES: u8 = 3;

/// One pairing attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PART 2 offers a code from /remote pair.
pub(crate) struct Pairing {
    code: String,
    shown_at: u64,
    tries: u8,
}

/// The outcome of a `/pair <code>` message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PART 2 confirms, refuses or ends a pairing attempt.
pub(crate) enum PairResult {
    Paired {
        chat_id: i64,
        user_id: i64,
        first_name: String,
    },
    Wrong,
    Expired,
    Exhausted,
}

#[allow(dead_code)] // PART 2 offers and checks the pairing code.
impl Pairing {
    /// Starts an attempt now; `now` is Unix milliseconds.
    pub(crate) fn offer(now: u64) -> Self {
        let code = format!("{:06}", random_u64() % 1_000_000);
        Self {
            code,
            shown_at: now,
            tries: 0,
        }
    }

    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    /// Checks a code the owner typed in a Telegram update.
    pub(crate) fn try_code(&mut self, code: &str, update: &Value, now: u64) -> PairResult {
        if now.saturating_sub(self.shown_at) > VALID_MS {
            return PairResult::Expired;
        }
        if self.tries >= TRIES {
            return PairResult::Exhausted;
        }

        let message = update.get("message");
        let private = message
            .and_then(|message| message.get("chat"))
            .and_then(|chat| chat.get("type"))
            .and_then(Value::as_str)
            == Some("private");
        let chat_id = message
            .and_then(|message| message.get("chat"))
            .and_then(|chat| chat.get("id"))
            .and_then(Value::as_i64);
        let from = message.and_then(|message| message.get("from"));
        let user_id = from.and_then(|from| from.get("id")).and_then(Value::as_i64);
        let first_name = from
            .and_then(|from| from.get("first_name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        if private
            && code == self.code
            && let (Some(chat_id), Some(user_id)) = (chat_id, user_id)
        {
            return PairResult::Paired {
                chat_id,
                user_id,
                first_name,
            };
        }

        self.tries += 1;
        if self.tries >= TRIES {
            PairResult::Exhausted
        } else {
            PairResult::Wrong
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_700_000_000_000;

    fn private_message() -> Value {
        json!({
            "update_id": 1,
            "message": {
                "message_id": 1,
                "date": 1_700_000_000,
                "chat": { "id": 700, "type": "private" },
                "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
                "text": "/pair 123456"
            }
        })
    }

    #[test]
    fn the_offer_is_six_digits_and_start_now() {
        let pairing = Pairing::offer(NOW);
        assert_eq!(pairing.code().len(), 6);
        assert!(pairing.code().bytes().all(|byte| byte.is_ascii_digit()));
        assert_eq!(pairing.shown_at, NOW);
        assert_eq!(pairing.tries, 0);
    }

    #[test]
    fn the_right_code_in_a_private_chat_pairs_with_both_ids() {
        let mut pairing = Pairing::offer(NOW);
        let code = pairing.code().to_string();

        assert_eq!(
            pairing.try_code(&code, &private_message(), NOW + 1_000),
            PairResult::Paired {
                chat_id: 700,
                user_id: 800,
                first_name: "Owner".to_string(),
            }
        );
    }

    #[test]
    fn a_code_expires_after_five_minutes() {
        let mut pairing = Pairing::offer(NOW);
        let code = pairing.code().to_string();

        assert_eq!(
            pairing.try_code(&code, &private_message(), NOW + VALID_MS + 1),
            PairResult::Expired
        );
    }

    #[test]
    fn a_group_chat_never_pairs() {
        let mut pairing = Pairing::offer(NOW);
        let code = pairing.code().to_string();
        let mut group = private_message();
        group["message"]["chat"]["type"] = json!("group");

        assert_eq!(
            pairing.try_code(&code, &group, NOW + 1_000),
            PairResult::Wrong
        );
    }

    #[test]
    fn three_wrong_tries_end_the_attempt() {
        let mut pairing = Pairing::offer(NOW);

        assert_eq!(
            pairing.try_code("000000", &private_message(), NOW + 1),
            PairResult::Wrong
        );
        assert_eq!(
            pairing.try_code("000001", &private_message(), NOW + 2),
            PairResult::Wrong
        );
        assert_eq!(
            pairing.try_code("000002", &private_message(), NOW + 3),
            PairResult::Exhausted
        );
        let code = pairing.code().to_string();
        assert_eq!(
            pairing.try_code(&code, &private_message(), NOW + 4),
            PairResult::Exhausted
        );
    }
}
