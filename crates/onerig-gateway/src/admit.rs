//! The checks before the body (design sections 4.3 and 5, in order).

use subtle::ConstantTimeEq;

use crate::reply::{Refusal, refusal};

/// The largest body the gateway accepts, in bytes.
pub const MAX_BODY: usize = 32 * 1024 * 1024;

/// `headers`: names lowercased. `listen`: the address the server is bound to
/// (`127.0.0.1:4610`, `[::1]:4610`). Ok: the body's length.
pub fn admit(
    headers: &[(String, String)],
    listen: &str,
    token: &str,
    max_body: usize,
) -> Result<usize, Refusal> {
    if !host_matches(listen, find(headers, "host")) {
        return Err(refusal(403, "onerig-gateway: wrong Host"));
    }
    if find(headers, "origin").is_some() {
        return Err(refusal(
            403,
            "onerig-gateway: requests from web pages are refused",
        ));
    }
    if !token_matches(headers, token) {
        return Err(refusal(
            401,
            "onerig-gateway: missing or wrong token (the token is in <data home>/onerig/gateway/token)",
        ));
    }
    if find(headers, "transfer-encoding").is_some() {
        return Err(refusal(
            411,
            "onerig-gateway: a body needs a Content-Length, not a Transfer-Encoding",
        ));
    }
    let Some(value) = find(headers, "content-length") else {
        return Err(refusal(
            411,
            "onerig-gateway: a body needs a Content-Length",
        ));
    };
    let Ok(length) = value.parse::<usize>() else {
        return Err(refusal(
            400,
            "onerig-gateway: the Content-Length is not a number",
        ));
    };
    if length > max_body {
        return Err(refusal(
            413,
            format!("onerig-gateway: the body is larger than {max_body} bytes"),
        ));
    }
    Ok(length)
}

fn find<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn host_matches(listen: &str, host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    if host == listen {
        return true;
    }
    match listen.strip_prefix("127.0.0.1:") {
        Some(port) => host == format!("localhost:{port}"),
        None => false,
    }
}

fn token_matches(headers: &[(String, String)], token: &str) -> bool {
    let mut matched = false;
    if let Some(authorization) = find(headers, "authorization")
        && let Some(given) = authorization.strip_prefix("Bearer ")
    {
        matched |= bool::from(given.as_bytes().ct_eq(token.as_bytes()));
    }
    if let Some(given) = find(headers, "x-api-key") {
        matched |= bool::from(given.as_bytes().ct_eq(token.as_bytes()));
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTEN: &str = "127.0.0.1:4610";
    const TOKEN: &str = "secret";

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn good() -> Vec<(String, String)> {
        pairs(&[
            ("host", LISTEN),
            ("authorization", "Bearer secret"),
            ("content-length", "12"),
        ])
    }

    fn status(headers: &[(String, String)]) -> u16 {
        admit(headers, LISTEN, TOKEN, MAX_BODY).unwrap_err().status
    }

    fn message(headers: &[(String, String)]) -> String {
        admit(headers, LISTEN, TOKEN, MAX_BODY).unwrap_err().message
    }

    #[test]
    fn a_good_request_returns_its_length() {
        assert_eq!(admit(&good(), LISTEN, TOKEN, MAX_BODY), Ok(12));
    }

    #[test]
    fn the_upper_bound_is_allowed() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("x-api-key", TOKEN),
            ("content-length", "10"),
        ]);

        assert_eq!(admit(&headers, LISTEN, TOKEN, 10), Ok(10));
    }

    #[test]
    fn a_missing_host_is_a_403() {
        let headers = pairs(&[("authorization", "Bearer secret"), ("content-length", "12")]);

        assert_eq!(message(&headers), "onerig-gateway: wrong Host");
        assert_eq!(status(&headers), 403);
    }

    #[test]
    fn another_host_is_a_403() {
        let headers = pairs(&[
            ("host", "evil.example:4610"),
            ("authorization", "Bearer secret"),
            ("content-length", "12"),
        ]);

        assert_eq!(message(&headers), "onerig-gateway: wrong Host");
    }

    #[test]
    fn localhost_is_accepted_for_a_loopback_v4_listen() {
        let headers = pairs(&[
            ("host", "localhost:4610"),
            ("authorization", "Bearer secret"),
            ("content-length", "12"),
        ]);

        assert_eq!(admit(&headers, LISTEN, TOKEN, MAX_BODY), Ok(12));
    }

    #[test]
    fn localhost_is_refused_for_a_loopback_v6_listen() {
        let headers = pairs(&[
            ("host", "localhost:4610"),
            ("authorization", "Bearer secret"),
            ("content-length", "12"),
        ]);

        assert_eq!(
            admit(&headers, "[::1]:4610", TOKEN, MAX_BODY)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn the_v6_listen_is_accepted_verbatim() {
        let headers = pairs(&[
            ("host", "[::1]:4610"),
            ("authorization", "Bearer secret"),
            ("content-length", "12"),
        ]);

        assert_eq!(admit(&headers, "[::1]:4610", TOKEN, MAX_BODY), Ok(12));
    }

    #[test]
    fn any_origin_is_refused() {
        let mut headers = good();
        headers.push(("origin".into(), "https://example.com".into()));

        assert_eq!(status(&headers), 403);
        assert_eq!(
            message(&headers),
            "onerig-gateway: requests from web pages are refused"
        );
    }

    #[test]
    fn the_host_is_checked_before_the_token() {
        let headers = pairs(&[("host", "evil.example:4610"), ("content-length", "12")]);

        assert_eq!(status(&headers), 403);
        assert_eq!(message(&headers), "onerig-gateway: wrong Host");
    }

    #[test]
    fn the_token_is_checked_before_the_length() {
        let headers = pairs(&[("host", LISTEN)]);

        assert_eq!(status(&headers), 401);
        assert_eq!(
            message(&headers),
            "onerig-gateway: missing or wrong token (the token is in <data home>/onerig/gateway/token)"
        );
    }

    #[test]
    fn the_x_api_key_form_is_accepted() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("x-api-key", TOKEN),
            ("content-length", "5"),
        ]);

        assert_eq!(admit(&headers, LISTEN, TOKEN, MAX_BODY), Ok(5));
    }

    #[test]
    fn a_prefix_of_the_token_is_refused() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("authorization", "Bearer secre"),
            ("content-length", "12"),
        ]);

        assert_eq!(status(&headers), 401);
    }

    #[test]
    fn a_non_bearer_authorization_is_refused() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("authorization", "Basic secret"),
            ("content-length", "12"),
        ]);

        assert_eq!(status(&headers), 401);
    }

    #[test]
    fn a_transfer_encoding_is_a_411() {
        let mut headers = good();
        headers.push(("transfer-encoding".into(), "chunked".into()));

        assert_eq!(status(&headers), 411);
    }

    #[test]
    fn no_length_is_a_411() {
        let headers = pairs(&[("host", LISTEN), ("authorization", "Bearer secret")]);

        assert_eq!(status(&headers), 411);
    }

    #[test]
    fn a_length_that_is_not_a_number_is_a_400() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("authorization", "Bearer secret"),
            ("content-length", "twelve"),
        ]);

        assert_eq!(status(&headers), 400);
    }

    #[test]
    fn a_length_above_the_maximum_is_a_413() {
        let headers = pairs(&[
            ("host", LISTEN),
            ("authorization", "Bearer secret"),
            ("content-length", "11"),
        ]);

        assert_eq!(admit(&headers, LISTEN, TOKEN, 10).unwrap_err().status, 413);
    }
}
