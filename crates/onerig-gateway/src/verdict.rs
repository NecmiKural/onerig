//! What one upstream answer says about its key and its member (design
//! section 4.4). Pure: no state, no I/O.

/// What one upstream answer says about its key and its member (design 4.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 2xx and a first event that is not an error.
    Ready,
    /// A 4xx the table does not name (and any status it does not name): the
    /// request is at fault; the answer goes to the harness unchanged and the
    /// member stays ready.
    PassOn,
    /// The key's balance or quota is spent: tried again after 30 minutes.
    KeySpent,
    /// The member is rate limited until this time (milliseconds since the
    /// Unix epoch).
    RateLimited { until_ms: u64 },
    /// The key was refused (401): until the gateway restarts.
    KeyRefused,
    /// A starred row: the member cools for this many milliseconds, or until
    /// restart (`None`).
    Cool { for_ms: Option<u64> },
}

impl Verdict {
    /// The starred rows of 4.4 (`Cool`): applied only after the request
    /// ends, and not at all when every member tried failed with one.
    pub fn is_starred(&self) -> bool {
        matches!(self, Self::Cool { .. })
    }

    /// Whether the request moves on to the next member (everything but
    /// `Ready` and `PassOn`).
    pub fn fails_over(&self) -> bool {
        !matches!(self, Self::Ready | Self::PassOn)
    }
}

pub const SPENT_RETRY_MS: u64 = 30 * 60 * 1000;
pub const RATE_LIMIT_DEFAULT_MS: u64 = 60 * 1000;
pub const SERVER_COOL_MS: u64 = 30 * 1000;
pub const FORBIDDEN_COOL_MS: u64 = 5 * 60 * 1000;

/// The words a body uses to say the balance or quota is spent.
const SPENT_WORDS: [&str; 6] = [
    "credit balance",
    "insufficient balance",
    "usage limit",
    "billing",
    "budget",
    "quota",
];

/// The verdict on an answer's status, its (lowercased) headers and its body;
/// `model` is the member's model.
pub fn of_status(
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    model: &str,
    now_ms: u64,
) -> Verdict {
    if (200..=299).contains(&status) {
        return Verdict::Ready;
    }
    match status {
        402 => Verdict::KeySpent,
        429 => of_429(headers, body, now_ms),
        401 => Verdict::KeyRefused,
        404 => of_404(body, model),
        400 | 403 | 422 => of_client_error(status, body),
        500 | 502 | 503 | 504 | 529 => Verdict::Cool {
            for_ms: Some(SERVER_COOL_MS),
        },
        _ => Verdict::PassOn,
    }
}

fn of_client_error(status: u16, body: &[u8]) -> Verdict {
    if says_spent(body) {
        return Verdict::KeySpent;
    }
    if status == 403 {
        Verdict::Cool {
            for_ms: Some(FORBIDDEN_COOL_MS),
        }
    } else {
        Verdict::PassOn
    }
}

fn of_404(body: &[u8], model: &str) -> Verdict {
    if names_model(body, model) {
        Verdict::Cool { for_ms: None }
    } else {
        Verdict::PassOn
    }
}

fn of_429(headers: &[(String, String)], body: &[u8], now_ms: u64) -> Verdict {
    if body_text(body).contains("insufficient_quota") {
        Verdict::KeySpent
    } else {
        Verdict::RateLimited {
            until_ms: rate_limit_until(headers, now_ms),
        }
    }
}

/// The verdict on a 2xx stream whose first event is an error of `kind`
/// (`sse::error_kind`).
pub fn of_first_event(kind: &str, headers: &[(String, String)], now_ms: u64) -> Verdict {
    match kind {
        "rate_limit_error" => Verdict::RateLimited {
            until_ms: rate_limit_until(headers, now_ms),
        },
        "overloaded_error" | "api_error" | "response.failed" | "server_error" => Verdict::Cool {
            for_ms: Some(SERVER_COOL_MS),
        },
        _ => Verdict::PassOn,
    }
}

/// A connect error or a time limit of 4.3.
pub fn of_transport_error() -> Verdict {
    Verdict::Cool {
        for_ms: Some(SERVER_COOL_MS),
    }
}

fn body_text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).to_lowercase()
}

