use super::*;
use crate::chat::state::CommandAction;
use crate::chat::test_support::fixture;
use onerig_core::config::{HarnessKind, Mode};
use onerig_core::lead::{Listener, PausedInfo, ReviewInfo};
use onerig_core::runner::Usage;
use onerig_core::session::SessionDir;
use serde_json::json;

fn make_tab(steps: Vec<serde_json::Value>) -> (tempfile::TempDir, Tab) {
    let case = fixture(steps);
    let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
    let tab = Tab::new(&case.base, session, false).unwrap();
    (case._tmp, tab)
}

fn outcome(state: TaskState) -> TaskOutcome {
    let mut outcome = TaskOutcome::running("lead-1", "r1", "onerig/r1");
    outcome.state = state;
    outcome
}

fn lanes(tab: &Tab) -> Lanes {
    Lanes::build(&tab.config, &tab.main_halt, &tab.main_repo, &tab.data_home).unwrap()
}

fn save_lead_session(tab: &Tab) {
    onerig_core::lead::turn::LeadSession {
        v: 1,
        lane: "plan".into(),
        account: None,
        session: Some("ses_old".into()),
        tokens: 1,
        steps: Vec::new(),
    }
    .write(tab.session.path())
    .unwrap();
}

#[test]
fn lead_lanes_skip_off_manual_and_non_leading_lanes() {
    let (_tmp, mut tab) = make_tab(vec![]);
    let mut lane = tab.config.lanes["plan"].clone();
    lane.harness = HarnessKind::Claude;
    lane.mode = Mode::Off;
    tab.config.lanes.insert("off".into(), lane.clone());
    lane.mode = Mode::Handover;
    tab.config.lanes.insert("manual".into(), lane);
    let mut good = tab.config.lanes["plan"].clone();
    good.harness = HarnessKind::Claude;
    good.mode = Mode::Direct;
    tab.config.lanes.insert("good".into(), good);
    // `plan` is fake, which cannot lead.
    tab.config.roles.lead = vec!["off".into(), "manual".into(), "plan".into(), "good".into()];

    assert_eq!(tab.lead_lanes(), vec!["good".to_string()]);
}

#[test]
fn ensure_lead_reports_a_link_that_cannot_open() {
    let (_tmp, mut tab) = make_tab(vec![]);
    let live =
        Listener::bind(tab.session.path(), &tab.data_home, "s1", std::process::id()).unwrap();

    assert!(!tab.ensure_lead());
    assert!(tab.lead.is_none());
    assert!(
        tab.chat
            .lines
            .last()
            .unwrap()
            .contains("cannot open the lead link"),
        "{:?}",
        tab.chat.lines
    );

    live.close();
}

#[cfg(unix)]
#[test]
fn a_message_without_a_link_still_runs_the_planner() {
    let (_tmp, mut tab) = make_tab(vec![json!({
        "lane": "plan",
        "session": "ses_1",
        "outcome": { "type": "done", "text": "planned", "structured": null }
    })]);
    let live =
        Listener::bind(tab.session.path(), &tab.data_home, "s1", std::process::id()).unwrap();

    tab.start_lead_turn("hello".into());

    assert!(
        tab.chat
            .lines
            .iter()
            .any(|line| line.contains("lead mode: running the planner for this message")),
        "{:?}",
        tab.chat.lines
    );
    assert!(tab.chat.main_busy.is_some());
    assert!(
        tab.transcript.iter().any(|record| matches!(
            &record.entry,
            TranscriptEntry::Owner { text, .. } if text == "hello"
        )),
        "{:?}",
        tab.transcript
    );

    tab.main_thread.take().unwrap().join().unwrap();
    tab.drain_bg();
    live.close();
}

