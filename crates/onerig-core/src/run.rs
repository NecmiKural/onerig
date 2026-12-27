//! The run state machine of design sections 5 and 6: plan, execute, review,
//! commit, pause and resume. It talks to harnesses only through `Runner`, so
//! it is tested with the scripted runner.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::config::{self, Config, Roles};
use crate::halt::Halt;
use crate::handover;
use crate::memory;
use crate::plan::{
    FormatError, Issue, PLAN_SCHEMA, Plan, Task, VERDICT_SCHEMA, Verdict, VerdictKind, parse_plan,
    parse_verdict,
};
use crate::policy::{self, AfterFailure, LaneView, Selected, Selection};
use crate::prompt::{self, Handover, Step};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, ProbeError, QuotaEvent, Role, Runner, Usage,
};
use crate::shadow::{MAX_BYTES, MAX_FILES, Shadow};
use crate::store::{
    self, LaneMark, LastEnd, Lock, LockError, LogEntry, LogRecord, PauseReason, Paused, Phase,
    PolicyEvent, RunDir, STATE_VERSION, State, StateEvent, StoreError, TaskSession, WorkerSession,
    money,
};
use crate::worktree::{Committed, Git, GitError, worktree_path};

/// How many times a planner or reviewer job is tried before the run gives up.
const ASK_TRIES: usize = 2;

/// What a run needs from the world. The binary passes the real things; tests
/// pass a scripted runner, a fixed clock and a temporary data home.
pub struct Env<'a> {
    pub git: &'a Git,
    pub runner: &'a mut dyn Runner,
    /// Unix milliseconds.
    pub clock: &'a dyn Fn() -> u64,
    pub pid: u32,
    pub stop: &'a Halt,
    /// Receives every log record as it is written.
    pub sink: &'a mut dyn FnMut(&LogRecord),
    /// `$XDG_DATA_HOME` or its default; worktrees go below it.
    pub data_home: &'a Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Done,
    Failed,
    Paused,
}

#[derive(Debug)]
pub struct Finished {
    pub exit: Exit,
    pub run_id: String,
    pub state: State,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Shadow(#[from] crate::shadow::ShadowError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error("lane {lane} cannot run: {message}")]
    Probe { lane: String, message: String },
    #[error("there is no run to resume in this repository")]
    NothingToResume,
    #[error("another onerig run is working in {}; wait for it to end and try again", .0.display())]
    Busy(PathBuf),
    #[error("run {0} has already finished")]
    AlreadyFinished(String),
    #[error("there is no profile named {0}")]
    MissingProfile(String),
    #[error("the run's profile names lane {lane}, which is no longer in the configuration")]
    MissingRunLane { lane: String },
}

/// What a new run starts from.
#[derive(Debug, Clone)]
pub struct NewRun<'g> {
    pub goal: &'g str,
    /// A plan the owner already approved; the run then skips planning.
    pub plan: Option<Plan>,
    /// The ref a branch made for this run starts from; the checkout's HEAD if
    /// `None`. A run on the checked-out branch does not use it.
    pub base: Option<&'g str>,
    /// The branch to work on, whatever a planner says: one that exists is
    /// continued and a new name is created. `None` leaves it to the plan, and
    /// without one there the run stays on the checked-out branch.
    pub branch: Option<&'g str>,
}

/// Starts a new run for `goal` in the repository that contains `cwd`.
pub fn start<'a>(
    config: &'a Config,
    cwd: &Path,
    goal: &str,
    env: Env<'a>,
) -> Result<Finished, RunError> {
    let new = NewRun {
        goal,
        plan: None,
        base: None,
        branch: None,
    };
    start_with(config, cwd, new, env)
}

/// Starts a new run as `new` describes.
pub fn start_with<'a>(
    config: &'a Config,
    cwd: &Path,
    new: NewRun<'_>,
    env: Env<'a>,
) -> Result<Finished, RunError> {
    start_with_profile(config, cwd, new, None, env)
}

/// Starts a new run as `new` describes, with `profile`'s chains for this run
/// only when one is named.
pub fn start_with_profile<'a>(
    config: &'a Config,
    cwd: &Path,
    new: NewRun<'_>,
    profile: Option<&str>,
    env: Env<'a>,
) -> Result<Finished, RunError> {
    let (main, is_git) = env.git.workspace(cwd)?;
    if is_git {
        env.git.preflight(&main)?;
    }
    let run_roles = profile_roles(config, profile)?;
    let roles = chains(config, run_roles.as_ref());
    let probes = probe_lanes(config, roles, env.runner)?;
    let created = if is_git {
        create_git_run(&env, config.run.worktree, main, cwd, &new)?
    } else {
        create_plain_run(&env, main, new.goal)?
    };
    let mut state = created.state;
    state.run_roles = run_roles;
    state.run_profile = profile.map(str::to_string);
    state.cost_allowance_micros = config.run.max_cost_usd.and_then(config::usd_micros);
    let mut machine = Machine::new(
        config,
        env,
        created.dir,
        created.lock,
        state,
        probes,
        None,
        created.git,
        created.folder_lock,
    );
    machine.note_run();
    if let Some(reason) = created.moved {
        let branch = machine.state.branch.clone();
        machine.note(LogEntry::Policy(PolicyEvent::OwnBranch { branch, reason }));
    }
    machine.begin(new.plan)?;
    machine.finish()
}

