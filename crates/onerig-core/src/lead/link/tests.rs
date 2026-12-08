use super::*;
use std::sync::mpsc;
use std::thread;

fn bind(dir: &Path, session: &str) -> Listener {
    Listener::bind(dir, session, std::process::id()).unwrap()
}

/// The screen's half of one call: accept, check the token the way the
/// handler does, answer once, close the link.
fn serve(listener: Listener, token: String, answer: Value, done: mpsc::Sender<()>) {
    let mut conn = listener.accept().unwrap();
    let request = conn.read_request().unwrap();
    if token_eq(&token, &request.token) {
        conn.reply(&answer).unwrap();
    } else {
        conn.reply_error("unauthorized").unwrap();
    }
    drop(conn);
    listener.close();
    let _ = done.send(());
}

/// `serve` on its own thread, with a channel that reports when it is done.
fn serve_on_thread(
    listener: Listener,
    token: String,
    answer: Value,
) -> (thread::JoinHandle<()>, mpsc::Receiver<()>) {
    let (done, finished) = mpsc::channel();
    let handle = thread::spawn(move || serve(listener, token, answer, done));
    (handle, finished)
}

#[test]
fn the_endpoint_file_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = Endpoint {
        v: VERSION,
        session: String::from("20261208-0000-1234"),
        pid: 4711,
        transport: Transport::Unix,
        path: dir.path().join("mcp.sock"),
        port: 0,
        token: "ab".repeat(32),
    };

    endpoint.write(dir.path()).unwrap();

    assert_eq!(Endpoint::read(dir.path()).unwrap(), endpoint);
    assert_eq!(Endpoint::file(dir.path()).file_name().unwrap(), "mcp.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(Endpoint::file(dir.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the endpoint file must be private");
    }
    Endpoint::remove(dir.path());
    assert!(!Endpoint::file(dir.path()).exists());
    // A second remove is fine, so a close that runs twice cannot fail.
    Endpoint::remove(dir.path());
}

#[test]
fn each_bind_makes_a_new_64_hex_token() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let left = bind(first.path(), "left");
    let right = bind(second.path(), "right");

    for token in [&left.endpoint().token, &right.endpoint().token] {
        assert_eq!(token.len(), 64, "the token is 32 bytes in hex");
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "the token is lower-case hex: {token}"
        );
    }
    assert_ne!(left.endpoint().token, right.endpoint().token);
    assert_eq!(left.endpoint().session, "left");

    left.close();
    right.close();
}

