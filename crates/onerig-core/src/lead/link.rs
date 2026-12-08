//! The local link between `onerig mcp` and the chat screen (design section 7):
//! an endpoint file, a Unix socket or a loopback TCP port, one token per link
//! start, and one newline-delimited JSON request per connection.
//!
//! The screen owns the [`Listener`]; the harness process owns a [`Client`].
//! They meet in the session directory (already `0700`), whose `mcp.json` names
//! the transport, the address and a 32-byte token. The token is the boundary on
//! both platforms; on Unix the socket's owner uid and mode add the second check,
//! and on Windows the endpoint file sits in the user's own data home, so its
//! access control list is the check.
//!
//! ```text
//! client → {"v":1,"token":"<64 hex>","tool":"delegate","args":{…}}
//! server → {"v":1,"ok":true,"result":{…}}
//!        | {"v":1,"ok":false,"error":"unauthorized"|"stopping"|"gone"}
//! ```
//!
//! The server checks no token itself: [`Conn::read_request`] hands back what the
//! peer sent, and the caller compares it with [`token_eq`], so a wrong token is
//! answered before any tool runs.

use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(not(unix))]
use std::net::TcpListener;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// The longest request or reply line, in bytes; a longer line closes the link.
pub const MAX_LINE: usize = 256 * 1024;

/// The endpoint file's version and the version of every wire line.
const VERSION: u32 = 1;
/// The token is 32 random bytes, written as 64 lower-case hex characters.
const TOKEN_BYTES: usize = 32;
const ENDPOINT_FILE: &str = "mcp.json";
/// A larger endpoint file is a damaged one, not a link.
const ENDPOINT_LIMIT: u64 = 64 * 1024;
/// A loopback connect either succeeds at once or is not going to.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Everything that can go wrong on the link, said in a sentence a screen or a
/// harness can print as it is.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// No `mcp.json`, so no link is running for this session.
    #[error("the chat screen for session {} is not running", session.display())]
    NoEndpoint { session: PathBuf },
    #[error("the endpoint file {} is not valid: {reason}", path.display())]
    BadEndpoint { path: PathBuf, reason: String },
    /// The link was refused before a byte was sent, with the check that failed.
    #[error("refused the link at {}: {reason}", path.display())]
    Refused { path: PathBuf, reason: String },
    /// Another link for this session is still accepting connections.
    #[error("a link for this session is already running: {}", path.display())]
    InUse { path: PathBuf },
    /// Any input or output failure, with the step that failed.
    #[error("{what}: {source}")]
    Io {
        what: String,
        #[source]
        source: io::Error,
    },
    /// A line over [`MAX_LINE`], which closes the connection.
    #[error("the request line is longer than {limit} bytes")]
    TooLarge { limit: usize },
    #[error("the link closed before a line arrived")]
    Closed,
    #[error("the link's protocol is broken: {0}")]
    Protocol(String),
    /// The operating system's random source failed, so no token exists.
    #[error("no random bytes for the link token: {0}")]
    Random(String),
}

/// Where the screen listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// A Unix socket in the session directory.
    Unix,
    /// A TCP port bound to 127.0.0.1, where `std` has no Unix sockets.
    Tcp,
}

/// The endpoint file: everything a client needs to reach the screen's link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Endpoint {
    /// The format's version; a reader refuses any other.
    pub v: u32,
    /// The session id, so a stale file for another session is visible as such.
    pub session: String,
    pub pid: u32,
    pub transport: Transport,
    /// The socket path; empty for [`Transport::Tcp`].
    pub path: PathBuf,
    /// The port; 0 for [`Transport::Unix`].
    pub port: u16,
    /// 64 lower-case hex characters from 32 random bytes.
    pub token: String,
}

impl Endpoint {
    /// The endpoint file of a session directory: `<dir>/mcp.json`.
    pub fn file(session_dir: &Path) -> PathBuf {
        session_dir.join(ENDPOINT_FILE)
    }

