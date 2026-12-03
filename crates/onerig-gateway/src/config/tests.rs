use super::*;

/// The example of design section 3.
const EXAMPLE: &str = r#"listen = "127.0.0.1:4610"

[upstreams.anthropic-work]
api = "messages"
url = "https://api.anthropic.com"
key_env = "ANTHROPIC_KEY_WORK"

[upstreams.anthropic-home]
api = "messages"
url = "https://api.anthropic.com"
key_env = "ANTHROPIC_KEY_HOME"

[upstreams.deepseek-anthropic]
api = "messages"
url = "https://api.deepseek.com/anthropic"
key_env = "DEEPSEEK_API_KEY"
key_header = "bearer"

[upstreams.deepseek]
api = "chat"
url = "https://api.deepseek.com/v1"
key_env = "DEEPSEEK_API_KEY"

[upstreams.ollama]
api = "chat"
url = "http://127.0.0.1:11434/v1"

[groups.claude-api]
api = "messages"
members = [
  { upstream = "anthropic-work", model = "claude-opus-4-5" },
  { upstream = "anthropic-home", model = "claude-opus-4-5" },
]

[groups.deepseek-claude]
api = "messages"
members = [{ upstream = "deepseek-anthropic", model = "deepseek-chat" }]

[groups.deepseek-coder]
api = "chat"
members = [{ upstream = "deepseek", model = "deepseek-chat" }]
"#;

fn one_upstream(extra: &str) -> String {
    format!(
        r#"[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
{extra}
[groups.g]
api = "messages"
members = [{{ upstream = "a", model = "m" }}]
"#
    )
}

fn message(text: &str) -> String {
    parse(text).unwrap_err().to_string()
}

fn upstream(api: Api, url: &str) -> Upstream {
    Upstream {
        name: "a".into(),
        api,
        url: url.into(),
        key_env: None,
        key_header: KeyHeader::XApiKey,
        vendor: "host".into(),
        proxy: Proxy::None,
    }
}

#[test]
fn the_example_of_the_design_loads_with_its_defaults() {
    let config = parse(EXAMPLE).unwrap();

    assert_eq!(config.listen, onerig_core::gateway::DEFAULT_LISTEN);
    assert_eq!(config.upstreams.len(), 5);
    let work = &config.upstreams["anthropic-work"];
    assert_eq!(work.api, Api::Messages);
    assert_eq!(work.url, "https://api.anthropic.com");
    assert_eq!(work.key_env.as_deref(), Some("ANTHROPIC_KEY_WORK"));
    assert_eq!(work.key_header, KeyHeader::XApiKey);
    assert_eq!(work.vendor, "api.anthropic.com");
    assert_eq!(work.proxy, Proxy::None);
    assert_eq!(
        config.upstreams["deepseek-anthropic"].key_header,
        KeyHeader::Bearer
    );
    assert_eq!(config.upstreams["deepseek"].api, Api::Chat);
    assert_eq!(config.upstreams["deepseek"].key_header, KeyHeader::Bearer);
    assert_eq!(config.upstreams["ollama"].key_env, None);

    let claude = &config.groups["claude-api"];
    assert_eq!(claude.api, Api::Messages);
    assert_eq!(claude.members.len(), 2);
    assert_eq!(claude.members[1].upstream, "anthropic-home");
    assert_eq!(claude.members[1].model, "claude-opus-4-5");
    assert_eq!(config.groups["deepseek-coder"].api, Api::Chat);
}

#[test]
fn an_empty_file_means_the_default_listen_and_no_groups() {
    let config = parse("").unwrap();

    assert_eq!(config.listen, onerig_core::gateway::DEFAULT_LISTEN);
    assert!(config.upstreams.is_empty());
    assert!(config.groups.is_empty());
}

#[test]
fn a_listen_that_is_not_loopback_with_a_valid_port_is_refused() {
    for listen in [
        "0.0.0.0:4610",
        "localhost:4610",
        "127.0.0.1",
        "127.0.0.1:0",
        "127.0.0.1:70000",
        "[::1]",
    ] {
        let text = format!("listen = {listen:?}");
        let error = message(&text);

        assert!(error.starts_with("listen:"), "{listen}: {error}");
    }
    assert_eq!(
        parse("listen = \"[::1]:4610\"").unwrap().listen,
        "[::1]:4610"
    );
}

#[test]
fn a_trailing_slash_is_dropped_from_a_url() {
    let config = parse(&one_upstream("")).unwrap();
    assert_eq!(config.upstreams["a"].url, "https://api.anthropic.com");

    let slash =
        parse(&one_upstream("").replace("https://api.anthropic.com", "https://api.anthropic.com/"))
            .unwrap();
    assert_eq!(slash.upstreams["a"].url, "https://api.anthropic.com");
}

