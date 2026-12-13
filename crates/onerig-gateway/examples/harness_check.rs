//! The harness check (design section 12): runs one real coding-agent harness
//! through the gateway to a scripted fake upstream that never holds a real
//! key, then records what the harness printed, how long it retried and how
//! onerig classified the failure.
//!
//! ```text
//! cargo run -p onerig-gateway --example harness_check -- \
//!     --harness <claude|opencode|codex> \
//!     --case <out|out-soon|cut|first-error> \
//!     [--bin <program>] [--out <dir>] [--prompt <text>]
//! ```
//!
//! `--case` picks what the fake upstream does:
//! - `out`: every request gets a 429 with `retry-after: 3600`.
//! - `out-soon`: the same, with `retry-after: 20`.
//! - `cut`: a streamed request gets a stream that ends before its final
//!   event; a non-streamed one gets a complete short answer.
//! - `first-error`: a streamed request starts with an error event; a
//!   non-streamed one gets the same failure as a 529 or 503 status.
//!
//! `--bin` defaults to the harness name, `--out` to
//! `target/harness-check/<harness>-<case>`, and `--prompt` to
//! `Reply with the single word ok.` The out directory must be missing or
//! empty; the check never deletes anything.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use onerig_core::adapter::Adapter;
use onerig_core::adapter::claude::Claude;
use onerig_core::adapter::codex::Codex;
use onerig_core::adapter::opencode::OpenCode;
use onerig_core::config;
use onerig_core::gateway;
use onerig_core::halt::Halt;
use onerig_core::harness::HarnessRunner;
use onerig_core::process::Limits as ProcessLimits;
use onerig_core::runner::{HarnessEvent, Job, Outcome, Role, Runner};
use onerig_gateway::config::{Api, GatewayConfig, Group, KeyHeader, Keys, Member, Proxy, Upstream};
use onerig_gateway::serve::{self, Limits, Running};
use serde_json::json;

const USAGE: &str = "usage: harness_check --harness <claude|opencode|codex> \
--case <out|out-soon|cut|first-error> [--bin <program>] [--out <dir>] \
[--prompt <text>]";

const DEFAULT_PROMPT: &str = "Reply with the single word ok.";

const COUNT_TOKENS_BODY: &str = r#"{"input_tokens":10}"#;

/// The upstream answer type `tiny_http` builds from an in-memory body.
type Reply = tiny_http::Response<std::io::Cursor<Vec<u8>>>;

/// The three harnesses the check can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Harness {
    Claude,
    OpenCode,
    Codex,
}

impl Harness {
    const ALL: [Harness; 3] = [Self::Claude, Self::OpenCode, Self::Codex];

    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::Codex => "codex",
        }
    }

    /// Claude speaks the messages API; the other two speak chat and responses.
    fn api(self) -> Api {
        match self {
            Self::Claude => Api::Messages,
            Self::OpenCode => Api::Chat,
            Self::Codex => Api::Responses,
        }
    }
}

/// What the fake upstream does with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    Out,
    OutSoon,
    Cut,
    FirstError,
}

impl Case {
    const ALL: [Case; 4] = [Self::Out, Self::OutSoon, Self::Cut, Self::FirstError];

    fn name(self) -> &'static str {
        match self {
            Self::Out => "out",
            Self::OutSoon => "out-soon",
            Self::Cut => "cut",
            Self::FirstError => "first-error",
        }
    }

    /// The cases that answer a `count_tokens` call like any other request.
    fn counts_as_a_request(self) -> bool {
        matches!(self, Self::Out | Self::OutSoon)
    }

    /// The `retry-after` of the rate-limited cases.
    fn retry_after(self) -> Option<&'static str> {
        match self {
            Self::Out => Some("3600"),
            Self::OutSoon => Some("20"),
            Self::Cut | Self::FirstError => None,
        }
    }
}

#[derive(Debug)]
struct Args {
    harness: Harness,
    case: Case,
    bin: String,
    out: PathBuf,
    prompt: String,
}

#[derive(Default)]
struct RawArgs {
    harness: Option<Harness>,
    case: Option<Case>,
    bin: Option<String>,
    out: Option<PathBuf>,
    prompt: Option<String>,
}

impl RawArgs {
    fn set(&mut self, flag: &str, value: String) -> Result<(), String> {
        match flag {
            "--harness" => {
                self.harness = Some(by_name(&Harness::ALL, Harness::name, &value, "harness")?);
            }
            "--case" => {
                self.case = Some(by_name(&Case::ALL, Case::name, &value, "case")?);
            }
            "--bin" => self.bin = Some(value),
            "--out" => self.out = Some(PathBuf::from(value)),
            "--prompt" => self.prompt = Some(value),
            _ => return Err(format!("unknown argument {flag}")),
        }
        Ok(())
    }

    fn finish(self) -> Result<Args, String> {
        let harness = self.harness.ok_or("missing --harness")?;
        let case = self.case.ok_or("missing --case")?;
        let out = self.out.unwrap_or_else(|| {
            PathBuf::from(format!(
                "target/harness-check/{}-{}",
                harness.name(),
                case.name()
            ))
        });
        Ok(Args {
            harness,
            case,
            bin: self.bin.unwrap_or_else(|| harness.name().to_string()),
            out,
            prompt: self.prompt.unwrap_or_else(|| DEFAULT_PROMPT.to_string()),
        })
    }
}

