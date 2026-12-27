//! The local web page (design section 3, step 26b): address checks, `Host`
//! and `Origin` checks, sessions, the outbound buffer, and request routing as
//! a pure function so tests need no socket. `serve` is the thin `tiny_http`
//! shell around it; the chat screen starts it in part 2.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::{RemoteCommand, WebConfig, code_matches, parse_command};
use onerig_core::settings::Setting;

use crate::attachments;
use crate::chat::report_cmd::run_diff;

/// Request bodies, `Content-Length` and chunked alike, are capped here.
pub(crate) const MAX_BODY: usize = 16 * 1024;
/// The most outbound messages the page can catch up on.
const MAX_OUTBOUND_KEPT: usize = 200;
/// Parked polls per session and in all (design section 3.2).
const MAX_PARKED_PER_SESSION: usize = 4;
const MAX_PARKED: usize = 16;
/// How long a parked poll waits before it is answered empty.
const PARK_TIMEOUT_MS: u64 = 20_000;
/// A session lasts 30 days.
const SESSION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// At most this many sessions are kept; the oldest goes first.
const MAX_SESSIONS: usize = 10;
/// A pairing code is valid for five minutes and allows three tries.
const CODE_VALID_MS: u64 = 5 * 60 * 1000;
const CODE_TRIES: u8 = 3;
/// The most patch lines the page's diff shows.
const DIFF_LINES: usize = 5000;
/// How often the server wakes to check the quit flag and parked polls.
const TICK_MS: u64 = 250;

const SESSION_COOKIE: &str = "onerig_session";
const SESSION_FILE: &str = "web-sessions.json";

const PAGE_HTML: &str = include_str!("page.html");
const PAGE_JS: &str = concat!(include_str!("village.js"), "\n", include_str!("app.js"));
const PAGE_CSS: &str = include_str!("app.css");

const CONTENT_HTML: &str = "text/html; charset=utf-8";
const CONTENT_JS: &str = "text/javascript; charset=utf-8";
const CONTENT_CSS: &str = "text/css; charset=utf-8";
const CONTENT_JSON: &str = "application/json";
const CONTENT_TEXT: &str = "text/plain; charset=utf-8";

/// Checks `listen` against design section 3.1.
pub(crate) fn check_listen(listen: &str, allow_any_address: bool) -> Result<SocketAddr, String> {
    let addr = SocketAddr::from_str(listen.trim()).map_err(|_| {
        format!("{listen} is not an address with a port (for example 127.0.0.1:8765)")
    })?;
    if addr.ip().is_unspecified() {
        return Err(format!(
            "{listen} is an unspecified address; 0.0.0.0 and :: are never allowed, even with allow_any_address = true"
        ));
    }
    if allowed_address(addr.ip()) || allow_any_address {
        return Ok(addr);
    }
    Err(format!(
        "{listen} is not loopback or Tailscale; set allow_any_address = true to listen on another private network"
    ))
}

fn allowed_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || is_cgnat(ip),
        IpAddr::V6(ip) => ip.is_loopback() || is_tailscale_v6(ip),
    }
}

/// `100.64.0.0/10`, which is also carrier-grade NAT space.
fn is_cgnat(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// `fd7a:115c:a1e0::/48`.
fn is_tailscale_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
}

/// A request reduced to what routing looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WebRequest {
    pub(crate) method: String,
    /// The path with its query, as `tiny_http` reports it.
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

impl WebRequest {
    fn header(&self, name: &str) -> Option<&str> {
        header_value(&self.headers, name)
    }

    fn path_only(&self) -> &str {
        self.path.split('?').next().unwrap_or("")
    }

    fn query(&self) -> Option<&str> {
        self.path.split_once('?').map(|(_, query)| query)
    }

    fn is_image(&self) -> bool {
        self.method == "POST" && self.path_only() == "/image"
    }

    /// The value after `name` (written `tab=`) in the query, as it was sent.
    fn param(&self, name: &str) -> Option<&str> {
        self.query()?
            .split('&')
            .find_map(|part| part.strip_prefix(name))
    }
}

/// A response before it is handed to `tiny_http`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WebResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl WebResponse {
    fn new(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        let mut response = Self {
            status,
            headers: Vec::new(),
            body,
        };
        response.push_header("Content-Type", content_type);
        response.push_header(
            "Content-Security-Policy",
            "default-src 'self'; frame-ancestors 'none'",
        );
        response.push_header("X-Frame-Options", "DENY");
        response.push_header("X-Content-Type-Options", "nosniff");
        response.push_header("Referrer-Policy", "no-referrer");
        response.push_header("Cache-Control", "no-store");
        response
    }

    fn json(status: u16, value: &Value) -> Self {
        Self::new(status, CONTENT_JSON, value.to_string().into_bytes())
    }

    fn text(status: u16, text: &str) -> Self {
        Self::new(status, CONTENT_TEXT, text.as_bytes().to_vec())
    }

    fn push_header(&mut self, name: &str, value: &str) {
        self.headers.push((name.to_string(), value.to_string()));
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.push_header(name, value);
        self
    }

    #[cfg(test)]
    fn header(&self, name: &str) -> Option<&str> {
        header_value(&self.headers, name)
    }
}

fn not_found() -> WebResponse {
    WebResponse::json(404, &json!({"error": "not found"}))
}

fn forbidden(message: &str) -> WebResponse {
    WebResponse::json(403, &json!({"error": message}))
}

fn unauthorized() -> WebResponse {
    WebResponse::json(401, &json!({"error": "pair the page first"}))
}

fn no_such_tab() -> WebResponse {
    WebResponse::json(404, &json!({"error": "no such tab"}))
}

fn too_many() -> WebResponse {
    WebResponse::json(429, &json!({"error": "too many waiting polls"}))
}

/// What the pure router decides.
#[derive(Debug)]
pub(crate) enum Routed {
    Respond(WebResponse),
    /// A `/events` long poll with nothing new; the loop parks it.
    Wait {
        session: String,
        after: u64,
        view: u64,
    },
    /// A tab's diff; git runs outside the state's lock and the server loop.
    Diff(DiffRequest),
    /// An image for a tab: its body is read and saved outside the server loop.
    Image(PathBuf),
}

/// The run whose changes the page asked for, and the committed task, if any.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DiffRequest {
    folder: PathBuf,
    run: Option<String>,
    task: Option<usize>,
}

impl DiffRequest {
    fn answer(&self) -> WebResponse {
        let diff = run_diff(&self.folder, self.run.as_deref(), self.task, DIFF_LINES);
        match diff {
            Ok(view) => WebResponse::json(200, &json!(view)),
            Err(message) => WebResponse::json(409, &json!({"error": message})),
        }
    }
}

/// Routes one request; never blocks (design sections 3.2 and 3.4). `now` is
/// Unix milliseconds.
pub(crate) fn route(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    if !state.host_allowed(request.header("Host")) {
        return Routed::Respond(WebResponse::json(421, &json!({"error": "wrong Host"})));
    }
    if request.method.eq_ignore_ascii_case("POST")
        && !state.origin_allowed(request.header("Origin"))
    {
        return Routed::Respond(forbidden("a same-origin POST is required"));
    }
    if body_too_large(request) {
        return Routed::Respond(WebResponse::text(413, "request body too large"));
    }
    if request.method != "GET" && request.method != "POST" {
        return Routed::Respond(not_found());
    }

    match (request.method.as_str(), request.path_only()) {
        ("GET", "/") => Routed::Respond(WebResponse::new(
            200,
            CONTENT_HTML,
            PAGE_HTML.as_bytes().to_vec(),
        )),
        ("GET", "/app.js") => Routed::Respond(WebResponse::new(
            200,
            CONTENT_JS,
            PAGE_JS.as_bytes().to_vec(),
        )),
        ("GET", "/app.css") => Routed::Respond(WebResponse::new(
            200,
            CONTENT_CSS,
            PAGE_CSS.as_bytes().to_vec(),
        )),
        ("GET", "/events") => events(request, state, now),
        ("GET", "/diff") => diff(request, state, now),
        ("GET", "/settings") => settings(request, state, now),
        ("POST", "/pair") => pair(request, state, now),
        ("POST", "/send") => send(request, state, now),
        ("POST", "/image") => image(request, state, now),
        _ => Routed::Respond(not_found()),
    }
}

fn body_too_large(request: &WebRequest) -> bool {
    // An image's body is not read yet; only its announced length is known.
    let limit = if request.is_image() {
        attachments::LIMIT
    } else {
        MAX_BODY
    };
    if request.body.len() > limit {
        return true;
    }
    request
        .header("Content-Length")
        .and_then(|value| value.trim().parse::<usize>().ok())
        .is_some_and(|length| length > limit)
}