#[test]
fn an_http_url_is_only_allowed_to_a_loopback_host() {
    for url in [
        "http://127.0.0.1:11434/v1",
        "http://localhost:11434/v1",
        "http://[::1]:11434/v1",
        "https://example.com",
    ] {
        let text = one_upstream("").replace("https://api.anthropic.com", url);
        let config = parse(&text).unwrap();
        assert_eq!(config.upstreams["a"].url, url, "{url}");
    }

    for url in ["http://example.com", "http://localhost.evil.example"] {
        let text = one_upstream("").replace("https://api.anthropic.com", url);
        let error = message(&text);
        assert!(error.starts_with("upstreams.a.url:"), "{url}: {error}");
    }
}

#[test]
fn a_url_with_a_user_part_or_no_host_is_refused() {
    for url in ["https://user@api.anthropic.com", "https://", "http://"] {
        let text = one_upstream("").replace("https://api.anthropic.com", url);
        let error = message(&text);
        assert!(error.starts_with("upstreams.a.url:"), "{url}: {error}");
    }
}

#[test]
fn an_unknown_key_is_refused() {
    assert!(parse("[extra]\nx = 1\n").is_err());
    assert!(parse(&one_upstream("color = \"red\"")).is_err());
    assert!(
        parse(&one_upstream("").replace(
            r#"members = [{ upstream = "a", model = "m" }]"#,
            r#"members = [{ upstream = "a", model = "m", weight = 1 }]"#
        ))
        .is_err()
    );
}

