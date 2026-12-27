//! The harness's own interactive screen in the run's folder (build step 15):
//! the command per lane, what to hand over, the folder, and the attached child.
//! Planning is pure apart from writing the hand-over file the job would have;
//! `run_attached` is the only part that starts a process.

use std::path::{Path, PathBuf};
use std::process::Command;

use onerig_core::adapter::agy::Agy;
use onerig_core::adapter::claude::Claude;
use onerig_core::adapter::cline::Cline;
use onerig_core::adapter::codex::Codex;
use onerig_core::adapter::copilot::Copilot;
use onerig_core::adapter::goose::Goose;
use onerig_core::adapter::opencode::OpenCode;
use onerig_core::adapter::pi::Pi;
use onerig_core::adapter::{Adapter, Spawn};
use onerig_core::config::{Config, HarnessKind, Lane, MemorySettings, RawHandover};
use onerig_core::handover;
use onerig_core::plan::Plan;
use onerig_core::shadow::{Shadow, ShadowError};
use onerig_core::store::{Lock, LockError, RunDir, State, StoreError};
use onerig_core::worktree::Git;

/// cmd.exe refuses an argument over this many characters.
const CMD_PROMPT_LIMIT: usize = 6_000;
/// Linux takes at most 128 KiB per argument; leave room for the rest.
const PROMPT_LIMIT: usize = 100 * 1024;
const READ_FIRST: &str = "Read {} first; it holds this task and what was done.";
/// copass's program name, found on `PATH`.
const COPASS: &str = "copass";
/// The goal copass shows when there is no run to point at.
const CLEAN_GOAL: &str = "Continue the work in this repository.";

/// What a raw session is planned from.
pub struct RawContext<'a> {
    pub config: &'a Config,
    pub data_home: &'a Path,
    /// The main checkout, or the plain folder.
    pub repo: &'a Path,
    /// The folder is not a git repository, so its changes come from the
    /// shadow history.
    pub plain_folder: bool,
    /// The tab's session id, for the note when no run is in progress.
    pub session: Option<&'a str>,
    /// `Some` when this one `/raw` asked for a hand-over; `None` follows
    /// `[raw] handover`.
    pub handover: Option<Handover>,
    pub run: Option<RunContext>,
}

/// The paused or waiting run a raw session works in.
#[derive(Debug, Clone)]
pub struct RunContext {
    pub state: State,
    /// The next worker attempt's hand-over, when the run has a task.
    pub prompt: Option<String>,
    /// Where that hand-over was written.
    pub handover: Option<PathBuf>,
    /// The plan's task count; 0 when there is no plan to read.
    pub tasks: usize,
}

/// How `/raw` hands the work over to an agent (build step 15b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Handover {
    /// The hand-over onerig's planner wrote (step 15).
    #[default]
    Onerig,
    /// copass builds it from the worker's own session (step 15b).
    Copass,
}

impl From<RawHandover> for Handover {
    fn from(value: RawHandover) -> Handover {
        match value {
            RawHandover::Onerig => Handover::Onerig,
            RawHandover::Copass => Handover::Copass,
        }
    }
}

/// What `/raw` will start.
#[derive(Debug, Clone)]
pub struct RawPlan {
    pub lane: String,
    pub harness: &'static str,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// Files the command needs first, such as a codex `config.toml`.
    pub files: Vec<(PathBuf, String)>,
    /// Folders it needs first, such as an account's home.
    pub dirs: Vec<PathBuf>,
    pub folder: PathBuf,
    /// A line onerig prints after leaving its screen and before the harness.
    pub note: Option<String>,
    pub kept_session: Option<String>,
    pub run_id: Option<String>,
    pub handover: Handover,
}

#[derive(Debug, thiserror::Error)]
pub enum RawError {
    #[error("there is no lane named {0}")]
    UnknownLane(String),
    #[error("lane {0} is off")]
    LaneOff(String),
    #[error("lane {lane} is a {harness} lane, which has no interactive screen of its own")]
    NoInteractive { lane: String, harness: &'static str },
    #[error("there is no worker lane to open raw")]
    NoWorker,
    #[error("copass is not installed; npm install -g @necmikural/copass (Node 22.5 or later)")]
    NoCopass,
    #[error(
        "copass is not installed; npm install -g @necmikural/copass (Node 22.5 or later); \
         /raw without copass is [raw] handover = \"onerig\""
    )]
    NoCopassDefault,
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Shadow(#[from] ShadowError),
}

/// Chooses the lane, the folder, the first message and the command.
pub fn plan(lane: Option<&str>, ctx: &RawContext<'_>) -> Result<RawPlan, RawError> {
    let name = choose_lane(lane, ctx)?;
    let lane = &ctx.config.lanes[&name];
    if lane.is_off() {
        return Err(RawError::LaneOff(name));
    }
    let Some(agent) = copass_agent(lane.harness) else {
        return Err(RawError::NoInteractive {
            lane: name,
            harness: lane.harness.name(),
        });
    };
    let (prompt, handover) = prompt_for(ctx);
    let choice = ctx
        .handover
        .unwrap_or_else(|| Handover::from(ctx.config.raw.handover));
    let folder = folder_for(ctx);
    match choice {
        Handover::Onerig => onerig_plan(name, lane, ctx, &prompt, handover, folder),
        Handover::Copass => copass_plan(name, lane, agent, ctx, folder),
    }
}

/// The lane's own screen, with onerig's hand-over as the first message.
fn onerig_plan(
    name: String,
    lane: &Lane,
    ctx: &RawContext<'_>,
    prompt: &str,
    handover: Option<PathBuf>,
    folder: PathBuf,
) -> Result<RawPlan, RawError> {
    let program = PathBuf::from(&lane.bin);
    let first = first_message(prompt, handover.as_deref(), &program, cfg!(windows));
    let kept = kept_session(ctx, &name, lane);
    let agy = lane.harness == HarnessKind::Agy;
    let message = if agy { "" } else { first.as_str() };
    let spawn = interactive_spawn(
        &name,
        lane,
        ctx.data_home,
        lane.model.as_deref(),
        kept.as_deref(),
        message,
    )
    .ok_or_else(|| RawError::NoInteractive {
        lane: name.clone(),
        harness: lane.harness.name(),
    })?;
    let note = agy.then(|| match &handover {
        Some(path) => format!("hand-over: {}", path.display()),
        None => first.clone(),
    });
    Ok(RawPlan {
        lane: name,
        harness: lane.harness.name(),
        program: spawn.program,
        args: spawn.args,
        env: spawn.env_set,
        env_remove: spawn.env_remove,
        files: spawn.files,
        dirs: spawn.dirs,
        folder,
        note,
        kept_session: kept,
        run_id: ctx.run.as_ref().map(|run| run.state.run_id.clone()),
        handover: Handover::Onerig,
    })
}

/// copass starts the lane's agent with its own hand-over; onerig only passes
/// the folder, the agent, the session to read back and the goal.
fn copass_plan(
    name: String,
    lane: &Lane,
    agent: &'static str,
    ctx: &RawContext<'_>,
    folder: PathBuf,
) -> Result<RawPlan, RawError> {
    if onerig_core::process::which(Path::new(COPASS)).is_none() {
        return Err(match ctx.handover {
            Some(Handover::Copass) => RawError::NoCopass,
            _ => RawError::NoCopassDefault,
        });
    }
    // The lane's environment still applies: copass starts the agent as its
    // child, so an account folder or gateway must reach it.
    let spawn = interactive_spawn(&name, lane, ctx.data_home, None, None, "").ok_or_else(|| {
        RawError::NoInteractive {
            lane: name.clone(),
            harness: lane.harness.name(),
        }
    })?;
    let source = copass_source(ctx, lane);
    let goal = safe_goal(&copass_goal(ctx));
    let args = copass_args(&folder, agent, source.as_ref(), &goal);
    Ok(RawPlan {
        lane: name.clone(),
        harness: lane.harness.name(),
        program: PathBuf::from(COPASS),
        args,
        env: spawn.env_set,
        env_remove: spawn.env_remove,
        files: spawn.files,
        dirs: spawn.dirs,
        folder,
        note: copass_note(&name, lane, agent),
        // copass revives the worker's own session; the kept one is left as is.
        kept_session: None,
        run_id: ctx.run.as_ref().map(|run| run.state.run_id.clone()),
        handover: Handover::Copass,
    })
}

