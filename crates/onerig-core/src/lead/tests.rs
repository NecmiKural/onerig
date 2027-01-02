use super::*;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

fn limits() -> LeadLimits {
    LeadLimits {
        delegations: 2,
        token_cap: None,
        ask_seconds: 60,
        yolo: true,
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

fn wait_for_pause(tools: &LeadTools, paused: bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if tools.idle_pause().is_paused() == paused {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "idle pause never became {paused}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn spawn_call(
    tools: &Arc<LeadTools>,
    tool: &'static str,
    args: Value,
) -> thread::JoinHandle<Value> {
    let tools = Arc::clone(tools);
    thread::spawn(move || tools.call(tool, &args).unwrap())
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
fn a_lead_without_a_limit_is_not_told_how_many_are_left() {
    let (_dir, tools, _rx) = tools(LeadLimits {
        delegations: usize::MAX,
        ..limits()
    });

    let queued = delegate(&tools, "One").unwrap();

    assert_eq!(queued["task_id"], "t1");
    assert!(queued.get("delegations_left").is_none(), "{queued}");
}

#[test]
fn the_native_role_says_what_differs_and_survives_a_command_line() {
    let role = native_role();

    assert!(role.starts_with(LEAD_ROLE));
    assert!(role.contains("Ask the owner directly"), "{role}");
    // cmd.exe, which starts npm's codex.cmd, reads a double quote as its own.
    assert!(!role.contains('"'), "{role}");
}

#[test]
fn a_refused_task_starts_no_run() {
    let (_dir, tools, rx) = tools(LeadLimits {
        delegations: 1,
        token_cap: None,
        ask_seconds: 60,
        yolo: true,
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
fn list_projects_answers_with_the_registry_and_refuses_without_one() {
    let (dir, tools, _rx) = tools(limits());
    let refused = tools.call("list_projects", &json!({})).unwrap_err();
    assert!(refused.contains("no projects registry"), "{refused}");

    let path = dir.path().join("projects.toml");
    let mut projects = crate::projects::Projects::load(&path).unwrap();
    projects.add("PMS", dir.path().join("PMS")).unwrap();
    projects.save(&path).unwrap();
    tools.set_projects_path(path);

    let answered = tools.call("list_projects", &json!({})).unwrap();

    assert_eq!(answered["projects"][0]["name"], "PMS", "{answered}");
    let folder = answered["projects"][0]["folder"].as_str().unwrap();
    assert!(folder.ends_with("PMS"), "{folder}");
}

#[test]
fn ask_project_waits_for_the_screens_reply_and_refuses_a_second_ask() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_project",
                    &json!({ "project": "PMS", "message": "what is open in the panel?", "seconds": 30 }),
                )
                .unwrap()
        })
    };
    let ask = loop {
        if let Some(ask) = tools.take_project_ask() {
            break ask;
        }
        thread::yield_now();
    };
    assert_eq!(ask.project, "PMS");
    assert_eq!(ask.message, "what is open in the panel?");
    assert!(
        tools.take_project_ask().is_none(),
        "a taken ask is served once"
    );
    assert!(
        tools
            .call(
                "ask_project",
                &json!({ "project": "Other", "message": "hi", "seconds": 30 })
            )
            .unwrap_err()
            .contains("already being asked")
    );
    assert!(
        !tools.answer_project(ask.id + 1, Ok("wrong".into())),
        "an answer for another id is refused"
    );
    assert!(tools.answer_project(ask.id, Ok("Nothing is open.".into())));
    let answer = asked.join().unwrap();
    assert_eq!(answer["answered"], true);
    assert_eq!(answer["answer"], "Nothing is open.");
}

#[test]
fn ask_project_reports_why_the_project_could_not_be_asked_and_what_stopping_does() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_project",
                    &json!({ "project": "Nope", "message": "hi", "seconds": 30 }),
                )
                .unwrap()
        })
    };
    let ask = loop {
        if let Some(ask) = tools.take_project_ask() {
            break ask;
        }
        thread::yield_now();
    };
    assert!(tools.answer_project(
        ask.id,
        Err("no project named Nope; registered: PMS, PMS-Backend".into())
    ));
    let answer = asked.join().unwrap();
    assert_eq!(answer["answered"], false);
    assert!(
        answer["error"]
            .as_str()
            .unwrap_or_default()
            .contains("no project named Nope"),
        "{answer}"
    );

    let refused = tools
        .call("ask_project", &json!({ "project": "PMS" }))
        .unwrap_err();
    assert!(
        refused.contains("give the other project a message"),
        "{refused}"
    );
    assert!(
        tools
            .call("ask_project", &json!({ "project": "  ", "message": "hi" }))
            .unwrap_err()
            .contains("name a registered project")
    );

    let asked = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_project",
                    &json!({ "project": "PMS", "message": "hi", "seconds": 30 }),
                )
                .unwrap()
        })
    };
    loop {
        if tools.take_project_ask().is_some() {
            break;
        }
        thread::yield_now();
    }
    tools.stop();
    let answer = asked.join().unwrap();
    assert_eq!(answer["answered"], false);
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
                "lane": "work",
                "branch": "fix/login"
            }),
        )
        .unwrap();
    assert_eq!(queued["task_id"], "t1");
    let spec = rx.recv().unwrap();
    assert_eq!(spec.lane.as_deref(), Some("work"));
    assert_eq!(spec.branch.as_deref(), Some("fix/login"));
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
            yolo: true,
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

fn prompt_with_yolo(yolo: bool) -> String {
    turn_prompt("Go", &[], LeadLimits { yolo, ..limits() }, 0, None)
}

#[test]
fn the_prompt_states_shell_rules_and_tool_autonomy_for_both_yolo_modes() {
    let yolo = prompt_with_yolo(true);
    let ask_first = prompt_with_yolo(false);
    let cases = [
        (
            &yolo,
            "delegations allowed: 2\nshell: any command (yolo is on); merge or push only when \
             the owner asks\n",
            None,
        ),
        (
            &yolo,
            "tools: yolo is on — delegate, list_projects, ask_project and delegate_in are yours \
             to call on your own judgement, without asking the owner first\n",
            None,
        ),
        (
            &ask_first,
            "shell: read-only git only (git log, git diff, git status, git show, git grep); you \
             cannot merge or push; the owner can allow it with /yolo on\n",
            Some("any command"),
        ),
        (
            &ask_first,
            "tools: yolo is off — before you delegate, ask or delegate in another project, say \
             which tool you would use and why, and wait for the owner's answer\n",
            Some("yours to call"),
        ),
    ];
    for (prompt, expected, absent) in cases {
        assert!(prompt.contains(expected), "{prompt}");
        if let Some(absent) = absent {
            assert!(!prompt.contains(absent), "{prompt}");
        }
    }
}

#[test]
fn the_role_tells_the_lead_its_tools_are_its_own_to_reach_for() {
    assert!(
        LEAD_ROLE.contains("These tools are yours to reach for"),
        "{LEAD_ROLE}"
    );
    for tool in [
        "delegate(title, instructions, acceptance, lane?, branch?)",
        "wait(task_ids, seconds)",
        "ask_owner(question, choices?)",
        "ask_project(project, message, seconds?)",
        "delegate_in(project, title, instructions, acceptance, lane?, branch?, seconds?)",
        "list_projects()",
        "status()",
        "diff(task_id, path?)",
        "search_history(query, scope?, id?, case_sensitive?, limit?)",
        "read_history(kind, id, start?, end?, max_bytes?)",
        "second_opinion(question, task_id?, lane?, stance?)",
    ] {
        assert!(LEAD_ROLE.contains(tool), "{tool} is not in LEAD_ROLE");
    }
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
    assert_eq!(
        describe_call("diff", &json!({ "task_id": "t1" })),
        "lead → diff      t1"
    );
    assert_eq!(
        describe_call("diff", &json!({ "task_id": "t1", "path": " src/a.rs " })),
        "lead → diff      t1 (src/a.rs)"
    );
    assert_eq!(
        describe_call("diff", &json!({ "task_id": "t1", "path": "   " })),
        "lead → diff      t1"
    );
    assert_eq!(describe_call("diff", &json!({})), "lead → diff      ");
    assert_eq!(
        describe_call("search_history", &json!({ "query": "needle" })),
        "lead → search_history \"needle\""
    );
    assert_eq!(
        describe_call(
            "search_history",
            &json!({ "query": "needle", "scope": "all" })
        ),
        "lead → search_history \"needle\""
    );
    assert_eq!(
        describe_call(
            "search_history",
            &json!({ "query": "needle", "scope": "runs" })
        ),
        "lead → search_history \"needle\" (runs)"
    );
    assert_eq!(
        describe_call(
            "search_history",
            &json!({ "query": "needle", "id": " s1 " })
        ),
        "lead → search_history \"needle\" (id: s1)"
    );
    assert_eq!(
        describe_call(
            "search_history",
            &json!({ "query": "needle", "id": "s1", "scope": "runs" })
        ),
        "lead → search_history \"needle\" (id: s1, runs)"
    );
    assert_eq!(
        describe_call("search_history", &json!({})),
        "lead → search_history \"\""
    );
    assert_eq!(
        describe_call("read_history", &json!({ "kind": "session", "id": "s1" })),
        "lead → read_history session s1"
    );
    assert_eq!(
        describe_call(
            "read_history",
            &json!({ "kind": "session", "id": "s1", "start": 5 })
        ),
        "lead → read_history session s1 #5"
    );
    assert_eq!(
        describe_call(
            "read_history",
            &json!({ "kind": "run", "id": "r1", "end": 9 })
        ),
        "lead → read_history run r1 #1-9"
    );
    assert_eq!(
        describe_call(
            "read_history",
            &json!({ "kind": "session", "id": "s1", "start": 2, "end": 4 })
        ),
        "lead → read_history session s1 #2-4"
    );
    assert_eq!(
        describe_call("second_opinion", &json!({ "question": "Safe?\nMore" })),
        "lead → second_opinion \"Safe?\" — asking"
    );
    assert_eq!(
        describe_call(
            "ask_project",
            &json!({ "project": "PMS", "message": "Status?" })
        ),
        "lead → ask_project PMS \"Status?\" — waiting"
    );
    assert_eq!(
        describe_call(
            "delegate_in",
            &json!({ "project": "PMS", "title": "Fix bug\nMore" })
        ),
        "lead → delegate_in PMS \"Fix bug\" · running"
    );
    assert_eq!(describe_call("other_tool", &json!({})), "lead → other_tool");
}

