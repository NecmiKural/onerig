//! Fail-over across a group's members, the states it leaves behind, the
//! starred rows, `count_tokens`, the time cap, an answer that stalls and an
//! error later in a stream (design sections 4.2, 4.3, 4.4 and 4.5).

mod common;

use std::net::Shutdown;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use onerig_gateway::config::{Api, KeyHeader, Keys, Proxy, Upstream};
use onerig_gateway::serve::Limits;

use common::{
    Command, Fake, Gateway, Reply, config as gateway_config, connect, controlled_stream, group,
    keys_for, post_text, produce_ticks, raw_exchange, raw_post, read_body, read_event,
    upstream_named, wait_until_ended,
};

fn path(api: Api) -> &'static str {
    match api {
        Api::Messages => "/v1/messages",
        Api::Responses => "/v1/responses",
        Api::Chat => "/v1/chat/completions",
    }
}

fn key_header(api: Api) -> KeyHeader {
    match api {
        Api::Messages => KeyHeader::XApiKey,
        Api::Responses | Api::Chat => KeyHeader::Bearer,
    }
}

fn send(gateway: &Gateway, api: Api) -> (u16, Vec<(String, String)>, Vec<u8>) {
    post_text(gateway, path(api), Some(&gateway.token), r#"{"model":"g"}"#)
}

/// Two members of one group, each with its own fake; the second answers
/// "second".
fn two(api: Api, first: Reply, second: Reply) -> (Fake, Fake, Gateway) {
    let a = Fake::start(move |_| first.clone());
    let b = Fake::start(move |_| second.clone());
    let gateway = Gateway::start(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", api, &a, key_header(api)),
                upstream_named("b", api, &b, key_header(api)),
            ],
            vec![group("g", api, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        32,
    );
    (a, b, gateway)
}

/// The first member answers `first`, so the second answers the same request.
fn fails_over(first: Reply) {
    let (a, b, gateway) = two(Api::Messages, first, Reply::plain(200, b"second".to_vec()));

    let (status, _, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
}

#[test]
fn a_402_moves_the_request_to_the_next_member() {
    fails_over(Reply::plain(402, b"payment required".to_vec()));
}

#[test]
fn a_429_insufficient_quota_moves_the_request_to_the_next_member() {
    fails_over(Reply::plain(
        429,
        br#"{"error":{"code":"insufficient_quota"}}"#.to_vec(),
    ));
}

#[test]
fn a_400_with_a_credit_balance_message_moves_the_request_on() {
    fails_over(Reply::plain(
        400,
        b"Your credit balance is too low to make this request".to_vec(),
    ));
}

#[test]
fn a_400_with_a_usage_limit_message_moves_the_request_on() {
    fails_over(Reply::plain(
        400,
        b"You have reached your specified API usage limits.".to_vec(),
    ));
}

#[test]
fn a_422_with_budget_moves_the_request_on() {
    fails_over(Reply::plain(
        422,
        br#"{"error":{"message":"budget exceeded"}}"#.to_vec(),
    ));
}

#[test]
fn a_429_with_a_retry_after_moves_the_request_on() {
    fails_over(Reply::with_headers(429, vec![("retry-after", "1")], b""));
}

#[test]
fn a_401_moves_the_request_to_the_next_member() {
    fails_over(Reply::plain(401, b"bad key".to_vec()));
}

#[test]
fn a_503_moves_the_request_to_the_next_member() {
    fails_over(Reply::plain(503, b"busy".to_vec()));
}

#[test]
fn a_529_moves_the_request_to_the_next_member() {
    fails_over(Reply::plain(529, b"overloaded".to_vec()));
}

#[test]
fn a_403_without_a_spent_word_moves_the_request_on() {
    fails_over(Reply::plain(403, b"forbidden".to_vec()));
}

#[test]
fn a_404_naming_the_model_moves_the_request_on() {
    fails_over(Reply::plain(
        404,
        b"the model `m-a` does not exist".to_vec(),
    ));
}

#[test]
fn a_first_event_error_moves_the_request_to_the_next_member() {
    fails_over(Reply::stream(vec![
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"
            .to_vec(),
    ]));
}

#[test]
fn a_member_sending_only_keepalives_before_its_first_event_fails_over() {
    let (sender, keepalive_reply, _ended) = controlled_stream();
    let stop = Arc::new(AtomicBool::new(false));
    let sending = {
        let stop = Arc::clone(&stop);
        let sender = sender.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if sender
                    .send(Command::Data(b": keepalive\n\n".to_vec()))
                    .is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        })
    };
    let a = Fake::start(move |_| keepalive_reply.clone());
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let limits = Limits {
        idle: Duration::from_millis(250),
        dead_socket: Duration::from_millis(120),
        ..Limits::default()
    };
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        limits,
    );

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);

    stop.store(true, Ordering::SeqCst);
    let _ = sending.join();
    let _ = sender.send(Command::End);
    drop(sender);
}