/// A new run's directory and lock, its state, and the git that serves it.
struct CreatedRun {
    dir: RunDir,
    lock: Lock,
    state: State,
    git: Git,
    /// Keeps a second run out of the folder or checkout this one works in.
    folder_lock: Option<Lock>,
    /// Why the run has a branch of its own although it did not ask for one.
    moved: Option<String>,
}

fn create_git_run(
    env: &Env<'_>,
    always_own: bool,
    main: PathBuf,
    cwd: &Path,
    new: &NewRun<'_>,
) -> Result<CreatedRun, RunError> {
    let now = (env.clock)();
    let run_id = crate::store::run_id(now, env.pid);
    env.git.ensure_excluded(&main)?;
    let branch = place::wanted_branch(env.git, always_own, &main, new)?;
    let place = place::choose(env, always_own, (&main, cwd), &run_id, branch, new.base)?;
    let dir = RunDir::create(&main, &run_id)?;
    let lock = Lock::acquire(&dir)?;
    let mut state = new_state(&run_id, new.goal, now, main, place.folder, place.branch);
    state.in_place = place.in_place;
    state.branch_given = new.branch.is_some();
    Ok(CreatedRun {
        dir,
        lock,
        state,
        git: env.git.clone(),
        folder_lock: Some(place.lock),
        moved: place.moved,
    })
}

fn create_plain_run(env: &Env<'_>, main: PathBuf, goal: &str) -> Result<CreatedRun, RunError> {
    let now = (env.clock)();
    let run_id = crate::store::run_id(now, env.pid);
    let (shadow, folder_lock) = prepare_plain(env, &main)?;
    let branch = format!("onerig/{run_id}");
    let start = shadow.commit_on(&branch, &format!("before run {run_id}"))?;
    let dir = RunDir::create(&main, &run_id)?;
    let lock = Lock::acquire(&dir)?;
    let mut state = new_state(&run_id, goal, now, main.clone(), main, String::new());
    state.shadow_branch = branch;
    state.shadow_start = start;
    Ok(CreatedRun {
        dir,
        lock,
        state,
        git: shadow.git,
        folder_lock: Some(folder_lock),
        moved: None,
    })
}

/// Refuses the wrong place, opens and locks the history, checks its size, and
/// stages the folder before the run directory exists.
fn prepare_plain(env: &Env<'_>, main: &Path) -> Result<(Shadow, Lock), RunError> {
    crate::shadow::refuse_wrong_place(main, std::env::home_dir().as_deref())?;
    let shadow = Shadow::open(env.data_home, main)?;
    let lock = shadow.lock()?;
    shadow.check_size(MAX_FILES, MAX_BYTES)?;
    shadow.stage()?;
    Ok((shadow, lock))
}

/// Continues the given run, or the latest one that has not finished.
pub fn resume<'a>(
    config: &'a Config,
    cwd: &Path,
    run_id: Option<&str>,
    env: Env<'a>,
) -> Result<Finished, RunError> {
    let (dir, lock, mut state) = open_run(env.git, cwd, run_id)?;
    restore_worktree(env.git, &mut state)?;
    let (git, folder_lock) = resume_git(&env, &mut state)?;
    check_run_roles(&state, config)?;
    let roles = chains(config, state.run_roles.as_ref());
    let probes = probe_lanes(config, roles, env.runner)?;
    let plan = state.task_index.map(|_| dir.read_plan()).transpose()?;
    prepare_resume(&mut state, config);
    let mut machine = Machine::new(
        config,
        env,
        dir,
        lock,
        state,
        probes,
        plan,
        git,
        folder_lock,
    );
    machine.note_run();
    machine.note_plan();
    machine.note(LogEntry::State(StateEvent::Phase {
        phase: machine.state.phase,
    }));
    machine.save()?;
    machine.finish()
}

/// A run whose worktree directory was deleted (a manual cleanup, a moved data
/// home) gets it back before anything runs in it: the run's branch is checked
/// out again when it still exists, else created at the current task's base.
fn restore_worktree(git: &Git, state: &mut State) -> Result<(), RunError> {
    if !state.shadow_branch.is_empty() || state.worktree.is_dir() {
        return Ok(());
    }
    let base = state
        .task_base
        .clone()
        .or_else(|| state.base_commit.clone())
        .unwrap_or_else(|| "HEAD".to_string());
    git.restore_run_worktree(&state.repo, &state.worktree, &state.branch, &base)?;
    state.worktree_ready = false;
    Ok(())
}

/// A plain run reopens its shadow history and takes the folder lock again; a
/// git run keeps using the repository's git and takes its checkout again.
fn resume_git(env: &Env<'_>, state: &mut State) -> Result<(Git, Option<Lock>), RunError> {
    if state.in_place {
        let lock = place::reopen(env.git, state)?;
        return Ok((env.git.clone(), Some(lock)));
    }
    if state.shadow_branch.is_empty() {
        let lock = match place::lock_checkout(env.git, &state.worktree) {
            // A plain folder from before the shadow history, or a worktree git
            // no longer knows: the run itself pauses with what git says.
            Err(RunError::Git(_)) => None,
            other => Some(other?),
        };
        if lock.is_some() {
            env.git.refuse_tracked_handover_paths(&state.worktree)?;
        }
        return Ok((env.git.clone(), lock));
    }
    let shadow = Shadow::open(env.data_home, &state.worktree)?;
    let lock = shadow.lock()?;
    Ok((shadow.git, Some(lock)))
}

