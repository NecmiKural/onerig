//! The upstream attempt log (design section 6): one line per attempt, what
//! it carries, the outcomes and the rotation.

mod common;

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onerig_gateway::config::{Api, KeyHeader, Proxy, Upstream};
use onerig_gateway::conversation;
use onerig_gateway::serve::Limits;
use serde_json::Value;
use sha2::{Digest, Sha256};

use common::{
    Command, Fake, Gateway, Reply, config as gateway_config, connect, controlled_stream, group,
    keys_for, post_text, raw_post, read_body, read_event, upstream_named,
};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// The first 8 hex digits of the SHA-256 of the conversation key text,
/// computed here without `log::conversation_tag`.
fn tag(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(8);
    for byte in &digest[..4] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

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

/// The lines of a log file; a missing file is no lines.
fn lines_at(log: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Polls for the log to reach `count` lines every 10 ms for at most 2 s.
fn wait_for_lines(data_home: &Path, count: usize) -> Vec<Value> {
    let log = onerig_core::gateway::log_path(data_home);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let lines = lines_at(&log);
        if lines.len() >= count {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "the log has {} lines, not {count}",
            lines.len()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A gateway in front of two fakes ("a" and "b") in group "g".
fn two(a: &Fake, b: &Fake, api: Api) -> Gateway {
    Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", api, a, key_header(api)),
                upstream_named("b", api, b, key_header(api)),
            ],
            vec![group("g", api, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        32,
    )
}

/// A gateway in front of one fake called "a" in group "g".
fn one(fake: &Fake, api: Api) -> Gateway {
    Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![upstream_named("a", api, fake, key_header(api))],
            vec![group("g", api, &[("a", "m-a")])],
        ),
        keys_for(&[("a", "key-a")]),
        32,
    )
}

#[test]
fn a_failed_over_request_logs_one_line_per_attempt() {
    let a = Fake::start(|_| Reply::plain(503, b"busy".to_vec()));
    let b = Fake::start(|_| Reply::plain(200, b"ok".to_vec()));
    let gateway = two(&a, &b, Api::Messages);
    let body = r#"{"model":"g","metadata":{"user_id":"user_logtest_session_1"}}"#;
    let before = now_ms();

    let (status, _, _) = post_text(&gateway, path(Api::Messages), Some(&gateway.token), body);

    let after = now_ms();
    assert_eq!(status, 200);
    let lines = wait_for_lines(gateway.data_home(), 2);
    assert_eq!(lines.len(), 2);
    let tag = tag(&conversation::key(Api::Messages, &[], body.as_bytes()));
    let first = &lines[0];
    assert_eq!(first["group"], "g");
    assert_eq!(first["member"], "a");
    assert_eq!(first["status"], 503);
    assert_eq!(first["outcome"], "next member");
    assert_eq!(first["conversation"], tag.as_str());
    let at = first["at"].as_u64().expect("at is a number");
    assert!(at >= before && at <= after, "at {at} is not in the request");
    let second = &lines[1];
    assert_eq!(second["group"], "g");
    assert_eq!(second["member"], "b");
    assert_eq!(second["status"], 200);
    assert_eq!(second["outcome"], "passed on");
    assert_eq!(second["conversation"], tag.as_str());
    assert!(second["ms"].is_u64());
}

#[test]
fn the_log_carries_no_body_header_key_or_url() {
    let a = Fake::start(|_| Reply::plain(503, b"busy".to_vec()));
    let b = Fake::start(|_| Reply::plain(200, b"the hidden answer".to_vec()));
    let gateway = Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a-secret"), ("b", "key-b-secret")]),
        32,
    );
    let body = r#"{"model":"g","metadata":{"user_id":"user_logtest_session_2"},"messages":[{"role":"user","content":"the hidden prompt"}]}"#;

    let (status, _, _) = post_text(&gateway, path(Api::Messages), Some(&gateway.token), body);
    assert_eq!(status, 200);
    let lines = wait_for_lines(gateway.data_home(), 2);
    assert_eq!(lines.len(), 2);
    let text =
        std::fs::read_to_string(onerig_core::gateway::log_path(gateway.data_home())).unwrap();

    for forbidden in [
        "key-a-secret",
        "key-b-secret",
        "hidden prompt",
        "hidden answer",
        "user_logtest",
        "x-api-key",
        &gateway.token,
        "127.0.0.1",
    ] {
        assert!(!text.contains(forbidden), "the log holds {forbidden}");
    }
}

#[test]
fn a_streamed_answer_logs_streamed() {
    let pieces = vec![
        b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec(),
        b"event: message_stop\ndata: {}\n\n".to_vec(),
    ];
    let a = Fake::start(move |_| Reply::stream(pieces.clone()));
    let gateway = one(&a, Api::Messages);

    let (status, _, _) = post_text(
        &gateway,
        path(Api::Messages),
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    let lines = wait_for_lines(gateway.data_home(), 1);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["status"], 200);
    assert_eq!(lines[0]["outcome"], "streamed");
}

#[test]
fn a_stream_cut_before_its_last_event_logs_ended_early() {
    let (sender, reply, _pulled) = controlled_stream();
    let a = Fake::start(move |_| reply.clone());
    let gateway = one(&a, Api::Messages);
    let ordinary = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec();
    let request = raw_post(
        gateway.listen(),
        path(Api::Messages),
        &gateway.token,
        br#"{"model":"g"}"#,
    );
    sender.send(Command::Data(ordinary.clone())).unwrap();

    let (socket, mut reader, status, _) = connect(gateway.listen(), &request);
    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), ordinary);
    sender.send(Command::End).unwrap();
    let body = read_body(&mut reader);
    drop(socket);
    assert!(!body.is_empty());

    let lines = wait_for_lines(gateway.data_home(), 1);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["outcome"], "ended early");
}