#[test]
fn task_lines_name_every_state() {
    let mut committed = outcome(TaskState::Committed);
    committed.commit = Some("abc123".into());
    committed.review = Some(ReviewInfo {
        verdict: "approve".into(),
        summary: "ok".into(),
        issues: Vec::new(),
    });
    assert_eq!(
        task_line("t1", &committed),
        "lead → task T1 committed abc123 · review approve"
    );
    assert_eq!(
        task_line("t1", &outcome(TaskState::Committed)),
        "lead → task T1 committed ? · review none"
    );

    let mut paused = outcome(TaskState::Paused);
    paused.paused = Some(PausedInfo {
        reason: "quota".into(),
        message: "out".into(),
    });
    assert_eq!(task_line("t1", &paused), "lead → task T1 paused (quota)");
    assert_eq!(
        task_line("t1", &outcome(TaskState::Paused)),
        "lead → task T1 paused (unknown)"
    );

    let mut failed = outcome(TaskState::Failed);
    failed.message = Some("boom".into());
    assert_eq!(task_line("t1", &failed), "lead → task T1 failed: boom");
    assert_eq!(
        task_line("t1", &outcome(TaskState::Failed)),
        "lead → task T1 failed: failed"
    );

    assert_eq!(
        task_line("t1", &outcome(TaskState::Stopped)),
        "lead → task T1 stopped"
    );
    assert_eq!(
        task_line("t1", &outcome(TaskState::Queued)),
        "lead → task T1 queued"
    );
    assert_eq!(
        task_line("t1", &outcome(TaskState::Running)),
        "lead → task T1 running"
    );
}

#[test]
fn host_events_show_records_tasks_tools_and_questions() {
    let (_tmp, mut tab) = make_tab(vec![]);

    tab.on_host_event(HostEvent::Record(LogRecord {
        ts: 1,
        task: None,
        attempt: None,
        lane: None,
        entry: LogEntry::State(StateEvent::Done {
            branch: "onerig/r1".into(),
        }),
    }));
    assert!(
        tab.chat
            .lines
            .last()
            .unwrap()
            .contains("done: branch onerig/r1"),
        "{:?}",
        tab.chat.lines
    );

    tab.on_host_event(HostEvent::TaskStarted {
        task: "t1".into(),
        run: "r1".into(),
    });
    assert_eq!(
        tab.transcript.last().unwrap().entry,
        TranscriptEntry::Run {
            run: "r1".into(),
            from_owner: false,
            lead: true,
        }
    );

    let mut done = outcome(TaskState::Failed);
    done.message = Some("boom".into());
    let line = task_line("t1", &done);
    tab.on_host_event(HostEvent::TaskDone {
        task: "t1".into(),
        outcome: Box::new(done),
    });
    assert_eq!(
        tab.transcript.last().unwrap().entry,
        TranscriptEntry::System { text: line.clone() }
    );
    assert!(
        tab.chat
            .lines
            .iter()
            .any(|chat_line| chat_line.ends_with(&line))
    );

    tab.on_host_event(HostEvent::ToolLine("lead → delegate".into()));
    assert_eq!(tab.chat.lines.last().unwrap(), "onerig  lead → delegate");

    tab.on_host_event(HostEvent::Question {
        text: "which?".into(),
        choices: vec!["a".into()],
    });
    assert_eq!(
        tab.chat.pending_question,
        Some(("which?".into(), vec!["a".into()]))
    );
    assert!(
        tab.chat
            .lines
            .last()
            .unwrap()
            .contains("the lead waits for an answer")
    );
}

#[test]
fn a_done_lead_turn_saves_the_session_and_records_the_answer() {
    let (_tmp, mut tab) = make_tab(vec![]);
    let runner = lanes(&tab);
    let usage = Usage {
        input: 1,
        output: 2,
        cache_read: 4,
        cache_write: 8,
        ..Default::default()
    };
    tab.on_lead_turn_done(
        runner,
        Ok(LeadAnswer {
            lane: "plan".into(),
            text: "the answer".into(),
            session: Some("ses_1".into()),
            usage,
            steps: Vec::new(),
        }),
    );

    let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
    assert_eq!(saved.v, 1);
    assert_eq!(saved.lane, "plan");
    assert_eq!(saved.session.as_deref(), Some("ses_1"));
    assert_eq!(saved.tokens, 15);
    assert_eq!(
        tab.transcript.last().unwrap().entry,
        TranscriptEntry::Planner {
            text: "the answer".into(),
            plan: None,
            btw: false,
        }
    );

    let totals = tab.session.read_usage().unwrap();
    assert_eq!(totals.input, 1);
    assert_eq!(totals.output, 2);
    assert_eq!(totals.cache_read, 4);
    assert_eq!(totals.cache_write, 8);
    assert_eq!(tab.chat.session_usage.input, 1);
    assert_eq!(tab.chat.session_usage.cache_write, 8);
}

