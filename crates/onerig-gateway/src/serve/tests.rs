//! Unit tests of `serve`: the agent, the log word, the first-event hold,
//! the stream endings and the time cap on trying members (design section
//! 4.3).

use super::stream::*;
use super::*;
use crate::config::{Api, KeyHeader};
use crate::sse;
use std::io::{Cursor, Read};
use std::time::{Duration, Instant};

fn upstream(proxy: Proxy) -> Upstream {
    Upstream {
        name: "u1".into(),
        api: Api::Messages,
        url: "https://example.com".into(),
        key_env: None,
        key_header: KeyHeader::XApiKey,
        vendor: "example.com".into(),
        proxy,
    }
}

#[test]
fn no_proxy_gives_an_agent_with_no_proxy() {
    let agent = agent_for(&upstream(Proxy::None), &Limits::default()).unwrap();

    assert!(agent.config().proxy().is_none());
}

#[test]
fn a_bad_proxy_url_is_an_error_naming_the_upstream() {
    let error = agent_for(
        &upstream(Proxy::Url("not a url".into())),
        &Limits::default(),
    )
    .unwrap_err();

    assert!(error.to_string().contains("u1"), "{error}");
}

#[test]
fn a_head_with_a_length_is_status_then_headers_then_content_length() {
    let mut out = Vec::new();
    write_head(
        &mut out,
        400,
        &[("content-type".into(), "application/json".into())],
        Some(5),
    )
    .unwrap();

    assert_eq!(
        String::from_utf8(out).unwrap(),
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 5\r\n\r\n"
    );
}

#[test]
fn a_head_without_a_length_is_chunked() {
    let mut out = Vec::new();
    write_head(&mut out, 200, &[], None).unwrap();

    assert_eq!(
        String::from_utf8(out).unwrap(),
        "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n"
    );
}

#[test]
fn a_chunk_is_its_length_in_hex_then_the_bytes() {
    let mut out = Vec::new();
    write_chunk(&mut out, b"hello").unwrap();

    assert_eq!(out, b"5\r\nhello\r\n");
}

#[test]
fn an_empty_chunk_writes_nothing() {
    let mut out = Vec::new();

    write_chunk(&mut out, b"").unwrap();

    assert!(out.is_empty());
}

#[test]
fn the_end_of_chunks_is_zero_and_an_empty_line() {
    let mut out = Vec::new();
    end_chunks(&mut out).unwrap();

    assert_eq!(out, b"0\r\n\r\n");
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn written_config(port: u16) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gateway.toml");
    std::fs::write(
        &path,
        format!(
            r#"listen = "127.0.0.1:{port}"

[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"
key_env = "A_KEY"

[groups.g]
api = "messages"
members = [{{ upstream = "a", model = "m" }}]
"#
        ),
    )
    .unwrap();
    (dir, path)
}

#[test]
fn launch_without_a_path_is_two() {
    let (code, _) = launch(None, None, |_| None).err().unwrap();

    assert_eq!(code, 2);
}

#[test]
fn launch_on_a_missing_file_is_two() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("missing.toml");

    let (code, _) = launch(Some(path), Some(home.path().to_path_buf()), |_| None)
        .err()
        .unwrap();

    assert_eq!(code, 2);
}

#[test]
fn launch_without_a_data_home_is_two() {
    let (_dir, path) = written_config(free_port());

    let (code, _) = launch(Some(path), None, |_| None).err().unwrap();

    assert_eq!(code, 2);
}

#[test]
fn launch_prints_the_listening_line_and_the_groups() {
    let (_config_dir, path) = written_config(free_port());
    let home = tempfile::tempdir().unwrap();

    let launched = launch(Some(path), Some(home.path().to_path_buf()), |name| {
        (name == "A_KEY").then(|| "secret".to_string())
    })
    .unwrap();

    assert!(
        launched.lines[0].starts_with("onerig-gateway listening on http://127.0.0.1:"),
        "{}",
        launched.lines[0]
    );
    assert!(launched.lines.iter().any(|line| line == "g (messages): a"));
    assert!(launched.warnings.is_empty());
    launched.running.stop();
}

#[test]
fn launch_on_a_taken_port_is_one() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (_config_dir, path) = written_config(port);
    let home = tempfile::tempdir().unwrap();

    let (code, message) = launch(Some(path), Some(home.path().to_path_buf()), |_| None)
        .err()
        .unwrap();

    assert_eq!(code, 1);
    assert!(message.starts_with("cannot listen on"), "{message}");
}

fn empty_config() -> GatewayConfig {
    GatewayConfig {
        listen: "127.0.0.1:0".into(),
        upstreams: BTreeMap::new(),
        groups: BTreeMap::new(),
    }
}

fn no_keys() -> Keys {
    Keys {
        by_env: BTreeMap::new(),
        disabled: Vec::new(),
    }
}