/// A raw session whose locks are held and whose plain-folder snapshot is taken.
#[derive(Debug)]
pub struct RawRun {
    pub plan: RawPlan,
    repo: PathBuf,
    _locks: Vec<Lock>,
    shadow: Option<Shadow>,
    start: Option<String>,
}

impl RawRun {
    /// Takes the run lock (or the plain folder's lock) and records where the
    /// folder started, so the changes can be listed on return.
    pub fn begin(plan: RawPlan, ctx: &RawContext<'_>) -> Result<RawRun, RawError> {
        let mut locks = Vec::new();
        if let Some(run_id) = plan.run_id.as_deref() {
            let dir = RunDir::open(ctx.repo, run_id)?;
            locks.push(Lock::acquire(&dir)?);
        }
        let mut shadow = None;
        let mut start = None;
        if ctx.plain_folder {
            let opened = Shadow::open(ctx.data_home, &plan.folder)?;
            locks.push(opened.lock()?);
            start = Some(opened.snapshot(&unique_branch(&plan, "start"), "before a raw session")?);
            shadow = Some(opened);
        }
        Ok(RawRun {
            plan,
            repo: ctx.repo.to_path_buf(),
            _locks: locks,
            shadow,
            start,
        })
    }

    /// The files the raw session changed: `git status --short` in a worktree,
    /// or the names that differ from the snapshot taken when it began.
    pub fn changed_files(&self) -> Vec<String> {
        match (&self.shadow, &self.start) {
            (Some(shadow), Some(start)) => shadow
                .snapshot(&unique_branch(&self.plan, "end"), "after a raw session")
                .map(|end| shadow_names(shadow, start, &end))
                .unwrap_or_default(),
            _ => git_status(&self.plan.folder),
        }
    }

    /// The owner's turns changed a kept session, so the next attempt starts cold.
    pub fn clear_kept_session(&self) {
        let (Some(run_id), Some(_)) =
            (self.plan.run_id.as_deref(), self.plan.kept_session.as_ref())
        else {
            return;
        };
        clear_kept_session(&self.repo, run_id);
    }
}

/// Forgets the task's kept session after the owner worked in a raw screen.
pub fn clear_kept_session(repo: &Path, run_id: &str) {
    let Ok(dir) = RunDir::open(repo, run_id) else {
        return;
    };
    let Ok(mut state) = dir.read_state() else {
        return;
    };
    if state.session.take().is_some() {
        let _ = dir.write_state(&state);
    }
}

/// Builds the next worker attempt's hand-over and writes it as a job would.
pub fn prepare_run(
    repo: &Path,
    run_id: &str,
    memory: &MemorySettings,
) -> Result<Option<RunContext>, StoreError> {
    let Some(dir) = RunDir::open(repo, run_id).ok() else {
        return Ok(None);
    };
    let Ok(state) = dir.read_state() else {
        return Ok(None);
    };
    let plan = dir.read_plan().ok();
    let written = next_prompt(&dir, &state, plan.as_ref(), memory)?;
    let (prompt, handover) = match written {
        Some((prompt, path)) => (Some(prompt), Some(path)),
        None => (None, None),
    };
    Ok(Some(RunContext {
        state,
        prompt,
        handover,
        tasks: plan.as_ref().map_or(0, |plan| plan.tasks.len()),
    }))
}

/// The prompt of `state`'s next attempt, written to the run's archive and the
/// worktree note; `None` when the run has no current task.
fn next_prompt(
    dir: &RunDir,
    state: &State,
    plan: Option<&Plan>,
    memory: &MemorySettings,
) -> Result<Option<(String, PathBuf)>, StoreError> {
    let Some(index) = state.task_index else {
        return Ok(None);
    };
    let Some(plan) = plan else {
        return Ok(None);
    };
    let attempt = state.attempt.unwrap_or(0) + 1;
    let git = Git::new();
    let diff = handover::diff_for(&git, state).ok().flatten();
    let earlier = handover::earlier_tasks(&git, state, plan, || dir.read_log().unwrap_or_default());
    let memory =
        onerig_core::memory::for_worker(memory, &state.repo, || dir.read_log().unwrap_or_default());
    let Some(handover) = handover::build(&handover::Input {
        dir,
        state,
        plan,
        diff: diff.as_ref(),
        earlier: &earlier,
        memory: memory.as_ref().map(onerig_core::memory::WorkerMemory::part),
        attempt,
        tell_user: true,
        show_steps: false,
    }) else {
        return Ok(None);
    };
    let archive = dir.handover_path(index, attempt);
    handover::write(dir, state, attempt, &handover)?;
    Ok(Some((handover.text, archive)))
}

/// Spawns the planned command attached to this terminal, in this process
/// group, and waits for it. Ctrl-C reaches the harness while onerig keeps
/// waiting: the do-nothing signal handlers live only for the wait.
pub fn run_attached(plan: &RawPlan) -> anyhow::Result<i32> {
    for dir in &plan.dirs {
        onerig_core::config::create_private_dir(dir)?;
    }
    write_files(&plan.files)?;
    let _signals = SignalHold::install();
    let program =
        onerig_core::process::which(&plan.program).unwrap_or_else(|| plan.program.clone());
    let mut command = Command::new(&program);
    command
        .args(&plan.args)
        .current_dir(&plan.folder)
        .envs(plan.env.iter().map(|(key, value)| (key, value)));
    for name in &plan.env_remove {
        command.env_remove(name);
    }
    let status = onerig_core::process::when_not_busy(|| command.status())
        .map_err(|error| anyhow::anyhow!("cannot run {}: {error}", plan.program.display()))?;
    Ok(status.code().unwrap_or(1))
}

fn write_files(files: &[(PathBuf, String)]) -> anyhow::Result<()> {
    for (path, text) in files {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)?;
    }
    Ok(())
}

fn choose_lane(given: Option<&str>, ctx: &RawContext<'_>) -> Result<String, RawError> {
    if let Some(name) = given {
        return ctx
            .config
            .lanes
            .contains_key(name)
            .then(|| name.to_string())
            .ok_or_else(|| RawError::UnknownLane(name.to_string()));
    }
    let run_lane = ctx
        .run
        .as_ref()
        .and_then(|run| run.state.lane.clone())
        .filter(|name| ctx.config.lanes.contains_key(name));
    run_lane
        .or_else(|| ctx.config.roles.worker.first().cloned())
        .ok_or(RawError::NoWorker)
}

/// copass's name for a harness; `None` for the lanes step 15 refuses.
fn copass_agent(harness: HarnessKind) -> Option<&'static str> {
    match harness {
        HarnessKind::Claude => Some("claude-code"),
        HarnessKind::Codex => Some("codex"),
        HarnessKind::OpenCode => Some("opencode"),
        HarnessKind::Pi => Some("pi"),
        HarnessKind::Agy => Some("antigravity"),
        HarnessKind::Copilot => Some("copilot-cli"),
        HarnessKind::Cline => Some("cline"),
        HarnessKind::Goose => Some("goose"),
        HarnessKind::Freehand | HarnessKind::Hermes | HarnessKind::Command | HarnessKind::Fake => {
            None
        }
    }
}

