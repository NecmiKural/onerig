//! Following an upstream's streamed answer back to the harness (design
//! section 4.3): holding back until the first event, then copying the rest
//! and ending a stream that stops early.

use std::io::{Read, Write};

use crate::config::Api;
use crate::sse;

/// How a streamed answer ended (design section 4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEnd {
    Streamed,
    EndedEarly,
    HarnessGone,
}

/// The word the log line shows for how a stream ended.
pub(super) fn end_word(end: &StreamEnd) -> &'static str {
    match end {
        StreamEnd::Streamed => "streamed",
        StreamEnd::EndedEarly => "ended early",
        StreamEnd::HarnessGone => "harness gone",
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
pub(super) fn held_error(api: Api, held: &[u8]) -> Option<String> {
    first_event(held).and_then(|event| sse::error_kind(api, &event))
}

/// What a streamed answer is: its status and headers and the upstream that
/// sent them.
pub(super) struct Head<'a> {
    pub status: u16,
    pub headers: &'a [(String, String)],
    pub api: Api,
    pub upstream: &'a str,
}

/// Writes the head, `held` and then the rest as it arrives; an upstream that
/// stops before its final event gets the API's ending event first (4.3).
/// `finished` gets how the stream ended and the kind of the first error event
/// before the terminator is written, so what the end says is in place before
/// the harness can send its next request. `finished` also runs when the
/// harness went away, so what the upstream did (an error event it sent, an
/// early end) is still applied.
pub(super) fn relay(
    request: tiny_http::Request,
    reader: &mut impl Read,
    head: Head<'_>,
    held: &[u8],
    finished: impl FnOnce(&StreamEnd, Option<&str>),
) -> StreamEnd {
    let Head {
        status,
        headers,
        api,
        upstream,
    } = head;
    let mut writer = request.into_writer();
    let mut tracker = sse::Tracker::new(api);
    tracker.feed(held);
    let end = match write_start(&mut writer, status, headers, held) {
        Ok(()) => copy_rest(&mut writer, reader, api, upstream, &mut tracker),
        Err(_) => StreamEnd::HarnessGone,
    };
    finished(&end, tracker.error());
    if end == StreamEnd::HarnessGone {
        return StreamEnd::HarnessGone;
    }
    if end_chunks(&mut writer).is_err() {
        return StreamEnd::HarnessGone;
    }
    end
}

/// The head and the held bytes as the first chunk of the body.
fn write_start(
    writer: &mut impl Write,
    status: u16,
    headers: &[(String, String)],
    held: &[u8],
) -> std::io::Result<()> {
    write_head(writer, status, headers, None)?;
    write_chunk(writer, held)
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
/// went by, else the API's ending event is written and it is `EndedEarly`.
/// A write error is ignored: the upstream ended early whether or not the
/// harness is still there, and relay reports `HarnessGone` when the
/// terminator write fails.
fn finish_stream(
    writer: &mut impl Write,
    api: Api,
    upstream: &str,
    tracker: &sse::Tracker,
) -> StreamEnd {
    if tracker.saw_final() {
        return StreamEnd::Streamed;
    }
    let _ = write_chunk(writer, &sse::ending(api, upstream));
    StreamEnd::EndedEarly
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

/// A whole answer with its length (design section 4.3: a non-streamed
/// answer is read whole and sent with its length).
pub(super) fn write_whole(
    request: tiny_http::Request,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) {
    let mut writer = request.into_writer();
    if write_head(&mut writer, status, headers, Some(body.len())).is_ok() {
        let _ = writer.write_all(body);
        let _ = writer.flush();
    }
}

/// One chunk of a chunked body, flushed at once; an empty chunk writes
/// nothing because it would be the terminator.
pub(super) fn write_chunk(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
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