#[test]
fn a_start_whose_status_thread_cannot_start_leaves_no_status_file() {
    let home = tempfile::tempdir().unwrap();

    let error = start_spawning(
        empty_config(),
        no_keys(),
        home.path(),
        Limits::default(),
        |name, work| {
            if name == "onerig-gateway-status" {
                Err(std::io::Error::other("no thread"))
            } else {
                spawn_named(name, work)
            }
        },
    )
    .err()
    .unwrap();

    assert_eq!(error.to_string(), "no thread");
    assert!(!onerig_core::gateway::status_path(home.path()).exists());
}

#[test]
fn a_start_whose_accept_thread_cannot_start_stops_the_status_thread() {
    let home = tempfile::tempdir().unwrap();
    let limits = Limits {
        status_every: Duration::from_millis(10),
        ..Limits::default()
    };

    let error = start_spawning(
        empty_config(),
        no_keys(),
        home.path(),
        limits,
        |name, work| {
            if name == "onerig-gateway-accept" {
                Err(std::io::Error::other("no thread"))
            } else {
                spawn_named(name, work)
            }
        },
    )
    .err()
    .unwrap();

    assert_eq!(error.to_string(), "no thread");
    let status = onerig_core::gateway::status_path(home.path());
    assert!(!status.exists());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!status.exists());
}

#[test]
fn finish_prints_an_error_and_gives_its_code_without_waiting() {
    let code = finish(Err((2, "x".to_string())), |_| {
        panic!("the wait must not run")
    });

    assert_eq!(code, 2);
}

#[test]
fn finish_prints_a_launched_server_and_gives_the_wait_code() {
    let (_config_dir, path) = written_config(free_port());
    let home = tempfile::tempdir().unwrap();
    let launched = launch(Some(path), Some(home.path().to_path_buf()), |_| None).unwrap();

    assert_eq!(launched.warnings.len(), 1);

    let code = finish(Ok(launched), |running| {
        running.stop();
        7
    });

    assert_eq!(code, 7);
}

#[test]
fn a_first_error_event_names_the_error() {
    let error = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n";
    let after_a_ping =
        b": keep-alive\n\nmessage_start\n\nevent: error\ndata: {\"error\":{\"type\":\"api_error\"}}\n\n";

    assert_eq!(
        held_error(Api::Messages, error),
        Some("overloaded_error".to_string())
    );
    assert_eq!(
        held_error(Api::Messages, after_a_ping),
        Some("api_error".to_string())
    );
}

#[test]
fn a_normal_first_event_is_no_error() {
    let held = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n";

    assert_eq!(held_error(Api::Messages, held), None);
}

#[test]
fn the_log_word_says_how_each_answer_ended() {
    assert_eq!(end_word(&StreamEnd::Streamed), "streamed");
    assert_eq!(end_word(&StreamEnd::EndedEarly), "ended early");
    assert_eq!(end_word(&StreamEnd::HarnessGone), "harness gone");
    assert_eq!(failover::word(&failover::Ending::PassedOn), "passed on");
    assert_eq!(failover::word(&failover::Ending::GroupOut), "group out");
    assert_eq!(
        failover::word(&failover::Ending::Stream(StreamEnd::EndedEarly)),
        "ended early"
    );
}

/// A `ChunkReader` that gives the scripted results in order, then `Eof`.
struct Scripted {
    steps: std::vec::IntoIter<Chunk>,
}

impl Scripted {
    fn new(steps: Vec<Result<Vec<u8>, std::io::ErrorKind>>) -> Self {
        let chunks = steps
            .into_iter()
            .map(|step| match step {
                Ok(bytes) => Chunk::Bytes(bytes),
                Err(_) => Chunk::Error,
            })
            .collect();
        Self::from_chunks(chunks)
    }

    fn from_chunks(chunks: Vec<Chunk>) -> Self {
        Self {
            steps: chunks.into_iter(),
        }
    }
}

impl ChunkReader for Scripted {
    fn read_chunk(&mut self, _timeout: Duration) -> Chunk {
        self.steps.next().unwrap_or(Chunk::Eof)
    }
}

/// A `ChunkReader` over a `Cursor` that reads 16 KiB pieces.
struct CursorReader(Cursor<Vec<u8>>);

impl ChunkReader for CursorReader {
    fn read_chunk(&mut self, _timeout: Duration) -> Chunk {
        let mut buffer = [0u8; 16 * 1024];
        match self.0.read(&mut buffer) {
            Ok(0) => Chunk::Eof,
            Ok(read) => Chunk::Bytes(buffer[..read].to_vec()),
            Err(_) => Chunk::Error,
        }
    }
}

fn test_watch() -> StreamWatch {
    StreamWatch::new(
        Duration::from_secs(10),
        Duration::from_secs(10),
        Instant::now(),
    )
}