#[test]
fn an_unknown_api_or_key_header_is_refused() {
    let api = message(&one_upstream("").replace(r#"api = "messages""#, r#"api = "completions""#));
    assert!(api.contains("unknown variant"), "{api}");

    let header = message(&one_upstream("key_header = \"basic\""));
    assert!(header.contains("unknown variant"), "{header}");
}

#[test]
fn key_headers_and_vendors_default_from_the_api_and_host() {
    let text = r#"
[upstreams.m]
api = "messages"
url = "https://api.anthropic.com:443/v1"

[upstreams.r]
api = "responses"
url = "https://api.openai.com/v1"

[upstreams.c]
api = "chat"
url = "https://api.deepseek.com/v1"
"#;
    let config = parse(text).unwrap();

    assert_eq!(config.upstreams["m"].key_header, KeyHeader::XApiKey);
    assert_eq!(config.upstreams["m"].vendor, "api.anthropic.com");
    assert_eq!(config.upstreams["r"].key_header, KeyHeader::Bearer);
    assert_eq!(config.upstreams["c"].key_header, KeyHeader::Bearer);
    assert_eq!(config.upstreams["r"].vendor, "api.openai.com");
}

#[test]
fn a_proxy_defaults_to_none_and_is_ignored_for_a_loopback_upstream() {
    let text = r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[upstreams.env]
api = "messages"
url = "https://api.anthropic.com"
proxy = "env"

[upstreams.url]
api = "messages"
url = "https://api.anthropic.com"
proxy = "http://proxy.example:8080"

[upstreams.local]
api = "chat"
url = "http://127.0.0.1:11434/v1"
proxy = "env"
"#;
    let config = parse(text).unwrap();

    assert_eq!(config.upstreams["a"].proxy, Proxy::None);
    assert_eq!(config.upstreams["env"].proxy, Proxy::Env);
    assert_eq!(
        config.upstreams["url"].proxy,
        Proxy::Url("http://proxy.example:8080".into())
    );
    assert_eq!(config.upstreams["local"].proxy, Proxy::None);
}

#[test]
fn a_group_name_is_one_to_sixty_four_safe_characters() {
    let long_ok = "a".repeat(64);
    for name in ["ok.name/a-b_c9", "g", long_ok.as_str()] {
        let text = format!(
            r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[groups."{name}"]
api = "messages"
members = [{{ upstream = "a", model = "m" }}]
"#
        );
        assert!(parse(&text).is_ok(), "{name}");
    }

    let long_bad = "a".repeat(65);
    for name in ["Upper", "a b", "a:b", long_bad.as_str()] {
        let text = format!(
            r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[groups."{name}"]
api = "messages"
members = [{{ upstream = "a", model = "m" }}]
"#
        );
        let error = message(&text);
        assert!(
            error.starts_with(&format!("groups.{name}:")),
            "{name}: {error}"
        );
    }
}

#[test]
fn a_group_without_members_is_refused() {
    let error = message(&one_upstream("").replace(
        r#"members = [{ upstream = "a", model = "m" }]"#,
        "members = []",
    ));

    assert!(error.starts_with("groups.g:"), "{error}");
}

#[test]
fn a_member_must_name_a_known_upstream_of_the_groups_api() {
    let unknown = message(&one_upstream("").replace("upstream = \"a\"", "upstream = \"nope\""));
    assert!(unknown.starts_with("groups.g.members[0]:"), "{unknown}");
    assert!(unknown.contains("no upstream named nope"), "{unknown}");

    let mismatch = message(&one_upstream("").replace(
        r#"api = "messages"
url = "https://api.anthropic.com""#,
        r#"api = "chat"
url = "https://api.anthropic.com""#,
    ));
    assert!(mismatch.starts_with("groups.g.members[0]:"), "{mismatch}");
}

#[test]
fn the_same_upstream_twice_in_one_group_is_refused() {
    let text = one_upstream("").replace(
        r#"members = [{ upstream = "a", model = "m" }]"#,
        r#"members = [
  { upstream = "a", model = "m" },
  { upstream = "a", model = "other" },
]"#,
    );
    let error = message(&text);

    assert!(error.starts_with("groups.g.members[1]:"), "{error}");
    assert!(error.contains("appears twice"), "{error}");
}

#[test]
fn a_group_with_more_than_one_vendor_is_refused() {
    let text = r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[upstreams.b]
api = "messages"
url = "https://api.deepseek.com/anthropic"

[groups.g]
api = "messages"
members = [
  { upstream = "a", model = "m" },
  { upstream = "b", model = "m" },
]
"#;
    let error = message(text);

    assert!(error.starts_with("groups.g:"), "{error}");
    assert!(error.contains("vendor"), "{error}");
}

#[test]
fn a_responses_group_takes_one_member() {
    let text = r#"
[upstreams.a]
api = "responses"
url = "https://api.openai.com/v1"

[upstreams.b]
api = "responses"
url = "https://api.openai.com/v1"

[groups.g]
api = "responses"
members = [
  { upstream = "a", model = "m" },
  { upstream = "b", model = "m" },
]
"#;
    let error = message(text);

    assert!(error.starts_with("groups.g:"), "{error}");
}

#[test]
fn upstream_url_appends_the_path_each_api_takes() {
    let messages = upstream(Api::Messages, "https://api.anthropic.com");
    assert_eq!(
        upstream_url(&messages, "/v1/messages"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        upstream_url(&messages, "/v1/messages?beta=true"),
        "https://api.anthropic.com/v1/messages?beta=true"
    );

    let responses = upstream(Api::Responses, "https://api.openai.com/v1");
    assert_eq!(
        upstream_url(&responses, "/v1/responses"),
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        upstream_url(&responses, "/v1/responses?stream=true"),
        "https://api.openai.com/v1/responses?stream=true"
    );

    let chat = upstream(Api::Chat, "https://api.deepseek.com/v1");
    assert_eq!(
        upstream_url(&chat, "/v1/chat/completions"),
        "https://api.deepseek.com/v1/chat/completions"
    );
    assert_eq!(
        upstream_url(&chat, "/v1/chat/completions?x=1"),
        "https://api.deepseek.com/v1/chat/completions?x=1"
    );
}

#[test]
fn read_keys_reads_each_variable_once_and_reports_the_missing() {
    let text = r#"
[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
key_env = "SET"

[upstreams.b]
api = "messages"
url = "https://api.anthropic.com"
key_env = "MISSING"

[upstreams.c]
api = "messages"
url = "https://api.anthropic.com"
key_env = "SET"

[upstreams.d]
api = "messages"
url = "https://api.anthropic.com"

[groups.g]
api = "messages"
members = [{ upstream = "a", model = "m" }]
"#;
    let config = parse(text).unwrap();
    let calls = std::cell::RefCell::new(Vec::new());
    let keys = read_keys(&config, |name| {
        calls.borrow_mut().push(name.to_string());
        (name == "SET").then(|| "secret".to_string())
    });

    assert_eq!(
        keys.by_env,
        BTreeMap::from([("SET".to_string(), "secret".to_string())])
    );
    assert_eq!(keys.disabled, ["member b is disabled: MISSING is not set"]);
    assert_eq!(*calls.borrow(), ["SET", "MISSING"]);
}

#[test]
fn an_empty_variable_disables_its_member_too() {
    let config = parse(&one_upstream("key_env = \"EMPTY\"")).unwrap();
    let keys = read_keys(&config, |_| Some(String::new()));

    assert!(keys.by_env.is_empty());
    assert_eq!(keys.disabled, ["member a is disabled: EMPTY is not set"]);
}

#[test]
fn load_reads_a_file_and_reports_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gateway.toml");

    let missing = load(&path).unwrap_err().to_string();
    assert!(missing.contains("gateway.toml"), "{missing}");

    std::fs::write(&path, EXAMPLE).unwrap();
    assert!(load(&path).is_ok());
}
