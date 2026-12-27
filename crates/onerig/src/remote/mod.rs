//! Remote control (build step 26): configuration, acceptance checks, command
//! parsing and the pieces the chat screen shares with the Telegram threads.
//!
//! The token is read and removed from the environment at the very start of
//! `main`, before any thread or child process exists, so no harness or check
//! can inherit it.

pub(crate) mod markup;
pub(crate) mod pairing;
pub(crate) mod telegram;
pub(crate) mod web;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use onerig_core::catalog::{HarnessChoice, RoleSlot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The environment variable that carries the bot token.
pub(crate) const TOKEN_VARIABLE: &str = "ONERIG_TELEGRAM_TOKEN";

/// How many characters one outbound message may carry. Telegram allows 4096;
/// the lower limit leaves room for the lines a message is joined with.
pub(crate) const MAX_OUTBOUND_CHARS: usize = 3500;

/// A message is accepted only if it is no older than this.
const MAX_AGE_MS: u64 = 60_000;

/// Telegram allows `callback_data` no longer than this.
const MAX_CALLBACK_BYTES: usize = 64;

static TOKEN: OnceLock<Option<String>> = OnceLock::new();

/// Reads `ONERIG_TELEGRAM_TOKEN` once and removes it from this process's
/// environment. Call it at the very start of `main`.
pub(crate) fn capture_token() -> Option<String> {
    let token = std::env::var(TOKEN_VARIABLE)
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    // SAFETY: this runs at the very start of `main`, before any thread or
    // child process exists, so no other code can access the environment.
    unsafe { std::env::remove_var(TOKEN_VARIABLE) };
    TOKEN.get_or_init(|| token).clone()
}

/// The captured token, for the Telegram threads.
pub(crate) fn telegram_token() -> Option<String> {
    TOKEN.get().cloned().flatten()
}

/// `remote.toml` beside the global `config.toml`.
pub(crate) fn remote_path(global_config: &Path) -> PathBuf {
    global_config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("remote.toml")
}

/// `remote-topics.json` beside `remote.toml`.
pub(crate) fn topics_path(remote_path: &Path) -> PathBuf {
    remote_path.with_file_name("remote-topics.json")
}

/// `remote.toml`: the paired Telegram chat, the local web page, and the lanes
/// either channel may use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteConfig {
    #[serde(default)]
    pub(crate) telegram: Option<TelegramConfig>,
    #[serde(default)]
    pub(crate) web: Option<WebConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TelegramConfig {
    pub(crate) chat_id: i64,
    pub(crate) user_id: i64,
    #[serde(default)]
    pub(crate) lanes: Vec<String>,
}

/// The local web page's configuration (design section 3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebConfig {
    #[serde(default)]
    pub(crate) listen: String,
    #[serde(default)]
    pub(crate) host_names: Vec<String>,
    #[serde(default)]
    pub(crate) lanes: Vec<String>,
    #[serde(default)]
    pub(crate) allow_any_address: bool,
}

/// Reads `remote.toml`; a missing file is an empty configuration.
pub(crate) fn load(path: &Path) -> Result<RemoteConfig> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RemoteConfig::default());
        }
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    toml::from_str(&text).with_context(|| format!("cannot read {}", path.display()))
}

/// Writes `remote.toml`, private to the owner on Unix.
pub(crate) fn save(path: &Path, config: &RemoteConfig) -> Result<()> {
    let text = toml::to_string_pretty(config).context("cannot encode the remote configuration")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    write_private(path, text.as_bytes()).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// One topic of the paired chat: the session it belongs to and the repo that
/// session runs in (design section 11.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TopicEntry {
    pub(crate) repo: PathBuf,
    pub(crate) session: String,
}

/// The topics of the paired chat, by thread id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TopicMap {
    pub(crate) chat_id: i64,
    topics: std::collections::BTreeMap<i64, TopicEntry>,
}

impl TopicMap {
    pub(crate) fn new(chat_id: i64) -> Self {
        Self {
            chat_id,
            topics: std::collections::BTreeMap::new(),
        }
    }

    pub(crate) fn get(&self, thread: i64) -> Option<&TopicEntry> {
        self.topics.get(&thread)
    }

    /// The thread of `session` of `repo`, when it has a topic.
    pub(crate) fn thread_of(&self, repo: &Path, session: &str) -> Option<i64> {
        self.topics
            .iter()
            .find(|(_, entry)| entry.repo == repo && entry.session == session)
            .map(|(thread, _)| *thread)
    }

    /// Whether any topic belongs to a repo `wanted` accepts.
    pub(crate) fn has_repo_where(&self, wanted: impl Fn(&Path) -> bool) -> bool {
        self.topics.values().any(|entry| wanted(&entry.repo))
    }

    /// Maps `thread`; false, changing nothing, when the thread or the session
    /// already has a topic.
    pub(crate) fn insert(&mut self, thread: i64, entry: TopicEntry) -> bool {
        if self.topics.contains_key(&thread) || self.has_session(&entry.session) {
            return false;
        }
        self.topics.insert(thread, entry);
        true
    }

    /// Whether any topic already belongs to `session`.
    fn has_session(&self, session: &str) -> bool {
        self.topics.values().any(|entry| entry.session == session)
    }

    /// Unmaps `thread`; false when it was not mapped.
    pub(crate) fn remove(&mut self, thread: i64) -> bool {
        self.topics.remove(&thread).is_some()
    }
}

/// The name of a new topic for a session: its title cut to 128
/// characters, or "session N" when it has none (design 11.4).
pub(crate) fn topic_name(title: Option<&str>, number: usize) -> String {
    let title = title.map(str::trim).filter(|title| !title.is_empty());
    match title {
        Some(title) => title.chars().take(128).collect(),
        None => format!("session {number}"),
    }
}

/// One line of `remote-topics.json`, in the shape the file has.
#[derive(Debug, Serialize, Deserialize)]
struct TopicFile {
    v: u32,
    chat_id: i64,
    topics: std::collections::BTreeMap<String, TopicFileEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TopicFileEntry {
    repo: PathBuf,
    session: String,
}

/// Reads the map for the paired chat. A missing file, or a file for another
/// chat, is an empty map; a file that does not parse (or whose "v" is not 1)
/// is an error naming the file, and the file is left alone.
pub(crate) fn load_topics(path: &Path, chat_id: i64) -> Result<TopicMap, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TopicMap::new(chat_id));
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let file: TopicFile = serde_json::from_str(&text)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if file.v != 1 {
        return Err(format!(
            "cannot read {}: version {}",
            path.display(),
            file.v
        ));
    }
    if file.chat_id != chat_id {
        return Ok(TopicMap::new(chat_id));
    }
    let mut map = TopicMap::new(chat_id);
    for (key, entry) in file.topics {
        if let Some((thread, entry)) = topic_entry(&key, entry) {
            map.insert(thread, entry);
        }
    }
    Ok(map)
}

/// One entry of the file, when its key is a thread id and its session a run id.
fn topic_entry(key: &str, entry: TopicFileEntry) -> Option<(i64, TopicEntry)> {
    let thread = key.parse::<i64>().ok()?;
    if !onerig_core::store::is_run_id(&entry.session) {
        return None;
    }
    Some((
        thread,
        TopicEntry {
            repo: entry.repo,
            session: entry.session,
        },
    ))
}

/// Writes the map to `<path>.tmp` with `write_private` (0600), then renames it
/// over `path`.
pub(crate) fn save_topics(path: &Path, map: &TopicMap) -> std::io::Result<()> {
    let file = TopicFile {
        v: 1,
        chat_id: map.chat_id,
        topics: map
            .topics
            .iter()
            .map(|(thread, entry)| {
                (
                    thread.to_string(),
                    TopicFileEntry {
                        repo: entry.repo.clone(),
                        session: entry.session.clone(),
                    },
                )
            })
            .collect(),
    };
    let text = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = temp_path(path);
    write_private(&temp, &text)?;
    std::fs::rename(temp, path)
}

/// `<path>.tmp`, beside the file it replaces.
fn temp_path(path: &Path) -> PathBuf {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    PathBuf::from(temp)
}

/// Removes the map file; a missing file is fine.
pub(crate) fn clear_topics(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Why an update was not accepted. The screen only counts these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dropped {
    NoMessage,
    NotPrivate,
    WrongChat,
    WrongUser,
    FromBot,
    Forwarded,
    ViaBot,
    Stale,
    NoText,
    Malformed,
    BadData,
    /// The bot's own `forum_topic_created`; the screen does not count it.
    OwnTopic,
}

/// An accepted update: the owner's text in the paired private chat, or a tap
/// on one of the buttons onerig sent there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Accepted {
    Message {
        update_id: i64,
        chat_id: i64,
        user_id: i64,
        first_name: String,
        text: String,
        thread: Option<i64>,
    },
    /// A photo or image document from the paired owner (step 44).
    Photo {
        update_id: i64,
        chat_id: i64,
        user_id: i64,
        first_name: String,
        file_id: String,
        caption: String,
        thread: Option<i64>,
    },
    Tap {
        update_id: i64,
        chat_id: i64,
        user_id: i64,
        callback_id: String,
        data: String,
        thread: Option<i64>,
    },
    /// The owner made a topic (a `forum_topic_created` service message).
    TopicCreated {
        update_id: i64,
        chat_id: i64,
        user_id: i64,
        thread: i64,
        implicit: bool,
    },
}

/// A result from one of the bot threads (design section 11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BotEvent {
    /// A message could not be delivered, even after any applicable retry.
    SendFailed {
        thread: Option<i64>,
        error: telegram::ApiError,
    },
    /// getMe: whether topics are on, and the bot username for topic links.
    Me {
        topics: bool,
        username: Option<String>,
    },
    /// setMySettings came back; `ok` is false when the call failed.
    SettingsSaved { topics: bool, ok: bool },
    /// A send into this topic said "message thread not found" (design 11.5).
    ThreadGone { thread: i64 },
    /// createForumTopic made a topic for the session (design 11.4).
    TopicMade { session: String, thread: i64 },
    /// createForumTopic failed for the session (design 11.4).
    TopicFailed { session: String },
    /// editForumTopic failed for the topic.
    TopicRenameFailed { thread: i64, name: String },
    /// A photo or image document downloaded by the bot thread (step 44).
    PhotoFetched {
        thread: Option<i64>,
        caption: String,
        bytes: Result<Vec<u8>, telegram::ApiError>,
    },
}

/// Every check of design section 2.4. `now` is Unix milliseconds.
pub(crate) fn accept(
    update: &Value,
    config: &TelegramConfig,
    now: u64,
) -> std::result::Result<Accepted, Dropped> {
    let update_id = update
        .get("update_id")
        .and_then(Value::as_i64)
        .ok_or(Dropped::Malformed)?;
    if update.get("message").is_none() {
        let callback = update
            .get("callback_query")
            .and_then(Value::as_object)
            .ok_or(Dropped::NoMessage)?;
        return accept_tap(update_id, callback, config);
    }
    accept_message(update_id, update, config, now)
}

