//! The `serve` command: the loopback server and passing a request on
//! (design sections 4.3, 5 and 7).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::body;
use crate::config::{self, Api, GatewayConfig, Group, Keys, Member, Proxy, Upstream};
use crate::reply::{self, Refusal, refusal};
use crate::route::{self, Endpoint, Shape};
use crate::sse;
use crate::upstream::upstream_headers;

/// The headers an upstream's answer may pass back to the harness.
const PASSED_RESPONSE: [&str; 5] = [
    "content-type",
    "request-id",
    "x-request-id",
    "retry-after",
    "x-should-retry",
];

/// The time limits and caps of one server.
#[derive(Debug, Clone)]
pub struct Limits {
    pub connect: Duration,
    pub headers: Duration,
    pub idle: Duration,
    pub max_body: usize,
    pub max_requests: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            headers: Duration::from_secs(90),
            idle: Duration::from_secs(300),
            max_body: crate::admit::MAX_BODY,
            max_requests: 32,
        }
    }
}

/// A server that is listening and taking requests.
pub struct Running {
    pub listen: String,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    /// Stops accepting requests, then waits for the accept thread.
    pub fn stop(mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Shared {
    config: GatewayConfig,
    keys: Keys,
    token: String,
    listen: String,
    limits: Limits,
    agents: BTreeMap<String, ureq::Agent>,
    in_flight: AtomicUsize,
}

struct InFlight<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Makes the token, one agent per upstream, binds the listen address and
/// starts accepting requests.
pub fn start(
    config: GatewayConfig,
    keys: Keys,
    data_home: &Path,
    limits: Limits,
) -> std::io::Result<Running> {
    let token = crate::token::ensure_token(data_home)?;
    let mut agents = BTreeMap::new();
    for (name, upstream) in &config.upstreams {
        agents.insert(name.clone(), agent_for(upstream, &limits)?);
    }

    let server = tiny_http::Server::http(config.listen.as_str()).map_err(|error| {
        std::io::Error::other(format!("cannot listen on {}: {error}", config.listen))
    })?;
    let Some(address) = server.server_addr().to_ip() else {
        return Err(std::io::Error::other(format!(
            "cannot listen on {}: not a TCP address",
            config.listen
        )));
    };
    let listen = address.to_string();
    onerig_core::gateway::write_endpoint(data_home, &listen)?;

    let shared = Arc::new(Shared {
        config,
        keys,
        token,
        listen: listen.clone(),
        limits,
        agents,
        in_flight: AtomicUsize::new(0),
    });
    let server = Arc::new(server);
    let accepting = Arc::clone(&server);
    let thread = std::thread::Builder::new()
        .name("onerig-gateway-accept".into())
        .spawn(move || {
            while let Ok(request) = accepting.recv() {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || handle(shared, request));
            }
        })?;
    Ok(Running {
        listen,
        server,
        thread: Some(thread),
    })
}

/// Everything `serve` does before it waits: the running server and the
/// lines to print.
pub struct Launched {
    pub running: Running,
    pub warnings: Vec<String>,
    pub lines: Vec<String>,
}

/// Loads the file, reads the keys and starts the server.
pub fn launch(
    given: Option<PathBuf>,
    data_home: Option<PathBuf>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Launched, (u8, String)> {
    let Some(path) = given.or_else(config::default_path) else {
        return Err((2, "set HOME or pass --config".to_string()));
    };
    let config = config::load(&path).map_err(|error| (2, error.to_string()))?;
    let Some(data_home) = data_home else {
        return Err((2, "set HOME or XDG_DATA_HOME".to_string()));
    };
    let keys = config::read_keys(&config, env);
    let warnings = keys.disabled.clone();
    let mut lines = group_lines(&config);
    let running = start(config, keys, &data_home, Limits::default())
        .map_err(|error| (1, error.to_string()))?;
    lines.insert(
        0,
        format!("onerig-gateway listening on http://{}", running.listen),
    );
    Ok(Launched {
        running,
        warnings,
        lines,
    })
}

/// The `serve` subcommand: launches the server, prints its lines and waits.
pub fn command(given: Option<PathBuf>) -> u8 {
    finish(
        launch(given, onerig_core::worktree::env_data_home(), |name| {
            std::env::var(name).ok()
        }),
        |running| wait_forever(running),
    )
}

/// Prints what `launch` gave and waits (Ok), or prints the error and gives
/// its code (Err).
fn finish(started: Result<Launched, (u8, String)>, wait: impl FnOnce(Running) -> u8) -> u8 {
    match started {
        Ok(launched) => {
            print(&launched);
            wait(launched.running)
        }
        Err((code, message)) => {
            eprintln!("{message}");
            code
        }
    }
}

fn print(launched: &Launched) {
    for warning in &launched.warnings {
        eprintln!("{warning}");
    }
    for line in &launched.lines {
        println!("{line}");
    }
}

fn wait_forever(_running: Running) -> ! {
    loop {
        std::thread::park();
    }
}

fn group_lines(config: &GatewayConfig) -> Vec<String> {
    config
        .groups
        .iter()
        .map(|(name, group)| {
            let members: Vec<&str> = group
                .members
                .iter()
                .map(|member| member.upstream.as_str())
                .collect();
            format!("{name} ({}): {}", group.api.name(), members.join(", "))
        })
        .collect()
}

fn agent_for(upstream: &Upstream, limits: &Limits) -> std::io::Result<ureq::Agent> {
    let proxy = match &upstream.proxy {
        Proxy::None => None,
        Proxy::Env => ureq::Proxy::try_from_env(),
        Proxy::Url(url) => Some(ureq::Proxy::new(url).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("upstream {}: {error}", upstream.name),
            )
        })?),
    };
    Ok(ureq::Agent::config_builder()
        .timeout_connect(Some(limits.connect))
        .timeout_recv_response(Some(limits.headers))
        .timeout_per_read(Some(limits.idle))
        .max_redirects(0) // a 3xx goes back to the harness as it is
        .http_status_as_error(false)
        .proxy(proxy)
        .build()
        .into())
}