/// copass starts the agent from `PATH`, so a lane's model and own program are
/// not used; the tab says so before its screen is left.
fn copass_note(name: &str, lane: &Lane, agent: &str) -> Option<String> {
    let mut ignored = Vec::new();
    if let Some(model) = &lane.model {
        ignored.push(format!("model {model}"));
    }
    if lane.bin != lane.harness.name() {
        ignored.push(format!("program {}", lane.bin));
    }
    if ignored.is_empty() {
        return None;
    }
    Some(format!(
        "copass starts {agent} from PATH; it does not use lane {name}'s {}",
        ignored.join(" and ")
    ))
}

/// What onerig tells copass about the session to read back.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CopassSource {
    /// The last worker's own session, when it ran on this lane's account.
    Session(String),
    /// Otherwise the agent it ran as, so copass reads that agent's newest
    /// session in the folder rather than an unfinished onerig run.
    Agent(&'static str),
}

/// copass ranks print-mode sessions last and matches every worktree, so
/// onerig names the session or its agent instead of letting copass choose. A
/// goose session is kept by a name of onerig's, which copass does not know.
fn copass_source(ctx: &RawContext<'_>, lane: &Lane) -> Option<CopassSource> {
    let run = ctx.run.as_ref()?;
    let worker = run.state.last_worker_session.as_ref();
    if let Some(worker) = worker
        && worker.account == lane.account
        && ctx.config.lanes.get(&worker.lane).map(|lane| lane.harness) != Some(HarnessKind::Goose)
    {
        return Some(CopassSource::Session(worker.id.clone()));
    }
    let worker_lane = worker
        .map(|worker| worker.lane.as_str())
        .or(run.state.lane.as_deref())?;
    let harness = ctx
        .config
        .lanes
        .get(worker_lane)
        .or_else(|| {
            run.state
                .lane
                .as_ref()
                .and_then(|name| ctx.config.lanes.get(name))
        })?
        .harness;
    Some(CopassSource::Agent(copass_agent(harness)?))
}

/// The copass command line; every part is one argument, never a shell.
fn copass_args(
    folder: &Path,
    agent: &str,
    source: Option<&CopassSource>,
    goal: &str,
) -> Vec<String> {
    let mut args = vec![
        "--dir".to_string(),
        folder.display().to_string(),
        "--to".to_string(),
        agent.to_string(),
        "--no-copy".to_string(),
        "--exclude".to_string(),
        "onerig".to_string(),
    ];
    match source {
        Some(CopassSource::Session(id)) => args.extend(["--session".into(), id.clone()]),
        Some(CopassSource::Agent(agent)) => args.extend(["--from".into(), agent.to_string()]),
        None => {}
    }
    args.extend(["--goal".into(), goal.to_string()]);
    args
}

/// The goal copass shows as the owner's own words: no planner text, only the
/// task, the run and the hand-over's path.
fn copass_goal(ctx: &RawContext<'_>) -> String {
    let Some(run) = &ctx.run else {
        return CLEAN_GOAL.to_string();
    };
    let (Some(index), Some(handover)) = (run.state.task_index, run.handover.as_ref()) else {
        return CLEAN_GOAL.to_string();
    };
    format!(
        "Continue task {index} of {} of onerig run {}; onerig's hand-over, written by its \
         planner, is in {}.",
        run.tasks,
        run.state.run_id,
        handover.display()
    )
}

/// copass prints the goal as the owner typed it, and it must survive cmd.exe:
/// no quote, `%` or line break.
fn safe_goal(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '"' | '\'' | '%' | '\r' | '\n'))
        .collect()
}

fn interactive_spawn(
    name: &str,
    lane: &Lane,
    data_home: &Path,
    model: Option<&str>,
    session: Option<&str>,
    prompt: &str,
) -> Option<Spawn> {
    match lane.harness {
        HarnessKind::Claude => Claude::new(lane, data_home).interactive(model, session, prompt),
        HarnessKind::Codex => Codex::new(name, lane, data_home).interactive(model, session, prompt),
        HarnessKind::OpenCode => OpenCode::new(lane, data_home).interactive(model, session, prompt),
        HarnessKind::Pi => Pi::new(name, lane, data_home).interactive(model, session, prompt),
        HarnessKind::Agy => Agy::new(lane).interactive(model, session, prompt),
        HarnessKind::Copilot => Copilot::new(lane).interactive(model, session, prompt),
        HarnessKind::Cline => Cline::new(lane, data_home).interactive(model, session, prompt),
        HarnessKind::Goose => Goose::new(lane, data_home).interactive(model, session, prompt),
        // Freehand's own screen takes no first message on its command line, and
        // a Hermes lane has no screen onerig opens.
        HarnessKind::Freehand | HarnessKind::Hermes | HarnessKind::Command | HarnessKind::Fake => {
            None
        }
    }
}

fn kept_session(ctx: &RawContext<'_>, lane_name: &str, lane: &Lane) -> Option<String> {
    if !ctx.config.run.resume_sessions {
        return None;
    }
    let session = ctx.run.as_ref()?.state.session.as_ref()?;
    (session.lane == lane_name && session.account == lane.account).then(|| session.id.clone())
}

fn folder_for(ctx: &RawContext<'_>) -> PathBuf {
    ctx.run
        .as_ref()
        .map(|run| run.state.worktree.clone())
        .unwrap_or_else(|| ctx.repo.to_path_buf())
}

fn prompt_for(ctx: &RawContext<'_>) -> (String, Option<PathBuf>) {
    if let Some(run) = &ctx.run
        && let (Some(prompt), Some(handover)) = (&run.prompt, &run.handover)
    {
        return (prompt.clone(), Some(handover.clone()));
    }
    (short_note(ctx), None)
}

/// Without a run, the harness gets the session and the repository, and the
/// owner types the task itself.
fn short_note(ctx: &RawContext<'_>) -> String {
    let repo = ctx.repo.display();
    match ctx.session {
        Some(session) => format!(
            "onerig session {session} in {repo}; no run is in progress there. \
             The owner will type the task."
        ),
        None => {
            format!("onerig in {repo}; no run is in progress there. The owner will type the task.")
        }
    }
}

/// The first message: the hand-over itself, or a short pointer to its file on
/// Windows cmd.exe or when it is too long for one argument.
fn first_message(prompt: &str, handover: Option<&Path>, program: &Path, windows: bool) -> String {
    if let (true, Some(path)) = (needs_file_prompt(prompt, program, windows), handover) {
        return READ_FIRST.replace("{}", &path.display().to_string());
    }
    prompt.to_string()
}

/// Whether `prompt` cannot go on the command line as one argument.
fn needs_file_prompt(prompt: &str, program: &Path, windows: bool) -> bool {
    if prompt.len() > PROMPT_LIMIT {
        return true;
    }
    if !windows || !is_cmd_script(program) {
        return false;
    }
    // cmd.exe reads a quote as syntax, not as text.
    prompt.chars().count() > CMD_PROMPT_LIMIT || prompt.contains(['"', '\''])
}

fn is_cmd_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

fn unique_branch(plan: &RawPlan, stage: &str) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "raw-{}-{stage}-{}-{stamp}",
        plan.run_id.as_deref().unwrap_or("repo"),
        std::process::id()
    )
}