#[test]
fn a_first_event_error_logs_next_member() {
    let a = Fake::start(|_| {
        Reply::stream(vec![
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"
                .to_vec(),
        ])
    });
    let b = Fake::start(|_| Reply::plain(200, b"ok".to_vec()));
    let gateway = two(&a, &b, Api::Messages);

    let (status, _, _) = post_text(
        &gateway,
        path(Api::Messages),
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    let lines = wait_for_lines(gateway.data_home(), 2);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["member"], "a");
    assert_eq!(lines[0]["status"], 200);
    assert_eq!(lines[0]["outcome"], "next member");
    assert_eq!(lines[1]["member"], "b");
    assert_eq!(lines[1]["outcome"], "passed on");
}

#[test]
fn an_unreachable_member_logs_no_status() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let dead = Upstream {
        name: "a".to_string(),
        api: Api::Messages,
        url: format!("http://127.0.0.1:{port}"),
        key_env: Some("A_KEY".to_string()),
        key_header: KeyHeader::XApiKey,
        vendor: "fake".to_string(),
        proxy: Proxy::None,
    };
    let b = Fake::start(|_| Reply::plain(200, b"ok".to_vec()));
    let gateway = Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![
                dead,
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        32,
    );

    let (status, _, _) = post_text(
        &gateway,
        path(Api::Messages),
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );

    assert_eq!(status, 200);
    let lines = wait_for_lines(gateway.data_home(), 2);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["member"], "a");
    assert_eq!(lines[0]["status"], Value::Null);
    assert_eq!(lines[0]["ms"], Value::Null);
    assert_eq!(lines[0]["outcome"], "next member");
}

/// The status and the only log line of one request to a gateway whose one
/// member "a" answers `reply`.
fn only_line(reply: Reply, request_path: &str) -> (u16, Value) {
    let a = Fake::start(move |_| reply.clone());
    let gateway = one(&a, Api::Messages);
    let (status, _, _) = post_text(
        &gateway,
        request_path,
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );
    let lines = wait_for_lines(gateway.data_home(), 1);
    assert_eq!(lines.len(), 1);
    (status, lines[0].clone())
}

#[test]
fn an_error_passed_on_and_any_count_tokens_answer_log_passed_on() {
    for (reply_status, request_path) in [(400, "/v1/messages"), (503, "/v1/messages/count_tokens")]
    {
        let (status, line) = only_line(
            Reply::plain(reply_status, b"no spent words".to_vec()),
            request_path,
        );

        assert_eq!(status, reply_status, "{request_path}");
        assert_eq!(line["member"], "a", "{request_path}");
        assert_eq!(line["status"], reply_status, "{request_path}");
        assert_eq!(line["outcome"], "passed on", "{request_path}");
    }
}

#[test]
fn the_log_rotates() {
    let a = Fake::start(|_| Reply::plain(200, b"ok".to_vec()));
    let limits = Limits {
        log_rotate_at: 1,
        ..Limits::default()
    };
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey)],
            vec![group("g", Api::Messages, &[("a", "m-a")])],
        ),
        keys_for(&[("a", "key-a")]),
        limits,
    );
    let bodies = [
        r#"{"model":"g","metadata":{"user_id":"u1"}}"#,
        r#"{"model":"g","metadata":{"user_id":"u2"}}"#,
        r#"{"model":"g","metadata":{"user_id":"u3"}}"#,
    ];
    for body in bodies {
        let (status, _, _) = post_text(&gateway, path(Api::Messages), Some(&gateway.token), body);
        assert_eq!(status, 200);
    }
    let expected = |body: &str| tag(&conversation::key(Api::Messages, &[], body.as_bytes()));
    let older = onerig_core::gateway::dir(gateway.data_home()).join("log.1.jsonl");
    let current = onerig_core::gateway::log_path(gateway.data_home());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let older_lines = lines_at(&older);
        let current_lines = lines_at(&current);
        if older_lines.len() == 1 && current_lines.len() == 1 {
            assert_eq!(older_lines[0]["conversation"], expected(bodies[1]).as_str());
            assert_eq!(
                current_lines[0]["conversation"],
                expected(bodies[2]).as_str()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the rotation did not settle: {} older, {} current",
            older_lines.len(),
            current_lines.len()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