/// Finds the run, takes its lock and reads its state.
fn open_run(
    git: &Git,
    cwd: &Path,
    run_id: Option<&str>,
) -> Result<(RunDir, Lock, State), RunError> {
    let (main, _) = git.workspace(cwd)?;
    let run_id = given_or_latest(&main, run_id)?;
    let dir = RunDir::open(&main, &run_id)?;
    let lock = Lock::acquire(&dir)?;
    let state = dir.read_state()?;
    if exit_of(state.phase).is_some_and(|exit| exit != Exit::Paused) {
        return Err(RunError::AlreadyFinished(run_id));
    }
    Ok((dir, lock, state))
}

fn given_or_latest(main: &Path, run_id: Option<&str>) -> Result<String, RunError> {
    match run_id {
        Some(id) => Ok(id.to_string()),
        None => crate::store::latest_resumable(main)?.ok_or(RunError::NothingToResume),
    }
}

fn new_state(
    run_id: &str,
    goal: &str,
    now: u64,
    repo: PathBuf,
    worktree: PathBuf,
    branch: String,
) -> State {
    State {
        v: STATE_VERSION,
        run_id: run_id.to_string(),
        goal: goal.to_string(),
        updated_at: now,
        repo,
        worktree,
        branch,
        in_place: false,
        branch_given: false,
        shadow_branch: String::new(),
        shadow_start: String::new(),
        phase: Phase::Planning,
        paused: None,
        task_index: None,
        task_base: None,
        task_head: None,
        attempt: None,
        attempts_used: 0,
        lane: None,
        unknown_streak: 0,
        skipped: Vec::new(),
        last_end: None,
        approved: false,
        issues: Vec::new(),
        last_output_tail: String::new(),
        revised_diff: None,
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

/// A run found in a working phase had no live process: it was interrupted.
fn prepare_resume(state: &mut State, config: &Config) {
    let paused = state.paused.take();
    if let Some(paused) = &paused
        && paused.reason == PauseReason::CostLimit
    {
        // Each resume after a cost pause grants one more budget of the same size.
        state.cost_allowance_micros = match config.run.max_cost_usd.and_then(config::usd_micros) {
            Some(max) => Some(state.cost_allowance_micros.unwrap_or(0).saturating_add(max)),
            None => None,
        };
    }
    let resume_phase = match paused {
        Some(paused) if state.phase == Phase::Paused => paused.resume_phase,
        _ => {
            if state.phase == Phase::Executing {
                state.last_end = Some(LastEnd::Interrupted);
            }
            state.phase
        }
    };
    state.phase = resume_phase;
    state
        .lanes
        .values_mut()
        .for_each(|mark| *mark = LaneMark::default());
    state.skipped.clear();
    state.unknown_streak = 0;
    state.attempts_used = 0;
}

/// The chains a run uses: the ones it kept from a profile, else `[roles]`.
fn chains<'c>(config: &'c Config, run_roles: Option<&'c Roles>) -> &'c Roles {
    run_roles.unwrap_or(&config.roles)
}

/// The chains a named profile gives, checked against the lanes; `None` when
/// no profile was asked for.
fn profile_roles(config: &Config, profile: Option<&str>) -> Result<Option<Roles>, RunError> {
    let Some(name) = profile else {
        return Ok(None);
    };
    let profile = config
        .profiles
        .get(name)
        .cloned()
        .ok_or_else(|| RunError::MissingProfile(name.to_string()))?;
    let roles = profile.roles;
    let mut checked = config.clone();
    checked.roles = roles.clone();
    config::check_profiles(&checked)?;
    Ok(Some(roles))
}

/// A run that kept its own chains refuses to resume when a lane it names is
/// gone from the configuration.
fn check_run_roles(state: &State, config: &Config) -> Result<(), RunError> {
    let Some(roles) = &state.run_roles else {
        return Ok(());
    };
    for lane in roles
        .planner
        .iter()
        .chain(&roles.reviewer)
        .chain(&roles.worker)
    {
        if !config.lanes.contains_key(lane) {
            return Err(RunError::MissingRunLane { lane: lane.clone() });
        }
    }
    Ok(())
}

/// At least one planner lane and one reviewer lane must pass preflight; a
/// worker lane that fails its probe is only unavailable. Manual and off lanes
/// are never probed.
fn probe_lanes(
    config: &Config,
    roles: &Roles,
    runner: &mut dyn Runner,
) -> Result<Probes, RunError> {
    let mut probes = Probes::default();
    let mut seen = HashSet::new();
    for name in roles
        .planner
        .iter()
        .chain(&roles.reviewer)
        .chain(&roles.worker)
    {
        if !seen.insert(name.clone()) {
            continue;
        }
        let lane = &config.lanes[name];
        if lane.is_off() || lane.is_manual() {
            continue;
        }
        let result = runner.preflight(name);
        if let Err(error) = &result {
            probes.failed.insert(name.clone(), error.to_string());
        }
        probes.results.push((name.clone(), result));
    }
    require_usable_role(&roles.planner, &probes)?;
    require_usable_role(&roles.reviewer, &probes)?;
    Ok(probes)
}

fn require_usable_role(lanes: &[String], probes: &Probes) -> Result<(), RunError> {
    if lanes.iter().any(|name| !probes.failed.contains_key(name)) {
        return Ok(());
    }
    let first = &lanes[0];
    let message = probes
        .failed
        .get(first)
        .cloned()
        .unwrap_or_else(|| "no usable lane".to_string());
    Err(RunError::Probe {
        lane: first.clone(),
        message,
    })
}

#[derive(Default)]
struct Probes {
    results: Vec<(String, Result<crate::runner::Probe, ProbeError>)>,
    /// Worker lanes whose probe failed, with the message.
    failed: BTreeMap<String, String>,
}

/// Appends records to the run log and passes them to the sink. A write error
/// is kept and reported when the current step ends.
struct Log<'a> {
    dir: RunDir,
    sink: &'a mut dyn FnMut(&LogRecord),
    clock: &'a dyn Fn() -> u64,
    error: Option<StoreError>,
}

impl Log<'_> {
    fn record(
        &mut self,
        task: Option<usize>,
        attempt: Option<u32>,
        lane: Option<&str>,
        entry: LogEntry,
    ) {
        let record = LogRecord {
            ts: (self.clock)(),
            task,
            attempt,
            lane: lane.map(str::to_string),
            entry,
        };
        if let Err(error) = self.dir.append_log(&record) {
            self.error.get_or_insert(error);
        }
        (self.sink)(&record);
    }
}

