//! The Telegram Bot API behind a small trait, plus the poller and sender
//! threads (design sections 2.3 and 2.8).
//!
//! No URL and no API error text ever leaves this module: the token sits in a
//! private field and every failure is reduced to a kind.

use std::fmt;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::Outbound;
use super::split_outbound;

/// Long-poll seconds Telegram should hold a request open.
const POLL_TIMEOUT_SECS: u64 = 10;
/// A replacement screen may still be polling for this long after start.
const CONFLICT_WINDOW_MS: u64 = 30_000;
/// Wait between 409 retries.
const CONFLICT_RETRY_MS: u64 = 2_000;
/// First wait after another error; doubles up to `MAX_BACKOFF_MS`.
const FIRST_BACKOFF_MS: u64 = 2_000;
const MAX_BACKOFF_MS: u64 = 60_000;
/// At most one message per second.
const SEND_INTERVAL_MS: u64 = 1_000;
/// How often an idle sender looks for new messages.
const SENDER_IDLE_MS: u64 = 50;

pub(crate) const STATE_POLLING: &str = "telegram";
pub(crate) const STATE_RETRYING: &str = "retrying";
pub(crate) const STATE_TOKEN_REFUSED: &str = "the Telegram token was refused";
pub(crate) const STATE_OTHER_READER: &str = "another program is reading this bot";

/// A failure reduced to its kind. Display never includes a URL or a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PART 2 shows these kinds on the screen.
pub(crate) enum ApiError {
    Network,
    Http(u16),
    Timeout,
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network => formatter.write_str("network"),
            Self::Http(code) => write!(formatter, "HTTP {code}"),
            Self::Timeout => formatter.write_str("timeout"),
        }
    }
}

impl std::error::Error for ApiError {}

/// The two calls onerig makes. Tests supply a fake.
#[allow(dead_code)] // PART 2 uses the trait so tests can fake Telegram.
pub(crate) trait BotApi {
    fn get_updates(
        &mut self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Value>, ApiError>;
    fn send_message(&mut self, chat_id: i64, text: &str) -> Result<(), ApiError>;
}

/// The only code that knows the token.
#[allow(dead_code)] // PART 2 builds the only implementation at start.
pub(crate) struct UreqBot {
    token: String,
    agent: ureq::Agent,
}

#[allow(dead_code)] // PART 2 builds the bot that polls and sends.
impl UreqBot {
    pub(crate) fn new(token: impl Into<String>) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(30)))
            .build();
        Self {
            token: token.into(),
            agent: ureq::Agent::new_with_config(config),
        }
    }

    fn call(&mut self, method: &str, payload: &Value) -> Result<Value, ApiError> {
        let url = format!("https://api.telegram.org/bot{}/{}", self.token, method);
        let body = serde_json::to_string(payload).map_err(|_| ApiError::Network)?;
        let mut response = self
            .agent
            .post(&url)
            .header("content-type", "application/json")
            .send(body)
            .map_err(map_ureq_error)?;
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|_| ApiError::Network)?;
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Network)?;
        if value.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(value);
        }
        match value.get("error_code").and_then(Value::as_u64) {
            Some(code) => Err(ApiError::Http(u16::try_from(code).unwrap_or(0))),
            None => Err(ApiError::Network),
        }
    }
}

fn map_ureq_error(error: ureq::Error) -> ApiError {
    match error {
        ureq::Error::StatusCode(code) => ApiError::Http(code),
        ureq::Error::Timeout(_) => ApiError::Timeout,
        _ => ApiError::Network,
    }
}