fn events(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    let Some(session) = state.session(request.header("Cookie"), now) else {
        return Routed::Respond(unauthorized());
    };
    let after = request
        .query()
        .and_then(|query| query.split('&').find_map(after_value))
        .unwrap_or(0);
    let after = state.start_after(after);
    let view = request
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("view=")));
    if state.has_after(after) || view.is_some_and(|v| v.parse().ok() != Some(state.view)) {
        return Routed::Respond(state.events_response(after));
    }
    if !state.begin_wait(&session) {
        return Routed::Respond(too_many());
    }
    Routed::Wait {
        session,
        after,
        view: state.view,
    }
}

fn after_value(part: &str) -> Option<u64> {
    part.strip_prefix("after=")?.parse().ok()
}

/// The settings with their values; `POST /send` changes one with `/settings`.
fn settings(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    Routed::Respond(match state.session(request.header("Cookie"), now) {
        Some(_) => WebResponse::json(200, &json!({"settings": state.settings})),
        None => unauthorized(),
    })
}

/// `/diff?tab=<session id>[&task=<n>]`: any open tab's, not only the target's.
fn diff(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    if state.session(request.header("Cookie"), now).is_none() {
        return Routed::Respond(unauthorized());
    }
    let task = match request.param("task=").map(str::parse) {
        None => None,
        Some(Ok(task)) => Some(task),
        Some(Err(_)) => {
            return Routed::Respond(WebResponse::json(
                400,
                &json!({"error": "task is a number"}),
            ));
        }
    };
    match state.tab(request.param("tab=")) {
        None => Routed::Respond(no_such_tab()),
        Some(tab) => Routed::Diff(DiffRequest {
            folder: tab.folder.clone(),
            run: tab.run.clone(),
            task,
        }),
    }
}

fn pair(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    let Some(code) = json_string(&request.body, "code") else {
        return Routed::Respond(WebResponse::json(
            400,
            &json!({"error": "code is required"}),
        ));
    };
    let result = state.offer.as_mut().map(|offer| offer.try_code(&code, now));
    let response = match result {
        None => forbidden("no pairing code was shown"),
        Some(WebPairResult::Paired) => {
            state.offer = None;
            let cookie = state.sessions.create(now);
            let value = format!(
                "{SESSION_COOKIE}={cookie}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                SESSION_MS / 1000
            );
            WebResponse::json(200, &json!({"paired": true})).with_header("Set-Cookie", &value)
        }
        Some(WebPairResult::Wrong) => forbidden("wrong code"),
        Some(WebPairResult::Expired) => {
            state.offer = None;
            forbidden("the pairing code expired")
        }
        Some(WebPairResult::Exhausted) => {
            state.offer = None;
            forbidden("pairing closed after three wrong codes")
        }
    };
    Routed::Respond(response)
}

fn send(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    if state.session(request.header("Cookie"), now).is_none() {
        return Routed::Respond(unauthorized());
    }
    let Some(text) = json_string(&request.body, "text") else {
        return Routed::Respond(WebResponse::json(
            400,
            &json!({"error": "text is required"}),
        ));
    };
    let expected = json_string(&request.body, "expected");
    let Ok(images) = sent_images(&request.body, state.tab(expected.as_deref())) else {
        return Routed::Respond(WebResponse::json(400, &json!({"error": "no such image"})));
    };
    if text.trim().is_empty() && images.is_empty() {
        return Routed::Respond(WebResponse::json(
            400,
            &json!({"error": "text is required"}),
        ));
    }
    let text = if images.is_empty() {
        text
    } else {
        attachments::message(&text, &images)
    };
    let command = parse_command(&text, &state.config.lanes);
    state.inbound.push_back(WebLine {
        raw: text,
        command,
        expected,
    });
    Routed::Respond(WebResponse::json(200, &json!({"accepted": true})))
}

/// `POST /image?tab=<session id>`: the session is checked before a byte of the
/// image is read.
fn image(request: &WebRequest, state: &mut WebState, now: u64) -> Routed {
    if state.session(request.header("Cookie"), now).is_none() {
        return Routed::Respond(unauthorized());
    }
    match state.tab(request.param("tab=")) {
        None => Routed::Respond(no_such_tab()),
        Some(tab) => Routed::Image(attachments::dir(&tab.folder, &tab.id)),
    }
}

/// Reads and saves an image; the page gets its name back, never its path.
fn save_image(dir: &Path, body: &mut dyn Read) -> WebResponse {
    let mut bytes = Vec::new();
    let limit = attachments::LIMIT as u64 + 1;
    if body.take(limit).read_to_end(&mut bytes).is_err() {
        return WebResponse::text(400, "cannot read the request body");
    }
    if bytes.len() > attachments::LIMIT {
        return WebResponse::text(413, "request body too large");
    }
    match attachments::save(dir, &bytes) {
        Ok(path) => {
            let name = path.file_name().map(|name| name.to_string_lossy());
            WebResponse::json(200, &json!({"name": name}))
        }
        Err(error) => WebResponse::json(400, &json!({"error": error})),
    }
}

/// The files `POST /send` names, out of the tab's own images only.
fn sent_images(body: &[u8], tab: Option<&VillageTab>) -> Result<Vec<(String, PathBuf)>, ()> {
    let body: Value = serde_json::from_slice(body).map_err(|_| ())?;
    let Some(names) = body.get("images").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let known: Vec<PathBuf> = tab
        .and_then(|tab| fs::read_dir(attachments::dir(&tab.folder, &tab.id)).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let name = name.as_str().ok_or(())?;
            let path = known
                .iter()
                .find(|path| path.file_name().is_some_and(|file| file == name))
                .ok_or(())?;
            Ok((format!("[image {}]", index + 1), path.clone()))
        })
        .collect()
}

fn json_string(body: &[u8], field: &str) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value.get(field).and_then(Value::as_str).map(str::to_string)
}

/// One line the page sent, parsed with the shared allowlist.
pub(crate) struct WebLine {
    pub(crate) raw: String,
    pub(crate) command: RemoteCommand,
    pub(crate) expected: Option<String>,
}

/// A paired page can inspect work across tabs without fetching transcripts.
#[derive(Debug, Default, PartialEq, Serialize)]
pub(crate) struct VillageTab {
    pub id: String,
    pub title: String,
    /// The project the tab was opened under, or its folder's name.
    pub project: String,
    pub target: bool,
    pub mode: &'static str,
    pub leads: Vec<String>,
    pub planners: Vec<String>,
    pub workers: Vec<String>,
    pub reviewers: Vec<String>,
    pub busy: Option<String>,
    /// How long the action has run, so the page turns its spinner and counts.
    pub busy_secs: Option<u64>,
    pub side: bool,
    pub question: Option<String>,
    pub plan: Option<String>,
    pub proposal: Option<String>,
    pub phase: Option<String>,
    pub lane: Option<String>,
    pub task: Option<String>,
    pub done: usize,
    pub total: usize,
    /// Tokens and cost of the run and of the whole session.
    pub run_usage: Option<String>,
    pub session_usage: Option<String>,
    /// Where `/diff` looks and `/image` saves; paths stay on this computer.
    #[serde(skip)]
    pub folder: PathBuf,
    #[serde(skip)]
    pub run: Option<String>,
    /// Who is doing what, lead first, then planner, workers, reviewer.
    pub agents: Vec<VillageAgent>,
}

/// One agent of a session: a role slot in use and the lane filling it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct VillageAgent {
    /// `lead`, `planner`, `worker` or `reviewer`.
    pub role: &'static str,
    pub lane: String,
    pub harness: &'static str,
    /// `working`, `waiting_for_owner`, `idle`, `out_of_quota` or `failed`.
    pub state: &'static str,
    /// The run's current task, only on the agent the run is at.
    pub task: Option<String>,
    /// The lane's quota line as the terminal panel shows it.
    pub quota: Option<String>,
}

/// A numbered outbound message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Numbered {
    n: u64,
    text: String,
}

/// A pairing offer the screen shows (design section 3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WebOffer {
    code: String,
    shown_at: u64,
    tries: u8,
}

/// The outcome of `POST /pair`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WebPairResult {
    Paired,
    Wrong,
    Expired,
    Exhausted,
}

impl WebOffer {
    pub(crate) fn offer(now: u64) -> Self {
        Self {
            code: format!("{:06}", super::random_u64() % 1_000_000),
            shown_at: now,
            tries: 0,
        }
    }

    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    fn try_code(&mut self, code: &str, now: u64) -> WebPairResult {
        if now.saturating_sub(self.shown_at) > CODE_VALID_MS {
            return WebPairResult::Expired;
        }
        if self.tries >= CODE_TRIES {
            return WebPairResult::Exhausted;
        }
        if code_matches(code, &self.code) {
            return WebPairResult::Paired;
        }
        self.tries += 1;
        if self.tries >= CODE_TRIES {
            WebPairResult::Exhausted
        } else {
            WebPairResult::Wrong
        }
    }
}

