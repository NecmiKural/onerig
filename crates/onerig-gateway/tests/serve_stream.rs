//! The first-event hold, the clean endings and the streams a harness leaves
//! (design section 4.3).

mod common;

use std::io::Write;
use std::net::Shutdown;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use onerig_gateway::config::{Api, KeyHeader};
use onerig_gateway::serve::Limits;
use onerig_gateway::sse;

use common::{
    Command, Fake, Gateway, Reply, config as gateway_config, connect, controlled_stream, group,
    header, keys_for, post_text, produce_ticks, raw_post, read_body, read_chunk, read_event,
    read_response, upstream_named, wait_until_ended,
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

/// A fake upstream that always gives `reply`, and a gateway in front of it.
fn started(api: Api, reply: Reply, limits: Limits) -> (Fake, Gateway) {
    let fake = Fake::start(move |_| reply.clone());
    let gateway = Gateway::start_with(
        gateway_config(
            "127.0.0.1:0",
            vec![upstream_named("a", api, &fake, key_header(api))],
            vec![group("g", api, &[("a", "m-out")])],
        ),
        keys_for(&[("a", "key-a")]),
        limits,
    );
    (fake, gateway)
}

fn request(gateway: &Gateway, api: Api) -> Vec<u8> {
    raw_post(
        gateway.listen(),
        path(api),
        &gateway.token,
        br#"{"model":"g"}"#,
    )
}

fn ordinary_event(api: Api) -> Vec<u8> {
    match api {
        Api::Messages => b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec(),
        Api::Responses => {
            b"event: response.created\ndata: {\"type\":\"response.created\"}\n\n".to_vec()
        }
        Api::Chat => b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n".to_vec(),
    }
}

fn final_event(api: Api) -> Vec<u8> {
    match api {
        Api::Messages => b"event: message_stop\ndata: {}\n\n".to_vec(),
        Api::Responses => b"event: response.completed\ndata: {}\n\n".to_vec(),
        Api::Chat => b"data: [DONE]\n\n".to_vec(),
    }
}

#[test]
fn events_reach_the_client_one_by_one() {
    let (sender, reply, _pulled) = controlled_stream();
    let (_fake, gateway) = started(Api::Messages, reply, Limits::default());
    let stream = request(&gateway, Api::Messages);
    let start = ordinary_event(Api::Messages);
    let stop = final_event(Api::Messages);
    sender.send(Command::Data(start.clone())).unwrap();

    let (socket, mut reader, status, headers) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200);
    assert_eq!(header(&headers, "content-type"), Some("text/event-stream"));
    assert_eq!(header(&headers, "transfer-encoding"), Some("chunked"));
    // Only the first event has been produced; it reaches the client alone.
    assert_eq!(read_event(&mut reader), start);

    sender.send(Command::Data(stop.clone())).unwrap();
    sender.send(Command::End).unwrap();
    assert_eq!(read_body(&mut reader), stop);
    drop(socket);
}

#[test]
fn a_ping_before_the_first_event_arrives_with_it() {
    let (sender, reply, _pulled) = controlled_stream();
    let (_fake, gateway) = started(Api::Messages, reply, Limits::default());
    let stream = request(&gateway, Api::Messages);
    let ping = b"event: ping\n\n".to_vec();
    let start = ordinary_event(Api::Messages);
    let stop = final_event(Api::Messages);
    sender.send(Command::Data(ping.clone())).unwrap();
    sender.send(Command::Data(start.clone())).unwrap();

    let (socket, mut reader, status, _) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200);
    assert_eq!(read_chunk(&mut reader).unwrap(), [ping, start].concat());

    sender.send(Command::Data(stop.clone())).unwrap();
    sender.send(Command::End).unwrap();
    assert_eq!(read_body(&mut reader), stop);
    drop(socket);
}

#[test]
fn a_cut_mid_stream_ends_with_the_api_ending_and_keep_alive_holds() {
    for api in [Api::Messages, Api::Responses, Api::Chat] {
        cut_case(api);
    }
}

