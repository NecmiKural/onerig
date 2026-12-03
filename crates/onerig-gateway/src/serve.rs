//! The `serve` command: the loopback server and passing a request on
//! (design sections 4.3, 5 and 7).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::body;
use crate::config::{self, Api, GatewayConfig, Group, Keys, Member, Proxy, Upstream};
use crate::reply::{self, Refusal, refusal};
use crate::route::{self, Endpoint, Shape};
use crate::upstream::upstream_headers;

pub use stream::StreamEnd;
use stream::{end_word, stream_back, write_head};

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

mod stream;

#[cfg(test)]
#[cfg(test)]
mod tests;
