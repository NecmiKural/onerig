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
use crate::prompt::Step;
use crate::runner::{FailureKind, HarnessEvent, Job, Outcome, Role, Runner, Usage};

use super::{LeadTools, turn_prompt, turn_prompt_with_context};

/// The most lead tool steps `lead.json` keeps.
pub const MAX_SAVED_STEPS: usize = 40;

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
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
    pub steps: Vec<Step>,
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
    /// Project memory block from `.onerig/memory.md`, included only on cold
    /// lead starts (first turn, lane switch, or cold retry).
    pub memory: Option<&'a str>,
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

/// The prompt inputs shared by every lane attempt of one turn.
struct TurnInputs {
    prompt_tasks: Vec<String>,
    limits: super::LeadLimits,
    tokens: u64,
}

/// What earlier failed attempts of this turn leave for the next lane.
struct FailureState {
    last: String,
    prior: Option<(String, String)>,
    steps: Vec<Step>,
    output: Option<String>,
}

impl FailureState {
    fn new() -> FailureState {
        FailureState {
            last: "no lane in roles.lead can lead".to_string(),
            prior: None,
            steps: Vec::new(),
            output: None,
        }
    }
}

/// One failed lane run, after its outcome has been taken apart.
struct LaneFailure {
    kind: FailureKind,
    message: String,
    steps: Vec<Step>,
    text: String,
}

/// What one lane job returned: its outcome plus what its stream reported.
struct LaneRun {
    outcome: Outcome,
    usage: Usage,
    session: Option<String>,
    steps: Vec<Step>,
    text: String,
}

/// Runs one lead turn: the lanes of `roles.lead` in order, a job each, until
/// one answers. A lane change starts a fresh session with a hand-over.
pub fn run_turn(
    turn: &mut LeadTurn<'_>,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<LeadAnswer, String> {
    write_mcp_config(turn.session_dir, turn.exe, turn.session_id)
        .map_err(|e| format!("cannot write the MCP configuration: {e}"))?;
    let inputs = TurnInputs {
        prompt_tasks: turn.tools.prompt_tasks(),
        limits: super::LeadLimits::of(turn.config),
        tokens: turn.tools.lead_tokens(),
    };
    let saved_steps = turn
        .saved
        .as_ref()
        .map(|saved| saved.steps.clone())
        .unwrap_or_default();
    let mut state = FailureState::new();
    for lane in &turn.config.roles.lead {
        if turn.stop.is_set() {
            return Err("stopped".to_string());
        }
        let Some(config_lane) = turn.config.lanes.get(lane) else {
            continue;
        };
        let account = config_lane.account.as_deref();
        let answer = match saved_session(turn.saved.as_ref(), lane, account) {
            Some(resume) => run_resumed(
                turn,
                lane,
                resume,
                &saved_steps,
                &inputs,
                &mut state,
                on_event,
            )?,
            None => run_cold(
                turn,
                lane,
                account,
                &saved_steps,
                &inputs,
                &mut state,
                on_event,
            )?,
        };
        if let Some(answer) = answer {
            return Ok(answer);
        }
    }
    Err(state.last)
}