fn inner_with(limits: LeadLimits) -> Inner {
    let (queue, _gone) = channel();
    Inner {
        limits,
        session_tokens: 0,
        message_tokens: 0,
        used_delegations: 0,
        base: None,
        next: 1,
        tasks: std::collections::BTreeMap::new(),
        question: None,
        project_ask: None,
        project_delegation: None,
        next_ask: 0,
        projects_path: None,
        runtime: None,
        active_lead_lane: None,
        stopping: false,
        queue,
        steer: Vec::new(),
    }
}

fn open_question(declined: bool, answer: Option<&str>) -> Question {
    Question {
        text: String::from("Q"),
        choices: Vec::new(),
        answer: answer.map(str::to_string),
        declined,
    }
}

#[test]
fn wait_seconds_uses_its_default_and_its_bounds() {
    let limits = limits();

    assert_eq!(limits.wait_seconds(None), 30);
    assert_eq!(limits.wait_seconds(Some(0)), 1);
    assert_eq!(
        limits.wait_seconds(Some(MAX_WAIT_SECONDS + 1)),
        MAX_WAIT_SECONDS
    );
}

#[test]
fn a_missing_question_reads_as_declined() {
    let question = Question::declined();

    assert!(question.declined);
    assert!(question.text.is_empty());
    assert!(question.answer.is_none());
}

#[test]
fn a_task_that_is_not_in_the_table_counts_as_terminal() {
    let mut inner = inner_with(limits());
    inner
        .tasks
        .insert(String::from("t1"), task(TaskState::Running));

    assert!(inner.terminal(&[String::from("t9")]));
    assert!(!inner.terminal(&[String::from("t1")]));
    assert!(!inner.terminal(&[String::from("t1"), String::from("t9")]));
}

#[test]
fn the_token_cap_counts_the_session_and_the_message_together() {
    let mut inner = inner_with(LeadLimits {
        delegations: 2,
        token_cap: Some(10),
        ask_seconds: 60,
        yolo: true,
    });
    inner.session_tokens = 6;
    inner.message_tokens = 4;

    assert!(inner.over_cap());
    inner.message_tokens = 3;
    assert!(!inner.over_cap());
}

#[test]
fn a_saved_next_of_zero_starts_again_at_one() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("tasks.json"),
        json!({ "v": 1, "next": 0, "tasks": [] }).to_string(),
    )
    .unwrap();
    let (tx, _rx) = channel();
    let tools = LeadTools::new(dir.path(), limits(), 0, tx);
    tools.begin_message(None);

    let queued = delegate(&tools, "One").unwrap();

    assert_eq!(queued["task_id"], "t1");
}

#[test]
fn stopping_or_declining_marks_the_open_question_declined() {
    let stop: fn(&LeadTools) = |tools| tools.stop();
    let decline: fn(&LeadTools) = |tools| assert!(tools.decline());
    for act in [stop, decline] {
        let (_dir, tools, _rx) = tools(limits());
        tools.lock().question = Some(open_question(false, None));

        act(&tools);

        assert!(tools.lock().question.as_ref().is_some_and(|q| q.declined));
    }
}

#[test]
fn only_an_unanswered_and_undeclined_question_is_open() {
    let (_dir, tools, _rx) = tools(limits());
    tools.lock().question = Some(open_question(false, None));
    assert!(tools.open_question().is_some());

    tools.lock().question = Some(open_question(false, Some("yes")));
    assert!(tools.open_question().is_none());

    tools.lock().question = Some(open_question(true, None));
    assert!(tools.open_question().is_none());
}

#[test]
fn answering_or_declining_without_a_question_does_nothing() {
    let (_dir, tools, _rx) = tools(limits());

    assert!(!tools.answer("yes"));
    assert!(!tools.decline());
}

fn base_outcome(state: TaskState, branch: &str, commit: Option<&str>) -> TaskOutcome {
    TaskOutcome {
        state,
        run_task: String::new(),
        run: String::new(),
        branch: branch.to_string(),
        commit: commit.map(str::to_string),
        summary: String::new(),
        diffstat: String::new(),
        check: None,
        review: None,
        paused: None,
        message: None,
        tokens: 0,
    }
}

fn next_base_after(outcome: TaskOutcome) -> Option<String> {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(Some(String::from("main")));
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(rx.recv().unwrap().base.as_deref(), Some("main"));
    tools.finish(&id, outcome);

    delegate(&tools, "Two").unwrap();

    rx.recv().unwrap().base
}

#[test]
fn a_finished_task_sets_the_next_base_from_its_commit_or_branch() {
    let cases = [
        (
            base_outcome(TaskState::Failed, "onerig/failed", None),
            "main",
        ),
        (
            base_outcome(TaskState::Committed, "onerig/r1", Some("cba62b11")),
            "cba62b11",
        ),
        (
            base_outcome(TaskState::Committed, "onerig/r1", None),
            "onerig/r1",
        ),
    ];
    for (outcome, expected) in cases {
        let base = next_base_after(outcome);
        assert_eq!(base.as_deref(), Some(expected));
    }
}

#[test]
fn a_steered_message_rides_along_with_the_next_tool_result_once() {
    let (dir, tools, _rx) = tools(limits());
    tools.set_projects_path(dir.path().join("projects.toml"));
    tools.begin_message(None);

    let plain = tools.call("list_projects", &json!({})).unwrap();
    assert!(plain.get("owner_steer").is_none());

    assert!(tools.steer("also fix the docs"));
    assert_eq!(tools.steer_pending(), vec!["also fix the docs".to_string()]);
    let steered = tools.call("list_projects", &json!({})).unwrap();
    assert_eq!(steered["owner_steer"], json!(["also fix the docs"]));
    assert!(tools.steer_pending().is_empty());
    let after = tools.call("list_projects", &json!({})).unwrap();
    assert!(after.get("owner_steer").is_none());
}

#[test]
fn a_steer_wakes_a_waiting_wait_without_calling_it_a_timeout() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let steering = {
        let tools = Arc::clone(&tools);
        thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(80));
            assert!(tools.steer("stop after this task"));
        })
    };
    let started = std::time::Instant::now();

    let out = tools
        .call("wait", &json!({ "task_ids": [id], "seconds": 30 }))
        .unwrap();
    steering.join().unwrap();

    assert_eq!(out["owner_steer"], json!(["stop after this task"]));
    assert_eq!(out["timed_out"], false);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the wait woke on the steer, not its timeout"
    );
}

#[test]
fn a_new_message_and_a_stop_drop_unsent_steered_words() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);
    assert!(tools.steer("one"));
    tools.begin_message(None);
    assert!(
        tools.steer_pending().is_empty(),
        "a new message clears them"
    );

    assert!(tools.steer("two"));
    tools.stop();
    assert!(!tools.steer("three"), "a stopping link refuses the steer");
    tools.clear_steer();
    assert!(tools.steer_pending().is_empty());
}

#[test]
fn wait_names_only_the_tasks_it_does_not_know() {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(None);
    delegate(&tools, "One").unwrap();
    let _ = rx.recv().unwrap();

    let error = tools
        .call("wait", &json!({ "task_ids": ["t1", "t9"] }))
        .unwrap_err();

    assert!(error.contains("t9"), "{error}");
    assert!(!error.contains("t1"), "{error}");
}

