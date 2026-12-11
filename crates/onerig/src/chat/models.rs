//! Live model lists for the `/model` picker: each harness CLI's own listing,
//! OpenAI's Codex catalog and DeepSeek's `/models` reply.

use onerig_core::adapter::{agy, codex, opencode};
use onerig_core::catalog::{ProviderId, default_models};
use serde_json::Value;

/// The models a provider offers: its fetched list when that is not empty, else
/// the catalog's defaults. Agy and OpenCode list their models from the CLI,
/// OpenAI from Codex's catalog and DeepSeek from its API.
pub(crate) fn listed_models(
    provider: ProviderId,
    agy_models: &[(String, String)],
    opencode_models: &[(String, String)],
    codex_models: &[(String, String)],
    deepseek_models: &[(String, String)],
) -> Vec<(String, String)> {
    let fetched = match provider {
        ProviderId::AgyDirect | ProviderId::AgyHandover => agy_models,
        ProviderId::OpenCode => opencode_models,
        ProviderId::CodexOpenai => codex_models,
        ProviderId::CodexDeepseek => deepseek_models,
        ProviderId::Claude => &[],
    };
    if !fetched.is_empty() {
        return fetched.to_vec();
    }
    default_models(provider)
        .iter()
        .map(|model| ((*model).to_string(), (*model).to_string()))
        .collect()
}

fn fetch_cli_models(
    bin: &str,
    args: &[&str],
    extra_env: Option<(&str, &str)>,
    parse: fn(&[String]) -> Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut cmd = std::process::Command::new(bin);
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
    let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    parse(&lines)
}

/// Fetches live models from `agy models` (never starts a model turn).
pub fn fetch_agy_models(bin: &str) -> Vec<(String, String)> {
    fetch_cli_models(
        bin,
        &["models"],
        Some(("AGY_CLI_DISABLE_AUTO_UPDATE", "true")),
        agy::parse_models,
    )
}

/// Fetches live models from `opencode models` (never starts a model turn).
pub fn fetch_opencode_models(bin: &str) -> Vec<(String, String)> {
    fetch_cli_models(bin, &["models"], None, opencode::parse_models)
}

/// Fetches the models the signed-in account can pick from `codex debug
/// models`; it never starts a model turn.
#[allow(dead_code)] // `listed_models` receives this list as data
pub fn fetch_codex_models(bin: &str) -> Vec<(String, String)> {
    fetch_cli_models(bin, &["debug", "models"], None, codex::parse_models)
}

/// Parses DeepSeek's OpenAI-style `GET /models` reply into `(id, name)` pairs,
/// in reply order. Anything that is not such a reply is empty.
#[allow(dead_code)] // reached through `fetch_deepseek_models`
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
#[allow(dead_code)] // `listed_models` receives this list as data
pub fn fetch_deepseek_models(_bin: &str) -> Vec<(String, String)> {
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

    fn defaults(provider: ProviderId) -> Vec<(String, String)> {
        default_models(provider)
            .iter()
            .map(|model| ((*model).to_string(), (*model).to_string()))
            .collect()
    }

    #[test]
    fn listed_models_prefers_the_fetched_lists_for_each_provider() {
        let agy = vec![(
            "gemini-4-carbon-high".to_string(),
            "gemini-4-carbon-high".to_string(),
        )];
        let opencode = vec![("kimi".to_string(), "opencode-go/kimi-k3.1-pro".to_string())];
        let codex = vec![("gpt-6.2-sol".to_string(), "GPT-6.2 Sol".to_string())];
        let deepseek = vec![(
            "deepseek-flash".to_string(),
            "DeepSeek-V4.1-Flash".to_string(),
        )];

        assert_eq!(
            listed_models(ProviderId::AgyDirect, &agy, &opencode, &codex, &deepseek),
            agy
        );
        assert_eq!(
            listed_models(ProviderId::AgyHandover, &agy, &opencode, &codex, &deepseek),
            agy
        );
        assert_eq!(
            listed_models(ProviderId::OpenCode, &agy, &opencode, &codex, &deepseek),
            opencode
        );
        assert_eq!(
            listed_models(ProviderId::CodexOpenai, &agy, &opencode, &codex, &deepseek),
            codex
        );
        assert_eq!(
            listed_models(
                ProviderId::CodexDeepseek,
                &agy,
                &opencode,
                &codex,
                &deepseek
            ),
            deepseek
        );
        assert_eq!(
            listed_models(ProviderId::OpenCode, &[], &[], &[], &[]),
            defaults(ProviderId::OpenCode)
        );
        assert_eq!(
            listed_models(ProviderId::CodexOpenai, &[], &[], &[], &[]),
            defaults(ProviderId::CodexOpenai)
        );
        assert_eq!(
            listed_models(ProviderId::CodexDeepseek, &[], &[], &[], &[]),
            defaults(ProviderId::CodexDeepseek)
        );
        assert_eq!(
            listed_models(ProviderId::Claude, &agy, &opencode, &codex, &deepseek),
            defaults(ProviderId::Claude)
        );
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

    #[test]
    fn fetch_deepseek_models_is_empty_without_a_key() {
        let before = std::env::var_os("DEEPSEEK_API_KEY");
        // SAFETY: this test is the only reader of the variable, and it puts the
        // value back before it ends; no request is made without a key.
        unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };
        assert_eq!(fetch_deepseek_models("deepseek"), Vec::new());
        unsafe { std::env::set_var("DEEPSEEK_API_KEY", "   ") };
        assert_eq!(fetch_deepseek_models("deepseek"), Vec::new());
        match before {
            Some(value) => unsafe { std::env::set_var("DEEPSEEK_API_KEY", value) },
            None => unsafe { std::env::remove_var("DEEPSEEK_API_KEY") },
        }
    }
}
