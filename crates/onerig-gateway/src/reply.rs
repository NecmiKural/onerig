//! The refusals and the error bodies the gateway answers with (design
//! section 4.5).

use serde_json::json;

use crate::route::Shape;

/// One answer that stops a request before it goes upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub message: String,
}

/// A refusal with `status` and `message`.
pub(crate) fn refusal(status: u16, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        message: message.into(),
    }
}

/// The error body of `status` in `shape`.
pub fn error_body(shape: Shape, status: u16, message: &str) -> String {
    let kind = error_type(shape, status);
    let body = match shape {
        Shape::Anthropic => json!({
            "type": "error",
            "error": { "type": kind, "message": message },
        }),
        Shape::OpenAi => json!({
            "error": { "message": message, "type": kind, "code": openai_code(status) },
        }),
    };
    body.to_string()
}

/// The statuses whose error type is the same in both shapes.
const TYPES: [(u16, &str); 7] = [
    (400, "invalid_request_error"),
    (411, "invalid_request_error"),
    (401, "authentication_error"),
    (403, "permission_error"),
    (404, "not_found_error"),
    (413, "request_too_large"),
    (429, "rate_limit_error"),
];

fn error_type(shape: Shape, status: u16) -> &'static str {
    if let Some((_, kind)) = TYPES.iter().find(|(code, _)| *code == status) {
        return kind;
    }
    match shape {
        Shape::Anthropic if status == 503 => "overloaded_error",
        Shape::Anthropic => "api_error",
        Shape::OpenAi => "server_error",
    }
}

/// The `code` of an OpenAI error body: a 429 is `rate_limit_exceeded`, every
/// other status has none (design 4.5).
fn openai_code(status: u16) -> serde_json::Value {
    match status {
        429 => json!("rate_limit_exceeded"),
        _ => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(shape: Shape, status: u16, message: &str) -> serde_json::Value {
        serde_json::from_str(&error_body(shape, status, message)).unwrap()
    }

    #[test]
    fn the_anthropic_body_has_the_error_wrapper() {
        let body = body(Shape::Anthropic, 429, "too many");

        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["message"], "too many");
    }

    #[test]
    fn the_openai_body_has_a_null_code() {
        let body = body(Shape::OpenAi, 401, "bad token");

        assert_eq!(body["error"]["type"], "authentication_error");
        assert_eq!(body["error"]["message"], "bad token");
        assert_eq!(body["error"]["code"], serde_json::Value::Null);
    }

    #[test]
    fn an_openai_429_says_rate_limit_exceeded() {
        let body = body(Shape::OpenAi, 429, "slow down");

        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["code"], "rate_limit_exceeded");
    }

    #[test]
    fn a_quoted_multiline_message_round_trips() {
        let message = "say \"hi\"\nthen leave";

        assert_eq!(
            body(Shape::Anthropic, 400, message)["error"]["message"],
            message
        );
        assert_eq!(
            body(Shape::OpenAi, 400, message)["error"]["message"],
            message
        );
    }

    #[test]
    fn each_status_maps_to_its_type() {
        let cases = [
            (400, "invalid_request_error"),
            (411, "invalid_request_error"),
            (401, "authentication_error"),
            (403, "permission_error"),
            (404, "not_found_error"),
            (413, "request_too_large"),
            (429, "rate_limit_error"),
            (418, "api_error"),
        ];
        for (status, expected) in cases {
            assert_eq!(
                body(Shape::Anthropic, status, "m")["error"]["type"],
                expected,
                "Anthropic {status}"
            );
        }
    }

    #[test]
    fn a_503_is_overloaded_for_anthropic_and_server_error_for_openai() {
        assert_eq!(
            body(Shape::Anthropic, 503, "m")["error"]["type"],
            "overloaded_error"
        );
        assert_eq!(
            body(Shape::OpenAi, 503, "m")["error"]["type"],
            "server_error"
        );
    }

    #[test]
    fn any_other_openai_status_is_a_server_error() {
        assert_eq!(
            body(Shape::OpenAi, 500, "m")["error"]["type"],
            "server_error"
        );
        assert_eq!(
            body(Shape::OpenAi, 418, "m")["error"]["type"],
            "server_error"
        );
    }
}