#[test]
fn the_prompt_stops_at_the_task_line_limit() {
    let (_dir, tools, _rx) = tools(limits());
    let mut inner = tools.lock();
    for index in 1..=PROMPT_TASK_LINES {
        inner.tasks.insert(
            format!("t{index}"),
            TaskRecord::new(format!("t{index}"), String::from("A title")),
        );
    }
    drop(inner);

    let lines = tools.prompt_tasks();

    assert_eq!(lines.len(), PROMPT_TASK_LINES);
    assert!(!lines.iter().any(|line| line.contains("older tasks")));

    let mut inner = tools.lock();
    inner.tasks.insert(
        String::from("t99"),
        TaskRecord::new(String::from("t99"), String::from("A title")),
    );
    drop(inner);
    let lines = tools.prompt_tasks();
    assert_eq!(lines.len(), PROMPT_TASK_LINES + 1);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("… and 1 older tasks")
    );
}

#[test]
fn only_a_waiting_question_blocks_another_one() {
    let mut inner = inner_with(limits());
    inner.question = Some(open_question(false, None));
    assert!(another_question_waiting(&inner));

    inner.question = Some(open_question(false, Some("yes")));
    assert!(!another_question_waiting(&inner));

    inner.question = Some(open_question(true, None));
    assert!(!another_question_waiting(&inner));
}

#[test]
fn an_answer_is_reported_only_when_the_question_was_not_declined() {
    assert_eq!(
        question_answer(open_question(false, Some("yes")), false),
        json!({ "answered": true, "answer": "yes" })
    );
    assert_eq!(
        question_answer(open_question(true, Some("yes")), false),
        declined_answer()
    );
    assert_eq!(
        question_answer(open_question(false, None), false),
        declined_answer()
    );
    assert_eq!(
        question_answer(open_question(false, Some("yes")), true),
        declined_answer()
    );
}

struct Gate {
    open: Mutex<bool>,
    ready: std::sync::Condvar,
}

impl Gate {
    fn new() -> Arc<Gate> {
        Arc::new(Gate {
            open: Mutex::new(false),
            ready: std::sync::Condvar::new(),
        })
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            let (guard, timeout) = self
                .ready
                .wait_timeout(open, Duration::from_secs(5))
                .unwrap();
            open = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.ready.notify_all();
    }
}

struct OpinionRunner {
    outcomes: std::sync::Arc<Mutex<std::collections::VecDeque<crate::runner::Outcome>>>,
    seen: std::sync::Arc<Mutex<Vec<(String, crate::runner::Job)>>>,
    tokens: u64,
    gate: Option<Arc<Gate>>,
}

impl crate::runner::Runner for OpinionRunner {
    fn preflight(
        &mut self,
        _lane: &str,
    ) -> Result<crate::runner::Probe, crate::runner::ProbeError> {
        Ok(crate::runner::Probe {
            version: "test".to_string(),
        })
    }

    fn quota(&mut self, _lane: &str) -> Option<crate::runner::QuotaReport> {
        None
    }

    fn run(
        &mut self,
        lane: &str,
        job: &crate::runner::Job,
        _on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(crate::runner::HarnessEvent),
    ) -> crate::runner::Outcome {
        if let Some(gate) = &self.gate {
            gate.wait();
        }
        self.seen
            .lock()
            .unwrap()
            .push((lane.to_string(), job.clone()));
        if self.tokens > 0 {
            on_event(crate::runner::HarnessEvent::Usage(crate::runner::Usage {
                input: self.tokens,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cost_micros: None,
            }));
        }
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(crate::runner::Outcome::Failed {
                kind: crate::runner::FailureKind::Unknown,
                message: "no scripted outcome".to_string(),
                reset_at: None,
            })
    }
}

fn opinion_config() -> crate::config::Config {
    crate::config::parse(
        "[run]\nmode = \"lead\"\n\n\
         [roles]\nlead = [\"lead_c\"]\nplanner = [\"lead_c\"]\nreviewer = [\"lead_c\", \"rev_o\", \"rev_d\"]\nworker = [\"worker_pi\"]\n\n\
         [lanes.lead_c]\nharness = \"claude\"\nmodel = \"opus\"\n\n\
         [lanes.rev_c]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
         [lanes.rev_o]\nharness = \"codex\"\nmodel = \"gpt-5\"\nprovider = \"openai\"\n\n\
         [lanes.rev_d]\nharness = \"codex\"\nmodel = \"deepseek-chat\"\nprovider = \"deepseek\"\n\n\
         [lanes.worker_pi]\nharness = \"pi\"\nmodel = \"m\"\nbase_url = \"http://127.0.0.1:11434/v1\"\naccept_vendor_terms_risk = true\n\n\
         [lanes.rev_off]\nharness = \"agy\"\nmodel = \"gemini-4-hydrogen-medium\"\nmode = \"off\"\n\n\
         [lanes.rev_manual]\nharness = \"agy\"\nmodel = \"gemini-4-hydrogen-medium\"\nmode = \"handover\"\n",
        true,
    )
    .unwrap()
}

fn attach_runtime(
    dir: &Path,
    tools: &LeadTools,
    config: crate::config::Config,
    outcomes: Vec<crate::runner::Outcome>,
    tokens: u64,
) -> std::sync::Arc<Mutex<Vec<(String, crate::runner::Job)>>> {
    attach_runtime_with_gate(dir, tools, config, outcomes, tokens, None)
}

fn attach_runtime_with_gate(
    dir: &Path,
    tools: &LeadTools,
    config: crate::config::Config,
    outcomes: Vec<crate::runner::Outcome>,
    tokens: u64,
    gate: Option<Arc<Gate>>,
) -> std::sync::Arc<Mutex<Vec<(String, crate::runner::Job)>>> {
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let queue = std::sync::Arc::new(Mutex::new(std::collections::VecDeque::from(outcomes)));
    let seen_ref = Arc::clone(&seen);
    let make_runner: Arc<Mutex<RunnerFactory>> = Arc::new(Mutex::new(Box::new(move |_| {
        Some(Box::new(OpinionRunner {
            outcomes: Arc::clone(&queue),
            seen: Arc::clone(&seen_ref),
            tokens,
            gate: gate.clone(),
        }))
    })));
    tools.set_runtime(LeadRuntime {
        config,
        repo: dir.to_path_buf(),
        session_dir: dir.to_path_buf(),
        data_home: dir.to_path_buf(),
        stop: crate::halt::Halt::new(),
        make_runner,
    });
    seen
}

#[test]
fn opinion_args_validates_question_optionals_and_stance() {
    assert!(opinion_args(&json!({})).is_err());
    assert!(opinion_args(&json!({ "question": "   " })).is_err());
    assert!(opinion_args(&json!({ "question": "ok", "task_id": " " })).is_err());
    assert!(opinion_args(&json!({ "question": "ok", "lane": "" })).is_err());
    assert!(opinion_args(&json!({ "question": "ok", "stance": "maybe" })).is_err());
    assert!(opinion_args(&json!({ "question": "ok", "stance": 3 })).is_err());

    let default = opinion_args(&json!({ "question": "  why? " })).unwrap();
    assert_eq!(default.question, "why?");
    assert_eq!(default.stance, args::Stance::Neutral);
    assert_eq!(default.task_id, None);
    assert_eq!(default.lane, None);

    let parsed = opinion_args(&json!({
        "question": "Ship?",
        "task_id": " t1 ",
        "lane": "rev_o",
        "stance": "against",
    }))
    .unwrap();
    assert_eq!(parsed.task_id.as_deref(), Some("t1"));
    assert_eq!(parsed.lane.as_deref(), Some("rev_o"));
    assert_eq!(parsed.stance, args::Stance::Against);

    let pro = opinion_args(&json!({ "question": "Ship?", "stance": "for" })).unwrap();
    assert_eq!(pro.stance, args::Stance::For);
}