/// The item of `all` whose name is `value`, or the unknown-name error.
fn by_name<T: Copy>(
    all: &[T],
    name: fn(T) -> &'static str,
    value: &str,
    what: &str,
) -> Result<T, String> {
    all.iter()
        .copied()
        .find(|item| name(*item) == value)
        .ok_or_else(|| format!("unknown {what} {value}"))
}

fn parse_args(argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut raw = RawArgs::default();
    let mut argv = argv;
    while let Some(flag) = argv.next() {
        let value = argv.next().ok_or_else(|| format!("{flag} needs a value"))?;
        raw.set(&flag, value)?;
    }
    raw.finish()
}

/// The message that keeps the check from overwriting an earlier run.
fn occupied(out: &Path) -> Option<String> {
    if !out.exists() {
        return None;
    }
    let empty = std::fs::read_dir(out)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false);
    (!empty).then(|| format!("remove {} first", out.display()))
}

/// The arguments after the program name.
fn arguments() -> impl Iterator<Item = String> {
    std::env::args().skip(1)
}

fn main() {
    std::process::exit(check(arguments(), Instant::now()));
}

/// Runs the check and gives its exit code: 0 when the job ran, 1 when the
/// run failed, and 2 for a bad argument or an out folder that is not empty.
fn check(argv: impl Iterator<Item = String>, started: Instant) -> i32 {
    let args = match prepare(argv) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    match run(&args, started) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("harness_check: {error}");
            1
        }
    }
}

/// Parses the arguments and checks the out folder before anything starts.
fn prepare(argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = parse_args(argv).map_err(|error| format!("{error}\n{USAGE}"))?;
    // The harness runs in `<out>/work`, so every path an adapter hands it
    // must be absolute.
    args.out = std::path::absolute(&args.out)
        .map_err(|error| format!("cannot resolve {}: {error}", args.out.display()))?;
    match occupied(&args.out) {
        Some(message) => Err(message),
        None => Ok(args),
    }
}

fn run(args: &Args, started: Instant) -> Result<(), String> {
    let out = args.out.clone();
    let data_home = out.join("data");
    let work = out.join("work");
    create_dir(&out)?;
    create_dir(&data_home)?;
    create_dir(&work)?;
    create_dir(&out.join("run"))?;

    let api = args.harness.api();
    let mut fake = Fake::start(args.case, api, &out, started)?;
    let mut gateway = Gateway::start(gateway_config(api, &fake.addr), fake_keys(), &data_home)?;
    let base_url = base_url_for(args.harness, &gateway.url());
    let version = version_line(&args.bin);
    let result = run_job(args, &base_url, &data_home, started)?;

    gateway.stop();
    fake.stop();
    let text = summary(args, api, &version, &result, &fake.records(), &data_home);
    let summary_path = out.join("summary.txt");
    std::fs::write(&summary_path, &text)
        .map_err(|error| format!("cannot write {}: {error}", summary_path.display()))?;
    print!("{text}");
    Ok(())
}

fn create_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

/// `claude` puts the gateway in `ANTHROPIC_BASE_URL` and adds the path itself;
/// `opencode` and `codex` expect the `/v1` prefix in the base URL.
fn base_url_for(harness: Harness, gateway_url: &str) -> String {
    match harness {
        Harness::Claude => gateway_url.to_string(),
        Harness::OpenCode | Harness::Codex => format!("{gateway_url}/v1"),
    }
}