/// The server's state: configuration, sessions, the outbound buffer, the
/// pairing offer, the inbound queue and the parked-poll counts.
pub(crate) struct WebState {
    config: WebConfig,
    listen: SocketAddr,
    sessions: Sessions,
    boot: String,
    outbound: VecDeque<Numbered>,
    next_n: u64,
    status: String,
    view: u64,
    village: Vec<VillageTab>,
    settings: Vec<Setting>,
    offer: Option<WebOffer>,
    inbound: VecDeque<WebLine>,
    parked: HashMap<String, usize>,
    parked_total: usize,
}

impl WebState {
    /// Validates the configuration and starts empty. `data_dir` holds
    /// `web-sessions.json`.
    pub(crate) fn new(config: WebConfig, data_dir: &Path) -> Result<Self, String> {
        let listen = check_listen(&config.listen, config.allow_any_address)?;
        Ok(Self {
            config,
            listen,
            sessions: Sessions::new(data_dir),
            boot: hex(&random_bytes::<8>()),
            outbound: VecDeque::new(),
            next_n: 1,
            status: String::new(),
            view: super::random_u64(),
            village: Vec::new(),
            settings: Vec::new(),
            offer: None,
            inbound: VecDeque::new(),
            parked: HashMap::new(),
            parked_total: 0,
        })
    }

    /// Shows a fresh pairing code and returns it for the screen.
    pub(crate) fn offer_pairing(&mut self, now: u64) -> String {
        let offer = WebOffer::offer(now);
        let code = offer.code().to_string();
        self.offer = Some(offer);
        code
    }

    /// Adds an outbound message, keeping only the last 200.
    pub(crate) fn push_outbound(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let n = self.next_n;
        self.next_n += 1;
        self.outbound.push_back(Numbered {
            n,
            text: text.to_string(),
        });
        while self.outbound.len() > MAX_OUTBOUND_KEPT {
            self.outbound.pop_front();
        }
    }

    /// The status line the page shows.
    pub(crate) fn set_status(&mut self, status: String, village: Vec<VillageTab>) {
        if self.village != village || self.status != status {
            self.village = village;
            self.status = status;
            self.view = self.view.wrapping_add(1);
        }
    }

    /// The settings the page's form shows; a change wakes the page.
    pub(crate) fn set_settings(&mut self, settings: Vec<Setting>) {
        if self.settings != settings {
            self.settings = settings;
            self.view = self.view.wrapping_add(1);
        }
    }

    /// Takes the lines `POST /send` queued.
    pub(crate) fn take_inbound(&mut self) -> Vec<WebLine> {
        self.inbound.drain(..).collect()
    }

    /// `/remote unpair web`: forgets every session.
    pub(crate) fn revoke_sessions(&mut self) {
        self.sessions.revoke_all();
    }

    /// True while at least one unexpired session exists, for `/remote`.
    pub(crate) fn has_sessions(&mut self, now: u64) -> bool {
        self.sessions.entries.retain(|entry| entry.expires_at > now);
        !self.sessions.entries.is_empty()
    }

    /// The bound address; port 0 becomes the real port after `serve` binds.
    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.listen
    }

    /// The code a page may still use, for the screen's tests.
    #[cfg(test)]
    pub(crate) fn pairing_code(&self) -> Option<String> {
        self.offer.as_ref().map(|offer| offer.code().to_string())
    }

    /// The queued outbound texts, for the screen's tests.
    #[cfg(test)]
    pub(crate) fn outbound_texts(&self) -> Vec<String> {
        self.outbound
            .iter()
            .map(|numbered| numbered.text.clone())
            .collect()
    }

    /// A session without the pairing handshake, for the screen's tests.
    #[cfg(test)]
    pub(crate) fn test_session(&mut self, now: u64) -> String {
        self.sessions.create(now)
    }

    /// Other host names or lanes, on the same address.
    pub(crate) fn set_config(&mut self, config: WebConfig) {
        self.config = config;
    }

    fn set_listen(&mut self, listen: SocketAddr) {
        self.listen = listen;
    }

    fn host_allowed(&self, host: Option<&str>) -> bool {
        host.is_some_and(|host| self.host_and_port_match(host))
    }

    fn origin_allowed(&self, origin: Option<&str>) -> bool {
        let Some(origin) = origin else {
            return false;
        };
        let Some(host) = origin.strip_prefix("http://") else {
            return false;
        };
        if host.is_empty() || host.contains('/') {
            return false;
        }
        self.host_and_port_match(host)
    }

    fn host_and_port_match(&self, value: &str) -> bool {
        let Some((host, port)) = split_host_port(value) else {
            return false;
        };
        port == self.listen.port() && self.host_without_port_matches(host)
    }

    fn host_without_port_matches(&self, host: &str) -> bool {
        if let Some(inner) = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
        {
            let Ok(ip) = Ipv6Addr::from_str(inner) else {
                return false;
            };
            return self.listen.ip() == IpAddr::V6(ip);
        }
        if let IpAddr::V4(ip) = self.listen.ip()
            && host.eq_ignore_ascii_case(&ip.to_string())
        {
            return true;
        }
        self.config
            .host_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(host))
    }

    fn session(&mut self, cookie_header: Option<&str>, now: u64) -> Option<String> {
        let cookie = cookie_value(cookie_header)?;
        self.sessions.check(cookie, now)
    }

    fn tab(&self, id: Option<&str>) -> Option<&VillageTab> {
        self.village.iter().find(|tab| Some(tab.id.as_str()) == id)
    }

    fn last_n(&self) -> u64 {
        self.next_n.saturating_sub(1)
    }

    /// An `after` past the buffer, or from a previous boot, starts at the
    /// oldest kept message (design section 3.4).
    fn start_after(&self, after: u64) -> u64 {
        if after > self.last_n() {
            self.outbound
                .front()
                .map_or(0, |message| message.n.saturating_sub(1))
        } else {
            after
        }
    }

    fn has_after(&self, after: u64) -> bool {
        self.last_n() > after
    }

    fn events_response(&self, after: u64) -> WebResponse {
        let messages: Vec<Value> = self
            .outbound
            .iter()
            .filter(|message| message.n > after)
            .map(|message| json!({"n": message.n, "text": message.text}))
            .collect();
        WebResponse::json(
            200,
            &json!({"boot": self.boot, "status": self.status, "messages": messages,
                    "view": self.view.to_string(), "village": self.village}),
        )
    }

    fn poll_result(&mut self, poll: &Parked, now: u64) -> Option<WebResponse> {
        let valid = self
            .sessions
            .entries
            .iter()
            .any(|entry| entry.hash == poll.session && entry.expires_at > now);
        if valid
            && self.view == poll.view
            && !self.has_after(poll.after)
            && !park_expired(poll.since, now)
        {
            return None;
        }
        self.finish_wait(&poll.session);
        Some(if valid {
            self.events_response(poll.after)
        } else {
            unauthorized()
        })
    }

    fn begin_wait(&mut self, session: &str) -> bool {
        let count = self.parked.get(session).copied().unwrap_or(0);
        if count >= MAX_PARKED_PER_SESSION || self.parked_total >= MAX_PARKED {
            return false;
        }
        self.parked.insert(session.to_string(), count + 1);
        self.parked_total += 1;
        true
    }

    fn finish_wait(&mut self, session: &str) {
        let Some(count) = self.parked.get_mut(session) else {
            return;
        };
        *count = count.saturating_sub(1);
        let remaining = *count;
        if remaining == 0 {
            self.parked.remove(session);
        }
        self.parked_total = self.parked_total.saturating_sub(1);
    }
}

fn cookie_value(header: Option<&str>) -> Option<&str> {
    header?.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == SESSION_COOKIE).then_some(value)
    })
}

/// Splits `host:port`, keeping the brackets on an IPv6 host.
fn split_host_port(value: &str) -> Option<(&str, u16)> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        if host.contains(']') || host.is_empty() {
            return None;
        }
        return Some((&value[..host.len() + 2], port.parse().ok()?));
    }
    let (host, port) = value.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    Some((host, port.parse().ok()?))
}

/// `web-sessions.json`: only SHA-256 hashes and their expiry (design section
/// 3.3).
struct Sessions {
    directory: PathBuf,
    entries: Vec<SessionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SessionEntry {
    hash: String,
    expires_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionFile {
    #[serde(default)]
    sessions: Vec<SessionEntry>,
}

impl Sessions {
    fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            entries: Vec::new(),
        }
    }

    fn path(&self) -> PathBuf {
        self.directory.join(SESSION_FILE)
    }

