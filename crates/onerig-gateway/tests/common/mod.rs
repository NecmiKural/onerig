//! Helpers shared by the gateway integration tests: a fake upstream, the
//! gateway starter and the raw HTTP client.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onerig_gateway::config::{Api, GatewayConfig, Group, KeyHeader, Keys, Member, Proxy, Upstream};
use onerig_gateway::serve::{self, Limits, Running};

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone)]
pub enum Reply {
    Plain {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Stream {
        content_type: String,
        pieces: Vec<Vec<u8>>,
    },
    /// An event stream whose body is a `Read` the test controls: pieces go
    /// down `commands`, and `ended` counts the bodies that have ended (the
    /// commands ran out or the gateway stopped reading).
    Controlled {
        content_type: String,
        commands: Arc<Mutex<Receiver<Command>>>,
        ended: Arc<AtomicUsize>,
    },
}

/// One step of a [`Reply::Controlled`] body.
#[derive(Debug)]
pub enum Command {
    /// The next bytes of the body.
    Data(Vec<u8>),
    /// Wait before asking for more (an upstream that has nothing yet).
    Pause(Duration),
    /// The body ends.
    End,
}

/// A controlled event-stream reply and the sender that drives it.
pub fn controlled_stream() -> (Sender<Command>, Reply, Arc<AtomicUsize>) {
    let (sender, receiver) = channel();
    let ended = Arc::new(AtomicUsize::new(0));
    let reply = Reply::Controlled {
        content_type: "text/event-stream".to_string(),
        commands: Arc::new(Mutex::new(receiver)),
        ended: Arc::clone(&ended),
    };
    (sender, reply, ended)
}

/// A thread that sends a tick event every 50 ms until the flag is set or a
/// send fails.
pub fn produce_ticks(sender: Sender<Command>) -> (Arc<AtomicBool>, JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if sender
                    .send(Command::Data(b"data: tick\n\n".to_vec()))
                    .is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    (stop, thread)
}

/// Waits until a controlled body has ended: the gateway closed the
/// upstream connection, so whatever it does when a stream ends has run.
pub fn wait_until_ended(ended: &AtomicUsize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while ended.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "the fake kept producing after the harness left"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Reply {
    pub fn plain(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::Plain {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn with_headers(status: u16, headers: Vec<(&str, &str)>, body: impl Into<Vec<u8>>) -> Self {
        Self::Plain {
            status,
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.into(),
        }
    }

    pub fn stream(pieces: Vec<Vec<u8>>) -> Self {
        Self::Stream {
            content_type: "text/event-stream".to_string(),
            pieces,
        }
    }
}

struct ControlledReader {
    commands: Arc<Mutex<Receiver<Command>>>,
    pending: Vec<u8>,
    at: usize,
}

impl Read for ControlledReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.at >= self.pending.len() {
            self.pending.clear();
            self.at = 0;
            match self.commands.lock().unwrap().recv() {
                Ok(Command::Data(data)) => self.pending = data,
                Ok(Command::Pause(duration)) => std::thread::sleep(duration),
                Ok(Command::End) | Err(_) => return Ok(0),
            }
        }
        let read = (self.pending.len() - self.at).min(buffer.len());
        buffer[..read].copy_from_slice(&self.pending[self.at..self.at + read]);
        self.at += read;
        Ok(read)
    }
}

pub struct Fake {
    addr: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    pub fn start(handler: impl Fn(Recorded) -> Reply + Send + 'static) -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let addr = match server.server_addr().to_ip().unwrap() {
            SocketAddr::V4(address) => format!("{}:{}", address.ip(), address.port()),
            SocketAddr::V6(address) => format!("[{}]:{}", address.ip(), address.port()),
        };
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let accepting = Arc::clone(&server);
        let records = Arc::clone(&recorded);
        let thread = std::thread::spawn(move || {
            while let Ok(mut request) = accepting.recv() {
                let method = request.method().as_str().to_string();
                let url = request.url().to_string();
                let headers = request
                    .headers()
                    .iter()
                    .map(|header| {
                        (
                            header.field.as_str().to_string().to_ascii_lowercase(),
                            header.value.as_str().to_string(),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut body = Vec::new();
                let _ = request.as_reader().read_to_end(&mut body);
                let record = Recorded {
                    method,
                    url,
                    headers,
                    body,
                };
                records.lock().unwrap().push(record.clone());
                match handler(record) {
                    Reply::Plain {
                        status,
                        headers,
                        body,
                    } => {
                        let mut response = tiny_http::Response::from_data(body)
                            .with_status_code(tiny_http::StatusCode(status));
                        for (name, value) in headers {
                            let header =
                                tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
                                    .unwrap();
                            response.add_header(header);
                        }
                        let _ = request.respond(response);
                    }
                    Reply::Stream {
                        content_type,
                        pieces,
                    } => {
                        let mut writer = request.into_writer();
                        let _ = write!(
                            writer,
                            "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ntransfer-encoding: chunked\r\n\r\n"
                        );
                        for piece in &pieces {
                            let _ = write!(writer, "{:x}\r\n", piece.len());
                            let _ = writer.write_all(piece);
                            let _ = writer.write_all(b"\r\n");
                            let _ = writer.flush();
                        }
                        let _ = writer.write_all(b"0\r\n\r\n");
                        let _ = writer.flush();
                    }
                    Reply::Controlled {
                        content_type,
                        commands,
                        ended,
                    } => {
                        let mut writer = request.into_writer();
                        let _ = write!(
                            writer,
                            "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ntransfer-encoding: chunked\r\n\r\n"
                        );
                        let mut reader = ControlledReader {
                            commands,
                            pending: Vec::new(),
                            at: 0,
                        };
                        let mut buffer = [0u8; 8 * 1024];
                        loop {
                            match reader.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(read) => {
                                    if write!(writer, "{read:x}\r\n").is_err()
                                        || writer.write_all(&buffer[..read]).is_err()
                                        || writer.write_all(b"\r\n").is_err()
                                        || writer.flush().is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let _ = writer.write_all(b"0\r\n\r\n");
                        let _ = writer.flush();
                        ended.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        });
        Self {
            addr,
            recorded,
            server,
            thread: Some(thread),
        }
    }

    pub fn records(&self) -> Vec<Recorded> {
        self.recorded.lock().unwrap().clone()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub struct Gateway {
    running: Option<Running>,
    data_home: tempfile::TempDir,
    pub token: String,
}

impl Gateway {
    pub fn start(config: GatewayConfig, keys: Keys, max_requests: usize) -> Self {
        let limits = Limits {
            max_requests,
            ..Limits::default()
        };
        Self::start_with(config, keys, limits)
    }

    pub fn start_with(config: GatewayConfig, keys: Keys, limits: Limits) -> Self {
        let data_home = tempfile::tempdir().unwrap();
        let running = serve::start(config, keys, data_home.path(), limits).unwrap();
        let token =
            std::fs::read_to_string(onerig_core::gateway::token_path(data_home.path())).unwrap();
        Self {
            running: Some(running),
            data_home,
            token,
        }
    }

    pub fn listen(&self) -> &str {
        &self.running.as_ref().unwrap().listen
    }

    pub fn data_home(&self) -> &std::path::Path {
        self.data_home.path()
    }

    /// Stops the server (which removes its status file) and keeps the data
    /// home, so a test can look at what the stop left behind.
    pub fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop();
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.listen(), path)
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop();
        }
    }
}

pub fn client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .build()
        .into()
}

pub fn upstream_named(name: &str, api: Api, fake: &Fake, key_header: KeyHeader) -> Upstream {
    let url = match api {
        Api::Messages => fake.url(""),
        Api::Responses | Api::Chat => fake.url("/v1"),
    };
    Upstream {
        name: name.to_string(),
        api,
        url,
        key_env: Some(format!("{}_KEY", name.to_uppercase())),
        key_header,
        vendor: "fake".to_string(),
        proxy: Proxy::None,
    }
}

pub fn group(name: &str, api: Api, members: &[(&str, &str)]) -> Group {
    Group {
        name: name.to_string(),
        api,
        members: members
            .iter()
            .map(|(upstream, model)| Member {
                upstream: upstream.to_string(),
                model: model.to_string(),
            })
            .collect(),
    }
}

pub fn config(listen: &str, upstreams: Vec<Upstream>, groups: Vec<Group>) -> GatewayConfig {
    GatewayConfig {
        listen: listen.to_string(),
        upstreams: upstreams
            .into_iter()
            .map(|upstream| (upstream.name.clone(), upstream))
            .collect(),
        groups: groups
            .into_iter()
            .map(|group| (group.name.clone(), group))
            .collect(),
    }
}

pub fn keys_for(members: &[(&str, &str)]) -> Keys {
    Keys {
        by_env: members
            .iter()
            .map(|(name, key)| (format!("{}_KEY", name.to_uppercase()), key.to_string()))
            .collect(),
        disabled: Vec::new(),
    }
}

pub fn empty_keys() -> Keys {
    Keys {
        by_env: BTreeMap::new(),
        disabled: Vec::new(),
    }
}

pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

pub fn response_parts(
    response: ureq::http::Response<ureq::Body>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let mut response = response;
    let body = response.body_mut().read_to_vec().unwrap();
    (status, headers, body)
}

pub fn post_text(
    gateway: &Gateway,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut request = client()
        .post(&gateway.url(path))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = request.send(body).unwrap();
    response_parts(response)
}

#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub fn raw_post(host: &str, path: &str, token: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut request = head.into_bytes();
    request.extend_from_slice(body);
    request
}

pub fn raw_exchange(addr: &str, request: &[u8]) -> RawResponse {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request).unwrap();
    let mut reader = BufReader::new(stream);
    read_response(&mut reader)
}

pub fn read_response(reader: &mut impl BufRead) -> RawResponse {
    let (status, headers) = read_head(reader);
    let chunked = headers
        .iter()
        .any(|(name, value)| name == "transfer-encoding" && value.contains("chunked"));
    let body = if chunked {
        read_body(reader)
    } else {
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .map(|(_, value)| value.parse::<usize>().unwrap())
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        body
    };
    RawResponse { status, body }
}

pub fn read_head(reader: &mut impl BufRead) -> (u16, Vec<(String, String)>) {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line
        .split_whitespace()
        .nth(1)
        .expect("a status line")
        .parse()
        .expect("a status code");
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').expect("a header");
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    (status, headers)
}

/// The next chunk of a chunked body, or None at its terminator.
pub fn read_chunk(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let line = line.trim_end_matches(['\r', '\n']);
    let size = usize::from_str_radix(line.split(';').next().unwrap().trim(), 16).unwrap();
    if size == 0 {
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim_end_matches(['\r', '\n']).is_empty() {
                break;
            }
        }
        return None;
    }
    let mut chunk = vec![0u8; size];
    reader.read_exact(&mut chunk).unwrap();
    let mut end = [0u8; 2];
    reader.read_exact(&mut end).unwrap();
    Some(chunk)
}

/// Chunks up to and including the first blank line: one event.
pub fn read_event(reader: &mut impl BufRead) -> Vec<u8> {
    let mut event = Vec::new();
    while !event.windows(2).any(|window| window == b"\n\n") {
        match read_chunk(reader) {
            Some(chunk) => event.extend_from_slice(&chunk),
            None => break,
        }
    }
    event
}

/// Every chunk up to the terminator.
pub fn read_body(reader: &mut impl BufRead) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(chunk) = read_chunk(reader) {
        body.extend_from_slice(&chunk);
    }
    body
}

/// Sends `request` on a new connection and reads the response head.
pub fn connect(
    addr: &str,
    request: &[u8],
) -> (TcpStream, BufReader<TcpStream>, u16, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    stream.write_all(request).unwrap();
    let (status, headers) = read_head(&mut reader);
    (stream, reader, status, headers)
}
