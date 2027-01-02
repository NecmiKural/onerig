//! The `serve` command: the loopback server and passing a request on
//! (design sections 4.3, 5 and 7).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onerig_core::halt::Halt;

use crate::body;
use crate::config::{self, GatewayConfig, Group, Keys, Member, Proxy, Upstream};
use crate::conversation;
use crate::reply::{self, Refusal, refusal};
use crate::route::{self, Endpoint, Shape};
use crate::state;
use crate::upstream::upstream_headers;

use failover::Ending;
pub use stream::StreamEnd;
use stream::write_whole;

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
    /// Longest total wire silence after keepalives have been observed on a
    /// stream (capped at `idle`).
    pub dead_socket: Duration,
    /// The whole time before the first event reaches the harness, over every
    /// member tried (design section 4.3).
    pub first_event: Duration,
    /// How often the status file is rewritten when no state changes (design
    /// section 6); tests shorten it.
    pub status_every: Duration,
    /// The size at which `log.jsonl` is renamed to `log.1.jsonl` (design
    /// section 6); tests shorten it.
    pub log_rotate_at: u64,
    pub max_body: usize,
    pub max_requests: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            headers: Duration::from_secs(90),
            idle: Duration::from_secs(300),
            dead_socket: Duration::from_secs(60),
            first_event: Duration::from_secs(180),
            status_every: Duration::from_secs(10),
            log_rotate_at: crate::log::ROTATE_AT,
            max_body: crate::admit::MAX_BODY,
            max_requests: 32,
        }
    }
}

/// What the status thread is told: a state changed, or the server stops.
enum Tick {
    Changed,
    Stop,
}

/// A server that is listening and taking requests.
pub struct Running {
    pub listen: String,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
    status_thread: Option<JoinHandle<()>>,
    ticks: Sender<Tick>,
    data_home: PathBuf,
}

