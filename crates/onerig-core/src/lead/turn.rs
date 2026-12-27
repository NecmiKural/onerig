//! The lead's turn (design section 4): one job on the first usable lane of
//! `roles.lead`, with the MCP server configuration the harness starts.
//!
//! It is a separate function from `turn::run_turn` on purpose: that one is the
//! planner's, with its schema, its role and its fresh session.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::halt::Halt;
use crate::runner::{HarnessEvent, Job, Outcome, Role, Runner, Usage};

use super::{LeadTools, turn_prompt};

/// `<session dir>/lead.json`: the harness session the next message resumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadSession {
    pub v: u32,
    pub lane: String,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub tokens: u64,
}

impl LeadSession {
    pub fn read(session_dir: &Path) -> Option<LeadSession> {
        let text = std::fs::read_to_string(session_dir.join("lead.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn write(&self, session_dir: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string(self).unwrap_or_default();
        crate::store::write_text_atomically(&session_dir.join("lead.json"), &text)
    }

    /// Whether a job on `lane` may resume this session.
    pub fn usable_on(&self, lane: &str, account: Option<&str>) -> bool {
        self.lane == lane && self.account.as_deref() == account && self.session.is_some()
    }
}

/// What one lead turn produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadAnswer {
    pub lane: String,
    pub text: String,
    pub session: Option<String>,
    pub usage: Usage,
}

/// Everything one lead turn needs from the screen.
pub struct LeadTurn<'a> {
    pub config: &'a Config,
    pub runner: &'a mut dyn Runner,
    pub stop: &'a Halt,
    pub cwd: &'a Path,
    pub session_dir: &'a Path,
    /// The `onerig` binary the MCP server is started from.
    pub exe: &'a Path,
    /// The chat session id, for `onerig mcp --session`.
    pub session_id: &'a str,
    /// The resume state from `lead.json`, when the session has one.
    pub saved: Option<LeadSession>,
    pub owner_message: &'a str,
    pub tools: &'a LeadTools,
    /// The conversation tail, on a session's first lead turn.
    pub conversation: Option<&'a str>,
}

/// Writes the MCP client configuration the harness reads. Claude takes either
/// a path or a JSON string; the path keeps the argv short and the JSON in a
/// file an implementer can read.
pub fn write_mcp_config(session_dir: &Path, exe: &Path, session_id: &str) -> std::io::Result<()> {
    write_server(session_dir, exe, &["mcp", "--session", session_id])
}

/// The same for a lead in its harness's own screen, which gets the tools that
/// need no chat screen.
pub fn write_native_mcp_config(
    session_dir: &Path,
    exe: &Path,
    session_id: &str,
) -> std::io::Result<()> {
    write_server(
        session_dir,
        exe,
        &["mcp", "--session", session_id, "--native"],
    )
}

fn write_server(session_dir: &Path, exe: &Path, args: &[&str]) -> std::io::Result<()> {
    let config = json!({
        "mcpServers": {
            "onerig": {
                "command": exe.to_string_lossy(),
                "args": args,
                "env": {}
            }
        }
    });
    crate::store::write_text_atomically(&session_dir.join("mcp-client.json"), &config.to_string())
}

/// The `mcp-client.json` shape [`write_mcp_config`] writes, as far as the
/// adapters read it. Unknown fields such as `env` are ignored.
#[derive(Deserialize)]
struct ClientConfig {
    #[serde(rename = "mcpServers")]
    mcp_servers: Servers,
}

#[derive(Deserialize)]
struct Servers {
    onerig: Server,
}

#[derive(Deserialize)]
struct Server {
    command: String,
    args: Vec<String>,
}

/// The `onerig` MCP server as [`write_mcp_config`] wrote it: its command and
/// its arguments. `None` when the file is missing, does not parse, or lacks a
/// string command and an array of strings args. The codex and opencode
/// adapters read the server from this file, so the turn stays the one place
/// that names it.
pub fn mcp_server(session_dir: &Path) -> Option<(String, Vec<String>)> {
    let text = std::fs::read_to_string(session_dir.join("mcp-client.json")).ok()?;
    let config: ClientConfig = serde_json::from_str(&text).ok()?;
    Some((
        config.mcp_servers.onerig.command,
        config.mcp_servers.onerig.args,
    ))
}