impl BotApi for UreqBot {
    fn get_updates(
        &mut self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Value>, ApiError> {
        let mut payload = json!({
            "timeout": timeout_secs,
            "allowed_updates": ["message"],
        });
        if let Some(offset) = offset {
            payload["offset"] = json!(offset);
        }
        let value = self.call("getUpdates", &payload)?;
        Ok(value
            .get("result")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    fn send_message(&mut self, chat_id: i64, text: &str) -> Result<(), ApiError> {
        self.call("sendMessage", &json!({ "chat_id": chat_id, "text": text }))?;
        Ok(())
    }
}

/// Time and sleep, injectable so the thread tests run instantly.
#[allow(dead_code)] // PART 2 passes the real clock to the two threads.
pub(crate) trait Clock {
    /// Unix milliseconds.
    fn now_ms(&self) -> u64;
    fn sleep_ms(&self, milliseconds: u64);
}

#[allow(dead_code)] // PART 2 passes the real clock to the two threads.
pub(crate) struct RealClock;

impl Clock for RealClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64)
    }

    fn sleep_ms(&self, milliseconds: u64) {
        std::thread::sleep(Duration::from_millis(milliseconds));
    }
}

/// Polls Telegram until the screen quits or a permanent error stops it.
/// Old updates are skipped first, so messages sent while onerig was closed
/// are not replayed.
#[allow(dead_code)] // PART 2 starts the poller thread.
pub(crate) fn run_poller(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    quit: &dyn Fn() -> bool,
    on_update: &mut dyn FnMut(Value),
    on_state: &mut dyn FnMut(&str),
) {
    let started = clock.now_ms();
    let mut offset: Option<i64> = Some(-1);
    let mut skipping = true;
    let mut backoff = FIRST_BACKOFF_MS;
    let mut state = "";

    loop {
        if quit() {
            return;
        }
        let result = if skipping {
            api.get_updates(Some(-1), 0)
        } else {
            api.get_updates(offset, POLL_TIMEOUT_SECS)
        };
        match result {
            Ok(updates) => {
                backoff = FIRST_BACKOFF_MS;
                let last = updates
                    .iter()
                    .filter_map(|update| update.get("update_id").and_then(Value::as_i64))
                    .max();
                if skipping {
                    offset = Some(last.map_or(0, |id| id + 1));
                    skipping = false;
                } else {
                    if let Some(id) = last {
                        offset = Some(id + 1);
                    }
                    for update in updates {
                        on_update(update);
                    }
                }
                change_state(&mut state, on_state, STATE_POLLING);
            }
            Err(error) => match error_action(&error, clock.now_ms(), started, &mut backoff) {
                Action::Stop(reason) => {
                    change_state(&mut state, on_state, reason);
                    return;
                }
                Action::Retry(milliseconds) => {
                    change_state(&mut state, on_state, STATE_RETRYING);
                    clock.sleep_ms(milliseconds);
                }
            },
        }
    }
}

