//! The answer for a whole group that is out, in both error shapes (design
//! section 4.5).

mod common;

use serde_json::Value;

use onerig_gateway::config::{Api, KeyHeader};

use common::{
    Fake, Gateway, Reply, config as gateway_config, group, header, keys_for, post_text,
    upstream_named,
};

fn key_header(api: Api) -> KeyHeader {
    match api {
        Api::Messages => KeyHeader::XApiKey,
        Api::Responses | Api::Chat => KeyHeader::Bearer,
    }
}

fn path(api: Api) -> &'static str {
    match api {
        Api::Messages => "/v1/messages",
        Api::Responses => "/v1/responses",
        Api::Chat => "/v1/chat/completions",
    }
}

fn one(api: Api, reply: Reply) -> (Fake, Gateway) {
    let fake = Fake::start(move |_| reply.clone());
    let gateway = Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![upstream_named("a", api, &fake, key_header(api))],
            vec![group("g", api, &[("a", "m-a")])],
        ),
        keys_for(&[("a", "key-a")]),
        32,
    );
    (fake, gateway)
}

fn send(gateway: &Gateway, api: Api) -> (u16, Vec<(String, String)>, Vec<u8>) {
    post_text(gateway, path(api), Some(&gateway.token), r#"{"model":"g"}"#)
}

fn json(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap()
}

#[test]
fn a_cooling_group_that_renews_within_a_minute_carries_a_retry_after() {
    let (fake, gateway) = one(
        Api::Messages,
        Reply::with_headers(429, vec![("retry-after", "30")], b""),
    );

    let (status, headers, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 429);
    assert_eq!(header(&headers, "retry-after"), Some("30"));
    assert_eq!(header(&headers, "x-should-retry"), None);
    let body = json(&body);
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "rate_limit_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("has no member with quota; the first renews at"),
        "{message}"
    );

    // Touching no upstream again, the second request gets the same answer.
    let (status, headers, _) = send(&gateway, Api::Messages);
    assert_eq!(status, 429);
    let seconds: u64 = header(&headers, "retry-after").unwrap().parse().unwrap();
    assert!((29..=30).contains(&seconds), "{seconds}");
    assert_eq!(fake.records().len(), 1);
}

#[test]
fn a_cooling_group_that_renews_later_says_not_to_retry() {
    let (_fake, gateway) = one(
        Api::Messages,
        Reply::with_headers(429, vec![("retry-after", "3600")], b""),
    );

    let (status, headers, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 429);
    assert_eq!(header(&headers, "x-should-retry"), Some("false"));
    assert_eq!(header(&headers, "retry-after"), None);
    let body = json(&body);
    assert_eq!(body["error"]["type"], "rate_limit_error");
}

#[test]
fn every_member_refused_is_a_401_that_says_not_to_retry() {
    let a = Fake::start(|_| Reply::plain(401, b"bad key".to_vec()));
    let b = Fake::start(|_| Reply::plain(401, b"bad key".to_vec()));
    let gateway = Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        32,
    );

    let (status, headers, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 401);
    assert_eq!(header(&headers, "x-should-retry"), Some("false"));
    let body = json(&body);
    assert_eq!(body["error"]["type"], "authentication_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("every member of group g was refused"),
        "{message}"
    );
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
}

#[test]
fn the_openai_429_has_the_rate_limit_type_and_code() {
    let (_fake, gateway) = one(
        Api::Chat,
        Reply::with_headers(429, vec![("retry-after", "30")], b""),
    );

    let (status, headers, body) = send(&gateway, Api::Chat);

    assert_eq!(status, 429);
    assert_eq!(header(&headers, "retry-after"), Some("30"));
    let body = json(&body);
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert_eq!(body["error"]["code"], "rate_limit_exceeded");
}