/// The answer of a planner or reviewer job.
enum Asked<T> {
    Answer(T),
    Pause(PauseReason, String, Option<u64>),
    Failed(String),
    Stopped,
}

/// Why a planner or reviewer answer cannot be used.
enum Unusable {
    Pause(PauseReason, String, Option<u64>),
    Retry(String),
    /// The prompt no longer fits: the next lane, without a second try here.
    NextLane(String),
}

fn classify<T>(
    outcome: Outcome,
    parse: fn(&serde_json::Value) -> Result<T, FormatError>,
) -> Result<T, Unusable> {
    match outcome {
        Outcome::Failed {
            kind,
            message,
            reset_at,
        } => Err(unusable(kind, message, reset_at)),
        Outcome::Done {
            structured: Some(value),
            ..
        } => parse(&value).map_err(|error| Unusable::Retry(error.to_string())),
        Outcome::Done {
            structured: None, ..
        } => Err(Unusable::Retry(
            "the answer had no structured result".to_string(),
        )),
    }
}

/// What a failed planner or reviewer job means for the run.
fn unusable(kind: FailureKind, message: String, reset_at: Option<u64>) -> Unusable {
    match kind {
        FailureKind::Quota => Unusable::Pause(PauseReason::Quota, message, reset_at),
        FailureKind::Auth => Unusable::Pause(PauseReason::Auth, message, None),
        FailureKind::ContextOverflow => Unusable::NextLane(message),
        FailureKind::Timeout | FailureKind::Unknown => Unusable::Retry(message),
    }
}

struct Machine<'a> {
    config: &'a Config,
    git: Git,
    runner: &'a mut dyn Runner,
    stop: &'a Halt,
    clock: &'a dyn Fn() -> u64,
    log: Log<'a>,
    /// Held for the whole run; records the running harness's process group.
    lock: Lock,
    /// Held for the whole run of a plain folder or a checkout; stops a second
    /// run, undo or rewind there.
    folder_lock: Option<Lock>,
    probes: Probes,
    plan: Option<Plan>,
    state: State,
    /// The text the last job sent, kept for a stop that discards its outcome.
    job_text: String,
    /// The tool calls the last job reported, for the next hand-over.
    job_steps: Vec<Step>,
    /// Whether the last job reported any text or tool event.
    job_had_output: bool,
    /// When the job now running started, for the usage line's seconds.
    job_started: Option<std::time::Instant>,
    /// One line per earlier task of the run, updated when a task commits.
    earlier: Vec<String>,
    /// The project memory as this run's process read it, once.
    memory: Option<memory::WorkerMemory>,
    /// Where the quota store lives, `<data home>/onerig/quota.json`.
    data_home: PathBuf,
}

/// The run's earlier tasks, read once from the log when the machine starts or
/// resumes; none before the second task or without a plan.
fn earlier_lines(git: &Git, state: &State, plan: Option<&Plan>, dir: &RunDir) -> Vec<String> {
    let Some(plan) = plan else {
        return Vec::new();
    };
    handover::earlier_tasks(git, state, plan, || dir.read_log().unwrap_or_default())
}