enum Action {
    Stop(&'static str),
    Retry(u64),
}

fn error_action(error: &ApiError, now: u64, started: u64, backoff: &mut u64) -> Action {
    match *error {
        ApiError::Http(401) => Action::Stop(STATE_TOKEN_REFUSED),
        ApiError::Http(409) => {
            if now.saturating_sub(started) < CONFLICT_WINDOW_MS {
                Action::Retry(CONFLICT_RETRY_MS)
            } else {
                Action::Stop(STATE_OTHER_READER)
            }
        }
        _ => {
            let wait = *backoff;
            *backoff = (*backoff * 2).min(MAX_BACKOFF_MS);
            Action::Retry(wait)
        }
    }
}

fn change_state(current: &mut &'static str, on_state: &mut dyn FnMut(&str), next: &'static str) {
    if *current != next {
        *current = next;
        on_state(next);
    }
}

/// Sends outbound messages, joining the ones already waiting and keeping at
/// most one message per second.
#[allow(dead_code)] // PART 2 starts the sender thread.
pub(crate) fn run_sender(
    api: &mut dyn BotApi,
    rx: &Receiver<Outbound>,
    clock: &dyn Clock,
    quit: &dyn Fn() -> bool,
) {
    let mut last_sent = None;
    let mut pending = None;

    loop {
        if quit() {
            return;
        }
        let first = match pending.take() {
            Some(outbound) => outbound,
            None => match rx.try_recv() {
                Ok(outbound) => outbound,
                Err(TryRecvError::Empty) => {
                    clock.sleep_ms(SENDER_IDLE_MS);
                    continue;
                }
                Err(TryRecvError::Disconnected) => return,
            },
        };
        let chat_id = first.chat_id;
        let mut texts = vec![first.text];
        while let Ok(next) = rx.try_recv() {
            if next.chat_id == chat_id {
                texts.push(next.text);
            } else {
                pending = Some(next);
                break;
            }
        }
        let joined = texts.join("\n");
        for part in split_outbound(&joined) {
            wait_for_slot(&mut last_sent, clock);
            let _ = api.send_message(chat_id, &part);
            last_sent = Some(clock.now_ms());
        }
    }
}

fn wait_for_slot(last_sent: &mut Option<u64>, clock: &dyn Clock) {
    if let Some(last) = *last_sent {
        let elapsed = clock.now_ms().saturating_sub(last);
        if elapsed < SEND_INTERVAL_MS {
            clock.sleep_ms(SEND_INTERVAL_MS - elapsed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::mpsc::{Sender, channel};

    #[derive(Default)]
    struct FakeClock {
        now: Cell<u64>,
        sleeps: RefCell<Vec<u64>>,
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }

        fn sleep_ms(&self, milliseconds: u64) {
            self.sleeps.borrow_mut().push(milliseconds);
            self.now.set(self.now.get() + milliseconds);
        }
    }

    struct FakeApi {
        responses: VecDeque<Result<Vec<Value>, ApiError>>,
        calls: Vec<(Option<i64>, u64)>,
        sent: Vec<(i64, String)>,
        sent_count: Rc<Cell<usize>>,
        next_on_send: VecDeque<Outbound>,
        outbound: Option<Sender<Outbound>>,
    }

    impl Default for FakeApi {
        fn default() -> Self {
            Self {
                responses: VecDeque::new(),
                calls: Vec::new(),
                sent: Vec::new(),
                sent_count: Rc::new(Cell::new(0)),
                next_on_send: VecDeque::new(),
                outbound: None,
            }
        }
    }

    impl BotApi for FakeApi {
        fn get_updates(
            &mut self,
            offset: Option<i64>,
            timeout_secs: u64,
        ) -> Result<Vec<Value>, ApiError> {
            self.calls.push((offset, timeout_secs));
            self.responses.pop_front().unwrap_or(Ok(Vec::new()))
        }

        fn send_message(&mut self, chat_id: i64, text: &str) -> Result<(), ApiError> {
            self.sent.push((chat_id, text.to_string()));
            self.sent_count.set(self.sent_count.get() + 1);
            if let (Some(next), Some(outbound)) = (self.next_on_send.pop_front(), &self.outbound) {
                outbound.send(next).unwrap();
            }
            Ok(())
        }
    }

    #[test]
    fn old_updates_are_skipped_and_offsets_advance() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(vec![
            json!({ "update_id": 5 }),
            json!({ "update_id": 6 }),
        ]));
        api.responses.push_back(Ok(vec![json!({ "update_id": 8 })]));
        let got = RefCell::new(Vec::new());
        let states = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 3
        };

        run_poller(
            &mut api,
            &clock,
            &quit,
            &mut |update| got.borrow_mut().push(update),
            &mut |state| states.borrow_mut().push(state.to_string()),
        );

        assert_eq!(api.calls, vec![(Some(-1), 0), (Some(7), 10), (Some(9), 10)]);
        assert_eq!(got.borrow().len(), 1);
        assert_eq!(got.borrow()[0]["update_id"], json!(8));
        assert_eq!(&*states.borrow(), &[STATE_POLLING]);
    }

    #[test]
    fn a_refused_token_stops_the_poller() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        api.responses.push_back(Err(ApiError::Http(401)));
        let states = RefCell::new(Vec::new());

        run_poller(&mut api, &clock, &|| false, &mut |_| {}, &mut |state| {
            states.borrow_mut().push(state.to_string())
        });