fn accept_message(
    update_id: i64,
    update: &Value,
    config: &TelegramConfig,
    now: u64,
) -> std::result::Result<Accepted, Dropped> {
    let message = update
        .get("message")
        .and_then(Value::as_object)
        .ok_or(Dropped::NoMessage)?;
    let chat_id = private_chat(message, config)?;
    if message.contains_key("forum_topic_created") {
        return accept_topic_created(update_id, chat_id, message, config, now);
    }
    let (user_id, from) = paired_sender(message, config)?;
    check_not_forwarded(message)?;
    check_fresh(message, now)?;
    let first_name = from
        .get("first_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let thread = topic_thread(message);
    if let Some(text) = message.get("text").and_then(Value::as_str) {
        return Ok(Accepted::Message {
            update_id,
            chat_id,
            user_id,
            first_name,
            text: text.to_string(),
            thread,
        });
    }
    let file_id = extract_photo_file_id(message).ok_or(Dropped::NoText)?;
    let caption = message
        .get("caption")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Accepted::Photo {
        update_id,
        chat_id,
        user_id,
        first_name,
        file_id,
        caption,
        thread,
    })
}

/// The `file_id` of a photo (largest size) or a supported image document.
fn extract_photo_file_id(message: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(photos) = message.get("photo").and_then(Value::as_array) {
        return largest_photo_id(photos);
    }
    document_image_id(message.get("document").and_then(Value::as_object)?)
}

fn largest_photo_id(photos: &[Value]) -> Option<String> {
    photos
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let id = item
                .get("file_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            let size = item.get("file_size").and_then(Value::as_u64).unwrap_or(0);
            let width = item.get("width").and_then(Value::as_u64).unwrap_or(0);
            let height = item.get("height").and_then(Value::as_u64).unwrap_or(0);
            let area = width.saturating_mul(height);
            Some(((size, area, index), id))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id.to_string())
}

fn document_image_id(doc: &serde_json::Map<String, Value>) -> Option<String> {
    let mime = doc.get("mime_type").and_then(Value::as_str)?;
    if !matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return None;
    }
    doc.get("file_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// A tap on a button: the `callback_query` carries the message it belongs to.
/// It has no date of its own, so there is no age check here.
fn accept_tap(
    update_id: i64,
    callback: &serde_json::Map<String, Value>,
    config: &TelegramConfig,
) -> std::result::Result<Accepted, Dropped> {
    let message = callback
        .get("message")
        .and_then(Value::as_object)
        .ok_or(Dropped::NoMessage)?;
    let chat_id = private_chat(message, config)?;
    let from = callback.get("from").ok_or(Dropped::Malformed)?;
    let user_id = check_sender(from, config)?;
    let callback_id = callback
        .get("id")
        .and_then(Value::as_str)
        .ok_or(Dropped::Malformed)?;
    let data = callback
        .get("data")
        .and_then(Value::as_str)
        .ok_or(Dropped::BadData)?;
    if data.len() > MAX_CALLBACK_BYTES {
        return Err(Dropped::BadData);
    }
    Ok(Accepted::Tap {
        update_id,
        chat_id,
        user_id,
        callback_id: callback_id.to_string(),
        data: data.to_string(),
        thread: topic_thread(message),
    })
}

/// The thread of a message that is in a topic, and `None` for every other
/// message (design section 11.3).
fn topic_thread(message: &serde_json::Map<String, Value>) -> Option<i64> {
    if message.get("is_topic_message").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    message.get("message_thread_id").and_then(Value::as_i64)
}

/// A `forum_topic_created` service message: the owner made a topic. The same
/// checks as a message, plus the bot's own topics, which are not counted.
fn accept_topic_created(
    update_id: i64,
    chat_id: i64,
    message: &serde_json::Map<String, Value>,
    config: &TelegramConfig,
    now: u64,
) -> std::result::Result<Accepted, Dropped> {
    let from = message.get("from").ok_or(Dropped::Malformed)?;
    if from.get("is_bot").and_then(Value::as_bool) == Some(true) {
        return Err(Dropped::OwnTopic);
    }
    let user_id = check_sender(from, config)?;
    check_not_forwarded(message)?;
    check_fresh(message, now)?;
    let thread = message
        .get("message_thread_id")
        .and_then(Value::as_i64)
        .ok_or(Dropped::Malformed)?;
    let implicit = message
        .get("forum_topic_created")
        .and_then(|created| created.get("is_name_implicit"))
        .and_then(Value::as_bool)
        == Some(true);
    Ok(Accepted::TopicCreated {
        update_id,
        chat_id,
        user_id,
        thread,
        implicit,
    })
}

fn private_chat(
    message: &serde_json::Map<String, Value>,
    config: &TelegramConfig,
) -> std::result::Result<i64, Dropped> {
    let chat = message.get("chat").ok_or(Dropped::Malformed)?;
    if chat.get("type").and_then(Value::as_str) != Some("private") {
        return Err(Dropped::NotPrivate);
    }
    let chat_id = chat
        .get("id")
        .and_then(Value::as_i64)
        .ok_or(Dropped::Malformed)?;
    if chat_id != config.chat_id {
        return Err(Dropped::WrongChat);
    }
    Ok(chat_id)
}

fn paired_sender<'a>(
    message: &'a serde_json::Map<String, Value>,
    config: &TelegramConfig,
) -> std::result::Result<(i64, &'a Value), Dropped> {
    let from = message.get("from").ok_or(Dropped::Malformed)?;
    let user_id = check_sender(from, config)?;
    Ok((user_id, from))
}

/// The paired owner, awake and not a bot.
fn check_sender(from: &Value, config: &TelegramConfig) -> std::result::Result<i64, Dropped> {
    let user_id = from
        .get("id")
        .and_then(Value::as_i64)
        .ok_or(Dropped::Malformed)?;
    if user_id != config.user_id {
        return Err(Dropped::WrongUser);
    }
    match from.get("is_bot").and_then(Value::as_bool) {
        Some(false) => {}
        Some(true) => return Err(Dropped::FromBot),
        None => return Err(Dropped::Malformed),
    }
    Ok(user_id)
}

fn check_not_forwarded(
    message: &serde_json::Map<String, Value>,
) -> std::result::Result<(), Dropped> {
    if message.contains_key("forward_origin") {
        return Err(Dropped::Forwarded);
    }
    if message.contains_key("via_bot") {
        return Err(Dropped::ViaBot);
    }
    Ok(())
}

fn check_fresh(
    message: &serde_json::Map<String, Value>,
    now: u64,
) -> std::result::Result<(), Dropped> {
    let date = message
        .get("date")
        .and_then(Value::as_u64)
        .ok_or(Dropped::Malformed)?;
    if now.abs_diff(date.saturating_mul(1000)) > MAX_AGE_MS {
        return Err(Dropped::Stale);
    }
    Ok(())
}

/// One command the phone may send, for the menu, `/help` and the parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PhoneCommand {
    pub(crate) name: &'static str, // Telegram: [a-z0-9_], 1-32 chars
    pub(crate) usage: &'static str,
    pub(crate) description: &'static str, // ASCII only, at most 60 chars
}