#[test]
fn select_lanes_and_same_vendor_pick_only_usable_other_vendor_reviewers() {
    let config = opinion_config();
    assert!(opinion::same_vendor(
        "lead_c",
        &config.lanes["lead_c"],
        "rev_c",
        &config.lanes["rev_c"]
    ));
    assert!(!opinion::same_vendor(
        "rev_o",
        &config.lanes["rev_o"],
        "rev_d",
        &config.lanes["rev_d"]
    ));

    let fake_cfg = crate::config::parse(
        "[roles]\nlead = [\"f1\"]\nplanner = [\"f1\"]\nreviewer = [\"f1\", \"f2\"]\nworker = [\"f1\"]\n\
         [lanes.f1]\nharness = \"fake\"\nscript = \"a.json\"\n\
         [lanes.f2]\nharness = \"fake\"\nscript = \"a.json\"\n",
        true,
    )
    .unwrap();
    assert!(opinion::same_vendor(
        "f1",
        &fake_cfg.lanes["f1"],
        "f1",
        &fake_cfg.lanes["f1"]
    ));
    assert!(!opinion::same_vendor(
        "f1",
        &fake_cfg.lanes["f1"],
        "f2",
        &fake_cfg.lanes["f2"]
    ));

    let mut auto_cfg = config.clone();
    auto_cfg.roles.reviewer.push("rev_off".to_string());
    auto_cfg.roles.reviewer.push("rev_manual".to_string());
    auto_cfg.roles.reviewer.push("worker_pi".to_string());
    auto_cfg.roles.reviewer.push("missing".to_string());
    let auto = opinion::select_lanes(&auto_cfg, Some("lead_c"), None).unwrap();
    assert_eq!(auto, vec!["rev_o".to_string(), "rev_d".to_string()]);

    assert!(
        opinion::select_lanes(&config, Some("lead_c"), Some("nope"))
            .unwrap_err()
            .contains("no lane named nope")
    );
    assert!(
        opinion::select_lanes(&config, Some("lead_c"), Some("rev_off"))
            .unwrap_err()
            .contains("is off")
    );
    assert!(
        opinion::select_lanes(&config, Some("lead_c"), Some("rev_manual"))
            .unwrap_err()
            .contains("is manual")
    );
    assert!(
        opinion::select_lanes(&config, Some("lead_c"), Some("worker_pi"))
            .unwrap_err()
            .contains("cannot review")
    );
    assert!(
        opinion::select_lanes(&config, Some("lead_c"), Some("rev_c"))
            .unwrap_err()
            .contains("same vendor")
    );
    assert_eq!(
        opinion::select_lanes(&config, Some("lead_c"), Some("rev_d")).unwrap(),
        vec!["rev_d".to_string()]
    );

    let same_only = crate::config::parse(
        "[roles]\nlead = [\"lead_c\"]\nplanner = [\"lead_c\"]\nreviewer = [\"rev_c\"]\nworker = [\"rev_c\"]\n\
         [lanes.lead_c]\nharness = \"claude\"\nmodel = \"opus\"\n\
         [lanes.rev_c]\nharness = \"claude\"\nmodel = \"sonnet\"\n",
        true,
    )
    .unwrap();
    assert!(
        opinion::select_lanes(&same_only, Some("lead_c"), None)
            .unwrap_err()
            .contains("no reviewer lane on another vendor")
    );
    let mut empty_rev = same_only.clone();
    empty_rev.roles.reviewer.clear();
    assert!(
        opinion::select_lanes(&empty_rev, None, None)
            .unwrap_err()
            .contains("no reviewer lane is available")
    );
}

#[test]
fn build_prompt_and_status_payload_include_expected_fields() {
    let for_prompt = opinion::build_prompt("Use Arc?", args::Stance::For, Some("ctx"));
    assert!(for_prompt.contains("FOR"), "{for_prompt}");
    assert!(for_prompt.contains("# Task context\nctx"), "{for_prompt}");
    let against_prompt = opinion::build_prompt("Use Arc?", args::Stance::Against, None);
    assert!(against_prompt.contains("AGAINST"), "{against_prompt}");
    assert!(!against_prompt.contains("# Task context"));

    let (dir, tools, _rx) = tools(limits());
    let no_rt = tools.call("status", &json!({})).unwrap();
    assert_eq!(no_rt["mode"], "lead");
    assert_eq!(no_rt["delegations_left"], 2);
    assert_eq!(no_rt["lanes"], json!([]));

    let config = opinion_config();
    attach_runtime(dir.path(), &tools, config, Vec::new(), 0);
    tools.begin_message(None);
    delegate(&tools, "First").unwrap();
    tools.finish(
        "t1",
        TaskOutcome {
            state: TaskState::Committed,
            run_task: "lead-1".into(),
            run: "r1".into(),
            branch: "main".into(),
            commit: Some("abc123".into()),
            summary: "Secret summary".into(),
            diffstat: "1 file changed".into(),
            check: None,
            review: None,
            paused: None,
            message: None,
            tokens: 0,
        },
    );
    let mut queued = TaskRecord::new("t2".into(), "Second".into());
    queued.state = TaskState::Queued;
    tools.lock().tasks.insert("t2".into(), queued);

    let out = tools.call("status", &json!({})).unwrap();
    assert_eq!(out["mode"], "lead");
    assert_eq!(out["lead_chain"], json!(["lead_c"]));
    assert_eq!(out["delegations_left"], 1);
    let tasks = out["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["id"], "t1");
    assert_eq!(tasks[0]["branch"], "main");
    assert!(tasks[0].get("summary").is_none());
    assert!(tasks[0].get("diffstat").is_none());
    assert_eq!(tasks[1]["id"], "t2");
    assert!(tasks[1].get("branch").is_none());
    let lanes = out["lanes"].as_array().unwrap();
    let off = lanes.iter().find(|l| l["name"] == "rev_off").unwrap();
    let manual = lanes.iter().find(|l| l["name"] == "rev_manual").unwrap();
    let worker = lanes.iter().find(|l| l["name"] == "worker_pi").unwrap();
    assert_eq!(off["status"], "off");
    assert_eq!(manual["status"], "manual");
    assert_eq!(worker["status"], "ready");
    assert_eq!(worker["roles"], json!(["worker"]));
}

#[test]
fn second_opinion_falls_back_across_reviewers_records_tokens_and_refuses_invalid_calls() {
    let (dir, tools, _rx) = tools(limits());
    assert!(
        tools
            .call("second_opinion", &json!({ "question": "ok?" }))
            .unwrap_err()
            .contains("no live host runtime")
    );

    let seen = attach_runtime(
        dir.path(),
        &tools,
        opinion_config(),
        vec![
            crate::runner::Outcome::Failed {
                kind: crate::runner::FailureKind::Unknown,
                message: "first down".into(),
                reset_at: None,
            },
            crate::runner::Outcome::Done {
                text: "Looks risky.".into(),
                structured: None,
            },
        ],
        42,
    );
    tools.set_active_lead_lane(Some("lead_c".into()));
    assert!(
        tools
            .call(
                "second_opinion",
                &json!({ "question": "ok?", "task_id": "t99" })
            )
            .unwrap_err()
            .contains("no task t99")
    );

    let out = tools
        .call(
            "second_opinion",
            &json!({ "question": "Keep retry?", "stance": "against" }),
        )
        .unwrap();
    assert_eq!(out["lane"], "rev_d");
    assert_eq!(out["answer"], "Looks risky.");
    assert_eq!(tools.lead_tokens(), 84);
    let recorded = seen.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].0, "rev_o");
    assert_eq!(recorded[1].0, "rev_d");
    assert_eq!(recorded[0].1.role, crate::runner::Role::Reviewer);
    assert!(recorded[0].1.schema.is_none());
    assert!(!recorded[0].1.yolo);
    assert!(recorded[0].1.prompt.contains("AGAINST"));
    drop(recorded);

    tools.stop();
    assert!(
        tools
            .call("second_opinion", &json!({ "question": "after stop?" }))
            .unwrap_err()
            .contains("stopping")
    );
}

