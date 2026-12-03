//! Remote control (build step 26): configuration, acceptance checks, command
//! parsing and the pieces the chat screen shares with the Telegram threads.
//!
//! The token is read and removed from the environment at the very start of
//! `main`, before any thread or child process exists, so no harness or check
//! can inherit it.

pub(crate) mod pairing;
pub(crate) mod telegram;
pub(crate) mod web;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The environment variable that carries the bot token.
pub(crate) const TOKEN_VARIABLE: &str = "ONERIG_TELEGRAM_TOKEN";

/// How many characters one outbound message may carry. Telegram allows 4096;
/// the lower limit leaves room for the lines a message is joined with.
pub(crate) const MAX_OUTBOUND_CHARS: usize = 3500;

/// A message is accepted only if it is no older than this.
const MAX_AGE_MS: u64 = 60_000;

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
}

/// An accepted update: the owner's text in the paired private chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Accepted {
    pub(crate) update_id: i64,
    pub(crate) chat_id: i64,
    pub(crate) user_id: i64,
    pub(crate) first_name: String,
    pub(crate) text: String,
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
    let message = update
        .get("message")
        .and_then(Value::as_object)
        .ok_or(Dropped::NoMessage)?;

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

    let from = message.get("from").ok_or(Dropped::Malformed)?;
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
    if message.contains_key("forward_origin") {
        return Err(Dropped::Forwarded);
    }
    if message.contains_key("via_bot") {
        return Err(Dropped::ViaBot);
    }

    let date = message
        .get("date")
        .and_then(Value::as_u64)
        .ok_or(Dropped::Malformed)?;
    if now.abs_diff(date.saturating_mul(1000)) > MAX_AGE_MS {
        return Err(Dropped::Stale);
    }

    let text = message
        .get("text")
        .and_then(Value::as_str)
        .ok_or(Dropped::NoText)?;
    let first_name = from
        .get("first_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Accepted {
        update_id,
        chat_id,
        user_id,
        first_name,
        text: text.to_string(),
    })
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
        name: "btw",
        usage: "/btw <question>",
        description: "ask the planner a side question",
    },
];

/// What an accepted message asks the screen to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteCommand {
    Help,
    Status,
    Tab(u32),
    Go(String),
    Stop,
    Btw(String),
    Lane { lane: String, task: String },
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
    if rest.is_empty() {
        return parse_bare(head);
    }
    match head {
        "/tab" => match rest.parse::<u32>() {
            Ok(number) if number >= 1 => RemoteCommand::Tab(number),
            _ => refused(),
        },
        "/go" if is_proposal_id(rest) => RemoteCommand::Go(rest.to_string()),
        "/btw" => RemoteCommand::Btw(rest.to_string()),
        "/pair" if !rest.contains(char::is_whitespace) => RemoteCommand::Pair(rest.to_string()),
        _ => refused(),
    }
}

fn parse_bare(head: &str) -> RemoteCommand {
    match head {
        "/status" => RemoteCommand::Status,
        "/stop" => RemoteCommand::Stop,
        "/help" => RemoteCommand::Help,
        "/tab" | "/go" | "/btw" => usage_refusal(&head[1..]),
        _ => refused(),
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

fn split_head(text: &str) -> (&str, &str) {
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

/// A message for the sender thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outbound {
    Text {
        chat_id: i64,
        text: String,
    },
    /// setMyCommands for a chat that has just paired (design section 3).
    Commands {
        chat_id: i64,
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
            Accepted {
                update_id: 42,
                chat_id: 700,
                user_id: 800,
                first_name: "Owner".to_string(),
                text: "/status".to_string(),
            }
        );
    }

    #[test]
    fn the_allowlist_maps_as_designed() {
        let lanes = vec!["work".to_string()];
        assert_eq!(parse_command("/status", &lanes), RemoteCommand::Status);
        assert_eq!(parse_command("/tab 2", &lanes), RemoteCommand::Tab(2));
        assert_eq!(
            parse_command("/go abcd", &lanes),
            RemoteCommand::Go("abcd".to_string())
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
            "/profile",
            "/profile cheap",
            "/profile save best",
            "/memory",
            "/memory add a note",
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
        assert_eq!(
            parse_command("/tab", &lanes),
            RemoteCommand::Refused("usage: /tab <n>".to_string())
        );
        assert_eq!(
            parse_command("/go", &lanes),
            RemoteCommand::Refused("usage: /go <id>".to_string())
        );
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
}