/// Copies `steps` through `copy_rest`, giving the end and the bytes written.
fn copied(steps: Vec<Result<Vec<u8>, std::io::ErrorKind>>) -> (StreamEnd, Vec<u8>) {
    let mut reader = Scripted::new(steps);
    let mut writer = Vec::new();
    let mut tracker = sse::Tracker::new(Api::Messages);
    let mut watch = test_watch();
    let end = copy_rest(
        &mut writer,
        &mut reader,
        Api::Messages,
        "a",
        &mut tracker,
        &mut watch,
    );
    (end, writer)
}

/// `copied` on a stream that sends `event` and then fails to read.
fn copied_then_reset(event: &[u8]) -> (StreamEnd, Vec<u8>) {
    copied(vec![
        Ok(event.to_vec()),
        Err(std::io::ErrorKind::ConnectionReset),
    ])
}

/// A `Write` whose every write and flush fails as a broken pipe.
struct Broken;

impl std::io::Write for Broken {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone"))
    }
}

fn chunk(bytes: &[u8]) -> Vec<u8> {
    let mut out = format!("{:x}\r\n", bytes.len()).into_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out
}

fn chunked_event(event: &[u8]) -> Vec<u8> {
    let mut out = chunk(event);
    out.extend_from_slice(&chunk(&sse::ending(Api::Messages, "a")));
    out
}

#[test]
fn copy_rest_after_a_read_error_is_streamed_only_after_the_last_event() {
    let last = b"event: message_stop\ndata: {}\n\n".to_vec();
    let ordinary = b"event: message_start\ndata: {}\n\n".to_vec();

    assert_eq!(
        copied_then_reset(&last),
        (StreamEnd::Streamed, chunk(&last))
    );
    assert_eq!(
        copied_then_reset(&ordinary),
        (StreamEnd::EndedEarly, chunked_event(&ordinary))
    );
}

#[test]
fn copy_rest_with_a_one_byte_first_read_is_streamed() {
    let first = b"e".to_vec();
    let rest = b"vent: message_stop\ndata: {}\n\n".to_vec();

    let (end, writer) = copied(vec![Ok(first.clone()), Ok(rest.clone())]);

    let mut expected = chunk(&first);
    expected.extend_from_slice(&chunk(&rest));
    assert_eq!(end, StreamEnd::Streamed);
    assert_eq!(writer, expected);
}

#[test]
fn copy_rest_after_an_ordinary_event_and_a_body_end_ends_early() {
    let event = b"event: message_start\ndata: {}\n\n".to_vec();

    let (end, writer) = copied(vec![Ok(event.clone())]);

    assert_eq!(end, StreamEnd::EndedEarly);
    assert_eq!(writer, chunked_event(&event));
}

#[test]
fn hold_first_reaches_the_limit_without_an_event() {
    let bytes = vec![b'x'; HOLD_LIMIT];
    let mut reader = CursorReader(Cursor::new(bytes.clone()));
    let mut watch = test_watch();

    assert_eq!(
        hold_first(&mut reader, Api::Messages, &mut watch),
        Held::Full(bytes)
    );
}

#[test]
fn hold_first_that_ends_below_the_limit_is_ended() {
    let bytes = vec![b'x'; HOLD_LIMIT - 1];
    let mut reader = CursorReader(Cursor::new(bytes));
    let mut watch = test_watch();

    assert_eq!(
        hold_first(&mut reader, Api::Messages, &mut watch),
        Held::Ended
    );
}

#[test]
fn hold_first_skips_a_ping_and_keeps_every_byte() {
    let bytes = b": ping\n\nevent: message_start\ndata: {}\n\n".to_vec();
    let mut reader = CursorReader(Cursor::new(bytes.clone()));
    let mut watch = test_watch();

    assert_eq!(
        hold_first(&mut reader, Api::Messages, &mut watch),
        Held::Event(bytes)
    );
}

#[test]
fn copy_rest_that_ends_early_is_ended_early_even_when_the_harness_is_gone() {
    let mut reader = Scripted::new(vec![]);
    let mut writer = Broken;
    let mut tracker = sse::Tracker::new(Api::Messages);
    let mut watch = test_watch();

    let end = copy_rest(
        &mut writer,
        &mut reader,
        Api::Messages,
        "a",
        &mut tracker,
        &mut watch,
    );

    assert_eq!(end, StreamEnd::EndedEarly);
}

#[test]
fn copy_rest_keeps_an_error_it_read_when_the_harness_is_gone() {
    let error =
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"
            .to_vec();
    let mut reader = Scripted::new(vec![Ok(error)]);
    let mut writer = Broken;
    let mut tracker = sse::Tracker::new(Api::Messages);
    let mut watch = test_watch();

    let end = copy_rest(
        &mut writer,
        &mut reader,
        Api::Messages,
        "a",
        &mut tracker,
        &mut watch,
    );

    assert_eq!(end, StreamEnd::HarnessGone);
    assert_eq!(tracker.error(), Some("overloaded_error"));
}