    /// Creates a session and returns the cookie value, which is never stored.
    fn create(&mut self, now: u64) -> String {
        let cookie = hex(&random_bytes::<32>());
        self.entries.retain(|entry| entry.expires_at > now);
        self.entries.push(SessionEntry {
            hash: hash_hex(&cookie),
            expires_at: now.saturating_add(SESSION_MS),
        });
        while self.entries.len() > MAX_SESSIONS {
            self.entries.remove(0);
        }
        let _ = self.save();
        cookie
    }

    /// True while the cookie names a live session; reloads the file on a miss
    /// so another onerig that paired is seen.
    fn check(&mut self, cookie: &str, now: u64) -> Option<String> {
        if let Some(hash) = self.find(cookie, now) {
            return Some(hash);
        }
        self.reload();
        self.find(cookie, now)
    }

    fn find(&mut self, cookie: &str, now: u64) -> Option<String> {
        self.entries.retain(|entry| entry.expires_at > now);
        let digest = hash_hex(cookie);
        let mut found = None;
        for entry in &self.entries {
            let equal: bool = entry.hash.as_bytes().ct_eq(digest.as_bytes()).into();
            if equal {
                found = Some(entry.hash.clone());
            }
        }
        found
    }

    fn reload(&mut self) -> bool {
        let Ok(text) = fs::read_to_string(self.path()) else {
            return false;
        };
        let Ok(file) = serde_json::from_str::<SessionFile>(&text) else {
            return false;
        };
        self.entries = file.sessions;
        true
    }

    fn revoke_all(&mut self) {
        self.entries.clear();
        let _ = self.save();
    }

    /// A temporary file in the same directory, then a rename.
    fn save(&self) -> std::io::Result<()> {
        let text = serde_json::to_vec(&SessionFile {
            sessions: self.entries.clone(),
        })
        .map_err(std::io::Error::other)?;
        let path = self.path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        super::write_private(&temp, &text)?;
        fs::rename(temp, path)
    }
}

/// The thin `tiny_http` shell: binds, then serves until `quit` is set.
#[allow(dead_code)] // the real-server tests start this wrapper
pub(crate) fn serve(
    listen: SocketAddr,
    state: Arc<Mutex<WebState>>,
    quit: Arc<AtomicBool>,
) -> Result<(), String> {
    serve_reporting(listen, state, quit, None)
}

/// `serve` that reports the bound address, or the bind error, before it loops.
/// A bind failure in words; a port in use is named by its error kind, since
/// its text differs between platforms (Windows says "Only one usage of each
/// socket address").
fn bind_error_text(listen: SocketAddr, error: &(dyn std::error::Error + 'static)) -> String {
    let in_use = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse);
    if in_use {
        format!("cannot serve on {listen}: the port is in use")
    } else {
        format!("cannot serve on {listen}: {error}")
    }
}

/// The chat screen waits for that report, so `/remote` can name the address or
/// say another screen has the port.
pub(crate) fn serve_reporting(
    listen: SocketAddr,
    state: Arc<Mutex<WebState>>,
    quit: Arc<AtomicBool>,
    started: Option<std::sync::mpsc::Sender<Result<SocketAddr, String>>>,
) -> Result<(), String> {
    let server = match tiny_http::Server::http(listen) {
        Ok(server) => server,
        Err(error) => {
            let message = bind_error_text(listen, error.as_ref());
            if let Some(started) = &started {
                let _ = started.send(Err(message.clone()));
            }
            return Err(message);
        }
    };
    let Some(bound) = server.server_addr().to_ip() else {
        let message = format!("cannot serve on {listen}: not a TCP address");
        if let Some(started) = &started {
            let _ = started.send(Err(message.clone()));
        }
        return Err(message);
    };
    if let Ok(mut state) = state.lock() {
        state.set_listen(bound);
    }
    if let Some(started) = started {
        let _ = started.send(Ok(bound));
    }
    serve_on(server, &state, &quit);
    Ok(())
}

struct Parked {
    request: tiny_http::Request,
    session: String,
    after: u64,
    view: u64,
    since: u64,
}

fn serve_on(server: tiny_http::Server, state: &Arc<Mutex<WebState>>, quit: &Arc<AtomicBool>) {
    let mut parked = Vec::new();
    while !quit.load(Ordering::Relaxed) {
        match server.recv_timeout(Duration::from_millis(TICK_MS)) {
            Ok(Some(request)) => handle_request(request, state, &mut parked),
            Ok(None) => {}
            Err(_) => continue,
        }
        answer_parked(&mut parked, state, now_ms());
    }
}

fn handle_request(
    request: tiny_http::Request,
    state: &Arc<Mutex<WebState>>,
    parked: &mut Vec<Parked>,
) {
    let mut request = request;
    let method = request.method().as_str().to_string();
    let path = request.url().to_string();
    let headers = request
        .headers()
        .iter()
        .map(|header| {
            (
                header.field.as_str().to_string(),
                header.value.as_str().to_string(),
            )
        })
        .collect();
    let mut web_request = WebRequest {
        method,
        path,
        headers,
        body: Vec::new(),
    };
    if body_too_large(&web_request) {
        respond(request, WebResponse::text(413, "request body too large"));
        return;
    }
    // An image's body waits for `route` to check who sends it.
    if !web_request.is_image()
        && request
            .as_reader()
            .take((MAX_BODY + 1) as u64)
            .read_to_end(&mut web_request.body)
            .is_err()
    {
        respond(
            request,
            WebResponse::text(400, "cannot read the request body"),
        );
        return;
    }
    if body_too_large(&web_request) {
        respond(request, WebResponse::text(413, "request body too large"));
        return;
    }
    let now = now_ms();
    let routed = {
        let mut state = state.lock().unwrap();
        route(&web_request, &mut state, now)
    };
    match routed {
        Routed::Respond(response) => respond(request, response),
        Routed::Diff(diff) => {
            std::thread::spawn(move || respond(request, diff.answer()));
        }
        Routed::Image(dir) => {
            std::thread::spawn(move || {
                let response = save_image(&dir, request.as_reader());
                respond(request, response);
            });
        }
        Routed::Wait {
            session,
            after,
            view,
        } => parked.push(Parked {
            request,
            session,
            after,
            view,
            since: now,
        }),
    }
}

fn answer_parked(parked: &mut Vec<Parked>, state: &Arc<Mutex<WebState>>, now: u64) {
    let mut index = 0;
    while index < parked.len() {
        let ready = {
            let mut state = state.lock().unwrap();
            state.poll_result(&parked[index], now)
        };
        match ready {
            Some(response) => {
                let parked_request = parked.remove(index);
                respond(parked_request.request, response);
            }
            None => index += 1,
        }
    }
}

fn park_expired(since: u64, now: u64) -> bool {
    now.saturating_sub(since) >= PARK_TIMEOUT_MS
}

fn respond(request: tiny_http::Request, response: WebResponse) {
    let _ = request.respond(to_tiny(response));
}

