use super::*;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

fn limits() -> LeadLimits {
    LeadLimits {
        delegations: 2,
        token_cap: None,
        ask_seconds: 60,
    }
}

fn tools(limits: LeadLimits) -> (tempfile::TempDir, Arc<LeadTools>, Receiver<TaskSpec>) {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = channel();
    let tools = Arc::new(LeadTools::new(dir.path(), limits, 0, tx));
    (dir, tools, rx)
}

fn delegate(tools: &LeadTools, title: &str) -> Result<Value, String> {
    tools.call(
        "delegate",
        &json!({
            "title": title,
            "instructions": "Do the thing.",
            "acceptance": ["It is done"]
        }),
    )
}

#[test]
fn delegate_queues_and_counts_against_the_message_budget() {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(None);
    let first = delegate(&tools, "One").unwrap();
    assert_eq!(first["task_id"], "t1");
    assert_eq!(first["state"], "queued");
    assert_eq!(first["delegations_left"], 1);
    assert_eq!(rx.recv().unwrap().title, "One");
    let second = delegate(&tools, "Two").unwrap();
    assert_eq!(second["task_id"], "t2");
    let refused = delegate(&tools, "Three").unwrap_err();
    assert!(refused.contains("delegation limit reached"), "{refused}");
    assert!(refused.contains("ask_owner"), "{refused}");
    // A new message starts a new budget but keeps the table and the ids.
    tools.begin_message(None);
    let third = delegate(&tools, "Three").unwrap();
    assert_eq!(third["task_id"], "t3");
}

#[test]
fn a_refused_task_starts_no_run() {
    let (_dir, tools, rx) = tools(LeadLimits {
        delegations: 1,
        token_cap: None,
        ask_seconds: 60,
    });
    tools.begin_message(None);
    delegate(&tools, "One").unwrap();
    let _ = rx.recv().unwrap();
    assert!(delegate(&tools, "Two").is_err());
    assert_eq!(tools.tasks().len(), 1);
}

#[test]
fn wait_returns_a_finished_task() {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(Some("main".into()));
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(rx.recv().unwrap().base.as_deref(), Some("main"));
    let waiter = {
        let tools = Arc::clone(&tools);
        let id = id.clone();
        thread::spawn(move || {
            tools
                .call("wait", &json!({ "task_ids": [id], "seconds": 30 }))
                .unwrap()
        })
    };
    // A notification before the waiter parks is not lost: it re-checks
    // the condition before waiting.
    tools.finish(
        &id,
        TaskOutcome {
            state: TaskState::Committed,
            run_task: "lead-1".into(),
            run: "r1".into(),
            branch: "onerig/r1".into(),
            commit: Some("3f2a1bc".into()),
            summary: "Done.".into(),
            diffstat: "1 file changed".into(),
            check: None,
            review: Some(ReviewInfo {
                verdict: "approve".into(),
                summary: "Good.".into(),
                issues: Vec::new(),
            }),
            paused: None,
            message: None,
            tokens: 0,
        },
    );
    let result = waiter.join().unwrap();
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["tasks"][0]["state"], "committed");
    assert_eq!(result["tasks"][0]["commit"], "3f2a1bc");
    assert_eq!(result["tasks"][0]["review"]["verdict"], "approve");
}

#[test]
fn ask_owner_takes_the_owner_answer_and_declines_on_stop() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_owner",
                    &json!({ "question": "Go on?", "choices": ["yes", "no"], "seconds": 30 }),
                )
                .unwrap()
        })
    };
    loop {
        if tools.open_question().is_some() {
            break;
        }
        thread::yield_now();
    }
    assert!(tools.answer("yes"));
    let answer = asked.join().unwrap();
    assert_eq!(answer["answered"], true);
    assert_eq!(answer["answer"], "yes");

    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call("ask_owner", &json!({ "question": "Again?", "seconds": 30 }))
                .unwrap()
        })
    };
    loop {
        if tools.open_question().is_some() {
            break;
        }
        thread::yield_now();
    }
    tools.stop();
    let answer = asked.join().unwrap();
    assert_eq!(answer["answered"], false);
    assert_eq!(answer["declined"], true);
}

#[test]
fn a_task_left_in_flight_by_a_dead_screen_is_stopped_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    {
        let tools = Arc::new(LeadTools::new(dir.path(), limits(), 0, tx.clone()));
        tools.begin_message(None);
        delegate(&tools, "One").unwrap();
    }
    let tools = LeadTools::new(dir.path(), limits(), 0, tx);
    let tasks = tools.tasks();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].state, TaskState::Stopped);
    assert_eq!(tasks[0].message.as_deref(), Some("the screen restarted"));
}

#[test]
fn the_prompt_names_the_message_and_the_task_table() {
    let prompt = turn_prompt(
        "Make it faster",
        &["t1  committed  Speed  (review: approve)".to_string()],
        limits(),
        0,
        Some("owner: hello\nplanner: hi"),
    );
    assert!(prompt.starts_with("# Conversation so far"));
    assert!(prompt.contains("# Owner message\nMake it faster"));
    assert!(prompt.contains("t1  committed  Speed"));
    assert!(prompt.contains("delegations allowed: 2"));
}