#[test]
fn status_and_opinion_cover_pipeline_saved_lead_task_context_and_runner_errors() {
    // status with unlimited delegations, pipeline mode, and set_config
    let (dir, tools, _rx) = tools(LeadLimits {
        delegations: usize::MAX,
        ..limits()
    });
    let mut pipe_cfg = opinion_config();
    pipe_cfg.run.mode = crate::config::WorkMode::Pipeline;
    attach_runtime(dir.path(), &tools, opinion_config(), Vec::new(), 0);
    tools.set_config(pipe_cfg);
    let st = tools.call("status", &json!({})).unwrap();
    assert_eq!(st["mode"], "pipeline");
    assert_eq!(st["delegations_left"], Value::Null);

    // resolve_lead_lane fallback order: active -> saved LeadSession -> roles.lead.first()
    let cfg = opinion_config();
    assert_eq!(
        opinion::resolve_lead_lane(&cfg, Some("rev_o"), dir.path()).as_deref(),
        Some("rev_o")
    );
    assert_eq!(
        opinion::resolve_lead_lane(&cfg, None, dir.path()).as_deref(),
        Some("lead_c")
    );
    let saved = turn::LeadSession {
        v: 1,
        lane: "rev_d".to_string(),
        account: None,
        session: Some("sess-1".to_string()),
        tokens: 0,
        steps: Vec::new(),
    };
    saved.write(dir.path()).unwrap();
    assert_eq!(
        opinion::resolve_lead_lane(&cfg, None, dir.path()).as_deref(),
        Some("rev_d")
    );

    // task_context with empty branch, non-empty branch, review, diffstat, and real git commit
    let mut empty = TaskRecord::new("t1".into(), "Empty".into());
    empty.state = TaskState::Queued;
    let (empty_ctx, empty_clamp) = opinion::task_context(dir.path(), &empty);
    assert!(empty_ctx.contains("no branch"), "{empty_ctx}");
    assert!(empty_clamp.is_none());

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git_cmd = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git_cmd(&["init", "-q", "-b", "main"]);
    git_cmd(&["config", "user.name", "Test"]);
    git_cmd(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git_cmd(&["add", "a.txt"]);
    git_cmd(&["commit", "-q", "-m", "init"]);
    let hash = git_cmd(&["rev-parse", "HEAD"]);

    let mut full = TaskRecord::new("t2".into(), "Full".into());
    full.state = TaskState::Committed;
    full.branch = "feat/x".into();
    full.review = Some(ReviewInfo {
        verdict: "approve".into(),
        summary: "Looks good".into(),
        issues: Vec::new(),
    });
    full.diffstat = "1 file changed".into();
    full.commit = Some(hash.clone());
    let (full_ctx, full_clamp) = opinion::task_context(&repo, &full);
    assert!(full_ctx.contains("feat/x"), "{full_ctx}");
    assert!(full_ctx.contains("Last review: approve"), "{full_ctx}");
    assert!(full_ctx.contains("Diffstat:\n1 file changed"), "{full_ctx}");
    assert!(
        full_ctx.contains(&format!("Commit {hash} diff:")),
        "{full_ctx}"
    );
    assert!(full_ctx.contains("+hello"), "{full_ctx}");
    assert!(full_clamp.is_none());

    // run_opinion: make_runner returns None
    let no_runner_rt = LeadRuntime {
        config: opinion_config(),
        repo: repo.clone(),
        session_dir: dir.path().to_path_buf(),
        data_home: dir.path().to_path_buf(),
        stop: crate::halt::Halt::new(),
        make_runner: Arc::new(Mutex::new(Box::new(|_| None))),
    };
    tools.set_runtime(no_runner_rt);
    tools.set_active_lead_lane(Some("lead_c".into()));
    assert!(
        tools
            .call("second_opinion", &json!({ "question": "q" }))
            .unwrap_err()
            .contains("cannot build reviewer lanes")
    );

    // run_opinion: all lanes fail -> returns last error message
    attach_runtime(
        dir.path(),
        &tools,
        opinion_config(),
        vec![
            crate::runner::Outcome::Failed {
                kind: crate::runner::FailureKind::Unknown,
                message: "first err".into(),
                reset_at: None,
            },
            crate::runner::Outcome::Failed {
                kind: crate::runner::FailureKind::Unknown,
                message: "last err".into(),
                reset_at: None,
            },
        ],
        0,
    );
    let err = tools
        .call("second_opinion", &json!({ "question": "q" }))
        .unwrap_err();
    assert!(err.contains("last err"), "{err}");

    // run_opinion: runtime.stop stops immediately
    let stopped_halt = crate::halt::Halt::new();
    stopped_halt.stop();
    tools.set_runtime(LeadRuntime {
        config: opinion_config(),
        repo,
        session_dir: dir.path().to_path_buf(),
        data_home: dir.path().to_path_buf(),
        stop: stopped_halt,
        make_runner: Arc::new(Mutex::new(Box::new(|_| None))),
    });
    assert!(
        tools
            .call("second_opinion", &json!({ "question": "q" }))
            .unwrap_err()
            .contains("stopping")
    );
}

#[test]
fn second_opinion_reports_the_task_diff_it_clamped() {
    let (dir, tools, _rx) = tools(limits());
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = crate::worktree::Git::isolated();
    git.must(&repo, &["init", "-q", "-b", "main"]);
    git.must(&repo, &["config", "user.name", "Test"]);
    git.must(&repo, &["config", "user.email", "test@example.invalid"]);
    let large: String = (0..4000).map(|i| format!("line {i}\n")).collect();
    std::fs::write(repo.join("large.txt"), large).unwrap();
    git.must(&repo, &["add", "-A"]);
    git.must(&repo, &["commit", "-q", "-m", "Add large"]);
    let hash = git.run(&repo, &["rev-parse", "HEAD"]).unwrap();
    let hash = hash.trim().to_string();
    let full = git.show_commit(&repo, &hash).unwrap();
    assert!(full.diff.len() > 32 * 1024, "fixture is over the cap");

    let mut record = TaskRecord::new("t1".into(), "Add large".into());
    record.state = TaskState::Committed;
    record.branch = "main".into();
    record.commit = Some(hash);
    tools.lock().tasks.insert("t1".into(), record.clone());

    let (ctx, clamp) = opinion::task_context(&repo, &record);
    assert!(ctx.contains("Commit"), "{ctx}");
    assert_eq!(
        clamp,
        Some(Clamp::bytes("task_diff", full.diff.len(), 32 * 1024))
    );

    attach_runtime(
        &repo,
        &tools,
        opinion_config(),
        vec![crate::runner::Outcome::Done {
            text: "Compact it.".into(),
            structured: None,
        }],
        0,
    );
    tools.set_active_lead_lane(Some("lead_c".into()));
    let out = tools
        .call(
            "second_opinion",
            &json!({ "question": "Is the diff too large?", "task_id": "t1" }),
        )
        .unwrap();
    assert_eq!(
        out["clamped"],
        json!([{
            "field": "task_diff",
            "requested": full.diff.len(),
            "applied": 32 * 1024,
            "unit": "bytes"
        }]),
        "{out}"
    );
}

fn delegation_args_json(project: &str, seconds: u64) -> Value {
    json!({
        "project": project,
        "title": "Add helper",
        "instructions": "Write helper.",
        "acceptance": ["helper exists"],
        "seconds": seconds,
    })
}

fn fake_outcome(state: TaskState, tokens: u64) -> TaskOutcome {
    TaskOutcome {
        state,
        run_task: "lead-1".into(),
        run: "r1".into(),
        branch: "main".into(),
        commit: (state == TaskState::Committed).then(|| "deadbeef".into()),
        summary: "Done.".into(),
        diffstat: "1 file changed".into(),
        check: None,
        review: None,
        paused: (state == TaskState::Paused).then(|| PausedInfo {
            reason: "attempts_exhausted".into(),
            message: "stop".into(),
        }),
        message: (state == TaskState::Failed).then(|| "boom".into()),
        tokens,
    }
}

#[test]
fn project_delegation_args_validates_project_and_task_fields() {
    assert!(
        project_delegation_args(&json!({}))
            .err()
            .unwrap_or_default()
            .contains("delegate_in: name a registered project")
    );
    assert!(
        project_delegation_args(&delegation_args_json("  ", 30))
            .err()
            .unwrap_or_default()
            .contains("delegate_in: name a registered project")
    );
    assert!(
        project_delegation_args(&json!({ "project": "PMS" }))
            .err()
            .is_some()
    );
    let parsed = project_delegation_args(&delegation_args_json(" PMS ", 45)).unwrap();
    assert_eq!(parsed.project, "PMS");
    assert_eq!(parsed.task.title, "Add helper");
    assert_eq!(parsed.seconds, Some(45));
}

#[test]
fn delegate_in_records_outcome_tokens_refuses_second_and_refunds_on_error() {
    let (_dir, one, _rx) = tools(LeadLimits {
        delegations: 1,
        ..limits()
    });
    assert!(
        !one.answer_project_delegation(1, Err("none open".into())),
        "no delegation open yet"
    );
    one.begin_message(None);

    // Refused start refunds the delegation slot.
    let refused_run = {
        let one = Arc::clone(&one);
        thread::spawn(move || {
            one.call("delegate_in", &delegation_args_json("Nope", 30))
                .unwrap()
        })
    };
    let req = loop {
        if let Some(req) = one.take_project_delegation() {
            break req;
        }
        thread::yield_now();
    };
    assert!(one.take_project_delegation().is_none());
    assert!(
        one.call("delegate_in", &delegation_args_json("Other", 30))
            .unwrap_err()
            .contains("delegation limit reached")
    );
    assert!(!one.answer_project_delegation(req.id + 1, Err("wrong".into())));
    assert!(one.answer_project_delegation(req.id, Err("no project Nope".into())));
    let refused = refused_run.join().unwrap();
    assert_eq!(refused["delegated"], false);
    assert_eq!(refused["error"], "no project Nope");

    // The refunded slot allows a retry right away.
    let retried = {
        let one = Arc::clone(&one);
        thread::spawn(move || {
            one.call("delegate_in", &delegation_args_json("PMS", 30))
                .unwrap()
        })
    };
    let retry_req = loop {
        if let Some(req) = one.take_project_delegation() {
            break req;
        }
        thread::yield_now();
    };
    assert!(retry_req.id > req.id, "each delegation gets a fresh id");
    assert!(one.answer_project_delegation(retry_req.id, Ok(fake_outcome(TaskState::Committed, 5))));
    let retry_done = retried.join().unwrap();
    assert_eq!(retry_done["delegated"], true);
    assert_eq!(retry_done["delegations_left"], 0);

    // Successful run records tokens and blocks a second concurrent call.
    let (_d2, tools_two, _r2) = tools(LeadLimits {
        delegations: 2,
        ..limits()
    });
    tools_two.begin_message(None);
    let running = {
        let tools_two = Arc::clone(&tools_two);
        thread::spawn(move || {
            tools_two
                .call("delegate_in", &delegation_args_json("PMS", 30))
                .unwrap()
        })
    };
    let req = loop {
        if let Some(req) = tools_two.take_project_delegation() {
            break req;
        }
        thread::yield_now();
    };
    assert!(
        tools_two
            .call("delegate_in", &delegation_args_json("Other", 30))
            .unwrap_err()
            .contains("already running")
    );
    assert!(
        tools_two.answer_project_delegation(req.id, Ok(fake_outcome(TaskState::Committed, 123)))
    );
    let done = running.join().unwrap();
    assert_eq!(done["delegated"], true);
    assert_eq!(done["timed_out"], false);
    assert_eq!(done["state"], "committed");
    assert_eq!(done["commit"], "deadbeef");
    assert_eq!(done["delegations_left"], 1);
    assert_eq!(tools_two.lock().message_tokens, 123);

    // Timeout and stop paths keep delegated: true without hanging.
    let (_d3, timed, _r3) = tools(limits());
    let mut inner = timed.lock();
    let out = timed.finish_project_delegation(&mut inner, "Slow", 10, None);
    drop(inner);
    assert_eq!(out["delegated"], true);
    assert_eq!(out["timed_out"], true);
    assert!(
        out["error"]
            .as_str()
            .unwrap_or_default()
            .contains("still running in Slow")
    );

    let (_d4, stopped, _r4) = tools(LeadLimits {
        delegations: usize::MAX,
        ..limits()
    });
    stopped.begin_message(None);
    let waiter = {
        let stopped = Arc::clone(&stopped);
        thread::spawn(move || {
            stopped
                .call("delegate_in", &delegation_args_json("PMS", 30))
                .unwrap()
        })
    };
    loop {
        if stopped.take_project_delegation().is_some() {
            break;
        }
        thread::yield_now();
    }
    stopped.stop();
    let stop_out = waiter.join().unwrap();
    assert_eq!(stop_out["delegated"], true);
    assert_eq!(stop_out["timed_out"], false);
    assert_eq!(stop_out["error"], "stopping");
}

#[test]
fn run_capture_observes_events_and_builds_task_outcomes() {
    let git = crate::worktree::Git::new();
    let rec = |entry| crate::store::LogRecord {
        ts: 0,
        task: Some(1),
        attempt: Some(1),
        lane: Some("w1".into()),
        entry,
    };
    let mut cap = RunCapture::default();
    cap.observe(&rec(crate::store::LogEntry::State(
        crate::store::StateEvent::Commit {
            hash: "abc123".into(),
            title: "t".into(),
        },
    )));
    cap.observe(&rec(crate::store::LogEntry::State(
        crate::store::StateEvent::Check {
            command: "cargo test".into(),
            passed: true,
            exit_code: Some(0),
            tail: "ok".into(),
        },
    )));
    cap.observe(&rec(crate::store::LogEntry::State(
        crate::store::StateEvent::Verdict {
            verdict: crate::plan::VerdictKind::Approve,
            summary: "good".into(),
            issues: vec![crate::plan::Issue {
                file: "a.rs".into(),
                note: "nit".into(),
            }],
        },
    )));
    cap.observe(&rec(crate::store::LogEntry::State(
        crate::store::StateEvent::JobUsage {
            lane: "w1".into(),
            role: crate::runner::Role::Worker,
            usage: crate::runner::Usage {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_write: 0,
                cost_micros: None,
            },
            cost_micros: None,
            elapsed_ms: None,
        },
    )));
    let err_out = cap.into_outcome(&git, Err("run exploded"));
    assert_eq!(err_out.state, TaskState::Failed);
    assert_eq!(err_out.message.as_deref(), Some("run exploded"));
    assert_eq!(err_out.tokens, 15);
    assert_eq!(err_out.check.unwrap().command, "cargo test");
    assert_eq!(err_out.review.unwrap().verdict, "approve");

    let state: crate::store::State = serde_json::from_value(json!({
        "v": 1,
        "run_id": "r1",
        "goal": "g",
        "updated_at": 0,
        "repo": "/tmp",
        "worktree": "/tmp",
        "branch": "main",
        "phase": "done",
        "task_index": 1,
        "task_base": null,
        "attempt": 1,
        "attempts_used": 1,
        "lane": "w1",
        "unknown_streak": 0,
        "skipped": [],
        "last_end": null,
        "approved": true,
        "issues": [],
        "last_output_tail": "finished ok",
        "job_seq": 1,
        "lanes": {}
    }))
    .unwrap();
    let finished = crate::run::Finished {
        exit: crate::run::Exit::Done,
        run_id: "r1".into(),
        state: state.clone(),
    };
    let mut committed = RunCapture::default();
    committed.observe(&rec(crate::store::LogEntry::State(
        crate::store::StateEvent::Commit {
            hash: "cafebabe".into(),
            title: "t".into(),
        },
    )));
    assert_eq!(
        committed.into_outcome(&git, Ok(&finished)).state,
        TaskState::Committed
    );
    assert_eq!(
        RunCapture::default()
            .into_outcome(&git, Ok(&finished))
            .state,
        TaskState::Failed,
        "done without commit is reported failed"
    );
    let mut paused_state = state;
    paused_state.paused = Some(crate::store::Paused {
        reason: crate::store::PauseReason::AttemptsExhausted,
        resume_phase: crate::store::Phase::Executing,
        message: "no more".into(),
        until: None,
    });
    let paused = crate::run::Finished {
        exit: crate::run::Exit::Paused,
        run_id: "r2".into(),
        state: paused_state,
    };
    let p_out = RunCapture::default().into_outcome(&git, Ok(&paused));
    assert_eq!(p_out.state, TaskState::Paused);
    assert_eq!(p_out.paused.unwrap().reason, "attempts_exhausted");
}

/// A temporary repository whose one commit adds `a.txt` and `b.txt`.
fn diff_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = crate::worktree::Git::isolated();
    git.must(repo, &["init", "-q", "-b", "main"]);
    git.must(repo, &["config", "user.name", "Test"]);
    git.must(repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(repo.join("b.txt"), "beta\n").unwrap();
    git.must(repo, &["add", "-A"]);
    git.must(repo, &["commit", "-q", "-m", "Add files"]);
    let hash = git.run(repo, &["rev-parse", "HEAD"]).unwrap();
    (dir, hash.trim().to_string())
}

fn committed_outcome(commit: &str) -> TaskOutcome {
    TaskOutcome {
        state: TaskState::Committed,
        run_task: "lead-1".into(),
        run: "r1".into(),
        branch: "main".into(),
        commit: Some(commit.into()),
        summary: "Done.".into(),
        diffstat: "2 files changed".into(),
        check: None,
        review: None,
        paused: None,
        message: None,
        tokens: 0,
    }
}

#[test]
fn diff_requires_a_runtime_a_known_task_and_a_commit() {
    let (_dir, tools, _rx) = tools(limits());
    let no_runtime = tools.call("diff", &json!({ "task_id": "t1" })).unwrap_err();
    assert!(no_runtime.contains("no live host runtime"), "{no_runtime}");

    let (repo, _) = diff_repo();
    attach_runtime(repo.path(), &tools, opinion_config(), Vec::new(), 0);
    let unknown = tools.call("diff", &json!({ "task_id": "t1" })).unwrap_err();
    assert!(unknown.contains("there is no task t1"), "{unknown}");

    tools.begin_message(None);
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let queued = tools.call("diff", &json!({ "task_id": id })).unwrap_err();
    assert!(
        queued.contains("has no commit yet") && queued.contains("queued"),
        "{queued}"
    );

    tools.finish(&id, fake_outcome(TaskState::Paused, 0));
    let paused = tools.call("diff", &json!({ "task_id": id })).unwrap_err();
    assert!(
        paused.contains("has no commit yet") && paused.contains("paused"),
        "{paused}"
    );
}

#[test]
fn diff_reads_a_committed_task_without_changing_its_state() {
    let (_dir, tools, rx) = tools(limits());
    let (repo, hash) = diff_repo();
    attach_runtime(repo.path(), &tools, opinion_config(), Vec::new(), 0);
    tools.begin_message(None);
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = rx.recv().unwrap();
    tools.finish(&id, committed_outcome(&hash));
    let before = tools.tasks();

    let full = tools.call("diff", &json!({ "task_id": id })).unwrap();
    assert!(
        full["diffstat"].as_str().unwrap().contains("a.txt"),
        "{full}"
    );
    assert!(
        full["diffstat"].as_str().unwrap().contains("b.txt"),
        "{full}"
    );
    assert!(full["diff"].as_str().unwrap().contains("+alpha"), "{full}");
    assert!(full["diff"].as_str().unwrap().contains("+beta"), "{full}");
    assert_eq!(full["commit"], hash, "{full}");
    assert!(full.get("path").is_none(), "{full}");
    assert!(full.get("hint").is_none(), "{full}");

    let one = tools
        .call("diff", &json!({ "task_id": id, "path": "a.txt" }))
        .unwrap();
    assert_eq!(one["path"], "a.txt", "{one}");
    assert!(one["diff"].as_str().unwrap().contains("+alpha"), "{one}");
    assert!(!one["diff"].as_str().unwrap().contains("+beta"), "{one}");
    assert_eq!(tools.tasks(), before, "diff leaves task state alone");
}

#[test]
fn lead_tools_refuse_unknown_fields_on_every_tool() {
    let (_dir, tools, _rx) = tools(limits());
    let cases = [
        (
            "delegate",
            json!({
                "title": "T",
                "instructions": "x",
                "acceptance": ["y"],
                "extra": 1,
            }),
        ),
        ("wait", json!({ "task_ids": ["t1"], "extra": 1 })),
        ("ask_owner", json!({ "question": "Q", "extra": 1 })),
        (
            "ask_project",
            json!({ "project": "PMS", "message": "m", "extra": 1 }),
        ),
        (
            "delegate_in",
            json!({
                "project": "PMS",
                "title": "T",
                "instructions": "x",
                "acceptance": ["y"],
                "extra": 1,
            }),
        ),
        ("list_projects", json!({ "extra": 1 })),
        ("status", json!({ "extra": 1 })),
        ("diff", json!({ "task_id": "t1", "extra": 1 })),
        ("second_opinion", json!({ "question": "q", "extra": 1 })),
        ("search_history", json!({ "query": "q", "extra": 1 })),
        (
            "read_history",
            json!({ "kind": "session", "id": "s1", "extra": 1 }),
        ),
    ];
    for (tool, args) in cases {
        let error = tools.call(tool, &args).unwrap_err();
        assert!(
            error.starts_with(&format!("{tool}: unknown field(s): extra")),
            "{tool}: {error}"
        );
    }
}

#[test]
fn lead_tools_refuse_non_integer_seconds() {
    let (_dir, tools, _rx) = tools(limits());
    let bases = [
        ("wait", json!({ "task_ids": ["t1"] })),
        ("ask_owner", json!({ "question": "Q" })),
        ("ask_project", json!({ "project": "PMS", "message": "m" })),
        (
            "delegate_in",
            json!({
                "project": "PMS",
                "title": "T",
                "instructions": "x",
                "acceptance": ["y"],
            }),
        ),
    ];
    for (tool, mut base) in bases {
        for bad in [json!("30"), json!(-1), json!(1.5), json!(true)] {
            base["seconds"] = bad.clone();
            let error = tools.call(tool, &base).unwrap_err();
            assert_eq!(
                error,
                format!("{tool}: seconds must be a non-negative integer"),
                "{tool} {bad}"
            );
        }
    }
}

#[test]
fn wait_reports_the_seconds_it_clamped() {
    let (_dir, tools, rx) = tools(limits());
    tools.begin_message(None);
    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = rx.recv().unwrap();
    tools.finish(&id, fake_outcome(TaskState::Committed, 0));

    let zero = tools
        .call("wait", &json!({ "task_ids": [id], "seconds": 0 }))
        .unwrap();
    assert_eq!(
        zero["clamped"],
        json!([{ "field": "seconds", "requested": 0, "applied": 1, "unit": "seconds" }]),
        "{zero}"
    );

    let high = tools
        .call("wait", &json!({ "task_ids": [id], "seconds": 999 }))
        .unwrap();
    assert_eq!(
        high["clamped"],
        json!([{ "field": "seconds", "requested": 999, "applied": 120, "unit": "seconds" }]),
        "{high}"
    );

    let normal = tools
        .call("wait", &json!({ "task_ids": [id], "seconds": 30 }))
        .unwrap();
    assert!(normal.get("clamped").is_none(), "{normal}");
}

fn ask_owner_once(tools: &Arc<LeadTools>, seconds: u64) -> Value {
    let caller = {
        let tools = Arc::clone(tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_owner",
                    &json!({ "question": "Go on?", "seconds": seconds }),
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
    caller.join().unwrap()
}

fn assert_seconds_clamped(requested: u64, applied: u64, out: &Value) {
    assert_eq!(
        out["clamped"],
        json!([{ "field": "seconds", "requested": requested, "applied": applied, "unit": "seconds" }]),
        "{out}"
    );
}

#[test]
fn ask_owner_reports_the_seconds_it_clamped() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);

    assert_seconds_clamped(5, 10, &ask_owner_once(&tools, 5));
    assert_seconds_clamped(900, 60, &ask_owner_once(&tools, 900));

    let normal = ask_owner_once(&tools, 30);
    assert!(normal.get("clamped").is_none(), "{normal}");
}

fn ask_project_once(tools: &Arc<LeadTools>, seconds: u64) -> Value {
    let caller = {
        let tools = Arc::clone(tools);
        thread::spawn(move || {
            tools
                .call(
                    "ask_project",
                    &json!({ "project": "PMS", "message": "hi", "seconds": seconds }),
                )
                .unwrap()
        })
    };
    let ask = loop {
        if let Some(ask) = tools.take_project_ask() {
            break ask;
        }
        thread::yield_now();
    };
    assert!(tools.answer_project(ask.id, Ok("done".into())));
    caller.join().unwrap()
}

#[test]
fn ask_project_reports_the_seconds_it_clamped() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);

    assert_seconds_clamped(900, 60, &ask_project_once(&tools, 900));

    let normal = ask_project_once(&tools, 30);
    assert!(normal.get("clamped").is_none(), "{normal}");
}