/// The first line `bin --version` prints, or `unknown` when it cannot say.
fn version_line(bin: &str) -> String {
    let Ok(output) = Command::new(bin).arg("--version").output() else {
        return "unknown".to_string();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

struct JobResult {
    outcome: Outcome,
    seconds: f64,
}

fn run_job(
    args: &Args,
    base_url: &str,
    data_home: &Path,
    started: Instant,
) -> Result<JobResult, String> {
    let config = parse_onerig_config(args.harness, &args.bin, base_url)?;
    let work = args.out.join("work");
    let mut runner = runner_for(&config, args.harness, data_home, &work);
    let job = job_for(args, &work);
    let events_path = args.out.join("events.txt");
    let mut events = std::fs::File::create(&events_path)
        .map_err(|error| format!("cannot write {}: {error}", events_path.display()))?;
    let job_started = Instant::now();
    let outcome = runner.run("check", &job, &mut |_| {}, &mut |event| {
        write_event(&mut events, started, &event)
    });
    Ok(JobResult {
        outcome,
        seconds: job_started.elapsed().as_secs_f64(),
    })
}

fn write_event(events: &mut std::fs::File, started: Instant, event: &HarnessEvent) {
    let _ = writeln!(events, "{} {event:?}", started.elapsed().as_millis());
}

/// The configuration text of one lane, parsed the way onerig parses its own.
fn parse_onerig_config(
    harness: Harness,
    bin: &str,
    base_url: &str,
) -> Result<config::Config, String> {
    let provider = if harness == Harness::Codex {
        "provider = \"gateway\"\n"
    } else {
        ""
    };
    let text = format!(
        "[roles]\nplanner = [\"check\"]\nworker = [\"check\"]\nreviewer = [\"check\"]\n\n\
         [lanes.check]\nharness = \"{}\"\nbin = \"{}\"\nmodel = \"fake\"\n\
         base_url = \"{}\"\n{provider}",
        harness.name(),
        escape_toml(bin),
        escape_toml(base_url),
    );
    config::parse(&text, false)
        .map_err(|error| format!("cannot parse the onerig configuration: {error}"))
}

/// Escapes a value for a TOML basic string.
fn escape_toml(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds the adapter the way `adapter_for` in `crates/onerig/src/lanes.rs`
/// does, with the same data home so it finds the gateway token itself.
fn runner_for(
    config: &config::Config,
    harness: Harness,
    data_home: &Path,
    work: &Path,
) -> HarnessRunner {
    let lane = config
        .lanes
        .get("check")
        .expect("the parsed configuration has the check lane");
    let adapter: Box<dyn Adapter> = match harness {
        Harness::Claude => Box::new(Claude::new(lane, data_home)),
        Harness::OpenCode => Box::new(OpenCode::new(lane, data_home)),
        Harness::Codex => Box::new(Codex::new("check", lane, data_home)),
    };
    let adapters: BTreeMap<String, Box<dyn Adapter>> =
        BTreeMap::from([("check".to_string(), adapter)]);
    let limits = ProcessLimits {
        idle: config.run.idle_timeout,
        total: config.run.job_timeout,
    };
    HarnessRunner::new(
        adapters,
        limits,
        Halt::new(),
        work.to_path_buf(),
        None,
        true,
    )
}

fn job_for(args: &Args, work: &Path) -> Job {
    Job {
        role: Role::Worker,
        prompt: args.prompt.clone(),
        cwd: work.to_path_buf(),
        run_dir: args.out.join("run"),
        raw_log: args.out.join("harness.log"),
        schema: None,
        resume: None,
        persist: false,
        yolo: false,
    }
}

fn summary(
    args: &Args,
    api: Api,
    version: &str,
    result: &JobResult,
    records: &[Record],
    data_home: &Path,
) -> String {
    let lines = [
        format!("harness: {} {version}", args.harness.name()),
        format!("case: {}", args.case.name()),
        format!("api: {}", api.name()),
        format!("job: {:.1} s", result.seconds),
        format!("outcome: {:?}", result.outcome),
        upstream_line(records),
        format!("gateway log: {}", gateway::log_path(data_home).display()),
        format!("harness output: {}", args.out.join("harness.log").display()),
    ];
    lines.join("\n") + "\n"
}

fn upstream_line(records: &[Record]) -> String {
    let Some(first) = records.first() else {
        return "upstream requests: 0".to_string();
    };
    let last = records.last().unwrap_or(first);
    format!(
        "upstream requests: {}, first at {} ms, last at {} ms",
        records.len(),
        first.ms,
        last.ms
    )
}

/// The gateway the check starts and stops around the job.
struct Gateway {
    running: Option<Running>,
    listen: String,
}

impl Gateway {
    fn start(config: GatewayConfig, keys: Keys, data_home: &Path) -> Result<Gateway, String> {
        let running = serve::start(config, keys, data_home, Limits::default())
            .map_err(|error| format!("cannot start the gateway: {error}"))?;
        Ok(Gateway {
            listen: running.listen.clone(),
            running: Some(running),
        })
    }

    fn url(&self) -> String {
        format!("http://{}", self.listen)
    }

    fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop();
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop();
    }
}

fn gateway_config(api: Api, addr: &str) -> GatewayConfig {
    let base = format!("http://{addr}");
    let url = match api {
        Api::Messages => base,
        Api::Chat | Api::Responses => format!("{base}/v1"),
    };
    let key_header = match api {
        Api::Messages => KeyHeader::XApiKey,
        Api::Chat | Api::Responses => KeyHeader::Bearer,
    };
    let upstream = |name: &str, key_env: &str| Upstream {
        name: name.to_string(),
        api,
        url: url.clone(),
        key_env: Some(key_env.to_string()),
        key_header,
        vendor: "fake".to_string(),
        proxy: Proxy::None,
    };
    let members = vec![
        Member {
            upstream: "fake-a".to_string(),
            model: "fake-model".to_string(),
        },
        Member {
            upstream: "fake-b".to_string(),
            model: "fake-model".to_string(),
        },
    ];
    GatewayConfig {
        listen: "127.0.0.1:0".to_string(),
        upstreams: BTreeMap::from([
            ("fake-a".to_string(), upstream("fake-a", "FAKE_KEY_A")),
            ("fake-b".to_string(), upstream("fake-b", "FAKE_KEY_B")),
        ]),
        groups: BTreeMap::from([(
            "fake".to_string(),
            Group {
                name: "fake".to_string(),
                api,
                members,
            },
        )]),
    }
}

fn fake_keys() -> Keys {
    Keys {
        by_env: BTreeMap::from([
            ("FAKE_KEY_A".to_string(), "fake-key-a".to_string()),
            ("FAKE_KEY_B".to_string(), "fake-key-b".to_string()),
        ]),
        disabled: Vec::new(),
    }
}

/// One request the fake upstream answered.
#[derive(Clone)]
struct Record {
    ms: u128,
    member: String,
    method: String,
    url: String,
    /// Whether the request body asked for an event stream.
    streamed: bool,
}

/// The scripted upstream: answers by case and API, and logs every request.
struct Fake {
    addr: String,
    records: Arc<Mutex<Vec<Record>>>,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    fn start(case: Case, api: Api, out: &Path, started: Instant) -> Result<Fake, String> {
        let server = Arc::new(
            tiny_http::Server::http("127.0.0.1:0")
                .map_err(|error| format!("cannot start the fake upstream: {error}"))?,
        );
        let address = server
            .server_addr()
            .to_ip()
            .ok_or("the fake upstream is not a TCP address")?;
        let addr = match address {
            SocketAddr::V4(address) => format!("{}:{}", address.ip(), address.port()),
            SocketAddr::V6(address) => format!("[{}]:{}", address.ip(), address.port()),
        };
        let records = Arc::new(Mutex::new(Vec::new()));
        let accepting = Arc::clone(&server);
        let log_path = out.join("upstream.txt");
        let thread = {
            let records = Arc::clone(&records);
            std::thread::spawn(move || {
                while let Ok(mut request) = accepting.recv() {
                    let record = take(&mut request, started);
                    records
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(record.clone());
                    append_line(&log_path, &record);
                    let _ = request.respond(answer(case, api, &record.url, record.streamed));
                }
            })
        };
        Ok(Fake {
            addr,
            records,
            server,
            thread: Some(thread),
        })
    }

    fn records(&self) -> Vec<Record> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn stop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reads and drops the body, then reports what the request was.
fn take(request: &mut tiny_http::Request, started: Instant) -> Record {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let member = member_of(request);
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    Record {
        ms: started.elapsed().as_millis(),
        member,
        method,
        url,
        streamed: is_streamed(&body),
    }
}

/// Whether the body is a JSON object whose top-level `stream` is true.
fn is_streamed(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("stream").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// `fake-a` or `fake-b` from the key header, else `unknown`.
fn member_of(request: &tiny_http::Request) -> String {
    for header in request.headers() {
        let name = header.field.as_str().as_str();
        if !name.eq_ignore_ascii_case("x-api-key") && !name.eq_ignore_ascii_case("authorization") {
            continue;
        }
        let value = header.value.as_str();
        if value.contains("fake-key-a") {
            return "fake-a".to_string();
        }
        if value.contains("fake-key-b") {
            return "fake-b".to_string();
        }
    }
    "unknown".to_string()
}

fn append_line(path: &Path, record: &Record) {
    let kind = if record.streamed { "stream" } else { "whole" };
    let line = format!(
        "{} {} {} {} {kind}\n",
        record.ms, record.member, record.method, record.url
    );
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = written {
        eprintln!("harness_check: cannot write {}: {error}", path.display());
    }
}

fn answer(case: Case, api: Api, url: &str, streamed: bool) -> Reply {
    if url.contains("count_tokens") && !case.counts_as_a_request() {
        return plain(200, "application/json", COUNT_TOKENS_BODY);
    }
    if let Some(retry_after) = case.retry_after() {
        return rate_limited(api, retry_after);
    }
    if case == Case::Cut {
        cut_answer(api, streamed)
    } else {
        first_error_answer(api, streamed)
    }
}

/// A cut stream, or the complete short answer a non-streaming retry gets.
fn cut_answer(api: Api, streamed: bool) -> Reply {
    if streamed {
        plain(200, "text/event-stream", cut_body(api))
    } else {
        plain(200, "application/json", complete_body(api))
    }
}

/// A first-error event stream, or the same failure as a status.
fn first_error_answer(api: Api, streamed: bool) -> Reply {
    if streamed {
        plain(200, "text/event-stream", first_error_body(api))
    } else {
        error_status(api)
    }
}

fn plain(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Reply {
    let mut response =
        tiny_http::Response::from_data(body).with_status_code(tiny_http::StatusCode(status));
    response.add_header(header("content-type", content_type));
    response
}

fn rate_limited(api: Api, retry_after: &str) -> Reply {
    let body = match api {
        Api::Messages => json!({
            "type": "error",
            "error": {
                "type": "rate_limit_error",
                "message": "fake upstream: rate limited",
            },
        }),
        Api::Chat | Api::Responses => json!({
            "error": {
                "message": "fake upstream: rate limited",
                "type": "rate_limit_error",
                "code": "rate_limit_exceeded",
            },
        }),
    };
    let mut response = tiny_http::Response::from_data(body.to_string())
        .with_status_code(tiny_http::StatusCode(429));
    response.add_header(header("content-type", "application/json"));
    response.add_header(header("retry-after", retry_after));
    response
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
        .expect("a fixed header is valid")
}

/// A stream that starts well and simply ends before the API's final event.
fn cut_body(api: Api) -> String {
    match api {
        Api::Messages => format!(
            "event: message_start\ndata: {}\n\n\
             event: content_block_start\ndata: {}\n\n\
             event: content_block_delta\ndata: {}\n\n",
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_fake",
                    "type": "message",
                    "role": "assistant",
                    "model": "fake-model",
                    "content": [],
                    "stop_reason": null,
                    "usage": { "input_tokens": 10, "output_tokens": 1 },
                },
            }),
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" },
            }),
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "o" },
            }),
        ),
        Api::Chat => format!(
            "data: {}\n\n",
            json!({
                "id": "chatcmpl-fake",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": "fake-model",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": "o" },
                    "finish_reason": null,
                }],
            }),
        ),
        Api::Responses => format!(
            "event: response.created\ndata: {}\n\n\
             event: response.output_text.delta\ndata: {}\n\n",
            json!({
                "type": "response.created",
                "response": {
                    "id": "resp_fake",
                    "object": "response",
                    "status": "in_progress",
                    "output": [],
                },
            }),
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_fake",
                "output_index": 0,
                "content_index": 0,
                "delta": "o",
            }),
        ),
    }
}