        assert_eq!(api.calls.len(), 2);
        assert_eq!(
            states.borrow().last().map(String::as_str),
            Some(STATE_TOKEN_REFUSED)
        );
    }

    #[test]
    fn a_conflict_is_retried_for_thirty_seconds_and_then_stops() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        for _ in 0..20 {
            api.responses.push_back(Err(ApiError::Http(409)));
        }
        let states = RefCell::new(Vec::new());

        run_poller(&mut api, &clock, &|| false, &mut |_| {}, &mut |state| {
            states.borrow_mut().push(state.to_string())
        });

        assert_eq!(clock.now_ms(), CONFLICT_WINDOW_MS);
        assert_eq!(
            states.borrow().last().map(String::as_str),
            Some(STATE_OTHER_READER)
        );
        assert!(api.calls.len() > 2);
    }

    #[test]
    fn other_errors_back_off_from_two_to_sixty_seconds() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        api.responses.push_back(Err(ApiError::Network));
        api.responses.push_back(Err(ApiError::Http(500)));
        api.responses.push_back(Ok(vec![json!({ "update_id": 1 })]));
        let got = RefCell::new(Vec::new());
        let states = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 6
        };

        run_poller(
            &mut api,
            &clock,
            &quit,
            &mut |update| got.borrow_mut().push(update),
            &mut |state| states.borrow_mut().push(state.to_string()),
        );

        assert_eq!(&*clock.sleeps.borrow(), &[2_000, 4_000]);
        assert_eq!(
            &*states.borrow(),
            &[STATE_POLLING, STATE_RETRYING, STATE_POLLING]
        );
        assert_eq!(got.borrow().len(), 1);
    }

    #[test]
    fn the_backoff_caps_at_sixty_seconds() {
        let mut backoff = FIRST_BACKOFF_MS;
        let waits: Vec<u64> = (0..7)
            .map(
                |_| match error_action(&ApiError::Network, 0, 0, &mut backoff) {
                    Action::Retry(milliseconds) => milliseconds,
                    Action::Stop(_) => panic!("a network error must be retried"),
                },
            )
            .collect();

        assert_eq!(waits, [2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]);
    }

    #[test]
    fn quitting_before_a_poll_makes_no_call() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();

        run_poller(&mut api, &clock, &|| true, &mut |_| {}, &mut |_| {});

        assert!(api.calls.is_empty());
    }

    #[test]
    fn states_and_errors_never_contain_the_token() {
        const TOKEN: &str = "987654:test-secret-token";
        let _bot = UreqBot::new(TOKEN);
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        api.responses.push_back(Err(ApiError::Http(401)));
        let states = RefCell::new(Vec::new());

        run_poller(&mut api, &clock, &|| false, &mut |_| {}, &mut |state| {
            states.borrow_mut().push(state.to_string())
        });

        for state in states.borrow().iter() {
            assert!(!state.contains(TOKEN));
        }
        for error in [ApiError::Network, ApiError::Http(401), ApiError::Timeout] {
            assert!(!error.to_string().contains(TOKEN));
            assert!(!format!("{error:?}").contains(TOKEN));
        }
    }

    #[test]
    fn the_sender_joins_messages_that_wait() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound {
            chat_id: 700,
            text: "first".to_string(),
        })
        .unwrap();
        tx.send(Outbound {
            chat_id: 700,
            text: "second".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);

        run_sender(&mut api, &rx, &clock, &|| sent_count.get() >= 1);

        assert_eq!(api.sent, vec![(700, "first\nsecond".to_string())]);
        assert!(clock.sleeps.borrow().is_empty());
    }

    #[test]
    fn the_sender_keeps_one_message_per_second() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound {
            chat_id: 700,
            text: "one".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);
        api.outbound = Some(tx.clone());
        api.next_on_send.push_back(Outbound {
            chat_id: 700,
            text: "two".to_string(),
        });
        api.next_on_send.push_back(Outbound {
            chat_id: 700,
            text: "three".to_string(),
        });

        run_sender(&mut api, &rx, &clock, &|| sent_count.get() >= 3);

        assert_eq!(api.sent.len(), 3);
        assert_eq!(&*clock.sleeps.borrow(), &[1_000, 1_000]);
    }
}
