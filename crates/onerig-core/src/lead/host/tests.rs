use super::*;
use crate::config::{self, Config};
use crate::lead::turn::LeadSession;
use crate::lead::{Client, LeadLimits, LeadTools, Listener, Reply};
use crate::runner::Usage;
use serde_json::json;
use std::sync::mpsc::channel;
use std::time::Duration;

fn config() -> Config {
    config::parse(
        "[roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"p\"]\n\n\
         [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n",
        false,
    )
    .unwrap()
}

fn no_runner() -> RunnerFactory {
    Box::new(|_: &Config| None)
}

fn start(dir: &Path, config: &Config, stop: &Halt) -> Host {
    Host::start(
        HostConfig {
            config,
            session_dir: dir,
            session_id: "session",
            repo: dir,
            data_home: dir,
            stop,
        },
        no_runner(),
    )
    .unwrap()
}

#[test]
fn a_fresh_session_starts_with_no_lead_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let config = config();
    let stop = Halt::new();
    let host = start(dir.path(), &config, &stop);

    assert_eq!(host.tools.lead_tokens(), 0);
}

#[test]
fn a_saved_lead_session_contributes_its_tokens() {
    let dir = tempfile::tempdir().unwrap();
    LeadSession {
        v: 1,
        lane: String::from("p"),
        account: None,
        session: Some(String::from("ses_1")),
        tokens: 9,
        steps: Vec::new(),
    }
    .write(dir.path())
    .unwrap();
    let config = config();
    let stop = Halt::new();
    let host = start(dir.path(), &config, &stop);

    assert_eq!(host.tools.lead_tokens(), 9);
}

#[test]
fn the_executor_config_reviews_on_another_model() {
    let dir = tempfile::tempdir().unwrap();
    let config = config();
    let stop = Halt::new();
    let (seen, was_seen) = channel();
    let make: RunnerFactory = Box::new(move |task_config: &Config| {
        let _ = seen.send(task_config.run.review_other_model);
        None
    });

    let host = Host::start(
        HostConfig {
            config: &config,
            session_dir: dir.path(),
            session_id: "session",
            repo: dir.path(),
            data_home: dir.path(),
            stop: &stop,
        },
        make,
    )
    .unwrap();

    assert!(was_seen.recv().unwrap());
    assert!(!host.tools.stopping());
}

fn tools(dir: &Path) -> std::sync::Arc<LeadTools> {
    let (queue, _gone) = channel();
    std::sync::Arc::new(LeadTools::new(
        dir,
        LeadLimits {
            delegations: 2,
            token_cap: None,
            ask_seconds: 60,
            yolo: true,
        },
        0,
        queue,
    ))
}

#[test]
fn ask_owner_is_announced_with_its_choices_before_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let listener = Listener::bind(dir.path(), dir.path(), "session", std::process::id()).unwrap();
    let token = listener.endpoint().token.clone();
    let tools = tools(dir.path());
    let (events_tx, events) = channel();
    let server = {
        let tools = std::sync::Arc::clone(&tools);
        std::thread::spawn(move || {
            let conn = listener.accept().unwrap();
            handle(conn, &token, &tools, &events_tx);
        })
    };
    let request_dir = dir.path().to_path_buf();
    let client = std::thread::spawn(move || {
        Client::connect(&request_dir)
            .unwrap()
            .call(
                "ask_owner",
                &json!({ "question": "Go?", "choices": ["yes", "no"] }),
                Duration::from_secs(10),
            )
            .unwrap()
    });

    while tools.open_question().is_none() {
        std::thread::yield_now();
    }
    let seen: Vec<HostEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(
        seen.iter().any(|event| matches!(
            event,
            HostEvent::Question { text, choices }
                if text == "Go?" && choices == &["yes".to_string(), "no".to_string()]
        )),
        "the question event was not sent: {seen:?}"
    );
    assert!(tools.answer("yes"));

    assert_eq!(
        client.join().unwrap(),
        Reply::Ok(json!({ "answered": true, "answer": "yes" }))
    );
    server.join().unwrap();
}

#[test]
fn a_stopped_outcome_reports_no_tokens() {
    let outcome = stopped("the run was stopped");

    assert_eq!(outcome.state, TaskState::Stopped);
    assert_eq!(outcome.tokens, 0);
}

#[test]
fn capture_adds_each_kind_of_token() {
    let mut capture = RunCapture::default();

    capture.add(&Usage {
        input: 3,
        output: 5,
        cache_read: 7,
        cache_write: 11,
        cost_micros: None,
    });

    assert_eq!(capture.tokens, 26);
}

#[test]
fn cut_keeps_a_text_at_the_limit_and_backs_off_a_wide_character() {
    assert_eq!(cut("abc", 3), "abc");
    assert_eq!(cut("abcd", 3), "abc…");
    assert_eq!(cut("aé", 3), "aé");
    assert_eq!(cut("aé", 2), "a…");
}