#[test]
fn keepalives_do_not_reset_idle_deadline() {
    let start = Instant::now();
    let idle = Duration::from_secs(300);
    let mut watch = StreamWatch::new(idle, idle, start);
    watch.on_chunk(
        sse::Feed {
            progress: true,
            keepalive: false,
        },
        start,
    );
    watch.on_chunk(
        sse::Feed {
            progress: false,
            keepalive: true,
        },
        start + Duration::from_secs(50),
    );

    assert_eq!(watch.next_deadline(), start + idle);
}

#[test]
fn dead_socket_activates_only_after_keepalive_and_is_capped_at_idle() {
    let start = Instant::now();
    let mut watch = StreamWatch::new(Duration::from_secs(300), Duration::from_secs(60), start);
    assert_eq!(watch.next_deadline(), start + Duration::from_secs(300));
    watch.on_chunk(
        sse::Feed {
            progress: false,
            keepalive: true,
        },
        start + Duration::from_secs(40),
    );
    assert_eq!(watch.next_deadline(), start + Duration::from_secs(100));

    let idle = Duration::from_secs(30);
    let mut capped = StreamWatch::new(idle, Duration::from_secs(60), start);
    capped.on_chunk(
        sse::Feed {
            progress: false,
            keepalive: true,
        },
        start + Duration::from_secs(10),
    );
    assert_eq!(capped.next_deadline(), start + idle);
}

#[test]
fn progress_resets_idle_even_after_keepalive() {
    let start = Instant::now();
    let idle = Duration::from_secs(300);
    let mut watch = StreamWatch::new(idle, idle, start);
    watch.on_chunk(
        sse::Feed {
            progress: false,
            keepalive: true,
        },
        start + Duration::from_secs(50),
    );
    assert_eq!(watch.next_deadline(), start + idle);

    let later = start + Duration::from_secs(100);
    watch.on_chunk(
        sse::Feed {
            progress: true,
            keepalive: false,
        },
        later,
    );
    assert_eq!(watch.next_deadline(), later + idle);
}

#[test]
fn remaining_returns_none_at_exact_deadline() {
    let start = Instant::now();
    let watch = StreamWatch::new(Duration::from_secs(10), Duration::from_secs(5), start);

    assert_eq!(
        watch.remaining(start + Duration::from_secs(9)),
        Some(Duration::from_secs(1))
    );
    assert_eq!(watch.remaining(start + Duration::from_secs(10)), None);
    assert_eq!(watch.remaining(start + Duration::from_secs(11)), None);
}

#[test]
fn hold_first_and_copy_rest_stop_on_chunk_timeout() {
    let mut reader = Scripted::from_chunks(vec![Chunk::TimedOut]);
    let mut watch = test_watch();
    assert_eq!(
        hold_first(&mut reader, Api::Messages, &mut watch),
        Held::Ended
    );

    let mut reader = Scripted::from_chunks(vec![Chunk::TimedOut]);
    let mut writer = Vec::new();
    let mut tracker = sse::Tracker::new(Api::Messages);
    let mut watch = test_watch();
    let end = copy_rest(
        &mut writer,
        &mut reader,
        Api::Messages,
        "a",
        &mut tracker,
        &mut watch,
    );

    assert_eq!(end, StreamEnd::EndedEarly);
    assert_eq!(writer, chunk(&sse::ending(Api::Messages, "a")));
}

#[test]
fn threaded_reader_returns_eof_without_sending_empty_chunks() {
    let mut reader = ThreadedReader::spawn(Cursor::new(Vec::<u8>::new()));

    assert!(matches!(
        reader.read_chunk(Duration::from_secs(1)),
        Chunk::Eof
    ));
}

#[test]
fn the_first_member_is_tried_even_after_the_deadline() {
    let deadline = Instant::now();

    assert!(!failover::expired(
        0,
        deadline,
        deadline + Duration::from_secs(1)
    ));
}

#[test]
fn a_later_member_is_not_tried_once_the_deadline_is_reached() {
    let deadline = Instant::now();

    assert!(failover::expired(1, deadline, deadline));
}

#[test]
fn a_later_member_is_tried_before_the_deadline() {
    let deadline = Instant::now() + Duration::from_secs(1);

    assert!(!failover::expired(
        1,
        deadline,
        deadline - Duration::from_millis(1)
    ));
}

#[test]
fn waiting_for_a_quit_returns_once_the_flag_is_set() {
    let quit = Halt::new();
    quit.quit_flag().store(true, Ordering::Relaxed);

    wait_until_set(&quit);
}