fn to_tiny(response: WebResponse) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let mut out = tiny_http::Response::from_data(response.body)
        .with_status_code(tiny_http::StatusCode(response.status));
    for (name, value) in response.headers {
        if let Ok(header) = tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            out.add_header(header);
        }
    }
    out
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the operating system random source failed");
    bytes
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hash_hex(value: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(value.as_bytes());
    hex(&digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpStream;
    use std::thread::JoinHandle;

    const NOW: u64 = 1_700_000_000_000;

    fn config() -> WebConfig {
        WebConfig {
            listen: "127.0.0.1:8765".to_string(),
            host_names: vec!["box.example".to_string()],
            lanes: vec!["work".to_string()],
            allow_any_address: false,
        }
    }

    fn state_in(config: WebConfig) -> (tempfile::TempDir, Arc<Mutex<WebState>>) {
        let dir = tempfile::tempdir().unwrap();
        let state = WebState::new(config, dir.path()).unwrap();
        (dir, Arc::new(Mutex::new(state)))
    }

    fn state() -> (tempfile::TempDir, Arc<Mutex<WebState>>) {
        state_in(config())
    }

    fn get(path: &str, host: &str) -> WebRequest {
        WebRequest {
            method: "GET".to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), host.to_string())],
            body: Vec::new(),
        }
    }

    fn post(
        path: &str,
        host: &str,
        origin: Option<&str>,
        cookie: Option<&str>,
        body: &str,
    ) -> WebRequest {
        let mut headers = vec![
            ("Host".to_string(), host.to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Content-Length".to_string(), body.len().to_string()),
        ];
        if let Some(origin) = origin {
            headers.push(("Origin".to_string(), origin.to_string()));
        }
        if let Some(cookie) = cookie {
            headers.push(("Cookie".to_string(), cookie.to_string()));
        }
        WebRequest {
            method: "POST".to_string(),
            path: path.to_string(),
            headers,
            body: body.as_bytes().to_vec(),
        }
    }

    fn call(state: &Arc<Mutex<WebState>>, request: &WebRequest, now: u64) -> Routed {
        route(request, &mut state.lock().unwrap(), now)
    }

    fn answered(state: &Arc<Mutex<WebState>>, request: &WebRequest, now: u64) -> WebResponse {
        match call(state, request, now) {
            Routed::Respond(response) => response,
            _ => panic!("expected a response, not a parked poll"),
        }
    }

    fn paired(state: &Arc<Mutex<WebState>>) -> String {
        state.lock().unwrap().sessions.create(NOW)
    }

    fn cookie(value: &str) -> String {
        format!("{SESSION_COOKIE}={value}")
    }

    fn origin() -> &'static str {
        "http://127.0.0.1:8765"
    }

    fn host() -> &'static str {
        "127.0.0.1:8765"
    }

    fn events_after(state: &Arc<Mutex<WebState>>, cookie: &str, after: u64) -> Routed {
        let request = WebRequest {
            method: "GET".to_string(),
            path: format!("/events?after={after}"),
            headers: vec![
                ("Host".to_string(), host().to_string()),
                ("Cookie".to_string(), cookie.to_string()),
            ],
            body: Vec::new(),
        };
        call(state, &request, NOW)
    }

    fn events_body(state: &Arc<Mutex<WebState>>, cookie: &str, after: u64) -> Value {
        let response = match events_after(state, cookie, after) {
            Routed::Respond(response) => response,
            _ => panic!("expected messages"),
        };
        serde_json::from_slice(&response.body).unwrap()
    }

    fn security_headers(response: &WebResponse) {
        assert_eq!(
            response.header("Content-Security-Policy"),
            Some("default-src 'self'; frame-ancestors 'none'")
        );
        assert_eq!(response.header("X-Frame-Options"), Some("DENY"));
        assert_eq!(response.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(response.header("Referrer-Policy"), Some("no-referrer"));
        assert_eq!(response.header("Cache-Control"), Some("no-store"));
    }

    #[test]
    fn each_allowed_and_refused_listen_range() {
        for accepted in [
            "127.0.0.1:8765",
            "127.9.8.7:1",
            "[::1]:8765",
            "100.64.0.1:8765",
            "100.127.255.255:8765",
            "[fd7a:115c:a1e0::1]:8765",
        ] {
            assert!(check_listen(accepted, false).is_ok(), "{accepted}");
        }
        for refused in [
            "8.8.8.8:80",
            "100.63.255.255:80",
            "100.128.0.1:80",
            "[fd7a:115c:a1e1::1]:80",
        ] {
            let error = check_listen(refused, false).unwrap_err();
            assert!(error.contains("allow_any_address"), "{refused}: {error}");
        }
        let error = check_listen("localhost:8765", false).unwrap_err();
        assert!(error.contains("address"), "{error}");
    }

    #[test]
    fn allow_any_address_lifts_the_range_rule_but_not_unspecified_addresses() {
        assert!(check_listen("8.8.8.8:80", true).is_ok());
        for refused in ["0.0.0.0:8765", "[::]:8765"] {
            let error = check_listen(refused, true).unwrap_err();
            assert!(error.contains("allow_any_address"), "{refused}: {error}");
        }
    }

    #[test]
    fn hosts_compare_without_case_and_require_the_port() {
        let (_dir, state) = state();
        assert_eq!(
            answered(&state, &get("/", "BOX.EXAMPLE:8765"), NOW).status,
            200
        );
        assert_eq!(answered(&state, &get("/", host()), NOW).status, 200);
        assert_eq!(
            answered(&state, &get("/", "box.example:9999"), NOW).status,
            421
        );
        assert_eq!(
            answered(&state, &get("/", "evil.example:8765"), NOW).status,
            421
        );
        assert_eq!(answered(&state, &get("/", "127.0.0.1"), NOW).status, 421);
        assert_eq!(answered(&state, &get("/", ""), NOW).status, 421);
    }

    #[test]
    fn an_ipv6_host_is_matched_in_brackets() {
        let config = WebConfig {
            listen: "[fd7a:115c:a1e0::1]:8765".to_string(),
            host_names: Vec::new(),
            lanes: Vec::new(),
            allow_any_address: false,
        };
        let (_dir, state) = state_in(config);
        assert_eq!(
            answered(&state, &get("/", "[fd7a:115c:a1e0::1]:8765"), NOW).status,
            200
        );
        assert_eq!(
            answered(&state, &get("/", "[FD7A:115C:A1E0::1]:8765"), NOW).status,
            200
        );
        assert_eq!(
            answered(&state, &get("/", "fd7a:115c:a1e0::1:8765"), NOW).status,
            421
        );
        assert_eq!(
            answered(&state, &get("/", "[fd7a:115c:a1e0::2]:8765"), NOW).status,
            421
        );
    }

    #[test]
    fn every_post_needs_an_http_origin_of_an_allowed_host() {
        let (_dir, state) = state();
        let session = paired(&state);
        let body = "{\"text\":\"hello\"}";
        for origin in [
            None,
            Some("null"),
            Some("https://127.0.0.1:8765"),
            Some("http://127.0.0.1:9999"),
            Some("http://evil.example:8765"),
            Some("http://127.0.0.1:8765/"),
        ] {
            let request = post("/send", host(), origin, Some(&cookie(&session)), body);
            assert_eq!(answered(&state, &request, NOW).status, 403, "{origin:?}");
        }
        let request = post(
            "/send",
            host(),
            Some("http://127.0.0.1:8765"),
            Some(&cookie(&session)),
            body,
        );
        assert_eq!(answered(&state, &request, NOW).status, 200);
        assert_eq!(
            answered(&state, &post("/pair", host(), None, None, "{}"), NOW).status,
            403
        );
    }

    #[test]
    fn a_request_without_a_session_gets_401() {
        let (_dir, state) = state();
        assert_eq!(
            answered(&state, &get("/events?after=0", host()), NOW).status,
            401
        );
        let request = post(
            "/send",
            host(),
            Some(origin()),
            Some(&cookie("not-a-session")),
            "{\"text\":\"hi\"}",
        );
        assert_eq!(answered(&state, &request, NOW).status, 401);
    }

    #[test]
    fn security_headers_are_on_every_response() {
        let (_dir, state) = state();
        for request in [
            get("/", host()),
            get("/missing", host()),
            get("/events?after=0", host()),
            get("/", "evil.example:8765"),
        ] {
            let response = answered(&state, &request, NOW);
            security_headers(&response);
        }
        assert_eq!(answered(&state, &get("/", host()), NOW).status, 200);
        assert_eq!(answered(&state, &get("/missing", host()), NOW).status, 404);
    }

    #[test]
    fn a_large_content_length_or_body_gets_413() {
        let (_dir, state) = state();
        let session = paired(&state);
        let mut request = post(
            "/send",
            host(),
            Some(origin()),
            Some(&cookie(&session)),
            "{\"text\":\"hi\"}",
        );
        for (name, value) in &mut request.headers {
            if name.eq_ignore_ascii_case("Content-Length") {
                *value = "20000".to_string();
            }
        }
        assert_eq!(answered(&state, &request, NOW).status, 413);

        let mut request = post("/send", host(), Some(origin()), Some(&cookie(&session)), "");
        request.body = vec![b'x'; MAX_BODY + 1];
        assert_eq!(answered(&state, &request, NOW).status, 413);

        let mut request = post("/send", host(), Some(origin()), Some(&cookie(&session)), "");
        request.body = vec![b' '; MAX_BODY];
        assert_eq!(answered(&state, &request, NOW).status, 400);
    }

    #[test]
    fn pairing_sets_the_cookie_attributes_and_keeps_only_the_hash() {
        let (dir, state) = state();
        let code = state.lock().unwrap().offer_pairing(NOW);
        let body = format!("{{\"code\":\"{code}\"}}");
        let response = answered(
            &state,
            &post("/pair", host(), Some(origin()), None, &body),
            NOW,
        );

        assert_eq!(response.status, 200);
        let set_cookie = response.header("Set-Cookie").unwrap();
        assert!(set_cookie.starts_with("onerig_session="), "{set_cookie}");
        for attribute in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=2592000"] {
            assert!(set_cookie.contains(attribute), "{set_cookie}");
        }
        assert!(!set_cookie.contains("Secure"), "{set_cookie}");

        let value = set_cookie
            .strip_prefix("onerig_session=")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let file = std::fs::read_to_string(dir.path().join(SESSION_FILE)).unwrap();
        assert!(!file.contains(&value), "{file}");
        assert!(file.contains(&hash_hex(&value)), "{file}");
        assert_eq!(file.matches("\"hash\"").count(), 1);

        let send = post(
            "/send",
            host(),
            Some(origin()),
            Some(&cookie(&value)),
            "{\"text\":\"@work fix it\"}",
        );
        assert_eq!(answered(&state, &send, NOW).status, 200);
        let inbound = state.lock().unwrap().take_inbound();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].raw, "@work fix it");
        assert_eq!(
            inbound[0].command,
            RemoteCommand::Lane {
                lane: "work".to_string(),
                task: "fix it".to_string(),
            }
        );

        state.lock().unwrap().push_outbound("an answer");
        let response = match events_after(&state, &cookie(&value), 0) {
            Routed::Respond(response) => response,
            _ => panic!("expected an answer"),
        };
        assert_eq!(response.status, 200);
        assert_eq!(response.header("Content-Type"), Some(CONTENT_JSON));
    }

    #[test]
    fn wrong_codes_expire_and_the_fourth_try_is_closed() {
        {
            let (_dir, state) = state();
            let code = state.lock().unwrap().offer_pairing(NOW);
            let wrong = format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000);
            for expected in [403, 403, 403, 403] {
                let body = format!("{{\"code\":\"{wrong}\"}}");
                let response = answered(
                    &state,
                    &post("/pair", host(), Some(origin()), None, &body),
                    NOW,
                );
                assert_eq!(response.status, expected);
            }
            assert!(state.lock().unwrap().offer.is_none());
        }

        let (_dir, state) = state();
        let code = state.lock().unwrap().offer_pairing(NOW);
        let body = format!("{{\"code\":\"{code}\"}}");
        let response = answered(
            &state,
            &post("/pair", host(), Some(origin()), None, &body),
            NOW + CODE_VALID_MS + 1,
        );
        assert_eq!(response.status, 403);
        assert!(state.lock().unwrap().offer.is_none());
    }

    #[test]
    fn an_expired_session_is_refused_and_unpair_removes_every_session() {
        let (_dir, state) = state();
        let session = paired(&state);
        let response = events_after(&state, &cookie(&session), 0);
        assert!(matches!(response, Routed::Wait { .. }));
        assert_eq!(
            answered(
                &state,
                &get("/events?after=0", host()).with_cookie(&cookie(&session)),
                NOW + SESSION_MS + 1
            )
            .status,
            401
        );

        state.lock().unwrap().revoke_sessions();
        assert_eq!(
            answered(
                &state,
                &get("/events?after=0", host()).with_cookie(&cookie(&session)),
                NOW
            )
            .status,
            401
        );
    }

    #[test]
    fn the_session_file_is_atomic_reloads_on_a_miss_and_keeps_ten() {
        let dir = tempfile::tempdir().unwrap();
        let config = config();
        let mut state = WebState::new(config.clone(), dir.path()).unwrap();
        let mut cookies = Vec::new();
        for _ in 0..11 {
            cookies.push(state.sessions.create(NOW));
        }

        let file = dir.path().join(SESSION_FILE);
        assert!(file.exists());
        assert!(!dir.path().join("web-sessions.json.tmp").exists());
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches("\"hash\"").count(), MAX_SESSIONS);

        assert!(state.sessions.check(&cookies[0], NOW).is_none());
        assert!(state.sessions.check(&cookies[10], NOW).is_some());

        let mut reloaded = WebState::new(config, dir.path()).unwrap();
        assert!(reloaded.sessions.check(&cookies[10], NOW).is_some());
        assert!(reloaded.sessions.check(&cookies[0], NOW).is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    trait WithCookie {
        fn with_cookie(self, cookie: &str) -> Self;
    }

    impl WithCookie for WebRequest {
        fn with_cookie(mut self, cookie: &str) -> Self {
            self.headers
                .push(("Cookie".to_string(), cookie.to_string()));
            self
        }
    }

    #[test]
    fn events_returns_messages_after_n_and_reports_its_boot() {
        let (_dir, state) = state();
        let session = paired(&state);
        for text in ["a", "b", "c"] {
            state.lock().unwrap().push_outbound(text);
        }

        let body = events_body(&state, &cookie(&session), 0);
        let boot = body["boot"].as_str().unwrap().to_string();
        assert_eq!(boot, state.lock().unwrap().boot);
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert_eq!(body["messages"][0]["n"], 1);
        assert_eq!(body["messages"][2]["text"], "c");

        let body = events_body(&state, &cookie(&session), 2);
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][0]["text"], "c");
        assert!(matches!(
            events_after(&state, &cookie(&session), 3),
            Routed::Wait { after: 3, .. }
        ));
    }

    #[test]
    fn events_keeps_the_last_two_hundred_and_restarts_from_the_oldest() {
        let (_dir, state) = state();
        let session = paired(&state);
        for index in 0..205 {
            state.lock().unwrap().push_outbound(&format!("m{index}"));
        }
        let body = events_body(&state, &cookie(&session), 0);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), MAX_OUTBOUND_KEPT);
        assert_eq!(messages[0]["n"], 6);
        assert_eq!(messages[MAX_OUTBOUND_KEPT - 1]["n"], 205);

        let body = events_body(&state, &cookie(&session), 999);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), MAX_OUTBOUND_KEPT);
        assert_eq!(messages[0]["n"], 6);
    }

    #[test]
    fn a_new_boot_is_random_per_state() {
        let (_dir, first) = state();
        let (_dir, second) = state();
        assert_ne!(first.lock().unwrap().boot, second.lock().unwrap().boot);
    }

    #[test]
    fn send_is_answered_while_polls_are_parked() {
        let (_dir, state) = state();
        let session = paired(&state);
        assert!(matches!(
            events_after(&state, &cookie(&session), 0),
            Routed::Wait { .. }
        ));

        let request = post(
            "/send",
            host(),
            Some(origin()),
            Some(&cookie(&session)),
            "{\"text\":\"hello\"}",
        );
        assert_eq!(answered(&state, &request, NOW).status, 200);
        assert_eq!(state.lock().unwrap().take_inbound()[0].raw, "hello");
    }

    #[test]
    fn parking_is_limited_per_session_and_in_all() {
        {
            let (_dir, state) = state();
            let session = paired(&state);
            for _ in 0..MAX_PARKED_PER_SESSION {
                assert!(matches!(
                    events_after(&state, &cookie(&session), 0),
                    Routed::Wait { .. }
                ));
            }
            assert_eq!(
                match events_after(&state, &cookie(&session), 0) {
                    Routed::Respond(response) => response.status,
                    _ => panic!("expected 429"),
                },
                429
            );
        }

        let (_dir, state) = state();
        let mut sessions = Vec::new();
        for _ in 0..5 {
            sessions.push(paired(&state));
        }
        for session in sessions.iter().take(4) {
            for _ in 0..MAX_PARKED_PER_SESSION {
                assert!(matches!(
                    events_after(&state, &cookie(session), 0),
                    Routed::Wait { .. }
                ));
            }
        }
        assert_eq!(
            match events_after(&state, &cookie(&sessions[4]), 0) {
                Routed::Respond(response) => response.status,
                _ => panic!("expected 429"),
            },
            429
        );
    }

    #[test]
    fn a_parked_poll_wakes_on_a_view_change_and_checks_pairing_again() {
        let (_dir, state) = state();
        let session = paired(&state);
        for revoke in [false, true] {
            let Routed::Wait {
                session,
                after,
                view,
            } = events_after(&state, &cookie(&session), 0)
            else {
                panic!("expected a parked poll")
            };
            let poll = Parked {
                request: tiny_http::TestRequest::new().into(),
                session,
                after,
                view,
                since: NOW,
            };
            let mut state = state.lock().unwrap();
            assert!(state.poll_result(&poll, NOW).is_none());
            if revoke {
                state.revoke_sessions();
            } else {
                state.set_status("changed".into(), vec![]);
            }
            let response = state.poll_result(&poll, NOW).unwrap();
            assert_eq!(response.status, if revoke { 401 } else { 200 });
            assert_eq!(state.parked_total, 0);
        }
    }

    #[test]
    fn a_parked_poll_is_answered_after_twenty_seconds() {
        assert!(!park_expired(NOW, NOW + PARK_TIMEOUT_MS - 1));
        assert!(park_expired(NOW, NOW + PARK_TIMEOUT_MS));
    }

    #[test]
    fn outbound_markup_is_returned_as_json_text() {
        let (_dir, state) = state();
        let session = paired(&state);
        let markup = "<img src=x onerror=alert(1)>";
        state.lock().unwrap().push_outbound(markup);

        let response = match events_after(&state, &cookie(&session), 0) {
            Routed::Respond(response) => response,
            _ => panic!("expected messages"),
        };
        assert_eq!(response.header("Content-Type"), Some(CONTENT_JSON));
        assert!(!response.body.starts_with(b"<"));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["messages"][0]["text"], markup);
    }

    #[test]
    fn the_page_avoids_markup_sinks_and_inline_handlers() {
        assert!(PAGE_JS.contains("textContent"));
        assert!(!PAGE_JS.contains("innerHTML"));
        assert!(!PAGE_JS.contains("eval("));
        assert!(!PAGE_JS.contains("onerror"));
        assert!(!PAGE_JS.contains("javascript:"));
        assert!(!PAGE_HTML.contains("onclick"));
        assert!(!PAGE_HTML.contains("onerror"));
        assert!(!PAGE_HTML.contains("<script>"));
        assert!(!PAGE_HTML.contains("<style>"));
        // A stray key must neither start nor end work.
        for id in ["go", "stop"] {
            let button = PAGE_HTML
                .lines()
                .find(|line| line.contains(&format!("<button id=\"{id}\"")))
                .unwrap();
            assert!(!button.contains("aria-keyshortcuts"), "{button}");
        }
    }

    #[test]
    fn the_page_and_its_assets_are_served_from_the_binary() {
        let (_dir, state) = state();
        let response = answered(&state, &get("/", host()), NOW);
        assert_eq!(response.status, 200);
        assert_eq!(response.header("Content-Type"), Some(CONTENT_HTML));
        let page = String::from_utf8_lossy(&response.body);
        assert!(page.contains("onerig"));
        assert!(page.contains("id=\"plots\""));

        let response = answered(&state, &get("/app.js", host()), NOW);
        assert_eq!(response.status, 200);
        assert_eq!(response.header("Content-Type"), Some(CONTENT_JS));
        let js = String::from_utf8_lossy(&response.body);
        assert!(js.contains("textContent"));
        assert!(js.contains("function paintVillage"));

        let response = answered(&state, &get("/app.css", host()), NOW);
        assert_eq!(response.header("Content-Type"), Some(CONTENT_CSS));
    }

    #[test]
    fn a_second_bind_on_the_same_address_reports_port_in_use() {
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = blocker.local_addr().unwrap();
        let (_dir, state) = state();
        let error = serve(addr, state, Arc::new(AtomicBool::new(false))).unwrap_err();
        assert!(error.ends_with("the port is in use"), "{error}");
    }

    struct TestServer {
        addr: SocketAddr,
        state: Arc<Mutex<WebState>>,
        quit: Arc<AtomicBool>,
        thread: Option<JoinHandle<Result<(), String>>>,
        _dir: tempfile::TempDir,
    }

    impl TestServer {
        fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let config = WebConfig {
                listen: "127.0.0.1:0".to_string(),
                host_names: Vec::new(),
                lanes: vec!["work".to_string()],
                allow_any_address: false,
            };
            let state = Arc::new(Mutex::new(WebState::new(config, dir.path()).unwrap()));
            let quit = Arc::new(AtomicBool::new(false));
            let listen = SocketAddr::from(([127, 0, 0, 1], 0));
            let thread_state = Arc::clone(&state);
            let thread_quit = Arc::clone(&quit);
            let thread = std::thread::spawn(move || serve(listen, thread_state, thread_quit));
            let addr = wait_for_addr(&state);
            Self {
                addr,
                state,
                quit,
                thread: Some(thread),
                _dir: dir,
            }
        }

        fn host(&self) -> String {
            format!("127.0.0.1:{}", self.addr.port())
        }

        fn origin(&self) -> String {
            format!("http://{}", self.host())
        }

        fn pair(&self) -> String {
            let code = self.state.lock().unwrap().offer_pairing(now_ms());
            let body = format!("{{\"code\":\"{code}\"}}");
            let response = http(
                self.addr,
                "POST",
                "/pair",
                &self.host(),
                Some(&self.origin()),
                None,
                Some(&body),
            );
            assert!(status(&response) == 200, "{response}");
            let set_cookie = header_value(&response, "set-cookie").unwrap();
            set_cookie
                .strip_prefix("onerig_session=")
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.quit.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn wait_for_addr(state: &Arc<Mutex<WebState>>) -> SocketAddr {
        for _ in 0..300 {
            let addr = state.lock().unwrap().local_addr();
            if addr.port() != 0 {
                return addr;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the test server did not bind");
    }

    fn http(
        addr: SocketAddr,
        method: &str,
        path: &str,
        host: &str,
        origin: Option<&str>,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> String {
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n");
        if let Some(origin) = origin {
            request.push_str(&format!("Origin: {origin}\r\n"));
        }
        if let Some(cookie) = cookie {
            request.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        match body {
            Some(body) => request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )),
            None => request.push_str("\r\n"),
        }
        raw(addr, &request)
    }

    fn raw(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    response.extend_from_slice(&buffer[..read]);
                    if complete(&response) {
                        break;
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(error) => panic!("read failed: {error}"),
            }
        }
        String::from_utf8_lossy(&response).into_owned()
    }

    fn complete(response: &[u8]) -> bool {
        let Some(head) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
            return false;
        };
        let text = String::from_utf8_lossy(&response[..head]);
        let Some(length) = text.lines().find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|value| value.trim().to_string())
        }) else {
            return false;
        };
        length
            .parse::<usize>()
            .is_ok_and(|length| response.len() >= head + 4 + length)
    }

    fn status(response: &str) -> u16 {
        response
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap()
    }

    fn header_value(response: &str, name: &str) -> Option<String> {
        response.lines().find_map(|line| {
            let (field, value) = line.split_once(':')?;
            field
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    #[test]
    fn a_real_server_on_loopback_pairs_and_sends_a_line() {
        let server = TestServer::start();
        let page = http(server.addr, "GET", "/", &server.host(), None, None, None);
        assert_eq!(status(&page), 200, "{page}");

        let session = server.pair();
        let response = http(
            server.addr,
            "POST",
            "/send",
            &server.host(),
            Some(&server.origin()),
            Some(&format!("{SESSION_COOKIE}={session}")),
            Some("{\"text\":\"hello there\"}"),
        );
        assert_eq!(status(&response), 200, "{response}");
        assert!(response.contains("\"accepted\":true"), "{response}");
        let inbound = server.state.lock().unwrap().take_inbound();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].raw, "hello there");
        assert_eq!(
            inbound[0].command,
            RemoteCommand::Planner("hello there".to_string())
        );

        server.state.lock().unwrap().push_outbound("an answer");
        let response = http(
            server.addr,
            "GET",
            "/events?after=0",
            &server.host(),
            None,
            Some(&format!("{SESSION_COOKIE}={session}")),
            None,
        );
        assert_eq!(status(&response), 200, "{response}");
        assert!(response.contains("\"boot\":"), "{response}");
    }

    /// Puts one tab, `s1`, on the page and returns its folder.
    fn show_tab(state: &Arc<Mutex<WebState>>) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        let tab = VillageTab {
            id: "s1".into(),
            folder: folder.path().to_path_buf(),
            ..VillageTab::default()
        };
        state.lock().unwrap().set_status(String::new(), vec![tab]);
        folder
    }

    #[test]
    fn a_diff_needs_a_session_an_open_tab_and_a_task_number() {
        let (_dir, state) = state();
        let folder = show_tab(&state);
        let session = cookie(&paired(&state));
        let ask = |path: &str| get(path, host()).with_cookie(&session);

        let stranger = answered(&state, &get("/diff?tab=s1", host()), NOW);
        assert_eq!(stranger.status, 401);
        assert_eq!(answered(&state, &ask("/diff"), NOW).status, 404);
        assert_eq!(answered(&state, &ask("/diff?tab=s2"), NOW).status, 404);
        let word = answered(&state, &ask("/diff?tab=s1&task=x"), NOW);
        assert_eq!(word.status, 400);
        let Routed::Diff(wanted) = call(&state, &ask("/diff?tab=s1&task=2"), NOW) else {
            panic!("expected a diff");
        };
        assert_eq!(
            wanted,
            DiffRequest {
                folder: folder.path().to_path_buf(),
                run: None,
                task: Some(2),
            }
        );
    }

    #[test]
    fn the_page_never_learns_a_tabs_folder() {
        let (_dir, state) = state();
        let _folder = show_tab(&state);
        let session = paired(&state);
        let ask = get("/events?after=0&view=0", host()).with_cookie(&cookie(&session));
        let body: Value = serde_json::from_slice(&answered(&state, &ask, NOW).body).unwrap();
        assert_eq!(body["village"][0]["id"], "s1");
        assert!(body["village"][0].get("folder").is_none(), "{body}");
    }

    #[test]
    fn settings_need_a_session_and_a_change_wakes_the_page() {
        let (_dir, state) = state();
        let session = cookie(&paired(&state));
        assert_eq!(answered(&state, &get("/settings", host()), NOW).status, 401);
        let setting = Setting {
            key: "run.check".into(),
            kind: onerig_core::settings::Kind::Text,
            choices: &[],
            help: "a command",
            value: "make test".into(),
        };
        let view = state.lock().unwrap().view;
        state.lock().unwrap().set_settings(vec![setting.clone()]);
        let changed = state.lock().unwrap().view;
        assert_ne!(changed, view);
        state.lock().unwrap().set_settings(vec![setting]);
        assert_eq!(state.lock().unwrap().view, changed, "nothing new");

        let ask = get("/settings", host()).with_cookie(&session);
        let body: Value = serde_json::from_slice(&answered(&state, &ask, NOW).body).unwrap();
        assert_eq!(body["settings"][0]["key"], "run.check");
        assert_eq!(body["settings"][0]["kind"], "text");
        assert_eq!(body["settings"][0]["value"], "make test");
    }

    /// `desktop/` is no part of this workspace, but its tests read these files
    /// too: a change here means the window may have to change.
    #[test]
    fn the_desktop_window_is_answered_as_its_fixtures_say() {
        use crate::chat::diff_view::DiffLineKind::*;
        use crate::chat::diff_view::{DiffLine, DiffView};

        let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        let asks = read(include_str!("../../tests/fixtures/window/requests.json"));
        let events = read(include_str!("../../tests/fixtures/window/events.json"));
        let diff = read(include_str!("../../tests/fixtures/window/diff.json"));
        let (_dir, state) = state();

        state.lock().unwrap().offer = Some(WebOffer {
            code: "123456".into(),
            shown_at: NOW,
            tries: 0,
        });
        let sent = |path, cookie, body: &Value| {
            post(path, host(), Some(origin()), cookie, &body.to_string())
        };
        let pair = answered(&state, &sent("/pair", None, &asks["pair"]), NOW);
        assert_eq!(pair.status, 200);
        let session = pair
            .header("Set-Cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap();

        let tab = VillageTab {
            id: "s1".into(),
            title: "retry webhooks".into(),
            project: "shop-api".into(),
            target: true,
            mode: "lead",
            leads: vec!["opus".into()],
            planners: vec!["opus".into()],
            workers: vec!["flash".into(), "codex".into()],
            reviewers: vec!["sonnet".into()],
            busy: Some("run".into()),
            busy_secs: Some(41),
            side: true,
            question: Some("which queue?".into()),
            plan: Some("tyio".into()),
            proposal: Some("plan: retry webhooks".into()),
            phase: Some("executing".into()),
            lane: Some("flash".into()),
            task: Some("back off between tries".into()),
            done: 2,
            total: 5,
            run_usage: Some("in 10 out 2".into()),
            session_usage: Some("in 30 out 6".into()),
            folder: PathBuf::from("/shop"),
            run: Some("r7".into()),
            agents: vec![VillageAgent {
                role: "worker",
                lane: "flash".into(),
                harness: "opencode",
                state: "working",
                task: Some("back off between tries".into()),
                quota: Some("5h 62% left".into()),
            }],
        };
        {
            let mut state = state.lock().unwrap();
            state.set_status("running".into(), vec![tab]);
            (state.boot, state.view, state.next_n) = ("b1".into(), 7, 4);
            state.push_outbound("hello");
        }
        let ask = |path: &Value| get(path.as_str().unwrap(), host()).with_cookie(session);
        let answer = answered(&state, &ask(&asks["events"]), NOW);
        assert_eq!(
            serde_json::from_slice::<Value>(&answer.body).unwrap(),
            events
        );

        let Routed::Diff(wanted) = call(&state, &ask(&asks["diff"]), NOW) else {
            panic!("expected a diff");
        };
        assert_eq!((wanted.run.as_deref(), wanted.task), (Some("r7"), Some(2)));
        let line = |kind, number, text: &str| DiffLine {
            kind,
            number,
            text: text.into(),
        };
        let lines = vec![
            line(File, None, "diff --git a/a b/a"),
            line(Meta, None, "index 1..2"),
            line(Hunk, None, "@@ -1,2 +1,2 @@"),
            line(Removed, Some(1), "-old"),
            line(Added, Some(1), "+new"),
            line(Context, Some(2), " same"),
            line(Note, None, "clipped"),
        ];
        assert_eq!(json!(DiffView::new(" Diff — task 2 ", lines)), diff);

        let send = answered(&state, &sent("/send", Some(session), &asks["send"]), NOW);
        assert_eq!(send.status, 200);
        let line = state.lock().unwrap().take_inbound().remove(0);
        assert_eq!(
            (line.raw.as_str(), line.expected.as_deref()),
            ("hi", Some("s1"))
        );
    }

    #[test]
    fn a_real_server_answers_a_diff_with_the_reason_there_is_none() {
        let server = TestServer::start();
        let _folder = show_tab(&server.state);
        let session = cookie(&server.pair());
        let ask = |path| {
            let host = server.host();
            http(server.addr, "GET", path, &host, None, Some(&session), None)
        };
        let response = ask("/diff?tab=s1");
        assert_eq!(status(&response), 409, "{response}");
        assert!(response.contains("no run in this folder yet"), "{response}");
    }

    #[test]
    fn a_real_server_saves_an_image_and_the_message_names_it() {
        let server = TestServer::start();
        let folder = show_tab(&server.state);
        let images = attachments::dir(folder.path(), "s1");
        let session = cookie(&server.pair());
        let post = |path: &str, cookie: Option<&str>, body: &str| {
            let (host, origin) = (server.host(), server.origin());
            http(
                server.addr,
                "POST",
                path,
                &host,
                Some(&origin),
                cookie,
                Some(body),
            )
        };
        // Over the other requests' limit, and under an image's.
        let gif = format!("GIF89a{}", "x".repeat(MAX_BODY));

        assert_eq!(status(&post("/image?tab=s1", None, &gif)), 401);
        assert_eq!(status(&post("/image?tab=s2", Some(&session), &gif)), 404);
        assert_eq!(status(&post("/image?tab=s1", Some(&session), "text")), 400);
        assert!(!images.exists(), "nothing was saved");

        let response = post("/image?tab=s1", Some(&session), &gif);
        assert_eq!(status(&response), 200, "{response}");
        let answer = response.split("\r\n\r\n").nth(1).unwrap();
        let answer: Value = serde_json::from_str(answer).unwrap();
        let name = answer["name"].as_str().unwrap();
        let path = images.join(name);
        assert_eq!(std::fs::read(&path).unwrap(), gif.as_bytes());

        let send = |image: &str| {
            let body = json!({"text": "", "expected": "s1", "images": [image]});
            status(&post("/send", Some(&session), &body.to_string()))
        };
        assert_eq!(send("../s1"), 400);
        assert_eq!(send(&path.to_string_lossy()), 400);
        assert_eq!(send(name), 200);
        let line = server.state.lock().unwrap().take_inbound().remove(0);
        assert!(line.raw.starts_with("See the attached image(s)"));
        assert!(
            line.raw
                .ends_with(&format!("- [image 1]: {}", path.display())),
            "{}",
            line.raw
        );
    }

    #[test]
    fn a_real_server_refuses_an_image_over_the_limit_before_reading_it() {
        let server = TestServer::start();
        let request = format!(
            "POST /image?tab=s1 HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n",
            server.host(),
            attachments::LIMIT + 1
        );
        assert_eq!(status(&raw(server.addr, &request)), 413);
    }

    #[test]
    fn an_image_that_never_said_its_length_is_still_capped() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = b"GIF89a".as_slice().chain(std::io::repeat(0));
        assert_eq!(save_image(dir.path(), &mut body).status, 413);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_real_server_refuses_a_large_body_before_reading_it() {
        let server = TestServer::start();
        let request = format!(
            "POST /send HTTP/1.1\r\nHost: {}\r\nContent-Length: 20000\r\n\r\n",
            server.host()
        );
        let response = raw(server.addr, &request);
        assert_eq!(status(&response), 413, "{response}");
    }

    #[test]
    fn a_real_server_caps_a_chunked_body() {
        let server = TestServer::start();
        let data = "x".repeat(MAX_BODY + 1000);
        let request = format!(
            "POST /send HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{data}\r\n0\r\n\r\n",
            server.host(),
            data.len()
        );
        let response = raw(server.addr, &request);
        assert_eq!(status(&response), 413, "{response}");
    }

    #[test]
    fn the_page_uses_a_multi_line_prompt_with_guarded_shortcuts() {
        assert!(PAGE_HTML.contains("<textarea id=\"text\""));
        assert!(!PAGE_HTML.contains("<input id=\"text\""));
        assert!(PAGE_JS.contains("event.target.closest(\"input, select, textarea\")"));
        assert!(PAGE_JS.contains("event.key !== \"Enter\" || event.isComposing"));
        assert!(
            PAGE_JS.contains("event.shiftKey || event.ctrlKey || event.altKey || event.metaKey")
        );
        assert!(PAGE_CSS.contains("input, select, textarea { font-size: 16px }"));
        assert!(PAGE_CSS.contains("max-height: 168px"));
    }
}
