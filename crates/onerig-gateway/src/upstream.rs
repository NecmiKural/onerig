//! The headers a request sends upstream, plus the member's key (design
//! section 4.3).

use crate::config::KeyHeader;

/// Headers the gateway passes on, compared lowercased.
const PASSED: [&str; 6] = [
    "content-type",
    "accept",
    "user-agent",
    "anthropic-version",
    "anthropic-beta",
    "openai-beta",
];

/// The inbound headers that pass (content-type, accept, user-agent,
/// anthropic-version, anthropic-beta, openai-beta; names compared lowercased,
/// values unchanged, order kept), then the member's key.
pub fn upstream_headers(
    inbound: &[(String, String)],
    key_header: KeyHeader,
    key: Option<&str>,
) -> Vec<(String, String)> {
    let mut outbound = Vec::new();
    for (name, value) in inbound {
        if PASSED.contains(&name.to_ascii_lowercase().as_str()) {
            outbound.push((name.clone(), value.clone()));
        }
    }
    if let Some(key) = key {
        match key_header {
            KeyHeader::XApiKey => outbound.push(("x-api-key".to_string(), key.to_string())),
            KeyHeader::Bearer => {
                outbound.push(("authorization".to_string(), format!("Bearer {key}")));
            }
        }
    }
    outbound
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn names(headers: &[(String, String)]) -> Vec<&str> {
        headers.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn the_inbound_credentials_host_cookie_and_origin_never_pass() {
        let inbound = pairs(&[
            ("authorization", "Bearer inbound"),
            ("x-api-key", "inbound"),
            ("host", "127.0.0.1:4610"),
            ("cookie", "a=b"),
            ("origin", "https://example.com"),
            ("content-type", "application/json"),
        ]);

        let outbound = upstream_headers(&inbound, KeyHeader::XApiKey, Some("member"));

        assert_eq!(names(&outbound), ["content-type", "x-api-key"]);
        assert_eq!(outbound[1].1, "member");
    }

    #[test]
    fn each_kept_header_passes_once_in_order() {
        let inbound = pairs(&[
            ("content-type", "application/json"),
            ("accept", "text/event-stream"),
            ("user-agent", "claude-cli/2.1"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "beta-1"),
            ("openai-beta", "beta-2"),
        ]);

        let outbound = upstream_headers(&inbound, KeyHeader::XApiKey, None);

        assert_eq!(outbound, inbound);
    }

    #[test]
    fn a_header_name_is_compared_lowercased_and_its_value_is_unchanged() {
        let inbound = pairs(&[("Content-Type", "application/json")]);

        let outbound = upstream_headers(&inbound, KeyHeader::XApiKey, None);

        assert_eq!(outbound, inbound);
    }

    #[test]
    fn the_x_api_key_form_is_added_last() {
        let inbound = pairs(&[("accept", "*/*")]);

        let outbound = upstream_headers(&inbound, KeyHeader::XApiKey, Some("member"));

        assert_eq!(
            outbound,
            pairs(&[("accept", "*/*"), ("x-api-key", "member")])
        );
    }

    #[test]
    fn the_bearer_form_is_added_last() {
        let inbound = pairs(&[("accept", "*/*")]);

        let outbound = upstream_headers(&inbound, KeyHeader::Bearer, Some("member"));

        assert_eq!(
            outbound,
            pairs(&[("accept", "*/*"), ("authorization", "Bearer member")])
        );
    }

    #[test]
    fn no_key_adds_nothing() {
        let inbound = pairs(&[("accept", "*/*")]);

        let outbound = upstream_headers(&inbound, KeyHeader::Bearer, None);

        assert_eq!(outbound, inbound);
    }
}