#[test]
fn an_all_zero_lead_turn_adds_no_session_usage() {
    let (_tmp, mut tab) = make_tab(vec![]);

    tab.on_lead_turn_done(
        lanes(&tab),
        Ok(LeadAnswer {
            lane: "plan".into(),
            text: "no tokens".into(),
            session: None,
            usage: Usage::default(),
            steps: Vec::new(),
        }),
    );

    assert!(tab.chat.session_usage.is_empty());
    assert!(tab.session.read_usage().unwrap().is_empty());
    assert!(!tab.session.path().join("usage.json").exists());
}

#[test]
fn a_stopped_or_failed_lead_turn_clears_the_session_and_says_so() {
    for (error, line) in [
        ("stopped", "lead turn stopped"),
        ("boom", "lead turn failed: boom"),
    ] {
        let (_tmp, mut tab) = make_tab(vec![]);
        save_lead_session(&tab);

        tab.on_lead_turn_done(lanes(&tab), Err(error.into()));

        let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
        assert_eq!(saved.session, None);
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::System { text: line.into() }
        );
    }
}

#[test]
fn the_conversation_tail_keeps_the_newest_twelve_messages() {
    let (_tmp, mut tab) = make_tab(vec![]);
    for index in 1..=15 {
        let text = format!("msg-{index:02}");
        if index % 2 == 0 {
            tab.append_record(TranscriptEntry::Planner {
                text,
                plan: None,
                btw: false,
            });
        } else {
            tab.append_record(TranscriptEntry::Owner {
                text,
                btw: false,
                remote: false,
            });
        }
    }

    let tail = tab.conversation_tail();
    let lines: Vec<&str> = tail.lines().collect();
    assert_eq!(lines.len(), 12, "{tail}");
    assert!(lines[0].ends_with("msg-04"), "{tail}");
    assert!(lines[11].ends_with("msg-15"), "{tail}");
    assert!(!tail.contains("msg-03"), "{tail}");
}

#[test]
fn the_conversation_tail_keeps_the_last_eight_thousand_characters() {
    let (_tmp, mut exact) = make_tab(vec![]);
    exact.append_record(TranscriptEntry::Owner {
        text: "x".repeat(7993),
        btw: false,
        remote: false,
    });
    let kept = exact.conversation_tail();
    assert_eq!(kept.chars().count(), 8000);
    assert_eq!(kept, format!("owner: {}", "x".repeat(7993)));

    let (_tmp, mut longer) = make_tab(vec![]);
    longer.append_record(TranscriptEntry::Owner {
        text: "x".repeat(8093),
        btw: false,
        remote: false,
    });
    let tail = longer.conversation_tail();
    assert_eq!(tail.chars().count(), 8000);
    assert_eq!(tail, "x".repeat(8000));
}

#[test]
fn prior_conversation_strips_the_current_owner_message() {
    let (_tmp, mut tab) = make_tab(vec![]);
    assert_eq!(tab.prior_conversation("first"), None);

    tab.append_record(TranscriptEntry::Owner {
        text: "first".into(),
        btw: false,
        remote: false,
    });
    tab.append_record(TranscriptEntry::Planner {
        text: "answer".into(),
        plan: None,
        btw: false,
    });
    tab.append_record(TranscriptEntry::Owner {
        text: "second".into(),
        btw: false,
        remote: false,
    });

    let prior = tab.prior_conversation("second").unwrap();
    assert!(prior.contains("owner: first"), "{prior}");
    assert!(prior.contains("planner: answer"), "{prior}");
    assert!(!prior.contains("second"), "{prior}");

    let different = tab.prior_conversation("other").unwrap();
    assert!(different.contains("owner: second"), "{different}");

    tab.append_record(TranscriptEntry::Planner {
        text: "repeat".into(),
        plan: None,
        btw: false,
    });
    let from_planner = tab.prior_conversation("repeat").unwrap();
    assert!(from_planner.contains("planner: repeat"), "{from_planner}");
}

