//! Made-up sessions, so the window can be drawn and tested without onerig:
//! `cargo run -- --snap window.png --scene live`.

use crate::state::{Agent, Diff, DiffLine, Events, Message, State, Tab};

type Scene = (&'static str, fn(&mut State));

pub const ALL: &[Scene] = &[
    ("live", live),
    ("plan", |state| {
        live(state);
        state.tabs[0].target = false;
        state.tabs[1].target = true;
        state.select("b".into());
    }),
    ("diff", |state| {
        live(state);
        state.diff = Some(diff());
    }),
    ("pairing", State::unpaired),
    ("connecting", |state| {
        state.note = "onerig did not answer".into();
    }),
];

fn agent(role: &str, harness: &str, lane: &str, state: &str) -> Agent {
    Agent {
        role: role.into(),
        harness: harness.into(),
        lane: lane.into(),
        state: state.into(),
        ..Agent::default()
    }
}

fn village() -> Vec<Tab> {
    let task = Some("night palette for the village map".to_string());
    vec![
        Tab {
            id: "a".into(),
            project: "onerig".into(),
            title: "web page redesign".into(),
            target: true,
            mode: "lead".into(),
            busy: Some("lead".into()),
            busy_secs: Some(41),
            phase: Some("executing".into()),
            task: task.clone(),
            done: 2,
            total: 5,
            run_usage: Some("in 182400 out 9120 (cache 1204000 read) $0.31".into()),
            session_usage: Some("in 412900 out 31870 (cache 5820000 read) $2.74".into()),
            agents: vec![
                agent("lead", "claude", "opus", "idle"),
                Agent {
                    task,
                    quota: Some("5h 62% left".into()),
                    ..agent("worker", "opencode", "flash", "working")
                },
                Agent {
                    quota: Some("exhausted until 14:20".into()),
                    ..agent("worker", "codex", "codex", "out_of_quota")
                },
                agent("reviewer", "claude", "sonnet", "idle"),
            ],
            ..Tab::default()
        },
        Tab {
            id: "b".into(),
            project: "shop-api".into(),
            title: "retry failed webhooks".into(),
            mode: "pipeline".into(),
            plan: Some("tyio".into()),
            proposal: Some(
                "One task.\n  t1: Retry a webhook three times with a growing delay".into(),
            ),
            agents: vec![
                agent("planner", "claude", "opus", "waiting_for_owner"),
                agent("worker", "opencode", "flash", "idle"),
            ],
            ..Tab::default()
        },
        Tab {
            id: "c".into(),
            project: "copass".into(),
            title: "windows path fix".into(),
            mode: "lead".into(),
            phase: Some("failed".into()),
            done: 1,
            total: 2,
            ..Tab::default()
        },
        Tab {
            id: "d".into(),
            project: "notes".into(),
            title: "new session".into(),
            mode: "pipeline".into(),
            ..Tab::default()
        },
    ]
}

pub fn live(state: &mut State) {
    let lines = [
        "tab 1: run r7 started: 5 tasks",
        "tab 1: lead → task T1 committed 4be19ab · review approve",
        "tab 1: lead → task T2 committed 90c2d1e · review approve",
        "codex is out of quota until 14:20; flash continues",
        "tab 2: plan tyio is waiting. reply /go tyio to approve",
        "tab 3: run r3 failed: the check command exited with 101",
    ];
    let messages = lines.iter().zip(1..).map(|(text, n)| Message {
        n,
        text: (*text).into(),
    });
    state.address = "127.0.0.1:8765".into();
    state.take(Events {
        messages: messages.collect(),
        village: village(),
        ..Events::default()
    });
}

fn diff() -> Diff {
    let lines = [
        ("meta", " village.js | 9 ++++++---", None),
        ("file", "diff --git a/village.js b/village.js", None),
        ("hunk", "@@ -10,7 +10,10 @@ const INK", None),
        ("context", " const INK = \"#3a2f2c\";", Some(10)),
        ("removed", "-const ROAD = \"#f0d08c\";", Some(11)),
        ("added", "+const NIGHT = [0.21, 0.31, 0.47];", Some(11)),
        ("added", "+const TRACE = \"#1f6f6b\";", Some(12)),
    ];
    Diff {
        tab: "a".into(),
        task: Some(2),
        title: "Diff — run r7 · task 2".into(),
        lines: lines
            .into_iter()
            .map(|(kind, text, number)| DiffLine {
                kind: kind.into(),
                text: text.into(),
                number,
            })
            .collect(),
    }
}