fn cut_case(api: Api) {
    let (sender, reply, _pulled) = controlled_stream();
    let (_fake, gateway) = started(api, reply, Limits::default());
    let stream = request(&gateway, api);
    let ordinary = ordinary_event(api);
    sender.send(Command::Data(ordinary.clone())).unwrap();

    let (mut socket, mut reader, status, _) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200, "{api:?}");
    assert_eq!(read_event(&mut reader), ordinary, "{api:?}");
    sender.send(Command::End).unwrap();
    assert_eq!(read_body(&mut reader), sse::ending(api, "a"), "{api:?}");

    // The connection stays for a second request, answered on the same raw
    // connection: the cut cooled the only member, so it gets the group-out
    // answer without another upstream call.
    socket.write_all(&stream).unwrap();
    let second = read_response(&mut reader);
    assert_eq!(second.status, 429, "{api:?}");
    assert!(!second.body.is_empty(), "{api:?}");
    drop(socket);
}

#[test]
fn an_idle_upstream_gets_the_messages_ending_within_two_seconds() {
    let (sender, reply, _pulled) = controlled_stream();
    let limits = Limits {
        idle: Duration::from_millis(300),
        ..Limits::default()
    };
    let (_fake, gateway) = started(Api::Messages, reply, limits);
    let stream = request(&gateway, Api::Messages);
    let start = ordinary_event(Api::Messages);
    sender.send(Command::Data(start.clone())).unwrap();
    sender.send(Command::Pause(Duration::from_secs(3))).unwrap();
    sender.send(Command::End).unwrap();

    let (socket, mut reader, status, _) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), start);
    let started = Instant::now();
    let rest = read_body(&mut reader);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the ending took {:?}",
        started.elapsed()
    );
    assert_eq!(rest, sse::ending(Api::Messages, "a"));
    drop(socket);
}

#[test]
fn a_harness_that_leaves_stops_the_upstream() {
    let (sender, reply, ended) = controlled_stream();
    let (_fake, gateway) = started(Api::Messages, reply, Limits::default());
    let stream = request(&gateway, Api::Messages);
    let start = ordinary_event(Api::Messages);
    sender.send(Command::Data(start.clone())).unwrap();

    let (socket, mut reader, status, _) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200);
    // The ticks start only once this event is read: ticks sent before then
    // can reach a slow gateway together and arrive as one chunk.
    assert_eq!(read_event(&mut reader), start);
    let (stop, producing) = produce_ticks(sender.clone());
    socket.shutdown(Shutdown::Both).unwrap();
    drop(reader);

    wait_until_ended(&ended);
    stop.store(true, Ordering::SeqCst);
    drop(sender);
    let _ = producing.join();
}

#[test]
fn an_event_stream_with_no_body_is_502() {
    let empty = Reply::with_headers(200, vec![("content-type", "text/event-stream")], b"");

    for api in [Api::Messages, Api::Responses, Api::Chat] {
        let (_fake, gateway) = started(api, empty.clone(), Limits::default());

        let (status, _, body) = post_text(
            &gateway,
            path(api),
            Some(&gateway.token),
            r#"{"model":"g"}"#,
        );

        assert_eq!(status, 502, "{api:?}");
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let message = body["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("ended before its first event"),
            "{api:?}: {message}"
        );
    }
}

#[test]
fn a_first_error_event_with_no_other_member_is_passed_on_as_it_is() {
    let (sender, reply, _pulled) = controlled_stream();
    let (_fake, gateway) = started(Api::Messages, reply, Limits::default());
    let stream = request(&gateway, Api::Messages);
    let error = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n".to_vec();
    sender.send(Command::Data(error.clone())).unwrap();

    let (socket, mut reader, status, _) = connect(gateway.listen(), &stream);

    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), error);
    // Every member failed with a starred row, so the held answer is passed
    // on as it is and the upstream reader is dropped.
    assert_eq!(read_body(&mut reader), b"");
    sender.send(Command::End).unwrap();
    drop(socket);
}