#[test]
fn a_lane_switch_lead_turn_sends_conversation_handover_and_memory() {
    let (_tmp, mut tab) = make_tab(vec![json!({
        "lane": "plan",
        "session": "ses_new",
        "outcome": { "type": "done", "text": "lane switched", "structured": null }
    })]);
    let memory_path = onerig_core::memory::path(&tab.main_repo);
    std::fs::create_dir_all(memory_path.parent().unwrap()).unwrap();
    std::fs::write(&memory_path, "# Project memory\n\nMEMORY-MARKER\n").unwrap();
    tab.config.memory.read = true;
    tab.append_record(TranscriptEntry::Owner {
        text: "earlier".into(),
        btw: false,
        remote: false,
    });
    tab.append_record(TranscriptEntry::Planner {
        text: "earlier answer".into(),
        plan: None,
        btw: false,
    });
    onerig_core::lead::turn::LeadSession {
        v: 1,
        lane: "other".into(),
        account: None,
        session: Some("ses_old".into()),
        tokens: 1,
        steps: vec![onerig_core::prompt::Step {
            name: "read".into(),
            detail: "saved.rs".into(),
        }],
    }
    .write(tab.session.path())
    .unwrap();

    tab.start_lead_turn("current".into());
    tab.main_thread.take().unwrap().join().unwrap();
    tab.drain_bg();

    let script = tab.main_repo.parent().unwrap().join("script.json");
    let jobs = std::fs::read_to_string(onerig_core::fake::jobs_file(&script)).unwrap();
    let job: serde_json::Value = serde_json::from_str(jobs.lines().last().unwrap()).unwrap();
    let prompt = job["prompt"].as_str().unwrap();
    assert!(prompt.contains("# Conversation so far"), "{prompt}");
    assert!(prompt.contains("owner: earlier"), "{prompt}");
    assert!(prompt.contains("planner: earlier answer"), "{prompt}");
    assert!(!prompt.contains("owner: current"), "{prompt}");
    assert!(
        prompt.contains("# Hand-over from previous lead"),
        "{prompt}"
    );
    assert!(prompt.contains("(lane changed)"), "{prompt}");
    assert!(prompt.contains("Files read: saved.rs"), "{prompt}");
    assert!(prompt.contains("# Project memory"), "{prompt}");
    assert!(prompt.contains("MEMORY-MARKER"), "{prompt}");
    assert_eq!(job["resume"], serde_json::Value::Null);
    tab.close();
}

#[test]
fn a_done_lead_turn_saves_steps_and_clearing_keeps_them() {
    let (_tmp, mut tab) = make_tab(vec![]);
    let steps = vec![onerig_core::prompt::Step {
        name: "read".into(),
        detail: "src/lib.rs".into(),
    }];

    tab.on_lead_turn_done(
        lanes(&tab),
        Ok(LeadAnswer {
            lane: "plan".into(),
            text: "done".into(),
            session: Some("ses_1".into()),
            usage: Usage::default(),
            steps: steps.clone(),
        }),
    );

    let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
    assert_eq!(saved.steps, steps);
    tab.clear_lead_session();
    let cleared = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
    assert_eq!(cleared.session, None);
    assert_eq!(cleared.steps, steps);
}

#[test]
fn answering_a_lead_question_records_an_ordinary_owner_message() {
    let (_tmp, mut tab) = make_tab(vec![]);
    assert!(tab.ensure_lead());

    tab.answer_question("yes");

    let owner = tab
        .transcript
        .iter()
        .find_map(|record| match &record.entry {
            TranscriptEntry::Owner { text, btw, remote } if text == "yes" => Some((*btw, *remote)),
            _ => None,
        });
    assert_eq!(owner, Some((false, false)));
    tab.close();
}