/// A stream whose first event is the one `sse.rs` treats as an error.
fn first_error_body(api: Api) -> String {
    match api {
        Api::Messages => format!(
            "event: error\ndata: {}\n\n",
            json!({
                "type": "error",
                "error": {
                    "type": "overloaded_error",
                    "message": "fake upstream: overloaded",
                },
            }),
        ),
        Api::Chat => format!(
            "data: {}\n\n",
            json!({
                "error": {
                    "message": "fake upstream: overloaded",
                    "type": "server_error",
                },
            }),
        ),
        Api::Responses => format!(
            "event: response.failed\ndata: {}\n\n",
            json!({
                "type": "response.failed",
                "response": {
                    "id": "resp_fake",
                    "object": "response",
                    "status": "failed",
                    "error": {
                        "code": "server_error",
                        "message": "fake upstream: overloaded",
                    },
                },
            }),
        ),
    }
}

/// A complete non-streamed answer, for a retry that did not ask for a stream.
fn complete_body(api: Api) -> String {
    let body = match api {
        Api::Messages => json!({
            "id": "msg_fake",
            "type": "message",
            "role": "assistant",
            "model": "fake-model",
            "content": [{ "type": "text", "text": "ok" }],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": { "input_tokens": 10, "output_tokens": 1 },
        }),
        Api::Chat => json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion",
            "created": 0,
            "model": "fake-model",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "ok" },
                "finish_reason": "stop",
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 1,
                "total_tokens": 11,
            },
        }),
        Api::Responses => json!({
            "id": "resp_fake",
            "object": "response",
            "created_at": 0,
            "status": "completed",
            "model": "fake-model",
            "output": [{
                "type": "message",
                "id": "msg_fake",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": "ok",
                    "annotations": [],
                }],
            }],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 1,
                "total_tokens": 11,
            },
        }),
    };
    body.to_string()
}