impl Running {
    /// Stops accepting requests, then stops the status thread and removes
    /// the status file (a missing one is fine).
    pub fn stop(mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = self.ticks.send(Tick::Stop);
        if let Some(thread) = self.status_thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(onerig_core::gateway::status_path(&self.data_home));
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
    states: Mutex<state::States>,
    conversations: Mutex<conversation::Conversations>,
    log: crate::log::Log,
    data_home: PathBuf,
    ticks: Sender<Tick>,
}

impl Shared {
    /// The key and member states; the lock is never held across a network
    /// call (design section 10).
    fn states(&self) -> MutexGuard<'_, state::States> {
        self.states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The conversation map; the lock is never held across a network call
    /// (design sections 4.2 and 10).
    fn conversations(&self) -> MutexGuard<'_, conversation::Conversations> {
        match self.conversations.lock() {
            Ok(conversations) => conversations,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Asks the status thread to rewrite the file after a verdict changed a
    /// key or member. A send error means the thread is gone; nothing to do.
    fn changed(&self) {
        let _ = self.ticks.send(Tick::Changed);
    }
}

struct InFlight<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How one thread is started. Tests pass their own so they can make a named
/// thread fail to start; the server itself uses `spawn_named`.
type Spawn = fn(&str, Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>;

/// Starts one named thread: the name shows up in a panic message, and the
/// handle lets the server wait for the thread when it stops.
fn spawn_named(name: &str, work: Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(work)
}

/// Makes the token, one agent per upstream, binds the listen address and
/// starts accepting requests.
pub fn start(
    config: GatewayConfig,
    keys: Keys,
    data_home: &Path,
    limits: Limits,
) -> std::io::Result<Running> {
    start_spawning(config, keys, data_home, limits, spawn_named)
}

/// `start`, but with the way threads are started passed in. A start that
/// fails after the status file is written stops the running value first, so
/// it leaves no status file behind (design section 6).
fn start_spawning(
    config: GatewayConfig,
    keys: Keys,
    data_home: &Path,
    limits: Limits,
    spawn: Spawn,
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

    let (ticks, tick_receiver) = std::sync::mpsc::channel();
    let running_ticks = ticks.clone();
    let log = crate::log::Log::new(data_home, limits.log_rotate_at);
    let shared = Arc::new(Shared {
        config,
        keys,
        token,
        listen: listen.clone(),
        limits,
        agents,
        in_flight: AtomicUsize::new(0),
        states: Mutex::new(state::States::default()),
        conversations: Mutex::new(conversation::Conversations::default()),
        log,
        data_home: data_home.to_path_buf(),
        ticks,
    });
    let server = Arc::new(server);
    let mut running = Running {
        listen,
        server,
        thread: None,
        status_thread: None,
        ticks: running_ticks,
        data_home: data_home.to_path_buf(),
    };
    write_status_file(&shared);
    if let Err(error) = start_threads(&mut running, shared, tick_receiver, spawn) {
        running.stop();
        return Err(error);
    }
    Ok(running)
}

/// Starts the status thread and then the accept thread, keeping both handles
/// in `running`. A thread that cannot start leaves the status file behind
/// until the caller stops `running`, which removes it (design section 6).
fn start_threads(
    running: &mut Running,
    shared: Arc<Shared>,
    tick_receiver: Receiver<Tick>,
    spawn: Spawn,
) -> std::io::Result<()> {
    let status_shared = Arc::clone(&shared);
    let status_thread = spawn(
        "onerig-gateway-status",
        Box::new(move || status_loop(status_shared, tick_receiver)),
    )?;
    running.status_thread = Some(status_thread);
    let accepting = Arc::clone(&running.server);
    let thread = spawn(
        "onerig-gateway-accept",
        Box::new(move || accept_loop(&accepting, shared)),
    )?;
    running.thread = Some(thread);
    Ok(())
}

/// Takes requests from the server until it is unblocked, handling each one
/// on its own thread so a slow upstream does not hold the others back.
fn accept_loop(server: &tiny_http::Server, shared: Arc<Shared>) {
    while let Ok(request) = server.recv() {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || handle(shared, request));
    }
}

/// Rewrites the status file when a state changes or `status_every` passes,
/// until `Stop` or the sender goes away (design section 6).
fn status_loop(shared: Arc<Shared>, ticks: Receiver<Tick>) {
    while let Ok(Tick::Changed) | Err(RecvTimeoutError::Timeout) =
        ticks.recv_timeout(shared.limits.status_every)
    {
        write_status_file(&shared);
    }
}

/// Takes the snapshot under the states lock, releases it, then writes the
/// file. Every write happens on the status thread (or once in `start`
/// before it begins), so two writes never overlap.
fn write_status_file(shared: &Shared) {
    let status = {
        let states = shared.states();
        crate::status::snapshot(
            &shared.config,
            &shared.keys,
            &states,
            std::process::id(),
            &shared.listen,
            now_ms(),
        )
    };
    if let Err(error) = onerig_core::gateway::write_status(&shared.data_home, &status) {
        eprintln!("onerig-gateway: cannot write the status file: {error}");
    }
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

/// The `serve` subcommand: watches for a quit signal, launches the server,
/// prints its lines and waits. The signals are watched before the server
/// starts, so one that comes while it starts still stops it cleanly.
pub fn command(given: Option<PathBuf>) -> u8 {
    let quit = Halt::new();
    if let Err(error) = watch_signals(&quit) {
        eprintln!("onerig-gateway: cannot watch signals: {error}");
        return 1;
    }
    finish(
        launch(given, onerig_core::worktree::env_data_home(), |name| {
            std::env::var(name).ok()
        }),
        |running| wait_for_quit(&quit, running),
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

/// Waits for a quit signal, then stops the server cleanly (design section 6).
fn wait_for_quit(quit: &Halt, running: Running) -> u8 {
    wait_until_set(quit);
    running.stop();
    0
}

/// Sleeps in short steps until the quit flag is set, so a signal is noticed
/// within 100 ms.
fn wait_until_set(quit: &Halt) {
    while !quit.is_set() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// SIGINT, SIGTERM and (on Unix) SIGHUP set the quit flag, the way
/// `watch_signals` does in `crates/onerig/src/main.rs` (design section 6).
fn watch_signals(quit: &Halt) -> std::io::Result<()> {
    #[cfg(unix)]
    let signals = [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ];
    #[cfg(windows)]
    let signals = [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM];
    signals
        .into_iter()
        .try_for_each(|signal| signal_hook::flag::register(signal, quit.quit_flag()).map(|_| ()))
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
    let (status, group, upstream, ending) = serve_request(&shared, request);
    println!(
        "{} UTC {group} {upstream} {status} {} {}ms",
        utc_time(),
        failover::word(&ending),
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
    /// The conversation the request belongs to (design section 4.2).
    conversation: String,
    group: &'a Group,
    _slot: InFlight<'a>,
}

fn serve_request(
    shared: &Shared,
    mut request: tiny_http::Request,
) -> (u16, String, String, Ending) {
    let started = Instant::now();
    let inbound = match accept(shared, &mut request) {
        Ok(inbound) => inbound,
        Err((shape, refusal)) => {
            let status = refusal.status;
            refuse(request, shape, &refusal);
            return (status, "-".into(), "-".into(), Ending::PassedOn);
        }
    };
    let group = inbound.group.name.clone();
    let keyed = failover::keyed_members(shared, inbound.group);
    if keyed.is_empty() {
        let no_member = refusal(
            429,
            format!("onerig-gateway: group {group} has no member with a key"),
        );
        refuse(request, inbound.shape, &no_member);
        return (429, group, "-".into(), Ending::PassedOn);
    }
    let ready = failover::ready_candidates(shared, &keyed, now_ms());
    if ready.is_empty() {
        let status = failover::group_answer(shared, &inbound, &keyed, now_ms(), request);
        return (status, group, "-".into(), Ending::GroupOut);
    }
    let member = shared
        .conversations()
        .member(&group, &inbound.conversation, now_ms());
    let ready = failover::in_conversation_order(ready, member.as_ref());
    if inbound.endpoint == Endpoint::CountTokens {
        return count_tokens(shared, inbound, &ready[0], request, group);
    }
    let (status, upstream, ending) =
        failover::run(shared, &inbound, &keyed, &ready, request, started);
    (status, group, upstream, ending)
}

/// `count_tokens` goes to the first ready member and passes its answer back
/// whatever it is: no verdict, no fail-over (design sections 4.2 and 4.4).
fn count_tokens(
    shared: &Shared,
    inbound: Inbound<'_>,
    candidate: &failover::Candidate<'_>,
    request: tiny_http::Request,
    group: String,
) -> (u16, String, String, Ending) {
    let upstream = candidate.upstream.name.clone();
    let at = now_ms();
    let started = Instant::now();
    let response = match send(
        shared,
        &inbound,
        &candidate.member,
        &candidate.upstream,
        candidate.key,
    ) {
        Ok(response) => response,
        Err(refusal) => {
            let tried = Tried {
                at,
                status: None,
                ms: None,
            };
            log_attempt(shared, &inbound, &upstream, &tried, "replaced");
            let status = refusal.status;
            refuse(request, inbound.shape, &refusal);
            return (status, group, upstream, Ending::PassedOn);
        }
    };
    let tried = Tried {
        at,
        status: Some(response.status().as_u16()),
        ms: Some(started.elapsed().as_millis() as u64),
    };
    let (status, outcome) = pass_back(
        request,
        response,
        inbound.shape,
        &candidate.upstream,
        &shared.limits,
    );
    log_attempt(shared, &inbound, &upstream, &tried, outcome);
    (status, group, upstream, Ending::PassedOn)
}

/// What one attempt gave before its outcome is known.
pub(super) struct Tried {
    pub(super) at: u64,
    pub(super) status: Option<u16>,
    pub(super) ms: Option<u64>,
}

/// Writes one line of the attempt log; a failure is printed and the request
/// goes on (design section 6).
fn log_attempt(shared: &Shared, inbound: &Inbound<'_>, member: &str, tried: &Tried, outcome: &str) {
    let line = crate::log::Line {
        at: tried.at,
        group: inbound.group.name.as_str(),
        member,
        conversation: crate::log::conversation_tag(&inbound.conversation),
        status: tried.status,
        ms: tried.ms,
        outcome,
    };
    if let Err(error) = shared.log.write(&line) {
        eprintln!("onerig-gateway: cannot write the log: {error}");
    }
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
    let conversation = conversation::key(group.api, &headers, &body);
    Ok(Inbound {
        endpoint,
        shape,
        url,
        headers,
        body,
        model,
        conversation,
        group,
        _slot: slot,
    })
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

/// Why an answer could not be read whole: too large, or the read failed.
pub(super) enum Unread {
    TooLarge(Refusal),
    Failed(Refusal),
}

impl Unread {
    pub(super) fn into_refusal(self) -> Refusal {
        match self {
            Self::TooLarge(refusal) | Self::Failed(refusal) => refusal,
        }
    }
}

/// `count_tokens`' answer, read whole and sent with its length (design
/// section 4.3: a non-streamed answer); gives the status written and the
/// log word for it.
fn pass_back(
    request: tiny_http::Request,
    response: ureq::http::Response<ureq::Body>,
    shape: Shape,
    upstream: &Upstream,
    limits: &Limits,
) -> (u16, &'static str) {
    let status = response.status().as_u16();
    let headers = passed_response_headers(response.headers());
    match read_answer(response, upstream, limits.max_body) {
        Ok(body) => {
            write_whole(request, status, &headers, &body);
            (status, "passed on")
        }
        Err(unread) => {
            let refusal = unread.into_refusal();
            refuse(request, shape, &refusal);
            (refusal.status, "replaced")
        }
    }
}

fn read_answer(
    mut response: ureq::http::Response<ureq::Body>,
    upstream: &Upstream,
    max_body: usize,
) -> Result<Vec<u8>, Unread> {
    match response
        .body_mut()
        .with_config()
        .limit(max_body as u64)
        .read_to_vec()
    {
        Ok(bytes) => Ok(bytes),
        Err(ureq::Error::BodyExceedsLimit(_)) => Err(Unread::TooLarge(refusal(
            502,
            format!(
                "onerig-gateway: the answer of {} is too large",
                upstream.name
            ),
        ))),
        Err(error) => Err(Unread::Failed(refusal(
            502,
            format!(
                "onerig-gateway: {} could not be reached ({error})",
                upstream.name
            ),
        ))),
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

pub(super) fn refuse(request: tiny_http::Request, shape: Shape, refusal: &Refusal) {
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
    crate::state::clock(seconds)
}

/// The time in milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

mod failover;
mod stream;

#[cfg(test)]
mod tests;
