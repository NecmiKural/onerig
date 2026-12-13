//! Live model lists for the `/model` picker: each harness CLI's own listing,
//! OpenAI's Codex catalog and DeepSeek's `/models` reply.

use std::collections::BTreeMap;

use onerig_core::adapter::{agy, codex, opencode};
use onerig_core::catalog::{ModelEffort, ProviderId, default_models};
use onerig_core::config::HarnessKind;
use serde_json::Value;

/// Each provider's fetched `(id, label)` list, keyed by the provider whose
/// list it is (see `list_key`).
pub(crate) type ModelLists = BTreeMap<ProviderId, Vec<(String, String)>>;

/// Each model's reasoning levels, keyed by the model id; codex is the only
/// provider whose live list says them.
pub(crate) type ModelEfforts = BTreeMap<String, ModelEffort>;

/// One fetch's answer: the provider's `(id, label)` list and, for codex, each
/// model's levels.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Fetched {
    pub models: Vec<(String, String)>,
    pub efforts: ModelEfforts,
}

/// A function that fetches one provider's list and efforts, given the harness
/// binary.
pub(crate) type ModelFetch = fn(&str) -> Fetched;

/// The providers whose lists are fetched live. Agy handover shares Agy's list
/// and Claude's CLI has no model list, so neither is here.
pub(crate) const FETCHED_PROVIDERS: [ProviderId; 4] = [
    ProviderId::AgyDirect,
    ProviderId::OpenCode,
    ProviderId::CodexOpenai,
    ProviderId::CodexDeepseek,
];

/// The provider whose fetched list `provider` shows.
pub(crate) fn list_key(provider: ProviderId) -> ProviderId {
    match provider {
        ProviderId::AgyHandover => ProviderId::AgyDirect,
        other => other,
    }
}

/// The harness whose binary fetches `provider`'s list, and the fetch itself;
/// none for a provider without a live list.
pub(crate) fn model_fetcher(provider: ProviderId) -> Option<(HarnessKind, ModelFetch)> {
    match list_key(provider) {
        ProviderId::AgyDirect => Some((HarnessKind::Agy, fetch_agy_models as ModelFetch)),
        ProviderId::OpenCode => Some((HarnessKind::OpenCode, fetch_opencode_models)),
        ProviderId::CodexOpenai => Some((HarnessKind::Codex, fetch_codex_models)),
        ProviderId::CodexDeepseek => Some((HarnessKind::Codex, fetch_deepseek_models)),
        _ => None,
    }
}

/// The models a provider offers: its fetched list when that is not empty, else
/// the catalog's defaults. Agy and OpenCode list their models from the CLI,
/// OpenAI from Codex's catalog and DeepSeek from its API.
pub(crate) fn listed_models(provider: ProviderId, lists: &ModelLists) -> Vec<(String, String)> {
    if let Some(fetched) = lists
        .get(&list_key(provider))
        .filter(|list| !list.is_empty())
    {
        return fetched.clone();
    }
    default_models(provider)
        .iter()
        .map(|model| ((*model).to_string(), (*model).to_string()))
        .collect()
}