pub(crate) const PHONE_COMMANDS: &[PhoneCommand] = &[
    PhoneCommand {
        name: "help",
        usage: "/help",
        description: "list these commands",
    },
    PhoneCommand {
        name: "status",
        usage: "/status",
        description: "tabs, busy state, waiting plan, run phase",
    },
    PhoneCommand {
        name: "new",
        usage: "/new [<title>]",
        description: "open a new tab, optionally with a title",
    },
    PhoneCommand {
        name: "resume",
        usage: "/resume [<id|code|title>]",
        description: "open an earlier session by id or title",
    },
    PhoneCommand {
        name: "title",
        usage: "/title [<name>]",
        description: "show or set this session's title",
    },
    PhoneCommand {
        name: "tab",
        usage: "/tab <n>",
        description: "send the next messages to tab n",
    },
    PhoneCommand {
        name: "go",
        usage: "/go <id>",
        description: "approve the plan waiting in the target tab",
    },
    PhoneCommand {
        name: "stop",
        usage: "/stop",
        description: "stop the target tab's planner or run",
    },
    PhoneCommand {
        name: "queue",
        usage: "/queue [<message>|clear]",
        description: "line up a message for when the tab is free",
    },
    PhoneCommand {
        name: "mute",
        usage: "/mute [<n>m|<n>h|<n>d|off]",
        description: "this tab's messages come without a sound",
    },
    PhoneCommand {
        name: "diff",
        usage: "/diff [<task>]",
        description: "which files the run changed, and by how much",
    },
    PhoneCommand {
        name: "usage",
        usage: "/usage",
        description: "tokens, cost and what is left on each lane",
    },
    PhoneCommand {
        name: "btw",
        usage: "/btw <question>",
        description: "ask the planner a side question",
    },
    PhoneCommand {
        name: "model",
        usage: "/model",
        description: "show or change each role's lane and model",
    },
    PhoneCommand {
        name: "profile",
        usage: "/profile",
        description: "list the profiles or switch to one",
    },
    PhoneCommand {
        name: "project",
        usage: "/project [<name>|add|rename|remove]",
        description: "list projects or open a session in one",
    },
    PhoneCommand {
        name: "mode",
        usage: "/mode",
        description: "show or switch lead and pipeline mode",
    },
    PhoneCommand {
        name: "yolo",
        usage: "/yolo",
        description: "show or switch whether the lead may merge and push",
    },
    PhoneCommand {
        name: "settings",
        usage: "/settings [<key> [<value>|default]]",
        description: "list, show or change the other settings",
    },
    PhoneCommand {
        name: "clean",
        usage: "/clean [yes]",
        description: "list or remove worktrees of finished runs",
    },
    PhoneCommand {
        name: "update",
        usage: "/update",
        description: "check for a newer onerig and install it",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteModelScope {
    Auto,
    Session,
    Default,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteModelTarget {
    Slot(usize),
    Add,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainAction {
    Up,
    Down,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteModelCmd {
    Roles {
        scope: RemoteModelScope,
    },
    Reset,
    Chain {
        scope: RemoteModelScope,
        role: RoleSlot,
    },
    ChainEdit {
        scope: RemoteModelScope,
        role: RoleSlot,
        index: usize,
        action: ChainAction,
    },
    Harnesses {
        scope: RemoteModelScope,
        role: RoleSlot,
        target: RemoteModelTarget,
    },
    Step {
        scope: RemoteModelScope,
        role: RoleSlot,
        target: RemoteModelTarget,
        harness: HarnessChoice,
        args: Vec<String>,
    },
}

impl RemoteModelCmd {
    pub(crate) fn scope(&self) -> Option<RemoteModelScope> {
        match self {
            RemoteModelCmd::Reset => None,
            RemoteModelCmd::Roles { scope }
            | RemoteModelCmd::Chain { scope, .. }
            | RemoteModelCmd::ChainEdit { scope, .. }
            | RemoteModelCmd::Harnesses { scope, .. }
            | RemoteModelCmd::Step { scope, .. } => Some(*scope),
        }
    }
}

/// What an accepted message asks the screen to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteCommand {
    Help,
    Status,
    New(Option<String>),
    Resume(Option<String>),
    Title(Option<String>),
    Tab(Option<u32>),
    Go(Option<String>),
    Stop,
    Diff(Option<usize>),
    Usage,
    /// The words after `/queue` and `/mute`; the tab reads them itself.
    Queue(String),
    Mute(String),
    Btw(String),
    Model(RemoteModelCmd),
    Profile(Option<String>),
    Project(crate::chat::project_cmd::ProjectCmd),
    Mode(Option<onerig_core::config::WorkMode>),
    Yolo(Option<bool>),
    Settings(Option<String>, Option<String>),
    Clean {
        confirm: bool,
    },
    Update {
        now: bool,
    },
    Lane {
        lane: String,
        task: String,
    },
    Planner(String),
    Pair(String),
    Refused(String),
}

/// The allowlist of design section 2.4.
pub(crate) fn parse_command(text: &str, open_lanes: &[String]) -> RemoteCommand {
    let text = text.trim();
    if text.is_empty() {
        return refused();
    }
    let (head, rest) = split_head(text);
    if let Some(lane) = head.strip_prefix('@') {
        return parse_lane(lane, rest, open_lanes);
    }
    if head.starts_with('/') {
        return parse_slash(head, rest);
    }
    RemoteCommand::Planner(text.to_string())
}

fn parse_slash(head: &str, rest: &str) -> RemoteCommand {
    if let Some(command) = parse_change(head, rest)
        .or_else(|| parse_maintenance(head, rest))
        .or_else(|| parse_tab_words(head, rest))
    {
        return command;
    }
    if rest.is_empty() {
        return parse_bare(head);
    }
    parse_slash_with_arg(head, rest).unwrap_or_else(refused)
}

fn parse_slash_with_arg(head: &str, rest: &str) -> Option<RemoteCommand> {
    match head {
        "/new" => Some(RemoteCommand::New(Some(rest.to_string()))),
        "/title" => Some(RemoteCommand::Title(Some(rest.to_string()))),
        "/tab" => Some(parse_tab(rest)),
        "/go" if is_proposal_id(rest) => Some(RemoteCommand::Go(Some(rest.to_string()))),
        "/resume" => Some(RemoteCommand::Resume(Some(rest.to_string()))),
        "/btw" => Some(RemoteCommand::Btw(rest.to_string())),
        "/diff" => Some(match crate::chat::state::whole_number(rest) {
            Some(task) => RemoteCommand::Diff(Some(task)),
            None => usage_refusal("diff"),
        }),
        "/pair" if !rest.contains(char::is_whitespace) => {
            Some(RemoteCommand::Pair(rest.to_string()))
        }
        _ => None,
    }
}

/// The commands that change the configuration, bare or with arguments.
fn parse_change(head: &str, rest: &str) -> Option<RemoteCommand> {
    match head {
        "/profile" => Some(parse_profile(rest)),
        "/project" => Some(parse_project_remote(rest)),
        "/mode" => Some(parse_mode(rest)),
        "/yolo" => Some(parse_yolo(rest)),
        "/settings" => {
            let (key, value) = parse_settings(rest);
            Some(RemoteCommand::Settings(key, value))
        }
        "/model" => Some(parse_model(rest)),
        _ => None,
    }
}

/// The maintenance commands, bare or with arguments.
fn parse_maintenance(head: &str, rest: &str) -> Option<RemoteCommand> {
    match head {
        "/clean" => Some(parse_clean_remote(rest)),
        "/update" => Some(parse_update(rest)),
        _ => None,
    }
}

/// `/clean [yes]`, parsed by the screen's parser.
fn parse_clean_remote(rest: &str) -> RemoteCommand {
    match crate::chat::clean_cmd::parse_clean((!rest.is_empty()).then_some(rest)) {
        Ok(confirm) => RemoteCommand::Clean { confirm },
        Err(usage) => RemoteCommand::Refused(usage.to_string()),
    }
}

/// The commands whose words the tab reads itself.
fn parse_tab_words(head: &str, rest: &str) -> Option<RemoteCommand> {
    match head {
        "/queue" => Some(RemoteCommand::Queue(rest.to_string())),
        "/mute" => Some(RemoteCommand::Mute(rest.to_string())),
        _ => None,
    }
}

/// `/project [<name> [<title>]|add|rename|remove]`, parsed by the screen's parser.
fn parse_project_remote(rest: &str) -> RemoteCommand {
    match crate::chat::project_cmd::parse_project(rest) {
        Ok(cmd) => RemoteCommand::Project(cmd),
        Err(usage) => RemoteCommand::Refused(usage.to_string()),
    }
}

/// `/mode [lead|pipeline]`.
fn parse_mode(rest: &str) -> RemoteCommand {
    if rest.is_empty() {
        return RemoteCommand::Mode(None);
    }
    match onerig_core::config::WorkMode::from_name(rest) {
        Some(mode) => RemoteCommand::Mode(Some(mode)),
        None => refused(),
    }
}

/// `/yolo [on|off]`.
fn parse_yolo(rest: &str) -> RemoteCommand {
    match rest {
        "" => RemoteCommand::Yolo(None),
        "on" => RemoteCommand::Yolo(Some(true)),
        "off" => RemoteCommand::Yolo(Some(false)),
        _ => refused(),
    }
}

/// `/settings [<key> [<value>]]`: the value is the rest of the line, so a check
/// command keeps its spaces. The screen reads its own line with it too.
pub(crate) fn parse_settings(rest: &str) -> (Option<String>, Option<String>) {
    let (key, value) = split_head(rest.trim());
    let given = |text: &str| (!text.is_empty()).then(|| text.to_string());
    (given(key), given(value))
}

/// `/update` asks; `/update now` is the typed form of its one button.
fn parse_update(rest: &str) -> RemoteCommand {
    match rest {
        "" => RemoteCommand::Update { now: false },
        "now" => RemoteCommand::Update { now: true },
        _ => refused(),
    }
}

/// `/profile <name>`: one name with no whitespace, and never `save`.
fn parse_profile(rest: &str) -> RemoteCommand {
    if rest.is_empty() {
        return RemoteCommand::Profile(None);
    }
    if rest.contains(char::is_whitespace) || rest == "save" {
        return refused();
    }
    RemoteCommand::Profile(Some(rest.to_string()))
}

/// `/model [default|session] [role [n|add] [up|down|remove|harness [args...]]]` or `/model reset`.
fn parse_model(rest: &str) -> RemoteCommand {
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.as_slice() == ["reset"] {
        return RemoteCommand::Model(RemoteModelCmd::Reset);
    }
    let (scope, tail) = match words.first().copied() {
        Some("default") => (RemoteModelScope::Default, &words[1..]),
        Some("session") => (RemoteModelScope::Session, &words[1..]),
        _ => (RemoteModelScope::Auto, words.as_slice()),
    };
    parse_model_role(scope, tail)
}

fn parse_model_role(scope: RemoteModelScope, tail: &[&str]) -> RemoteCommand {
    let Some((role_word, tail)) = tail.split_first() else {
        return RemoteCommand::Model(RemoteModelCmd::Roles { scope });
    };
    let Some(role) = parse_role(role_word) else {
        return refused();
    };
    parse_model_target(scope, role, tail)
}

fn parse_slot_index(word: &str) -> Option<usize> {
    let number = word.parse::<usize>().ok()?;
    number.checked_sub(1)
}

fn parse_chain_action(word: &str) -> Option<ChainAction> {
    match word {
        "up" => Some(ChainAction::Up),
        "down" => Some(ChainAction::Down),
        "remove" => Some(ChainAction::Remove),
        _ => None,
    }
}

fn parse_model_slot(
    scope: RemoteModelScope,
    role: RoleSlot,
    slot: usize,
    rest: &[&str],
) -> RemoteCommand {
    if let [word] = rest
        && let Some(action) = parse_chain_action(word)
    {
        return RemoteCommand::Model(RemoteModelCmd::ChainEdit {
            scope,
            role,
            index: slot,
            action,
        });
    }
    parse_model_step(scope, role, RemoteModelTarget::Slot(slot), rest)
}

fn parse_model_target(scope: RemoteModelScope, role: RoleSlot, tail: &[&str]) -> RemoteCommand {
    let Some((first, rest)) = tail.split_first() else {
        return RemoteCommand::Model(RemoteModelCmd::Chain { scope, role });
    };
    if *first == "add" {
        return parse_model_step(scope, role, RemoteModelTarget::Add, rest);
    }
    if let Some(slot) = parse_slot_index(first) {
        return parse_model_slot(scope, role, slot, rest);
    }
    parse_model_step(scope, role, RemoteModelTarget::Slot(0), tail)
}

fn parse_model_step(
    scope: RemoteModelScope,
    role: RoleSlot,
    target: RemoteModelTarget,
    tail: &[&str],
) -> RemoteCommand {
    let Some((harness_word, args)) = tail.split_first() else {
        return RemoteCommand::Model(RemoteModelCmd::Harnesses {
            scope,
            role,
            target,
        });
    };
    let Some(harness) = HarnessChoice::from_token(harness_word) else {
        return refused();
    };
    // `codex openai <model> <effort>` and `claude <model> <effort>
    // <ultracode|no-ultracode>` are three words; every other harness takes
    // two (a model, then at most its effort word).
    let limit = match harness {
        HarnessChoice::Codex | HarnessChoice::Claude => 3,
        _ => 2,
    };
    if args.len() > limit {
        return refused();
    }
    RemoteCommand::Model(RemoteModelCmd::Step {
        scope,
        role,
        target,
        harness,
        args: args.iter().map(|word| (*word).to_string()).collect(),
    })
}

fn parse_role(word: &str) -> Option<RoleSlot> {
    RoleSlot::ALL.into_iter().find(|role| role.label() == word)
}

fn parse_tab(rest: &str) -> RemoteCommand {
    match rest.parse::<u32>() {
        Ok(number) if number >= 1 => RemoteCommand::Tab(Some(number)),
        _ => refused(),
    }
}

fn parse_bare(head: &str) -> RemoteCommand {
    match head {
        "/tab" => RemoteCommand::Tab(None),
        "/go" => RemoteCommand::Go(None),
        "/resume" => RemoteCommand::Resume(None),
        "/btw" => usage_refusal(&head[1..]),
        _ => plain_command(head).unwrap_or_else(refused),
    }
}

/// The bare commands that only name the same command with no argument.
fn plain_command(head: &str) -> Option<RemoteCommand> {
    match head {
        "/status" => Some(RemoteCommand::Status),
        "/new" => Some(RemoteCommand::New(None)),
        "/title" => Some(RemoteCommand::Title(None)),
        "/stop" => Some(RemoteCommand::Stop),
        "/diff" => Some(RemoteCommand::Diff(None)),
        "/usage" => Some(RemoteCommand::Usage),
        "/help" => Some(RemoteCommand::Help),
        _ => None,
    }
}

fn usage_refusal(name: &str) -> RemoteCommand {
    let usage = PHONE_COMMANDS
        .iter()
        .find(|command| command.name == name)
        .map_or("", |command| command.usage);
    RemoteCommand::Refused(format!("usage: {usage}"))
}

/// The answer to `/help`: one usage line per command, then the plain-text rule.
pub(crate) fn help_text() -> String {
    let mut lines: Vec<String> = PHONE_COMMANDS
        .iter()
        .map(|command| format!("{}  {}", command.usage, command.description))
        .collect();
    lines.push(
        "plain text goes to the planner; @<lane> <task> works for the lanes open to remote control"
            .to_string(),
    );
    lines.join("\n")
}

/// The first word and the trimmed rest of a line, shared with `/project`.
pub(crate) fn split_head(text: &str) -> (&str, &str) {
    match text.split_once(char::is_whitespace) {
        Some((head, rest)) => (head, rest.trim()),
        None => (text, ""),
    }
}

fn is_proposal_id(text: &str) -> bool {
    text.len() == 4 && text.bytes().all(|byte| byte.is_ascii_lowercase())
}

fn parse_lane(lane: &str, task: &str, open_lanes: &[String]) -> RemoteCommand {
    if lane.is_empty() || task.is_empty() {
        return refused();
    }
    if open_lanes.iter().any(|open| open == lane) {
        RemoteCommand::Lane {
            lane: lane.to_string(),
            task: task.to_string(),
        }
    } else {
        RemoteCommand::Refused(format!("@{lane} is not open to remote control"))
    }
}

fn refused() -> RemoteCommand {
    RemoteCommand::Refused("not from remote control".to_string())
}

/// Splits an outbound text into Telegram-sized messages, preferring line
/// boundaries and never splitting a character. Joining the parts gives the
/// original text back.
pub(crate) fn split_outbound(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.chars().count() > MAX_OUTBOUND_CHARS {
        let boundary = rest
            .char_indices()
            .nth(MAX_OUTBOUND_CHARS)
            .map_or(rest.len(), |(index, _)| index);
        let split = rest[..boundary]
            .rfind('\n')
            .map(|index| index + 1)
            .filter(|index| *index > 0)
            .unwrap_or(boundary);
        parts.push(rest[..split].to_string());
        rest = &rest[split..];
    }
    if !rest.is_empty() {
        parts.push(rest.to_string());
    }
    parts
}

/// A four-letter id for a proposal. Remote `/go` names the id, so it must be
/// hard to guess by accident and different for every proposal.
pub(crate) fn proposal_id() -> String {
    let mut value = random_u64();
    (0..4)
        .map(|_| {
            let letter = b'a' + (value % 26) as u8;
            value /= 26;
            letter as char
        })
        .collect()
}

/// At most this many choices get a button; the rest are listed in the text.
pub(crate) const MAX_CHOICES: usize = 40;
/// A tap on an older offer must not run its line late (design section 4.2).
const OFFER_LIFETIME_MS: u64 = 10 * 60 * 1000;
/// How many characters of a label one button shows.
const MAX_LABEL_CHARS: usize = 40;

/// Choices sent as buttons; a tap names the offer and a 1-based choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) id: String,
    made_ms: u64,
    lines: Vec<String>,
    /// True when the buttons answer a lead question instead of typing a
    /// command: a tap sends the choice's own words as the answer.
    answers: bool,
}

impl Offer {
    pub(crate) fn new(lines: Vec<String>, now_ms: u64) -> Self {
        Self {
            id: proposal_id(),
            made_ms: now_ms,
            lines,
            answers: false,
        }
    }

    /// The buttons of a lead's question: each line is one answer, sent as the
    /// owner's reply when it is tapped.
    pub(crate) fn answer(lines: Vec<String>, now_ms: u64) -> Self {
        Self {
            id: proposal_id(),
            made_ms: now_ms,
            lines,
            answers: true,
        }
    }

    /// True when this offer's buttons answer a question.
    pub(crate) fn is_answer(&self) -> bool {
        self.answers
    }

    /// The typed line of the tapped choice, when `data` is "<this id> <n>", the
    /// offer is under 10 minutes old and n is in 1..=lines.len().
    pub(crate) fn honour(&self, data: &str, now_ms: u64) -> Option<String> {
        if now_ms.saturating_sub(self.made_ms) >= OFFER_LIFETIME_MS {
            return None;
        }
        let (id, number) = data.split_once(' ')?;
        if id != self.id {
            return None;
        }
        let number = number.parse::<usize>().ok()?;
        let line = self.lines.get(number.checked_sub(1)?)?;
        Some(line.clone())
    }
}

/// The `reply_markup` for a message with buttons: two a row, labels cut to
/// 40 characters, `callback_data` "<offer id> <n>" counted from 1.
pub(crate) fn inline_keyboard(offer_id: &str, labels: &[String]) -> Value {
    let buttons: Vec<Value> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let text: String = label.chars().take(MAX_LABEL_CHARS).collect();
            json!({
                "text": text,
                "callback_data": format!("{offer_id} {}", index + 1),
            })
        })
        .collect();
    let rows: Vec<Value> = buttons
        .chunks(2)
        .map(|chunk| Value::Array(chunk.to_vec()))
        .collect();
    json!({ "inline_keyboard": rows })
}

/// A message for the sender thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outbound {
    Text {
        chat_id: i64,
        thread: Option<i64>,
        text: String,
        /// The phone shows it without a sound: a step on the way, not
        /// something the owner has to look at now.
        quiet: bool,
    },
    /// A text with one button per choice of an offer.
    Choices {
        chat_id: i64,
        thread: Option<i64>,
        text: String,
        offer: String,
        labels: Vec<String>,
        /// As for a text.
        quiet: bool,
    },
    /// The one progress line of a working tab: `Some` shows it or edits it in
    /// place (the minutes and the step change), `None` removes it.
    Progress {
        chat_id: i64,
        thread: Option<i64>,
        text: Option<String>,
    },
    /// `sendChatAction` `typing` in a chat or its topic while the tab works;
    /// Telegram drops the indicator by itself after about five seconds, so
    /// the screen sends it again while the tab stays busy.
    Typing { chat_id: i64, thread: Option<i64> },
    /// The answer to a tap; `None` just stops the button spinning.
    Answer {
        callback_id: String,
        text: Option<String>,
    },
    /// setMyCommands for a chat that has just paired (design section 3).
    Commands { chat_id: i64 },
    /// setMySettings: topic mode on or off for the bot (design 11.1).
    Settings { topics: bool },
    /// editForumTopic: a topic opened by a message outside topics is named
    /// "session N".
    RenameTopic {
        chat_id: i64,
        thread: i64,
        name: String,
    },
    /// createForumTopic: a new tab asks for a topic of its own (design 11.4).
    CreateTopic {
        chat_id: i64,
        name: String,
        session: String,
    },
    /// Download a photo or image document via `getFile` (step 44).
    DownloadPhoto {
        file_id: String,
        thread: Option<i64>,
        caption: String,
    },
}