fn run_resumed(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    resume: String,
    saved_steps: &[Step],
    inputs: &TurnInputs,
    state: &mut FailureState,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<Option<LeadAnswer>, String> {
    let prompt = turn_prompt(
        turn.owner_message,
        &inputs.prompt_tasks,
        inputs.limits,
        inputs.tokens,
        None,
    );
    let run = run_on_lane(turn, lane, prompt, Some(resume), on_event)?;
    match classify_run(lane, run, saved_steps.to_vec()) {
        Ok(answer) => Ok(Some(answer)),
        Err(failure) if failure.kind == FailureKind::ContextOverflow => {
            retry_overflow(turn, lane, saved_steps, inputs, state, failure, on_event)
        }
        Err(failure) => {
            record_failure(state, lane, failure);
            Ok(None)
        }
    }
}

fn retry_overflow(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    saved_steps: &[Step],
    inputs: &TurnInputs,
    state: &mut FailureState,
    failure: LaneFailure,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<Option<LeadAnswer>, String> {
    absorb_failure_output(state, failure.message, failure.steps, failure.text);
    let combined = combined_steps(saved_steps, state);
    let handover = build_handover(
        turn,
        lane,
        "context overflow; restarting fresh",
        &combined,
        state.output.as_deref(),
    );
    let prompt = cold_prompt(turn, inputs, Some(&handover));
    let run = run_on_lane(turn, lane, prompt, None, on_event)?;
    Ok(finish_attempt(lane, run, combined, state))
}

fn run_cold(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    account: Option<&str>,
    saved_steps: &[Step],
    inputs: &TurnInputs,
    state: &mut FailureState,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<Option<LeadAnswer>, String> {
    let combined = combined_steps(saved_steps, state);
    let handover = lane_handover(turn, lane, account, &combined, state);
    let prompt = cold_prompt(turn, inputs, handover.as_deref());
    let run = run_on_lane(turn, lane, prompt, None, on_event)?;
    Ok(finish_attempt(lane, run, combined, state))
}

fn finish_attempt(
    lane: &str,
    run: LaneRun,
    prior_steps: Vec<Step>,
    state: &mut FailureState,
) -> Option<LeadAnswer> {
    match classify_run(lane, run, prior_steps) {
        Ok(answer) => Some(answer),
        Err(failure) => {
            record_failure(state, lane, failure);
            None
        }
    }
}

fn combined_steps(saved_steps: &[Step], state: &FailureState) -> Vec<Step> {
    merge_steps(saved_steps.to_vec(), state.steps.clone())
}

fn run_on_lane(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    prompt: String,
    resume: Option<String>,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<LaneRun, String> {
    let job = lead_job(turn, prompt, resume);
    turn.tools.set_active_lead_lane(Some(lane.to_string()));
    let run = run_lane(turn, lane, job, on_event);
    if turn.stop.is_set() {
        return Err("stopped".to_string());
    }
    Ok(run)
}

fn classify_run(
    lane: &str,
    run: LaneRun,
    prior_steps: Vec<Step>,
) -> Result<LeadAnswer, LaneFailure> {
    match run.outcome {
        Outcome::Done { text, .. } => Ok(finish_answer(
            lane,
            text,
            run.session,
            run.usage,
            run.steps,
            prior_steps,
        )),
        Outcome::Failed { kind, message, .. } => Err(LaneFailure {
            kind,
            message,
            steps: run.steps,
            text: run.text,
        }),
    }
}

fn finish_answer(
    lane: &str,
    text: String,
    session: Option<String>,
    usage: Usage,
    steps: Vec<Step>,
    prior_steps: Vec<Step>,
) -> LeadAnswer {
    LeadAnswer {
        lane: lane.to_string(),
        text,
        session,
        usage,
        steps: merge_steps(prior_steps, steps),
    }
}

fn record_failure(state: &mut FailureState, lane: &str, failure: LaneFailure) {
    state.prior = Some((
        lane.to_string(),
        failure_reason(failure.kind, &failure.message).to_string(),
    ));
    absorb_failure_output(state, failure.message, failure.steps, failure.text);
}

fn absorb_failure_output(
    state: &mut FailureState,
    message: String,
    steps: Vec<Step>,
    text: String,
) {
    state.last = message;
    state.steps.extend(steps);
    if !text.trim().is_empty() {
        state.output = Some(text);
    }
}

fn failure_reason(kind: FailureKind, _message: &str) -> &'static str {
    match kind {
        FailureKind::Quota => "quota exhausted",
        FailureKind::Auth => "authentication failed",
        FailureKind::ContextOverflow => "context overflow",
        FailureKind::Timeout => "timed out",
        FailureKind::Unknown => "failed",
    }
}

fn cold_prompt(turn: &LeadTurn<'_>, inputs: &TurnInputs, handover: Option<&str>) -> String {
    turn_prompt_with_context(
        turn.owner_message,
        &inputs.prompt_tasks,
        inputs.limits,
        inputs.tokens,
        turn.conversation,
        handover,
        turn.memory,
    )
}

fn lane_handover(
    turn: &LeadTurn<'_>,
    lane: &str,
    account: Option<&str>,
    steps: &[Step],
    state: &FailureState,
) -> Option<String> {
    let (from_lane, reason) =
        switch_origin(state.prior.as_ref(), turn.saved.as_ref(), lane, account)?;
    Some(build_handover(
        turn,
        &from_lane,
        &reason,
        steps,
        state.output.as_deref(),
    ))
}

fn switch_origin(
    prior_failure: Option<&(String, String)>,
    saved: Option<&LeadSession>,
    lane: &str,
    account: Option<&str>,
) -> Option<(String, String)> {
    if let Some((from, why)) = prior_failure {
        return Some((from.clone(), why.clone()));
    }
    let saved = saved?;
    let reason = if saved.lane != lane {
        "lane changed"
    } else if saved.account.as_deref() != account {
        "account changed"
    } else {
        "previous session ended"
    };
    Some((saved.lane.clone(), reason.to_string()))
}

fn build_handover(
    turn: &LeadTurn<'_>,
    from_lane: &str,
    reason: &str,
    steps: &[Step],
    partial_output: Option<&str>,
) -> String {
    let tasks = turn.tools.tasks();
    super::handover::build(&super::handover::SwitchContext {
        from_lane,
        reason,
        cwd: turn.cwd,
        steps,
        partial_output,
        tasks: &tasks,
    })
}

/// Keeps only the newest [`MAX_SAVED_STEPS`] of `prior` followed by `added`.
pub(super) fn merge_steps(mut prior: Vec<Step>, added: Vec<Step>) -> Vec<Step> {
    prior.extend(added);
    if prior.len() > MAX_SAVED_STEPS {
        let excess = prior.len() - MAX_SAVED_STEPS;
        prior.drain(..excess);
    }
    prior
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

/// Runs one lane's job and captures its outcome, usage, session, steps and text.
fn run_lane(
    turn: &mut LeadTurn<'_>,
    lane: &str,
    job: Job,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> LaneRun {
    let mut usage = Usage::default();
    let mut session = None;
    let mut steps = Vec::new();
    let mut text = String::new();
    let mut collect = |event: HarnessEvent| {
        match &event {
            HarnessEvent::Usage(reported) => usage.add(*reported),
            HarnessEvent::Session { id } => session = Some(id.clone()),
            HarnessEvent::Tool { name, detail } => steps.push(Step {
                name: name.clone(),
                detail: detail.clone(),
            }),
            HarnessEvent::Text { text: chunk } => text.push_str(chunk),
            _ => {}
        }
        on_event(event);
    };
    let outcome = turn.runner.run(lane, &job, &mut |_| {}, &mut collect);
    LaneRun {
        outcome,
        usage,
        session,
        steps,
        text,
    }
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

/// The lead job's idle limit. Active MCP waits pause the idle clock directly,
/// so this stays `[run] idle_timeout` instead of inflating it to
/// `ask_seconds + 60`.
pub fn idle_limit(config: &Config) -> std::time::Duration {
    config.run.idle_timeout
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
    use crate::lead::{LeadLimits, ReviewInfo, TaskOutcome, TaskState};
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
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

    fn tools_with_receiver(dir: &Path) -> (LeadTools, Receiver<crate::lead::TaskSpec>) {
        let (tx, rx) = channel();
        let tools = LeadTools::new(
            dir,
            LeadLimits {
                delegations: 2,
                token_cap: None,
                ask_seconds: 60,
                yolo: true,
            },
            0,
            tx,
        );
        (tools, rx)
    }

    fn recorded_jobs(script: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(jobs_file(script))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn add_committed_task(tools: &LeadTools, title: &str, commit: &str) {
        tools.begin_message(None);
        let queued = tools
            .call(
                "delegate",
                &json!({
                    "title": title,
                    "instructions": "Do the thing.",
                    "acceptance": ["It is done"]
                }),
            )
            .unwrap();
        let id = queued["task_id"].as_str().unwrap().to_string();
        let mut task = TaskOutcome::running("lead-1", "r1", "onerig/r1");
        task.state = TaskState::Committed;
        task.commit = Some(commit.to_string());
        task.branch = "onerig/r1".to_string();
        task.summary = "Finished well.".to_string();
        task.diffstat = "1 file changed".to_string();
        task.review = Some(ReviewInfo {
            verdict: "approve".to_string(),
            summary: "Looks good.".to_string(),
            issues: Vec::new(),
        });
        tools.finish(&id, task);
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
            memory: None,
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
            steps: Vec::new(),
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
            memory: None,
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
            memory: None,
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
            memory: None,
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
                steps: Vec::new(),
            }),
            owner_message: "Go",
            tools: &tools,
            conversation: None,
            memory: None,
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
    fn a_resumed_lane_gets_the_short_prompt_without_cold_context() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({
                "lane": "first",
                "session": "ses_1",
                "outcome": { "type": "done", "text": "hi", "structured": null }
            })],
        );
        let config = fake_config(&script, &["first"]);
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 0,
            steps: vec![Step {
                name: "read".into(),
                detail: "src/a.rs".into(),
            }],
        };
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(saved),
            owner_message: "Now",
            tools: &tools,
            conversation: Some("owner: old chat"),
            memory: Some("# Project memory\nMEM"),
        };

        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

        assert_eq!(answer.lane, "first");
        assert_eq!(answer.steps.len(), 1);
        let jobs = recorded_jobs(&script);
        let prompt = jobs[0]["prompt"].as_str().unwrap();
        assert_eq!(jobs[0]["resume"], "ses_old");
        assert!(!prompt.contains("# Conversation so far"), "{prompt}");
        assert!(
            !prompt.contains("# Hand-over from previous lead"),
            "{prompt}"
        );
        assert!(!prompt.contains("# Project memory"), "{prompt}");
        assert!(prompt.starts_with("# Owner message\nNow"), "{prompt}");
    }

    #[test]
    fn a_mid_turn_failover_hands_over_activity_tasks_output_and_memory() {
        let dir = tempfile::tempdir().unwrap();
        let read_detail = format!("{}/src/lib.rs", dir.path().display());
        let script = script(
            dir.path(),
            vec![
                json!({
                    "lane": "first",
                    "session": "ses_fail",
                    "events": [
                        { "type": "tool", "name": "read", "detail": read_detail },
                        { "type": "tool", "name": "bash", "detail": "cargo test" },
                        { "type": "text", "text": "partial answer" }
                    ],
                    "outcome": { "type": "failed", "kind": "quota", "message": "out", "reset_at": null }
                }),
                json!({
                    "lane": "second",
                    "events": [
                        { "type": "tool", "name": "read", "detail": "src/other.rs" },
                        { "type": "tool", "name": "edit", "detail": "src/other.rs" },
                        { "type": "tool", "name": "bash", "detail": "cargo fmt" },
                        { "type": "tool", "name": "read", "detail": "src/more.rs" }
                    ],
                    "outcome": { "type": "done", "text": "Second done.", "structured": null }
                }),
            ],
        );
        let mut config = fake_config(&script, &["first", "second"]);
        config.roles.lead = vec!["first".into(), "second".into()];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let (tools, _rx) = tools_with_receiver(dir.path());
        add_committed_task(&tools, "Earlier task", "abc123");
        let saved_steps: Vec<Step> = (0..35)
            .map(|index| Step {
                name: "tool".into(),
                detail: format!("saved-{index}"),
            })
            .collect();
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 0,
            steps: saved_steps,
        };
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(saved),
            owner_message: "Continue",
            tools: &tools,
            conversation: Some("owner: earlier message"),
            memory: Some("# Project memory\nMEMORY-MARKER"),
        };

        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

        assert_eq!(answer.lane, "second");
        assert_eq!(answer.steps.len(), MAX_SAVED_STEPS);
        assert_eq!(answer.steps[0].detail, "saved-1");
        assert_eq!(answer.steps.last().unwrap().detail, "src/more.rs");
        let jobs = recorded_jobs(&script);
        assert_eq!(jobs.len(), 2);
        let first = jobs[0]["prompt"].as_str().unwrap();
        assert_eq!(jobs[0]["resume"], "ses_old");
        assert!(!first.contains("# Hand-over from previous lead"), "{first}");
        let second = jobs[1]["prompt"].as_str().unwrap();
        assert_eq!(jobs[1]["resume"], serde_json::Value::Null);
        assert!(
            second.contains("# Conversation so far\nowner: earlier message"),
            "{second}"
        );
        assert!(
            second.contains(
                "# Hand-over from previous lead\nContinuing in a fresh session from lane first \
                 (quota exhausted)."
            ),
            "{second}"
        );
        assert!(second.contains("Files read: src/lib.rs"), "{second}");
        assert!(second.contains("Commands run:\n- cargo test"), "{second}");
        assert!(
            second.contains("## Partial output before failure\npartial answer"),
            "{second}"
        );
        assert!(
            second.contains("- t1 (committed): Earlier task\n  commit: abc123"),
            "{second}"
        );
        assert!(second.contains("# Project memory"), "{second}");
        assert!(second.contains("MEMORY-MARKER"), "{second}");
    }

    #[test]
    fn a_pre_turn_lane_switch_hands_over_saved_steps_conversation_and_memory() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![json!({
                "lane": "second",
                "outcome": { "type": "done", "text": "Second here.", "structured": null }
            })],
        );
        let mut config = fake_config(&script, &["first", "second"]);
        config.roles.lead = vec!["second".into()];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 0,
            steps: vec![Step {
                name: "read".into(),
                detail: format!("{}/saved.rs", dir.path().display()),
            }],
        };
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(saved),
            owner_message: "Go on",
            tools: &tools,
            conversation: Some("owner: earlier"),
            memory: Some("# Project memory\nMEM"),
        };

        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

        assert_eq!(answer.lane, "second");
        assert_eq!(answer.steps.len(), 1);
        let jobs = recorded_jobs(&script);
        let prompt = jobs[0]["prompt"].as_str().unwrap();
        assert_eq!(jobs[0]["resume"], serde_json::Value::Null);
        assert!(
            prompt.contains("# Conversation so far\nowner: earlier"),
            "{prompt}"
        );
        assert!(prompt.contains("Hand-over from previous lead"), "{prompt}");
        assert!(prompt.contains("(lane changed)"), "{prompt}");
        assert!(prompt.contains("Files read: saved.rs"), "{prompt}");
        assert!(prompt.contains("# Project memory\nMEM"), "{prompt}");
    }

    #[test]
    fn account_switch_and_cleared_session_get_handover_reasons() {
        for (saved_account, saved_session, expected) in [
            (Some("home"), Some("ses_old"), "account changed"),
            (Some("work"), None, "previous session ended"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let script = script(
                dir.path(),
                vec![json!({
                    "lane": "first",
                    "outcome": { "type": "done", "text": "ok", "structured": null }
                })],
            );
            let mut config = fake_config(&script, &["first"]);
            config.lanes.get_mut("first").unwrap().account = Some("work".into());
            let stop = Halt::new();
            let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
            let tools = tools(dir.path());
            let saved = LeadSession {
                v: 1,
                lane: "first".into(),
                account: saved_account.map(str::to_string),
                session: saved_session.map(str::to_string),
                tokens: 0,
                steps: Vec::new(),
            };
            let mut lead = LeadTurn {
                config: &config,
                runner: &mut runner,
                stop: &stop,
                cwd: dir.path(),
                session_dir: dir.path(),
                exe: Path::new("/nonexistent/onerig"),
                session_id: "s1",
                saved: Some(saved),
                owner_message: "Go",
                tools: &tools,
                conversation: None,
                memory: None,
            };

            let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

            assert_eq!(answer.lane, "first");
            let jobs = recorded_jobs(&script);
            let prompt = jobs[0]["prompt"].as_str().unwrap();
            assert_eq!(jobs[0]["resume"], serde_json::Value::Null);
            assert!(
                prompt.contains("# Hand-over from previous lead"),
                "{prompt}"
            );
            assert!(
                prompt.contains(&format!("from lane first ({expected})")),
                "{prompt}"
            );
        }
    }

    #[test]
    fn context_overflow_retries_the_same_lane_once_cold() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![
                json!({
                    "lane": "first",
                    "events": [
                        { "type": "tool", "name": "read", "detail": "src/fail.rs" },
                        { "type": "text", "text": "too long partial" }
                    ],
                    "outcome": { "type": "failed", "kind": "context_overflow",
                                 "message": "too big", "reset_at": null }
                }),
                json!({
                    "lane": "first",
                    "outcome": { "type": "done", "text": "recovered", "structured": null }
                }),
            ],
        );
        let mut config = fake_config(&script, &["first", "second"]);
        config.roles.lead = vec!["first".into(), "second".into()];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 0,
            steps: vec![Step {
                name: "read".into(),
                detail: "saved.rs".into(),
            }],
        };
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(saved),
            owner_message: "Go",
            tools: &tools,
            conversation: Some("owner: old"),
            memory: Some("# Project memory\nMEM"),
        };

        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

        assert_eq!(answer.lane, "first");
        assert_eq!(answer.text, "recovered");
        assert_eq!(answer.steps.len(), 2);
        let jobs = recorded_jobs(&script);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0]["lane"], "first");
        assert_eq!(jobs[0]["resume"], "ses_old");
        assert_eq!(jobs[1]["lane"], "first");
        assert_eq!(jobs[1]["resume"], serde_json::Value::Null);
        let retry = jobs[1]["prompt"].as_str().unwrap();
        assert!(
            retry.contains("(context overflow; restarting fresh)"),
            "{retry}"
        );
        assert!(
            retry.contains("Files read: saved.rs, src/fail.rs"),
            "{retry}"
        );
        assert!(
            retry.contains("## Partial output before failure\ntoo long partial"),
            "{retry}"
        );
        assert!(
            retry.contains("# Conversation so far\nowner: old"),
            "{retry}"
        );
        assert!(retry.contains("# Project memory\nMEM"), "{retry}");
    }

    #[test]
    fn a_failed_overflow_retry_moves_on_to_the_next_lane() {
        let dir = tempfile::tempdir().unwrap();
        let script = script(
            dir.path(),
            vec![
                json!({
                    "lane": "first",
                    "outcome": { "type": "failed", "kind": "context_overflow",
                                 "message": "too big", "reset_at": null }
                }),
                json!({
                    "lane": "first",
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "out", "reset_at": null }
                }),
                json!({
                    "lane": "second",
                    "outcome": { "type": "done", "text": "Second", "structured": null }
                }),
            ],
        );
        let mut config = fake_config(&script, &["first", "second"]);
        config.roles.lead = vec!["first".into(), "second".into()];
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&script, stop.clone()).unwrap();
        let tools = tools(dir.path());
        let saved = LeadSession {
            v: 1,
            lane: "first".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 0,
            steps: Vec::new(),
        };
        let mut lead = LeadTurn {
            config: &config,
            runner: &mut runner,
            stop: &stop,
            cwd: dir.path(),
            session_dir: dir.path(),
            exe: Path::new("/nonexistent/onerig"),
            session_id: "s1",
            saved: Some(saved),
            owner_message: "Go",
            tools: &tools,
            conversation: None,
            memory: None,
        };

        let answer = run_turn(&mut lead, &mut |_| {}).unwrap();

        assert_eq!(answer.lane, "second");
        let jobs = recorded_jobs(&script);
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0]["resume"], "ses_old");
        assert_eq!(jobs[1]["resume"], serde_json::Value::Null);
        assert!(
            jobs[1]["prompt"]
                .as_str()
                .unwrap()
                .contains("(context overflow; restarting fresh)")
        );
        assert_eq!(jobs[2]["resume"], serde_json::Value::Null);
        let third = jobs[2]["prompt"].as_str().unwrap();
        assert!(third.contains("# Hand-over from previous lead"), "{third}");
        assert!(third.contains("(quota exhausted)"), "{third}");
    }

    #[test]
    fn lead_session_json_defaults_and_omits_empty_steps() {
        let old: LeadSession =
            serde_json::from_str(r#"{"v":1,"lane":"first","session":"ses_1"}"#).unwrap();
        assert!(old.steps.is_empty());
        let text = serde_json::to_string(&old).unwrap();
        assert!(!text.contains("\"steps\""), "{text}");

        let with_steps = LeadSession {
            steps: vec![Step {
                name: "read".into(),
                detail: "a.rs".into(),
            }],
            ..old
        };
        let text = serde_json::to_string(&with_steps).unwrap();
        assert!(text.contains("\"steps\":["), "{text}");
        let parsed: LeadSession = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.steps, with_steps.steps);
    }

    #[test]
    fn merge_steps_keeps_only_the_newest_saved_steps() {
        let prior: Vec<Step> = (0..MAX_SAVED_STEPS - 5)
            .map(|index| Step {
                name: "read".into(),
                detail: format!("prior-{index}"),
            })
            .collect();
        let added: Vec<Step> = (0..10)
            .map(|index| Step {
                name: "edit".into(),
                detail: format!("added-{index}"),
            })
            .collect();

        let merged = merge_steps(prior, added);

        assert_eq!(merged.len(), MAX_SAVED_STEPS);
        assert_eq!(merged.first().unwrap().detail, "prior-5");
        assert_eq!(merged.last().unwrap().detail, "added-9");
    }

    #[test]
    fn failure_reason_names_every_failure_kind() {
        assert_eq!(failure_reason(FailureKind::Quota, ""), "quota exhausted");
        assert_eq!(
            failure_reason(FailureKind::Auth, ""),
            "authentication failed"
        );
        assert_eq!(
            failure_reason(FailureKind::ContextOverflow, ""),
            "context overflow"
        );
        assert_eq!(failure_reason(FailureKind::Timeout, ""), "timed out");
        assert_eq!(failure_reason(FailureKind::Unknown, ""), "failed");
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
    fn the_idle_limit_uses_run_idle_timeout_without_inflating_for_ask_seconds() {
        let config = crate::config::parse(
            "[run]\nidle_timeout = \"60s\"\n[lead]\nask_seconds = 300\n\n\
             [roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"p\"]\n\n\
             [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n",
            false,
        )
        .unwrap();

        assert_eq!(idle_limit(&config), Duration::from_secs(60));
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