/// Runs one lead turn: the lanes of `roles.lead` in order, a job each, until
/// one answers. A lane change starts a fresh session.
pub fn run_turn(
    turn: &mut LeadTurn<'_>,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<LeadAnswer, String> {
    write_mcp_config(turn.session_dir, turn.exe, turn.session_id)
        .map_err(|e| format!("cannot write the MCP configuration: {e}"))?;
    let limits = super::LeadLimits::of(turn.config);
    let prompt = turn_prompt(
        turn.owner_message,
        &turn.tools.prompt_tasks(),
        limits,
        turn.tools.lead_tokens(),
        turn.conversation,
    );
    let mut last = "no lane in roles.lead can lead".to_string();
    for lane in &turn.config.roles.lead {
        if turn.stop.is_set() {
            return Err("stopped".to_string());
        }
        let Some(config_lane) = turn.config.lanes.get(lane) else {
            continue;
        };
        let resume = saved_session(turn.saved.as_ref(), lane, config_lane.account.as_deref());
        let job = lead_job(turn, prompt.clone(), resume);
        turn.tools.set_active_lead_lane(Some(lane.clone()));
        let (outcome, usage, session) = run_lane(turn, lane, job, on_event);
        if turn.stop.is_set() {
            return Err("stopped".to_string());
        }
        match outcome {
            Outcome::Done { text, .. } => {
                return Ok(LeadAnswer {
                    lane: lane.clone(),
                    text,
                    session,
                    usage,
                });
            }
            Outcome::Failed { message, .. } => last = message,
        }
    }
    Err(last)
}

/// The session a lane may resume: only the same lane and account, with a
/// session id saved.
fn saved_session(saved: Option<&LeadSession>, lane: &str, account: Option<&str>) -> Option<String> {
    saved
        .filter(|saved| saved.usable_on(lane, account))
        .and_then(|saved| saved.session.clone())
}

fn lead_job(turn: &LeadTurn<'_>, prompt: String, resume: Option<String>) -> Job {
    let seq = raw_seq(turn.session_dir);
    Job {
        role: Role::Lead,
        prompt,
        cwd: turn.cwd.to_path_buf(),
        run_dir: turn.session_dir.to_path_buf(),
        raw_log: turn.session_dir.join(format!("raw-lead-{seq}.log")),
        schema: None,
        resume,
        persist: true,
        yolo: turn.config.lead.yolo,
    }
}

/// Runs one lane's job and returns its outcome with the usage and session the
/// harness reported.
fn run_lane(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    job: Job,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> (Outcome, Usage, Option<String>) {
    let mut usage = Usage::default();
    let mut session = None;
    let mut collect = |event: HarnessEvent| {
        match &event {
            HarnessEvent::Usage(reported) => usage.add(*reported),
            HarnessEvent::Session { id } => session = Some(id.clone()),
            _ => {}
        }
        on_event(event);
    };
    let outcome = turn.runner.run(lane, &job, &mut |_| {}, &mut collect);
    (outcome, usage, session)
}

/// The next `raw-lead-<n>.log` number in the session directory.
fn raw_seq(session_dir: &Path) -> u64 {
    next_log_seq(session_dir, "raw-lead-")
}

/// The next `<prefix><n>.log` sequence number in `session_dir`.
pub(super) fn next_log_seq(session_dir: &Path, prefix: &str) -> u64 {
    let Ok(entries) = std::fs::read_dir(session_dir) else {
        return 1;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(".log"))
                .and_then(|n| n.parse::<u64>().ok())
        })
        .max()
        .unwrap_or(0)
        + 1
}

/// `LeadLimits` from the configuration, in one place for the turn and the
/// screen.
impl super::LeadLimits {
    pub fn of(config: &Config) -> super::LeadLimits {
        super::LeadLimits {
            delegations: config.lead.delegations,
            token_cap: config.lead.token_cap,
            ask_seconds: config.lead.ask_seconds,
            yolo: config.lead.yolo,
        }
    }
}

/// The lead job's idle limit: long enough for an `ask_owner` answer.
pub fn idle_limit(config: &Config) -> std::time::Duration {
    let ask = std::time::Duration::from_secs(config.lead.ask_seconds + 60);
    config.run.idle_timeout.max(ask)
}