/// An operating-system random number. Codes, proposal ids and session ids
/// all come from here (design section 3.3).
pub(crate) fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the operating system random source failed");
    u64::from_le_bytes(bytes)
}

/// Compares two pairing codes in constant time, whatever their lengths.
pub(crate) fn code_matches(left: &str, right: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    let left = Sha256::digest(left.as_bytes());
    let right = Sha256::digest(right.as_bytes());
    left.as_slice().ct_eq(right.as_slice()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    fn telegram() -> TelegramConfig {
        TelegramConfig {
            chat_id: 700,
            user_id: 800,
            lanes: vec!["work".to_string()],
        }
    }

    fn now_ms() -> u64 {
        1_700_000_000_000
    }

    fn update() -> Value {
        json!({
            "update_id": 42,
            "message": {
                "message_id": 9,
                "date": 1_700_000_000,
                "chat": { "id": 700, "type": "private" },
                "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
                "text": "/status"
            }
        })
    }

    fn tap() -> Value {
        json!({
            "update_id": 43,
            "callback_query": {
                "id": "cb1",
                "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
                "message": {
                    "message_id": 9,
                    "chat": { "id": 700, "type": "private" }
                },
                "data": "abcd 1"
            }
        })
    }

    #[test]
    fn remote_file_is_beside_the_global_configuration() {
        assert_eq!(
            remote_path(Path::new("/home/me/.config/onerig/config.toml")),
            Path::new("/home/me/.config/onerig/remote.toml")
        );
    }

    #[test]
    fn remote_configuration_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        let config = RemoteConfig {
            telegram: Some(telegram()),
            web: None,
        };

        save(&path, &config).unwrap();

        assert_eq!(load(&path).unwrap(), config);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[telegram]"));
        assert!(text.contains("lanes = [\"work\"]"));
    }

    #[cfg(unix)]
    #[test]
    fn the_remote_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        save(
            &path,
            &RemoteConfig {
                telegram: Some(telegram()),
                web: None,
            },
        )
        .unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_missing_remote_file_is_an_empty_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(&dir.path().join("remote.toml")).unwrap();
        assert_eq!(config, RemoteConfig::default());
    }

    fn entry(repo: &str, session: &str) -> TopicEntry {
        TopicEntry {
            repo: PathBuf::from(repo),
            session: session.to_string(),
        }
    }

    #[test]
    fn topics_path_is_beside_the_remote_configuration() {
        assert_eq!(
            topics_path(Path::new("/home/me/.config/onerig/remote.toml")),
            Path::new("/home/me/.config/onerig/remote-topics.json")
        );
    }

    #[test]
    fn the_topic_map_round_trips_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-topics.json");
        let mut map = TopicMap::new(700);
        assert!(map.insert(5, entry("/repos/one", "20261201-101500-ab12")));
        assert!(map.insert(9, entry("/repos/two", "20261201-101500-cd34")));

        save_topics(&path, &map).unwrap();

        assert_eq!(load_topics(&path, 700).unwrap(), map);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["v"], json!(1));
        assert_eq!(value["chat_id"], json!(700));
        let topics = value["topics"].as_object().unwrap();
        assert_eq!(
            topics["5"],
            json!({ "repo": "/repos/one", "session": "20261201-101500-ab12" })
        );
        assert_eq!(
            topics["9"],
            json!({ "repo": "/repos/two", "session": "20261201-101500-cd34" })
        );
        assert!(!dir.path().join("remote-topics.json.tmp").exists());
    }

    #[test]
    fn topic_name_cuts_the_title_or_numbers_the_session() {
        assert_eq!(topic_name(None, 4), "session 4");
        assert_eq!(topic_name(Some("  "), 4), "session 4");
        assert_eq!(topic_name(Some("  fix the parser "), 4), "fix the parser");

        let long = "é".repeat(200);
        let name = topic_name(Some(&long), 4);
        assert_eq!(name.chars().count(), 128, "{name}");
        assert_eq!(name, "é".repeat(128));
    }

    #[test]
    fn a_missing_topic_file_is_an_empty_map() {
        let dir = tempfile::tempdir().unwrap();
        let map = load_topics(&dir.path().join("remote-topics.json"), 700).unwrap();
        assert_eq!(map, TopicMap::new(700));
        assert!(map.get(5).is_none());
    }

    #[test]
    fn a_topic_file_for_another_chat_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-topics.json");
        std::fs::write(
            &path,
            r#"{"v": 1, "chat_id": 701, "topics": {"5": {"repo": "/repos/one", "session": "20261201-101500-ab12"}}}"#,
        )
        .unwrap();

        assert_eq!(load_topics(&path, 700).unwrap(), TopicMap::new(700));
    }

    #[test]
    fn a_corrupt_topic_file_is_an_error_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-topics.json");
        std::fs::write(&path, "not json").unwrap();

        let error = load_topics(&path, 700).unwrap_err();
        assert!(error.contains("remote-topics.json"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");

        std::fs::write(&path, r#"{"v": 2, "chat_id": 700, "topics": {}}"#).unwrap();
        assert!(load_topics(&path, 700).is_err());
    }

    #[test]
    fn bad_topic_entries_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-topics.json");
        std::fs::write(
            &path,
            r#"{"v": 1, "chat_id": 700, "topics": {
                "abc": {"repo": "/repos/one", "session": "20261201-101500-ee56"},
                "5": {"repo": "/repos/one", "session": "../escape"},
                "9": {"repo": "/repos/one", "session": "20261201-101500-ab12"},
                "12": {"repo": "/repos/one", "session": "20261201-101500-ab12"}
            }}"#,
        )
        .unwrap();

        let map = load_topics(&path, 700).unwrap();

        assert!(
            map.thread_of(Path::new("/repos/one"), "20261201-101500-ee56")
                .is_none(),
            "a key that is not a thread id is dropped"
        );
        assert_eq!(
            map.get(5),
            None,
            "a session that is not a run id is dropped"
        );
        assert_eq!(
            map.topics.len(),
            1,
            "the second entry for a session is dropped"
        );
        let kept = map
            .thread_of(Path::new("/repos/one"), "20261201-101500-ab12")
            .unwrap();
        assert!(kept == 9 || kept == 12, "{kept}");
    }

    #[test]
    fn a_second_mapping_of_a_thread_or_a_session_is_refused() {
        let mut map = TopicMap::new(700);
        let first = entry("/repos/one", "20261201-101500-ab12");

        assert!(map.insert(5, first.clone()));
        assert!(!map.insert(5, entry("/repos/one", "20261201-101500-cd34")));
        assert_eq!(map.get(5), Some(&first));
        assert!(!map.insert(9, entry("/repos/two", "20261201-101500-ab12")));
        assert!(map.get(9).is_none());

        assert_eq!(
            map.thread_of(Path::new("/repos/one"), "20261201-101500-ab12"),
            Some(5)
        );
        assert_eq!(
            map.thread_of(Path::new("/repos/two"), "20261201-101500-ab12"),
            None
        );

        assert!(map.remove(5));
        assert!(!map.remove(5));
        assert!(map.get(5).is_none());
    }

    #[test]
    fn clearing_the_topics_removes_the_file_and_a_missing_file_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-topics.json");
        let mut map = TopicMap::new(700);
        assert!(map.insert(5, entry("/repos/one", "20261201-101500-ab12")));
        save_topics(&path, &map).unwrap();
        assert!(path.exists());

        clear_topics(&path).unwrap();
        assert!(!path.exists());
        clear_topics(&path).unwrap();
    }

    #[test]
    fn unknown_remote_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(
            &path,
            "[telegram]\nchat_id = 1\nuser_id = 2\nsurprise = true\n",
        )
        .unwrap();

        assert!(load(&path).is_err());
    }

    #[test]
    fn the_remote_configuration_keeps_a_web_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(
            &path,
            "[web]\nlisten = \"100.101.102.103:8765\"\nhost_names = [\"mybox.tailnet.ts.net\"]\nlanes = [\"work\"]\nallow_any_address = true\n",
        )
        .unwrap();

        let config = load(&path).unwrap();
        let web = config.web.as_ref().unwrap();
        assert_eq!(web.listen, "100.101.102.103:8765");
        assert_eq!(web.host_names, ["mybox.tailnet.ts.net"]);
        assert_eq!(web.lanes, ["work"]);
        assert!(web.allow_any_address);

        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap(), config);
    }

    #[test]
    fn a_web_table_without_listen_loads_but_names_no_address() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(&path, "[web]\nhost_names = [\"box.example\"]\n").unwrap();

        let web = load(&path).unwrap().web.unwrap();
        assert!(web.listen.is_empty());
        assert!(crate::remote::web::check_listen(&web.listen, web.allow_any_address).is_err());
    }

    #[test]
    fn unknown_web_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(&path, "[web]\nlisten = \"127.0.0.1:8765\"\nsurprise = 1\n").unwrap();

        assert!(load(&path).is_err());
    }

    #[test]
    fn every_acceptance_rule_drops_its_message() {
        let config = telegram();
        assert!(accept(&update(), &config, now_ms()).is_ok());

        let mut no_message = update();
        no_message.as_object_mut().unwrap().remove("message");
        assert_eq!(
            accept(&no_message, &config, now_ms()).unwrap_err(),
            Dropped::NoMessage
        );

        let mut group = update();
        group["message"]["chat"]["type"] = json!("group");
        assert_eq!(
            accept(&group, &config, now_ms()).unwrap_err(),
            Dropped::NotPrivate
        );

        let mut other_chat = update();
        other_chat["message"]["chat"]["id"] = json!(701);
        assert_eq!(
            accept(&other_chat, &config, now_ms()).unwrap_err(),
            Dropped::WrongChat
        );

        let mut other_user = update();
        other_user["message"]["from"]["id"] = json!(801);
        assert_eq!(
            accept(&other_user, &config, now_ms()).unwrap_err(),
            Dropped::WrongUser
        );

        let mut bot = update();
        bot["message"]["from"]["is_bot"] = json!(true);
        assert_eq!(
            accept(&bot, &config, now_ms()).unwrap_err(),
            Dropped::FromBot
        );

        let mut forwarded = update();
        forwarded["message"]["forward_origin"] = json!({ "type": "user" });
        assert_eq!(
            accept(&forwarded, &config, now_ms()).unwrap_err(),
            Dropped::Forwarded
        );

        let mut via_bot = update();
        via_bot["message"]["via_bot"] = json!({ "id": 1 });
        assert_eq!(
            accept(&via_bot, &config, now_ms()).unwrap_err(),
            Dropped::ViaBot
        );

        let mut stale = update();
        stale["message"]["date"] = json!(1_699_999_900);
        assert_eq!(
            accept(&stale, &config, now_ms()).unwrap_err(),
            Dropped::Stale
        );

        let mut future = update();
        future["message"]["date"] = json!(1_700_000_100);
        assert_eq!(
            accept(&future, &config, now_ms()).unwrap_err(),
            Dropped::Stale
        );

        let mut no_text = update();
        no_text["message"].as_object_mut().unwrap().remove("text");
        assert_eq!(
            accept(&no_text, &config, now_ms()).unwrap_err(),
            Dropped::NoText
        );
    }

    #[test]
    fn an_accepted_message_carries_the_owner_and_text() {
        let accepted = accept(&update(), &telegram(), now_ms()).unwrap();
        assert_eq!(
            accepted,
            Accepted::Message {
                update_id: 42,
                chat_id: 700,
                user_id: 800,
                first_name: "Owner".to_string(),
                text: "/status".to_string(),
                thread: None,
            }
        );
    }

    #[test]
    fn an_accepted_tap_carries_the_owner_and_callback() {
        let accepted = accept(&tap(), &telegram(), now_ms()).unwrap();
        assert_eq!(
            accepted,
            Accepted::Tap {
                update_id: 43,
                chat_id: 700,
                user_id: 800,
                callback_id: "cb1".to_string(),
                data: "abcd 1".to_string(),
                thread: None,
            }
        );
    }

    #[test]
    fn a_tap_data_of_exactly_the_limit_is_accepted() {
        let data = "x".repeat(MAX_CALLBACK_BYTES);
        let mut update = tap();
        update["callback_query"]["data"] = json!(data);
        assert_eq!(data.len(), 64);

        match accept(&update, &telegram(), now_ms()).unwrap() {
            Accepted::Tap { data: accepted, .. } => assert_eq!(accepted, data),
            other => panic!("expected a tap, got {other:?}"),
        }
    }

    #[test]
    fn every_tap_rule_drops_its_tap() {
        let config = telegram();

        let mut other_user = tap();
        other_user["callback_query"]["from"]["id"] = json!(801);
        assert_eq!(
            accept(&other_user, &config, now_ms()).unwrap_err(),
            Dropped::WrongUser
        );

        let mut other_chat = tap();
        other_chat["callback_query"]["message"]["chat"]["id"] = json!(701);
        assert_eq!(
            accept(&other_chat, &config, now_ms()).unwrap_err(),
            Dropped::WrongChat
        );

        let mut group = tap();
        group["callback_query"]["message"]["chat"]["type"] = json!("group");
        assert_eq!(
            accept(&group, &config, now_ms()).unwrap_err(),
            Dropped::NotPrivate
        );

        let mut bot = tap();
        bot["callback_query"]["from"]["is_bot"] = json!(true);
        assert_eq!(
            accept(&bot, &config, now_ms()).unwrap_err(),
            Dropped::FromBot
        );

        let mut no_bot_flag = tap();
        no_bot_flag["callback_query"]["from"]
            .as_object_mut()
            .unwrap()
            .remove("is_bot");
        assert_eq!(
            accept(&no_bot_flag, &config, now_ms()).unwrap_err(),
            Dropped::Malformed
        );

        let mut no_message = tap();
        no_message["callback_query"]
            .as_object_mut()
            .unwrap()
            .remove("message");
        assert_eq!(
            accept(&no_message, &config, now_ms()).unwrap_err(),
            Dropped::NoMessage
        );

        let mut inline_only = tap();
        inline_only["callback_query"]
            .as_object_mut()
            .unwrap()
            .remove("message");
        inline_only["callback_query"]["inline_message_id"] = json!("inline");
        assert_eq!(
            accept(&inline_only, &config, now_ms()).unwrap_err(),
            Dropped::NoMessage
        );

        let mut long_data = tap();
        long_data["callback_query"]["data"] = json!("x".repeat(65));
        assert_eq!(
            accept(&long_data, &config, now_ms()).unwrap_err(),
            Dropped::BadData
        );

        let mut no_data = tap();
        no_data["callback_query"]
            .as_object_mut()
            .unwrap()
            .remove("data");
        assert_eq!(
            accept(&no_data, &config, now_ms()).unwrap_err(),
            Dropped::BadData
        );

        let mut no_id = tap();
        no_id["callback_query"]
            .as_object_mut()
            .unwrap()
            .remove("id");
        assert_eq!(
            accept(&no_id, &config, now_ms()).unwrap_err(),
            Dropped::Malformed
        );
    }

    #[test]
    fn the_thread_is_taken_only_from_a_topic_message() {
        let mut topic = update();
        topic["message"]["message_thread_id"] = json!(55);
        topic["message"]["is_topic_message"] = json!(true);
        match accept(&topic, &telegram(), now_ms()).unwrap() {
            Accepted::Message { thread, .. } => assert_eq!(thread, Some(55)),
            other => panic!("expected a message, got {other:?}"),
        }

        let mut unflagged = update();
        unflagged["message"]["message_thread_id"] = json!(55);
        match accept(&unflagged, &telegram(), now_ms()).unwrap() {
            Accepted::Message { thread, .. } => assert_eq!(thread, None),
            other => panic!("expected a message, got {other:?}"),
        }

        let mut not_a_topic = update();
        not_a_topic["message"]["message_thread_id"] = json!(55);
        not_a_topic["message"]["is_topic_message"] = json!(false);
        match accept(&not_a_topic, &telegram(), now_ms()).unwrap() {
            Accepted::Message { thread, .. } => assert_eq!(thread, None),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn a_tap_takes_the_thread_of_its_message() {
        let mut topic = tap();
        topic["callback_query"]["message"]["message_thread_id"] = json!(55);
        topic["callback_query"]["message"]["is_topic_message"] = json!(true);
        match accept(&topic, &telegram(), now_ms()).unwrap() {
            Accepted::Tap { thread, .. } => assert_eq!(thread, Some(55)),
            other => panic!("expected a tap, got {other:?}"),
        }

        let mut unflagged = tap();
        unflagged["callback_query"]["message"]["message_thread_id"] = json!(55);
        match accept(&unflagged, &telegram(), now_ms()).unwrap() {
            Accepted::Tap { thread, .. } => assert_eq!(thread, None),
            other => panic!("expected a tap, got {other:?}"),
        }

        let mut not_a_topic = tap();
        not_a_topic["callback_query"]["message"]["message_thread_id"] = json!(55);
        not_a_topic["callback_query"]["message"]["is_topic_message"] = json!(false);
        match accept(&not_a_topic, &telegram(), now_ms()).unwrap() {
            Accepted::Tap { thread, .. } => assert_eq!(thread, None),
            other => panic!("expected a tap, got {other:?}"),
        }
    }

    fn topic_created(implicit: Option<bool>) -> Value {
        let mut created = json!({
            "name": "x",
            "icon_color": 1,
        });
        if let Some(implicit) = implicit {
            created["is_name_implicit"] = json!(implicit);
        }
        json!({
            "update_id": 42,
            "message": {
                "message_id": 9,
                "date": 1_700_000_000,
                "chat": { "id": 700, "type": "private" },
                "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
                "message_thread_id": 77,
                "is_topic_message": true,
                "forum_topic_created": created
            }
        })
    }

    #[test]
    fn a_topic_made_by_the_owner_is_accepted() {
        assert_eq!(
            accept(&topic_created(Some(true)), &telegram(), now_ms()).unwrap(),
            Accepted::TopicCreated {
                update_id: 42,
                chat_id: 700,
                user_id: 800,
                thread: 77,
                implicit: true,
            }
        );
        for implicit in [Some(false), None] {
            match accept(&topic_created(implicit), &telegram(), now_ms()).unwrap() {
                Accepted::TopicCreated { implicit, .. } => assert!(!implicit),
                other => panic!("expected a topic, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_topic_made_by_the_bot_is_dropped_uncounted() {
        let mut own = topic_created(Some(true));
        own["message"]["from"] = json!({ "id": 999, "is_bot": true });

        assert_eq!(
            accept(&own, &telegram(), now_ms()).unwrap_err(),
            Dropped::OwnTopic
        );
    }

    #[test]
    fn a_topic_made_by_another_user_or_too_old_is_dropped() {
        let config = telegram();

        let mut other_user = topic_created(Some(true));
        other_user["message"]["from"]["id"] = json!(801);
        assert_eq!(
            accept(&other_user, &config, now_ms()).unwrap_err(),
            Dropped::WrongUser
        );

        let mut stale = topic_created(Some(true));
        stale["message"]["date"] = json!(1_699_999_900);
        assert_eq!(
            accept(&stale, &config, now_ms()).unwrap_err(),
            Dropped::Stale
        );

        let mut no_thread = topic_created(Some(true));
        no_thread["message"]
            .as_object_mut()
            .unwrap()
            .remove("message_thread_id");
        assert_eq!(
            accept(&no_thread, &config, now_ms()).unwrap_err(),
            Dropped::Malformed
        );

        let mut forwarded = topic_created(Some(true));
        forwarded["message"]["forward_origin"] = json!({ "type": "user" });
        assert_eq!(
            accept(&forwarded, &config, now_ms()).unwrap_err(),
            Dropped::Forwarded
        );
    }

    #[test]
    fn the_allowlist_maps_as_designed() {
        let lanes = vec!["work".to_string()];
        assert_eq!(parse_command("/status", &lanes), RemoteCommand::Status);
        assert_eq!(parse_command("/tab 2", &lanes), RemoteCommand::Tab(Some(2)));
        assert_eq!(
            parse_command("/go abcd", &lanes),
            RemoteCommand::Go(Some("abcd".to_string()))
        );
        assert_eq!(parse_command("/stop", &lanes), RemoteCommand::Stop);
        assert_eq!(
            parse_command("/btw why?", &lanes),
            RemoteCommand::Btw("why?".to_string())
        );
        assert_eq!(
            parse_command("@work fix it", &lanes),
            RemoteCommand::Lane {
                lane: "work".to_string(),
                task: "fix it".to_string(),
            }
        );
        assert_eq!(
            parse_command("hello there", &lanes),
            RemoteCommand::Planner("hello there".to_string())
        );
        assert_eq!(
            parse_command("/pair 123456", &lanes),
            RemoteCommand::Pair("123456".to_string())
        );
    }

    #[test]
    fn everything_outside_the_allowlist_is_refused() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());
        assert_eq!(parse_command("/unknown", &lanes), plain_refusal);
        assert_eq!(parse_command("/tab nope", &lanes), plain_refusal);
        assert_eq!(parse_command("/tab 0", &lanes), plain_refusal);
        assert_eq!(parse_command("/go ABC", &lanes), plain_refusal);
        assert_eq!(
            parse_command("/btw", &lanes),
            RemoteCommand::Refused("usage: /btw <question>".to_string())
        );
        assert_eq!(parse_command("@", &lanes), plain_refusal);
        assert_eq!(parse_command("@work", &lanes), plain_refusal);
        assert_eq!(
            parse_command("@pi run it", &lanes),
            RemoteCommand::Refused("@pi is not open to remote control".to_string())
        );
        for text in ["/raw", "/raw work"] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }
    }

    #[test]
    fn configuration_and_profile_commands_are_refused_from_the_phone() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        for text in [
            "/config",
            "/config history",
            "/config undo",
            "/config undo yes",
            "/profile save best",
            "/memory",
            "/memory add a note",
            "/memory lesson a lesson",
            "/memory edit",
        ] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }
    }

    #[test]
    fn every_phone_command_is_shaped_for_telegram_and_help() {
        for command in PHONE_COMMANDS {
            assert!(
                !command.name.is_empty() && command.name.len() <= 32,
                "{}",
                command.name
            );
            assert!(
                command.name.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                }),
                "{}",
                command.name
            );
            assert!(!command.description.is_empty(), "{}", command.name);
            assert!(command.description.is_ascii(), "{}", command.name);
            assert!(
                command.description.chars().count() <= 60,
                "{}",
                command.name
            );
            assert!(
                command.usage.starts_with(&format!("/{}", command.name)),
                "{}",
                command.name
            );
        }

        let mut names: Vec<&str> = PHONE_COMMANDS.iter().map(|command| command.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PHONE_COMMANDS.len());
    }

    #[test]
    fn diff_takes_a_task_number_and_usage_takes_nothing() {
        let parse = |text| parse_command(text, &[]);
        assert_eq!(parse("/diff"), RemoteCommand::Diff(None));
        assert_eq!(parse("/diff 2"), RemoteCommand::Diff(Some(2)));
        for text in ["/diff 0", "/diff two"] {
            assert_eq!(
                parse(text),
                RemoteCommand::Refused("usage: /diff [<task>]".to_string())
            );
        }
        assert_eq!(parse("/usage"), RemoteCommand::Usage);
        assert_eq!(
            parse("/usage all"),
            RemoteCommand::Refused("not from remote control".to_string())
        );
    }

    #[test]
    fn help_takes_no_argument() {
        let lanes = vec!["work".to_string()];
        assert_eq!(parse_command("/help", &lanes), RemoteCommand::Help);
        assert_eq!(
            parse_command("/help me", &lanes),
            RemoteCommand::Refused("not from remote control".to_string())
        );
    }

    #[test]
    fn bare_commands_from_the_menu_answer_with_their_usage() {
        let lanes = vec!["work".to_string()];
        assert_eq!(
            parse_command("/btw", &lanes),
            RemoteCommand::Refused("usage: /btw <question>".to_string())
        );
        assert_eq!(parse_command("/tab", &lanes), RemoteCommand::Tab(None));
        assert_eq!(parse_command("/go", &lanes), RemoteCommand::Go(None));
    }

    #[test]
    fn profile_lists_bare_and_takes_one_name_but_never_save() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        assert_eq!(
            parse_command("/profile", &lanes),
            RemoteCommand::Profile(None)
        );
        assert_eq!(
            parse_command("/profile cheap", &lanes),
            RemoteCommand::Profile(Some("cheap".to_string()))
        );
        for text in ["/profile save best", "/profile save", "/profile a b"] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }

        let names: Vec<&str> = PHONE_COMMANDS.iter().map(|command| command.name).collect();
        let btw = names.iter().position(|name| *name == "btw").unwrap();
        assert_eq!(names[btw + 1], "model");
        assert_eq!(PHONE_COMMANDS[btw + 1].usage, "/model");
        assert_eq!(
            PHONE_COMMANDS[btw + 1].description,
            "show or change each role's lane and model"
        );
        assert_eq!(names[btw + 2], "profile");
        assert_eq!(PHONE_COMMANDS[btw + 2].usage, "/profile");
        assert_eq!(
            PHONE_COMMANDS[btw + 2].description,
            "list the profiles or switch to one"
        );
        assert_eq!(names[btw + 3], "project");
        assert_eq!(
            PHONE_COMMANDS[btw + 3].usage,
            "/project [<name>|add|rename|remove]"
        );
        assert_eq!(
            PHONE_COMMANDS[btw + 3].description,
            "list projects or open a session in one"
        );
    }

    #[test]
    fn project_parses_open_add_rename_remove_and_refuses_a_bad_usage() {
        use crate::chat::project_cmd::ProjectCmd;
        let lanes = vec!["work".to_string()];

        assert_eq!(
            parse_command("/project", &lanes),
            RemoteCommand::Project(ProjectCmd::List)
        );
        assert_eq!(
            parse_command("/project pms", &lanes),
            RemoteCommand::Project(ProjectCmd::Open {
                name: "pms".into(),
                title: None,
            })
        );
        assert_eq!(
            parse_command("/project pms fix login", &lanes),
            RemoteCommand::Project(ProjectCmd::Open {
                name: "pms".into(),
                title: Some("fix login".into()),
            })
        );
        assert_eq!(
            parse_command("/project add pms /x", &lanes),
            RemoteCommand::Project(ProjectCmd::Add {
                name: "pms".into(),
                folder: Some("/x".into()),
            })
        );
        assert_eq!(
            parse_command("/project rename a b", &lanes),
            RemoteCommand::Project(ProjectCmd::Rename {
                old: "a".into(),
                new: "b".into(),
            })
        );
        assert_eq!(
            parse_command("/project remove a", &lanes),
            RemoteCommand::Project(ProjectCmd::Remove { name: "a".into() })
        );
        assert_eq!(
            parse_command("/project rename a", &lanes),
            RemoteCommand::Refused(
                "usage: /project [<name> [<title>]|add <name> [<folder>]|rename <old> <new>|remove <name>]"
                    .to_string()
            )
        );
    }

    #[test]
    fn mode_lists_bare_lead_and_pipeline_and_refuses_the_rest() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        assert_eq!(parse_command("/mode", &lanes), RemoteCommand::Mode(None));
        assert_eq!(
            parse_command("/mode lead", &lanes),
            RemoteCommand::Mode(Some(onerig_core::config::WorkMode::Lead))
        );
        assert_eq!(
            parse_command("/mode pipeline", &lanes),
            RemoteCommand::Mode(Some(onerig_core::config::WorkMode::Pipeline))
        );
        for text in ["/mode x", "/mode lead now", "/mode 1"] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }

        let names: Vec<&str> = PHONE_COMMANDS.iter().map(|command| command.name).collect();
        let profile = names.iter().position(|name| *name == "profile").unwrap();
        assert_eq!(names[profile + 1], "project");
        assert_eq!(names[profile + 2], "mode");
        assert_eq!(PHONE_COMMANDS[profile + 2].usage, "/mode");
        assert_eq!(
            PHONE_COMMANDS[profile + 2].description,
            "show or switch lead and pipeline mode"
        );
        assert!(help_text().contains("/mode  show or switch lead and pipeline mode"));
    }

    #[test]
    fn a_setting_keeps_the_spaces_of_its_value() {
        let parsed = |text| parse_command(text, &[]);
        let some = |text: &str| Some(text.to_string());
        assert_eq!(parsed("/settings"), RemoteCommand::Settings(None, None));
        assert_eq!(
            parsed("/settings run.check"),
            RemoteCommand::Settings(some("run.check"), None)
        );
        assert_eq!(
            parsed("/settings run.check  cargo test  --workspace "),
            RemoteCommand::Settings(some("run.check"), some("cargo test  --workspace"))
        );
    }

    #[test]
    fn yolo_lists_bare_on_and_off_and_refuses_the_rest() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        assert_eq!(parse_command("/yolo", &lanes), RemoteCommand::Yolo(None));
        assert_eq!(
            parse_command("/yolo on", &lanes),
            RemoteCommand::Yolo(Some(true))
        );
        assert_eq!(
            parse_command("/yolo off", &lanes),
            RemoteCommand::Yolo(Some(false))
        );
        for text in ["/yolo yes", "/yolo on now", "/yolo 1"] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }

        let names: Vec<&str> = PHONE_COMMANDS.iter().map(|command| command.name).collect();
        let mode = names.iter().position(|name| *name == "mode").unwrap();
        assert_eq!(names[mode + 1], "yolo");
        assert_eq!(PHONE_COMMANDS[mode + 1].usage, "/yolo");
        assert_eq!(
            PHONE_COMMANDS[mode + 1].description,
            "show or switch whether the lead may merge and push"
        );
        assert!(help_text().contains("/yolo  show or switch whether the lead may merge and push"));
    }

    #[test]
    fn update_parses_bare_and_now_and_refuses_the_rest() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        assert_eq!(
            parse_command("/update", &lanes),
            RemoteCommand::Update { now: false }
        );
        assert_eq!(
            parse_command("/update now", &lanes),
            RemoteCommand::Update { now: true }
        );
        for text in ["/update later", "/update now please", "/update 1"] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }

        let last = PHONE_COMMANDS.last().unwrap();
        assert_eq!(last.name, "update");
        assert_eq!(last.usage, "/update");
        assert_eq!(last.description, "check for a newer onerig and install it");
        assert!(help_text().contains("/update  check for a newer onerig and install it"));
    }

    #[test]
    fn clean_parses_bare_and_yes_and_refuses_other_words() {
        let lanes = vec!["work".to_string()];
        assert_eq!(
            parse_command("/clean", &lanes),
            RemoteCommand::Clean { confirm: false }
        );
        assert_eq!(
            parse_command("/clean yes", &lanes),
            RemoteCommand::Clean { confirm: true }
        );
        assert_eq!(
            parse_command("/clean nope", &lanes),
            RemoteCommand::Refused("usage: /clean [yes]".to_string())
        );
        let cmd = PHONE_COMMANDS
            .iter()
            .find(|command| command.name == "clean")
            .unwrap();
        assert_eq!(cmd.usage, "/clean [yes]");
        assert_eq!(cmd.description, "list or remove worktrees of finished runs");
        assert!(help_text().contains("/clean [yes]  list or remove worktrees of finished runs"));
    }

    #[test]
    fn model_parses_every_form_and_refuses_unknown_values() {
        let lanes = vec!["work".to_string()];
        let plain_refusal = RemoteCommand::Refused("not from remote control".to_string());

        assert_eq!(
            parse_command("/model", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Roles {
                scope: RemoteModelScope::Auto
            })
        );
        assert_eq!(
            parse_command("/model default", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Roles {
                scope: RemoteModelScope::Default
            })
        );
        assert_eq!(
            parse_command("/model session", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Roles {
                scope: RemoteModelScope::Session
            })
        );
        assert_eq!(
            parse_command("/model reset", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Reset)
        );
        assert_eq!(
            parse_command("/model worker", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Chain {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
            })
        );
        assert_eq!(
            parse_command("/model worker 1", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Harnesses {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(0),
            })
        );
        assert_eq!(
            parse_command("/model session worker 2", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Harnesses {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(1),
            })
        );
        assert_eq!(
            parse_command("/model default worker add", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Harnesses {
                scope: RemoteModelScope::Default,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Add,
            })
        );
        assert_eq!(
            parse_command("/model worker 2 up", &lanes),
            RemoteCommand::Model(RemoteModelCmd::ChainEdit {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                index: 1,
                action: ChainAction::Up,
            })
        );
        assert_eq!(
            parse_command("/model default worker 1 down", &lanes),
            RemoteCommand::Model(RemoteModelCmd::ChainEdit {
                scope: RemoteModelScope::Default,
                role: RoleSlot::Worker,
                index: 0,
                action: ChainAction::Down,
            })
        );
        assert_eq!(
            parse_command("/model session worker 3 remove", &lanes),
            RemoteCommand::Model(RemoteModelCmd::ChainEdit {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Worker,
                index: 2,
                action: ChainAction::Remove,
            })
        );
        assert_eq!(
            parse_command("/model session planner claude", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Planner,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Claude,
                args: vec![],
            })
        );
        assert_eq!(
            parse_command("/model worker 2 claude sonnet high", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(1),
                harness: HarnessChoice::Claude,
                args: vec!["sonnet".into(), "high".into()],
            })
        );
        assert_eq!(
            parse_command(
                "/model worker add opencode opencode-go kimi-k3.1-pro",
                &lanes
            ),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Add,
                harness: HarnessChoice::OpenCode,
                args: vec!["opencode-go".into(), "kimi-k3.1-pro".into()],
            })
        );
        assert_eq!(
            parse_command("/model planner claude claude-opus-5-5 extra", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Planner,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Claude,
                args: vec!["claude-opus-5-5".into(), "extra".into()],
            })
        );
        assert_eq!(
            parse_command("/model worker claude sonnet high ultracode", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Claude,
                args: vec!["sonnet".into(), "high".into(), "ultracode".into()],
            })
        );
        assert_eq!(
            parse_command("/model default worker agy gemini-4-neon-high", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Default,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Agy,
                args: vec!["gemini-4-neon-high".into()],
            })
        );
        assert_eq!(
            parse_command("/model reviewer antigravity", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Reviewer,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Agy,
                args: vec![],
            })
        );
        assert_eq!(
            parse_command("/model worker codex deepseek deepseek-flash", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Codex,
                args: vec!["deepseek".into(), "deepseek-flash".into()],
            })
        );
        assert_eq!(
            parse_command("/model worker codex openai gpt-6.3-astra high", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::Codex,
                args: vec!["openai".into(), "gpt-6.3-astra".into(), "high".into()],
            })
        );
        assert_eq!(
            parse_command("/model reviewer opencode", &lanes),
            RemoteCommand::Model(RemoteModelCmd::Step {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Reviewer,
                target: RemoteModelTarget::Slot(0),
                harness: HarnessChoice::OpenCode,
                args: vec![],
            })
        );

        for text in [
            "/model boss",
            "/model default reset",
            "/model session reset",
            "/model reset now",
            "/model worker 0",
            "/model worker 0 up",
            "/model worker 0 claude sonnet high",
            "/model worker -1",
            "/model worker add nope",
            "/model worker add up",
            "/model worker add down",
            "/model worker add remove",
            "/model worker add opencode g m extra",
            "/model worker 2 up now",
            "/model worker 2 remove extra",
            "/model worker 2 nope",
            "/model worker nope",
            "/model worker gemini",
            "/model worker deepseek",
            "/model worker claude a b c d",
            "/model worker copilot auto high ultracode",
            "/model worker antigravity gemini-4-neon-high extra more",
            "/model worker opencode group model extra",
        ] {
            assert_eq!(parse_command(text, &lanes), plain_refusal, "{text}");
        }
    }

    #[test]
    fn remote_model_cmd_reports_its_scope() {
        assert_eq!(RemoteModelCmd::Reset.scope(), None);
        assert_eq!(
            RemoteModelCmd::Roles {
                scope: RemoteModelScope::Default
            }
            .scope(),
            Some(RemoteModelScope::Default)
        );
        assert_eq!(
            RemoteModelCmd::Chain {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Worker
            }
            .scope(),
            Some(RemoteModelScope::Session)
        );
        assert_eq!(
            RemoteModelCmd::ChainEdit {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Worker,
                index: 1,
                action: ChainAction::Up,
            }
            .scope(),
            Some(RemoteModelScope::Session)
        );
        assert_eq!(
            RemoteModelCmd::Harnesses {
                scope: RemoteModelScope::Auto,
                role: RoleSlot::Worker,
                target: RemoteModelTarget::Add
            }
            .scope(),
            Some(RemoteModelScope::Auto)
        );
        assert_eq!(
            RemoteModelCmd::Step {
                scope: RemoteModelScope::Session,
                role: RoleSlot::Planner,
                target: RemoteModelTarget::Slot(1),
                harness: HarnessChoice::Claude,
                args: vec![],
            }
            .scope(),
            Some(RemoteModelScope::Session)
        );
    }

    #[test]
    fn new_resume_and_title_parse_every_accepted_form() {
        let lanes = vec!["work".to_string()];

        assert_eq!(parse_command("/new", &lanes), RemoteCommand::New(None));
        assert_eq!(
            parse_command("/new  my feature ", &lanes),
            RemoteCommand::New(Some("my feature".to_string()))
        );
        assert_eq!(parse_command("/title", &lanes), RemoteCommand::Title(None));
        assert_eq!(
            parse_command("/title  My Session ", &lanes),
            RemoteCommand::Title(Some("My Session".to_string()))
        );
        assert_eq!(
            parse_command("/resume", &lanes),
            RemoteCommand::Resume(None)
        );
        assert_eq!(
            parse_command("/resume 20261201-101500-ab12", &lanes),
            RemoteCommand::Resume(Some("20261201-101500-ab12".to_string()))
        );
        assert_eq!(
            parse_command("/resume My Session", &lanes),
            RemoteCommand::Resume(Some("My Session".to_string()))
        );
        assert_eq!(
            parse_command("/resume ../x", &lanes),
            RemoteCommand::Resume(Some("../x".to_string()))
        );
    }

    #[test]
    fn the_menu_lists_new_resume_and_title_right_after_status() {
        let names: Vec<&str> = PHONE_COMMANDS.iter().map(|command| command.name).collect();
        let status = names.iter().position(|name| *name == "status").unwrap();

        assert_eq!(&names[status + 1..status + 4], ["new", "resume", "title"]);
        assert_eq!(PHONE_COMMANDS[status + 1].usage, "/new [<title>]");
        assert_eq!(
            PHONE_COMMANDS[status + 1].description,
            "open a new tab, optionally with a title"
        );
        assert_eq!(
            PHONE_COMMANDS[status + 2].usage,
            "/resume [<id|code|title>]"
        );
        assert_eq!(
            PHONE_COMMANDS[status + 2].description,
            "open an earlier session by id or title"
        );
        assert_eq!(PHONE_COMMANDS[status + 3].usage, "/title [<name>]");
        assert_eq!(
            PHONE_COMMANDS[status + 3].description,
            "show or set this session's title"
        );
    }

    #[test]
    fn only_the_current_offers_choice_is_honoured() {
        let made = now_ms();
        let offer = Offer::new(vec!["/tab 1".to_string(), "/tab 2".to_string()], made);
        let wrong = if offer.id == "aaaa" { "bbbb" } else { "aaaa" };

        assert_eq!(
            offer.honour(&format!("{} 2", offer.id), made),
            Some("/tab 2".to_string())
        );
        assert_eq!(offer.honour(&format!("{wrong} 2"), made), None);
        assert_eq!(offer.honour(&format!("{} 0", offer.id), made), None);
        assert_eq!(offer.honour(&format!("{} 3", offer.id), made), None);
        assert_eq!(offer.honour(&format!("{} nope", offer.id), made), None);
        assert_eq!(offer.honour(&format!("{}2", offer.id), made), None);
        assert_eq!(
            offer.honour(&format!("{} 2", offer.id), made + OFFER_LIFETIME_MS),
            None
        );
        assert_eq!(
            offer.honour(&format!("{} 2", offer.id), made + OFFER_LIFETIME_MS - 1),
            Some("/tab 2".to_string())
        );
    }

    #[test]
    fn the_keyboard_packs_two_buttons_a_row_and_cuts_labels() {
        let labels = vec!["one".to_string(), "two".to_string(), "three".to_string()];
        let keyboard = inline_keyboard("abcd", &labels);
        let rows = keyboard["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].as_array().unwrap().len(), 2);
        assert_eq!(rows[1].as_array().unwrap().len(), 1);
        assert_eq!(rows[0][0]["text"], json!("one"));
        assert_eq!(rows[0][0]["callback_data"], json!("abcd 1"));
        assert_eq!(rows[0][1]["text"], json!("two"));
        assert_eq!(rows[0][1]["callback_data"], json!("abcd 2"));
        assert_eq!(rows[1][0]["text"], json!("three"));
        assert_eq!(rows[1][0]["callback_data"], json!("abcd 3"));

        let long = vec!["x".repeat(50)];
        let cut = inline_keyboard("abcd", &long);
        assert_eq!(
            cut["inline_keyboard"][0][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            40
        );

        let multi = vec!["é".repeat(50)];
        let cut = inline_keyboard("abcd", &multi);
        assert_eq!(cut["inline_keyboard"][0][0]["text"], json!("é".repeat(40)));
    }

    #[test]
    fn help_text_lists_every_command_and_the_plain_text_rule() {
        let help = help_text();
        for command in PHONE_COMMANDS {
            assert!(help.contains(command.usage), "{}", command.usage);
            assert!(
                help.contains(command.description),
                "{}",
                command.description
            );
        }
        assert!(help.contains(
            "plain text goes to the planner; @<lane> <task> works for the lanes open to remote control"
        ));
    }

    #[test]
    fn a_short_outbound_stays_one_message() {
        assert_eq!(split_outbound("hello\nworld"), vec!["hello\nworld"]);
        assert!(split_outbound("").is_empty());
    }

    #[test]
    fn a_long_outbound_splits_at_lines_and_keeps_every_character() {
        let line = format!("{}\n", "x".repeat(99));
        let text = line.repeat(100);

        let parts = split_outbound(&text);

        assert!(parts.len() > 1);
        assert!(
            parts
                .iter()
                .all(|part| part.chars().count() <= MAX_OUTBOUND_CHARS)
        );
        assert!(
            parts
                .iter()
                .take(parts.len() - 1)
                .all(|part| part.ends_with('\n'))
        );
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn a_long_line_splits_without_breaking_characters() {
        let text = "é".repeat(MAX_OUTBOUND_CHARS + 10);

        let parts = split_outbound(&text);

        assert_eq!(parts.len(), 2);
        assert_eq!(parts.concat(), text);
        assert_eq!(parts[0].chars().count(), MAX_OUTBOUND_CHARS);
    }

    #[test]
    fn proposal_ids_are_four_lowercase_letters() {
        for _ in 0..200 {
            let id = proposal_id();
            assert_eq!(id.len(), 4);
            assert!(id.bytes().all(|byte| byte.is_ascii_lowercase()));
        }
    }

    const TEST_TOKEN: &str = "123456:test-token-not-for-a-url";

    #[test]
    fn a_child_started_after_start_does_not_see_the_token() {
        if std::env::var_os("ONERIG_TOKEN_TEST_CHILD").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("report");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "remote::tests::token_child_probe",
                "--test-threads=1",
            ])
            .env(TOKEN_VARIABLE, TEST_TOKEN)
            .env("ONERIG_TOKEN_TEST_CHILD", "1")
            .env("ONERIG_TOKEN_TEST_REPORT", &report)
            .status()
            .unwrap();

        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(&report).unwrap(),
            "the child did not see the token"
        );
    }

    #[test]
    fn token_child_probe() {
        if std::env::var_os("ONERIG_TOKEN_TEST_CHILD").is_none() {
            return;
        }
        assert_eq!(capture_token().as_deref(), Some(TEST_TOKEN));

        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "remote::tests::token_grandchild_probe",
                "--test-threads=1",
            ])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn token_grandchild_probe() {
        let Some(report) = std::env::var_os("ONERIG_TOKEN_TEST_REPORT") else {
            return;
        };
        let message = if std::env::var_os(TOKEN_VARIABLE).is_some() {
            "the child saw the token"
        } else {
            "the child did not see the token"
        };
        std::fs::write(report, message).unwrap();
    }

    #[test]
    fn accept_picks_the_largest_photo_and_reads_its_caption_and_topic() {
        let config = telegram();
        let mut message = update();
        message["message"].as_object_mut().unwrap().remove("text");
        message["message"]["caption"] = json!("fix this layout");
        message["message"]["is_topic_message"] = json!(true);
        message["message"]["message_thread_id"] = json!(42);
        message["message"]["photo"] = json!([
            { "file_id": "small", "file_size": 100, "width": 90, "height": 90 },
            { "file_id": "big", "file_size": 5000, "width": 800, "height": 600 },
            { "file_id": "tie_small_area", "file_size": 5000, "width": 400, "height": 300 },
            { "file_id": "", "file_size": 99999, "width": 2000, "height": 2000 }
        ]);

        assert_eq!(
            accept(&message, &config, now_ms()).unwrap(),
            Accepted::Photo {
                update_id: 42,
                chat_id: 700,
                user_id: 800,
                first_name: "Owner".to_string(),
                file_id: "big".to_string(),
                caption: "fix this layout".to_string(),
                thread: Some(42),
            }
        );

        message["message"]
            .as_object_mut()
            .unwrap()
            .remove("caption");
        message["message"]["photo"] = json!([
            { "file_id": "first", "width": 100, "height": 100 },
            { "file_id": "later", "width": 100, "height": 100 }
        ]);
        match accept(&message, &config, now_ms()).unwrap() {
            Accepted::Photo {
                file_id, caption, ..
            } => {
                assert_eq!(file_id, "later");
                assert_eq!(caption, "");
            }
            other => panic!("expected photo, got {other:?}"),
        }

        for (sized, missing) in [
            (
                json!({ "file_id": "sized", "file_size": 1, "width": 1, "height": 1 }),
                json!({ "file_id": "missing", "width": 1, "height": 1 }),
            ),
            (
                json!({ "file_id": "sized", "file_size": 1, "width": 1, "height": 10 }),
                json!({ "file_id": "missing", "file_size": 1, "height": 10 }),
            ),
            (
                json!({ "file_id": "sized", "file_size": 1, "width": 10, "height": 1 }),
                json!({ "file_id": "missing", "file_size": 1, "width": 10 }),
            ),
        ] {
            message["message"]["photo"] = json!([sized, missing]);
            assert!(
                matches!(
                    accept(&message, &config, now_ms()),
                    Ok(Accepted::Photo { file_id, .. }) if file_id == "sized"
                ),
                "missing field must default to 0"
            );
        }
    }

    #[test]
    fn accept_takes_supported_image_documents_and_rejects_other_media() {
        let config = telegram();
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            let mut message = update();
            message["message"].as_object_mut().unwrap().remove("text");
            message["message"]["document"] = json!({ "file_id": "doc-1", "mime_type": mime });
            assert!(
                matches!(
                    accept(&message, &config, now_ms()),
                    Ok(Accepted::Photo { file_id, .. }) if file_id == "doc-1"
                ),
                "expected document {mime} to be accepted"
            );
        }

        for doc in [
            json!({ "file_id": "pdf-1", "mime_type": "application/pdf" }),
            json!({ "file_id": "no-mime" }),
            json!({ "file_id": "", "mime_type": "image/png" }),
        ] {
            let mut message = update();
            message["message"].as_object_mut().unwrap().remove("text");
            message["message"]["document"] = doc;
            assert_eq!(
                accept(&message, &config, now_ms()).unwrap_err(),
                Dropped::NoText
            );
        }

        let mut forwarded = update();
        forwarded["message"].as_object_mut().unwrap().remove("text");
        forwarded["message"]["photo"] = json!([{ "file_id": "p1", "file_size": 10 }]);
        forwarded["message"]["forward_origin"] = json!({ "type": "user" });
        assert_eq!(
            accept(&forwarded, &config, now_ms()).unwrap_err(),
            Dropped::Forwarded
        );

        let mut stale = update();
        stale["message"].as_object_mut().unwrap().remove("text");
        stale["message"]["photo"] = json!([{ "file_id": "p1", "file_size": 10 }]);
        stale["message"]["date"] = json!(1_699_999_900);
        assert_eq!(
            accept(&stale, &config, now_ms()).unwrap_err(),
            Dropped::Stale
        );

        let mut wrong_user = update();
        wrong_user["message"]
            .as_object_mut()
            .unwrap()
            .remove("text");
        wrong_user["message"]["photo"] = json!([{ "file_id": "p1", "file_size": 10 }]);
        wrong_user["message"]["from"]["id"] = json!(801);
        assert_eq!(
            accept(&wrong_user, &config, now_ms()).unwrap_err(),
            Dropped::WrongUser
        );
    }
}