fn fetch_cli_models(bin: &str, args: &[&str], extra_env: Option<(&str, &str)>) -> Vec<String> {
    // On Windows npm installs .cmd shims that `Command::new` cannot find without PATHEXT.
    let program = onerig_core::process::which(std::path::Path::new(bin))
        .unwrap_or_else(|| std::path::PathBuf::from(bin));
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    if let Some((k, v)) = extra_env {
        cmd.env(k, v);
    }
    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Fetches live models from `agy models` (never starts a model turn).
pub fn fetch_agy_models(bin: &str) -> Fetched {
    let lines = fetch_cli_models(
        bin,
        &["models"],
        Some(("AGY_CLI_DISABLE_AUTO_UPDATE", "true")),
    );
    Fetched {
        models: agy::parse_models(&lines),
        efforts: ModelEfforts::new(),
    }
}

/// Fetches live models from `opencode models` (never starts a model turn).
pub fn fetch_opencode_models(bin: &str) -> Fetched {
    Fetched {
        models: opencode::parse_models(&fetch_cli_models(bin, &["models"], None)),
        efforts: ModelEfforts::new(),
    }
}

/// The Codex config file the CLI reads: `CODEX_HOME/config.toml` when
/// `CODEX_HOME` holds a path, else `~/.codex/config.toml`, else nothing.
pub(crate) fn codex_config_path(
    codex_home: Option<std::ffi::OsString>,
    home: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    if let Some(codex_home) = codex_home.filter(|value| !value.is_empty()) {
        return Some(std::path::PathBuf::from(codex_home).join("config.toml"));
    }
    home.map(|home| home.join(".codex").join("config.toml"))
}

/// `models` with the config's own top-level `model` put first, so a model the
/// catalog does not list yet still shows up in the picker. A list that is
/// empty, a config that will not parse or names no model, a model already in
/// the list and a `model_provider` other than `openai` all leave it unchanged.
pub(crate) fn with_configured_model(
    mut models: Vec<(String, String)>,
    config_text: Option<&str>,
) -> Vec<(String, String)> {
    if models.is_empty() {
        return models;
    }
    let Some(text) = config_text else {
        return models;
    };
    let Ok(config) = toml::from_str::<toml::Table>(text) else {
        return models;
    };
    let Some(model) = config
        .get("model")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    else {
        return models;
    };
    let other_provider = config
        .get("model_provider")
        .and_then(toml::Value::as_str)
        .is_some_and(|provider| provider != "openai");
    if other_provider || models.iter().any(|(id, _)| id == model) {
        return models;
    }
    models.insert(0, (model.to_string(), model.to_string()));
    models
}

/// Fetches the models the signed-in account can pick from `codex debug
/// models`, plus the model its config names; it never starts a model turn.
pub fn fetch_codex_models(bin: &str) -> Fetched {
    let lines = fetch_cli_models(bin, &["debug", "models"], None);
    let config_text = codex_config_path(std::env::var_os("CODEX_HOME"), std::env::home_dir())
        .and_then(|path| std::fs::read_to_string(path).ok());
    codex_fetched(&lines, config_text.as_deref())
}

/// Reads one `codex debug models` output twice: the list, with the config's
/// own model put first, and each listed model's reasoning levels.
pub(crate) fn codex_fetched(lines: &[String], config_text: Option<&str>) -> Fetched {
    Fetched {
        models: with_configured_model(codex::parse_models(lines), config_text),
        efforts: codex::parse_model_efforts(lines),
    }
}

/// Parses DeepSeek's OpenAI-style `GET /models` reply into `(id, name)` pairs,
/// in reply order. Anything that is not such a reply is empty.
pub(crate) fn parse_deepseek_models(body: &str) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(data) = value["data"].as_array() else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|model| {
            let id = model["id"].as_str().filter(|id| !id.is_empty())?;
            let name = model["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some((id.to_string(), name.to_string()))
        })
        .collect()
}

/// Fetches DeepSeek's model list with the key in `DEEPSEEK_API_KEY`; without a
/// key, or on any API or reply error, the list is empty.
pub fn fetch_deepseek_models(_bin: &str) -> Fetched {
    Fetched {
        models: fetch_deepseek_list(),
        efforts: ModelEfforts::new(),
    }
}