fn handle(shared: Arc<Shared>, request: tiny_http::Request) {
    let started = Instant::now();
    let (status, group, upstream, end) = serve_request(&shared, request);
    println!(
        "{} UTC {group} {upstream} {status} {} {}ms",
        utc_time(),
        end_word(end.as_ref()),
        started.elapsed().as_millis()
    );
}

/// What a request is once it has passed every check: ready to go to a member.
struct Inbound<'a> {
    endpoint: Endpoint,
    shape: Shape,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    model: std::ops::Range<usize>,
    group: &'a Group,
    _slot: InFlight<'a>,
}

fn serve_request(
    shared: &Shared,
    mut request: tiny_http::Request,
) -> (u16, String, String, Option<StreamEnd>) {
    let inbound = match accept(shared, &mut request) {
        Ok(inbound) => inbound,
        Err((shape, refusal)) => {
            let status = refusal.status;
            refuse(request, shape, &refusal);
            return (status, "-".into(), "-".into(), None);
        }
    };
    let Some((member, upstream, key)) = first_keyed_member(shared, inbound.group) else {
        let no_member = refusal(
            429,
            format!(
                "onerig-gateway: group {} has no member with a key",
                inbound.group.name
            ),
        );
        refuse(request, inbound.shape, &no_member);
        return (429, inbound.group.name.clone(), "-".into(), None);
    };
    let response = match send(shared, &inbound, member, upstream, key) {
        Ok(response) => response,
        Err(refusal) => {
            let status = refusal.status;
            refuse(request, inbound.shape, &refusal);
            return (
                status,
                inbound.group.name.clone(),
                upstream.name.clone(),
                None,
            );
        }
    };
    let shape = inbound.endpoint.shape();
    let (status, end) = pass_back(
        request,
        response,
        shape,
        inbound.endpoint.api(),
        upstream,
        &shared.limits,
    );
    (
        status,
        inbound.group.name.clone(),
        upstream.name.clone(),
        end,
    )
}

