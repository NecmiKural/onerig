//! Conversation stickiness: a conversation stays on the member that
//! answered it, even after another member comes back, and `count_tokens`
//! follows it without changing it (design section 4.2).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use onerig_gateway::config::{Api, KeyHeader};

use common::{
    Command, Fake, Gateway, Reply, config as gateway_config, connect, controlled_stream, group,
    keys_for, post_text, raw_post, read_body, read_event, upstream_named,
};

const MESSAGES_U1: &str = r#"{"model":"g","metadata":{"user_id":"u1"}}"#;
const MESSAGES_U2: &str = r#"{"model":"g","metadata":{"user_id":"u2"}}"#;
const RESPONSES_K1: &str = r#"{"model":"g","prompt_cache_key":"k1"}"#;
const RESPONSES_K2: &str = r#"{"model":"g","prompt_cache_key":"k2"}"#;
const CHAT_HELLO: &str = r#"{"model":"g","messages":[{"role":"system","content":"be terse"},{"role":"user","content":"hello"}]}"#;
const CHAT_BYE: &str = r#"{"model":"g","messages":[{"role":"system","content":"be terse"},{"role":"user","content":"goodbye"}]}"#;

/// A fake that answers the n-th call with the n-th reply (the last one
/// repeats), so a test can make one member fail once and answer later.
fn per_call(replies: Vec<Reply>) -> Fake {
    let calls = Arc::new(AtomicUsize::new(0));
    Fake::start(move |_| {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        replies
            .get(call)
            .or_else(|| replies.last())
            .cloned()
            .unwrap_or_else(|| Reply::plain(500, b"no scripted reply".to_vec()))
    })
}

fn rate_limited(seconds: &str) -> Reply {
    Reply::with_headers(429, vec![("retry-after", seconds)], b"")
}

/// A gateway with one group "g" whose members are `fakes`, in order.
fn gateway(api: Api, key_header: KeyHeader, fakes: &[(&'static str, &Fake)]) -> Gateway {
    let upstreams = fakes
        .iter()
        .map(|(name, fake)| upstream_named(name, api, fake, key_header))
        .collect();
    let members: Vec<(&str, &str)> = fakes.iter().map(|(name, _)| (*name, *name)).collect();
    let keys: Vec<(&str, &str)> = fakes.iter().map(|(name, _)| (*name, "key")).collect();
    Gateway::start(
        gateway_config("127.0.0.1:0", upstreams, vec![group("g", api, &members)]),
        keys_for(&keys),
        32,
    )
}

/// a answers its first call 429 and later "a", b always "b": the first
/// conversation lands on b, and a request of another conversation takes a.
fn conversation_stays_on_its_member(
    api: Api,
    path: &str,
    key_header: KeyHeader,
    first: &str,
    second: &str,
) {
    let a = per_call(vec![rate_limited("1"), Reply::plain(200, b"a".to_vec())]);
    let b = per_call(vec![Reply::plain(200, b"b".to_vec())]);
    let gateway = gateway(api, key_header, &[("a", &a), ("b", &b)]);

    let (status, _, body) = post_text(&gateway, path, Some(&gateway.token), first);
    assert_eq!(status, 200);
    assert_eq!(body, b"b");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 1);

    std::thread::sleep(Duration::from_millis(1_100));

    let (status, _, body) = post_text(&gateway, path, Some(&gateway.token), first);
    assert_eq!(status, 200);
    assert_eq!(body, b"b", "the conversation moved off its member");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);

    let (status, _, body) = post_text(&gateway, path, Some(&gateway.token), second);
    assert_eq!(status, 200);
    assert_eq!(body, b"a");
    assert_eq!(a.records().len(), 2);
    assert_eq!(b.records().len(), 2);
}

#[test]
fn a_conversation_stays_on_its_member_after_the_first_comes_back() {
    conversation_stays_on_its_member(
        Api::Messages,
        "/v1/messages",
        KeyHeader::XApiKey,
        MESSAGES_U1,
        MESSAGES_U2,
    );
}