    /// Reads and structurally checks the endpoint file. A missing file is
    /// [`LinkError::NoEndpoint`], which names the session.
    pub fn read(session_dir: &Path) -> Result<Endpoint, LinkError> {
        let path = Self::file(session_dir);
        let bytes = match crate::nofollow::read_regular(&path, ENDPOINT_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(LinkError::NoEndpoint {
                    session: session_dir.to_path_buf(),
                });
            }
            Err(error) => return Err(io_error(format!("cannot read {}", path.display()), error)),
        };
        let endpoint: Endpoint =
            serde_json::from_slice(&bytes).map_err(|error| LinkError::BadEndpoint {
                path: path.clone(),
                reason: format!("it is not JSON: {error}"),
            })?;
        if endpoint.v != VERSION {
            return Err(LinkError::BadEndpoint {
                path,
                reason: format!("its version is {}, not {VERSION}", endpoint.v),
            });
        }
        Ok(endpoint)
    }

    /// Writes the endpoint file atomically (a temporary name, then a rename) so
    /// a reader never sees half a file; on Unix it is `0600`.
    ///
    /// This overwrites blindly: refusing a live link belongs to
    /// [`Listener::bind`], which probes the existing one first.
    pub fn write(&self, session_dir: &Path) -> Result<(), LinkError> {
        let path = Self::file(session_dir);
        let text = serde_json::to_vec(self)
            .map_err(|error| LinkError::Protocol(format!("cannot encode the endpoint: {error}")))?;
        let temporary = session_dir.join(format!(
            "{ENDPOINT_FILE}.tmp-{}-{}",
            std::process::id(),
            random_suffix()
        ));

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let written = options
            .open(&temporary)
            .and_then(|mut file| file.write_all(&text).and_then(|()| file.sync_all()))
            .and_then(|()| rename_with_retry(&temporary, &path));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temporary);
            return Err(io_error(format!("cannot write {}", path.display()), error));
        }
        Ok(())
    }

    /// Removes the endpoint file; a missing file is fine, so a close can run
    /// twice.
    pub fn remove(session_dir: &Path) {
        let _ = std::fs::remove_file(Self::file(session_dir));
    }

    /// Whether anything still accepts connections where this endpoint points;
    /// used to tell a live link from the leftovers of a dead one.
    fn listening(&self) -> bool {
        match self.transport {
            Transport::Unix => {
                #[cfg(unix)]
                {
                    !self.path.as_os_str().is_empty() && UnixStream::connect(&self.path).is_ok()
                }
                #[cfg(not(unix))]
                {
                    false
                }
            }
            Transport::Tcp => {
                let address = SocketAddr::from(([127, 0, 0, 1], self.port));
                self.port != 0 && TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).is_ok()
            }
        }
    }

    /// Opens one connection; one connection is one call, so the caller reads or
    /// writes one line and lets it drop.
    fn open(&self) -> Result<Stream, LinkError> {
        match self.transport {
            Transport::Unix => {
                #[cfg(unix)]
                {
                    UnixStream::connect(&self.path)
                        .map(Stream::Unix)
                        .map_err(|error| {
                            io_error(format!("cannot connect to {}", self.path.display()), error)
                        })
                }
                #[cfg(not(unix))]
                {
                    Err(refused(&self.path, "this platform has no Unix sockets"))
                }
            }
            Transport::Tcp => {
                let address = SocketAddr::from(([127, 0, 0, 1], self.port));
                TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
                    .map(Stream::Tcp)
                    .map_err(|error| io_error(format!("cannot connect to {address}"), error))
            }
        }
    }
}

/// The socket checks a client makes before it connects: a socket, owned by this
/// user, closed to group and others. The session directory being `0700` is what
/// makes that enough.
#[cfg(unix)]
fn check_socket(path: &Path) -> Result<(), LinkError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| io_error(format!("cannot look at {}", path.display()), error))?;
    if !metadata.file_type().is_socket() {
        return Err(refused(path, "it is not a socket"));
    }
    // SAFETY: geteuid takes no arguments, cannot fail, and only reads this
    // process's effective user id.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(refused(path, "it is owned by another user"));
    }
    let mode = metadata.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(refused(
            path,
            format!("group or other users can reach it (mode {mode:o})"),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_socket(path: &Path) -> Result<(), LinkError> {
    Err(refused(path, "this platform has no Unix sockets"))
}

/// Compares two tokens over every byte, with no early exit, so the time taken
/// says nothing about how much of the token was right.
pub fn token_eq(expected: &str, given: &str) -> bool {
    let expected = expected.as_bytes();
    let given = given.as_bytes();
    let mut difference = expected.len() ^ given.len();
    for index in 0..expected.len().max(given.len()) {
        let left = expected.get(index).copied().unwrap_or(0);
        let right = given.get(index).copied().unwrap_or(0);
        difference |= usize::from(left ^ right);
    }
    difference == 0
}

/// Opens and closes one connection, so a listener blocked in `accept` returns.
/// Used when a screen closes its tab and must not wait for the next caller.
pub fn wake(session_dir: &Path) -> Result<(), LinkError> {
    let endpoint = Endpoint::read(session_dir)?;
    let _stream = endpoint.open()?;
    Ok(())
}

/// A request as it arrives on the wire: the caller checks the token, after
/// which `tool` and `args` name the work.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub token: String,
    pub tool: String,
    pub args: Value,
}

/// Parses one request line; pure, so the protocol is testable on its own.
///
/// It refuses a line over [`MAX_LINE`], anything that is not a JSON object, a
/// version other than 1, a missing or non-string `token` or `tool`, and `args`
/// that is present but not an object. A missing `args` is the empty call.
pub fn parse_request(line: &str) -> Result<Request, LinkError> {
    if line.len() > MAX_LINE {
        return Err(LinkError::TooLarge { limit: MAX_LINE });
    }
    let object = object_line(line, "request")?;
    let token = string_field(&object, "token")?;
    let tool = string_field(&object, "tool")?;
    let args = match object.get("args") {
        None => Value::Null,
        Some(value) if value.is_object() => value.clone(),
        Some(other) => {
            return Err(LinkError::Protocol(format!(
                "the request's args is {other}, not an object"
            )));
        }
    };
    Ok(Request { token, tool, args })
}

fn string_field(object: &Map<String, Value>, name: &str) -> Result<String, LinkError> {
    match object.get(name) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(LinkError::Protocol(format!(
            "the request's {name} is not a string"
        ))),
        None => Err(LinkError::Protocol(format!("the request has no {name}"))),
    }
}