/// The `first-error` failure as a plain response, for a non-streamed retry.
fn error_status(api: Api) -> Reply {
    match api {
        Api::Messages => plain(
            529,
            "application/json",
            json!({
                "type": "error",
                "error": {
                    "type": "overloaded_error",
                    "message": "fake upstream: overloaded",
                },
            })
            .to_string(),
        ),
        Api::Chat | Api::Responses => plain(
            503,
            "application/json",
            json!({
                "error": {
                    "message": "fake upstream: overloaded",
                    "type": "server_error",
                    "code": "server_error",
                },
            })
            .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    const APIS: [Api; 3] = [Api::Messages, Api::Chat, Api::Responses];

    fn argv(values: &[&str]) -> std::vec::IntoIter<String> {
        values
            .iter()
            .map(|value| (*value).to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn parse(values: &[&str]) -> Result<Args, String> {
        parse_args(argv(values))
    }

    /// The status, lowercased headers and body text of one fake answer.
    fn reply_parts(reply: Reply) -> (u16, Vec<(String, String)>, String) {
        let status = reply.status_code().0;
        let headers = reply
            .headers()
            .iter()
            .map(|header| {
                (
                    header.field.as_str().as_str().to_ascii_lowercase(),
                    header.value.as_str().to_string(),
                )
            })
            .collect();
        let mut body = String::new();
        reply.into_reader().read_to_string(&mut body).unwrap();
        (status, headers, body)
    }

    fn header_of<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The name and parsed data of every SSE event in `body`.
    fn sse_events(body: &str) -> Vec<(Option<String>, serde_json::Value)> {
        body.split("\n\n")
            .filter(|event| !event.trim().is_empty())
            .map(|event| {
                let name = event
                    .lines()
                    .find_map(|line| line.strip_prefix("event: "))
                    .map(str::to_string);
                let data = event
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .expect("an SSE event has a data line");
                let value = serde_json::from_str(data).expect("the data is JSON");
                (name, value)
            })
            .collect()
    }

    #[test]
    fn parse_args_takes_all_five_flags() {
        let args = parse(&[
            "--harness",
            "opencode",
            "--case",
            "cut",
            "--bin",
            "/bin/stand-in",
            "--out",
            "/tmp/out",
            "--prompt",
            "hello",
        ])
        .unwrap();

        assert_eq!(args.harness, Harness::OpenCode);
        assert_eq!(args.case, Case::Cut);
        assert_eq!(args.bin, "/bin/stand-in");
        assert_eq!(args.out, PathBuf::from("/tmp/out"));
        assert_eq!(args.prompt, "hello");
    }

    #[test]
    fn parse_args_fills_in_the_defaults() {
        let args = parse(&["--harness", "codex", "--case", "out-soon"]).unwrap();

        assert_eq!(args.bin, "codex");
        assert_eq!(
            args.out,
            PathBuf::from("target/harness-check/codex-out-soon")
        );
        assert_eq!(args.prompt, DEFAULT_PROMPT);
    }

    #[test]
    fn parse_args_reports_a_missing_harness_or_case() {
        assert_eq!(parse(&["--case", "out"]).unwrap_err(), "missing --harness");
        assert_eq!(
            parse(&["--harness", "claude"]).unwrap_err(),
            "missing --case"
        );
    }

    #[test]
    fn parse_args_reports_a_flag_without_a_value() {
        assert_eq!(
            parse(&["--harness"]).unwrap_err(),
            "--harness needs a value"
        );
    }

    #[test]
    fn parse_args_reports_an_unknown_flag() {
        assert_eq!(
            parse(&["--other", "x"]).unwrap_err(),
            "unknown argument --other"
        );
    }

    #[test]
    fn parse_args_reports_unknown_harness_and_case_values() {
        assert_eq!(
            parse(&["--harness", "nope"]).unwrap_err(),
            "unknown harness nope"
        );
        assert_eq!(parse(&["--case", "nope"]).unwrap_err(), "unknown case nope");
    }

    #[test]
    fn occupied_asks_for_a_regular_file_to_be_removed() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("not a folder");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(
            occupied(&file).unwrap(),
            format!("remove {} first", file.display())
        );
    }

    #[test]
    fn arguments_are_the_items_after_the_program_name() {
        let mut args = std::env::args();
        let program = args.next().expect("the test binary has a program name");
        let rest: Vec<String> = args.collect();

        let taken: Vec<String> = arguments().collect();

        assert!(!taken.contains(&program));
        assert_eq!(taken, rest);
    }

    #[test]
    fn check_returns_two_for_an_unknown_flag() {
        assert_eq!(check(argv(&["--other", "x"]), Instant::now()), 2);
    }

    #[test]
    fn check_returns_two_for_a_non_empty_out_folder() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a file"), "x").unwrap();
        let out = root.path().display().to_string();

        let code = check(
            argv(&["--harness", "claude", "--case", "out", "--out", &out]),
            Instant::now(),
        );

        assert_eq!(code, 2);
    }

    #[test]
    fn check_returns_one_when_the_run_fails() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("not a folder");
        std::fs::write(&file, "x").unwrap();
        let out = file.join("below").display().to_string();

        let code = check(
            argv(&["--harness", "claude", "--case", "out", "--out", &out]),
            Instant::now(),
        );

        assert_eq!(code, 1);
    }

    #[test]
    fn prepare_makes_a_relative_out_absolute() {
        let relative = format!("target/harness-check-prepare-{}", std::process::id());
        let args = prepare(argv(&[
            "--harness",
            "claude",
            "--case",
            "out",
            "--out",
            relative.as_str(),
        ]))
        .unwrap();

        assert!(args.out.is_absolute());
        assert!(args.out.ends_with(&relative));
    }

    #[test]
    fn by_name_finds_an_item_and_reports_an_unknown_one() {
        assert_eq!(
            by_name(&Case::ALL, Case::name, "cut", "case").unwrap(),
            Case::Cut
        );
        assert_eq!(
            by_name(&Case::ALL, Case::name, "nope", "case").unwrap_err(),
            "unknown case nope"
        );
    }

    #[test]
    fn occupied_accepts_a_missing_or_empty_folder() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(occupied(&root.path().join("missing")), None);

        let empty = root.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(occupied(&empty), None);
    }

    #[test]
    fn occupied_asks_for_a_non_empty_folder_to_be_removed() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a file"), "x").unwrap();

        assert_eq!(
            occupied(root.path()).unwrap(),
            format!("remove {} first", root.path().display())
        );
    }

    #[test]
    fn base_urls_match_each_harness_expected_form() {
        let gateway = "http://127.0.0.1:9";

        assert_eq!(base_url_for(Harness::Claude, gateway), gateway);
        assert_eq!(
            base_url_for(Harness::OpenCode, gateway),
            "http://127.0.0.1:9/v1"
        );
        assert_eq!(
            base_url_for(Harness::Codex, gateway),
            "http://127.0.0.1:9/v1"
        );
    }

    #[test]
    fn gateway_config_points_messages_upstreams_at_the_fake_root() {
        let config = gateway_config(Api::Messages, "127.0.0.1:9");

        assert_eq!(config.upstreams["fake-a"].url, "http://127.0.0.1:9");
        assert_eq!(config.upstreams["fake-b"].url, "http://127.0.0.1:9");
        assert_eq!(config.upstreams["fake-a"].key_header, KeyHeader::XApiKey);
        assert_eq!(
            config.upstreams["fake-a"].key_env.as_deref(),
            Some("FAKE_KEY_A")
        );
        assert_eq!(
            config.upstreams["fake-b"].key_env.as_deref(),
            Some("FAKE_KEY_B")
        );

        let group = &config.groups["fake"];
        assert_eq!(group.api, Api::Messages);
        let members: Vec<&str> = group
            .members
            .iter()
            .map(|member| member.upstream.as_str())
            .collect();
        assert_eq!(members, ["fake-a", "fake-b"]);
        assert!(
            group
                .members
                .iter()
                .all(|member| member.model == "fake-model")
        );
    }

    #[test]
    fn gateway_config_points_chat_upstreams_at_v1_with_a_bearer_key() {
        let config = gateway_config(Api::Chat, "127.0.0.1:9");

        assert_eq!(config.upstreams["fake-a"].url, "http://127.0.0.1:9/v1");
        assert_eq!(config.upstreams["fake-a"].key_header, KeyHeader::Bearer);
        assert_eq!(config.groups["fake"].api, Api::Chat);
    }

    #[test]
    fn answer_answers_every_case_and_api_for_streamed_and_whole_requests() {
        for api in APIS {
            for case in Case::ALL {
                for streamed in [true, false] {
                    let (status, headers, _) =
                        reply_parts(answer(case, api, "/v1/messages", streamed));
                    let content_type = header_of(&headers, "content-type").unwrap_or_default();
                    let expected = match (case, streamed) {
                        (Case::Out | Case::OutSoon, _) => (429, "application/json"),
                        (Case::Cut, true) => (200, "text/event-stream"),
                        (Case::Cut, false) => (200, "application/json"),
                        (Case::FirstError, true) => (200, "text/event-stream"),
                        (Case::FirstError, false) if api == Api::Messages => {
                            (529, "application/json")
                        }
                        (Case::FirstError, false) => (503, "application/json"),
                    };
                    assert_eq!(
                        (status, content_type),
                        expected,
                        "{case:?} {api:?} streamed={streamed}"
                    );
                }
            }
        }
    }

    #[test]
    fn count_tokens_is_rate_limited_in_the_out_cases_and_answered_in_the_others() {
        for api in APIS {
            for case in [Case::Out, Case::OutSoon] {
                let (status, _, _) =
                    reply_parts(answer(case, api, "/v1/messages/count_tokens", true));
                assert_eq!(status, 429, "{case:?} {api:?}");
            }
            for case in [Case::Cut, Case::FirstError] {
                for streamed in [true, false] {
                    let (status, headers, body) =
                        reply_parts(answer(case, api, "/v1/messages/count_tokens", streamed));
                    assert_eq!(status, 200, "{case:?} {api:?}");
                    assert_eq!(
                        header_of(&headers, "content-type"),
                        Some("application/json"),
                        "{case:?} {api:?}"
                    );
                    assert_eq!(body, COUNT_TOKENS_BODY, "{case:?} {api:?}");
                }
            }
        }
    }

    #[test]
    fn answer_sends_the_expected_retry_after_for_the_rate_limited_cases() {
        for (case, expected) in [(Case::Out, "3600"), (Case::OutSoon, "20")] {
            for streamed in [true, false] {
                let (_, headers, _) =
                    reply_parts(answer(case, Api::Messages, "/v1/messages", streamed));
                assert_eq!(
                    header_of(&headers, "retry-after"),
                    Some(expected),
                    "{case:?}"
                );
            }
        }
    }

    #[test]
    fn the_cut_body_has_no_final_event_and_no_error() {
        for api in APIS {
            let mut tracker = onerig_gateway::sse::Tracker::new(api);
            tracker.feed(cut_body(api).as_bytes());

            assert!(!tracker.saw_final(), "{api:?}");
            assert_eq!(tracker.error(), None, "{api:?}");
        }
    }

    #[test]
    fn the_first_error_body_makes_the_gateway_fail_over_for_every_api() {
        for api in APIS {
            let mut tracker = onerig_gateway::sse::Tracker::new(api);
            tracker.feed(first_error_body(api).as_bytes());

            let kind = tracker.error().expect("an error event");
            let verdict = onerig_gateway::verdict::of_first_event(kind, &[], 0);
            assert!(verdict.fails_over(), "{api:?} {kind}");
        }
    }

    #[test]
    fn the_complete_body_is_json_for_every_api() {
        for api in APIS {
            serde_json::from_str::<serde_json::Value>(&complete_body(api))
                .unwrap_or_else(|error| panic!("{api:?}: {error}"));
        }
    }

    #[test]
    fn the_cut_bodies_keep_their_captured_events_and_names() {
        assert_eq!(
            sse_events(&cut_body(Api::Messages)),
            vec![
                (
                    Some("message_start".to_string()),
                    json!({
                        "type": "message_start",
                        "message": {
                            "id": "msg_fake",
                            "type": "message",
                            "role": "assistant",
                            "model": "fake-model",
                            "content": [],
                            "stop_reason": null,
                            "usage": { "input_tokens": 10, "output_tokens": 1 },
                        },
                    }),
                ),
                (
                    Some("content_block_start".to_string()),
                    json!({
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": { "type": "text", "text": "" },
                    }),
                ),
                (
                    Some("content_block_delta".to_string()),
                    json!({
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "text_delta", "text": "o" },
                    }),
                ),
            ]
        );
        assert_eq!(
            sse_events(&cut_body(Api::Chat)),
            vec![(
                None,
                json!({
                    "id": "chatcmpl-fake",
                    "object": "chat.completion.chunk",
                    "created": 0,
                    "model": "fake-model",
                    "choices": [{
                        "index": 0,
                        "delta": { "role": "assistant", "content": "o" },
                        "finish_reason": null,
                    }],
                }),
            )]
        );
        assert_eq!(
            sse_events(&cut_body(Api::Responses)),
            vec![
                (
                    Some("response.created".to_string()),
                    json!({
                        "type": "response.created",
                        "response": {
                            "id": "resp_fake",
                            "object": "response",
                            "status": "in_progress",
                            "output": [],
                        },
                    }),
                ),
                (
                    Some("response.output_text.delta".to_string()),
                    json!({
                        "type": "response.output_text.delta",
                        "item_id": "msg_fake",
                        "output_index": 0,
                        "content_index": 0,
                        "delta": "o",
                    }),
                ),
            ]
        );
    }

    #[test]
    fn the_complete_bodies_keep_their_captured_values() {
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&complete_body(Api::Messages)).unwrap(),
            json!({
                "id": "msg_fake",
                "type": "message",
                "role": "assistant",
                "model": "fake-model",
                "content": [{ "type": "text", "text": "ok" }],
                "stop_reason": "end_turn",
                "stop_sequence": null,
                "usage": { "input_tokens": 10, "output_tokens": 1 },
            })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&complete_body(Api::Chat)).unwrap(),
            json!({
                "id": "chatcmpl-fake",
                "object": "chat.completion",
                "created": 0,
                "model": "fake-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "ok" },
                    "finish_reason": "stop",
                }],
                "usage": {
                    "prompt_tokens": 10,
                    "completion_tokens": 1,
                    "total_tokens": 11,
                },
            })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&complete_body(Api::Responses)).unwrap(),
            json!({
                "id": "resp_fake",
                "object": "response",
                "created_at": 0,
                "status": "completed",
                "model": "fake-model",
                "output": [{
                    "type": "message",
                    "id": "msg_fake",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "ok",
                        "annotations": [],
                    }],
                }],
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 1,
                    "total_tokens": 11,
                },
            })
        );
    }

    #[test]
    fn the_fake_upstream_records_members_and_stream_flags() {
        let out = tempfile::tempdir().unwrap();
        let mut fake = Fake::start(Case::Cut, Api::Messages, out.path(), Instant::now()).unwrap();
        let url = format!("http://{}/v1/messages", fake.addr);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .proxy(None)
            .build()
            .into();

        let requests = [
            (Some(("x-api-key", "fake-key-a")), r#"{"stream":true}"#),
            (Some(("authorization", "Bearer fake-key-b")), "{}"),
            (None, "not json"),
        ];
        for (key, body) in requests {
            let mut request = agent.post(&url).header("content-type", "application/json");
            if let Some((name, value)) = key {
                request = request.header(name, value);
            }
            let mut response = request.send(body).unwrap();
            response.body_mut().read_to_vec().unwrap();
        }
        fake.stop();

        let records = fake.records();
        let members: Vec<&str> = records
            .iter()
            .map(|record| record.member.as_str())
            .collect();
        let streamed: Vec<bool> = records.iter().map(|record| record.streamed).collect();
        assert_eq!(members, ["fake-a", "fake-b", "unknown"]);
        assert_eq!(streamed, [true, false, false]);

        let text = std::fs::read_to_string(out.path().join("upstream.txt")).unwrap();
        let words: Vec<&str> = text
            .lines()
            .map(|line| line.split_whitespace().nth(4).unwrap())
            .collect();
        assert_eq!(words, ["stream", "whole", "whole"]);
    }

    #[test]
    fn upstream_line_says_zero_or_the_first_and_last_times() {
        assert_eq!(upstream_line(&[]), "upstream requests: 0");

        let records = [
            Record {
                ms: 12,
                member: "fake-a".to_string(),
                method: "POST".to_string(),
                url: "/v1/messages".to_string(),
                streamed: true,
            },
            Record {
                ms: 345,
                member: "fake-b".to_string(),
                method: "POST".to_string(),
                url: "/v1/messages".to_string(),
                streamed: false,
            },
        ];
        assert_eq!(
            upstream_line(&records),
            "upstream requests: 2, first at 12 ms, last at 345 ms"
        );
    }

    #[test]
    fn summary_names_the_harness_case_api_outcome_and_paths() {
        let args = Args {
            harness: Harness::OpenCode,
            case: Case::Cut,
            bin: "opencode".to_string(),
            out: PathBuf::from("/tmp/check"),
            prompt: DEFAULT_PROMPT.to_string(),
        };
        let result = JobResult {
            outcome: Outcome::Done {
                text: "ok".to_string(),
                structured: None,
            },
            seconds: 2.0,
        };

        let text = summary(&args, Api::Chat, "9.9.9", &result, &[], Path::new("/data"));

        // Joined, not written out, so the separators match on Windows too.
        let log = Path::new("/data")
            .join("onerig")
            .join("gateway")
            .join("log.jsonl");
        let output = Path::new("/tmp/check").join("harness.log");
        for line in [
            "harness: opencode 9.9.9".to_string(),
            "case: cut".to_string(),
            "api: chat".to_string(),
            "job: 2.0 s".to_string(),
            "outcome: Done".to_string(),
            "upstream requests: 0".to_string(),
            format!("gateway log: {}", log.display()),
            format!("harness output: {}", output.display()),
        ] {
            assert!(text.contains(&line), "missing {line:?} in {text:?}");
        }
    }

    #[test]
    fn version_line_is_unknown_for_a_missing_program() {
        assert_eq!(
            version_line("onerig-no-such-harness-for-the-check"),
            "unknown"
        );
    }

    #[cfg(unix)]
    fn stand_in_harness() -> (tempfile::TempDir, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("stand-in-harness");
        let calls = root.path().join("calls.txt");
        let text = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "{calls}"
if [ "$1" = "--version" ]; then
  echo "9.9.9 (stand-in)"
  exit 0
fi
cat >/dev/null
echo '{{"type":"result","subtype":"success","is_error":false,"result":"ok"}}'
exit 0
"#,
            calls = calls.display()
        );
        std::fs::write(&script, text).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        (root, script, calls)
    }

    #[cfg(unix)]
    #[test]
    fn check_returns_zero_for_the_stand_in_harness() {
        let (root, script, _calls) = stand_in_harness();
        let out = root.path().join("check-out");

        let code = check(
            [
                "--harness".to_string(),
                "claude".to_string(),
                "--case".to_string(),
                "out".to_string(),
                "--bin".to_string(),
                script.display().to_string(),
                "--out".to_string(),
                out.display().to_string(),
            ]
            .into_iter(),
            Instant::now(),
        );

        assert_eq!(code, 0);
        assert!(out.join("summary.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn run_writes_a_summary_for_every_harness() {
        for harness in Harness::ALL {
            let (root, script, calls) = stand_in_harness();
            let args = Args {
                harness,
                case: Case::Out,
                bin: script.display().to_string(),
                out: root.path().join("out"),
                prompt: DEFAULT_PROMPT.to_string(),
            };

            run(&args, Instant::now()).unwrap();

            let text = std::fs::read_to_string(args.out.join("summary.txt")).unwrap();
            assert!(
                text.contains(&format!("harness: {} 9.9.9 (stand-in)", harness.name())),
                "{text}"
            );
            assert!(text.contains("case: out"), "{text}");
            assert!(
                args.out.join("harness.log").is_file(),
                "{harness:?} did not keep its raw output"
            );
            if harness == Harness::Claude {
                assert!(text.contains("outcome: Done"), "{text}");
                let recorded = std::fs::read_to_string(&calls).unwrap();
                assert!(recorded.contains("--no-session-persistence"), "{recorded}");
            }
        }
    }
}