fn delegate_in_once(tools: &Arc<LeadTools>, seconds: u64) -> Value {
    let caller = {
        let tools = Arc::clone(tools);
        thread::spawn(move || {
            tools
                .call("delegate_in", &delegation_args_json("PMS", seconds))
                .unwrap()
        })
    };
    let req = loop {
        if let Some(req) = tools.take_project_delegation() {
            break req;
        }
        thread::yield_now();
    };
    assert!(tools.answer_project_delegation(req.id, Ok(fake_outcome(TaskState::Committed, 0))));
    caller.join().unwrap()
}

#[test]
fn delegate_in_reports_the_seconds_it_clamped() {
    let (_dir, tools, _rx) = tools(LeadLimits {
        delegations: usize::MAX,
        ..limits()
    });
    tools.begin_message(None);

    let high = delegate_in_once(&tools, 900);
    assert_eq!(
        high["clamped"],
        json!([{ "field": "seconds", "requested": 900, "applied": 60, "unit": "seconds" }]),
        "{high}"
    );

    let normal = delegate_in_once(&tools, 30);
    assert!(normal.get("clamped").is_none(), "{normal}");
}

fn write_history_fixture(repo: &Path) {
    let session = crate::session::sessions_root(repo).join("hist1");
    std::fs::create_dir_all(&session).unwrap();
    let lines = [
        json!({ "ts": 1, "kind": "owner", "text": "the needle is in the session" }),
        json!({ "ts": 2, "kind": "owner", "text": "found the needle again" }),
        json!({ "ts": 3, "kind": "system", "text": "another record" }),
    ];
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(session.join("transcript.jsonl"), body).unwrap();
    std::fs::write(session.join("title.txt"), "Needle session\n").unwrap();

    let untitled = crate::session::sessions_root(repo).join("hist2");
    std::fs::create_dir_all(&untitled).unwrap();
    let line = json!({ "ts": 4, "kind": "system", "text": "untitled record" });
    std::fs::write(untitled.join("transcript.jsonl"), format!("{line}\n")).unwrap();

    let run = crate::store::runs_root(repo).join("run1");
    std::fs::create_dir_all(&run).unwrap();
    let log_lines = [
        json!({ "ts": 5, "kind": "state", "data": {
            "type": "run", "run_id": "run1", "goal": "Needle run", "branch": "main"
        } }),
        json!({ "ts": 6, "kind": "state", "data": {
            "type": "failed", "message": "needle in run"
        } }),
    ];
    let body: String = log_lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(run.join("log.jsonl"), body).unwrap();
}