/// The one object a line carries, with its version checked; `what` names the
/// line in each error, so a request and a reply both read as sentences.
fn object_line(line: &str, what: &str) -> Result<Map<String, Value>, LinkError> {
    let value: Value = serde_json::from_str(line)
        .map_err(|error| LinkError::Protocol(format!("the {what} is not JSON: {error}")))?;
    let Value::Object(object) = value else {
        return Err(LinkError::Protocol(format!(
            "the {what} is not a JSON object"
        )));
    };
    if let Some(version) = object.get("v")
        && version.as_u64() != Some(u64::from(VERSION))
    {
        return Err(LinkError::Protocol(format!(
            "the {what}'s version is {version}, not {VERSION}"
        )));
    }
    Ok(object)
}

/// The screen's side of the link: one bound address, one token, one endpoint
/// file. Binding is the only step that can refuse, before anything is written.
pub struct Listener {
    inner: ListenerInner,
    endpoint: Endpoint,
    /// The socket file to remove on close; empty for the TCP transport.
    socket_path: PathBuf,
    endpoint_path: PathBuf,
}

#[cfg(unix)]
type ListenerInner = UnixListener;
#[cfg(not(unix))]
type ListenerInner = TcpListener;

impl Listener {
    /// Binds the link for a session and writes its endpoint file.
    ///
    /// A live link for the same session is refused ([`LinkError::InUse`]); one
    /// whose listener no longer answers is replaced, with a stale socket file.
    pub fn bind(session_dir: &Path, session_id: &str, pid: u32) -> Result<Listener, LinkError> {
        // Session directories are made 0755; the socket checks rely on 0700.
        crate::config::create_private_dir(session_dir).map_err(|error| {
            io_error(
                format!("cannot make {} private", session_dir.display()),
                error,
            )
        })?;
        if let Ok(existing) = Endpoint::read(session_dir)
            && existing.listening()
        {
            return Err(LinkError::InUse {
                path: Endpoint::file(session_dir),
            });
        }
        let (inner, endpoint) = bind_transport(session_dir, session_id, pid, make_token()?)?;
        let socket_path = match endpoint.transport {
            Transport::Unix => endpoint.path.clone(),
            Transport::Tcp => PathBuf::new(),
        };
        let listener = Listener {
            inner,
            endpoint,
            socket_path,
            endpoint_path: Endpoint::file(session_dir),
        };
        if let Err(error) = listener.endpoint.write(session_dir) {
            listener.close();
            return Err(error);
        }
        Ok(listener)
    }

    /// The endpoint as written, with the token the caller compares with
    /// [`token_eq`].
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Waits for one connection. The caller reads one request, answers, and
    /// drops it; the listener keeps taking connections meanwhile.
    pub fn accept(&self) -> Result<Conn, LinkError> {
        let (stream, _address) = self
            .inner
            .accept()
            .map_err(|error| io_error("cannot accept a link connection", error))?;
        #[cfg(unix)]
        let stream = Stream::Unix(stream);
        #[cfg(not(unix))]
        let stream = Stream::Tcp(stream);
        Ok(Conn::new(stream))
    }

    /// Closes the link: the socket file and the endpoint file go, and the port
    /// or socket stops accepting. Best effort, so a second close is harmless.
    pub fn close(self) {
        if !self.socket_path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let _ = std::fs::remove_file(&self.endpoint_path);
    }
}