fn says_spent(body: &[u8]) -> bool {
    let text = body_text(body);
    SPENT_WORDS.iter().any(|word| text.contains(word))
}

fn names_model(body: &[u8], model: &str) -> bool {
    String::from_utf8_lossy(body).contains(model)
}

/// The time a rate limit ends: `retry-after`, else the reset header of the
/// first spent Anthropic or OpenAI limit, else 60 s from now.
fn rate_limit_until(headers: &[(String, String)], now_ms: u64) -> u64 {
    if let Some(seconds) = header_value(headers, "retry-after").and_then(parse_seconds) {
        return now_ms.saturating_add(seconds.saturating_mul(1000));
    }
    if let Some(at_ms) = anthropic_reset(headers) {
        return at_ms;
    }
    if let Some(duration_ms) = openai_reset(headers) {
        return now_ms.saturating_add(duration_ms);
    }
    now_ms.saturating_add(RATE_LIMIT_DEFAULT_MS)
}

/// The value of a header (names are lowercase), if it is there.
pub(crate) fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn parse_seconds(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok()
}

const ANTHROPIC_PREFIX: &str = "anthropic-ratelimit-";

/// The latest `anthropic-ratelimit-<x>-reset` of a limit whose remaining is
/// 0.
fn anthropic_reset(headers: &[(String, String)]) -> Option<u64> {
    let mut latest = None;
    for (name, value) in headers {
        let Some(rest) = name.strip_prefix(ANTHROPIC_PREFIX) else {
            continue;
        };
        let Some(limit) = rest.strip_suffix("-remaining") else {
            continue;
        };
        if value.trim() != "0" {
            continue;
        }
        let reset_name = format!("{ANTHROPIC_PREFIX}{limit}-reset");
        let Some(reset) = header_value(headers, &reset_name) else {
            continue;
        };
        let Some(at_ms) = onerig_core::store::parse_utc_ms(reset.trim()) else {
            continue;
        };
        latest = Some(latest.map_or(at_ms, |best: u64| best.max(at_ms)));
    }
    latest
}

const OPENAI_REMAINING: &str = "x-ratelimit-remaining-";
const OPENAI_RESET: &str = "x-ratelimit-reset-";

/// The longest `x-ratelimit-reset-<x>` of a limit whose remaining is 0.
fn openai_reset(headers: &[(String, String)]) -> Option<u64> {
    let mut latest = None;
    for (name, value) in headers {
        let Some(limit) = name.strip_prefix(OPENAI_REMAINING) else {
            continue;
        };
        if value.trim() != "0" {
            continue;
        }
        let reset_name = format!("{OPENAI_RESET}{limit}");
        let Some(reset) = header_value(headers, &reset_name) else {
            continue;
        };
        let Some(duration_ms) = parse_duration(reset.trim()) else {
            continue;
        };
        latest = Some(latest.map_or(duration_ms, |best: u64| best.max(duration_ms)));
    }
    latest
}

/// A duration like `20ms`, `1s`, `6m0s` or `1h2m3.5s` in milliseconds.
fn parse_duration(text: &str) -> Option<u64> {
    let mut total_ms = 0.0;
    let mut rest = text;
    while !rest.is_empty() {
        let split = rest
            .find(|character: char| !character.is_ascii_digit() && character != '.')
            .unwrap_or(rest.len());
        let number: f64 = rest[..split].parse().ok()?;
        let (unit_ms, after) = unit(&rest[split..])?;
        total_ms += number * unit_ms;
        rest = after;
    }
    (!text.is_empty()).then_some(total_ms as u64)
}

