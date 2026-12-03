//! The `check` report: the lanes to paste into onerig's configuration
//! (design section 7).

use std::path::PathBuf;

use crate::config::{self, Api, ConfigError, GatewayConfig, Group, Keys};

/// The `check` subcommand: prints the report or the error and gives its code.
pub fn command(given: Option<PathBuf>) -> u8 {
    match run(given.or_else(config::default_path), |name| {
        std::env::var(name).ok()
    }) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            2
        }
    }
}

/// Loads `path` (or explains there is none), reads the keys and reports.
pub fn run(
    path: Option<PathBuf>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String, ConfigError> {
    let Some(path) = path else {
        return Err(ConfigError::new("set HOME or pass --config"));
    };
    let config = config::load(&path)?;
    let keys = config::read_keys(&config, env);
    Ok(report(&config, &keys))
}

/// The disabled members first, then one lane per group in name order.
pub fn report(config: &GatewayConfig, keys: &Keys) -> String {
    let mut sections = Vec::new();
    if !keys.disabled.is_empty() {
        sections.push(keys.disabled.join("\n"));
    }
    for (name, group) in &config.groups {
        sections.push(lane(name, group, &config.listen));
    }
    sections.join("\n\n")
}

fn lane(group_name: &str, group: &Group, listen: &str) -> String {
    let lane = lane_name(group_name);
    let mut text = format!(
        "[lanes.{lane}]     # group \"{group_name}\" ({})\nharness = \"{}\"\n",
        group.api.name(),
        harness(group.api)
    );
    if group.api == Api::Responses {
        text.push_str("provider = \"gateway\"\n");
    }
    let base = if group.api == Api::Messages {
        format!("http://{listen}")
    } else {
        format!("http://{listen}/v1")
    };
    text.push_str(&format!("model = \"{group_name}\"\nbase_url = \"{base}\""));
    text
}

fn harness(api: Api) -> &'static str {
    match api {
        Api::Messages => "claude",
        Api::Responses => "codex",
        Api::Chat => "opencode",
    }
}

/// `gw-` plus the group name with `.` and `/` replaced, cut to 32 characters.
fn lane_name(group_name: &str) -> String {
    let name: String = group_name
        .chars()
        .map(|character| match character {
            '.' | '/' => '-',
            other => other,
        })
        .collect();
    format!("gw-{name}").chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{parse, read_keys};

    const THREE_APIS: &str = r#"
listen = "127.0.0.1:4610"

[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
key_env = "A"

[upstreams.o]
api = "responses"
url = "https://api.openai.com/v1"
key_env = "O"

[upstreams.d]
api = "chat"
url = "https://api.deepseek.com/v1"
key_env = "D"

[groups.chat-g]
api = "chat"
members = [{ upstream = "d", model = "m" }]

[groups.msg-g]
api = "messages"
members = [{ upstream = "a", model = "m" }]

[groups.resp-g]
api = "responses"
members = [{ upstream = "o", model = "m" }]
"#;

    #[test]
    fn one_group_of_each_api_gives_its_lane() {
        let config = parse(THREE_APIS).unwrap();
        let keys = read_keys(&config, |_| Some("secret".into()));

        assert_eq!(
            report(&config, &keys),
            r#"[lanes.gw-chat-g]     # group "chat-g" (chat)
harness = "opencode"
model = "chat-g"
base_url = "http://127.0.0.1:4610/v1"

[lanes.gw-msg-g]     # group "msg-g" (messages)
harness = "claude"
model = "msg-g"
base_url = "http://127.0.0.1:4610"

[lanes.gw-resp-g]     # group "resp-g" (responses)
harness = "codex"
provider = "gateway"
model = "resp-g"
base_url = "http://127.0.0.1:4610/v1""#
        );
    }

    #[test]
    fn a_disabled_members_line_comes_first() {
        let text = r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
key_env = "MISSING"

[groups.msg-g]
api = "messages"
members = [{ upstream = "a", model = "m" }]
"#;
        let config = parse(text).unwrap();
        let keys = read_keys(&config, |_| None);

        assert_eq!(
            report(&config, &keys),
            r#"member a is disabled: MISSING is not set

[lanes.gw-msg-g]     # group "msg-g" (messages)
harness = "claude"
model = "msg-g"
base_url = "http://127.0.0.1:4610""#
        );
    }

    #[test]
    fn the_listen_address_is_written_verbatim() {
        let config = parse(&THREE_APIS.replace("127.0.0.1", "[::1]")).unwrap();
        let keys = read_keys(&config, |_| Some("secret".into()));

        assert!(
            report(&config, &keys).contains(r#"base_url = "http://[::1]:4610/v1""#),
            "{}",
            report(&config, &keys)
        );
    }

    #[test]
    fn a_lane_name_turns_dots_and_slashes_into_dashes() {
        assert_eq!(lane_name("deepseek-claude"), "gw-deepseek-claude");
        assert_eq!(lane_name("a.b/c"), "gw-a-b-c");
    }

    #[test]
    fn a_lane_name_is_cut_to_32_characters() {
        let name = lane_name(&"x".repeat(40));

        assert_eq!(name.len(), 32);
        assert!(name.starts_with("gw-"));
        assert_eq!(name, format!("gw-{}", "x".repeat(29)));
    }

    fn written(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.toml");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn run_without_a_path_says_to_set_home_or_pass_config() {
        let error = run(None, |_| None).unwrap_err();

        assert_eq!(error.to_string(), "set HOME or pass --config");
    }

    #[test]
    fn run_on_a_file_gives_the_report() {
        let config = r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
key_env = "A"

[groups.msg-g]
api = "messages"
members = [{ upstream = "a", model = "m" }]
"#;
        let (_dir, path) = written(config);

        let text = run(Some(path), |_| Some("secret".into())).unwrap();

        assert_eq!(
            text,
            r#"[lanes.gw-msg-g]     # group "msg-g" (messages)
harness = "claude"
model = "msg-g"
base_url = "http://127.0.0.1:4610""#
        );
    }

    #[test]
    fn run_on_a_bad_listen_gives_the_listen_error() {
        let (_dir, path) = written("listen = \"0.0.0.0:4610\"");

        let error = run(Some(path), |_| None).unwrap_err();

        assert!(error.to_string().starts_with("listen:"), "{error}");
    }

    #[test]
    fn command_on_a_file_returns_zero() {
        let (_dir, path) = written(
            r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[groups.msg-g]
api = "messages"
members = [{ upstream = "a", model = "m" }]
"#,
        );

        assert_eq!(command(Some(path)), 0);
    }

    #[test]
    fn command_on_a_missing_file_returns_two() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.toml");

        assert_eq!(command(Some(path)), 2);
    }
}