#[cfg(unix)]
fn bind_transport(
    session_dir: &Path,
    session_id: &str,
    pid: u32,
    token: String,
) -> Result<(ListenerInner, Endpoint), LinkError> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let socket_path = session_dir.join("mcp.sock");
    match std::fs::symlink_metadata(&socket_path) {
        // Nothing answered on it (bind checked) and the directory is 0700, so
        // it is this session's own leftover.
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(&socket_path).map_err(|error| {
                io_error(
                    format!("cannot remove the stale {}", socket_path.display()),
                    error,
                )
            })?;
        }
        Ok(_) => {
            return Err(refused(
                &socket_path,
                "the path is taken by something that is not a socket",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(io_error(
                format!("cannot look at {}", socket_path.display()),
                error,
            ));
        }
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|error| io_error(format!("cannot bind {}", socket_path.display()), error))?;
    if let Err(error) =
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
    {
        drop(listener);
        let _ = std::fs::remove_file(&socket_path);
        return Err(io_error(
            format!("cannot make {} private", socket_path.display()),
            error,
        ));
    }

    let endpoint = Endpoint {
        v: VERSION,
        session: session_id.to_string(),
        pid,
        transport: Transport::Unix,
        path: socket_path,
        port: 0,
        token,
    };
    Ok((listener, endpoint))
}

#[cfg(not(unix))]
fn bind_transport(
    _session_dir: &Path,
    session_id: &str,
    pid: u32,
    token: String,
) -> Result<(ListenerInner, Endpoint), LinkError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| io_error("cannot bind a loopback port", error))?;
    let port = listener
        .local_addr()
        .map_err(|error| io_error("cannot read the bound loopback port", error))?
        .port();

    let endpoint = Endpoint {
        v: VERSION,
        session: session_id.to_string(),
        pid,
        transport: Transport::Tcp,
        path: PathBuf::new(),
        port,
        token,
    };
    Ok((listener, endpoint))
}

/// One connected stream of either transport, so the line code is written once.
enum Stream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    /// Applies the call's deadline. `std` has a timeout on a TCP stream but none
    /// on a Unix socket, where a closed peer is what ends a read.
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(_) => Ok(()),
            Stream::Tcp(stream) => {
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))
            }
        }
    }
}

macro_rules! each_stream {
    ($this:expr, $stream:ident => $call:expr) => {
        match $this {
            #[cfg(unix)]
            Stream::Unix($stream) => $call,
            Stream::Tcp($stream) => $call,
        }
    };
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        each_stream!(self, stream => stream.read(buffer))
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        each_stream!(self, stream => stream.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        each_stream!(self, stream => stream.flush())
    }
}

/// One side of one connection: a stream plus the read buffer that makes a
/// partial line cheap to wait for.
pub struct Conn {
    reader: BufReader<Stream>,
}

impl Conn {
    fn new(stream: Stream) -> Conn {
        Conn {
            reader: BufReader::new(stream),
        }
    }

    /// Reads one request line and parses it. `TooLarge` means the peer sent more
    /// than [`MAX_LINE`] bytes: the caller closes the connection.
    pub fn read_request(&mut self) -> Result<Request, LinkError> {
        let line = self.read_line()?;
        parse_request(&line)
    }

    /// The one reply of a successful call.
    pub fn reply(&mut self, value: &Value) -> Result<(), LinkError> {
        self.write_value(&serde_json::json!({"v": VERSION, "ok": true, "result": value}))
    }

    /// The one reply of a refused call; `error` is the word `onerig mcp` passes
    /// on, such as `unauthorized`, `stopping` or `gone`.
    pub fn reply_error(&mut self, error: &str) -> Result<(), LinkError> {
        self.write_value(&serde_json::json!({"v": VERSION, "ok": false, "error": error}))
    }

    /// Reads one newline-terminated line, capped at [`MAX_LINE`] bytes; a line at
    /// the cap is accepted, a byte over it is [`LinkError::TooLarge`].
    fn read_line(&mut self) -> Result<String, LinkError> {
        let mut bytes = Vec::new();
        let read = (&mut self.reader)
            .take(MAX_LINE as u64 + 2)
            .read_until(b'\n', &mut bytes)
            .map_err(|error| io_error("cannot read a line from the link", error))?;
        if read == 0 {
            return Err(LinkError::Closed);
        }
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        if bytes.len() > MAX_LINE {
            return Err(LinkError::TooLarge { limit: MAX_LINE });
        }
        String::from_utf8(bytes).map_err(|_| LinkError::Protocol(String::from("not UTF-8")))
    }

