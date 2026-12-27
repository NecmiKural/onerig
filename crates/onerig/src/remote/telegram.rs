//! The Telegram Bot API behind a small trait, plus the poller and sender
//! threads (design sections 2.3 and 2.8).
//!
//! No URL and no API error text ever leaves this module: the token sits in a
//! private field and every failure is reduced to a kind.

use std::collections::VecDeque;
use std::fmt;
use std::io::Read;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::Outbound;
use super::{BotEvent, PHONE_COMMANDS, PhoneCommand, inline_keyboard, split_outbound};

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
/// How long a quit lets the sender empty what is already queued.
const SENDER_DRAIN_MS: u64 = 3_000;

pub(crate) const STATE_POLLING: &str = "telegram";
pub(crate) const STATE_RETRYING: &str = "retrying";
pub(crate) const STATE_TOKEN_REFUSED: &str = "the Telegram token was refused";
pub(crate) const STATE_OTHER_READER: &str = "another program is reading this bot";

/// A failure reduced to its kind. Display never includes a URL or a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiError {
    Network,
    Http(u16),
    RateLimited(u64),
    Timeout,
    /// A send into a topic the owner deleted (design 11.5).
    ThreadGone,
    /// An edit that changes nothing (Telegram answers TOPIC_NOT_MODIFIED).
    NotModified,
    /// A downloaded file exceeded the attachment size limit.
    TooLarge,
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network => formatter.write_str("network"),
            Self::Http(code) => write!(formatter, "HTTP {code}"),
            Self::RateLimited(seconds) => write!(formatter, "HTTP 429, retry after {seconds}s"),
            Self::Timeout => formatter.write_str("timeout"),
            Self::ThreadGone => formatter.write_str("topic gone"),
            Self::NotModified => formatter.write_str("not modified"),
            Self::TooLarge => formatter.write_str("file is over 10 MB"),
        }
    }
}

impl std::error::Error for ApiError {}

/// The calls onerig makes. Tests supply a fake.
pub(crate) trait BotApi {
    fn get_updates(
        &mut self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Value>, ApiError>;
    /// `sendMessage`, with the id of the message it made (the progress line
    /// is edited in place by that id). A `quiet` one makes no sound.
    fn send_message(
        &mut self,
        chat_id: i64,
        thread: Option<i64>,
        text: &str,
        reply_markup: Option<&Value>,
        quiet: bool,
    ) -> Result<i64, ApiError>;
    /// `editMessageText` for the progress line.
    fn edit_message_text(
        &mut self,
        chat_id: i64,
        message_id: i64,
        text: &str,
    ) -> Result<(), ApiError>;
    /// `deleteMessage` for the progress line of a tab that stopped working.
    fn delete_message(&mut self, chat_id: i64, message_id: i64) -> Result<(), ApiError>;
    /// `sendChatAction` `typing` in a chat, or in its topic when `thread`
    /// is set. The indicator lapses after about five seconds.
    fn send_chat_action(&mut self, chat_id: i64, thread: Option<i64>) -> Result<(), ApiError>;
    fn answer_callback_query(
        &mut self,
        callback_id: &str,
        text: Option<&str>,
    ) -> Result<(), ApiError>;
    fn set_my_commands(&mut self, chat_id: i64, commands: &[PhoneCommand]) -> Result<(), ApiError>;
    /// getMe, reduced to a `BotEvent::Me`.
    fn get_me(&mut self) -> Result<BotEvent, ApiError>;
    fn set_my_settings(&mut self, topics: bool) -> Result<(), ApiError>;
    fn edit_forum_topic(&mut self, chat_id: i64, thread: i64, name: &str) -> Result<(), ApiError>;
    /// createForumTopic, reduced to the new thread id (design 11.4).
    fn create_forum_topic(&mut self, chat_id: i64, name: &str) -> Result<i64, ApiError>;
    /// Downloads a photo or image document through `getFile`, capped at `attachments::LIMIT`.
    fn download_file(&mut self, file_id: &str) -> Result<Vec<u8>, ApiError>;
}

/// The only code that knows the token.
pub(crate) struct UreqBot {
    token: String,
    agent: ureq::Agent,
}

impl UreqBot {
    pub(crate) fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            agent: ureq::Agent::new_with_config(agent_config()),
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
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|_| ApiError::Network)?;
        read_response(status, &text)
    }
}

/// The HTTP settings: platform certificates, 30 seconds per call, and an
/// error reply returned as a response so `read_response` sees its body.
pub(crate) fn agent_config() -> ureq::config::Config {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
}

/// A Bot API reply reduced to its result or an error kind (design 11.5).
fn read_response(status: u16, body: &str) -> Result<Value, ApiError> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Err(non_json_error(status));
    };
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(value);
    }
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if description.ends_with("message thread not found") {
        return Err(ApiError::ThreadGone);
    }
    if description.ends_with("_NOT_MODIFIED") {
        return Err(ApiError::NotModified);
    }
    match value.get("error_code").and_then(Value::as_u64) {
        Some(429) => Err(ApiError::RateLimited(
            value
                .pointer("/parameters/retry_after")
                .and_then(Value::as_u64)
                .unwrap_or(2),
        )),
        Some(code) => Err(ApiError::Http(u16::try_from(code).unwrap_or(0))),
        None => Err(ApiError::Network),
    }
}

/// A reply body that is not JSON: success is a network failure, an error keeps
/// its status.
fn non_json_error(status: u16) -> ApiError {
    if (200..300).contains(&status) {
        ApiError::Network
    } else {
        ApiError::Http(status)
    }
}

fn map_ureq_error(error: ureq::Error) -> ApiError {
    match error {
        ureq::Error::StatusCode(code) => ApiError::Http(code),
        ureq::Error::Timeout(_) => ApiError::Timeout,
        _ => ApiError::Network,
    }
}

/// The `sendMessage` body; `reply_markup` is left out when there is none, and
/// so are `entities` when the text has no markers. Bold and code travel as
/// entities, never as a `parse_mode`, so a send cannot fail to parse.
fn send_message_payload(
    chat_id: i64,
    thread: Option<i64>,
    text: &str,
    reply_markup: Option<&Value>,
    quiet: bool,
) -> Value {
    let (text, entities) = super::markup::entities(text);
    let mut payload = json!({ "chat_id": chat_id, "text": text });
    if let Some(thread) = thread {
        payload["message_thread_id"] = json!(thread);
    }
    if let Some(reply_markup) = reply_markup {
        payload["reply_markup"] = reply_markup.clone();
    }
    if !entities.is_empty() {
        payload["entities"] = Value::Array(entities);
    }
    if quiet {
        payload["disable_notification"] = json!(true);
    }
    payload
}

/// The `answerCallbackQuery` body; `text` is left out when there is none.
fn answer_callback_payload(callback_id: &str, text: Option<&str>) -> Value {
    let mut payload = json!({ "callback_query_id": callback_id });
    if let Some(text) = text {
        payload["text"] = json!(text);
    }
    payload
}

/// getMe reduced to what the screen needs (design section 11.1).
fn me_event(response: &Value) -> BotEvent {
    let result = &response["result"];
    BotEvent::Me {
        topics: result["has_topics_enabled"].as_bool().unwrap_or(false),
        username: result["username"].as_str().map(str::to_string),
    }
}

/// The `setMySettings` body: every topic field on, or only topic mode off.
fn settings_payload(topics: bool) -> Value {
    if topics {
        json!({
            "has_topics_enabled": true,
            "allows_users_to_create_topics": true,
            "has_topic_sidebar": true,
            "callback_query_mode": "default",
        })
    } else {
        json!({ "has_topics_enabled": false })
    }
}

/// The `editForumTopic` body.
fn edit_topic_payload(chat_id: i64, thread: i64, name: &str) -> Value {
    json!({ "chat_id": chat_id, "message_thread_id": thread, "name": name })
}

/// The `createForumTopic` body.
fn create_topic_payload(chat_id: i64, name: &str) -> Value {
    json!({ "chat_id": chat_id, "name": name })
}

/// The `sendChatAction` body: typing in the chat, or in its topic.
fn chat_action_payload(chat_id: i64, thread: Option<i64>) -> Value {
    let mut payload = json!({ "chat_id": chat_id, "action": "typing" });
    if let Some(thread) = thread {
        payload["message_thread_id"] = json!(thread);
    }
    payload
}