#[test]
fn responses_and_chat_conversations_stay_on_their_member() {
    for (api, path, key_header, first, second) in [
        (
            Api::Responses,
            "/v1/responses",
            KeyHeader::Bearer,
            RESPONSES_K1,
            RESPONSES_K2,
        ),
        (
            Api::Chat,
            "/v1/chat/completions",
            KeyHeader::Bearer,
            CHAT_HELLO,
            CHAT_BYE,
        ),
    ] {
        conversation_stays_on_its_member(api, path, key_header, first, second);
    }
}

#[test]
fn after_its_member_fails_a_conversation_stays_on_the_new_one() {
    let a = per_call(vec![rate_limited("3"), Reply::plain(200, b"a".to_vec())]);
    let b = per_call(vec![
        Reply::plain(200, b"b".to_vec()),
        rate_limited("1"),
        Reply::plain(200, b"b".to_vec()),
    ]);
    let c = per_call(vec![Reply::plain(200, b"c".to_vec())]);
    let gateway = gateway(
        Api::Messages,
        KeyHeader::XApiKey,
        &[("a", &a), ("b", &b), ("c", &c)],
    );

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1);
    assert_eq!(body, b"b");

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1);
    assert_eq!(body, b"c");

    std::thread::sleep(Duration::from_millis(1_100));

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1);
    assert_eq!(body, b"c", "the conversation left the member that answered");

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U2);
    assert_eq!(body, b"b");
}

#[test]
fn count_tokens_goes_to_the_conversation_member() {
    let a = per_call(vec![rate_limited("1"), Reply::plain(200, b"a".to_vec())]);
    let b = per_call(vec![Reply::plain(200, b"b".to_vec())]);
    let gateway = gateway(Api::Messages, KeyHeader::XApiKey, &[("a", &a), ("b", &b)]);

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1);
    assert_eq!(body, b"b");

    std::thread::sleep(Duration::from_millis(1_100));

    let (status, _, body) = post_text(
        &gateway,
        "/v1/messages/count_tokens",
        Some(&gateway.token),
        MESSAGES_U1,
    );
    assert_eq!(status, 200);
    assert_eq!(body, b"b");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);

    let (_, _, body) = post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1);
    assert_eq!(body, b"b");
    assert_eq!(b.records().len(), 3);
    assert_eq!(a.records().len(), 1);
}

#[test]
fn a_relayed_stream_becomes_the_conversation_member_when_it_starts() {
    let (sender, stream_reply, _ended) = controlled_stream();
    let a = per_call(vec![rate_limited("1"), Reply::plain(200, b"a".to_vec())]);
    let b = per_call(vec![stream_reply, Reply::plain(200, b"b".to_vec())]);
    let gateway = gateway(Api::Messages, KeyHeader::XApiKey, &[("a", &a), ("b", &b)]);
    let start = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n".to_vec();
    let stop = b"event: message_stop\ndata: {}\n\n".to_vec();
    sender.send(Command::Data(start.clone())).unwrap();
    let request = raw_post(
        gateway.listen(),
        "/v1/messages",
        &gateway.token,
        MESSAGES_U1.as_bytes(),
    );
    let (_socket, mut reader, status, _) = connect(gateway.listen(), &request);
    assert_eq!(status, 200);
    assert_eq!(read_event(&mut reader), start);

    // a's cooling has ended while b still streams the conversation: its
    // next request goes to b. A fake answers one call at a time, so that
    // request waits at b until the stream ends.
    std::thread::sleep(Duration::from_millis(1_100));
    let (rest, (status, _, body)) = std::thread::scope(|scope| {
        let second =
            scope.spawn(|| post_text(&gateway, "/v1/messages", Some(&gateway.token), MESSAGES_U1));
        std::thread::sleep(Duration::from_millis(300));
        sender.send(Command::Data(stop.clone())).unwrap();
        sender.send(Command::End).unwrap();
        (read_body(&mut reader), second.join().unwrap())
    });
    assert_eq!(rest, stop);
    assert_eq!(status, 200);
    assert_eq!(body, b"b");
    assert_eq!(a.records().len(), 1);
    assert_eq!(b.records().len(), 2);
}