#[test]
fn parse_request_reads_a_valid_line() {
    let request =
        parse_request(r#"{"v":1,"token":"ab","tool":"delegate","args":{"goal":"x"}}"#).unwrap();

    assert_eq!(request.token, "ab");
    assert_eq!(request.tool, "delegate");
    assert_eq!(request.args, serde_json::json!({"goal": "x"}));
    // A missing args is the empty call, not a broken line.
    let bare = parse_request(r#"{"v":1,"token":"ab","tool":"status"}"#).unwrap();
    assert_eq!(bare.args, Value::Null);
}

#[test]
fn parse_request_refuses_what_it_cannot_trust() {
    let message = |line: &str| parse_request(line).unwrap_err().to_string();

    assert!(message("[1,2,3]").contains("not a JSON object"));
    assert!(message("not json at all").contains("not JSON"));
    assert!(message(r#"{"v":1,"tool":"x","args":{}}"#).contains("token"));
    assert!(message(r#"{"v":1,"token":"a","args":{}}"#).contains("tool"));
    assert!(message(r#"{"v":1,"token":7,"tool":"x"}"#).contains("not a string"));
    assert!(message(r#"{"v":2,"token":"a","tool":"x","args":{}}"#).contains("version"));
    assert!(message(r#"{"token":"a","tool":"x","args":[]}"#).contains("args"));
    assert!(matches!(
        parse_request(&" ".repeat(MAX_LINE + 1)),
        Err(LinkError::TooLarge { limit: MAX_LINE })
    ));
}

#[test]
fn token_eq_compares_the_length_and_every_byte() {
    let token = "a".repeat(64);
    let mut tampered = token.clone().into_bytes();
    tampered[63] = b'b';

    assert!(token_eq(&token, &token));
    assert!(token_eq("", ""));
    assert!(!token_eq(&token, &token[..63]));
    assert!(!token_eq(&token, &format!("{token}a")));
    assert!(!token_eq(&token, &String::from_utf8(tampered).unwrap()));
    assert!(!token_eq("", "a"));
}

#[test]
fn a_client_and_a_listener_exchange_one_call() {
    let dir = tempfile::tempdir().unwrap();
    let listener = bind(dir.path(), "session");
    let token = listener.endpoint().token.clone();
    let (handle, finished) = serve_on_thread(listener, token, serde_json::json!({"tasks": []}));

    let reply = Client::connect(dir.path())
        .unwrap()
        .call("status", &serde_json::json!({}), Duration::from_secs(10))
        .unwrap();

    assert_eq!(reply, Reply::Ok(serde_json::json!({"tasks": []})));
    finished.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
}

#[test]
fn a_tampered_token_is_refused_as_unauthorized() {
    let dir = tempfile::tempdir().unwrap();
    let listener = bind(dir.path(), "session");
    let token = listener.endpoint().token.clone();
    // The file a client reads now carries the wrong token, like a stale
    // endpoint left behind by an older link.
    let mut tampered = listener.endpoint().clone();
    tampered.token = "0".repeat(64);
    tampered.write(dir.path()).unwrap();
    let (handle, finished) = serve_on_thread(listener, token, serde_json::json!({}));

    let reply = Client::connect(dir.path())
        .unwrap()
        .call("status", &serde_json::json!({}), Duration::from_secs(10))
        .unwrap();

    assert_eq!(reply, Reply::Error(String::from("unauthorized")));
    finished.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
}

#[test]
fn a_live_link_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let live = bind(dir.path(), "session");

    assert!(matches!(
        Listener::bind(dir.path(), "session", 1),
        Err(LinkError::InUse { .. })
    ));
    live.close();
}

#[cfg(unix)]
#[test]
fn a_dead_socket_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let stale = bind(dir.path(), "session");
    let socket = stale.endpoint().path.clone();
    // Dropping a listener leaves the socket file and the endpoint file.
    drop(stale);

    let replaced = bind(dir.path(), "session");

    replaced.close();
    assert!(!socket.exists());
    assert!(!Endpoint::file(dir.path()).exists());
}

#[test]
fn a_session_without_an_endpoint_file_is_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();

    let error = Client::connect(dir.path()).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("is not running"), "{message}");
    assert!(
        message.contains(&dir.path().display().to_string()),
        "the message names the session: {message}"
    );
    assert!(matches!(error, LinkError::NoEndpoint { .. }));
}

#[cfg(unix)]
#[test]
fn a_socket_others_can_reach_is_refused_before_connecting() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let listener = bind(dir.path(), "session");
    let socket = listener.endpoint().path.clone();
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the socket must be private right after bind");

    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666)).unwrap();
    let error = Client::connect(dir.path()).unwrap_err();

    assert!(matches!(error, LinkError::Refused { .. }));
    assert!(error.to_string().contains("group or other"), "{error}");
    listener.close();
}

#[cfg(unix)]
#[test]
fn a_path_that_is_not_a_socket_is_refused_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp.sock");
    std::fs::write(&path, "not a socket\n").unwrap();
    Endpoint {
        v: VERSION,
        session: String::from("session"),
        pid: std::process::id(),
        transport: Transport::Unix,
        path,
        port: 0,
        token: "0".repeat(64),
    }
    .write(dir.path())
    .unwrap();

    let error = Client::connect(dir.path()).unwrap_err();

    assert!(error.to_string().contains("it is not a socket"), "{error}");
}

#[cfg(unix)]
#[test]
fn bind_makes_the_session_directory_private() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let listener = bind(dir.path(), "session");

    let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "only the owner may reach the socket's directory"
    );
    listener.close();
}

#[cfg(unix)]
#[test]
fn a_taken_socket_path_that_is_not_a_socket_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp.sock");
    std::fs::write(&path, "not a socket\n").unwrap();

    let error = match Listener::bind(dir.path(), "session", 1) {
        Ok(_) => panic!("the path should be refused"),
        Err(error) => error,
    };

    assert!(matches!(error, LinkError::Refused { .. }), "{error}");
    assert!(error.to_string().contains("not a socket"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_socket_path_that_cannot_be_inspected_is_an_io_error() {
    // An interior NUL makes the metadata syscall fail with something other
    // than "not found", which is the stale check's last branch.
    let bad = Path::new("bad\0name");

    let error = bind_transport(bad, "session", 1, "0".repeat(64)).unwrap_err();

    assert!(matches!(error, LinkError::Io { .. }), "{error}");
}

fn write_tcp_endpoint(dir: &Path, port: u16) {
    Endpoint {
        v: VERSION,
        session: String::from("session"),
        pid: std::process::id(),
        transport: Transport::Tcp,
        path: PathBuf::new(),
        port,
        token: "0".repeat(64),
    }
    .write(dir)
    .unwrap();
}

#[test]
fn a_tcp_endpoint_on_port_zero_is_a_bad_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    write_tcp_endpoint(dir.path(), 0);

    let error = Client::connect(dir.path()).unwrap_err();

    assert!(matches!(error, LinkError::BadEndpoint { .. }), "{error}");
    assert!(error.to_string().contains("tcp port is 0"), "{error}");
}

#[test]
fn a_tcp_endpoint_with_a_port_needs_no_socket_checks() {
    let dir = tempfile::tempdir().unwrap();
    write_tcp_endpoint(dir.path(), 43117);

    assert!(Client::connect(dir.path()).is_ok());
}

#[test]
fn token_eq_notices_a_difference_in_the_first_byte() {
    let token = "a".repeat(64);
    let tampered = format!("b{}", &token[1..]);

    assert_eq!(tampered.len(), token.len());
    assert!(!token_eq(&token, &tampered));
}

#[test]
fn parse_request_accepts_a_line_of_exactly_the_limit() {
    let line = " ".repeat(MAX_LINE);

    let error = parse_request(&line).unwrap_err();

    assert!(!matches!(error, LinkError::TooLarge { .. }), "{error}");
    assert!(error.to_string().contains("not JSON"), "{error}");
}

/// A `Conn` over the reading half of a local socket pair.
#[cfg(unix)]
fn conn_over(bytes: Vec<u8>) -> Conn {
    use std::os::unix::net::UnixStream;
    let (mut writer, reader) = UnixStream::pair().unwrap();
    std::thread::spawn(move || {
        let _ = writer.write_all(&bytes);
    });
    Conn::new(Stream::Unix(reader))
}

#[cfg(unix)]
#[test]
fn a_line_of_exactly_the_limit_is_read() {
    let mut content = "x".repeat(MAX_LINE).into_bytes();
    content.push(b'\n');

    let mut conn = conn_over(content);

    assert_eq!(conn.read_line().unwrap().len(), MAX_LINE);
}

#[cfg(unix)]
#[test]
fn a_line_one_byte_over_the_limit_is_too_large() {
    let mut content = "x".repeat(MAX_LINE + 1).into_bytes();
    content.push(b'\n');

    let mut conn = conn_over(content);

    assert!(matches!(
        conn.read_line(),
        Err(LinkError::TooLarge { limit: MAX_LINE })
    ));
}

#[cfg(unix)]
#[test]
fn a_closed_link_before_a_line_is_closed() {
    use std::os::unix::net::UnixStream;
    let (writer, reader) = UnixStream::pair().unwrap();
    drop(writer);
    let mut conn = Conn::new(Stream::Unix(reader));

    assert!(matches!(conn.read_line(), Err(LinkError::Closed)));
}

#[cfg(unix)]
#[test]
fn a_read_line_loses_one_line_ending() {
    let mut content = b"abc\n".to_vec();
    content.extend_from_slice(b"def");
    let mut conn = conn_over(content.clone());

    assert_eq!(conn.read_line().unwrap(), "abc");
    // The second line has no newline: end of input is not an ending to strip.
    assert_eq!(conn.read_line().unwrap(), "def");
}

#[test]
fn a_tcp_link_is_listening_only_while_its_listener_answers() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = tempfile::tempdir().unwrap();
    write_tcp_endpoint(dir.path(), port);
    let endpoint = Endpoint::read(dir.path()).unwrap();

    assert!(endpoint.listening());
    drop(listener);
    assert!(!endpoint.listening());

    let dir = tempfile::tempdir().unwrap();
    write_tcp_endpoint(dir.path(), 43117);
    assert!(!Endpoint::read(dir.path()).unwrap().listening());
}

#[test]
fn wake_connects_to_the_tcp_port_of_the_endpoint() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = tempfile::tempdir().unwrap();
    write_tcp_endpoint(dir.path(), port);
    let (accepted, saw_connection) = mpsc::channel();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = accepted.send(());
        drop(stream);
    });

    wake(dir.path()).unwrap();
    saw_connection.recv().unwrap();
    server.join().unwrap();
}