fn git_status(folder: &Path) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["status", "--short"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn shadow_names(shadow: &Shadow, from: &str, to: &str) -> Vec<String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(&shadow.git_dir)
        .arg("--work-tree")
        .arg(&shadow.folder)
        .args(["diff", "--name-only", from, to])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// SIGINT/SIGQUIT do nothing while the harness runs, so Ctrl-C reaches it and
/// onerig keeps waiting. A real handler, not `SIG_IGN`: the child resets
/// handled signals on exec but inherits an ignored one.
pub(crate) struct SignalHold {
    #[cfg(unix)]
    old: Vec<(libc::c_int, libc::sigaction)>,
    #[cfg(windows)]
    installed: bool,
}

#[cfg(unix)]
unsafe extern "C" fn do_nothing(_: libc::c_int) {}

#[cfg(windows)]
unsafe extern "system" fn keep_waiting(_: u32) -> i32 {
    1
}

impl SignalHold {
    #[cfg(unix)]
    pub(crate) fn install() -> SignalHold {
        let mut old = Vec::new();
        for signal in [libc::SIGINT, libc::SIGQUIT] {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = do_nothing as *const () as libc::sighandler_t;
            action.sa_flags = 0;
            // SAFETY: an empty set is valid for sigaction.
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: both pointers are valid for the call.
            if unsafe { libc::sigaction(signal, &action, &mut previous) } == 0 {
                old.push((signal, previous));
            }
        }
        SignalHold { old }
    }

    #[cfg(windows)]
    pub(crate) fn install() -> SignalHold {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        // SAFETY: the handler has the required signature and stays alive.
        let installed = unsafe { SetConsoleCtrlHandler(Some(keep_waiting), 1) } != 0;
        SignalHold { installed }
    }

    #[cfg(not(any(unix, windows)))]
    pub(crate) fn install() -> SignalHold {
        SignalHold {}
    }
}

#[cfg(unix)]
impl Drop for SignalHold {
    fn drop(&mut self) {
        for (signal, action) in &self.old {
            // SAFETY: the saved action came from a successful sigaction.
            unsafe {
                libc::sigaction(*signal, action, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(windows)]
impl Drop for SignalHold {
    fn drop(&mut self) {
        if self.installed {
            use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
            // SAFETY: the same handler is removed again.
            unsafe {
                SetConsoleCtrlHandler(Some(keep_waiting), 0);
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl Drop for SignalHold {
    fn drop(&mut self) {}
}

/// Tests that put a stand-in `copass` on `PATH` hold this, so one temporary
/// `PATH` cannot race another.
#[cfg(all(test, unix))]
pub(crate) static PATH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Tests that change the process-wide signal disposition hold this, so they
/// never run at once.
#[cfg(all(test, unix))]
pub(crate) static SIGNALS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Replaces `PATH` for as long as it lives; the holder must keep `PATH_LOCK`.
#[cfg(all(test, unix))]
pub(crate) struct PathGuard {
    old: Option<std::ffi::OsString>,
}

#[cfg(all(test, unix))]
impl PathGuard {
    /// Puts `dirs` before the current `PATH`.
    pub(crate) fn prepend(dirs: &[&Path]) -> PathGuard {
        let old = std::env::var_os("PATH");
        let mut paths: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
        paths.extend(std::env::split_paths(&old.clone().unwrap_or_default()));
        PathGuard::set(&paths, old)
    }

    /// Uses only `dirs`.
    pub(crate) fn replace(dirs: &[&Path]) -> PathGuard {
        let old = std::env::var_os("PATH");
        let paths: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
        PathGuard::set(&paths, old)
    }

    fn set(paths: &[PathBuf], old: Option<std::ffi::OsString>) -> PathGuard {
        let path = std::env::join_paths(paths).unwrap();
        // SAFETY: the holder of PATH_LOCK keeps every other test out while
        // the process-wide environment is changed.
        unsafe { std::env::set_var("PATH", path) };
        PathGuard { old }
    }
}

#[cfg(all(test, unix))]
impl Drop for PathGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is dropped before PATH_LOCK is released.
        unsafe {
            match &self.old {
                Some(old) => std::env::set_var("PATH", old),
                None => std::env::remove_var("PATH"),
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn state_for_tests(worktree: &Path) -> State {
    use std::collections::BTreeMap;
    State {
        v: onerig_core::store::STATE_VERSION,
        run_id: "r1".into(),
        goal: "goal".into(),
        updated_at: 1,
        repo: worktree.to_path_buf(),
        worktree: worktree.to_path_buf(),
        branch: "onerig/r1".into(),
        in_place: false,
        branch_given: false,
        shadow_branch: String::new(),
        shadow_start: String::new(),
        phase: onerig_core::store::Phase::Paused,
        paused: None,
        task_index: Some(1),
        task_base: None,
        task_head: None,
        attempt: Some(1),
        attempts_used: 1,
        lane: Some("work".into()),
        unknown_streak: 0,
        skipped: Vec::new(),
        last_end: None,
        approved: false,
        issues: Vec::new(),
        revised_diff: None,
        last_output_tail: String::new(),
        last_steps: Vec::new(),
        session: None,
        last_worker_session: None,
        job_seq: 0,
        lanes: BTreeMap::new(),
        usage: BTreeMap::new(),
        cost_allowance_micros: None,
        run_roles: None,
        run_profile: None,
        kibitz: None,
        base_commit: None,
        worktree_ready: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config;
    use onerig_core::plan::Task;
    use onerig_core::runner::Role;
    use onerig_core::store::TaskSession;

    fn config(text: &str) -> Config {
        config::parse(text, true).unwrap()
    }

    fn memory_settings(worker_read: bool) -> MemorySettings {
        MemorySettings {
            read: true,
            record_runs: true,
            worker_read,
        }
    }

    const LANES: &str = r#"
[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["work"]

[lanes.plan]
harness = "claude"
model = "opus"

[lanes.review]
harness = "claude"
model = "sonnet"

[lanes.work]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
"#;

    fn ctx<'a>(config: &'a Config, repo: &'a Path, data: &'a Path) -> RawContext<'a> {
        RawContext {
            config,
            data_home: data,
            repo,
            plain_folder: false,
            session: Some("s1"),
            handover: None,
            run: None,
        }
    }

    fn state(worktree: &Path) -> State {
        state_for_tests(worktree)
    }

    fn task() -> Task {
        Task {
            id: "t1".into(),
            title: "Do it".into(),
            instructions: "Do it.".into(),
            acceptance: vec!["Done".into()],
            lane: None,
            from_owner: false,
        }
    }

    fn run_with(prompt: &str) -> RunContext {
        RunContext {
            state: state(Path::new("/w")),
            prompt: Some(prompt.to_string()),
            handover: Some(Path::new("/w/.onerig/handover.md").to_path_buf()),
            tasks: 1,
        }
    }

    #[test]
    fn each_harness_gets_its_own_command_line() {
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        let plan = plan(None, &base).unwrap();

        assert_eq!(plan.lane, "work");
        assert_eq!(plan.args[0..2], ["--model", "sonnet"]);
        assert!(plan.args.last().unwrap().contains("no run is in progress"));
        assert!(plan.args.last().unwrap().contains("s1"));
    }

    #[test]
    fn a_model_and_a_kept_session_shape_each_harness() {
        let text = format!(
            "{LANES}\n[lanes.codex]\nharness = \"codex\"\nmodel = \"gpt\"\n\n\
             [lanes.oc]\nharness = \"opencode\"\nmodel = \"m\"\n\n\
             [lanes.pi]\nharness = \"pi\"\nmodel = \"p\"\nbase_url = \"http://127.0.0.1:1/v1\"\naccept_vendor_terms_risk = true\n\n\
             [lanes.cl]\nharness = \"cline\"\nmodel = \"p/m\"\n\n\
             [lanes.gs]\nharness = \"goose\"\nmodel = \"p/m\"\n\n\
             [lanes.agy]\nharness = \"agy\"\nmodel = \"a\"\n"
        );
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();
        let plan_for = |lane: &str| {
            let mut base = ctx(&cfg, Path::new("/repo"), data.path());
            base.run = Some(run_with("hello"));
            plan(Some(lane), &base).unwrap()
        };

        let claude = plan_for("work");
        assert_eq!(claude.args[0..3], ["--model", "sonnet", "hello"]);
        let codex = plan_for("codex");
        assert_eq!(codex.args, ["--model", "gpt", "hello"]);
        let oc = plan_for("oc");
        assert_eq!(oc.args, ["--standalone", "--prompt", "hello"]);
        assert!(oc.env.iter().any(|(key, value)| {
            key == "OPENCODE_CONFIG_CONTENT" && value.contains(r#""model":"m""#)
        }));
        let pi = plan_for("pi");
        assert_eq!(pi.args[0], "--session-dir");
        assert_eq!(pi.args[2], "--provider");
        assert_eq!(pi.args[3], "onerig");
        assert!(pi.args.windows(2).any(|w| w == ["--model", "p"]));
        assert_eq!(pi.args.last().unwrap(), "hello");
        let cline = plan_for("cl");
        assert_eq!(cline.args, ["-P", "p", "-m", "m", "-i", "hello"]);
        let goose = plan_for("gs");
        assert_eq!(goose.args[..4], ["run", "-s", "-t", "hello"]);
        assert_eq!(goose.args[4..], ["--provider", "p", "--model", "m"]);
        let agy = plan_for("agy");
        assert!(agy.args.is_empty(), "{:?}", agy.args);
        assert!(agy.note.as_deref().unwrap().contains("handover.md"));

        // A kept session on the same lane and account is resumed.
        let mut resumed = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("hello");
        run.state.session = Some(TaskSession {
            lane: "work".into(),
            id: "sess-1".into(),
            account: None,
            usage: Default::default(),
        });
        resumed.run = Some(run);
        let claude = plan(Some("work"), &resumed).unwrap();
        assert_eq!(
            claude.args[0..4],
            ["--model", "sonnet", "--resume", "sess-1"]
        );
        assert_eq!(claude.kept_session.as_deref(), Some("sess-1"));

        let codex = plan(Some("codex"), &resumed).unwrap();
        assert!(
            codex
                .args
                .starts_with(&["--model".to_string(), "gpt".to_string()])
        );
    }

    #[test]
    fn an_omitted_model_and_a_kept_session_shape_every_harness() {
        use onerig_core::adapter::Adapter;
        use onerig_core::adapter::agy::Agy;
        use onerig_core::adapter::claude::Claude;
        use onerig_core::adapter::codex::Codex;
        use onerig_core::adapter::opencode::OpenCode;
        use onerig_core::adapter::pi::Pi;

        let text = format!(
            "{LANES}\n[lanes.codex]\nharness = \"codex\"\nmodel = \"gpt\"\n\n\
             [lanes.oc]\nharness = \"opencode\"\nmodel = \"m\"\n\n\
             [lanes.pi]\nharness = \"pi\"\nmodel = \"p\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             accept_vendor_terms_risk = true\n\n\
             [lanes.agy]\nharness = \"agy\"\nmodel = \"a\"\n"
        );
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();

        let claude = Claude::new(&cfg.lanes["work"], data.path());
        assert_eq!(claude.interactive(None, None, "hi").unwrap().args, ["hi"]);
        let codex = Codex::new("codex", &cfg.lanes["codex"], data.path());
        assert_eq!(codex.interactive(None, None, "hi").unwrap().args, ["hi"]);
        assert_eq!(
            codex.interactive(Some("m"), Some("s"), "hi").unwrap().args,
            ["resume", "s", "hi"]
        );
        let oc = OpenCode::new(&cfg.lanes["oc"], data.path());
        assert_eq!(
            oc.interactive(None, None, "hi").unwrap().args,
            ["--standalone", "--prompt", "hi"]
        );
        assert_eq!(
            oc.interactive(Some("m"), Some("s"), "hi").unwrap().args,
            ["--standalone", "--session", "s", "--prompt", "hi"]
        );
        let pi = Pi::new("pi", &cfg.lanes["pi"], data.path());
        let args = pi.interactive(None, Some("s"), "hi").unwrap().args;
        assert!(!args.iter().any(|arg| arg == "--model"), "{args:?}");
        assert!(args.windows(2).any(|pair| pair == ["--session", "s"]));
        assert_eq!(args.last().unwrap(), "hi");
        let agy = Agy::new(&cfg.lanes["agy"]);
        assert!(
            agy.interactive(Some("m"), Some("s"), "hi")
                .unwrap()
                .args
                .is_empty()
        );
    }

    #[test]
    fn a_session_on_another_account_is_not_resumed() {
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("hello");
        run.state.session = Some(TaskSession {
            lane: "work".into(),
            id: "sess-1".into(),
            account: Some("work".into()),
            usage: Default::default(),
        });
        base.run = Some(run);

        let plan = plan(Some("work"), &base).unwrap();

        assert!(plan.kept_session.is_none());
        assert!(!plan.args.iter().any(|arg| arg == "--resume"));
    }

    #[test]
    fn a_long_hand_over_or_a_windows_cmd_prompt_names_the_file_instead() {
        let handover = Path::new("/w/.onerig/handover.md");
        let long = "x".repeat(PROMPT_LIMIT + 1);

        let message = first_message(&long, Some(handover), Path::new("claude"), false);

        assert_eq!(
            message,
            "Read /w/.onerig/handover.md first; it holds this task and what was done."
        );
        assert!(needs_file_prompt(
            "say \"hi\"",
            Path::new("agent.CMD"),
            true
        ));
        assert!(needs_file_prompt(
            &"y".repeat(6_001),
            Path::new("agent.bat"),
            true
        ));
        assert!(!needs_file_prompt(
            "say \"hi\"",
            Path::new("agent.CMD"),
            false
        ));
        assert!(!needs_file_prompt("short", Path::new("agent.bat"), true));
        assert!(!needs_file_prompt("short", Path::new("claude"), true));
    }

    #[test]
    fn the_folder_is_the_worktree_with_a_run_and_the_repository_without() {
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        assert_eq!(plan(None, &base).unwrap().folder, Path::new("/repo"));
        base.run = Some(run_with("hello"));

        assert_eq!(plan(None, &base).unwrap().folder, Path::new("/w"));
    }

    #[test]
    fn fake_and_command_lanes_have_no_interactive_screen() {
        let cfg = config(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["fake", "cmd"]

[lanes.plan]
harness = "claude"
model = "opus"

[lanes.fake]
harness = "fake"
script = "/tmp/none.json"

[lanes.cmd]
harness = "command"
command = ["/bin/true"]
"#,
        );
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        for lane in ["fake", "cmd"] {
            let error = plan(Some(lane), &base).unwrap_err();
            assert!(
                error.to_string().contains("no interactive screen"),
                "{error}"
            );
            let mut copass = ctx(&cfg, Path::new("/repo"), data.path());
            copass.handover = Some(Handover::Copass);
            let error = plan(Some(lane), &copass).unwrap_err();
            assert!(
                error.to_string().contains("no interactive screen"),
                "{error}"
            );
        }
        assert!(matches!(
            plan(Some("missing"), &base).unwrap_err(),
            RawError::UnknownLane(_)
        ));
    }

    #[test]
    fn copass_names_every_harness_the_way_it_knows_it() {
        assert_eq!(copass_agent(HarnessKind::Claude), Some("claude-code"));
        assert_eq!(copass_agent(HarnessKind::Codex), Some("codex"));
        assert_eq!(copass_agent(HarnessKind::OpenCode), Some("opencode"));
        assert_eq!(copass_agent(HarnessKind::Pi), Some("pi"));
        assert_eq!(copass_agent(HarnessKind::Agy), Some("antigravity"));
        assert_eq!(copass_agent(HarnessKind::Command), None);
        assert_eq!(copass_agent(HarnessKind::Fake), None);
        assert_eq!(copass_agent(HarnessKind::Hermes), None);
        assert_eq!(copass_agent(HarnessKind::Copilot), Some("copilot-cli"));
        assert_eq!(copass_agent(HarnessKind::Freehand), None);
        assert_eq!(copass_agent(HarnessKind::Goose), Some("goose"));
        assert_eq!(copass_agent(HarnessKind::Cline), Some("cline"));
    }

    #[test]
    fn a_hermes_lane_has_no_raw_screen_either_way() {
        let text = format!("{LANES}\n[lanes.h]\nharness = \"hermes\"\nmodel = \"m\"\n");
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        let error = plan(Some("h"), &base).unwrap_err();

        assert!(
            matches!(&error, RawError::NoInteractive { lane, harness: "hermes" } if lane == "h"),
            "{error:?}"
        );
        assert_eq!(
            interactive_spawn(
                "h",
                &cfg.lanes["h"],
                data.path(),
                Some("m"),
                Some("s"),
                "hi"
            ),
            None
        );
    }

    #[test]
    fn the_copass_command_line_always_excludes_onerig_and_ends_with_the_goal() {
        let session = copass_args(
            Path::new("/w"),
            "claude-code",
            Some(&CopassSource::Session("ses-1".into())),
            "Continue task 1 of 2.",
        );
        assert_eq!(
            session,
            [
                "--dir",
                "/w",
                "--to",
                "claude-code",
                "--no-copy",
                "--exclude",
                "onerig",
                "--session",
                "ses-1",
                "--goal",
                "Continue task 1 of 2."
            ]
        );

        let from = copass_args(
            Path::new("/w"),
            "codex",
            Some(&CopassSource::Agent("codex")),
            "Continue the work in this repository.",
        );
        assert_eq!(&from[7..9], ["--from", "codex"]);

        let none = copass_args(Path::new("/w"), "pi", None, "goal");
        assert_eq!(
            none,
            [
                "--dir",
                "/w",
                "--to",
                "pi",
                "--no-copy",
                "--exclude",
                "onerig",
                "--goal",
                "goal"
            ]
        );
    }

    #[test]
    fn copass_gets_the_last_worker_session_only_on_the_lanes_own_account() {
        use onerig_core::store::WorkerSession;

        let text = format!(
            "{LANES}\n[lanes.acct]\nharness = \"claude\"\nmodel = \"sonnet\"\naccount = \"work\"\n\
             [lanes.gs]\nharness = \"goose\"\nmodel = \"p/m\"\n"
        );
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("hello");
        run.state.last_worker_session = Some(WorkerSession {
            lane: "deepseek".into(),
            account: Some("work".into()),
            id: "ses-1".into(),
        });
        base.run = Some(run);

        // Same account: copass is given the session to read.
        assert_eq!(
            copass_source(&base, &cfg.lanes["acct"]),
            Some(CopassSource::Session("ses-1".into()))
        );
        // Another account: only the last worker's harness, so copass finds
        // that agent's log.
        assert_eq!(
            copass_source(&base, &cfg.lanes["work"]),
            Some(CopassSource::Agent("codex"))
        );

        // goose's session goes by onerig's name for it, which copass cannot find.
        let run = base.run.as_mut().unwrap();
        run.state.last_worker_session = Some(WorkerSession {
            lane: "gs".into(),
            account: None,
            id: "onerig-r1-raw-3".into(),
        });
        assert_eq!(
            copass_source(&base, &cfg.lanes["gs"]),
            Some(CopassSource::Agent("goose"))
        );

        // No worker session, but the run's lane names the last worker.
        let run = base.run.as_mut().unwrap();
        run.state.last_worker_session = None;
        run.state.lane = Some("deepseek".into());
        assert_eq!(
            copass_source(&base, &cfg.lanes["work"]),
            Some(CopassSource::Agent("codex"))
        );

        // No run at all: nothing more than the exclude.
        let empty = ctx(&cfg, Path::new("/repo"), data.path());
        assert_eq!(copass_source(&empty, &cfg.lanes["work"]), None);
    }

    #[test]
    fn the_copass_goal_names_the_task_the_run_and_the_hand_over() {
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("planner text that copass must not show");
        run.state.run_id = "r1".into();
        run.state.task_index = Some(2);
        run.tasks = 3;
        base.run = Some(run);

        let goal = copass_goal(&base);

        assert_eq!(
            goal,
            "Continue task 2 of 3 of onerig run r1; onerig's hand-over, written by its planner, \
             is in /w/.onerig/handover.md."
        );
        assert!(!goal.contains("planner text"), "{goal}");
    }

    #[test]
    fn without_a_run_or_a_hand_over_the_copass_goal_is_the_plain_one() {
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        assert_eq!(copass_goal(&base), "Continue the work in this repository.");

        let mut waiting = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("hello");
        run.handover = None;
        run.prompt = None;
        waiting.run = Some(run);
        assert_eq!(
            copass_goal(&waiting),
            "Continue the work in this repository."
        );
    }

    #[test]
    fn the_copass_goal_has_no_quote_percent_or_line_break() {
        assert_eq!(safe_goal("a \"b\" 'c' 50% x\ny\r\nz"), "a b c 50 xyz");
        assert_eq!(safe_goal(CLEAN_GOAL), CLEAN_GOAL);
    }

    #[test]
    fn a_copass_note_names_the_model_and_the_program_copass_ignores() {
        let cfg = config(LANES);
        let lane = &cfg.lanes["work"];

        let note = copass_note("work", lane, "claude-code").unwrap();
        assert!(note.contains("model sonnet"), "{note}");
        assert!(note.contains("claude-code"), "{note}");
        assert!(!note.contains("program"), "{note}");

        let mut custom = lane.clone();
        custom.model = None;
        custom.bin = "/opt/agents/claude".into();
        let note = copass_note("work", &custom, "claude-code").unwrap();
        assert!(note.contains("program /opt/agents/claude"), "{note}");
        assert!(!note.contains("model"), "{note}");

        let mut plain = lane.clone();
        plain.model = None;
        assert_eq!(copass_note("work", &plain, "claude-code"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_copass_names_the_install_and_the_option_that_asked() {
        let _lock = PATH_LOCK.lock().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let _path = PathGuard::replace(&[empty.path(), Path::new("/usr/bin"), Path::new("/bin")]);
        let cfg = config(LANES);
        let data = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        base.handover = Some(Handover::Copass);

        let error = plan(None, &base).unwrap_err();

        assert!(matches!(error, RawError::NoCopass), "{error}");
        let message = error.to_string();
        assert!(
            message.contains("npm install -g @necmikural/copass"),
            "{message}"
        );
        assert!(!message.contains("handover ="), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_copass_that_was_the_default_also_names_the_way_back() {
        let _lock = PATH_LOCK.lock().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let _path = PathGuard::replace(&[empty.path(), Path::new("/usr/bin"), Path::new("/bin")]);
        let cfg = config(&format!("{LANES}\n[raw]\nhandover = \"copass\"\n"));
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        let error = plan(None, &base).unwrap_err();

        assert!(matches!(error, RawError::NoCopassDefault), "{error}");
        assert!(
            error.to_string().contains("[raw] handover = \"onerig\""),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn copass_runs_attached_with_the_lanes_environment_and_reports_its_exit() {
        use onerig_core::store::WorkerSession;

        let _lock = PATH_LOCK.lock().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let args_file = bin.path().join("args.txt");
        let env_file = bin.path().join("env.txt");
        script(
            bin.path(),
            "copass",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\nprintf '%s' \"$CLAUDE_CONFIG_DIR\" > '{}'\nexit 1",
                args_file.display(),
                env_file.display()
            ),
        );
        let _path = PathGuard::prepend(&[bin.path()]);
        let text = format!(
            "{LANES}\n[lanes.acct]\nharness = \"claude\"\nmodel = \"sonnet\"\naccount = \"work\"\n"
        );
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut base = ctx(&cfg, Path::new("/repo"), data.path());
        let mut run = run_with("planner text");
        run.state.run_id = "r1".into();
        run.state.worktree = folder.path().to_path_buf();
        run.state.task_index = Some(1);
        run.state.last_worker_session = Some(WorkerSession {
            lane: "acct".into(),
            account: Some("work".into()),
            id: "ses-1".into(),
        });
        run.handover = Some(folder.path().join(".onerig/handover.md"));
        base.run = Some(run);
        base.handover = Some(Handover::Copass);

        let plan = plan(Some("acct"), &base).unwrap();

        assert_eq!(plan.program, Path::new("copass"));
        assert_eq!(plan.handover, Handover::Copass);
        assert_eq!(plan.folder, folder.path());
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair[0] == "--dir" && pair[1] == folder.path().display().to_string())
        );
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair == ["--to", "claude-code"])
        );
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair == ["--exclude", "onerig"])
        );
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair == ["--session", "ses-1"])
        );
        assert!(
            plan.args.windows(2).any(|pair| pair[0] == "--goal"
                && pair[1].contains("Continue task 1 of 1 of onerig run r1"))
        );
        assert!(plan.kept_session.is_none());
        assert!(plan.note.as_deref().unwrap().contains("model sonnet"));

        // The environment is the lane's, as for step 15's raw session.
        let job = onerig_core::runner::Job {
            role: onerig_core::runner::Role::Worker,
            prompt: "hi".into(),
            cwd: folder.path().to_path_buf(),
            run_dir: folder.path().to_path_buf(),
            raw_log: folder.path().join("raw.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        };
        let lane = onerig_core::adapter::claude::Claude::new(&cfg.lanes["acct"], data.path());
        let lane_spawn = lane.spawn(&job);
        assert_eq!(plan.env, lane_spawn.env_set);
        assert_eq!(plan.env_remove, lane_spawn.env_remove);

        let code = run_attached(&plan).unwrap();

        assert_eq!(code, 1);
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let expected: String = plan.args.iter().map(|arg| format!("{arg}\n")).collect();
        assert_eq!(recorded, expected);
        let expected_dir =
            onerig_core::config::account_home(data.path(), HarnessKind::Claude, "work");
        assert_eq!(
            std::fs::read_to_string(&env_file).unwrap(),
            expected_dir.display().to_string()
        );
        assert!(expected_dir.is_dir(), "the account folder is created first");
    }

    #[cfg(unix)]
    #[test]
    fn copass_is_the_default_when_the_configuration_says_so() {
        let _lock = PATH_LOCK.lock().unwrap();
        let bin = tempfile::tempdir().unwrap();
        script(bin.path(), "copass", "exit 0");
        let _path = PathGuard::prepend(&[bin.path()]);
        let cfg = config(&format!("{LANES}\n[raw]\nhandover = \"copass\"\n"));
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());

        let plan = plan(Some("work"), &base).unwrap();

        assert_eq!(plan.handover, Handover::Copass);
        assert_eq!(
            plan.args,
            [
                "--dir",
                "/repo",
                "--to",
                "claude-code",
                "--no-copy",
                "--exclude",
                "onerig",
                "--goal",
                "Continue the work in this repository."
            ]
        );
        assert!(
            !plan
                .args
                .iter()
                .any(|arg| arg == "--session" || arg == "--from")
        );
    }

    #[test]
    fn the_environment_is_the_lanes_job_environment_without_the_guard() {
        let text = format!(
            "{LANES}\n[lanes.gw]\nharness = \"claude\"\nmodel = \"opus\"\n\
             base_url = \"http://127.0.0.1:11434/v1\"\n\n\
             [lanes.acct]\nharness = \"claude\"\nmodel = \"opus\"\naccount = \"work\"\n"
        );
        let cfg = config(&text);
        let data = tempfile::tempdir().unwrap();
        let base = ctx(&cfg, Path::new("/repo"), data.path());
        let job = onerig_core::runner::Job {
            role: Role::Worker,
            prompt: "hi".into(),
            cwd: PathBuf::from("/w"),
            run_dir: PathBuf::from("/r"),
            raw_log: PathBuf::from("/r/raw.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        };
        for lane_name in ["gw", "acct"] {
            let plan = plan(Some(lane_name), &base).unwrap();
            let lane = &cfg.lanes[lane_name];
            let spawn = Claude::new(lane, data.path()).spawn(&job);
            assert_eq!(plan.env, spawn.env_set, "{lane_name}");
            assert_eq!(plan.env_remove, spawn.env_remove, "{lane_name}");
            assert!(!plan.env.iter().any(|(key, _)| key == "PATH"));
        }
        let gateway = plan(Some("gw"), &base).unwrap();
        let account = plan(Some("acct"), &base).unwrap();
        assert!(
            gateway
                .env
                .iter()
                .any(|(key, _)| key == "ANTHROPIC_BASE_URL")
        );
        assert!(
            account
                .env
                .iter()
                .any(|(key, _)| key == "CLAUDE_CONFIG_DIR")
        );
    }

    #[test]
    fn the_next_hand_over_is_written_as_a_job_would() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        dir.write_state(&state(&worktree)).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let run = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap();

        let prompt = run.prompt.unwrap();
        assert!(prompt.contains("# onerig task"));
        assert!(prompt.contains("Goal: goal"));
        let handover = run.handover.unwrap();
        assert_eq!(std::fs::read_to_string(&handover).unwrap(), prompt);
        assert_eq!(
            std::fs::read_to_string(worktree.join(".onerig/handover.md")).unwrap(),
            prompt
        );
        assert_eq!(handover.file_name().unwrap(), "handover-1-2.md");
    }

    #[test]
    fn a_plain_file_at_the_onerig_folder_makes_prepare_run_fail() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".onerig"), "not a directory\n").unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        dir.write_state(&state(&worktree)).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let error = prepare_run(repo, "r1", &memory_settings(true)).unwrap_err();

        assert!(error.to_string().contains("not a directory"), "{error}");
    }

    #[test]
    fn the_next_hand_over_holds_the_lessons_and_writes_the_memory_copy() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let memory = "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n";
        let memory_path = onerig_core::memory::path(&worktree);
        std::fs::create_dir_all(memory_path.parent().unwrap()).unwrap();
        std::fs::write(&memory_path, memory).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        dir.write_state(&state(&worktree)).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let prompt = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap()
            .prompt
            .unwrap();

        assert!(prompt.contains("# Project lessons"), "{prompt}");
        assert!(prompt.contains("Run cargo fmt."), "{prompt}");
        assert_eq!(
            std::fs::read_to_string(worktree.join(".onerig/handover/memory.md")).unwrap(),
            memory
        );
    }

    #[test]
    fn worker_read_false_leaves_the_memory_out_of_the_raw_hand_over() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let memory_path = onerig_core::memory::path(&worktree);
        std::fs::create_dir_all(memory_path.parent().unwrap()).unwrap();
        std::fs::write(
            &memory_path,
            "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n",
        )
        .unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        dir.write_state(&state(&worktree)).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let prompt = prepare_run(repo, "r1", &memory_settings(false))
            .unwrap()
            .unwrap()
            .prompt
            .unwrap();

        assert!(!prompt.contains("# Project lessons"), "{prompt}");
        assert!(!worktree.join(".onerig/handover/memory.md").exists());
    }

    #[test]
    fn the_next_hand_over_lists_the_earlier_tasks_from_the_log() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut state = state(&worktree);
        state.task_index = Some(2);
        dir.write_state(&state).unwrap();
        let second = Task {
            id: "t2".into(),
            title: "Do it twice".into(),
            ..task()
        };
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task(), second],
        })
        .unwrap();

        let run = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap();

        let prompt = run.prompt.unwrap();
        assert!(prompt.contains("# Earlier tasks of this run\n"), "{prompt}");
        let line = prompt
            .lines()
            .find(|line| line.starts_with("- 1 (t1)"))
            .expect("the first task's line");
        assert_eq!(line, "- 1 (t1) Do it");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn the_next_hand_over_after_a_review_shows_no_steps_of_the_reviewed_attempt() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        git(&worktree, &["init", "-q"]);
        std::fs::write(worktree.join("a.txt"), "one\n").unwrap();
        git(&worktree, &["add", "-A"]);
        git(&worktree, &["commit", "-q", "-m", "base"]);
        let base = git(&worktree, &["rev-parse", "HEAD"]);
        std::fs::write(worktree.join("a.txt"), "two\n").unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut state = state(&worktree);
        state.task_base = Some(base);
        state.last_end = Some(onerig_core::store::LastEnd::Revise);
        state.last_steps = vec![onerig_core::prompt::Step {
            name: "Edit".into(),
            detail: "a.txt".into(),
        }];
        dir.write_state(&state).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let prompt = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap()
            .prompt
            .unwrap();

        assert!(prompt.contains("+++ b/a.txt"), "{prompt}");
        assert!(
            !prompt.contains("# Steps the previous agent took"),
            "{prompt}"
        );
    }

    #[test]
    fn the_next_hand_over_clears_records_it_does_not_name() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(worktree.join(".onerig/handover")).unwrap();
        std::fs::write(worktree.join(".onerig/handover/diff.patch"), "stale\n").unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let state = state(&worktree);
        dir.write_state(&state).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let run = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap();

        assert!(run.prompt.is_some());
        assert!(!worktree.join(".onerig/handover").exists());
        let note = std::fs::read_to_string(worktree.join(".onerig/handover.md")).unwrap();
        let resume = format!("tell the user to run: onerig resume {}", state.run_id);
        assert!(note.contains(&resume), "{note}");
        assert_eq!(
            std::fs::read_to_string(run.handover.unwrap()).unwrap(),
            note
        );
    }

    #[test]
    fn a_task_with_no_attempt_yet_hands_over_attempt_one() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut state = state(&worktree);
        state.attempt = None;
        dir.write_state(&state).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();

        let run = prepare_run(repo, "r1", &memory_settings(true))
            .unwrap()
            .unwrap();

        assert_eq!(run.handover, Some(dir.handover_path(1, 1)));
    }

    #[test]
    fn a_raw_session_leaves_the_run_state_alone() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut before = state(&worktree);
        before.run_id = "r1".into();
        dir.write_state(&before).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();
        let state_path = dir.path().join("state.json");
        let bytes = std::fs::read(&state_path).unwrap();
        let cfg = config(LANES);
        let context = RawContext {
            config: &cfg,
            data_home: data.path(),
            repo,
            plain_folder: false,
            session: None,
            handover: None,
            run: prepare_run(repo, "r1", &memory_settings(true)).unwrap(),
        };

        let plan = plan(Some("work"), &context).unwrap();
        let run = RawRun::begin(plan, &context).unwrap();
        drop(run);

        assert_eq!(std::fs::read(&state_path).unwrap(), bytes);
    }

    #[test]
    fn a_run_locked_by_another_onerig_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let worktree = repo.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut before = state(&worktree);
        before.run_id = "r1".into();
        dir.write_state(&before).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![task()],
        })
        .unwrap();
        let held = Lock::acquire(&dir).unwrap();
        let cfg = config(LANES);
        let context = RawContext {
            config: &cfg,
            data_home: data.path(),
            repo,
            plain_folder: false,
            session: None,
            handover: None,
            run: prepare_run(repo, "r1", &memory_settings(true)).unwrap(),
        };
        let plan = plan(Some("work"), &context).unwrap();

        let error = RawRun::begin(plan, &context).unwrap_err();

        assert!(
            matches!(error, RawError::Lock(LockError::Held { .. })),
            "{error}"
        );
        drop(held);
    }

    #[test]
    fn clearing_a_kept_session_leaves_the_rest_of_the_run_alone() {
        let data = tempfile::tempdir().unwrap();
        let repo = data.path();
        let dir = RunDir::create(repo, "r1").unwrap();
        let mut before = state(repo);
        before.session = Some(TaskSession {
            lane: "work".into(),
            id: "sess".into(),
            account: None,
            usage: Default::default(),
        });
        dir.write_state(&before).unwrap();
        let mut expected = before.clone();
        expected.session = None;

        clear_kept_session(repo, "r1");

        let after = dir.read_state().unwrap();
        assert_eq!(after, expected);
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn the_signal_handlers_are_installed_for_the_wait_and_restored_after() {
        let _signals = SIGNALS.lock().unwrap();
        let mut before: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null action only reads the current handler.
        unsafe {
            libc::sigaction(libc::SIGINT, std::ptr::null(), &mut before);
        }
        {
            let hold = SignalHold::install();
            let mut during: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: a null action only reads the current handler.
            unsafe {
                libc::sigaction(libc::SIGINT, std::ptr::null(), &mut during);
            }
            assert_eq!(
                during.sa_sigaction,
                do_nothing as *const () as libc::sighandler_t
            );
            drop(hold);
        }
        let mut after: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null action only reads the current handler.
        unsafe {
            libc::sigaction(libc::SIGINT, std::ptr::null(), &mut after);
        }
        assert_eq!(after.sa_sigaction, before.sa_sigaction);
    }

    #[cfg(unix)]
    #[test]
    fn an_attached_script_survives_a_sigint_sent_to_onerig() {
        let _signals = SIGNALS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let done = dir.path().join("done");
        let started = dir.path().join("started");
        let program = script(
            dir.path(),
            "wait.sh",
            &format!(
                "touch {}\nsleep 0.6\ntouch {}",
                started.display(),
                done.display()
            ),
        );
        let plan = RawPlan {
            lane: "work".into(),
            harness: "claude",
            program,
            args: Vec::new(),
            env: Vec::new(),
            env_remove: Vec::new(),
            files: Vec::new(),
            dirs: Vec::new(),
            folder: dir.path().to_path_buf(),
            note: None,
            kept_session: None,
            run_id: None,
            handover: Handover::Onerig,
        };
        let pid = std::process::id() as libc::c_int;
        // The signal goes only once the script runs, so the handler is in
        // place; if the script never starts, no signal is sent at all, since
        // a SIGINT without the handler would end the whole test process.
        let sender = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !started.exists() {
                if std::time::Instant::now() > deadline {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // SAFETY: a signal to this process, which has the no-op handler
            // while the started script is being waited for.
            unsafe {
                libc::kill(pid, libc::SIGINT);
            }
        });

        let code = run_attached(&plan).unwrap();

        sender.join().unwrap();
        assert_eq!(code, 0);
        assert!(done.exists(), "onerig's SIGINT stopped the harness");
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_folder_shows_the_files_the_raw_session_changed() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let folder = onerig_core::worktree::canonical(folder.path()).unwrap();
        std::fs::write(folder.join("a.txt"), "one\n").unwrap();
        let cfg = config(LANES);
        let ctx = RawContext {
            config: &cfg,
            data_home: data.path(),
            repo: &folder,
            plain_folder: true,
            session: None,
            handover: None,
            run: None,
        };
        let plan = plan(Some("work"), &ctx).unwrap();
        let run = RawRun::begin(plan, &ctx).unwrap();
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();
        std::fs::write(folder.join("b.txt"), "new\n").unwrap();

        let changed = run.changed_files();

        assert_eq!(changed, ["a.txt", "b.txt"]);
    }
}
