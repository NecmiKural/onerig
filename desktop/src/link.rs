//! The connection to a running onerig: the web page's own addresses, with the
//! page's own pairing. onerig needs nothing extra for the window.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rune::AppHandle;
use rune::credentials::Credentials;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::state::{Ask, Diff, DiffLine, Events, Stage, State};

/// Where the session is kept in the system's credential store.
const SERVICE: &str = "onerig.desktop";
/// The server holds a poll for 20 seconds; one that takes longer is lost.
const TIMEOUT: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// No session, or one that ended: the window has to be paired.
    Unpaired,
    /// onerig answered and said no.
    Refused(String),
    /// onerig did not answer.
    Offline,
}

impl Failure {
    fn text(self) -> String {
        match self {
            Failure::Unpaired => "pair the window first".into(),
            Failure::Refused(why) => why,
            Failure::Offline => "onerig did not answer".into(),
        }
    }
}

#[derive(Clone)]
pub struct Link {
    address: String,
    agent: ureq::Agent,
    /// `onerig_session=…`, or empty.
    cookie: Arc<Mutex<String>>,
    store: Credentials,
}

impl Link {
    pub fn new(address: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // The session goes to this address and nowhere else.
            .max_redirects(0)
            .proxy(None)
            .build();
        Self {
            address: address.to_string(),
            agent: config.into(),
            cookie: Arc::default(),
            store: Credentials::system(),
        }
    }

    fn cookie(&self) -> String {
        let cookie = self.cookie.lock().unwrap_or_else(PoisonError::into_inner);
        cookie.clone()
    }

