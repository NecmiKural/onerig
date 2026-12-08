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
fn delegate_refuses_arguments_it_cannot_use() {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(None);
    let refuse = |args: Value| tools.call("delegate", &args).unwrap_err();

    assert!(
        refuse(json!({"title": "", "instructions": "x", "acceptance": ["y"]}))
            .contains("1 to 100 characters")
    );
    assert!(
        refuse(json!({"title": "x".repeat(101), "instructions": "x", "acceptance": ["y"]}))
            .contains("1 to 100 characters")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "  ", "acceptance": ["y"]}))
            .contains("worker instructions")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "x", "acceptance": []}))
            .contains("at least one acceptance")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "x", "acceptance": [" "]}))
            .contains("at least one acceptance")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "x", "acceptance": ["y"], "lane": 7}))
            .contains("lane must be a lane name")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "x", "acceptance": ["y"], "lane": "  "}))
            .contains("lane must be a lane name")
    );
    assert!(
        refuse(json!({"title": 7, "instructions": "x", "acceptance": ["y"]}))
            .contains("title must be a string")
    );
    assert!(
        refuse(json!({"title": "T", "instructions": "x", "acceptance": [7]}))
            .contains("acceptance must be a list of strings")
    );

    let queued = tools
        .call(
            "delegate",
            &json!({
                "title": "One",
                "instructions": "x",
                "acceptance": ["y"],
                "lane": "work"
            }),
        )
        .unwrap();
    assert_eq!(queued["task_id"], "t1");
    assert_eq!(rx.recv().unwrap().lane.as_deref(), Some("work"));
}

#[test]
fn delegate_refuses_a_stopped_screen_a_full_cap_and_a_gone_runner() {
    let (_dir, live, _rx) = tools(limits());
    live.begin_message(None);
    live.stop();
    let stopped = delegate(&live, "One").unwrap_err();
    assert!(stopped.contains("stopping"), "{stopped}");

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    let capped = LeadTools::new(
        dir.path(),
        LeadLimits {
            delegations: 2,
            token_cap: Some(0),
            ask_seconds: 60,
        },
        0,
        tx,
    );
    capped.begin_message(None);
    let full = delegate(&capped, "One").unwrap_err();
    assert!(full.contains("token cap"), "{full}");

    let (_dir, gone, rx) = tools(limits());
    gone.begin_message(None);
    drop(rx);
    let lost = delegate(&gone, "One").unwrap_err();
    assert!(lost.contains("runner is gone"), "{lost}");
}

#[test]
fn ask_owner_refuses_arguments_and_a_second_question() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    let refuse = |args: Value| tools.call("ask_owner", &args).unwrap_err();

    assert!(refuse(json!({"question": "  "})).contains("give a question"));
    assert!(
        refuse(json!({"question": "Q", "choices": ["a", "b", "c", "d", "e"]}))
            .contains("at most four choices")
    );
    assert!(
        refuse(json!({"question": "Q", "choices": [7]}))
            .contains("choices must be a list of strings")
    );

    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call("ask_owner", &json!({ "question": "First?" }))
                .unwrap()
        })
    };
    loop {
        if tools.open_question().is_some() {
            break;
        }
        thread::yield_now();
    }
    let busy = refuse(json!({"question": "Second?"}));
    assert!(busy.contains("already waiting"), "{busy}");
    assert!(tools.decline());
    let answer = asked.join().unwrap();
    assert_eq!(answer["declined"], true);

    tools.stop();
    let declined = tools
        .call("ask_owner", &json!({ "question": "Third?" }))
        .unwrap();
    assert_eq!(declined["answered"], false);
    assert_eq!(declined["declined"], true);
}

#[test]
fn waiting_for_an_answer_returns_when_the_deadline_has_passed() {
    let (_dir, tools, _rx) = tools(limits());
    let mut inner = tools.lock();
    inner.question = Some(Question {
        text: String::from("Q"),
        choices: Vec::new(),
        answer: None,
        declined: false,
    });

    let inner = tools.wait_for_answer(inner, Instant::now());

    assert!(inner.question.as_ref().is_some_and(|q| !q.declined));
    assert!(inner.question.as_ref().is_some_and(|q| q.answer.is_none()));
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

fn task(state: TaskState) -> TaskRecord {
    let mut task = TaskRecord::new(String::from("t1"), String::from("A title"));
    task.state = state;
    task
}

#[test]
fn a_task_line_names_the_state_and_its_detail() {
    assert_eq!(task(TaskState::Queued).line(), "t1  queued  A title");
    assert_eq!(task(TaskState::Running).line(), "t1  running  A title");
    assert_eq!(task(TaskState::Stopped).line(), "t1  stopped  A title");
    assert_eq!(
        task(TaskState::Failed).line(),
        "t1  failed  A title  (failed)"
    );

    let mut committed = task(TaskState::Committed);
    committed.review = Some(ReviewInfo {
        verdict: String::from("approve"),
        summary: String::new(),
        issues: Vec::new(),
    });
    assert_eq!(
        committed.line(),
        "t1  committed  A title  (review: approve)"
    );
    assert_eq!(
        task(TaskState::Committed).line(),
        "t1  committed  A title",
        "a committed task with no review says nothing more"
    );

    let mut paused = task(TaskState::Paused);
    paused.paused = Some(PausedInfo {
        reason: String::from("quota"),
        message: String::new(),
    });
    assert_eq!(paused.line(), "t1  paused  A title  (paused: quota)");
    assert_eq!(
        task(TaskState::Paused).line(),
        "t1  paused  A title",
        "a paused task with no reason says nothing more"
    );
}

#[test]
fn a_tool_call_line_names_the_tool_and_its_argument() {
    assert_eq!(
        describe_call("delegate", &json!({ "title": "Add retry" })),
        "lead → delegate  \"Add retry\" · queued"
    );
    assert_eq!(
        describe_call("delegate", &json!({})),
        "lead → delegate  \"\" · queued"
    );
    assert_eq!(
        describe_call("wait", &json!({ "task_ids": ["t1", 7, "t2"] })),
        "lead → wait      t1, t2"
    );
    assert_eq!(describe_call("wait", &json!({})), "lead → wait      ");
    assert_eq!(
        describe_call("ask_owner", &json!({ "question": "Go?" })),
        "lead → ask_owner \"Go?\" — waiting"
    );
    assert_eq!(
        describe_call("ask_owner", &json!({})),
        "lead → ask_owner \"\" — waiting"
    );
    assert_eq!(describe_call("status", &json!({})), "lead → status");
}