fn accept<'a>(
    shared: &'a Shared,
    request: &mut tiny_http::Request,
) -> Result<Inbound<'a>, (Shape, Refusal)> {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let matched = route::route(&method, &url);
    let shape = matched.map_or(Shape::OpenAi, Endpoint::shape);
    let headers = lowercased_headers(request);
    let length = admit_or(shared, &headers, shape)?;
    let endpoint =
        matched.ok_or_else(|| (shape, refusal(404, "onerig-gateway: no such endpoint")))?;
    let slot = take_slot(shared, shape)?;
    let body = read_body(request, length).map_err(|_| {
        (
            shape,
            refusal(400, "onerig-gateway: cannot read the request body"),
        )
    })?;
    let (group_name, model) =
        body::find_model(&body).map_err(|error| (shape, refusal(400, error.to_string())))?;
    let group = route::find_group(&shared.config, endpoint, &group_name).map_err(|r| (shape, r))?;
    Ok(Inbound {
        endpoint,
        shape,
        url,
        headers,
        body,
        model,
        group,
        _slot: slot,
    })
}

fn first_keyed_member<'a>(
    shared: &'a Shared,
    group: &'a Group,
) -> Option<(&'a Member, &'a Upstream, Option<&'a str>)> {
    for member in &group.members {
        let Some(upstream) = shared.config.upstreams.get(&member.upstream) else {
            continue;
        };
        let key = match upstream.key_env.as_deref() {
            None => None,
            Some(variable) => match shared.keys.by_env.get(variable) {
                Some(key) => Some(key.as_str()),
                None => continue,
            },
        };
        return Some((member, upstream, key));
    }
    None
}

fn send(
    shared: &Shared,
    inbound: &Inbound<'_>,
    member: &Member,
    upstream: &Upstream,
    key: Option<&str>,
) -> Result<ureq::http::Response<ureq::Body>, Refusal> {
    let target = config::upstream_url(upstream, &inbound.url);
    let outbound = upstream_headers(&inbound.headers, upstream.key_header, key);
    let agent = shared.agents.get(&upstream.name).ok_or_else(|| {
        refusal(
            502,
            format!("onerig-gateway: {} has no agent", upstream.name),
        )
    })?;
    let mut builder = agent.post(&target);
    for (name, value) in &outbound {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let spliced = body::splice_model(&inbound.body, inbound.model.clone(), &member.model);
    builder.send(spliced).map_err(|error| {
        refusal(
            502,
            format!(
                "onerig-gateway: {} could not be reached ({error})",
                upstream.name
            ),
        )
    })
}

fn pass_back(
    request: tiny_http::Request,
    mut response: ureq::http::Response<ureq::Body>,
    shape: Shape,
    api: Api,
    upstream: &Upstream,
    limits: &Limits,
) -> (u16, Option<StreamEnd>) {
    let status = response.status().as_u16();
    let headers = passed_response_headers(response.headers());
    if is_event_stream(response.headers()) {
        let (status, end) = stream_back(
            request,
            &mut response,
            status,
            &headers,
            api,
            &upstream.name,
            shape,
        );
        return (status, Some(end));
    }
    let status = match read_answer(response, upstream, limits.max_body) {
        Ok(bytes) => {
            let mut writer = request.into_writer();
            if write_head(&mut writer, status, &headers, Some(bytes.len())).is_ok() {
                let _ = writer.write_all(&bytes);
                let _ = writer.flush();
            }
            status
        }
        Err(refusal) => {
            let status = refusal.status;
            refuse(request, shape, &refusal);
            status
        }
    };
    (status, None)
}

fn read_answer(
    mut response: ureq::http::Response<ureq::Body>,
    upstream: &Upstream,
    max_body: usize,
) -> Result<Vec<u8>, Refusal> {
    match response
        .body_mut()
        .with_config()
        .limit(max_body as u64)
        .read_to_vec()
    {
        Ok(bytes) => Ok(bytes),
        Err(ureq::Error::BodyExceedsLimit(_)) => Err(refusal(
            502,
            format!(
                "onerig-gateway: the answer of {} is too large",
                upstream.name
            ),
        )),
        Err(error) => Err(refusal(
            502,
            format!(
                "onerig-gateway: {} could not be reached ({error})",
                upstream.name
            ),
        )),
    }
}

fn is_event_stream(headers: &ureq::http::HeaderMap) -> bool {
    headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

fn lowercased_headers(request: &tiny_http::Request) -> Vec<(String, String)> {
    request
        .headers()
        .iter()
        .map(|header| {
            (
                header.field.as_str().to_string().to_ascii_lowercase(),
                header.value.as_str().to_string(),
            )
        })
        .collect()
}

fn admit_or(
    shared: &Shared,
    headers: &[(String, String)],
    shape: Shape,
) -> Result<usize, (Shape, Refusal)> {
    crate::admit::admit(
        headers,
        &shared.listen,
        &shared.token,
        shared.limits.max_body,
    )
    .map_err(|refusal| (shape, refusal))
}

fn take_slot<'a>(shared: &'a Shared, shape: Shape) -> Result<InFlight<'a>, (Shape, Refusal)> {
    let in_flight = shared.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    if in_flight > shared.limits.max_requests {
        shared.in_flight.fetch_sub(1, Ordering::SeqCst);
        return Err((
            shape,
            refusal(503, "onerig-gateway: too many requests at once"),
        ));
    }
    Ok(InFlight {
        counter: &shared.in_flight,
    })
}

