//! The endpoints the gateway serves and the group each request names
//! (design section 4.1).

use crate::config::{Api, GatewayConfig, Group};
use crate::reply::Refusal;

/// One of the four request targets the gateway answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Messages,
    CountTokens,
    Responses,
    Chat,
}

/// The error shape an endpoint answers in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Anthropic,
    OpenAi,
}

impl Endpoint {
    pub fn api(self) -> Api {
        match self {
            Self::Messages | Self::CountTokens => Api::Messages,
            Self::Responses => Api::Responses,
            Self::Chat => Api::Chat,
        }
    }

    pub fn shape(self) -> Shape {
        match self {
            Self::Messages | Self::CountTokens => Shape::Anthropic,
            Self::Responses | Self::Chat => Shape::OpenAi,
        }
    }
}

/// `POST` only. `url` is the request target with its query
/// (`/v1/messages?beta=true`).
pub fn route(method: &str, url: &str) -> Option<Endpoint> {
    if method != "POST" {
        return None;
    }
    let path = url.split('?').next().unwrap_or("");
    match path {
        "/v1/messages" => Some(Endpoint::Messages),
        "/v1/messages/count_tokens" => Some(Endpoint::CountTokens),
        "/v1/responses" => Some(Endpoint::Responses),
        "/v1/chat/completions" => Some(Endpoint::Chat),
        other if other.starts_with("/v1/responses/") => Some(Endpoint::Responses),
        _ => None,
    }
}

/// The group `name` names for `endpoint`, or the refusal that says why not.
pub fn find_group<'a>(
    config: &'a GatewayConfig,
    endpoint: Endpoint,
    name: &str,
) -> Result<&'a Group, Refusal> {
    let api = endpoint.api();
    let message = || {
        format!(
            "onerig-gateway: no group \"{name}\" for this endpoint; it serves: {}",
            served(config, api)
        )
    };
    match config.groups.get(name) {
        Some(group) if group.api == api => Ok(group),
        Some(_) => Err(Refusal {
            status: 400,
            message: message(),
        }),
        None => Err(Refusal {
            status: 404,
            message: message(),
        }),
    }
}

fn served(config: &GatewayConfig, api: Api) -> String {
    let names: Vec<&str> = config
        .groups
        .values()
        .filter(|group| group.api == api)
        .map(|group| group.name.as_str())
        .collect();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[upstreams.m]
api = "messages"
url = "https://api.anthropic.com"

[upstreams.r]
api = "responses"
url = "https://api.openai.com/v1"

[upstreams.c]
api = "chat"
url = "https://api.deepseek.com/v1"

[groups.zeta]
api = "messages"
members = [{ upstream = "m", model = "m" }]

[groups.alpha]
api = "messages"
members = [{ upstream = "m", model = "m" }]

[groups.resp]
api = "responses"
members = [{ upstream = "r", model = "m" }]

[groups.chat]
api = "chat"
members = [{ upstream = "c", model = "m" }]
"#;

    #[test]
    fn each_endpoint_is_reached_by_its_path() {
        assert_eq!(route("POST", "/v1/messages"), Some(Endpoint::Messages));
        assert_eq!(
            route("POST", "/v1/messages/count_tokens"),
            Some(Endpoint::CountTokens)
        );
        assert_eq!(route("POST", "/v1/responses"), Some(Endpoint::Responses));
        assert_eq!(
            route("POST", "/v1/responses/compact"),
            Some(Endpoint::Responses)
        );
        assert_eq!(route("POST", "/v1/chat/completions"), Some(Endpoint::Chat));
    }

    #[test]
    fn the_query_string_does_not_change_the_endpoint() {
        assert_eq!(
            route("POST", "/v1/messages?beta=true"),
            Some(Endpoint::Messages)
        );
    }

    #[test]
    fn only_post_is_served() {
        assert_eq!(route("GET", "/v1/messages"), None);
        assert_eq!(route("post", "/v1/messages"), None);
    }

    #[test]
    fn a_similar_name_is_not_responses() {
        assert_eq!(route("POST", "/v1/responsesx"), None);
    }

    #[test]
    fn any_other_path_is_not_served() {
        assert_eq!(route("POST", "/v1/models"), None);
        assert_eq!(route("POST", "/"), None);
    }

    #[test]
    fn each_endpoint_names_its_api_and_error_shape() {
        assert_eq!(Endpoint::Messages.api(), Api::Messages);
        assert_eq!(Endpoint::CountTokens.api(), Api::Messages);
        assert_eq!(Endpoint::Responses.api(), Api::Responses);
        assert_eq!(Endpoint::Chat.api(), Api::Chat);

        assert_eq!(Endpoint::Messages.shape(), Shape::Anthropic);
        assert_eq!(Endpoint::CountTokens.shape(), Shape::Anthropic);
        assert_eq!(Endpoint::Responses.shape(), Shape::OpenAi);
        assert_eq!(Endpoint::Chat.shape(), Shape::OpenAi);
    }

    #[test]
    fn a_known_group_is_found() {
        let config = crate::config::parse(CONFIG).unwrap();

        let group = find_group(&config, Endpoint::Responses, "resp").unwrap();

        assert_eq!(group.name, "resp");
        assert_eq!(group.api, Api::Responses);
    }

    #[test]
    fn an_unknown_group_is_a_404_listing_the_groups_of_that_api_in_order() {
        let config = crate::config::parse(CONFIG).unwrap();

        let refusal = find_group(&config, Endpoint::Messages, "nope").unwrap_err();

        assert_eq!(refusal.status, 404);
        assert_eq!(
            refusal.message,
            "onerig-gateway: no group \"nope\" for this endpoint; it serves: alpha, zeta"
        );
    }

    #[test]
    fn a_group_of_another_api_is_a_400_with_the_same_list() {
        let config = crate::config::parse(CONFIG).unwrap();

        let refusal = find_group(&config, Endpoint::Messages, "resp").unwrap_err();

        assert_eq!(refusal.status, 400);
        assert_eq!(
            refusal.message,
            "onerig-gateway: no group \"resp\" for this endpoint; it serves: alpha, zeta"
        );
    }

    #[test]
    fn an_api_with_no_groups_says_none() {
        let config = crate::config::parse(
            r#"
[upstreams.r]
api = "responses"
url = "https://api.openai.com/v1"

[groups.resp]
api = "responses"
members = [{ upstream = "r", model = "m" }]
"#,
        )
        .unwrap();

        let refusal = find_group(&config, Endpoint::Messages, "nope").unwrap_err();

        assert_eq!(
            refusal.message,
            "onerig-gateway: no group \"nope\" for this endpoint; it serves: none"
        );
    }
}