/// The new topic's thread id out of a `createForumTopic` reply (design 11.4).
fn forum_topic_thread(response: &Value) -> Result<i64, ApiError> {
    response["result"]["message_thread_id"]
        .as_i64()
        .ok_or(ApiError::Network)
}

/// Validates a Telegram `getFile` `file_path` so it stays a clean relative path.
fn safe_file_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.contains("..")
        && !path
            .bytes()
            .any(|byte| byte <= 0x20 || byte == 0x7f || matches!(byte, b'?' | b'#' | b'\\'))
}

/// Extracts and validates `result.file_path` from a `getFile` response, checking `file_size`.
fn file_path_from_response(response: &Value) -> Result<String, ApiError> {
    if response
        .pointer("/result/file_size")
        .and_then(Value::as_u64)
        .is_some_and(|size| size > crate::attachments::LIMIT as u64)
    {
        return Err(ApiError::TooLarge);
    }
    response
        .pointer("/result/file_path")
        .and_then(Value::as_str)
        .filter(|path| safe_file_path(path))
        .map(str::to_string)
        .ok_or(ApiError::Network)
}

/// Builds the Bot API file download URL after validating `result.file_path`.
fn file_download_url(token: &str, response: &Value) -> Result<String, ApiError> {
    let path = file_path_from_response(response)?;
    Ok(format!("https://api.telegram.org/file/bot{token}/{path}"))
}

/// Checks HTTP status and reads at most `attachments::LIMIT` bytes.
fn read_limited_bytes(status: u16, reader: impl Read) -> Result<Vec<u8>, ApiError> {
    if !(200..300).contains(&status) {
        return Err(ApiError::Http(status));
    }
    let limit = crate::attachments::LIMIT as u64 + 1;
    let mut bytes = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|_| ApiError::Network)?;
    if bytes.len() > crate::attachments::LIMIT {
        return Err(ApiError::TooLarge);
    }
    Ok(bytes)
}

impl UreqBot {
    fn get_file_url(&mut self, file_id: &str) -> Result<String, ApiError> {
        let info = self.call("getFile", &json!({ "file_id": file_id }))?;
        file_download_url(&self.token, &info)
    }