/// The lead job's wall-clock limit: one lead turn delegates tasks and waits
/// for them, so it gets `[lead] turn_timeout` instead of the workers'
/// `[run] job_timeout`. (The idle limit still stops a silent lead.) A turn
/// killed at 30 minutes was the "lead turn failed: still running after 30
/// min" the owner saw while the lead was polling `wait` on its own tasks.
pub fn turn_limit(config: &Config) -> std::time::Duration {
    config.lead.turn_timeout
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeRunner, jobs_file};
    use crate::lead::LeadLimits;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn script(dir: &Path, steps: Vec<serde_json::Value>) -> PathBuf {
        let path = dir.join("script.json");
        std::fs::write(&path, json!({ "steps": steps }).to_string()).unwrap();
        path
    }

    fn tools(dir: &Path) -> LeadTools {
        let (tx, _rx) = channel();
        LeadTools::new(
            dir,
            LeadLimits {
                delegations: 2,
                token_cap: None,
                ask_seconds: 60,
                yolo: true,
            },
            0,
            tx,
        )
    }

    /// A configuration whose lead chain is the planner chain's `first` lane.
    fn fake_config(script: &Path, lanes: &[&str]) -> Config {
        let mut text = String::from(
            "[roles]\nplanner = [\"first\"]\nreviewer = [\"first\"]\nworker = [\"first\"]\n\n",
        );
        for lane in lanes {
            text.push_str(&format!(
                "[lanes.{lane}]\nharness = \"fake\"\nscript = '{}'\n\n",
                script.display()
            ));
        }
        crate::config::parse(&text, true).unwrap()
    }

    #[test]
    fn a_done_answer_carries_its_text_and_session() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({
                "lane": "first",
                "session": "ses_1",
                "usage": { "input": 10, "output": 5, "cache_read": 0, "cache_write": 0 },
                "outcome": { "type": "done", "text": "Here is the plan.", "structured": null }
            })],
        );
        let config = fake_config(&script, &["first"]);
        assert_eq!(config.roles.lead, vec!["first".to_string()]);
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: None,
            owner_message: "Plan it",
            tools: &tools,
            conversation: None,
        };
        let mut events = Vec::new();
        let answer = run_turn(&mut lead, &mut |e| events.push(e)).unwrap();
        assert_eq!(answer.text, "Here is the plan.");
        assert_eq!(answer.session.as_deref(), Some("ses_1"));
        assert_eq!(answer.usage.output, 5);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HarnessEvent::Session { .. }))
        );
        let jobs = std::fs::read_to_string(jobs_file(&script)).unwrap();
        assert!(jobs.contains("\"role\":\"lead\""), "{jobs}");
        // The screen keeps the session id the harness reports, so persist is on.
        assert!(jobs.contains("\"persist\":true"), "{jobs}");
        let client = std::fs::read_to_string(dir.path().join("mcp-client.json")).unwrap();
        assert!(client.contains("\"--session\""), "{client}");
    }

    #[test]
    fn the_mcp_server_round_trips_from_the_client_config() {
        let dir = tempfile::tempdir().unwrap();
        write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        assert_eq!(
            mcp_server(dir.path()),
            Some((
                "/opt/onerig".to_string(),
                vec!["mcp".to_string(), "--session".to_string(), "s1".to_string()]
            ))
        );
    }

    #[test]
    fn a_native_client_config_asks_for_the_native_tools() {
        let dir = tempfile::tempdir().unwrap();
        write_native_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let (command, args) = mcp_server(dir.path()).unwrap();

        assert_eq!(command, "/opt/onerig");
        assert_eq!(args, ["mcp", "--session", "s1", "--native"]);
    }

    #[test]
    fn a_missing_client_config_names_no_server() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(mcp_server(dir.path()), None);
    }

    #[test]
    fn a_client_config_with_a_non_string_arg_names_no_server() {
        let dir = tempfile::tempdir().unwrap();
        let config = json!({
            "mcpServers": {
                "onerig": { "command": "onerig", "args": ["mcp", 1], "env": {} }
            }
        });
        std::fs::write(dir.path().join("mcp-client.json"), config.to_string()).unwrap();

        assert_eq!(mcp_server(dir.path()), None);
    }

    #[test]
    fn a_saved_session_resumes_only_on_the_same_lane_and_account() {
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: Some("work".into()),
            session: Some("ses_1".into()),
            tokens: 0,
        };
        assert_eq!(
            saved_session(Some(&saved), "first", Some("work")).as_deref(),
            Some("ses_1")
        );
        assert_eq!(saved_session(Some(&saved), "second", Some("work")), None);
        assert_eq!(saved_session(Some(&saved), "first", Some("home")), None);
        assert_eq!(saved_session(Some(&saved), "first", None), None);
        assert_eq!(saved_session(None, "first", Some("work")), None);

        let cold = LeadSession {
            session: None,
            ..saved
        };
        assert_eq!(saved_session(Some(&cold), "first", Some("work")), None);
    }

    #[test]
    fn a_stop_before_the_first_lane_ends_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({ "lane": "first",
                         "outcome": { "type": "done", "text": "unused", "structured": null } })],
        );
        let config = fake_config(&script, &["first"]);
        let stop = Halt::new();
        stop.stop();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: None,
            owner_message: "Go",
            tools: &tools,
            conversation: None,
        };

        let error = run_turn(&mut lead, &mut |_| {}).unwrap_err();

        assert_eq!(error, "stopped");
    }

    #[test]
    fn a_stop_while_a_lane_runs_ends_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({
                "lane": "first",
                "events": [{ "type": "started", "model": null }],
                "outcome": { "type": "done", "text": "too late", "structured": null }
            })],
        );
        let config = fake_config(&script, &["first"]);
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: None,
            owner_message: "Go",
            tools: &tools,
            conversation: None,
        };
        let stop_in_event = stop.clone();

        let error = run_turn(&mut lead, &mut |event| {
            if matches!(event, HarnessEvent::Started { .. }) {
                stop_in_event.stop();
            }
        })
        .unwrap_err();

        assert_eq!(error, "stopped");
    }

    #[test]
    fn a_lead_chain_entry_without_a_lane_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({ "lane": "first",
                         "outcome": { "type": "done", "text": "unused", "structured": null } })],
        );
        let mut config = fake_config(&script, &["first"]);
        config.roles.lead = vec![String::from("missing")];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: None,
            owner_message: "Go",
            tools: &tools,
            conversation: None,
        };

        let error = run_turn(&mut lead, &mut |_| {}).unwrap_err();

        assert_eq!(error, "no lane in roles.lead can lead");
    }

    #[test]
    fn a_failed_lane_moves_on_and_the_next_one_starts_cold() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![
                json!({ "lane": "first", "session": "ses_1",
                        "outcome": { "type": "failed", "kind": "quota",
                                     "message": "out", "reset_at": null } }),
                json!({ "lane": "second",
                        "outcome": { "type": "done", "text": "Second here.", "structured": null } }),
            ],
        );
        let mut config = fake_config(&script, &["first", "second"]);
        config.roles.lead = vec!["first".into(), "second".into()];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(LeadSession {
                v: 1,
                lane: "first".into(),
                account: None,
                session: Some("ses_old".into()),
                tokens: 0,
            }),
            owner_message: "Go",
            tools: &tools,
            conversation: None,
        };
        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();
        assert_eq!(answer.lane, "second");
        assert_eq!(answer.session, None);
        let jobs = std::fs::read_to_string(jobs_file(&script)).unwrap();
        let lines: Vec<&str> = jobs.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"resume\":\"ses_old\""), "{}", lines[0]);
        assert!(lines[0].contains("\"persist\":true"), "{}", lines[0]);
        assert!(lines[1].contains("\"resume\":null"), "{}", lines[1]);
    }

    #[test]
    fn the_raw_log_number_starts_at_one_without_a_directory() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(raw_seq(&dir.path().join("missing")), 1);
    }

    #[test]
    fn the_raw_log_number_follows_the_highest_saved_log() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(raw_seq(dir.path()), 1);
        std::fs::write(dir.path().join("raw-lead-3.log"), "").unwrap();
        std::fs::write(dir.path().join("raw-lead-9.log"), "").unwrap();
        std::fs::write(dir.path().join("other.log"), "").unwrap();

        assert_eq!(raw_seq(dir.path()), 10);
    }

    #[test]
    fn the_idle_limit_waits_longer_than_the_owner_may_take_to_answer() {
        let config = crate::config::parse(
            "[run]\nidle_timeout = \"60s\"\n[lead]\nask_seconds = 300\n\n\
             [roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"p\"]\n\n\
             [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n",
            false,
        )
        .unwrap();

        assert_eq!(idle_limit(&config), Duration::from_secs(360));
    }

    #[test]
    fn a_lead_turn_gets_its_own_wall_clock_not_the_workers_job_timeout() {
        let config = crate::config::parse(
            "[run]\njob_timeout = \"30m\"\n[lead]\nturn_timeout = \"3h\"\n\n\
             [roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"p\"]\n\n\
             [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n",
            false,
        )
        .unwrap();

        assert_eq!(turn_limit(&config), Duration::from_secs(3 * 3600));
        assert_eq!(config.run.job_timeout, Duration::from_secs(30 * 60));
    }
}