impl<'a> Machine<'a> {
    // The machine needs every piece of the run's world; grouping them would
    // only move the same list into a struct.
    #[allow(clippy::too_many_arguments)]
    fn new(
        config: &'a Config,
        env: Env<'a>,
        dir: RunDir,
        lock: Lock,
        state: State,
        probes: Probes,
        plan: Option<Plan>,
        git: Git,
        folder_lock: Option<Lock>,
    ) -> Machine<'a> {
        let earlier = earlier_lines(&git, &state, plan.as_ref(), &dir);
        let memory = memory::for_worker(&config.memory, &state.repo, || {
            dir.read_log().unwrap_or_default()
        });
        let mut machine = Machine {
            config,
            git,
            runner: env.runner,
            stop: env.stop,
            clock: env.clock,
            log: Log {
                dir,
                sink: env.sink,
                clock: env.clock,
                error: None,
            },
            lock,
            folder_lock,
            probes,
            plan,
            state,
            job_text: String::new(),
            job_steps: Vec::new(),
            job_had_output: false,
            job_started: None,
            earlier,
            memory,
            data_home: env.data_home.to_path_buf(),
        };
        machine.log_probes();
        machine
    }

    fn log_probes(&mut self) {
        let results = std::mem::take(&mut self.probes.results);
        for (lane, result) in results {
            let (ok, message) = match result {
                Ok(probe) => (true, probe.version),
                Err(error) => (false, error.to_string()),
            };
            self.note(LogEntry::Policy(PolicyEvent::Probe { lane, ok, message }));
        }
    }

    fn finish(mut self) -> Result<Finished, RunError> {
        let exit = self.drive()?;
        Ok(Finished {
            exit,
            run_id: self.state.run_id.clone(),
            state: self.state,
        })
    }

    fn drive(&mut self) -> Result<Exit, RunError> {
        let _awake = crate::awake::hold();
        loop {
            if let Some(exit) = exit_of(self.state.phase) {
                if exit != Exit::Paused {
                    self.clean_worktree()?;
                }
                return Ok(exit);
            }
            if self.stop.is_set() {
                self.pause_interrupted()?;
                continue;
            }
            self.step()?;
            if let Some(error) = self.log.error.take() {
                return Err(error.into());
            }
        }
    }

    fn step(&mut self) -> Result<(), RunError> {
        match self.state.phase {
            Phase::Planning => self.plan(),
            Phase::Executing => self.execute(),
            Phase::Reviewing => self.review(),
            Phase::Paused | Phase::Done | Phase::Failed => Ok(()),
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// The memory part of the planner's prompt, read from the main folder.
    fn memory_text(&self) -> Option<String> {
        self.config
            .memory
            .read
            .then(|| memory::for_prompt(&self.state.repo))
            .flatten()
    }

    /// The chains this run uses: its own from `--profile`, else `[roles]`.
    fn roles(&self) -> &Roles {
        chains(self.config, self.state.run_roles.as_ref())
    }

    fn note(&mut self, entry: LogEntry) {
        let lane = self.state.lane.clone();
        self.log.record(
            self.state.task_index,
            self.state.attempt,
            lane.as_deref(),
            entry,
        );
    }

    fn note_run(&mut self) {
        let state = &self.state;
        let entry = LogEntry::State(StateEvent::Run {
            run_id: state.run_id.clone(),
            goal: state.goal.clone(),
            branch: state.branch.clone(),
        });
        self.note(entry);
    }

    /// Nothing before the plan exists.
    fn note_plan(&mut self) {
        let Some(plan) = &self.plan else {
            return;
        };
        let titles: Vec<String> = plan.tasks.iter().map(|task| task.title.clone()).collect();
        self.note(LogEntry::State(StateEvent::Plan {
            tasks: titles.len(),
            titles,
        }));
    }

    fn set_phase(&mut self, phase: Phase) {
        self.state.phase = phase;
        self.note(LogEntry::State(StateEvent::Phase { phase }));
    }

    fn save(&mut self) -> Result<(), RunError> {
        self.state.updated_at = self.now();
        self.log.dir.write_state(&self.state)?;
        Ok(())
    }

    fn known_cost_micros(&self) -> u64 {
        self.usage_sum(|usage| usage.cost_micros)
    }

    fn unpriced_jobs(&self) -> u64 {
        self.usage_sum(|usage| usage.unpriced)
    }

    /// One figure of every role's and lane's usage, added up without overflow.
    fn usage_sum(&self, figure: fn(&store::UsageTotals) -> u64) -> u64 {
        self.state
            .usage
            .values()
            .map(figure)
            .fold(0, u64::saturating_add)
    }

    /// Pauses when the run's known cost has reached its allowance; `false`
    /// when it did, so the caller returns.
    fn brake(&mut self, resume_phase: Phase) -> Result<bool, RunError> {
        let Some(max) = self.config.run.max_cost_usd else {
            return Ok(true);
        };
        let Some(max_micros) = config::usd_micros(max) else {
            return Ok(true);
        };
        let allowance = *self.state.cost_allowance_micros.get_or_insert(max_micros);
        let known = self.known_cost_micros();
        if known < allowance {
            return Ok(true);
        }
        let mut message = format!(
            "the run's known cost {} reached its allowance of {} (max_cost_usd); `onerig resume` \
             allows another {}",
            money(known),
            money(allowance),
            money(max_micros)
        );
        let unpriced = self.unpriced_jobs();
        if unpriced > 0 {
            let noun = if unpriced == 1 { "job" } else { "jobs" };
            message.push_str(&format!("; {unpriced} {noun} unpriced"));
        }
        self.pause(PauseReason::CostLimit, resume_phase, message, None)?;
        Ok(false)
    }

    fn task(&self) -> Option<&Task> {
        let index = self.state.task_index?;
        self.plan.as_ref()?.tasks.get(index.checked_sub(1)?)
    }

    /// The branch the run commits to: the git branch, else the shadow branch.
    fn tracked_branch(&self) -> Option<&str> {
        if !self.state.branch.is_empty() {
            Some(&self.state.branch)
        } else if !self.state.shadow_branch.is_empty() {
            Some(&self.state.shadow_branch)
        } else {
            None
        }
    }

    // ---- planning

    fn plan(&mut self) -> Result<(), RunError> {
        if !self.brake(Phase::Planning)? {
            return Ok(());
        }
        let lanes = self.roles().planner.clone();
        let memory = self.memory_text();
        let prompt = prompt::planner_prompt(&self.state.goal, memory.as_deref());
        match self.ask(&lanes, Role::Planner, &prompt, PLAN_SCHEMA, parse_plan)? {
            Asked::Answer(plan) => self.accept_plan(plan),
            Asked::Pause(reason, message, until) => {
                self.pause(reason, Phase::Planning, message, until)
            }
            Asked::Failed(problem) => self.fail(format!("the planner failed twice: {problem}")),
            Asked::Stopped => Ok(()),
        }
    }

    /// A new run plans first, or starts from a plan the owner approved.
    fn begin(&mut self, plan: Option<Plan>) -> Result<(), RunError> {
        let Some(plan) = plan else {
            self.note(LogEntry::State(StateEvent::Phase {
                phase: Phase::Planning,
            }));
            return self.save();
        };
        self.accept_plan(plan)
    }

    fn accept_plan(&mut self, mut plan: Plan) -> Result<(), RunError> {
        if self.state.branch_given {
            plan.branch = None;
        }
        self.log.dir.write_plan(&plan)?;
        self.plan = Some(plan);
        self.note_plan();
        self.start_task(1)
    }

    fn start_task(&mut self, index: usize) -> Result<(), RunError> {
        let state = &mut self.state;
        state.task_index = Some(index);
        state.task_base = None;
        state.task_head = None;
        state.attempt = None;
        state.attempts_used = 0;
        // Clearing the lane also restarts the Unknown streak at the next attempt.
        state.lane = None;
        state.skipped.clear();
        state.issues.clear();
        state.revised_diff = None;
        state.last_output_tail.clear();
        state.last_steps.clear();
        state.session = None;
        state.last_worker_session = None;
        state.last_end = None;
        state.approved = false;
        handover::remove_file_if_present(&self.log.dir.last_output_path())?;
        handover::remove_file_if_present(&self.log.dir.last_check_path())?;
        handover::clear(&self.state.worktree)?;
        self.set_phase(Phase::Executing);
        self.save()
    }

    /// Runs a planner or reviewer job across `lanes` in fail-over order.
    fn ask<T>(
        &mut self,
        lanes: &[String],
        role: Role,
        prompt: &str,
        schema: &'static str,
        parse: fn(&serde_json::Value) -> Result<T, FormatError>,
    ) -> Result<Asked<T>, RunError> {
        let mut last_pause = None;
        let mut last_failed = None;
        for lane in lanes {
            if !self.role_lane_usable(lane) {
                continue;
            }
            if let Some(spent) = self.budget_spent(lane) {
                last_pause = Some((
                    PauseReason::Quota,
                    format!("lane {lane}: {}", spent.reason),
                    spent.until,
                ));
                continue;
            }
            match self.ask_one(lane, role, prompt, schema, parse)? {
                Asked::Answer(answer) => return Ok(Asked::Answer(answer)),
                Asked::Stopped => return Ok(Asked::Stopped),
                Asked::Pause(reason, message, until) => {
                    self.record_role_pause(lane, reason, until);
                    last_pause = Some((reason, message, until));
                }
                Asked::Failed(problem) => last_failed = Some(problem),
            }
        }
        Ok(finish_unanswered(last_pause, last_failed))
    }

    fn record_role_pause(&mut self, lane: &str, reason: PauseReason, until: Option<u64>) {
        if reason == PauseReason::Quota {
            self.mark_exhausted(lane, until);
        }
    }

    /// Why the lane's own budget keeps it from starting a job. It is asked for
    /// each time and never stored as a mark, so a budget the owner raises counts
    /// at once.
    fn budget_spent(&self, lane: &str) -> Option<policy::Blocked> {
        let config_lane = self.config.lanes.get(lane)?;
        crate::budget::blocked(&self.data_home, lane, config_lane, self.now())
    }

    fn role_lane_usable(&self, lane: &str) -> bool {
        if self.probes.failed.contains_key(lane) {
            return false;
        }
        let now = self.now();
        !self
            .state
            .lanes
            .get(lane)
            .copied()
            .is_some_and(|mark| policy::is_exhausted(mark, now))
    }

    /// Runs a planner or reviewer job on one lane, retried once.
    fn ask_one<T>(
        &mut self,
        lane: &str,
        role: Role,
        prompt: &str,
        schema: &'static str,
        parse: fn(&serde_json::Value) -> Result<T, FormatError>,
    ) -> Result<Asked<T>, RunError> {
        let mut problem = String::new();
        for _ in 0..ASK_TRIES {
            let Some((outcome, _)) =
                self.job(lane, role, prompt.to_string(), Some(schema), None)?
            else {
                return Ok(Asked::Stopped);
            };
            match classify(outcome, parse) {
                Ok(answer) => return Ok(Asked::Answer(answer)),
                Err(Unusable::Pause(reason, message, until)) => {
                    return Ok(Asked::Pause(reason, message, until));
                }
                Err(Unusable::NextLane(message)) => return Ok(Asked::Failed(message)),
                Err(Unusable::Retry(message)) => problem = message,
            }
        }
        Ok(Asked::Failed(problem))
    }

    /// Writes the windows a job reported into its lane's pool, after the job.
    /// A store that cannot be written only loses the report.
    fn record_quota(&mut self, lane: &str, events: &[QuotaEvent]) {
        if events.is_empty() {
            return;
        }
        let Some(config_lane) = self.config.lanes.get(lane) else {
            return;
        };
        let pool = crate::quota::pool_key(config_lane);
        let seen_at = self.now();
        let _ = crate::quota::record(&self.data_home, &pool, events, seen_at);
    }

    /// Adds one job's usage to its lane and writes the one `JobUsage` entry.
    fn record_job_usage(
        &mut self,
        lane: &str,
        role: Role,
        reported: Usage,
        previous: Option<Usage>,
    ) -> Result<(), RunError> {
        let counted = previous.map_or(reported, |previous| session_difference(reported, previous));
        let price = self
            .config
            .lanes
            .get(lane)
            .and_then(|lane| lane.price.as_ref());
        let cost = config::job_cost(Some(&counted), price);
        self.state
            .usage
            .entry(lane.to_string())
            .or_default()
            .add_job(&counted, cost);
        let (task, attempt) = (self.state.task_index, self.state.attempt);
        self.log.record(
            task,
            attempt,
            Some(lane),
            LogEntry::State(StateEvent::JobUsage {
                lane: lane.to_string(),
                role,
                usage: counted,
                cost_micros: cost,
                elapsed_ms: self.job_started.map(|started| {
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
                }),
            }),
        );
        self.save()
    }

    /// Runs one job. `None` means the stop flag was set: the outcome is
    /// discarded and the caller returns so the loop can pause.
    fn job(
        &mut self,
        lane: &str,
        role: Role,
        prompt: String,
        schema: Option<&'static str>,
        resume: Option<String>,
    ) -> Result<Option<(Outcome, String)>, RunError> {
        self.state.job_seq += 1;
        self.job_started = Some(std::time::Instant::now());
        self.save()?;
        let persist = role == Role::Worker
            && self.config.run.resume_sessions
            && !self.state.branch.is_empty();
        let job = Job {
            role,
            prompt,
            cwd: self.state.worktree.clone(),
            run_dir: self.log.dir.path().to_path_buf(),
            raw_log: self.log.dir.raw_log_path(self.state.job_seq),
            schema,
            resume,
            persist,
            yolo: false,
        };
        let (task, attempt) = (self.state.task_index, self.state.attempt);
        let mut events = JobEvents::default();
        let previous = job.resume.as_deref().and_then(|id| {
            self.state
                .session
                .as_ref()
                .filter(|stored| stored.id == id)
                .map(|stored| stored.usage)
        });
        let log = &mut self.log;
        let (lock, folder_lock) = (&mut self.lock, &mut self.folder_lock);
        let outcome = self.runner.run(
            lane,
            &job,
            &mut |pgid| {
                record_group(lock, folder_lock, Some(pgid));
            },
            &mut |event| {
                let is_usage = matches!(&event, HarnessEvent::Usage(_));
                events.take(&event, role == Role::Worker);
                // Usage is counted from the `JobUsage` entry, not event by event.
                if !is_usage {
                    log.record(task, attempt, Some(lane), LogEntry::Harness(event));
                }
            },
        );
        record_group(&mut self.lock, &mut self.folder_lock, None);
        self.record_quota(lane, &events.quotas);
        self.record_job_usage(lane, role, events.usage, previous)?;
        let text = events.texts.join("\n");
        self.job_text = text.clone();
        self.job_steps = events.steps;
        self.job_had_output = events.had_output;
        self.keep_session(lane, events.session, events.usage, previous)?;
        if self.stop.is_set() {
            return Ok(None);
        }
        self.log.record(
            task,
            attempt,
            Some(lane),
            LogEntry::Outcome(outcome.clone()),
        );
        Ok(Some((outcome, text)))
    }

    /// Stores the session a job reported, or its usage when it was resumed.
    fn keep_session(
        &mut self,
        lane: &str,
        session: Option<String>,
        usage: Usage,
        previous: Option<Usage>,
    ) -> Result<(), RunError> {
        if let Some(id) = session {
            let account = self
                .config
                .lanes
                .get(lane)
                .and_then(|lane| lane.account.clone());
            // copass reads this one back by its id, so a pause must not lose
            // it even though the resumable session is cleared there.
            self.state.last_worker_session = Some(WorkerSession {
                lane: lane.to_string(),
                account: account.clone(),
                id: id.clone(),
            });
            self.state.session = Some(TaskSession {
                lane: lane.to_string(),
                id,
                account,
                usage,
            });
            self.save()?;
        } else if previous.is_some()
            && let Some(stored) = self.state.session.as_mut()
            && stored.lane == lane
        {
            stored.usage = usage;
            self.save()?;
        }
        Ok(())
    }

    // ---- ending

    fn fail(&mut self, message: String) -> Result<(), RunError> {
        self.set_phase(Phase::Failed);
        self.note(LogEntry::State(StateEvent::Failed { message }));
        self.save()
    }

    fn pause_interrupted(&mut self) -> Result<(), RunError> {
        let phase = self.state.phase;
        if phase == Phase::Executing {
            self.state.last_end = Some(LastEnd::Interrupted);
        }
        let message = "stopped by the user or a signal".to_string();
        self.pause(PauseReason::Interrupted, phase, message, None)
    }

    /// When the next step is a worker attempt, the hand-over it would get is
    /// written first, so a person can continue by hand.
    fn pause(
        &mut self,
        reason: PauseReason,
        resume_phase: Phase,
        mut message: String,
        until: Option<u64>,
    ) -> Result<(), RunError> {
        if resume_phase == Phase::Executing {
            // The hand-over lets a person change the worktree; a resumed
            // session would not know what it did.
            self.state.session = None;
        }
        if resume_phase == Phase::Executing && self.write_pause_handover()? {
            message.push_str(&format!(
                "\nBy hand: cd {}, then tell any agent: Read .onerig/handover.md and follow its \
                 Instruction section.\nAfterwards: onerig resume {}",
                self.state.worktree.display(),
                self.state.run_id
            ));
        }
        self.state.phase = Phase::Paused;
        // A pause is the owner's turn: whatever diff was last reviewed can be
        // edited before the next review, so the stuck check starts over.
        self.state.revised_diff = None;
        self.state.paused = Some(Paused {
            reason,
            resume_phase,
            message: message.clone(),
            until,
        });
        self.note(LogEntry::State(StateEvent::Paused { reason, message }));
        self.save()
    }

    /// False when there is no task yet, or git cannot give the diff.
    fn write_pause_handover(&mut self) -> Result<bool, RunError> {
        let next = self.state.attempt.unwrap_or(0) + 1;
        match self.worker_handover(next, true, false) {
            Ok(handover) => self.write_handover(next, &handover).map(|()| true),
            Err(_) => Ok(false),
        }
    }

    /// Appends the run's entry when it ends `done`; a failure is only reported.
    fn append_memory(&mut self) {
        if !self.config.memory.record_runs {
            return;
        }
        let Some(plan) = self.plan.as_ref() else {
            return;
        };
        let records = self.log.dir.read_log().unwrap_or_default();
        let entry = memory::run_entry(&self.git, &self.state, plan, &records, self.now());
        if let Err(error) = memory::append(&self.state.repo, &entry) {
            let message = format!("cannot append to the project memory: {error}");
            self.note(LogEntry::Policy(PolicyEvent::Memory { message }));
        }
    }
}

/// What one job's events leave for the run.
#[derive(Default)]
struct JobEvents {
    texts: Vec<String>,
    steps: Vec<Step>,
    session: Option<String>,
    had_output: bool,
    usage: Usage,
    quotas: Vec<QuotaEvent>,
}

impl JobEvents {
    /// Keeps what one event adds to the job's record.
    fn take(&mut self, event: &HarnessEvent, worker: bool) {
        match event {
            HarnessEvent::Text { text } => {
                self.had_output = true;
                self.texts.push(text.clone());
            }
            HarnessEvent::Tool { name, detail } => self.step(name, detail),
            HarnessEvent::Blocked { command } => self.step("blocked", command),
            HarnessEvent::Session { id } if worker => self.session = Some(id.clone()),
            HarnessEvent::Usage(reported) => self.usage.add(*reported),
            HarnessEvent::Quota(reported) => self.quotas.push(reported.clone()),
            _ => {}
        }
    }

    /// Records one tool call or blocked command.
    fn step(&mut self, name: &str, detail: &str) {
        self.had_output = true;
        self.steps.push(Step {
            name: name.to_string(),
            detail: detail.to_string(),
        });
    }
}

/// Names the running child's process group in the run's lock and in its
/// checkout's or folder's, so that neither this run nor another one starts
/// beside a child that outlived onerig. A lock that cannot be updated only
/// weakens that check, so the job goes on.
fn record_group(run: &mut Lock, place: &mut Option<Lock>, pgid: Option<i32>) {
    let _ = run.set_pgid(pgid);
    if let Some(place) = place {
        let _ = place.set_pgid(pgid);
    }
}

fn finish_unanswered<T>(
    last_pause: Option<(PauseReason, String, Option<u64>)>,
    last_failed: Option<String>,
) -> Asked<T> {
    match last_pause {
        Some((reason, message, until)) => Asked::Pause(reason, message, until),
        None => Asked::Failed(last_failed.unwrap_or_else(|| "no usable lane".to_string())),
    }
}

/// A resumed job may report its session's running total. When none of its
/// token kinds is smaller than the session's last figure, the difference is
/// this job's usage; otherwise the figures were per job and count as they are.
pub(crate) fn session_difference(reported: Usage, previous: Usage) -> Usage {
    let tokens_not_smaller = reported.input >= previous.input
        && reported.output >= previous.output
        && reported.cache_read >= previous.cache_read
        && reported.cache_write >= previous.cache_write;
    let cost_micros = match (reported.cost_micros, previous.cost_micros) {
        (Some(theirs), Some(theirs_before)) if theirs < theirs_before => return reported,
        (Some(theirs), Some(theirs_before)) => Some(theirs - theirs_before),
        (Some(theirs), None) => Some(theirs),
        (None, _) => None,
    };
    if !tokens_not_smaller {
        return reported;
    }
    Usage {
        input: reported.input - previous.input,
        output: reported.output - previous.output,
        cache_read: reported.cache_read - previous.cache_read,
        cache_write: reported.cache_write - previous.cache_write,
        cost_micros,
    }
}

/// The phases a run stops in; the others are working phases.
fn exit_of(phase: Phase) -> Option<Exit> {
    match phase {
        Phase::Paused => Some(Exit::Paused),
        Phase::Done => Some(Exit::Done),
        Phase::Failed => Some(Exit::Failed),
        Phase::Planning | Phase::Executing | Phase::Reviewing => None,
    }
}

mod check;
mod execute;
mod place;
mod review;
mod shell;
#[cfg(test)]
mod tests;
mod worktree;