    fn get_file_bytes(&mut self, url: &str) -> Result<Vec<u8>, ApiError> {
        let mut response = self.agent.get(url).call().map_err(map_ureq_error)?;
        read_limited_bytes(response.status().as_u16(), response.body_mut().as_reader())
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
            "allowed_updates": ["message", "callback_query"],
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

    fn send_message(
        &mut self,
        chat_id: i64,
        thread: Option<i64>,
        text: &str,
        reply_markup: Option<&Value>,
        quiet: bool,
    ) -> Result<i64, ApiError> {
        let response = self.call(
            "sendMessage",
            &send_message_payload(chat_id, thread, text, reply_markup, quiet),
        )?;
        response
            .pointer("/result/message_id")
            .and_then(Value::as_i64)
            .ok_or(ApiError::Network)
    }

    fn edit_message_text(
        &mut self,
        chat_id: i64,
        message_id: i64,
        text: &str,
    ) -> Result<(), ApiError> {
        self.call(
            "editMessageText",
            &json!({ "chat_id": chat_id, "message_id": message_id, "text": text }),
        )
        .map(|_| ())
    }

    fn delete_message(&mut self, chat_id: i64, message_id: i64) -> Result<(), ApiError> {
        self.call(
            "deleteMessage",
            &json!({ "chat_id": chat_id, "message_id": message_id }),
        )
        .map(|_| ())
    }

    fn send_chat_action(&mut self, chat_id: i64, thread: Option<i64>) -> Result<(), ApiError> {
        self.call("sendChatAction", &chat_action_payload(chat_id, thread))
            .map(|_| ())
    }

    fn answer_callback_query(
        &mut self,
        callback_id: &str,
        text: Option<&str>,
    ) -> Result<(), ApiError> {
        self.call(
            "answerCallbackQuery",
            &answer_callback_payload(callback_id, text),
        )
        .map(|_| ())
    }

    fn set_my_commands(&mut self, chat_id: i64, commands: &[PhoneCommand]) -> Result<(), ApiError> {
        let commands: Vec<Value> = commands
            .iter()
            .map(|command| json!({ "command": command.name, "description": command.description }))
            .collect();
        self.call(
            "setMyCommands",
            &json!({
                "commands": commands,
                "scope": { "type": "chat", "chat_id": chat_id },
            }),
        )?;
        Ok(())
    }

    fn get_me(&mut self) -> Result<BotEvent, ApiError> {
        self.call("getMe", &json!({})).map(|value| me_event(&value))
    }

    fn set_my_settings(&mut self, topics: bool) -> Result<(), ApiError> {
        self.call("setMySettings", &settings_payload(topics))
            .map(|_| ())
    }

    fn edit_forum_topic(&mut self, chat_id: i64, thread: i64, name: &str) -> Result<(), ApiError> {
        self.call("editForumTopic", &edit_topic_payload(chat_id, thread, name))
            .map(|_| ())
    }

    fn create_forum_topic(&mut self, chat_id: i64, name: &str) -> Result<i64, ApiError> {
        self.call("createForumTopic", &create_topic_payload(chat_id, name))
            .and_then(|response| forum_topic_thread(&response))
    }

    fn download_file(&mut self, file_id: &str) -> Result<Vec<u8>, ApiError> {
        let url = self.get_file_url(file_id)?;
        self.get_file_bytes(&url)
    }
}

/// Time and sleep, injectable so the thread tests run instantly.
pub(crate) trait Clock {
    /// Unix milliseconds.
    fn now_ms(&self) -> u64;
    fn sleep_ms(&self, milliseconds: u64);
}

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
pub(crate) fn run_poller(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    menu: Option<(i64, &[PhoneCommand])>,
    quit: &dyn Fn() -> bool,
    on_update: &mut dyn FnMut(Value),
    on_state: &mut dyn FnMut(&str),
    on_event: &mut dyn FnMut(BotEvent),
) {
    if quit() {
        return;
    }
    set_menu(api, menu);
    let started = clock.now_ms();
    let mut offset: Option<i64> = Some(-1);
    let mut skipping = true;
    let mut me_answered = false;
    let mut backoff = FIRST_BACKOFF_MS;
    let mut state = "";

    loop {
        if quit() {
            return;
        }
        if !me_answered {
            me_answered = ask_me(api, on_event);
        }
        let result = poll_once(api, skipping, offset);
        match result {
            Ok(updates) => {
                backoff = FIRST_BACKOFF_MS;
                take_updates(updates, &mut offset, &mut skipping, on_update);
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

/// Sets the phone menu once, before the first poll; a failure is ignored.
fn set_menu(api: &mut dyn BotApi, menu: Option<(i64, &[PhoneCommand])>) {
    if let Some((chat_id, commands)) = menu {
        let _ = api.set_my_commands(chat_id, commands);
    }
}

/// One poll: the first turn skips the updates left from before this run.
fn poll_once(
    api: &mut dyn BotApi,
    skipping: bool,
    offset: Option<i64>,
) -> Result<Vec<Value>, ApiError> {
    if skipping {
        api.get_updates(Some(-1), 0)
    } else {
        api.get_updates(offset, POLL_TIMEOUT_SECS)
    }
}

/// Asks getMe and passes its event on; false while the call has not answered.
fn ask_me(api: &mut dyn BotApi, on_event: &mut dyn FnMut(BotEvent)) -> bool {
    match api.get_me() {
        Ok(event) => {
            on_event(event);
            true
        }
        Err(_) => false,
    }
}

/// Advances the offset and hands a polled batch to the screen, or skips the
/// old updates left over from before this run.
fn take_updates(
    updates: Vec<Value>,
    offset: &mut Option<i64>,
    skipping: &mut bool,
    on_update: &mut dyn FnMut(Value),
) {
    let last = updates
        .iter()
        .filter_map(|update| update.get("update_id").and_then(Value::as_i64))
        .max();
    if *skipping {
        *offset = Some(last.map_or(0, |id| id + 1));
        *skipping = false;
        return;
    }
    if let Some(id) = last {
        *offset = Some(id + 1);
    }
    for update in updates {
        on_update(update);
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

/// Sends outbound messages, answering taps first, joining the texts already
/// waiting and keeping at most one message per second.
pub(crate) fn run_sender(
    api: &mut dyn BotApi,
    rx: &Receiver<Outbound>,
    clock: &dyn Clock,
    quit: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(BotEvent),
) {
    let mut last_sent = None;
    let mut queue: VecDeque<Outbound> = VecDeque::new();
    let mut statuses: StatusMessages = StatusMessages::new();

    loop {
        if quit() {
            drain_queue(
                api,
                clock,
                &mut last_sent,
                &mut statuses,
                &mut queue,
                rx,
                on_event,
            );
            return;
        }
        if !fill_queue(rx, &mut queue) {
            return;
        }
        if queue.is_empty() {
            clock.sleep_ms(SENDER_IDLE_MS);
            continue;
        }
        answer_queued(api, &mut queue);
        let Some(front) = queue.pop_front() else {
            continue;
        };
        send_round(
            api,
            clock,
            &mut last_sent,
            &mut statuses,
            &mut queue,
            front,
            on_event,
        );
    }
}

/// Sends what is already queued on quit: answers first, then the texts, with
/// the usual pacing, for at most `SENDER_DRAIN_MS` on the clock.
fn drain_queue(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    statuses: &mut StatusMessages,
    queue: &mut VecDeque<Outbound>,
    rx: &Receiver<Outbound>,
    on_event: &mut dyn FnMut(BotEvent),
) {
    let start = clock.now_ms();
    fill_queue(rx, queue);
    queue.retain(|outbound| !matches!(outbound, Outbound::DownloadPhoto { .. }));
    answer_queued(api, queue);
    while !queue.is_empty() && clock.now_ms().saturating_sub(start) < SENDER_DRAIN_MS {
        let Some(front) = queue.pop_front() else {
            return;
        };
        send_round(api, clock, last_sent, statuses, queue, front, on_event);
    }
}

/// Moves everything waiting into the queue. False when the channel closed and
/// nothing is left to send.
fn fill_queue(rx: &Receiver<Outbound>, queue: &mut VecDeque<Outbound>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(outbound) => queue.push_back(outbound),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return !queue.is_empty(),
        }
    }
}

/// Answers every tap at once, before any text, without the one-a-second pace.
fn answer_queued(api: &mut dyn BotApi, queue: &mut VecDeque<Outbound>) {
    let mut remaining = VecDeque::with_capacity(queue.len());
    for outbound in queue.drain(..) {
        match outbound {
            Outbound::Answer { callback_id, text } => {
                let _ = api.answer_callback_query(&callback_id, text.as_deref());
            }
            other => remaining.push_back(other),
        }
    }
    *queue = remaining;
}

/// Where one outbound text goes: the chat and, in topic mode, its topic
/// (design 11.5), and whether it goes there without a sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dest {
    chat_id: i64,
    thread: Option<i64>,
    quiet: bool,
}

/// The progress message each chat (and topic) currently shows, by id, so the
/// next progress line edits it in place instead of sending a second one.
type StatusMessages = std::collections::HashMap<(i64, Option<i64>), i64>;

fn send_round(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    statuses: &mut StatusMessages,
    queue: &mut VecDeque<Outbound>,
    front: Outbound,
    on_event: &mut dyn FnMut(BotEvent),
) {
    match front {
        Outbound::Text {
            chat_id,
            thread,
            text,
            quiet,
        } => {
            let mut dest = Dest {
                chat_id,
                thread,
                quiet,
            };
            let joined = join_texts(queue, &mut dest, text);
            send_parts(api, clock, last_sent, dest, &joined, None, on_event);
        }
        Outbound::Choices {
            chat_id,
            thread,
            text,
            offer,
            labels,
            quiet,
        } => {
            let keyboard = inline_keyboard(&offer, &labels);
            let dest = Dest {
                chat_id,
                thread,
                quiet,
            };
            send_parts(
                api,
                clock,
                last_sent,
                dest,
                &text,
                Some(&keyboard),
                on_event,
            );
        }
        Outbound::Progress {
            chat_id,
            thread,
            text,
        } => {
            send_progress(api, clock, last_sent, statuses, (chat_id, thread), text);
        }
        Outbound::Typing { chat_id, thread } => {
            // Not a message: no one-a-second pace and no status to keep.
            let _ = api.send_chat_action(chat_id, thread);
        }
        Outbound::Answer { callback_id, text } => {
            let _ = api.answer_callback_query(&callback_id, text.as_deref());
        }
        other => send_control(api, clock, last_sent, other, on_event),
    }
}

fn send_control(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    outbound: Outbound,
    on_event: &mut dyn FnMut(BotEvent),
) {
    match outbound {
        Outbound::Commands { chat_id } => {
            let _ = paced(last_sent, clock, || {
                api.set_my_commands(chat_id, PHONE_COMMANDS)
            });
        }
        Outbound::Settings { topics } => {
            let ok = paced(last_sent, clock, || api.set_my_settings(topics)).is_ok();
            on_event(BotEvent::SettingsSaved { topics, ok });
        }
        Outbound::RenameTopic {
            chat_id,
            thread,
            name,
        } => {
            if let Some(event) = rename_topic(api, clock, last_sent, chat_id, thread, name) {
                on_event(event);
            }
        }
        Outbound::CreateTopic {
            chat_id,
            name,
            session,
        } => {
            on_event(create_topic(api, clock, last_sent, chat_id, &name, session));
        }
        Outbound::DownloadPhoto {
            file_id,
            thread,
            caption,
        } => {
            // Not a message sent to Telegram: no one-a-second send pacing.
            let bytes = api.download_file(&file_id);
            on_event(BotEvent::PhotoFetched {
                thread,
                caption,
                bytes,
            });
        }
        _ => {}
    }
}

/// One progress line: the first one is sent without a sound and its id kept, the next ones edit
/// that message, and `None` deletes it. A message that is gone (the owner
/// deleted it, or the topic with it) is forgotten so the next line starts a
/// new one instead of failing every minute.
fn send_progress(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    statuses: &mut StatusMessages,
    key: (i64, Option<i64>),
    text: Option<String>,
) {
    let (chat_id, thread) = key;
    match text {
        Some(text) => match statuses.get(&key).copied() {
            Some(message_id) => {
                let result = paced(last_sent, clock, || {
                    api.edit_message_text(chat_id, message_id, &text)
                });
                if matches!(
                    result,
                    Err(ApiError::Http(400) | ApiError::ThreadGone | ApiError::NotModified)
                ) {
                    statuses.remove(&key);
                }
            }
            None => {
                let dest = Dest {
                    chat_id,
                    thread,
                    quiet: true,
                };
                if let Ok(message_id) = send_part(api, clock, last_sent, dest, &text, None) {
                    statuses.insert(key, message_id);
                }
            }
        },
        None => {
            if let Some(message_id) = statuses.remove(&key) {
                let _ = paced(last_sent, clock, || api.delete_message(chat_id, message_id));
            }
        }
    }
}

/// Makes a topic at the sender's pace and reduces the result to an event
/// (design 11.4).
fn create_topic(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    chat_id: i64,
    name: &str,
    session: String,
) -> BotEvent {
    match paced(last_sent, clock, || api.create_forum_topic(chat_id, name)) {
        Ok(thread) => BotEvent::TopicMade { session, thread },
        Err(_) => BotEvent::TopicFailed { session },
    }
}

/// Renames a topic at the sender pace and reduces a failure to an event:
/// none for a success or an unchanged name, ThreadGone for a deleted topic
/// (as a failed send), TopicRenameFailed otherwise.
fn rename_topic(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    chat_id: i64,
    thread: i64,
    name: String,
) -> Option<BotEvent> {
    match paced(last_sent, clock, || {
        api.edit_forum_topic(chat_id, thread, &name)
    }) {
        Ok(()) | Err(ApiError::NotModified) => None,
        Err(ApiError::ThreadGone) => Some(BotEvent::ThreadGone { thread }),
        Err(_) => Some(BotEvent::TopicRenameFailed { thread, name }),
    }
}

/// Waits for the pacing slot, makes the call, then stamps its time.
fn paced<T>(last_sent: &mut Option<u64>, clock: &dyn Clock, call: impl FnOnce() -> T) -> T {
    wait_for_slot(last_sent, clock);
    let result = call();
    *last_sent = Some(clock.now_ms());
    result
}

/// Joins the texts waiting for the same destination, stopping at anything else
/// and leaving it for the next round. One text that may ring makes the joined
/// message ring.
fn join_texts(queue: &mut VecDeque<Outbound>, dest: &mut Dest, first: String) -> String {
    let mut joined = first;
    while let Some(next) = queue.pop_front() {
        match next {
            Outbound::Text {
                chat_id,
                thread,
                text,
                quiet,
            } if chat_id == dest.chat_id && thread == dest.thread => {
                dest.quiet &= quiet;
                if !joined.ends_with('\n') {
                    joined.push('\n');
                }
                joined.push_str(&text);
            }
            other => {
                queue.push_front(other);
                break;
            }
        }
    }
    joined
}

/// Splits a text into Telegram-sized messages, paced, with `markup` on the
/// last part only. Only a rejected topic falls back to the main chat.
/// Transient failures get one retry at the original destination.
fn send_parts(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    mut dest: Dest,
    text: &str,
    markup: Option<&Value>,
    on_event: &mut dyn FnMut(BotEvent),
) {
    let parts = split_outbound(text);
    let total = parts.len();
    let last = total.saturating_sub(1);
    for (index, part) in parts.iter().enumerate() {
        // A reply that takes several messages says which one it is at the
        // bottom of each, so a long answer stays in order on the phone.
        let part = if total > 1 {
            format!("{}\n\n({}/{total})", part.trim_end(), index + 1)
        } else {
            part.clone()
        };
        let markup = if index == last { markup } else { None };
        let mut send = |dest: Dest| send_part(api, clock, last_sent, dest, &part, markup);
        let Err(error) = send(dest) else {
            continue;
        };
        let thread = dest.thread;
        let result = if prepare_retry(error, &mut dest, clock, on_event) {
            send(dest)
        } else {
            Err(error)
        };
        if let Err(error) = result {
            on_event(BotEvent::SendFailed { thread, error });
            return;
        }
    }
}

fn prepare_retry(
    error: ApiError,
    dest: &mut Dest,
    clock: &dyn Clock,
    on_event: &mut dyn FnMut(BotEvent),
) -> bool {
    match error {
        ApiError::ThreadGone | ApiError::Http(400) => {
            let Some(thread) = dest.thread.take() else {
                return false;
            };
            if error == ApiError::ThreadGone {
                on_event(BotEvent::ThreadGone { thread });
            }
        }
        ApiError::Network | ApiError::Timeout | ApiError::Http(500..=599 | 429) => {
            clock.sleep_ms(FIRST_BACKOFF_MS);
        }
        // Do not stall every tab for a long server-imposed cooldown.
        ApiError::RateLimited(seconds) if seconds <= MAX_BACKOFF_MS / 1000 => {
            clock.sleep_ms(seconds * 1000);
        }
        _ => return false,
    }
    true
}

/// One paced `sendMessage`, with the id of the message it made; the failure is
/// passed back for the retry.
fn send_part(
    api: &mut dyn BotApi,
    clock: &dyn Clock,
    last_sent: &mut Option<u64>,
    dest: Dest,
    text: &str,
    markup: Option<&Value>,
) -> Result<i64, ApiError> {
    paced(last_sent, clock, || {
        api.send_message(dest.chat_id, dest.thread, text, markup, dest.quiet)
    })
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
    use crate::remote::MAX_OUTBOUND_CHARS;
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
        threads: Vec<Option<i64>>,
        quiet: Vec<bool>,
        /// Sends into these threads fail with the given error (design 11.5).
        fail_sends: Vec<(Option<i64>, ApiError)>,
        markups: Vec<Option<Value>>,
        answers: Vec<(String, Option<String>)>,
        commands: Vec<(i64, Vec<String>)>,
        fail_commands: bool,
        me: VecDeque<Result<BotEvent, ApiError>>,
        settings: Vec<bool>,
        fail_settings: bool,
        renamed: Vec<(i64, i64, String)>,
        rename_results: VecDeque<Result<(), ApiError>>,
        created: Vec<(i64, String)>,
        topic_results: VecDeque<Result<i64, ApiError>>,
        events: Vec<&'static str>,
        sent_count: Rc<Cell<usize>>,
        next_on_send: VecDeque<Outbound>,
        outbound: Option<Sender<Outbound>>,
        /// editMessageText calls: chat, message id, new text.
        edits: Vec<(i64, i64, String)>,
        edit_results: VecDeque<Result<(), ApiError>>,
        /// deleteMessage calls: chat, message id.
        deleted: Vec<(i64, i64)>,
        /// sendChatAction typing calls: chat, thread.
        typing: Vec<(i64, Option<i64>)>,
        /// The message id the next sendMessage answers with.
        next_message_id: i64,
        /// file_id values requested through `download_file`.
        downloads: Vec<String>,
        download_results: VecDeque<Result<Vec<u8>, ApiError>>,
    }

    impl Default for FakeApi {
        fn default() -> Self {
            Self {
                responses: VecDeque::new(),
                calls: Vec::new(),
                sent: Vec::new(),
                threads: Vec::new(),
                quiet: Vec::new(),
                fail_sends: Vec::new(),
                markups: Vec::new(),
                answers: Vec::new(),
                commands: Vec::new(),
                fail_commands: false,
                me: VecDeque::new(),
                settings: Vec::new(),
                fail_settings: false,
                renamed: Vec::new(),
                rename_results: VecDeque::new(),
                created: Vec::new(),
                topic_results: VecDeque::new(),
                events: Vec::new(),
                sent_count: Rc::new(Cell::new(0)),
                next_on_send: VecDeque::new(),
                outbound: None,
                edits: Vec::new(),
                edit_results: VecDeque::new(),
                deleted: Vec::new(),
                typing: Vec::new(),
                next_message_id: 100,
                downloads: Vec::new(),
                download_results: VecDeque::new(),
            }
        }
    }

    impl BotApi for FakeApi {
        fn get_updates(
            &mut self,
            offset: Option<i64>,
            timeout_secs: u64,
        ) -> Result<Vec<Value>, ApiError> {
            self.events.push("updates");
            self.calls.push((offset, timeout_secs));
            self.responses.pop_front().unwrap_or(Ok(Vec::new()))
        }

        fn send_message(
            &mut self,
            chat_id: i64,
            thread: Option<i64>,
            text: &str,
            reply_markup: Option<&Value>,
            quiet: bool,
        ) -> Result<i64, ApiError> {
            self.events.push("send");
            self.quiet.push(quiet);
            self.sent.push((chat_id, text.to_string()));
            self.threads.push(thread);
            self.markups.push(reply_markup.cloned());
            self.sent_count.set(self.sent_count.get() + 1);
            let failure = self
                .fail_sends
                .iter()
                .find(|(failing, _)| *failing == thread)
                .map(|(_, error)| *error);
            if let Some(error) = failure {
                return Err(error);
            }
            if let (Some(next), Some(outbound)) = (self.next_on_send.pop_front(), &self.outbound) {
                outbound.send(next).unwrap();
            }
            let id = self.next_message_id;
            self.next_message_id += 1;
            Ok(id)
        }

        fn edit_message_text(
            &mut self,
            chat_id: i64,
            message_id: i64,
            text: &str,
        ) -> Result<(), ApiError> {
            self.events.push("edit");
            self.edits.push((chat_id, message_id, text.to_string()));
            self.edit_results.pop_front().unwrap_or(Ok(()))
        }

        fn send_chat_action(&mut self, chat_id: i64, thread: Option<i64>) -> Result<(), ApiError> {
            self.typing.push((chat_id, thread));
            Ok(())
        }

        fn delete_message(&mut self, chat_id: i64, message_id: i64) -> Result<(), ApiError> {
            self.events.push("delete");
            self.deleted.push((chat_id, message_id));
            Ok(())
        }

        fn answer_callback_query(
            &mut self,
            callback_id: &str,
            text: Option<&str>,
        ) -> Result<(), ApiError> {
            self.events.push("answer");
            self.answers
                .push((callback_id.to_string(), text.map(str::to_string)));
            Ok(())
        }

        fn set_my_commands(
            &mut self,
            chat_id: i64,
            commands: &[PhoneCommand],
        ) -> Result<(), ApiError> {
            self.events.push("commands");
            if self.fail_commands {
                return Err(ApiError::Network);
            }
            let names = commands
                .iter()
                .map(|command| command.name.to_string())
                .collect();
            self.commands.push((chat_id, names));
            Ok(())
        }

        fn get_me(&mut self) -> Result<BotEvent, ApiError> {
            self.events.push("me");
            self.me.pop_front().unwrap_or(Ok(BotEvent::Me {
                topics: false,
                username: None,
            }))
        }

        fn set_my_settings(&mut self, topics: bool) -> Result<(), ApiError> {
            self.events.push("settings");
            if self.fail_settings {
                return Err(ApiError::Network);
            }
            self.settings.push(topics);
            Ok(())
        }

        fn edit_forum_topic(
            &mut self,
            chat_id: i64,
            thread: i64,
            name: &str,
        ) -> Result<(), ApiError> {
            self.events.push("rename");
            self.renamed.push((chat_id, thread, name.to_string()));
            self.rename_results.pop_front().unwrap_or(Ok(()))
        }

        fn create_forum_topic(&mut self, chat_id: i64, name: &str) -> Result<i64, ApiError> {
            self.events.push("topic");
            self.created.push((chat_id, name.to_string()));
            self.topic_results
                .pop_front()
                .unwrap_or(Err(ApiError::Network))
        }

        fn download_file(&mut self, file_id: &str) -> Result<Vec<u8>, ApiError> {
            self.events.push("download");
            self.downloads.push(file_id.to_string());
            self.download_results
                .pop_front()
                .unwrap_or(Err(ApiError::Network))
        }
    }

    fn phone_names() -> Vec<String> {
        PHONE_COMMANDS
            .iter()
            .map(|command| command.name.to_string())
            .collect()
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
            rounds.get() > 4
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |update| got.borrow_mut().push(update),
            &mut |state| states.borrow_mut().push(state.to_string()),
            &mut |_| {},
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

        run_poller(
            &mut api,
            &clock,
            None,
            &|| false,
            &mut |_| {},
            &mut |state| states.borrow_mut().push(state.to_string()),
            &mut |_| {},
        );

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

        run_poller(
            &mut api,
            &clock,
            None,
            &|| false,
            &mut |_| {},
            &mut |state| states.borrow_mut().push(state.to_string()),
            &mut |_| {},
        );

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
            rounds.get() > 7
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |update| got.borrow_mut().push(update),
            &mut |state| states.borrow_mut().push(state.to_string()),
            &mut |_| {},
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

        run_poller(
            &mut api,
            &clock,
            Some((700, PHONE_COMMANDS)),
            &|| true,
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert!(api.calls.is_empty());
        assert!(api.commands.is_empty());
    }

    #[test]
    fn the_menu_is_set_once_before_polling() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_poller(
            &mut api,
            &clock,
            Some((700, PHONE_COMMANDS)),
            &quit,
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert_eq!(api.commands, vec![(700, phone_names())]);
        assert_eq!(api.events.first(), Some(&"commands"));
    }

    #[test]
    fn no_menu_means_no_commands_call() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert!(api.commands.is_empty());
        assert!(api.calls.len() == 1);
    }

    #[test]
    fn an_empty_skip_pass_polls_from_offset_zero() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.responses.push_back(Ok(Vec::new()));
        api.responses.push_back(Ok(Vec::new()));
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 3
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert_eq!(api.calls[1].0, Some(0));
    }

    #[test]
    fn a_failed_menu_call_does_not_stop_polling() {
        let clock = FakeClock::default();
        let mut api = FakeApi {
            fail_commands: true,
            ..FakeApi::default()
        };
        api.responses.push_back(Ok(Vec::new()));
        api.responses.push_back(Ok(vec![json!({ "update_id": 1 })]));
        let got = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 3
        };

        run_poller(
            &mut api,
            &clock,
            Some((700, PHONE_COMMANDS)),
            &quit,
            &mut |update| got.borrow_mut().push(update),
            &mut |_| {},
            &mut |_| {},
        );

        assert_eq!(got.borrow().len(), 1);
    }

    #[test]
    fn the_sender_sets_the_menu_and_keeps_text_around_it_separate() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 5,
            thread: None,
            text: "before".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Commands { chat_id: 5 }).unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 5,
            thread: None,
            text: "after".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);

        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 2,
            &mut |_| {},
        );

        assert_eq!(
            api.sent,
            vec![(5, "before".to_string()), (5, "after".to_string())]
        );
        assert_eq!(api.commands, vec![(5, phone_names())]);
    }

    #[test]
    fn the_send_message_payload_carries_the_thread_only_when_given() {
        assert_eq!(
            send_message_payload(7, None, "hi", None, false),
            json!({ "chat_id": 7, "text": "hi" })
        );
        assert_eq!(
            send_message_payload(7, Some(66), "hi", None, false),
            json!({ "chat_id": 7, "message_thread_id": 66, "text": "hi" })
        );

        assert_eq!(
            send_message_payload(7, None, "hi", None, true),
            json!({ "chat_id": 7, "text": "hi", "disable_notification": true })
        );

        let keyboard = json!({ "inline_keyboard": [] });
        assert_eq!(
            send_message_payload(7, None, "hi", Some(&keyboard), false),
            json!({
                "chat_id": 7,
                "text": "hi",
                "reply_markup": { "inline_keyboard": [] },
            })
        );
    }

    #[test]
    fn the_send_message_payload_strips_markers_into_entities() {
        assert_eq!(
            send_message_payload(7, None, "**a** b", None, false),
            json!({
                "chat_id": 7,
                "text": "a b",
                "entities": [{ "type": "bold", "offset": 0, "length": 1 }],
            })
        );
        assert_eq!(
            send_message_payload(7, None, "`a` b", None, false),
            json!({
                "chat_id": 7,
                "text": "a b",
                "entities": [{ "type": "code", "offset": 0, "length": 1 }],
            })
        );
    }

    #[test]
    fn an_error_reply_is_read_instead_of_failing_the_call() {
        let config = agent_config();
        assert!(!config.http_status_as_error());
        assert_eq!(config.timeouts().global, Some(Duration::from_secs(30)));
    }

    #[test]
    fn read_response_maps_the_reply_kinds() {
        assert_eq!(
            read_response(200, r#"{"ok": true, "result": {"message_id": 1}}"#),
            Ok(json!({ "ok": true, "result": { "message_id": 1 } }))
        );
        assert_eq!(
            read_response(
                400,
                r#"{"ok": false, "description": "Bad Request: message thread not found"}"#,
            ),
            Err(ApiError::ThreadGone)
        );
        assert_eq!(
            read_response(
                400,
                r#"{"ok":false,"error_code":400,"description":"Bad Request: TOPIC_NOT_MODIFIED"}"#,
            ),
            Err(ApiError::NotModified)
        );
        assert_eq!(
            read_response(
                400,
                r#"{"ok": false, "description": "Bad Request: chat not found", "error_code": 400}"#,
            ),
            Err(ApiError::Http(400))
        );
        assert_eq!(
            read_response(400, r#"{"ok": false, "error_code": 401}"#),
            Err(ApiError::Http(401))
        );
        assert_eq!(
            read_response(400, r#"{"ok": false}"#),
            Err(ApiError::Network)
        );
        assert_eq!(read_response(502, "<html>"), Err(ApiError::Http(502)));
        assert_eq!(read_response(200, "<html>"), Err(ApiError::Network));
        assert_eq!(
            read_response(400, r#"{"ok": false, "error_code": 70000}"#),
            Err(ApiError::Http(0))
        );
    }

    #[test]
    fn texts_for_two_threads_are_not_joined() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for (thread, text) in [(5, "a"), (5, "b"), (6, "c")] {
            tx.send(Outbound::Text {
                quiet: false,
                chat_id: 700,
                thread: Some(thread),
                text: text.to_string(),
            })
            .unwrap();
        }
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 2,
            &mut |_| {},
        );

        assert_eq!(
            api.sent,
            vec![(700, "a\nb".to_string()), (700, "c".to_string())]
        );
        assert_eq!(api.threads, vec![Some(5), Some(6)]);
    }

    #[test]
    fn a_transient_failure_retries_in_place_and_keeps_the_next_topic() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for thread in [9, 10] {
            tx.send(Outbound::Text {
                quiet: false,
                chat_id: 700,
                thread: Some(thread),
                text: "hello".into(),
            })
            .unwrap();
        }
        drop(tx);
        let mut api = FakeApi::default();
        api.fail_sends.push((Some(9), ApiError::Http(503)));
        let mut events = Vec::new();
        run_sender(&mut api, &rx, &clock, &|| false, &mut |event| {
            events.push(event)
        });
        assert_eq!(api.threads, [Some(9), Some(9), Some(10)]);
        assert_eq!(
            events,
            [BotEvent::SendFailed {
                thread: Some(9),
                error: ApiError::Http(503)
            }]
        );
    }

    #[test]
    fn rate_limit_waits_before_retrying_the_same_topic() {
        let error = read_response(
            429,
            r#"{"ok":false,"error_code":429,"parameters":{"retry_after":3}}"#,
        )
        .unwrap_err();
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.fail_sends.push((Some(9), error));
        let mut events = Vec::new();
        send_parts(
            &mut api,
            &clock,
            &mut None,
            Dest {
                quiet: false,
                chat_id: 700,
                thread: Some(9),
            },
            "hello",
            None,
            &mut |event| events.push(event),
        );
        assert_eq!(api.threads, [Some(9), Some(9)]);
        assert_eq!(clock.now_ms(), 3000);
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn a_failed_send_into_a_thread_is_retried_once_without_it() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: Some(9),
            text: "hello".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        api.fail_sends.push((Some(9), ApiError::Http(400)));
        let sent_count = Rc::clone(&api.sent_count);
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 2,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(
            api.sent,
            vec![(700, "hello".to_string()), (700, "hello".to_string())]
        );
        assert_eq!(api.threads, vec![Some(9), None]);
        assert!(events.borrow().is_empty(), "{:?}", events.borrow());
        assert_eq!(&*clock.sleeps.borrow(), &[1_000]);
    }

    #[test]
    fn only_a_gone_thread_is_reported() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: Some(9),
            text: "hello".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        api.fail_sends.push((Some(9), ApiError::ThreadGone));
        let sent_count = Rc::clone(&api.sent_count);
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 2,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.threads, vec![Some(9), None]);
        assert_eq!(&*events.borrow(), &[BotEvent::ThreadGone { thread: 9 }]);

        let clock = FakeClock::default();
        let (tx, rx) = channel();
        let long = "x".repeat(MAX_OUTBOUND_CHARS + 10);
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: Some(9),
            text: long,
        })
        .unwrap();
        let mut api = FakeApi::default();
        api.fail_sends.push((Some(9), ApiError::ThreadGone));
        let sent_count = Rc::clone(&api.sent_count);
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 3,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.sent.len(), 3, "{:?}", api.sent);
        assert_eq!(api.threads, vec![Some(9), None, None]);
        assert_eq!(&*events.borrow(), &[BotEvent::ThreadGone { thread: 9 }]);
    }

    #[test]
    fn a_progress_line_is_sent_once_then_edited_in_place_and_deleted() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for text in [
            Some("⏳ Working — under a minute — lead"),
            Some("⏳ Working — 1 min — lead"),
        ] {
            tx.send(Outbound::Progress {
                chat_id: 700,
                thread: Some(9),
                text: text.map(str::to_string),
            })
            .unwrap();
        }
        tx.send(Outbound::Progress {
            chat_id: 700,
            thread: Some(9),
            text: None,
        })
        .unwrap();
        let mut api = FakeApi::default();
        drop(tx);

        run_sender(&mut api, &rx, &clock, &|| false, &mut |_| {});

        assert_eq!(
            api.sent,
            vec![(700, "⏳ Working — under a minute — lead".to_string())],
            "{:?}",
            api.sent
        );
        assert_eq!(
            api.edits,
            vec![(700, 100, "⏳ Working — 1 min — lead".to_string())]
        );
        assert_eq!(api.deleted, vec![(700, 100)]);
        assert_eq!(api.quiet, vec![true]);
    }

    #[test]
    fn a_joined_message_is_quiet_only_when_every_text_in_it_is() {
        let quiet_send = |texts: &[(&str, bool)]| {
            let (tx, rx) = channel();
            for (text, quiet) in texts {
                tx.send(Outbound::Text {
                    chat_id: 700,
                    thread: None,
                    text: text.to_string(),
                    quiet: *quiet,
                })
                .unwrap();
            }
            drop(tx);
            let mut api = FakeApi::default();
            run_sender(&mut api, &rx, &FakeClock::default(), &|| false, &mut |_| {});
            assert_eq!(api.sent.len(), 1);
            api.quiet
        };

        assert_eq!(quiet_send(&[("run started", true)]), [true]);
        assert_eq!(
            quiet_send(&[("run started", true), ("reviewer: approve", true)]),
            [true]
        );
        assert_eq!(
            quiet_send(&[("reviewer: approve", true), ("run done", false)]),
            [false]
        );
        assert_eq!(
            quiet_send(&[("Ready.", false), ("run started", true)]),
            [false]
        );
    }

    #[test]
    fn typing_is_sent_as_a_chat_action_with_its_topic() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Typing {
            chat_id: 700,
            thread: Some(9),
        })
        .unwrap();
        tx.send(Outbound::Typing {
            chat_id: 700,
            thread: None,
        })
        .unwrap();
        let mut api = FakeApi::default();
        drop(tx);

        run_sender(&mut api, &rx, &clock, &|| false, &mut |_| {});

        assert_eq!(api.typing, vec![(700, Some(9)), (700, None)]);
        assert!(
            api.sent.is_empty(),
            "typing sends no message: {:?}",
            api.sent
        );
        assert_eq!(
            chat_action_payload(700, Some(9)),
            json!({ "chat_id": 700, "action": "typing", "message_thread_id": 9 })
        );
        assert_eq!(
            chat_action_payload(700, None),
            json!({ "chat_id": 700, "action": "typing" })
        );
    }

    #[test]
    fn a_progress_line_whose_message_is_gone_starts_a_new_one() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for text in ["one", "two", "three"] {
            tx.send(Outbound::Progress {
                chat_id: 700,
                thread: None,
                text: Some(text.to_string()),
            })
            .unwrap();
        }
        let mut api = FakeApi::default();
        api.edit_results.push_front(Err(ApiError::Http(400)));
        drop(tx);

        run_sender(&mut api, &rx, &clock, &|| false, &mut |_| {});

        assert_eq!(
            api.sent.len(),
            2,
            "the second message is a new one: {:?}",
            api.sent
        );
        assert_eq!(api.edits.len(), 1, "{:?}", api.edits);
        assert_eq!(api.sent[1], (700, "three".to_string()));
    }

    #[test]
    fn a_reply_that_takes_several_messages_numbers_each_part() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        let long = "x".repeat(MAX_OUTBOUND_CHARS + 10);
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: long,
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 2,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.sent.len(), 2, "{:?}", api.sent);
        assert!(api.sent[0].1.ends_with("\n\n(1/2)"), "{:?}", api.sent[0].1);
        assert!(api.sent[1].1.ends_with("\n\n(2/2)"), "{:?}", api.sent[1].1);

        // A reply that fits in one message carries no number.
        let mut api = FakeApi::default();
        send_parts(
            &mut api,
            &clock,
            &mut None,
            Dest {
                quiet: false,
                chat_id: 700,
                thread: None,
            },
            "hello",
            None,
            &mut |_| {},
        );
        assert_eq!(api.sent, vec![(700, "hello".to_string())]);
    }

    #[test]
    fn a_failed_send_outside_topics_is_not_retried() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "hello".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        api.fail_sends.push((None, ApiError::Http(400)));
        let sent_count = Rc::clone(&api.sent_count);
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 1,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.sent, vec![(700, "hello".to_string())]);
        assert_eq!(api.threads, vec![None]);
        assert_eq!(events.borrow().len(), 1);
        assert!(clock.sleeps.borrow().is_empty());
    }

    #[test]
    fn choices_with_a_thread_carry_it_to_the_send() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        let labels = vec!["only".to_string()];
        tx.send(Outbound::Choices {
            quiet: false,
            chat_id: 700,
            thread: Some(66),
            text: "choose".to_string(),
            offer: "abcd".to_string(),
            labels: labels.clone(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);

        drop(tx);
        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 1,
            &mut |_| {},
        );

        assert_eq!(api.sent, vec![(700, "choose".to_string())]);
        assert_eq!(api.threads, vec![Some(66)]);
        assert_eq!(api.markups, vec![Some(inline_keyboard("abcd", &labels))]);
    }

    #[test]
    fn the_answer_callback_payload_carries_only_what_was_given() {
        assert_eq!(
            answer_callback_payload("cb", None),
            json!({ "callback_query_id": "cb" })
        );
        assert_eq!(
            answer_callback_payload("cb", Some("toast")),
            json!({ "callback_query_id": "cb", "text": "toast" })
        );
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

        run_poller(
            &mut api,
            &clock,
            None,
            &|| false,
            &mut |_| {},
            &mut |state| states.borrow_mut().push(state.to_string()),
            &mut |_| {},
        );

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
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "first".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "second".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);

        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 1,
            &mut |_| {},
        );

        assert_eq!(api.sent, vec![(700, "first\nsecond".to_string())]);
        assert!(clock.sleeps.borrow().is_empty());
    }

    #[test]
    fn the_sender_keeps_one_message_per_second() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "one".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let sent_count = Rc::clone(&api.sent_count);
        api.outbound = Some(tx.clone());
        api.next_on_send.push_back(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "two".to_string(),
        });
        api.next_on_send.push_back(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "three".to_string(),
        });

        run_sender(
            &mut api,
            &rx,
            &clock,
            &|| sent_count.get() >= 3,
            &mut |_| {},
        );

        assert_eq!(api.sent.len(), 3);
        assert_eq!(&*clock.sleeps.borrow(), &[1_000, 1_000]);
    }

    #[test]
    fn the_sender_drains_the_queue_when_quit_already_holds() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 1,
            thread: None,
            text: "one".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 2,
            thread: None,
            text: "two".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();

        run_sender(&mut api, &rx, &clock, &|| true, &mut |_| {});

        assert_eq!(
            api.sent,
            vec![(1, "one".to_string()), (2, "two".to_string())]
        );
        assert_eq!(&*clock.sleeps.borrow(), &[1_000]);
    }

    #[test]
    fn the_quit_drain_stops_after_three_seconds() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for chat_id in 1..=5 {
            tx.send(Outbound::Text {
                quiet: false,
                chat_id,
                thread: None,
                text: format!("text {chat_id}"),
            })
            .unwrap();
        }
        let mut api = FakeApi::default();
        let start = clock.now_ms();

        run_sender(&mut api, &rx, &clock, &|| true, &mut |_| {});

        assert_eq!(api.sent.len(), 4);
        assert_eq!(clock.now_ms() - start, SENDER_DRAIN_MS);
    }

    #[test]
    fn an_answer_queued_after_texts_is_sent_first_and_without_a_sleep() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 1,
            thread: None,
            text: "one".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 2,
            thread: None,
            text: "two".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Answer {
            callback_id: "cb1".to_string(),
            text: Some("that list is old".to_string()),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |_| {});

        assert_eq!(
            api.answers,
            vec![("cb1".to_string(), Some("that list is old".to_string()))]
        );
        assert_eq!(api.events, vec!["answer", "send", "send"]);
        assert_eq!(&*clock.sleeps.borrow(), &[1_000]);
    }

    #[test]
    fn choices_between_texts_is_sent_alone_and_not_joined_across() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "before".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Choices {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "choose".to_string(),
            offer: "abcd".to_string(),
            labels: vec!["one".to_string(), "two".to_string()],
        })
        .unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "after".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 3
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |_| {});

        assert_eq!(
            api.sent,
            vec![
                (700, "before".to_string()),
                (700, "choose".to_string()),
                (700, "after".to_string()),
            ]
        );
        let keyboard = inline_keyboard("abcd", &["one".to_string(), "two".to_string()]);
        assert_eq!(api.markups, vec![None, Some(keyboard), None]);
    }

    #[test]
    fn choices_put_the_keyboard_on_the_last_part_only() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        let labels = vec!["only".to_string()];
        tx.send(Outbound::Choices {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "x".repeat(MAX_OUTBOUND_CHARS + 10),
            offer: "abcd".to_string(),
            labels: labels.clone(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 1
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |_| {});

        assert_eq!(api.sent.len(), 2);
        assert_eq!(api.markups.first(), Some(&None));
        assert_eq!(
            api.markups.last(),
            Some(&Some(inline_keyboard("abcd", &labels)))
        );
    }

    #[test]
    fn get_me_is_asked_before_the_skip_pass_and_its_event_passed_on() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.me.push_back(Ok(BotEvent::Me {
            topics: true,
            username: Some("onerig_bot".to_string()),
        }));
        api.responses.push_back(Ok(Vec::new()));
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |_| {},
            &mut |_| {},
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.events.first(), Some(&"me"));
        assert_eq!(api.events.get(1), Some(&"updates"));
        assert_eq!(
            &*events.borrow(),
            &[BotEvent::Me {
                topics: true,
                username: Some("onerig_bot".to_string()),
            }]
        );
    }

    #[test]
    fn a_failed_get_me_is_retried_on_the_next_turn_until_it_answers() {
        let clock = FakeClock::default();
        let mut api = FakeApi::default();
        api.me.push_back(Err(ApiError::Network));
        api.me.push_back(Err(ApiError::Network));
        api.me.push_back(Ok(BotEvent::Me {
            topics: true,
            username: Some("onerig_bot".to_string()),
        }));
        for _ in 0..8 {
            api.responses.push_back(Ok(Vec::new()));
        }
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 9
        };

        run_poller(
            &mut api,
            &clock,
            None,
            &quit,
            &mut |_| {},
            &mut |_| {},
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(
            api.events.iter().filter(|event| **event == "me").count(),
            3,
            "{:?}",
            api.events
        );
        assert_eq!(
            api.events
                .iter()
                .filter(|event| **event == "updates")
                .count(),
            8
        );
        assert_eq!(
            &*events.borrow(),
            &[BotEvent::Me {
                topics: true,
                username: Some("onerig_bot".to_string()),
            }]
        );
    }

    #[test]
    fn the_settings_payload_turns_every_topic_field_on_or_only_topics_off() {
        assert_eq!(
            settings_payload(true),
            json!({
                "has_topics_enabled": true,
                "allows_users_to_create_topics": true,
                "has_topic_sidebar": true,
                "callback_query_mode": "default",
            })
        );
        assert_eq!(
            settings_payload(false),
            json!({ "has_topics_enabled": false })
        );
    }

    #[test]
    fn me_event_reads_topics_and_username() {
        assert_eq!(
            me_event(&json!({
                "ok": true,
                "result": { "has_topics_enabled": true, "username": "onerig_bot" },
            })),
            BotEvent::Me {
                topics: true,
                username: Some("onerig_bot".to_string()),
            }
        );
        assert_eq!(
            me_event(&json!({ "ok": true, "result": {} })),
            BotEvent::Me {
                topics: false,
                username: None,
            }
        );
        assert_eq!(
            me_event(&json!({
                "ok": true,
                "result": { "has_topics_enabled": "yes", "username": 7 },
            })),
            BotEvent::Me {
                topics: false,
                username: None,
            }
        );
    }

    #[test]
    fn the_edit_topic_payload_names_chat_thread_and_name() {
        assert_eq!(
            edit_topic_payload(700, 77, "session 2"),
            json!({ "chat_id": 700, "message_thread_id": 77, "name": "session 2" })
        );
    }

    #[test]
    fn the_create_topic_payload_and_its_thread() {
        assert_eq!(
            create_topic_payload(700, "session 3"),
            json!({ "chat_id": 700, "name": "session 3" })
        );
        assert_eq!(
            forum_topic_thread(&json!({
                "ok": true,
                "result": { "message_thread_id": 91, "name": "session 3" },
            })),
            Ok(91)
        );
        assert_eq!(
            forum_topic_thread(&json!({ "ok": true, "result": {} })),
            Err(ApiError::Network)
        );
    }

    #[test]
    fn the_sender_saves_settings_and_reports_the_result() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Settings { topics: true }).unwrap();
        let mut api = FakeApi::default();
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 1
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert_eq!(api.settings, vec![true]);
        assert_eq!(
            &*events.borrow(),
            &[BotEvent::SettingsSaved {
                topics: true,
                ok: true,
            }]
        );

        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Settings { topics: true }).unwrap();
        let mut api = FakeApi {
            fail_settings: true,
            ..FakeApi::default()
        };
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 1
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert!(api.settings.is_empty());
        assert_eq!(
            &*events.borrow(),
            &[BotEvent::SettingsSaved {
                topics: true,
                ok: false,
            }]
        );
    }

    #[test]
    fn the_sender_renames_a_topic_paced_like_any_message() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "hello".to_string(),
        })
        .unwrap();
        tx.send(Outbound::RenameTopic {
            chat_id: 700,
            thread: 77,
            name: "session 2".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |_| {});

        assert_eq!(api.events, vec!["send", "rename"]);
        assert_eq!(api.renamed, vec![(700, 77, "session 2".to_string())]);
        assert_eq!(&*clock.sleeps.borrow(), &[1_000]);
    }

    #[test]
    fn a_failed_rename_is_reported_and_an_unchanged_one_is_not() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        for thread in [77, 78, 79] {
            tx.send(Outbound::RenameTopic {
                chat_id: 700,
                thread,
                name: format!("name {thread}"),
            })
            .unwrap();
        }
        let mut api = FakeApi::default();
        api.rename_results.push_back(Err(ApiError::Http(400)));
        api.rename_results.push_back(Err(ApiError::ThreadGone));
        api.rename_results.push_back(Err(ApiError::NotModified));
        let events = RefCell::new(Vec::new());

        drop(tx);
        run_sender(&mut api, &rx, &clock, &|| false, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert_eq!(
            &*events.borrow(),
            &[
                BotEvent::TopicRenameFailed {
                    thread: 77,
                    name: "name 77".to_string(),
                },
                BotEvent::ThreadGone { thread: 78 },
            ]
        );
    }

    fn topic_outbound() -> Outbound {
        Outbound::CreateTopic {
            chat_id: 700,
            name: "session 3".to_string(),
            session: "s3".to_string(),
        }
    }

    #[test]
    fn a_made_topic_is_reported_with_its_thread() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(topic_outbound()).unwrap();
        let mut api = FakeApi::default();
        api.topic_results.push_back(Ok(91));
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 1
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert_eq!(api.created, vec![(700, "session 3".to_string())]);
        assert_eq!(
            &*events.borrow(),
            &[BotEvent::TopicMade {
                session: "s3".to_string(),
                thread: 91,
            }]
        );
    }

    #[test]
    fn a_failed_topic_is_reported() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(topic_outbound()).unwrap();
        let mut api = FakeApi::default();
        api.topic_results.push_back(Err(ApiError::Http(400)));
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 1
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert_eq!(
            &*events.borrow(),
            &[BotEvent::TopicFailed {
                session: "s3".to_string(),
            }]
        );
    }

    #[test]
    fn creating_a_topic_is_paced() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "hello".to_string(),
        })
        .unwrap();
        tx.send(topic_outbound()).unwrap();
        let mut api = FakeApi::default();
        api.topic_results.push_back(Ok(91));
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 2
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |_| {});

        assert_eq!(api.events, vec!["send", "topic"]);
        assert_eq!(&*clock.sleeps.borrow(), &[1_000]);
    }

    #[test]
    fn get_file_path_is_validated_and_size_capped() {
        assert_eq!(
            file_path_from_response(&json!({
                "ok": true,
                "result": { "file_path": "photos/file_1.jpg", "file_size": 1024 }
            })),
            Ok("photos/file_1.jpg".to_string())
        );

        assert_eq!(
            file_path_from_response(&json!({
                "ok": true,
                "result": {
                    "file_path": "photos/big.png",
                    "file_size": crate::attachments::LIMIT as u64 + 1
                }
            })),
            Err(ApiError::TooLarge)
        );
        assert_eq!(ApiError::TooLarge.to_string(), "file is over 10 MB");

        for bad in [
            json!({}),
            json!(""),
            json!("/etc/passwd"),
            json!("../secret"),
            json!("a/../b"),
            json!("photos/a?x=1"),
            json!("photos/a#x"),
            json!("photos/a b"),
            json!("photos/a\\b"),
            json!("photos/a\nb"),
            json!("photos/a\x7fb"),
        ] {
            assert_eq!(
                file_path_from_response(&json!({ "ok": true, "result": { "file_path": bad } })),
                Err(ApiError::Network),
                "bad path {bad:?}"
            );
        }
    }

    #[test]
    fn downloading_a_photo_is_not_paced_and_emits_photo_fetched() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "hello".to_string(),
        })
        .unwrap();
        tx.send(Outbound::DownloadPhoto {
            file_id: "p1".to_string(),
            thread: Some(55),
            caption: "look".to_string(),
        })
        .unwrap();
        tx.send(Outbound::DownloadPhoto {
            file_id: "p2".to_string(),
            thread: None,
            caption: String::new(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        api.download_results.push_back(Ok(vec![1, 2, 3]));
        api.download_results.push_back(Err(ApiError::TooLarge));
        let events = RefCell::new(Vec::new());
        let rounds = Cell::new(0);
        let quit = || {
            rounds.set(rounds.get() + 1);
            rounds.get() > 3
        };

        run_sender(&mut api, &rx, &clock, &quit, &mut |event| {
            events.borrow_mut().push(event)
        });

        assert_eq!(api.events, vec!["send", "download", "download"]);
        assert_eq!(api.downloads, vec!["p1", "p2"]);
        assert!(clock.sleeps.borrow().is_empty());
        assert_eq!(
            &*events.borrow(),
            &[
                BotEvent::PhotoFetched {
                    thread: Some(55),
                    caption: "look".to_string(),
                    bytes: Ok(vec![1, 2, 3]),
                },
                BotEvent::PhotoFetched {
                    thread: None,
                    caption: String::new(),
                    bytes: Err(ApiError::TooLarge),
                },
            ]
        );
    }

    #[test]
    fn drain_queue_skips_photo_downloads_on_shutdown() {
        let clock = FakeClock::default();
        let (tx, rx) = channel();
        tx.send(Outbound::DownloadPhoto {
            file_id: "p1".to_string(),
            thread: None,
            caption: "skip me".to_string(),
        })
        .unwrap();
        tx.send(Outbound::Text {
            quiet: false,
            chat_id: 700,
            thread: None,
            text: "bye".to_string(),
        })
        .unwrap();
        let mut api = FakeApi::default();
        let mut queue = VecDeque::new();
        let mut statuses = StatusMessages::new();
        let mut last_sent = None;
        let events = RefCell::new(Vec::new());

        drain_queue(
            &mut api,
            &clock,
            &mut last_sent,
            &mut statuses,
            &mut queue,
            &rx,
            &mut |event| events.borrow_mut().push(event),
        );

        assert_eq!(api.events, vec!["send"]);
        assert!(api.downloads.is_empty());
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn file_download_url_and_read_limited_bytes_enforce_status_and_size_cap() {
        assert_eq!(
            file_download_url(
                "tok",
                &json!({ "ok": true, "result": { "file_path": "photos/a.png" } })
            ),
            Ok("https://api.telegram.org/file/bottok/photos/a.png".to_string())
        );
        assert_eq!(
            file_download_url("tok", &json!({ "ok": true, "result": {} })),
            Err(ApiError::Network)
        );

        let ok = read_limited_bytes(200, std::io::Cursor::new(b"hello"));
        assert_eq!(ok, Ok(b"hello".to_vec()));
        assert_eq!(
            read_limited_bytes(404, std::io::Cursor::new(b"nope")),
            Err(ApiError::Http(404))
        );
        let too_big = vec![0u8; crate::attachments::LIMIT + 1];
        assert_eq!(
            read_limited_bytes(200, std::io::Cursor::new(too_big)),
            Err(ApiError::TooLarge)
        );

        struct BrokenReader;
        impl Read for BrokenReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        assert_eq!(
            read_limited_bytes(200, BrokenReader),
            Err(ApiError::Network)
        );
    }
}