    fn set_cookie(&self, cookie: String) {
        *self.cookie.lock().unwrap_or_else(PoisonError::into_inner) = cookie;
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Failure> {
        let url = format!("http://{}{path}", self.address);
        let request = self.agent.get(url).header("Cookie", self.cookie());
        read(request.call()).map(|(answer, _)| answer)
    }

    /// The answer and the cookie it set, if any.
    fn post(&self, path: &str, body: &Value) -> Result<(Value, Option<String>), Failure> {
        let url = format!("http://{}{path}", self.address);
        let request = self
            .agent
            .post(url)
            .header("Cookie", self.cookie())
            .header("Origin", format!("http://{}", self.address))
            .header("Content-Type", "application/json");
        read(request.send(body.to_string()))
    }

    fn events(&self, place: &Place) -> Result<Events, Failure> {
        self.get(&format!(
            "/events?after={}&view={}",
            place.after, place.view
        ))
    }

    fn send(&self, text: &str, expected: &str) -> Result<(), Failure> {
        let body = json!({"text": text, "expected": expected});
        self.post("/send", &body).map(|_| ())
    }

    fn diff(&self, tab: &str, task: Option<usize>) -> Result<(String, Vec<DiffLine>), Failure> {
        #[derive(Deserialize)]
        struct Answer {
            title: String,
            lines: Vec<DiffLine>,
        }
        let task = task.map_or(String::new(), |task| format!("&task={task}"));
        let answer: Answer = self.get(&format!("/diff?tab={tab}{task}"))?;
        Ok((answer.title.trim().to_string(), answer.lines))
    }

    fn pair(&self, code: &str) -> Result<(), Failure> {
        match self.post("/pair", &json!({"code": code}))? {
            (_, Some(cookie)) => {
                self.set_cookie(cookie);
                Ok(())
            }
            _ => Err(Failure::Refused("onerig opened no session".into())),
        }
    }

    /// Reads the saved session; the store can be slow, so never on the
    /// window's own thread.
    fn load(&self) {
        if let Ok(Some(saved)) = self.store.read_account(SERVICE, &self.address) {
            self.set_cookie(String::from_utf8_lossy(saved.secret()).into_owned());
        }
    }

    fn save(&self) -> Result<(), String> {
        self.store
            .write_account(SERVICE, &self.address, self.cookie().as_bytes())
            .map_err(|error| format!("paired until the window closes: {error}"))
    }
}

type Answer = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

fn read<T: DeserializeOwned>(answer: Answer) -> Result<(T, Option<String>), Failure> {
    let mut answer = answer.map_err(|_| Failure::Offline)?;
    let status = answer.status().as_u16();
    if status == 401 {
        return Err(Failure::Unpaired);
    }
    let cookie = answer
        .headers()
        .get("Set-Cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::to_string);
    let body = answer.body_mut().read_to_string();
    let body = body.map_err(|_| Failure::Offline)?;
    if status != 200 {
        let why = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|value| Some(value.get("error")?.as_str()?.to_string()));
        return Err(Failure::Refused(
            why.unwrap_or_else(|| format!("onerig answered {status}")),
        ));
    }
    let value = serde_json::from_str(&body)
        .map_err(|_| Failure::Refused("this is not an onerig this window can read".into()))?;
    Ok((value, cookie))
}

/// How far the window has read.
#[derive(Debug, Default, PartialEq, Eq)]
struct Place {
    boot: String,
    after: u64,
    view: String,
}

impl Place {
    /// Moves past `events`. False when onerig restarted since the last answer:
    /// this one was cut at the old place, so the window reads from the start.
    fn pass(&mut self, events: &Events) -> bool {
        if !self.boot.is_empty() && self.boot != events.boot {
            *self = Place::default();
            return false;
        }
        self.boot.clone_from(&events.boot);
        self.view.clone_from(&events.view);
        self.after = events.messages.last().map_or(self.after, |last| last.n);
        true
    }
}

/// Calls the owner to the window.
pub trait Call: Fn() + Clone + Send + 'static {}
impl<F: Fn() + Clone + Send + 'static> Call for F {}

/// Reads events until the session ends.
fn follow(link: &Link, app: &AppHandle<State>, call: &impl Call) {
    let mut place = Place::default();
    loop {
        match link.events(&place) {
            Ok(events) if place.pass(&events) => {
                let call = call.clone();
                app.update(move |state, _| {
                    if state.take(events) {
                        call();
                    }
                });
            }
            Ok(_) => app.update(|state, _| state.restarted()),
            Err(Failure::Unpaired) => {
                app.update(|state, _| state.unpaired());
                return;
            }
            Err(failure) => {
                let why = failure.text();
                app.update(move |state, _| {
                    state.stage = Stage::Connecting;
                    state.note = why;
                });
                std::thread::sleep(RETRY);
            }
        }
    }
}

/// Answers what the window asks, one after the other, so a line sent after
/// `/tab 2` arrives after it.
fn serve(link: &Link, asked: &Receiver<Ask>, app: &AppHandle<State>, call: &impl Call) {
    for ask in asked {
        match ask {
            Ask::Send { text, expected } => {
                let result = link.send(&text, &expected).map_err(Failure::text);
                app.update(move |state, _| state.sent(&text, result));
            }
            Ask::Diff { tab, task } => {
                let answer = link.diff(&tab, task);
                let (title, lines) = answer.unwrap_or_else(|why| (why.text(), Vec::new()));
                app.update(move |state, _| {
                    state.take_diff(Diff {
                        tab,
                        task,
                        title,
                        lines,
                    });
                });
            }
            Ask::Pair(code) => match link.pair(&code) {
                Ok(()) => {
                    let saved = link.save();
                    app.update(move |state, _| {
                        state.stage = Stage::Connecting;
                        state.note = saved.err().unwrap_or_default();
                        state.code.clear();
                    });
                    let (link, app, call) = (link.clone(), app.clone(), call.clone());
                    std::thread::spawn(move || follow(&link, &app, &call));
                }
                Err(why) => app.update(move |state, _| state.note = why.text()),
            },
        }
    }
}

/// Starts the two threads behind the window.
pub fn start(link: Link, app: AppHandle<State>, call: impl Call) {
    let (asks, asked) = channel();
    app.update(move |state, _| state.asks = Some(asks));
    let (reader, reader_app, reader_call) = (link.clone(), app.clone(), call.clone());
    std::thread::spawn(move || {
        reader.load();
        follow(&reader, &reader_app, &reader_call);
    });
    std::thread::spawn(move || serve(&link, &asked, &app, &call));
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::JoinHandle;

    use rune::{Env, Runtime};

    use super::*;
    use crate::state::{Agent, Message, Tab};

    /// A path, and the status and body it is answered with once.
    type Route = (&'static str, &'static str, &'static str);

    fn request(stream: &TcpStream) -> String {
        let mut reader = BufReader::new(stream);
        let (mut asked, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line.trim().is_empty() {
                break;
            }
            asked.push_str(&line);
        }
        let mut sent = vec![0; length];
        reader.read_exact(&mut sent).unwrap();
        asked + &String::from_utf8(sent).unwrap()
    }

    /// Answers until every route was used, and gives back what was asked.
    fn serving(mut routes: Vec<Route>) -> (Link, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = Link {
            store: Credentials::memory(),
            ..Link::new(&listener.local_addr().unwrap().to_string())
        };
        let asked = std::thread::spawn(move || {
            let mut asked = Vec::new();
            while !routes.is_empty() {
                let mut stream = listener.accept().unwrap().0;
                let request = request(&stream);
                let path = request.split(' ').nth(1).unwrap();
                let at = routes.iter().position(|route| path.starts_with(route.0));
                let (_, status, body) = routes.remove(at.expect(path));
                let length = body.len();
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}");
                write!(stream, "{head}\r\nConnection: close\r\n\r\n{body}").unwrap();
                asked.push(request);
            }
            asked
        });
        (link, asked)
    }

    fn answering(status: &'static str, body: &'static str) -> (Link, JoinHandle<String>) {
        let (link, asked) = serving(vec![("/", status, body)]);
        let only = std::thread::spawn(move || asked.join().unwrap().remove(0));
        (link, only)
    }

    /// The window's state without a screen, and how often it called the owner.
    fn window() -> (Runtime<State>, AppHandle<State>, Arc<AtomicUsize>) {
        let app = crate::app();
        let handle = app.handle();
        let run = app.headless_runtime(crate::SIZE, Env::default());
        (run, handle, Arc::default())
    }

    const NEWS: &str = r#"{"boot":"one","view":"7","messages":[{"n":4,"text":"hi"}],
        "village":[{"id":"a","title":"a","target":true,"question":"which one?"}]}"#;