fn fetch_deepseek_list() -> Vec<(String, String)> {
    let Ok(key) = std::env::var("DEEPSEEK_API_KEY") else {
        return Vec::new();
    };
    let key = key.trim();
    if key.is_empty() {
        return Vec::new();
    }
    let agent = ureq::Agent::new_with_config(crate::remote::telegram::agent_config());
    let Ok(mut response) = agent
        .get("https://api.deepseek.com/models")
        .header("authorization", format!("Bearer {key}"))
        .call()
    else {
        return Vec::new();
    };
    if response.status().as_u16() != 200 {
        return Vec::new();
    }
    let Ok(body) = response.body_mut().read_to_string() else {
        return Vec::new();
    };
    parse_deepseek_models(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::Effort;
    use serde_json::json;

    fn defaults(provider: ProviderId) -> Vec<(String, String)> {
        default_models(provider)
            .iter()
            .map(|model| ((*model).to_string(), (*model).to_string()))
            .collect()
    }

    fn one(id: &str, label: &str) -> Vec<(String, String)> {
        vec![(id.to_string(), label.to_string())]
    }

    #[test]
    fn listed_models_prefers_the_fetched_lists_for_each_provider() {
        let agy = one("gemini-4-carbon-high", "gemini-4-carbon-high");
        let opencode = one("kimi", "opencode-go/kimi-k3.1-pro");
        let codex = one("gpt-6.2-sol", "GPT-6.2 Sol");
        let deepseek = one("deepseek-flash", "DeepSeek-V4.1-Flash");
        let lists = ModelLists::from([
            (ProviderId::AgyDirect, agy.clone()),
            (ProviderId::OpenCode, opencode.clone()),
            (ProviderId::CodexOpenai, codex.clone()),
            (ProviderId::CodexDeepseek, deepseek.clone()),
        ]);

        assert_eq!(listed_models(ProviderId::AgyDirect, &lists), agy);
        assert_eq!(listed_models(ProviderId::AgyHandover, &lists), agy);
        assert_eq!(listed_models(ProviderId::OpenCode, &lists), opencode);
        assert_eq!(listed_models(ProviderId::CodexOpenai, &lists), codex);
        assert_eq!(listed_models(ProviderId::CodexDeepseek, &lists), deepseek);
        assert_eq!(
            listed_models(ProviderId::Claude, &lists),
            defaults(ProviderId::Claude)
        );
    }

    #[test]
    fn listed_models_falls_back_to_the_defaults_when_nothing_was_fetched() {
        let empty = ModelLists::from([(ProviderId::OpenCode, Vec::new())]);
        for provider in FETCHED_PROVIDERS {
            assert_eq!(listed_models(provider, &empty), defaults(provider));
        }
        assert_eq!(
            listed_models(ProviderId::AgyHandover, &ModelLists::new()),
            defaults(ProviderId::AgyHandover)
        );
    }

    #[test]
    fn list_key_shares_agy_s_list_with_the_handover_provider_only() {
        assert_eq!(list_key(ProviderId::AgyHandover), ProviderId::AgyDirect);
        for provider in FETCHED_PROVIDERS {
            assert_eq!(list_key(provider), provider);
        }
        assert_eq!(list_key(ProviderId::Claude), ProviderId::Claude);
    }

    #[test]
    fn model_fetcher_runs_each_list_with_its_own_harness() {
        let fetcher =
            |provider| model_fetcher(provider).map(|(kind, fetch)| (kind, fetch as usize));
        assert_eq!(
            fetcher(ProviderId::AgyDirect),
            Some((HarnessKind::Agy, fetch_agy_models as ModelFetch as usize))
        );
        assert_eq!(
            fetcher(ProviderId::AgyHandover),
            fetcher(ProviderId::AgyDirect)
        );
        assert_eq!(
            fetcher(ProviderId::OpenCode),
            Some((
                HarnessKind::OpenCode,
                fetch_opencode_models as ModelFetch as usize
            ))
        );
        assert_eq!(
            fetcher(ProviderId::CodexOpenai),
            Some((
                HarnessKind::Codex,
                fetch_codex_models as ModelFetch as usize
            ))
        );
        assert_eq!(
            fetcher(ProviderId::CodexDeepseek),
            Some((
                HarnessKind::Codex,
                fetch_deepseek_models as ModelFetch as usize
            ))
        );
        assert_eq!(fetcher(ProviderId::Claude), None);
    }

    #[test]
    fn parse_deepseek_models_reads_the_openai_style_reply_in_order() {
        let body = r#"{"object":"list","data":[
            {"id":"deepseek-flash","name":"DeepSeek-V4.1-Flash"},
            {"id":"deepseek-v4-pro","name":"DeepSeek-V4-Pro"}
        ]}"#;

        assert_eq!(
            parse_deepseek_models(body),
            [
                (
                    "deepseek-flash".to_string(),
                    "DeepSeek-V4.1-Flash".to_string()
                ),
                ("deepseek-v4-pro".to_string(), "DeepSeek-V4-Pro".to_string()),
            ]
        );
    }

    #[test]
    fn parse_deepseek_models_uses_the_id_when_the_name_is_missing() {
        let body = r#"{"object":"list","data":[
            {"id":"deepseek-flash"},
            {"id":"deepseek-v4-pro","name":""}
        ]}"#;

        assert_eq!(
            parse_deepseek_models(body),
            [
                ("deepseek-flash".to_string(), "deepseek-flash".to_string()),
                ("deepseek-v4-pro".to_string(), "deepseek-v4-pro".to_string()),
            ]
        );
    }

    #[test]
    fn parse_deepseek_models_reads_an_error_body_as_no_models() {
        assert_eq!(
            parse_deepseek_models(r#"{"error":{"message":"invalid key"}}"#),
            Vec::new()
        );
    }

    #[test]
    fn parse_deepseek_models_reads_garbage_as_no_models() {
        assert_eq!(parse_deepseek_models("not json"), Vec::new());
        assert_eq!(parse_deepseek_models(""), Vec::new());
    }

    #[cfg(unix)]
    #[test]
    fn fetch_cli_models_returns_the_stdout_lines_and_is_empty_on_failure() {
        let args = ["-c", "printf \"a\\nb\\n\"; test \"$ONERIG_T\" = 1"];

        assert_eq!(
            fetch_cli_models("sh", &args, Some(("ONERIG_T", "1"))),
            ["a".to_string(), "b".to_string()]
        );
        assert_eq!(fetch_cli_models("sh", &args, None), Vec::<String>::new());
        assert_eq!(
            fetch_cli_models("onerig-no-such-binary", &[], None),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_codex_fetch_reads_models_and_their_efforts_from_one_listing() {
        let lines = vec![
            json!({ "models": [
                {
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3 Astra",
                    "priority": 1,
                    "visibility": "list",
                    "supported_reasoning_levels": [
                        { "effort": "low" },
                        { "effort": "medium" },
                        { "effort": "high" }
                    ],
                    "default_reasoning_level": "medium"
                }
            ] })
            .to_string(),
        ];

        let fetched = codex_fetched(&lines, None);

        assert_eq!(
            fetched.models,
            [("gpt-6.3-astra".to_string(), "GPT-6.3 Astra".to_string())]
        );
        assert_eq!(
            fetched.efforts["gpt-6.3-astra"],
            ModelEffort {
                levels: vec![Effort::Low, Effort::Medium, Effort::High],
                default: Some(Effort::Medium),
            }
        );
    }

    #[test]
    fn codex_config_path_reads_codex_home_before_the_default_home() {
        let codex = Some(std::ffi::OsString::from("/opt/codex"));
        let home = Some(std::path::PathBuf::from("/home/me"));

        assert_eq!(
            codex_config_path(codex, home.clone()),
            Some(std::path::PathBuf::from("/opt/codex/config.toml"))
        );
        assert_eq!(
            codex_config_path(Some(std::ffi::OsString::new()), home),
            Some(std::path::PathBuf::from("/home/me/.codex/config.toml"))
        );
        assert_eq!(
            codex_config_path(Some(std::ffi::OsString::new()), None),
            None
        );
        assert_eq!(codex_config_path(None, None), None);
    }

    #[test]
    fn with_configured_model_prepends_a_model_the_list_lacks() {
        let models = one("gpt-6.3-astra", "GPT-6.3 Astra");

        assert_eq!(
            with_configured_model(models, Some("model = \"gpt-6.4-sol\"\n")),
            [
                ("gpt-6.4-sol".to_string(), "gpt-6.4-sol".to_string()),
                ("gpt-6.3-astra".to_string(), "GPT-6.3 Astra".to_string()),
            ]
        );
    }

    #[test]
    fn with_configured_model_prepends_under_the_openai_provider() {
        let config = "model = \" gpt-6.4-sol \"\nmodel_provider = \"openai\"\n";

        assert_eq!(
            with_configured_model(one("gpt-6.3-astra", "GPT-6.3 Astra"), Some(config))[0],
            ("gpt-6.4-sol".to_string(), "gpt-6.4-sol".to_string())
        );
    }

    #[test]
    fn with_configured_model_leaves_the_list_alone_when_it_cannot_add_to_it() {
        let models = one("gpt-6.3-astra", "GPT-6.3 Astra");

        for config in [
            Some("model = \"gpt-6.3-astra\"\n"),
            Some("model = \"gpt-6.4-sol\"\nmodel_provider = \"deepseek\"\n"),
            Some("model = \"gpt-6.4-sol\"\nmodel_provider = \"openrouter\"\n"),
            Some("model = \"   \"\n"),
            Some("model_name = \"gpt-6.4-sol\"\n"),
            Some("this is not toml"),
            None,
        ] {
            assert_eq!(
                with_configured_model(models.clone(), config),
                models,
                "{config:?}"
            );
        }
    }

    #[test]
    fn with_configured_model_keeps_an_empty_list_empty() {
        assert!(with_configured_model(Vec::new(), Some("model = \"gpt-6.4-sol\"\n")).is_empty());
        assert!(with_configured_model(Vec::new(), None).is_empty());
    }

    #[test]
    fn fetch_deepseek_models_is_empty_without_a_key() {
        let before = std::env::var_os("DEEPSEEK_API_KEY");
        // SAFETY: this test is the only reader of the variable, and it puts the
        // value back before it ends; no request is made without a key.
        unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };
        assert_eq!(fetch_deepseek_models("deepseek"), Fetched::default());
        unsafe { std::env::set_var("DEEPSEEK_API_KEY", "   ") };
        assert_eq!(fetch_deepseek_models("deepseek"), Fetched::default());
        match before {
            Some(value) => unsafe { std::env::set_var("DEEPSEEK_API_KEY", value) },
            None => unsafe { std::env::remove_var("DEEPSEEK_API_KEY") },
        }
    }
}
