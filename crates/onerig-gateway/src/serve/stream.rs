//! Following an upstream's streamed answer back to the harness (design
//! section 4.3): holding back until the first event, then copying the rest
//! and ending a stream that stops early.

use std::io::{Read, Write};

use crate::config::Api;
use crate::reply::refusal;
use crate::route::Shape;
use crate::sse;

use super::refuse;

/// How a streamed answer ended (design section 4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEnd {
    Streamed,
    EndedEarly,
    FirstEventError(String),
    NoFirstEvent,
    HarnessGone,
}

/// The word the log line shows for how an answer ended.
pub(super) fn end_word(end: Option<&StreamEnd>) -> String {
    match end {
        None => "passed on".to_string(),
        Some(StreamEnd::Streamed) => "streamed".to_string(),
        Some(StreamEnd::EndedEarly) => "ended early".to_string(),
        Some(StreamEnd::FirstEventError(kind)) => format!("first event error {kind}"),
        Some(StreamEnd::NoFirstEvent) => "no first event".to_string(),
        Some(StreamEnd::HarnessGone) => "harness gone".to_string(),
    }
}

/// The bytes kept while waiting for the first event that is not a ping.
pub(super) const HOLD_LIMIT: usize = 64 * 1024;

/// What holding the first event found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// A first event that is not a ping arrived, with every byte read so far.
    Event(Vec<u8>),
    /// 64 KiB arrived without such an event; go on as if it had.
    Full(Vec<u8>),
    /// The body ended or failed before such an event.
    Ended,
}

/// Holds the upstream's bytes until the first non-ping event, 64 KiB or the
/// end; writes the head and that event, then copies the rest (4.3).
pub(super) fn stream_back(
    request: tiny_http::Request,
    response: &mut ureq::http::Response<ureq::Body>,
    status: u16,
    headers: &[(String, String)],
    api: Api,
    upstream: &str,
    shape: Shape,
) -> (u16, StreamEnd) {
    let mut reader = response.body_mut().as_reader();
    match hold_first(&mut reader) {
        Held::Ended => {
            let early = refusal(
                502,
                format!("onerig-gateway: the stream from {upstream} ended before its first event"),
            );
            refuse(request, shape, &early);
            (502, StreamEnd::NoFirstEvent)
        }
        Held::Event(held) => {
            let first_error = held_error(api, &held);
            let end = relay(request, &mut reader, status, headers, api, upstream, &held);
            (status, stream_end(first_error, end))
        }
        Held::Full(held) => {
            let end = relay(request, &mut reader, status, headers, api, upstream, &held);
            (status, end)
        }
    }
}

/// Reads until `held` has a complete event that is not a ping.
pub(super) fn hold_first(reader: &mut impl Read) -> Held {
    let mut held = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Held::Ended,
            Ok(read) => {
                held.extend_from_slice(&buffer[..read]);
                if first_event(&held).is_some() {
                    return Held::Event(held);
                }
                if held.len() >= HOLD_LIMIT {
                    return Held::Full(held);
                }
            }
            Err(_) => return Held::Ended,
        }
    }
}

/// The first complete event in `held` that is not a ping.
fn first_event(held: &[u8]) -> Option<sse::Event> {
    let mut offset = 0;
    while let Some(end) = sse::event_end(&held[offset..]) {
        let event = sse::parse(&held[offset..offset + end]);
        offset += end;
        if !sse::is_ping(&event) {
            return Some(event);
        }
    }
    None
}

/// The error kind of the first non-ping event in `held`, if it is one.
pub(crate) fn held_error(api: Api, held: &[u8]) -> Option<String> {
    first_event(held).and_then(|event| sse::error_kind(api, &event))
}

/// A first event that is an error outranks whatever the rest of the stream
/// did until the next slice fails over instead (4.3, step 3).
pub(crate) fn stream_end(first_error: Option<String>, end: StreamEnd) -> StreamEnd {
    match first_error {
        Some(kind) => StreamEnd::FirstEventError(kind),
        None => end,
    }
}

/// Writes the head, `held` and then the rest as it arrives; an upstream that
/// stops before its final event gets the API's ending event first (4.3).
fn relay(
    request: tiny_http::Request,
    reader: &mut impl Read,
    status: u16,
    headers: &[(String, String)],
    api: Api,
    upstream: &str,
    held: &[u8],
) -> StreamEnd {
    let mut writer = request.into_writer();
    if write_head(&mut writer, status, headers, None).is_err() {
        return StreamEnd::HarnessGone;
    }
    let mut tracker = sse::Tracker::new(api);
    if !held.is_empty() && write_chunk(&mut writer, held).is_err() {
        return StreamEnd::HarnessGone;
    }
    tracker.feed(held);
    let end = copy_rest(&mut writer, reader, api, upstream, &mut tracker);
    if end == StreamEnd::HarnessGone || end_chunks(&mut writer).is_err() {
        return StreamEnd::HarnessGone;
    }
    end
}

pub(super) fn copy_rest(
    writer: &mut impl Write,
    reader: &mut impl Read,
    api: Api,
    upstream: &str,
    tracker: &mut sse::Tracker,
) -> StreamEnd {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(read) if read > 0 => read,
            _ => return finish_stream(writer, api, upstream, tracker),
        };
        tracker.feed(&buffer[..read]);
        if write_chunk(writer, &buffer[..read]).is_err() {
            return StreamEnd::HarnessGone;
        }
    }
}

/// The body ended or the read failed: `Streamed` when the API's last event
/// went by, else the API's ending event first (4.3).
fn finish_stream(
    writer: &mut impl Write,
    api: Api,
    upstream: &str,
    tracker: &sse::Tracker,
) -> StreamEnd {
    if tracker.saw_final() {
        return StreamEnd::Streamed;
    }
    write_ending(writer, api, upstream)
}

fn write_ending(writer: &mut impl Write, api: Api, upstream: &str) -> StreamEnd {
    if write_chunk(writer, &sse::ending(api, upstream)).is_err() {
        StreamEnd::HarnessGone
    } else {
        StreamEnd::EndedEarly
    }
}

/// The status line and the headers of a response; `content_length` chooses
/// a length or a chunked body.
pub(super) fn write_head(
    writer: &mut impl Write,
    status: u16,
    headers: &[(String, String)],
    content_length: Option<usize>,
) -> std::io::Result<()> {
    let reason = tiny_http::StatusCode(status).default_reason_phrase();
    write!(writer, "HTTP/1.1 {status} {reason}\r\n")?;
    for (name, value) in headers {
        write!(writer, "{name}: {value}\r\n")?;
    }
    match content_length {
        Some(length) => write!(writer, "content-length: {length}\r\n")?,
        None => writer.write_all(b"transfer-encoding: chunked\r\n")?,
    }
    writer.write_all(b"\r\n")
}

/// One chunk of a chunked body, flushed at once.
pub(super) fn write_chunk(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write!(writer, "{:x}\r\n", bytes.len())?;
    writer.write_all(bytes)?;
    writer.write_all(b"\r\n")?;
    writer.flush()
}

/// The terminator of a chunked body.
pub(super) fn end_chunks(writer: &mut impl Write) -> std::io::Result<()> {
    writer.write_all(b"0\r\n\r\n")?;
    writer.flush()
}