#[test]
fn words_while_the_lead_runs_are_steered_to_its_next_tool_result() {
    let (_tmp, mut tab) = make_tab(vec![]);
    assert!(tab.ensure_lead());
    tab.chat.main_busy = Some("lead".into());

    tab.handle_action(CommandAction::Steer("also the docs".into()))
        .unwrap();

    assert_eq!(tab.queue, vec!["also the docs".to_string()]);
    let owners = tab
        .transcript
        .iter()
        .filter(|record| {
            matches!(&record.entry, TranscriptEntry::Owner { text, .. } if text == "also the docs")
        })
        .count();
    assert_eq!(owners, 1, "shown and recorded at once");
    assert!(
        tab.chat
            .lines
            .iter()
            .any(|line| line.contains("steering the lead")),
        "{:?}",
        tab.chat.lines
    );
    let tools = tab.lead.as_ref().unwrap().tools();
    assert_eq!(tools.steer_pending(), vec!["also the docs".to_string()]);

    // The lead's next tool result carries the words; then nothing is left
    // for a second turn.
    let listed = tools.call("list_projects", &json!({})).unwrap();
    assert_eq!(listed["owner_steer"], json!(["also the docs"]));
    tab.trim_delivered_steers();
    assert!(tab.queue.is_empty());
    tab.close();
}

#[test]
fn a_queued_message_is_not_steered_to_the_working_lead() {
    let (_tmp, mut tab) = make_tab(vec![]);
    assert!(tab.ensure_lead());
    tab.chat.main_busy = Some("lead".into());

    let action = tab.chat.submit_text("/queue after this", &tab.config);
    tab.handle_action(action).unwrap();
    tab.trim_delivered_steers();

    let tools = tab.lead.as_ref().unwrap().tools();
    assert!(tools.steer_pending().is_empty());
    assert_eq!(tab.chat.later, ["after this"]);
    tab.close();
}

#[test]
fn a_steer_the_lead_never_saw_stays_queued_for_the_next_turn() {
    let (_tmp, mut tab) = make_tab(vec![]);
    assert!(tab.ensure_lead());
    tab.chat.main_busy = Some("lead".into());

    tab.handle_action(CommandAction::Steer("unseen words".into()))
        .unwrap();
    tab.trim_delivered_steers();

    assert_eq!(tab.queue, vec!["unseen words".to_string()]);
    tab.close();
}

#[test]
fn ensure_lead_starts_one_host_and_keeps_it() {
    let (_tmp, mut tab) = make_tab(vec![]);

    assert!(tab.ensure_lead());
    let tools = Arc::clone(&tab.lead.as_ref().unwrap().tools());
    assert!(tab.ensure_lead());
    let again = Arc::clone(&tab.lead.as_ref().unwrap().tools());

    assert!(Arc::ptr_eq(&tools, &again));
    assert!(tab.session.path().join("mcp.json").is_file());
    tab.close();
}

#[test]
fn a_lead_turn_runs_on_the_fake_lane_and_lands_in_the_transcript() {
    let (_tmp, mut tab) = make_tab(vec![json!({
        "lane": "plan",
        "session": "ses_1",
        "outcome": { "type": "done", "text": "lead says hi", "structured": null }
    })]);

    tab.start_lead_turn("hello".into());
    tab.main_thread.take().unwrap().join().unwrap();
    tab.drain_bg();

    assert_eq!(
        tab.transcript.first().unwrap().entry,
        TranscriptEntry::Owner {
            text: "hello".into(),
            btw: false,
            remote: false,
        }
    );
    assert_eq!(
        tab.transcript.last().unwrap().entry,
        TranscriptEntry::Planner {
            text: "lead says hi".into(),
            plan: None,
            btw: false,
        }
    );
    let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
    assert_eq!(saved.session.as_deref(), Some("ses_1"));
    assert!(
        tab.chat
            .lines
            .iter()
            .any(|line| line.contains("lead says hi")),
        "{:?}",
        tab.chat.lines
    );
    tab.close();
}