#[test]
fn history_tools_require_a_live_runtime() {
    let (_dir, tools, _rx) = tools(limits());
    for (tool, args) in [
        ("search_history", json!({ "query": "needle" })),
        ("read_history", json!({ "kind": "session", "id": "s1" })),
    ] {
        let error = tools.call(tool, &args).unwrap_err();
        assert_eq!(error, format!("{tool}: no live host runtime is attached"));
    }
}

#[test]
fn search_history_finds_hits_across_sessions_and_runs() {
    let (dir, tools, _rx) = tools(limits());
    write_history_fixture(dir.path());
    attach_runtime(dir.path(), &tools, opinion_config(), Vec::new(), 0);

    let out = tools
        .call("search_history", &json!({ "query": "needle" }))
        .unwrap();
    assert_eq!(out["query"], "needle", "{out}");
    assert_eq!(out["scope"], "all", "{out}");
    assert_eq!(out["case_sensitive"], false, "{out}");
    assert_eq!(out["total_matches"], 4, "{out}");
    assert_eq!(out["truncated"], false, "{out}");
    assert_eq!(out["hits"].as_array().unwrap().len(), 4, "{out}");
    assert_eq!(
        out["hint"], "use read_history(kind, id, start, end) to inspect records around a hit",
        "{out}"
    );
    assert!(out.get("clamped").is_none(), "{out}");
    let session_hit = out["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["kind"] == "session" && hit["id"] == "hist1" && hit["seq"] == 1)
        .unwrap();
    assert_eq!(
        session_hit["oneline"], "session hist1#1 [owner] the needle is in the session",
        "{session_hit}"
    );
    assert_eq!(session_hit["label"], "owner", "{session_hit}");
    assert_eq!(session_hit["title"], "Needle session", "{session_hit}");
    assert!(
        session_hit["snippet"].as_str().unwrap().contains("needle"),
        "{session_hit}"
    );

    let exact = tools
        .call(
            "search_history",
            &json!({ "query": "Needle", "scope": "runs", "case_sensitive": true }),
        )
        .unwrap();
    assert_eq!(exact["total_matches"], 1, "{exact}");
    assert_eq!(exact["hits"][0]["kind"], "run", "{exact}");
    assert_eq!(exact["hits"][0]["id"], "run1", "{exact}");

    let clamped = tools
        .call(
            "search_history",
            &json!({ "query": "needle", "limit": 500 }),
        )
        .unwrap();
    assert_eq!(
        clamped["clamped"],
        json!([{ "field": "limit", "requested": 500, "applied": 100, "unit": "hits" }]),
        "{clamped}"
    );

    let none = tools
        .call("search_history", &json!({ "query": "missing-term" }))
        .unwrap();
    assert_eq!(none["total_matches"], 0, "{none}");
    assert!(none.get("hint").is_none(), "{none}");
}

#[test]
fn read_history_reads_bounded_ranges_and_reports_clamps() {
    let (dir, tools, _rx) = tools(limits());
    write_history_fixture(dir.path());
    attach_runtime(dir.path(), &tools, opinion_config(), Vec::new(), 0);

    let read = tools
        .call(
            "read_history",
            &json!({ "kind": "session", "id": "hist1", "start": 1, "end": 2 }),
        )
        .unwrap();
    assert_eq!(read["kind"], "session", "{read}");
    assert_eq!(read["id"], "hist1", "{read}");
    assert_eq!(read["title"], "Needle session", "{read}");
    assert_eq!(read["start"], 1, "{read}");
    assert_eq!(read["end"], 2, "{read}");
    assert_eq!(read["total_records"], 3, "{read}");
    assert_eq!(read["records"].as_array().unwrap().len(), 2, "{read}");
    assert_eq!(read["records"][0]["seq"], 1, "{read}");
    assert_eq!(read["records"][0]["label"], "owner", "{read}");
    assert_eq!(
        read["records"][0]["text"], "the needle is in the session",
        "{read}"
    );
    assert_eq!(read["has_more"], true, "{read}");
    assert_eq!(read["truncated"], false, "{read}");
    assert!(read.get("clamped").is_none(), "{read}");

    let run = tools
        .call("read_history", &json!({ "kind": "run", "id": "run1" }))
        .unwrap();
    assert_eq!(run["title"], "Needle run", "{run}");
    assert_eq!(run["total_records"], 2, "{run}");
    assert_eq!(run["records"][0]["label"], "state/run", "{run}");
    assert_eq!(run["records"][1]["text"], "failed: needle in run", "{run}");

    let untitled = tools
        .call("read_history", &json!({ "kind": "session", "id": "hist2" }))
        .unwrap();
    assert!(untitled.get("title").is_none(), "{untitled}");
    assert_eq!(
        untitled["records"][0]["text"], "untitled record",
        "{untitled}"
    );

    let beyond = tools
        .call(
            "read_history",
            &json!({ "kind": "session", "id": "hist2", "start": 50 }),
        )
        .unwrap();
    assert_eq!(beyond["records"], json!([]), "{beyond}");
    assert!(beyond["end"].is_null(), "{beyond}");
    assert_eq!(beyond["has_more"], false, "{beyond}");

    let clamped = tools
        .call(
            "read_history",
            &json!({
                "kind": "session",
                "id": "hist1",
                "start": 0,
                "end": 500,
                "max_bytes": 10,
            }),
        )
        .unwrap();
    assert_eq!(clamped["start"], 1, "{clamped}");
    assert_eq!(clamped["end"], 3, "{clamped}");
    assert_eq!(
        clamped["clamped"],
        json!([
            { "field": "start", "requested": 0, "applied": 1, "unit": "records" },
            { "field": "end", "requested": 500, "applied": 100, "unit": "records" },
            { "field": "max_bytes", "requested": 10, "applied": 256, "unit": "bytes" },
        ]),
        "{clamped}"
    );
}

#[test]
fn ask_owner_and_wait_pause_the_idle_clock_while_blocked() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);

    let caller = spawn_call(
        &tools,
        "ask_owner",
        json!({ "question": "Go?", "seconds": 30 }),
    );
    wait_for_pause(&tools, true);
    assert!(tools.open_question().is_some());
    assert!(tools.answer("yes"));
    let answer = caller.join().unwrap();
    assert_eq!(answer["answered"], true);
    wait_for_pause(&tools, false);

    let caller = spawn_call(
        &tools,
        "ask_owner",
        json!({ "question": "Again?", "seconds": 30 }),
    );
    wait_for_pause(&tools, true);
    assert!(tools.decline());
    let declined = caller.join().unwrap();
    assert_eq!(declined["declined"], true);
    wait_for_pause(&tools, false);

    let id = delegate(&tools, "One").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let caller = spawn_call(
        &tools,
        "wait",
        json!({ "task_ids": [id.clone()], "seconds": 30 }),
    );
    wait_for_pause(&tools, true);
    tools.finish(&id, fake_outcome(TaskState::Committed, 0));
    let finished = caller.join().unwrap();
    assert_eq!(finished["timed_out"], false);
    wait_for_pause(&tools, false);

    let slow = delegate(&tools, "Two").unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let caller = spawn_call(&tools, "wait", json!({ "task_ids": [slow], "seconds": 1 }));
    wait_for_pause(&tools, true);
    let timed_out = caller.join().unwrap();
    assert_eq!(timed_out["timed_out"], true);
    wait_for_pause(&tools, false);
}

