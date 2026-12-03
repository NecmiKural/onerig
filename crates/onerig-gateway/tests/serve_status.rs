//! The status file `serve` writes and removes (design section 6).

mod common;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onerig_core::gateway::{MemberState, read_status, status_path};
use onerig_gateway::config::{Api, KeyHeader};
use onerig_gateway::serve::Limits;
use onerig_gateway::verdict::SPENT_RETRY_MS;

use common::{Fake, Gateway, Reply, config, group, keys_for, post_text, upstream_named};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// Polls `check` every 10 ms for at most 2 s.
fn wait_for(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "the status file did not change in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A gateway whose group `g` tries `first` and then `second`.
fn two_members(first: Reply, second: Reply) -> (Fake, Fake, Gateway) {
    let first_fake = Fake::start(move |_| first.clone());
    let second_fake = Fake::start(move |_| second.clone());
    let config = config(
        "127.0.0.1:0",
        vec![
            upstream_named("a", Api::Messages, &first_fake, KeyHeader::XApiKey),
            upstream_named("b", Api::Messages, &second_fake, KeyHeader::XApiKey),
        ],
        vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("a", "key-a"), ("b", "key-b")]), 32);
    (first_fake, second_fake, gateway)
}

fn send(gateway: &Gateway) -> u16 {
    let (status, _, _) = post_text(
        gateway,
        "/v1/messages",
        Some(&gateway.token),
        r#"{"model":"g"}"#,
    );
    status
}

#[test]
fn the_status_file_exists_right_after_start() {
    let (_a, _b, gateway) = two_members(
        Reply::plain(200, b"{}".to_vec()),
        Reply::plain(200, b"{}".to_vec()),
    );

    let status = read_status(gateway.data_home()).expect("the status file exists at once");

    assert_eq!(status.v, 1);
    assert_eq!(status.pid, std::process::id());
    assert_eq!(status.listen, gateway.listen());
    let group = &status.groups["g"];
    assert_eq!(group.api, "messages");
    let names: Vec<&str> = group
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert!(group.members.iter().all(|member| member.vendor == "fake"));
    assert!(
        group
            .members
            .iter()
            .all(|member| member.state == MemberState::Ready)
    );
}

#[test]
fn a_rate_limited_member_cools_until_its_retry_after() {
    let (_a, _b, gateway) = two_members(
        Reply::with_headers(429, vec![("retry-after", "60")], b"slow".to_vec()),
        Reply::plain(200, b"{}".to_vec()),
    );
    let before = now_ms();

    assert_eq!(send(&gateway), 200);
    let after = now_ms();

    wait_for(|| {
        read_status(gateway.data_home())
            .is_some_and(|status| status.groups["g"].members[0].state == MemberState::Cooling)
    });
    let member = &read_status(gateway.data_home()).unwrap().groups["g"].members[0];
    let until = member.until.expect("a cooling member has an until");
    assert!(
        until >= before + 59_000 && until <= after + 61_000,
        "until {until} is not about now + 60 s"
    );
}

#[test]
fn a_refused_key_shows_that_member_refused() {
    let (_a, _b, gateway) = two_members(
        Reply::plain(401, b"refused".to_vec()),
        Reply::plain(200, b"{}".to_vec()),
    );

    assert_eq!(send(&gateway), 200);

    wait_for(|| {
        read_status(gateway.data_home())
            .is_some_and(|status| status.groups["g"].members[0].state == MemberState::Refused)
    });
    let member = &read_status(gateway.data_home()).unwrap().groups["g"].members[0];
    assert_eq!(member.until, None);
    assert_eq!(member.retry_at, None);
}

#[test]
fn a_spent_key_shows_that_member_spent_with_its_retry_time() {
    let (_a, _b, gateway) = two_members(
        Reply::plain(402, b"out of quota".to_vec()),
        Reply::plain(200, b"{}".to_vec()),
    );
    let before = now_ms();

    assert_eq!(send(&gateway), 200);
    let after = now_ms();

    wait_for(|| {
        read_status(gateway.data_home())
            .is_some_and(|status| status.groups["g"].members[0].state == MemberState::Spent)
    });
    let member = &read_status(gateway.data_home()).unwrap().groups["g"].members[0];
    let retry_at = member.retry_at.expect("a spent key has a retry_at");
    assert!(
        retry_at >= before + SPENT_RETRY_MS - 1_000 && retry_at <= after + SPENT_RETRY_MS + 1_000,
        "retry_at {retry_at} is not about now + 30 min"
    );
}

#[test]
fn a_member_without_its_key_shows_refused_with_no_key() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![
            upstream_named("a", Api::Messages, &fake, KeyHeader::XApiKey),
            upstream_named("b", Api::Messages, &fake, KeyHeader::XApiKey),
        ],
        vec![group("g", Api::Messages, &[("a", "m-a"), ("b", "m-b")])],
    );
    let gateway = Gateway::start(config, keys_for(&[("b", "key-b")]), 32);

    let status = read_status(gateway.data_home()).unwrap();
    let members = &status.groups["g"].members;

    assert_eq!(members[0].state, MemberState::Refused);
    assert_eq!(members[0].reason.as_deref(), Some("no key"));
    assert_eq!(members[0].until, None);
    assert_eq!(members[0].retry_at, None);
    assert_eq!(members[1].state, MemberState::Ready);
}

#[test]
fn stopping_the_gateway_removes_the_status_file() {
    let (_a, _b, mut gateway) = two_members(
        Reply::plain(200, b"{}".to_vec()),
        Reply::plain(200, b"{}".to_vec()),
    );
    let home = gateway.data_home().to_path_buf();
    let path = status_path(&home);
    assert!(path.exists());

    gateway.stop();

    assert!(!path.exists());
    assert!(home.exists());
}

#[test]
fn the_status_file_is_rewritten_while_no_request_arrives() {
    let fake = Fake::start(|_| Reply::plain(200, b"{}".to_vec()));
    let config = config(
        "127.0.0.1:0",
        vec![upstream_named(
            "a",
            Api::Messages,
            &fake,
            KeyHeader::XApiKey,
        )],
        vec![group("g", Api::Messages, &[("a", "m-a")])],
    );
    let limits = Limits {
        status_every: Duration::from_millis(100),
        ..Limits::default()
    };
    let gateway = Gateway::start_with(config, keys_for(&[("a", "key-a")]), limits);

    let first = read_status(gateway.data_home()).unwrap().updated_at;
    let mut later = first;
    wait_for(|| {
        if let Some(status) = read_status(gateway.data_home()) {
            later = status.updated_at;
        }
        later > first
    });

    assert!(later > first);
}