fn read_body(request: &mut tiny_http::Request, length: usize) -> std::io::Result<Vec<u8>> {
    let mut body = vec![0u8; length];
    request.as_reader().read_exact(&mut body)?;
    Ok(body)
}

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
fn end_word(end: Option<&StreamEnd>) -> String {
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
const HOLD_LIMIT: usize = 64 * 1024;

/// What holding the first event found.
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// A first event that is not a ping arrived, with every byte read so far.
    Event(Vec<u8>),
    /// 64 KiB arrived without such an event; go on as if it had.
    Full(Vec<u8>),
    /// The body ended or failed before such an event.
    Ended,
}

/// Holds the upstream's bytes until the first non-ping event, 64 KiB or the
/// end; writes the head and that event, then copies the rest (4.3).
fn stream_back(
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
fn hold_first(reader: &mut impl Read) -> Held {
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

fn copy_rest(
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

fn passed_response_headers(headers: &ureq::http::HeaderMap) -> Vec<(String, String)> {
    PASSED_RESPONSE
        .iter()
        .filter_map(|name| {
            headers
                .get(*name)
                .and_then(|value| value.to_str().ok())
                .map(|value| ((*name).to_string(), value.to_string()))
        })
        .collect()
}

fn refuse(request: tiny_http::Request, shape: Shape, refusal: &Refusal) {
    let mut response = tiny_http::Response::from_string(reply::error_body(
        shape,
        refusal.status,
        &refusal.message,
    ))
    .with_status_code(tiny_http::StatusCode(refusal.status))
    .with_header(header("content-type", "application/json"));
    if matches!(refusal.status, 401 | 429) {
        response.add_header(header("x-should-retry", "false"));
    }
    let _ = request.respond(response);
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
        .expect("a fixed header is valid")
}

fn utc_time() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let day = seconds % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3_600, (day / 60) % 60, day % 60)
}

/// The status line and the headers of a response; `content_length` chooses
/// a length or a chunked body.
fn write_head(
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
fn write_chunk(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write!(writer, "{:x}\r\n", bytes.len())?;
    writer.write_all(bytes)?;
    writer.write_all(b"\r\n")?;
    writer.flush()
}

/// The terminator of a chunked body.
fn end_chunks(writer: &mut impl Write) -> std::io::Result<()> {
    writer.write_all(b"0\r\n\r\n")?;
    writer.flush()
}

#[cfg(test)]
#[cfg(test)]
mod tests;