    fn write_value(&mut self, value: &Value) -> Result<(), LinkError> {
        let text = serde_json::to_string(value)
            .map_err(|error| LinkError::Protocol(format!("cannot encode a reply: {error}")))?;
        self.write_line(&text)
    }

    fn write_line(&mut self, text: &str) -> Result<(), LinkError> {
        let mut line = String::with_capacity(text.len() + 1);
        line.push_str(text);
        line.push('\n');
        let stream = self.reader.get_mut();
        stream
            .write_all(line.as_bytes())
            .map_err(|error| io_error("cannot send a line on the link", error))?;
        stream
            .flush()
            .map_err(|error| io_error("cannot flush the link", error))
    }

    fn set_timeouts(&mut self, timeout: Duration) -> Result<(), LinkError> {
        if timeout.is_zero() {
            return Ok(());
        }
        self.reader
            .get_mut()
            .set_timeouts(timeout)
            .map_err(|error| io_error("cannot set the link's timeout", error))
    }
}

/// The answer of one call: the tool's JSON, or the link's own word for a
/// refusal, which is not an error of the connection.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Ok(Value),
    Error(String),
}

/// `onerig mcp`'s side: it reads the endpoint file once, checks it, and opens
/// one connection per call.
#[derive(Debug, Clone)]
pub struct Client {
    endpoint: Endpoint,
}

impl Client {
    /// Reads the endpoint file and runs the checks a client can run before a
    /// connection is made: a path that is not a socket, a socket of another
    /// user, a socket group or others can reach, a TCP port of 0.
    ///
    /// No connection is kept: the protocol is one connection per call.
    pub fn connect(session_dir: &Path) -> Result<Client, LinkError> {
        let endpoint = Endpoint::read(session_dir)?;
        match endpoint.transport {
            Transport::Unix => check_socket(&endpoint.path)?,
            Transport::Tcp if endpoint.port == 0 => {
                return Err(LinkError::BadEndpoint {
                    path: Endpoint::file(session_dir),
                    reason: String::from("its tcp port is 0"),
                });
            }
            Transport::Tcp => {}
        }
        Ok(Client { endpoint })
    }

    /// Sends one request and waits for its one reply; `timeout` bounds the wait
    /// where `std` offers that, which is a TCP stream.
    pub fn call(&self, tool: &str, args: &Value, timeout: Duration) -> Result<Reply, LinkError> {
        let mut conn = Conn::new(self.endpoint.open()?);
        conn.set_timeouts(timeout)?;
        let request = serde_json::json!({
            "v": VERSION,
            "token": self.endpoint.token,
            "tool": tool,
            "args": args,
        });
        let text = serde_json::to_string(&request)
            .map_err(|error| LinkError::Protocol(format!("cannot encode the request: {error}")))?;
        conn.write_line(&text)?;
        let line = conn.read_line()?;
        parse_reply(&line)
    }
}

/// Parses one reply line. `{"ok":false,"error":"unauthorized"}` is a
/// [`Reply::Error`], not a broken connection; a malformed line is an error.
fn parse_reply(line: &str) -> Result<Reply, LinkError> {
    let object = object_line(line, "reply")?;
    match object.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(Reply::Ok(
            object.get("result").cloned().unwrap_or(Value::Null),
        )),
        Some(false) => match object.get("error").and_then(Value::as_str) {
            Some(error) => Ok(Reply::Error(error.to_string())),
            None => Err(broken("the reply says ok:false and names no error")),
        },
        None => Err(broken("the reply has no ok field")),
    }
}

fn broken(what: &str) -> LinkError {
    LinkError::Protocol(String::from(what))
}

fn io_error(what: impl Into<String>, source: io::Error) -> LinkError {
    LinkError::Io {
        what: what.into(),
        source,
    }
}

fn refused(path: &Path, reason: impl Into<String>) -> LinkError {
    LinkError::Refused {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// A fresh token: 32 bytes from the operating system's random source, written
/// as 64 lower-case hex characters.
fn make_token() -> Result<String, LinkError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| LinkError::Random(error.to_string()))?;
    Ok(hex(&bytes))
}

fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

/// A rename can lose a race with a reader that still holds the old file open on
/// Windows, so it is retried a couple of times.
fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut result = std::fs::rename(from, to);
    for _ in 0..2 {
        if result.is_ok() {
            return result;
        }
        std::thread::sleep(Duration::from_millis(20));
        result = std::fs::rename(from, to);
    }
    result
}

#[cfg(test)]
mod tests;
