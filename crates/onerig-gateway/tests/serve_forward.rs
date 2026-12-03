//! Forwarding, headers, answers, streams, keep-alive and redirects.

mod common;

use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use onerig_gateway::config::{Api, KeyHeader};

use common::{
    Fake, Gateway, Reply, client, config, group, header, keys_for, post_text, raw_post,
    read_response, upstream_named,
};

#[test]
fn the_body_is_forwarded_with_only_the_model_changed_and_the_query_kept() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);
    let body = r#"{"tools":[{"input_schema":{"z":1,"a":2}}],"model":"g","stream":true}"#;

    let (status, _, _) = post_text(
        &gateway,
        "/v1/messages?beta=true",
        Some(&gateway.token),
        body,
    );

    assert_eq!(status, 200);
    let records = fake.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].method, "POST");
    assert_eq!(records[0].url, "/v1/messages?beta=true");
    assert_eq!(
        String::from_utf8(records[0].body.clone()).unwrap(),
        r#"{"tools":[{"input_schema":{"z":1,"a":2}}],"model":"m-out","stream":true}"#
    );
}

#[test]
fn a_chat_upstream_receives_the_path_after_v1() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named("c", Api::Chat, &fake, KeyHeader::Bearer)],
        vec![group("g", Api::Chat, &[("c", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("c", "key-c")]), 32);

    let (status, _, _) = post_text(
        &gateway,
        "/v1/chat/completions",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    assert_eq!(fake.records()[0].url, "/v1/chat/completions");
}

#[test]
fn only_the_listed_headers_pass_with_an_x_api_key_member() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let response = client()
        .post(&gateway.url("/v1/messages"))
        .header("x-api-key", gateway.token.clone())
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("user-agent", "test-agent")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "beta-1")
        .header("openai-beta", "beta-2")
        .header("cookie", "a=b")
        .header("x-secret", "nope")
        .send(r#"{"model":"g"}"#)
        .unwrap();

    assert_eq!(response.status().as_u16(), 200);
    let record = &fake.records()[0];
    assert_eq!(record.header("content-type"), Some("application/json"));
    assert_eq!(record.header("accept"), Some("application/json"));
    assert_eq!(record.header("user-agent"), Some("test-agent"));
    assert_eq!(record.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(record.header("anthropic-beta"), Some("beta-1"));
    assert_eq!(record.header("openai-beta"), Some("beta-2"));
    assert_eq!(record.header("cookie"), None);
    assert_eq!(record.header("x-secret"), None);
    assert_eq!(record.header("authorization"), None);
    assert_eq!(record.header("x-api-key"), Some("key-a"));
}

#[test]
fn a_bearer_member_key_replaces_the_inbound_authorization() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named("a", Api::Messages, &fake, KeyHeader::Bearer)],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let (status, _, _) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    let record = &fake.records()[0];
    assert_eq!(record.header("authorization"), Some("Bearer key-a"));
    assert_eq!(record.header("x-api-key"), None);
}

#[test]
fn a_plain_answer_keeps_its_status_content_type_and_request_id() {
    let fake = Fake::start(|_| {
        Reply::with_headers(
            400,
            vec![
                ("content-type", "application/json"),
                ("request-id", "req-1"),
                ("x-secret", "nope"),
            ],
            br#"{"bad":true}"#.to_vec(),
        )
    });
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let (status, headers, body) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 400);
    assert_eq!(header(&headers, "content-type"), Some("application/json"));
    assert_eq!(header(&headers, "request-id"), Some("req-1"));
    assert_eq!(header(&headers, "x-secret"), None);
    assert_eq!(body, br#"{"bad":true}"#);
}

#[test]
fn an_event_stream_comes_back_byte_identical_and_chunked() {
    let pieces = vec![
        b"event: one\n\n".to_vec(),
        b"event: two\n\n".to_vec(),
        b"event: message_stop\n\ndata: {}\n\n".to_vec(),
    ];
    let expected = pieces.concat();
    let fake = Fake::start(move |_| Reply::stream(pieces.clone()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let (status, headers, body) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    assert_eq!(header(&headers, "content-type"), Some("text/event-stream"));
    assert_eq!(header(&headers, "transfer-encoding"), Some("chunked"));
    assert_eq!(body, expected);
}

#[test]
fn a_second_request_on_the_same_connection_is_answered() {
    let fake = Fake::start(|_| Reply::stream(vec![b"event: message_stop\ndata: {}\n\n".to_vec()]));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);
    let request = raw_post(
        gateway.listen(),
        "/v1/messages",
        &gateway.token,
        br#"{"model":"g"}"#,
    );

    let mut stream = TcpStream::connect(gateway.listen()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    stream.write_all(&request).unwrap();
    let first = read_response(&mut reader);
    assert_eq!(first.status, 200);
    assert_eq!(first.body, b"event: message_stop\ndata: {}\n\n");

    stream.write_all(&request).unwrap();
    let second = read_response(&mut reader);
    assert_eq!(second.status, 200);
    assert_eq!(second.body, b"event: message_stop\ndata: {}\n\n");
}

#[test]
fn a_redirect_is_not_followed() {
    let second = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let location = second.url("/v1/messages");
    let first = Fake::start(move |_| Reply::with_headers(302, vec![("location", &location)], b""));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &first,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-out")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let (status, _, _) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 302);
    assert_eq!(first.records().len(), 1);
    assert!(second.records().is_empty());
}