/// OpenAI's type for a server failure, which the gateway's own Chat ending
/// also uses (found by the harness check, design section 12).
#[test]
fn a_chat_first_event_server_error_moves_the_request_to_the_next_member() {
    let (a, b, gateway) = two(
        Api::Chat,
        Reply::stream(vec![
            b"data: {\"error\":{\"message\":\"down\",\"type\":\"server_error\"}}\n\n".to_vec(),
        ]),
        Reply::plain(200, b"second".to_vec()),
    );

    let (status, _, body) = send(&gateway, Api::Chat);

    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
}

#[test]
fn a_connect_error_moves_the_request_to_the_next_member() {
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
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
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

    let (status, _, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(b.records().len(), 1);
}

#[test]
fn a_400_without_spent_words_and_a_418_reach_the_client_unchanged() {
    for (status, message) in [(400, "invalid body"), (418, "teapot")] {
        let (a, b, gateway) = two(
            Api::Messages,
            Reply::plain(status, message.as_bytes().to_vec()),
            Reply::plain(200, b"second".to_vec()),
        );

        let (got, _, body) = send(&gateway, Api::Messages);

        assert_eq!(got, status, "{status}");
        assert_eq!(body, message.as_bytes(), "{status}");
        assert_eq!(a.records().len(), 1, "{status}");
        assert!(b.records().is_empty(), "{status}");
    }
}

#[test]
fn a_402_makes_the_next_request_skip_the_spent_member() {
    let (a, b, gateway) = two(
        Api::Messages,
        Reply::plain(402, b"payment required".to_vec()),
        Reply::plain(200, b"second".to_vec()),
    );

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);
}

#[test]
fn two_upstreams_with_one_key_env_share_the_spent_key() {
    let a = Fake::start(|_| Reply::plain(402, b"payment required".to_vec()));
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let c = Fake::start(|_| Reply::plain(200, b"third".to_vec()));
    let upstream = |name: &str, fake: &Fake, key_env: &str| Upstream {
        name: name.to_string(),
        api: Api::Messages,
        url: fake.url(""),
        key_env: Some(key_env.to_string()),
        key_header: KeyHeader::XApiKey,
        vendor: "fake".to_string(),
        proxy: Proxy::None,
    };
    let config = gateway_config(
        "127.0.0.1:0",
        vec![
            upstream("a", &a, "SHARED_KEY"),
            upstream("b", &b, "SHARED_KEY"),
            upstream("c", &c, "C_KEY"),
        ],
        vec![group(
            "g",
            Api::Messages,
            &[("a", "m-a"), ("b", "m-b"), ("c", "m-c")],
        )],
    );
    let keys = Keys {
        by_env: [
            ("SHARED_KEY".to_string(), "shared".to_string()),
            ("C_KEY".to_string(), "key-c".to_string()),
        ]
        .into_iter()
        .collect(),
        disabled: Vec::new(),
    };
    let gateway = Gateway::start(config, keys, 32);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"third");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
    assert_eq!(c.records().len(), 1);
}