#[test]
fn a_lead_turn_runs_in_the_project_not_a_finished_runs_worktree() {
    let (tmp, mut tab) = make_tab(vec![json!({
        "lane": "plan",
        "session": "ses_1",
        "outcome": { "type": "done", "text": "lead says hi", "structured": null }
    })]);

    // A finished run whose worktree is still on disk: the planner plans from
    // it, but the lead's harness starts `onerig mcp --session <id>` from its
    // cwd and a worktree has no `.onerig/sessions` under it, so the link came
    // up as "Connection closed" and no tool could be called.
    let worktree = tmp.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut state = crate::raw::state_for_tests(&tab.main_repo);
    state.phase = onerig_core::store::Phase::Done;
    state.worktree = worktree.clone();
    onerig_core::store::RunDir::create(&tab.main_repo, "r1")
        .unwrap()
        .write_state(&state)
        .unwrap();
    tab.transcript.push(onerig_core::session::TranscriptRecord {
        ts: 1,
        entry: TranscriptEntry::Run {
            run: "r1".into(),
            from_owner: false,
            lead: true,
        },
    });

    tab.start_lead_turn("hello".into());
    tab.main_thread.take().unwrap().join().unwrap();
    tab.drain_bg();

    let script = tab.main_repo.parent().unwrap().join("script.json");
    let jobs = std::fs::read_to_string(onerig_core::fake::jobs_file(&script)).unwrap();
    let job: serde_json::Value = serde_json::from_str(jobs.lines().last().unwrap()).unwrap();
    assert_eq!(
        job["cwd"],
        tab.main_repo.to_string_lossy().as_ref(),
        "{jobs}"
    );
    tab.close();
}

#[test]
fn should_tap_tool_line_skips_only_ask_owner_waiting() {
    for line in [
        "lead → delegate  \"Add retry\" · queued",
        "lead → wait      t1, t2",
        "lead → status",
        "lead → second_opinion \"Safe?\" — asking",
        "lead → ask_project PMS \"Status?\" — waiting",
        "lead → delegate_in PMS \"Fix bug\" · running",
        "lead → list_projects",
        "lead → ask_owner refused: no question",
    ] {
        assert!(should_tap_tool_line(line), "expected mirror for: {line}");
    }
    assert!(!should_tap_tool_line(
        "lead → ask_owner \"Which branch?\" — waiting"
    ));
}

#[cfg(unix)]
#[test]
fn lead_mode_idle_pause_keeps_a_silent_job_alive_during_ask_owner() {
    use onerig_core::runner::Runner;

    let (_tmp, mut tab) = make_tab(vec![]);
    let text = "[roles]\nplanner = ['cmd']\nreviewer = ['cmd']\nworker = ['cmd']\n\n\
                [lanes.cmd]\nharness = 'command'\n\
                command = ['/bin/sh', '-c', 'sleep 0.6; echo done']\n";
    let mut config = onerig_core::config::parse(text, true).unwrap();
    config.run.idle_timeout = std::time::Duration::from_millis(250);
    let session_id = tab.session_id();
    let mut lead = LeadMode::start(LeadStart {
        config: &config,
        session_dir: tab.session.path(),
        session_id: &session_id,
        halt: &tab.main_halt,
        repo: &tab.checkout,
        data_home: &tab.data_home,
        projects_path: &onerig_core::projects::path(&tab.config_path),
    })
    .unwrap();
    let tools = lead.tools();
    let mut lanes = Lanes::build(&config, &tab.main_halt, &tab.main_repo, &tab.data_home)
        .unwrap()
        .with_idle_pause(tools.idle_pause());
    let job = onerig_core::runner::Job {
        role: onerig_core::runner::Role::Lead,
        prompt: String::new(),
        cwd: tab.checkout.clone(),
        run_dir: tab.session.path().to_path_buf(),
        raw_log: tab.session.path().join("raw.log"),
        schema: None,
        resume: None,
        persist: false,
        yolo: false,
    };

    let (answer, outcome) = std::thread::scope(|scope| {
        let ask_tools = Arc::clone(&tools);
        let asking = scope.spawn(move || {
            ask_tools
                .call(
                    "ask_owner",
                    &json!({ "question": "Proceed?", "seconds": 30 }),
                )
                .unwrap()
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !tools.idle_pause().is_paused() {
            assert!(
                std::time::Instant::now() < deadline,
                "ask_owner never paused idle timer"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let running = scope.spawn(|| lanes.run("cmd", &job, &mut |_| {}, &mut |_| {}));
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(tools.answer("yes"));
        (asking.join().unwrap(), running.join().unwrap())
    });

    assert_eq!(answer["answered"], true);
    assert_eq!(
        outcome,
        onerig_core::runner::Outcome::Done {
            text: "done".into(),
            structured: None,
        }
    );
    lead.stop();
    tab.close();
}
