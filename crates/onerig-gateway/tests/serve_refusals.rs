//! The refusals and the start up of the gateway.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use onerig_gateway::config::{Api, KeyHeader};
use onerig_gateway::serve::{self, Limits};

use common::{
    Fake, Gateway, Reply, client, config, empty_keys, group, header, keys_for, post_text,
    raw_exchange, upstream_named,
};

#[test]
fn a_request_without_a_token_is_401_and_never_reaches_the_upstream() {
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

    let (status, headers, _) = post_text(&gateway, "/v1/messages", None, r#"{"model":"g"}"#);

    assert_eq!(status, 401);
    assert_eq!(header(&headers, "x-should-retry"), Some("false"));
    assert!(fake.records().is_empty());
}

#[test]
fn a_wrong_host_is_403() {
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
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {}\r\nContent-Length: 2\r\n\r\n{{}}",
        gateway.token
    );

    let response = raw_exchange(gateway.listen(), request.as_bytes());

    assert_eq!(response.status, 403);
    assert!(fake.records().is_empty());
}

#[test]
fn an_origin_is_403() {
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
        .header("authorization", format!("Bearer {}", gateway.token))
        .header("content-type", "application/json")
        .header("origin", "https://example.com")
        .send(r#"{"model":"g"}"#)
        .unwrap();

    assert_eq!(response.status().as_u16(), 403);
    assert!(fake.records().is_empty());
}

#[test]
fn a_request_without_a_length_is_411() {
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
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        gateway.listen(),
        gateway.token
    );

    let response = raw_exchange(gateway.listen(), request.as_bytes());

    assert_eq!(response.status, 411);
    assert!(fake.records().is_empty());
}

#[test]
fn a_too_large_length_is_413_before_the_body_is_sent() {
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
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: 34603008\r\n\r\n",
        gateway.listen(),
        gateway.token
    );

    let response = raw_exchange(gateway.listen(), request.as_bytes());

    assert_eq!(response.status, 413);
    assert!(fake.records().is_empty());
}

#[test]
fn an_unknown_path_is_404() {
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

    let (status, _, body) = post_text(
        &gateway,
        "/v1/models",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 404);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"]["message"], "onerig-gateway: no such endpoint");
    assert!(fake.records().is_empty());
}

#[test]
fn an_unknown_group_is_404_naming_the_served_groups() {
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

    let (status, _, body) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"nope"}"#,
    );

    assert_eq!(status, 404);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["error"]["message"],
        "onerig-gateway: no group \"nope\" for this endpoint; it serves: g"
    );
    assert!(fake.records().is_empty());
}

#[test]
fn a_group_of_another_api_is_400() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![
            group("g", Api::Messages, &[("a", "m-out")]),
            group("other", Api::Messages, &[("a", "m-out")]),
        ],
    );
    let mut config = config;
    config.groups.get_mut("other").unwrap().api = Api::Chat;
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 32);

    let (status, _, body) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"other"}"#,
    );

    assert_eq!(status, 400);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("it serves: g"),
        "{body}"
    );
    assert!(fake.records().is_empty());
}

#[test]
fn a_body_with_the_model_twice_is_400() {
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

    let (status, _, body) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g","model":"g"}"#,
    );

    assert_eq!(status, 400);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"]["message"], "the body has model twice");
    assert!(fake.records().is_empty());
}

#[test]
fn a_second_request_at_once_is_503() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let first_request = Arc::new(AtomicBool::new(true));
    let holding = Arc::clone(&first_request);
    let fake = Fake::start(move |_| {
        if holding.swap(false, Ordering::SeqCst) {
            let _ = started_tx.send(());
            release_rx.lock().unwrap().recv().unwrap();
        }
        Reply::plain(200, b"ok".to_vec())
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
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a")]), 1);
    let url = gateway.url("/v1/messages");
    let token = gateway.token.clone();
    let first = std::thread::spawn(move || {
        let mut response = client()
            .post(&url)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .send(r#"{"model":"g"}"#)
            .unwrap();
        let status = response.status().as_u16();
        let _ = response.body_mut().read_to_vec().unwrap();
        status
    });
    started_rx.recv_timeout(Duration::from_secs(10)).unwrap();

    let (status, headers, _) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 503);
    assert_eq!(header(&headers, "x-should-retry"), None);
    release_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap(), 200);

    // The slot is released just after the answer is flushed; retry until the
    // server thread has finished so the count is seen to go back down.
    let mut third = 0;
    for _ in 0..200 {
        third = post_text(
            &gateway,
            "/v1/messages",
            Some(&gateway.token),
            r#"{"model":"g"}"#,
        )
        .0;
        if third == 200 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(third, 200);

    let (fourth, _, _) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );
    assert_eq!(fourth, 200);
}

#[test]
fn a_group_whose_only_member_has_no_key_is_429() {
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
    let gateway = Gateway::start(config, empty_keys(), 32);

    let (status, headers, _) = post_text(
        &gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 429);
    assert_eq!(header(&headers, "x-should-retry"), Some("false"));
    assert!(fake.records().is_empty());
}

#[test]
fn start_writes_the_token_and_the_actual_endpoint() {
    let home = tempfile::tempdir().unwrap();
    let config = config("127.0.0.1:0", Vec::new(), Vec::new());

    let running = serve::start(config, empty_keys(), home.path(), Limits::default()).unwrap();

    let token = std::fs::read_to_string(onerig_core::gateway::token_path(home.path())).unwrap();
    assert!(!token.trim().is_empty());
    let endpoint = onerig_core::gateway::read_endpoint(home.path()).unwrap();
    assert_eq!(endpoint.listen, running.listen);
    assert!(running.listen.starts_with("127.0.0.1:"));
    running.stop();
}

#[test]
fn a_second_start_on_the_same_port_says_cannot_listen_on() {
    let home = tempfile::tempdir().unwrap();
    let first = serve::start(
        config("127.0.0.1:0", Vec::new(), Vec::new()),
        empty_keys(),
        home.path(),
        Limits::default(),
    )
    .unwrap();

    let error = match serve::start(
        config(&first.listen, Vec::new(), Vec::new()),
        empty_keys(),
        home.path(),
        Limits::default(),
    ) {
        Ok(_) => panic!("a second start on the same port must fail"),
        Err(error) => error,
    };

    assert!(error.to_string().starts_with("cannot listen on"), "{error}");
    first.stop();
}