#[test]
fn when_every_member_fails_starred_the_last_answer_is_passed_on() {
    let (a, b, gateway) = two(
        Api::Messages,
        Reply::plain(503, b"first 503".to_vec()),
        Reply::plain(503, b"second 503".to_vec()),
    );

    let (status, headers, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 503);
    assert_eq!(body, b"second 503");
    assert_eq!(common::header(&headers, "x-should-retry"), None);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 503);
    assert_eq!(body, b"second 503");
    assert_eq!(a.records().len(), 2);
    assert_eq!(b.records().len(), 2);
}

#[test]
fn a_503_then_a_200_cools_the_first_member_for_the_next_request() {
    let (a, b, gateway) = two(
        Api::Messages,
        Reply::plain(503, b"busy".to_vec()),
        Reply::plain(200, b"second".to_vec()),
    );

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);
}

#[test]
fn a_member_that_failed_starred_is_skipped_while_the_next_ones_stream_runs() {
    let (sender, stream_reply, _pulled) = controlled_stream();
    let (a, _b, gateway) = two(
        Api::Messages,
        Reply::plain(503, b"busy".to_vec()),
        stream_reply,
    );
    let start = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec();
    let stop = b"event: message_stop\ndata: {}\n\n".to_vec();
    sender.send(Command::Data(start.clone())).unwrap();
    let request = raw_post(
        gateway.listen(),
        path(Api::Messages),
        &gateway.token,
        br#"{"model":"g"}"#,
    );

    let (_socket, mut reader, status, _) = connect(gateway.listen(), &request);
    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), start);

    // The stream from b is still open: a second request must not try a again.
    let addr = gateway.listen().to_string();
    let again = request.clone();
    let second = std::thread::spawn(move || raw_exchange(&addr, &again));
    std::thread::sleep(Duration::from_millis(300));
    let tried_while_streaming = a.records().len();

    // Both streams end before any assertion, so a failure cannot leave the
    // gateway waiting on b while the test tears it down.
    for command in [
        Command::Data(stop.clone()),
        Command::End,
        Command::Data(stop.clone()),
        Command::End,
    ] {
        sender.send(command).unwrap();
    }
    assert_eq!(read_body(&mut reader), stop);
    let second = second.join().unwrap();
    assert_eq!(
        tried_while_streaming, 1,
        "a was tried again while b streamed"
    );
    assert_eq!(second.status, 200);
    assert_eq!(second.body, stop);
}

#[test]
fn count_tokens_answers_from_the_first_member_and_changes_no_state() {
    let (a, b, gateway) = two(
        Api::Messages,
        Reply::plain(503, b"busy".to_vec()),
        Reply::plain(200, b"second".to_vec()),
    );

    let (status, _, body) = post_text(
        &gateway,
        "/v1/messages/count_tokens",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );
    assert_eq!(status, 503);
    assert_eq!(body, b"busy");

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 2);
    assert_eq!(b.records().len(), 1);
}

#[test]
fn the_time_before_the_first_event_is_capped_across_members() {
    let a = Fake::start(|_| {
        std::thread::sleep(Duration::from_millis(400));
        Reply::plain(503, b"slow 503".to_vec())
    });
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let limits = Limits {
        first_event: Duration::from_millis(200),
        ..Limits::default()
    };
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        limits,
    );

    let (status, _, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 503);
    assert_eq!(body, b"slow 503");
    assert_eq!(a.records().len(), 1);
    assert!(b.records().is_empty());
}