    #[test]
    fn the_reader_tries_again_starts_over_and_ends_with_the_session() {
        let (link, asked) = serving(vec![
            ("/events", "500 Internal Server Error", "{}"),
            ("/events", "200 OK", NEWS),
            (
                "/events",
                "200 OK",
                r#"{"boot":"two","view":"","messages":[],"village":[]}"#,
            ),
            ("/events", "401 Unauthorized", "{}"),
        ]);
        let (mut run, handle, calls) = window();
        let called = calls.clone();
        follow(&link, &handle, &move || {
            called.fetch_add(1, Ordering::Relaxed);
        });
        run.frame(0.0);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(run.state.stage, Stage::Pairing);
        let asked = asked.join().unwrap();
        let places = asked.iter().map(|one| one.split(' ').nth(1).unwrap());
        assert_eq!(
            places.collect::<Vec<_>>(),
            [
                "/events?after=0&view=",
                "/events?after=0&view=",
                "/events?after=4&view=7",
                "/events?after=0&view=",
            ]
        );
    }

    #[test]
    fn what_the_window_asks_is_done_in_order_and_a_pairing_is_kept() {
        let (link, asked) = serving(vec![
            ("/pair", "403 Forbidden", r#"{"error":"wrong code"}"#),
            (
                "/pair",
                "200 OK\r\nSet-Cookie: onerig_session=abc; Path=/",
                "{}",
            ),
            ("/events", "200 OK", NEWS),
            ("/send", "200 OK", "{}"),
            ("/diff", "200 OK", r#"{"title":" task 2 ","lines":[]}"#),
            ("/events", "401 Unauthorized", "{}"),
        ]);
        let (mut run, handle, _) = window();
        let (asks, waiting) = channel();
        for ask in [
            Ask::Pair("1".into()),
            Ask::Pair("2".into()),
            Ask::Send {
                text: "hi".into(),
                expected: "a".into(),
            },
            Ask::Diff {
                tab: "a".into(),
                task: Some(2),
            },
        ] {
            asks.send(ask).unwrap();
        }
        drop(asks);
        serve(&link, &waiting, &handle, &|| {});
        let asked = asked.join().unwrap();
        run.frame(0.0);
        let told = asked.iter().filter(|one| !one.contains("/events"));
        let told: Vec<_> = told.map(|one| one.split(' ').nth(1).unwrap()).collect();
        assert_eq!(told, ["/pair", "/pair", "/send", "/diff?tab=a&task=2"]);
        let opened_again = Link {
            cookie: Arc::default(),
            ..link
        };
        opened_again.load();
        assert_eq!(opened_again.cookie(), "onerig_session=abc");
    }

    /// onerig's own tests check that it takes and gives what these files say.
    #[test]
    fn the_window_asks_and_reads_what_onerig_is_tested_with() {
        let (link, asked) = serving(vec![
            (
                "/pair",
                "200 OK\r\nSet-Cookie: onerig_session=abc; Path=/",
                "{}",
            ),
            ("/send", "200 OK", "{}"),
            (
                "/events",
                "200 OK",
                include_str!("../../crates/onerig/tests/fixtures/window/events.json"),
            ),
            (
                "/diff",
                "200 OK",
                include_str!("../../crates/onerig/tests/fixtures/window/diff.json"),
            ),
        ]);
        link.pair("123456").unwrap();
        link.send("hi", "s1").unwrap();
        let place = Place {
            boot: "b1".into(),
            after: 3,
            view: "6".into(),
        };
        let events = link.events(&place).unwrap();
        let (title, lines) = link.diff("s1", Some(2)).unwrap();

        let asked = asked.join().unwrap();
        let body = |at: usize| {
            let body = asked[at].lines().last().unwrap();
            serde_json::from_str::<Value>(body).unwrap()
        };
        let path = |at: usize| asked[at].split(' ').nth(1).unwrap();
        let sent = json!({"pair": body(0), "send": body(1), "events": path(2), "diff": path(3)});
        let requests = include_str!("../../crates/onerig/tests/fixtures/window/requests.json");
        assert_eq!(sent, serde_json::from_str::<Value>(requests).unwrap());

        assert_eq!((events.boot.as_str(), events.view.as_str()), ("b1", "7"));
        let message = &events.messages[0];
        assert_eq!((message.n, message.text.as_str()), (4, "hello"));
        // Every field, since a missing one is read as its default.
        let tab = Tab {
            id: "s1".into(),
            title: "retry webhooks".into(),
            project: "shop-api".into(),
            target: true,
            mode: "lead".into(),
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
            agents: vec![Agent {
                role: "worker".into(),
                lane: "flash".into(),
                harness: "opencode".into(),
                state: "working".into(),
                task: Some("back off between tries".into()),
                quota: Some("5h 62% left".into()),
            }],
        };
        assert_eq!(events.village, [tab]);
        assert_eq!(title, "Diff — task 2");
        let kinds: Vec<_> = lines.iter().map(|line| line.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "file", "meta", "hunk", "removed", "added", "context", "note"
            ]
        );
        assert_eq!((lines[4].number, lines[4].text.as_str()), (Some(1), "+new"));
    }

    #[test]
    fn a_line_carries_the_session_and_the_origin_onerig_checks() {
        let (link, asked) = answering("200 OK", r#"{"accepted":true}"#);
        link.set_cookie("onerig_session=abc".into());
        assert_eq!(link.send("hi", "a"), Ok(()));
        let asked = asked.join().unwrap();
        assert!(asked.starts_with("POST /send HTTP/1.1"), "{asked}");
        let lower = asked.to_lowercase();
        assert!(lower.contains("cookie: onerig_session=abc"), "{asked}");
        assert!(
            lower.contains(&format!("origin: http://{}", link.address)),
            "{asked}"
        );
        assert!(
            asked.ends_with(r#"{"expected":"a","text":"hi"}"#),
            "{asked}"
        );
    }

    #[test]
    fn pairing_keeps_the_cookie_without_its_attributes() {
        let (link, asked) = answering(
            "200 OK\r\nSet-Cookie: onerig_session=abc; HttpOnly; Path=/",
            r#"{"paired":true}"#,
        );
        assert_eq!(link.pair("123456"), Ok(()));
        assert_eq!(link.cookie(), "onerig_session=abc");
        assert!(asked.join().unwrap().ends_with(r#"{"code":"123456"}"#));
    }

    #[test]
    fn a_refusal_says_why_and_a_lost_session_asks_for_pairing() {
        let (link, _asked) = answering("403 Forbidden", r#"{"error":"wrong code"}"#);
        assert_eq!(
            link.pair("1"),
            Err(Failure::Refused("wrong code".to_string()))
        );
        let (link, _asked) = answering("401 Unauthorized", "{}");
        let answer = link.events(&Place::default()).map(|_| ());
        assert_eq!(answer, Err(Failure::Unpaired));
        let (link, _asked) = answering("200 OK", "<html>");
        assert!(matches!(link.pair("1"), Err(Failure::Refused(_))));
    }

    #[test]
    fn an_address_nobody_answers_is_offline() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = Link::new(&free.local_addr().unwrap().to_string());
        drop(free);
        assert_eq!(link.send("hi", "a"), Err(Failure::Offline));
    }

    #[test]
    fn a_restarted_onerig_is_read_from_the_start() {
        let events = |boot: &str, n| Events {
            boot: boot.into(),
            view: "7".into(),
            messages: vec![Message {
                n,
                text: String::new(),
            }],
            village: Vec::new(),
        };
        let mut place = Place::default();
        assert!(place.pass(&events("one", 4)));
        assert_eq!((place.after, place.view.as_str()), (4, "7"));
        assert!(!place.pass(&events("two", 9)));
        assert_eq!(place, Place::default());
        assert!(place.pass(&events("two", 1)));
    }
}