#[test]
fn project_tools_pause_the_idle_clock_while_waiting_for_the_screen() {
    let (_dir, tools, _rx) = tools(limits());
    tools.begin_message(None);

    let caller = spawn_call(
        &tools,
        "ask_project",
        json!({ "project": "PMS", "message": "Status?", "seconds": 30 }),
    );
    wait_for_pause(&tools, true);
    let ask = tools
        .take_project_ask()
        .expect("the project ask is open while paused");
    assert!(tools.answer_project(ask.id, Ok("All green.".into())));
    let answer = caller.join().unwrap();
    assert_eq!(answer["answered"], true);
    wait_for_pause(&tools, false);

    let caller = spawn_call(&tools, "delegate_in", delegation_args_json("PMS", 30));
    wait_for_pause(&tools, true);
    let req = tools
        .take_project_delegation()
        .expect("the project delegation is open while paused");
    assert!(tools.answer_project_delegation(req.id, Ok(fake_outcome(TaskState::Committed, 0))));
    let done = caller.join().unwrap();
    assert_eq!(done["delegated"], true);
    wait_for_pause(&tools, false);
}

#[test]
fn second_opinion_pauses_the_idle_clock_while_the_reviewer_runs() {
    let (dir, tools, _rx) = tools(limits());
    let gate = Gate::new();
    attach_runtime_with_gate(
        dir.path(),
        &tools,
        opinion_config(),
        vec![crate::runner::Outcome::Done {
            text: "Looks fine.".into(),
            structured: None,
        }],
        0,
        Some(Arc::clone(&gate)),
    );
    tools.set_active_lead_lane(Some("lead_c".into()));

    let caller = spawn_call(&tools, "second_opinion", json!({ "question": "Ship it?" }));
    wait_for_pause(&tools, true);
    gate.open();
    let out = caller.join().unwrap();
    assert_eq!(out["answer"], "Looks fine.");
    wait_for_pause(&tools, false);
}

#[test]
fn refused_lead_tools_calls_do_not_pause_the_idle_clock() {
    let (dir, tools, _rx) = tools(limits());
    tools.begin_message(None);

    assert!(
        tools
            .call("ask_owner", &json!({ "question": "  " }))
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());

    assert!(
        tools
            .call("wait", &json!({ "task_ids": ["missing"] }))
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());

    assert!(
        tools
            .call("ask_project", &json!({ "project": "PMS" }))
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());

    assert!(
        tools
            .call("delegate_in", &json!({ "project": "PMS" }))
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());

    assert!(
        tools
            .call("second_opinion", &json!({ "question": "ok?" }))
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());

    attach_runtime(dir.path(), &tools, opinion_config(), Vec::new(), 0);
    assert!(
        tools
            .call(
                "second_opinion",
                &json!({ "question": "ok?", "task_id": "t99" })
            )
            .is_err()
    );
    assert!(!tools.idle_pause().is_paused());
}