#[test]
fn a_non_streamed_answer_that_stalls_moves_the_request_to_the_next_member() {
    let (sender, mut reply, _ended) = controlled_stream();
    if let Reply::Controlled { content_type, .. } = &mut reply {
        *content_type = "application/json".to_string();
    }
    sender
        .send(Command::Data(br#"{"partial":"#.to_vec()))
        .unwrap();
    sender.send(Command::Pause(Duration::from_secs(3))).unwrap();
    sender.send(Command::End).unwrap();
    let a = Fake::start(move |_| reply.clone());
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let limits = Limits {
        idle: Duration::from_millis(300),
        ..Limits::default()
    };
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        limits,
    );

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);
}

#[test]
fn an_answer_over_the_size_limit_is_refused_without_trying_the_next_member() {
    let a = Fake::start(|_| Reply::plain(200, vec![b'x'; 4096]));
    let b = Fake::start(|_| Reply::plain(200, b"second".to_vec()));
    let limits = Limits {
        max_body: 32,
        ..Limits::default()
    };
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![
                upstream_named("a", Api::Messages, &a, KeyHeader::XApiKey),
                upstream_named("b", Api::Messages, &b, KeyHeader::XApiKey),
            ],
            vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
        ),
        keys_for(&[("a", "key-a"), ("b", "key-b")]),
        limits,
    );

    let (status, _, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 502);
    assert!(
        String::from_utf8_lossy(&body).contains("too large"),
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(a.records().len(), 1);
    assert!(b.records().is_empty());
}

#[test]
fn an_error_later_in_a_going_stream_is_passed_on_and_cools_the_member() {
    let pieces = vec![
        b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec(),
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"
            .to_vec(),
        b"event: message_stop\ndata: {}\n\n".to_vec(),
    ];
    let expected = pieces.concat();
    let (a, b, gateway) = two(
        Api::Messages,
        Reply::stream(pieces),
        Reply::plain(200, b"second".to_vec()),
    );

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, expected);

    let (status, _, body) = send(&gateway, Api::Messages);
    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
}

/// a streams `events` one by one to a harness that reads each and leaves;
/// a then sends ticks until the gateway closes its connection, and has a
/// whole stream ready for the next request. b answers "second".
fn a_streams_and_the_harness_leaves(events: &[&[u8]]) -> (Fake, Fake, Gateway) {
    let (sender, reply, ended) = controlled_stream();
    let (a, b, gateway) = two(Api::Messages, reply, Reply::plain(200, b"second".to_vec()));
    let request = raw_post(
        gateway.listen(),
        path(Api::Messages),
        &gateway.token,
        br#"{"model":"g"}"#,
    );
    sender.send(Command::Data(events[0].to_vec())).unwrap();
    let (socket, mut reader, status, _) = connect(gateway.listen(), &request);
    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), events[0]);
    for event in &events[1..] {
        sender.send(Command::Data(event.to_vec())).unwrap();
        assert_eq!(read_event(&mut reader), *event);
    }
    socket.shutdown(Shutdown::Both).unwrap();
    drop(reader);

    let (stop, producing) = produce_ticks(sender.clone());
    wait_until_ended(&ended);
    stop.store(true, Ordering::SeqCst);
    let _ = producing.join();
    for command in [
        Command::Data(START.to_vec()),
        Command::Data(b"event: message_stop\ndata: {}\n\n".to_vec()),
        Command::End,
    ] {
        sender.send(command).unwrap();
    }
    (a, b, gateway)
}

const START: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n";

#[test]
fn an_error_in_a_stream_the_harness_then_leaves_still_cools_the_member() {
    let error: &[u8] =
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n";
    let (a, b, gateway) = a_streams_and_the_harness_leaves(&[START, error]);

    let (status, _, body) = send(&gateway, Api::Messages);

    assert_eq!(status, 200);
    assert_eq!(body, b"second");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);
}

#[test]
fn a_harness_that_leaves_a_healthy_stream_leaves_its_member_ready() {
    let (a, b, gateway) = a_streams_and_the_harness_leaves(&[START]);

    let (status, _, _) = send(&gateway, Api::Messages);

    assert_eq!(status, 200);
    assert_eq!(a.records().len(), 2);
    assert!(b.records().is_empty());
}