/// The unit at the start of `text` in milliseconds, and what follows it.
fn unit(text: &str) -> Option<(f64, &str)> {
    const UNITS: [(&str, f64); 4] = [
        ("ms", 1.0),
        ("h", 3_600_000.0),
        ("m", 60_000.0),
        ("s", 1_000.0),
    ];
    UNITS
        .iter()
        .find_map(|(name, unit_ms)| text.strip_prefix(name).map(|after| (*unit_ms, after)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn status(status: u16, body: &str) -> Verdict {
        of_status(status, &[], body.as_bytes(), "the-model", 0)
    }

    #[test]
    fn a_2xx_is_ready() {
        for status in [200, 201, 204, 299] {
            assert_eq!(status_of(status), Verdict::Ready, "{status}");
        }
    }

    fn status_of(status: u16) -> Verdict {
        of_status(status, &[], b"", "the-model", 0)
    }

    #[test]
    fn a_402_is_a_spent_key() {
        assert_eq!(status(402, ""), Verdict::KeySpent);
    }

    #[test]
    fn a_429_with_insufficient_quota_is_a_spent_key() {
        assert_eq!(
            status(429, r#"{"error":{"code":"insufficient_quota"}}"#),
            Verdict::KeySpent
        );
    }

    #[test]
    fn any_other_429_rate_limits_until_the_default() {
        assert_eq!(
            status(429, "too many"),
            Verdict::RateLimited {
                until_ms: RATE_LIMIT_DEFAULT_MS
            }
        );
    }

    #[test]
    fn a_400_with_a_credit_balance_message_is_a_spent_key() {
        assert_eq!(
            status(400, "Your credit balance is too low to make this request"),
            Verdict::KeySpent
        );
    }

    #[test]
    fn a_400_with_a_usage_limit_message_is_a_spent_key() {
        assert_eq!(
            status(
                400,
                "You have reached your specified API usage limits. Please try again later."
            ),
            Verdict::KeySpent
        );
    }

    #[test]
    fn a_422_with_budget_is_a_spent_key() {
        assert_eq!(
            status(422, r#"{"error":{"message":"budget exceeded"}}"#),
            Verdict::KeySpent
        );
    }

    #[test]
    fn a_403_with_a_spent_word_is_a_spent_key() {
        assert_eq!(status(403, "insufficient balance"), Verdict::KeySpent);
    }

    #[test]
    fn a_403_without_a_spent_word_cools_for_five_minutes() {
        assert_eq!(
            status(403, "forbidden"),
            Verdict::Cool {
                for_ms: Some(FORBIDDEN_COOL_MS)
            }
        );
    }

    #[test]
    fn a_401_is_a_refused_key() {
        assert_eq!(status(401, ""), Verdict::KeyRefused);
    }

    #[test]
    fn the_server_statuses_cool_for_thirty_seconds() {
        for status in [500, 502, 503, 504, 529] {
            assert_eq!(
                status_of(status),
                Verdict::Cool {
                    for_ms: Some(SERVER_COOL_MS)
                },
                "{status}"
            );
        }
    }

    #[test]
    fn a_404_naming_the_model_cools_until_restart() {
        assert_eq!(
            status(404, "the model `the-model` does not exist"),
            Verdict::Cool { for_ms: None }
        );
    }

    #[test]
    fn a_404_without_the_model_passes_on() {
        assert_eq!(status(404, "not found"), Verdict::PassOn);
    }

    #[test]
    fn an_unnamed_status_passes_on() {
        assert_eq!(status(418, "teapot"), Verdict::PassOn);
    }

    #[test]
    fn a_retry_after_is_whole_seconds_from_now() {
        let verdict = of_status(
            429,
            &headers(&[("retry-after", "7")]),
            b"",
            "the-model",
            1_000,
        );

        assert_eq!(
            verdict,
            Verdict::RateLimited {
                until_ms: 1_000 + 7_000
            }
        );
    }

    #[test]
    fn the_anthropic_reset_of_a_spent_limit_is_used() {
        let reset = "2026-01-01T00:00:05Z";
        let expected = onerig_core::store::parse_utc_ms(reset).unwrap();
        let verdict = of_status(
            429,
            &headers(&[
                ("anthropic-ratelimit-requests-remaining", "0"),
                ("anthropic-ratelimit-requests-reset", reset),
            ]),
            b"",
            "the-model",
            0,
        );

        assert_eq!(verdict, Verdict::RateLimited { until_ms: expected });
    }

    #[test]
    fn the_openai_reset_of_a_spent_limit_is_a_duration_from_now() {
        let verdict = of_status(
            429,
            &headers(&[
                ("x-ratelimit-remaining-tokens", "0"),
                ("x-ratelimit-reset-tokens", "6m0s"),
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "20ms"),
            ]),
            b"",
            "the-model",
            1_000,
        );

        assert_eq!(
            verdict,
            Verdict::RateLimited {
                until_ms: 1_000 + 6 * 60 * 1000
            }
        );
    }

    #[test]
    fn the_later_of_two_spent_anthropic_limits_wins() {
        let early = "2026-01-01T00:00:05Z";
        let late = "2026-01-01T00:00:09Z";
        let expected = onerig_core::store::parse_utc_ms(late).unwrap();
        let verdict = of_status(
            429,
            &headers(&[
                ("anthropic-ratelimit-requests-remaining", "0"),
                ("anthropic-ratelimit-requests-reset", late),
                ("anthropic-ratelimit-tokens-remaining", "0"),
                ("anthropic-ratelimit-tokens-reset", early),
            ]),
            b"",
            "the-model",
            0,
        );

        assert_eq!(verdict, Verdict::RateLimited { until_ms: expected });
    }

    #[test]
    fn a_limit_that_is_not_spent_is_ignored() {
        let verdict = of_status(
            429,
            &headers(&[
                ("anthropic-ratelimit-requests-remaining", "1"),
                ("anthropic-ratelimit-requests-reset", "2026-01-01T00:00:05Z"),
                ("x-ratelimit-remaining-tokens", "2"),
                ("x-ratelimit-reset-tokens", "6m0s"),
            ]),
            b"",
            "the-model",
            0,
        );

        assert_eq!(
            verdict,
            Verdict::RateLimited {
                until_ms: RATE_LIMIT_DEFAULT_MS
            }
        );
    }

    #[test]
    fn a_rate_limit_with_no_headers_is_sixty_seconds() {
        assert_eq!(
            status(429, "slow down"),
            Verdict::RateLimited {
                until_ms: RATE_LIMIT_DEFAULT_MS
            }
        );
    }

    #[test]
    fn each_duration_form_parses() {
        assert_eq!(parse_duration("20ms"), Some(20));
        assert_eq!(parse_duration("1s"), Some(1_000));
        assert_eq!(parse_duration("6m0s"), Some(360_000));
        assert_eq!(parse_duration("1h2m3.5s"), Some(3_723_500));
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn a_duration_without_a_unit_is_none() {
        assert_eq!(parse_duration("5"), None);
        assert_eq!(parse_duration("1x"), None);
    }

    #[test]
    fn a_duration_without_a_number_is_none() {
        assert_eq!(parse_duration("s"), None);
    }

    #[test]
    fn an_empty_duration_is_none() {
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn consecutive_units_and_a_fraction_parse() {
        assert_eq!(parse_duration("1s500ms"), Some(1_500));
        assert_eq!(parse_duration("1.5s"), Some(1_500));
        assert_eq!(parse_duration("2h"), Some(7_200_000));
    }

    #[test]
    fn each_first_event_kind_gets_its_verdict() {
        let headers = headers(&[("retry-after", "5")]);

        assert_eq!(
            of_first_event("rate_limit_error", &headers, 0),
            Verdict::RateLimited { until_ms: 5_000 }
        );
        for kind in [
            "overloaded_error",
            "api_error",
            "response.failed",
            "server_error",
        ] {
            assert_eq!(
                of_first_event(kind, &headers, 0),
                Verdict::Cool {
                    for_ms: Some(SERVER_COOL_MS)
                },
                "{kind}"
            );
        }
        assert_eq!(
            of_first_event("something_else", &headers, 0),
            Verdict::PassOn
        );
    }

    #[test]
    fn a_transport_error_cools_for_thirty_seconds() {
        assert_eq!(
            of_transport_error(),
            Verdict::Cool {
                for_ms: Some(SERVER_COOL_MS)
            }
        );
    }

    #[test]
    fn only_cool_is_starred_and_only_ready_and_pass_on_stay() {
        assert!(Verdict::Cool { for_ms: None }.is_starred());
        assert!(!Verdict::KeySpent.is_starred());
        assert!(!Verdict::Ready.fails_over());
        assert!(!Verdict::PassOn.fails_over());
        assert!(Verdict::KeyRefused.fails_over());
        assert!(Verdict::KeySpent.fails_over());
        assert!(Verdict::RateLimited { until_ms: 0 }.fails_over());
    }
}
