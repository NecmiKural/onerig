//! The `onerig` command: no subcommand opens the interactive chat screen,
//! `run` starts a one-shot run, `resume` continues one, `doctor` checks lanes.

mod attachments;
mod chat;
mod clean;
mod clipboard;
mod doctor;
mod gateway_cmd;
mod harness_update;
mod lanes;
mod lead_screen;
mod mcp_cmd;
mod plain;
mod raw;
mod remote;
mod search;
mod tui;
mod update;

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use onerig_core::config::{self, Config, ConfigError};
use onerig_core::halt::Halt;
use onerig_core::projects::Projects;
use onerig_core::run::{self, Exit, Finished};
use onerig_core::session::{SessionDir, hidden_note, without_hidden};
use onerig_core::store::LogRecord;
use onerig_core::worktree::{Git, env_data_home};

/// One rig for every agent harness: Claude Code plans and reviews, cheaper
/// harnesses do the work.
#[derive(Parser)]
#[command(name = "onerig", version)]
struct Cli {
    /// Reopen the latest chat session in the current repository.
    #[arg(long = "continue")]
    resume_session: bool,
    /// Open this session as a tab; repeatable and internal, used by `/update`.
    #[arg(long = "session", value_name = "ID", hide = true)]
    sessions: Vec<String>,
    /// The version this onerig was restarted from after `/update`.
    #[arg(long = "updated-from", value_name = "VERSION", hide = true)]
    updated_from: Option<String>,
    /// The `/update` install failed; the reopened screen reports it.
    #[arg(long = "update-failed", hide = true)]
    update_failed: bool,
    /// Configuration file; default $XDG_CONFIG_HOME/onerig/config.toml.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Plan, execute and review a goal in the current repository.
    Run {
        goal: String,
        /// Use this profile's chains for this run only; the file is not changed.
        #[arg(long, value_name = "NAME")]
        profile: Option<String>,
        /// Work on this branch instead of the one that is checked out; a new
        /// name is created.
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        #[command(flatten)]
        options: Options,
    },
    /// Continue a paused or interrupted run (the latest one by default).
    Resume {
        run_id: Option<String>,
        /// Resume every paused or interrupted run of this folder in turn.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        options: Options,
    },
    /// List the runs of this folder: the paused or interrupted ones by
    /// default, every run with `--all`.
    Runs {
        #[arg(long)]
        all: bool,
    },
    /// Search past sessions and runs literally, or read a bounded record range.
    Search(search::SearchArgs),
    /// Remove the worktrees that finished runs left behind. Shows first what
    /// goes and what stays, and why; every branch stays.
    Clean {
        /// Remove them without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Check that every lane can run. Makes no model call.
    Doctor,
    /// Sign in one lane's own account by running the harness's login. Needs a
    /// terminal.
    Login { lane: String },
    /// Put a folder that is not a git repository back as it was before its
    /// latest onerig run.
    Undo,
    /// Open a harness's own interactive screen in the latest run's folder.
    Raw {
        /// The lane to open; the run's lane or the first worker lane by default.
        lane: Option<String>,
        /// Let copass build the hand-over from the worker's own session.
        #[arg(long)]
        copass: bool,
    },
    /// Open the lead in the own screen of Claude Code, Codex, OpenCode or
    /// Antigravity, with onerig's workers, check and review behind it.
    Lead {
        /// The lane to open; the first lane of `roles.lead` that runs one of
        /// them by default.
        lane: Option<String>,
    },
    /// Serve onerig's tools to a lead harness over stdio (step 46). Hidden: a
    /// harness starts it, not a person.
    #[command(hide = true)]
    Mcp {
        /// The chat session whose screen answers the calls.
        #[arg(long = "session", value_name = "ID")]
        session: String,
        /// The longest wait this harness allows, in seconds (design 8.2).
        #[arg(
            long = "wait-max",
            value_name = "SECONDS",
            default_value_t = onerig_core::lead::MAX_WAIT_SECONDS,
            hide = true
        )]
        wait_max: u64,
        /// The lead sits in its harness's own screen (`onerig lead`).
        #[arg(long, hide = true)]
        native: bool,
    },
    /// Run onerig-gateway with these arguments (serve, check, status).
    #[command(disable_help_flag = true)]
    Gateway {
        /// The arguments handed to onerig-gateway unchanged.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
}

#[derive(Clone, clap::Args)]
struct Options {
    /// Print one line per event instead of the terminal UI.
    #[arg(long)]
    plain: bool,
}

fn main() -> ExitCode {
    // Read and remove the Telegram bot token before any thread or child
    // process starts, so no harness or check can inherit it.
    let _ = remote::capture_token();
    // The companion gets its arguments exactly as typed, so it is answered
    // before clap reads anything, including onerig's own flags.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(rest) = gateway_arguments(&args) {
        return gateway_cmd::command(rest);
    }
    if let Some(code) = guard_shim() {
        std::process::exit(code);
    }
    match run_cli(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("onerig: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// The arguments after `gateway`, when the command line starts with it, so
/// they reach `onerig-gateway` unchanged and onerig loads no configuration.
fn gateway_arguments(args: &[String]) -> Option<&[String]> {
    (args.first().map(String::as_str) == Some("gateway")).then(|| &args[1..])
}

/// The hidden `__guard` subcommand the PATH scripts call. It runs before
/// clap so it never shows in `--help`.
fn guard_shim() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("__guard") {
        return None;
    }
    let Some(name) = args.next() else {
        eprintln!("usage: onerig __guard <program> [args...]");
        return Some(2);
    };
    let rest: Vec<String> = args.collect();
    Some(onerig_core::guard::run_shim(&name, &rest))
}

/// What a `run` or `resume` needs besides the runner.
struct Session<'s> {
    command: &'s Command,
    config: &'s Config,
    cwd: &'s Path,
    data: &'s Path,
    stop: &'s Halt,
}

fn run_cli(cli: Cli) -> anyhow::Result<ExitCode> {
    if let Some(code) = answer_early(&cli)? {
        return Ok(code);
    }
    let exe = std::env::current_exe()
        .and_then(|path| onerig_core::worktree::canonical(&path))
        .context("cannot find onerig's own binary")?;
    if cfg!(windows) {
        update::remove_old_copies(&exe);
    }
    lanes::remember_exe(exe.clone());
    onerig_core::awake::enable();
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let (cfg_path, is_default, data) = select_config(&cli, &cwd)?;
    let Some(config) = load_config(&cfg_path, is_default)? else {
        return Ok(ExitCode::from(2));
    };
    let stop = watch_signals()?;

    let launch = ChatLaunch {
        reopen: reopen_mode(&cli.sessions, cli.resume_session),
        config_arg: cli.config.clone(),
        exe,
        update_result: cli
            .updated_from
            .as_deref()
            .map(|old| update::result_line(old, env!("CARGO_PKG_VERSION"), cli.update_failed)),
    };
    let Some(mut command) = cli.command else {
        return run_chat(config, cfg_path, &cwd, data, stop, launch);
    };
    if let Command::Run { goal, .. } = &mut command {
        *goal = shown_goal(goal);
    }
    if let Command::Login { lane } = &command {
        return run_login(&config, lane, &data);
    }
    if let Command::Raw { lane, copass } = &command {
        return run_raw(&config, &cwd, &data, lane.as_deref(), *copass);
    }
    if let Command::Lead { lane } = &command {
        let context = lead_screen::Context {
            config: &config,
            config_path: &cfg_path,
            cwd: &cwd,
            data_home: &data,
            exe: &launch.exe,
            stop: &stop,
        };
        return lead_screen::run(&context, lane.as_deref());
    }
    check_run_profile(&config, &command)?;
    dispatch_command(&command, &config, &cwd, &data, &stop)
}

/// The goal without characters the owner cannot see, which stderr reports.
fn shown_goal(goal: &str) -> String {
    let (shown, hidden) = without_hidden(goal);
    if let Some(note) = hidden_note(hidden) {
        eprintln!("onerig: {note}");
    }
    shown
}

/// An unknown `run --profile` name is a usage error that lists the known ones.
fn check_run_profile(config: &Config, command: &Command) -> anyhow::Result<()> {
    let Command::Run {
        profile: Some(name),
        ..
    } = command
    else {
        return Ok(());
    };
    if config.profiles.contains_key(name) {
        return Ok(());
    }
    let known = if config.profiles.is_empty() {
        "there are none".to_string()
    } else {
        config
            .profiles
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    bail!("there is no profile named {name}; known profiles: {known}")
}

/// The configuration path to load, whether it is the global default, and the
/// data home the rest of the command needs.
fn select_config(cli: &Cli, cwd: &Path) -> anyhow::Result<(PathBuf, bool, PathBuf)> {
    let project = project_root(cwd);
    let data = data_dir()?;
    let global = config_path(None)?;
    let (path, is_default) = choose_config(
        cli.config.as_deref(),
        &project,
        global,
        &data,
        at_terminal(),
        &mut confirm_project_config,
    )?;
    Ok((path, is_default, data))
}

/// Which sessions the screen opens as tabs.
enum Reopen {
    New,
    Latest,
    /// The ids `--session` gave, each opening as a tab.
    Ids(Vec<String>),
}

impl Reopen {
    fn is_resume(&self) -> bool {
        !matches!(self, Reopen::New)
    }
}

fn reopen_mode(sessions: &[String], resume: bool) -> Reopen {
    if !sessions.is_empty() {
        Reopen::Ids(sessions.to_vec())
    } else if resume {
        Reopen::Latest
    } else {
        Reopen::New
    }
}

/// The first flag that must stand alone, in the order the messages use.
fn standalone_flag(cli: &Cli) -> Option<&'static str> {
    if cli.resume_session {
        Some("--continue")
    } else if !cli.sessions.is_empty() {
        Some("--session")
    } else if cli.updated_from.is_some() {
        Some("--updated-from")
    } else if cli.update_failed {
        Some("--update-failed")
    } else {
        None
    }
}

/// `onerig clean`: asks at a terminal, and only lists without one.
fn run_clean(yes: bool) -> anyhow::Result<ExitCode> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    clean::command(&cwd, |question| {
        if yes || at_terminal() {
            return yes || says_yes(question);
        }
        println!("nothing removed; `onerig clean --yes` removes what goes");
        false
    })
}

/// The standalone flags must not follow a subcommand, and `undo` and `clean`
/// are answered before any runner, configuration or terminal is needed.
fn answer_early(cli: &Cli) -> anyhow::Result<Option<ExitCode>> {
    if cli.command.is_some()
        && let Some(flag) = standalone_flag(cli)
    {
        bail!("{flag} can only be used without a subcommand");
    }
    match &cli.command {
        Some(command) => early_command(command),
        None => Ok(None),
    }
}

fn early_command(command: &Command) -> anyhow::Result<Option<ExitCode>> {
    match command {
        Command::Undo => run_undo_early().map(Some),
        Command::Clean { yes } => run_clean(*yes).map(Some),
        Command::Gateway { args } => Ok(Some(gateway_cmd::command(args))),
        Command::Mcp {
            session,
            wait_max,
            native,
        } => Ok(Some(mcp_cmd::command(session, *wait_max, *native))),
        Command::Search(args) => run_search_early(args).map(Some),
        _ => Ok(None),
    }
}

fn run_undo_early() -> anyhow::Result<ExitCode> {
    let data = data_dir()?;
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    Ok(run_undo(&cwd, &data))
}

fn run_search_early(args: &search::SearchArgs) -> anyhow::Result<ExitCode> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let repo = project_root(&cwd);
    search::command(&repo, args)
}

fn dispatch_command(
    command: &Command,
    config: &Config,
    cwd: &Path,
    data: &Path,
    stop: &Halt,
) -> anyhow::Result<ExitCode> {
    if let Command::Runs { all } = command {
        return run_runs(cwd, *all);
    }
    match command {
        Command::Resume {
            run_id: Some(_),
            all: true,
            ..
        } => bail!("`--all` resumes every paused run; leave the run id out"),
        Command::Resume {
            run_id: None,
            all: true,
            ..
        } => return resume_all(command, config, cwd, data, stop),
        _ => {}
    }
    let mut runner = lanes::Lanes::build(config, stop, cwd, data)?;
    if let Some(warning) = runner.guard_warning() {
        eprintln!("{warning}");
    }
    if matches!(command, Command::Doctor) {
        return Ok(run_doctor(config, &mut runner, data, stop));
    }
    let plain_wanted = match command {
        Command::Run { options, .. } | Command::Resume { options, .. } => options.plain,
        Command::Doctor => true,
        Command::Login { .. }
        | Command::Undo
        | Command::Clean { .. }
        | Command::Raw { .. }
        | Command::Lead { .. }
        | Command::Gateway { .. }
        | Command::Mcp { .. }
        | Command::Search(_) => {
            unreachable!(
                "login, undo, clean, raw, lead, gateway, mcp and search are answered before a run starts"
            )
        }
        Command::Runs { .. } => unreachable!("runs is answered before a run starts"),
    };
    let session = Session {
        command,
        config,
        cwd,
        data,
        stop,
    };
    run_session(&session, &mut runner, plain_wanted)
}

/// `onerig runs`: the folder's paused or interrupted runs, or every run.
fn run_runs(cwd: &Path, all: bool) -> anyhow::Result<ExitCode> {
    let git = Git::new();
    let (main, _) = git.workspace(cwd)?;
    let states = onerig_core::store::runs(&main)?;
    let shown: Vec<&onerig_core::store::State> = states
        .iter()
        .filter(|state| {
            all || !matches!(
                state.phase,
                onerig_core::store::Phase::Done | onerig_core::store::Phase::Failed
            )
        })
        .collect();
    if shown.is_empty() {
        println!("no paused or interrupted runs in {}", main.display());
        return Ok(ExitCode::SUCCESS);
    }
    let now = now_ms();
    for state in shown {
        println!(
            "{:<18} {:<26} task {:<2} {:>7}  {}",
            state.run_id,
            run_status(state),
            state.task_index.unwrap_or(0),
            age_text(now, state.updated_at),
            clip_goal(&state.goal, 70)
        );
        if let Some(paused) = &state.paused {
            let first = paused.message.lines().next().unwrap_or_default();
            println!("                   {}", clip_goal(first, 100));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// How a run reads in `onerig runs`: its pause reason, or what it is doing.
fn run_status(state: &onerig_core::store::State) -> String {
    match &state.paused {
        Some(paused) => format!(
            "paused ({})",
            crate::chat::format::pause_reason_word(paused.reason)
        ),
        None => format!("{:?}", state.phase).to_lowercase(),
    }
}

/// `12s ago`, `5m ago`, `3h ago`, `2d ago`.
fn age_text(now: u64, at: u64) -> String {
    let secs = now.saturating_sub(at) / 1000;
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

/// One line of text, cut to `max` characters with an ellipsis.
fn clip_goal(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default().replace('\t', " ");
    if line.chars().count() <= max {
        return line;
    }
    let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `onerig resume --all`: each paused or interrupted run of the folder,
/// one after the other, until every one ends or the owner stops it.
fn resume_all(
    command: &Command,
    config: &Config,
    cwd: &Path,
    data: &Path,
    stop: &Halt,
) -> anyhow::Result<ExitCode> {
    let Command::Resume { options, .. } = command else {
        unreachable!("resume_all is only called for Resume")
    };
    let git = Git::new();
    let (main, _) = git.workspace(cwd)?;
    let ids = onerig_core::store::resumable_runs(&main)?;
    if ids.is_empty() {
        println!("no paused or interrupted runs in {}", main.display());
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "{} paused or interrupted run(s) in {}; Ctrl-C stops after the current one",
        ids.len(),
        main.display()
    );
    let mut code = ExitCode::SUCCESS;
    for id in ids {
        if stop.is_set() {
            break;
        }
        println!("== resuming {id}");
        let one = Command::Resume {
            run_id: Some(id.clone()),
            all: false,
            options: options.clone(),
        };
        match dispatch_command(&one, config, cwd, data, stop) {
            Ok(exit) => code = exit,
            Err(error) => eprintln!("{id}: {error:#}"),
        }
    }
    Ok(code)
}

/// What the chat screen needs from the command line besides the configuration.
struct ChatLaunch {
    reopen: Reopen,
    /// `--config` as given, passed on when `/update` restarts onerig.
    config_arg: Option<PathBuf>,
    exe: PathBuf,
    /// The line an update's restart hands to the reopened screen.
    update_result: Option<String>,
}

fn run_chat(
    config: Config,
    config_path: PathBuf,
    cwd: &Path,
    data_home: PathBuf,
    stop: Halt,
    launch: ChatLaunch,
) -> anyhow::Result<ExitCode> {
    let ChatLaunch {
        reopen,
        config_arg,
        exe,
        update_result,
    } = launch;
    let (main_repo, checkout, is_git) = chat::session_folders(cwd)?;
    let global_config = default_config_path()?;
    let projects_path = onerig_core::projects::path(&global_config);
    let opened = open_chat_session(&main_repo, is_git, &projects_path, &reopen)?;
    ensure_interactive_terminal()?;
    let resume = reopen.is_resume();
    let remote_path = remote::remote_path(&global_config);
    let exit = chat::run(chat::ChatContext {
        config,
        config_path,
        remote_path,
        projects_path,
        main_repo,
        checkout,
        data_home: data_home.clone(),
        stop,
        exe: exe.clone(),
        plain_folder: !is_git,
        sessions: opened.sessions,
        start_notes: opened.notes,
        resume,
        update_result,
    })?;
    finish_chat(exit, &exe, &data_home, config_arg.as_deref())
}

fn finish_chat(
    exit: chat::ChatExit,
    exe: &Path,
    data_home: &Path,
    config_arg: Option<&Path>,
) -> anyhow::Result<ExitCode> {
    match exit {
        chat::ChatExit::Quit => Ok(ExitCode::SUCCESS),
        chat::ChatExit::Update {
            sessions,
            from_remote,
        } => update::install_and_restart(exe, data_home, &sessions, config_arg, from_remote),
    }
}

fn ensure_interactive_terminal() -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("interactive chat requires a terminal; use `onerig run \"<goal>\" --plain` instead");
    }
    Ok(())
}

/// The sessions the screen opens as tabs, and the notes a failed reopen left
/// for it.
struct OpenedSessions {
    /// One per tab, the last one active; never empty.
    sessions: Vec<(chat::Folder, SessionDir)>,
    /// Said on the active tab once the screen is built.
    notes: Vec<String>,
}

fn open_chat_session(
    main_repo: &Path,
    is_git: bool,
    projects_path: &Path,
    reopen: &Reopen,
) -> anyhow::Result<OpenedSessions> {
    let projects = load_projects(projects_path);
    let launch = chat::Folder::new(main_repo, !is_git, projects.name_of(main_repo));
    match reopen {
        Reopen::New => Ok(OpenedSessions {
            sessions: vec![(launch, new_session(main_repo)?)],
            notes: Vec::new(),
        }),
        Reopen::Latest => Ok(OpenedSessions {
            sessions: vec![(launch, latest_session(main_repo)?)],
            notes: Vec::new(),
        }),
        Reopen::Ids(values) => reopened_sessions(values, &launch, &projects),
    }
}

/// A missing or broken `projects.toml` means no names, never a failed start.
fn load_projects(path: &Path) -> Projects {
    Projects::load(path).unwrap_or_default()
}

fn new_session(main_repo: &Path) -> anyhow::Result<SessionDir> {
    let id = chat::new_session_id(std::process::id());
    Ok(SessionDir::create(main_repo, &id)?)
}

fn latest_session(main_repo: &Path) -> anyhow::Result<SessionDir> {
    let id = SessionDir::latest(main_repo)?
        .context("there is no session to continue in this repository")?;
    Ok(SessionDir::open(main_repo, &id)?)
}

/// A `--session` value split on its first `@`: the id, and the folder after it
/// when the value names one. A session id never contains `@`.
fn split_session_value(value: &str) -> (&str, Option<&Path>) {
    match value.split_once('@') {
        Some((id, folder)) => (id, Some(Path::new(folder))),
        None => (value, None),
    }
}

/// Every `--session` value reopens its own tab, in order; the last one is the
/// active tab. A value that cannot be opened is skipped with a note, and when
/// every value fails one new launch-folder session opens so the screen still
/// starts (design projects 7).
fn reopened_sessions(
    values: &[String],
    launch: &chat::Folder,
    projects: &Projects,
) -> anyhow::Result<OpenedSessions> {
    if values.is_empty() {
        bail!("--session needs a session id");
    }
    let (mut sessions, notes) = reopen_each(values, launch, projects);
    if sessions.is_empty() {
        sessions.push((launch.clone(), new_session(&launch.repo)?));
    }
    Ok(OpenedSessions { sessions, notes })
}

fn reopen_each(
    values: &[String],
    launch: &chat::Folder,
    projects: &Projects,
) -> (Vec<(chat::Folder, SessionDir)>, Vec<String>) {
    let mut sessions = Vec::new();
    let mut notes = Vec::new();
    for value in values {
        match reopen_value(value, launch, projects) {
            Ok(opened) => sessions.push(opened),
            Err(error) => notes.push(reopen_note(value, &error)),
        }
    }
    (sessions, notes)
}

/// One value as a tab: a plain id opens in the launch folder, `<id>@<folder>`
/// in that folder, under the name `projects.toml` gives it.
fn reopen_value(
    value: &str,
    launch: &chat::Folder,
    projects: &Projects,
) -> Result<(chat::Folder, SessionDir), String> {
    let (id, folder) = split_session_value(value);
    let Some(folder) = folder else {
        let session = SessionDir::open(&launch.repo, id).map_err(|error| error.to_string())?;
        return Ok((launch.clone(), session));
    };
    let (repo, is_git) = chat::ensure_session_repo(folder).map_err(|error| error.to_string())?;
    let session = SessionDir::open(&repo, id).map_err(|error| error.to_string())?;
    let opened = chat::Folder::new(&repo, !is_git, projects.name_of(&repo));
    Ok((opened, session))
}

/// The line a value that could not be reopened leaves on the screen.
fn reopen_note(value: &str, error: &str) -> String {
    let (id, folder) = split_session_value(value);
    match folder {
        Some(folder) => format!(
            "cannot reopen session {id} in {}: {error}",
            folder.display()
        ),
        None => format!("cannot reopen session {id}: {error}"),
    }
}

fn run_doctor(config: &Config, runner: &mut lanes::Lanes, data: &Path, stop: &Halt) -> ExitCode {
    let enabled = update::check_enabled(std::env::var_os(update::NO_CHECK_ENV).as_deref());
    let checks = enabled.then(|| harness_update::Checks::new(stop.clone()));
    let checker = checks.as_ref().map(|checks| checks as &dyn doctor::Checker);
    let (lines, ready) = doctor::report(config, runner, data, checker);
    lines.iter().for_each(|line| println!("{line}"));
    if let Some(problem) = onerig_core::awake::problem() {
        println!("\nthis computer can go to sleep while onerig works: {problem}");
    }
    if ready {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// `onerig login <lane>`: the harness's own login in the lane's account folder,
/// attached to this terminal, and its exit code. It starts nothing here on a
/// lane that cannot sign in this way.
fn run_login(config: &Config, lane: &str, data: &Path) -> anyhow::Result<ExitCode> {
    require_terminal(at_terminal())?;
    let config_lane = config
        .lanes
        .get(lane)
        .with_context(|| format!("there is no lane named {lane}"))?;
    let command = lanes::login_command(lane, config_lane, data).map_err(anyhow::Error::msg)?;
    onerig_core::config::create_private_dir(&command.home)
        .with_context(|| format!("cannot create {}", command.home.display()))?;
    let mut child = std::process::Command::new(&command.program);
    child.args(&command.args);
    child.envs(command.env_set.iter().map(|(key, value)| (key, value)));
    for name in &command.env_remove {
        child.env_remove(name);
    }
    let status = onerig_core::process::when_not_busy(|| child.status())
        .with_context(|| format!("cannot run {}", command.program.display()))?;
    Ok(ExitCode::from(
        status.code().unwrap_or(1).clamp(0, 255) as u8
    ))
}

fn require_terminal(is_terminal: bool) -> anyhow::Result<()> {
    if !is_terminal {
        bail!("onerig login runs the harness's own login and needs a terminal");
    }
    Ok(())
}

/// `onerig raw [<lane>]`: the same plan and attached run as `/raw`, for the
/// latest run of the repository (or the repository itself), with its lock.
fn run_raw(
    config: &Config,
    cwd: &Path,
    data: &Path,
    lane: Option<&str>,
    copass: bool,
) -> anyhow::Result<ExitCode> {
    let (repo, is_git, run) = raw_run_of(config, cwd)?;
    let context = raw::RawContext {
        config,
        data_home: data,
        repo: &repo,
        plain_folder: !is_git,
        session: None,
        handover: copass.then_some(raw::Handover::Copass),
        run,
    };
    let plan = raw::plan(lane, &context).map_err(|error| anyhow::anyhow!("{error}"))?;
    let session = raw::RawRun::begin(plan, &context).map_err(|error| anyhow::anyhow!("{error}"))?;
    if let Some(note) = &session.plan.note {
        println!("{note}");
    }
    let code = raw::run_attached(&session.plan)?;
    session.clear_kept_session();
    print_raw_end(&session, code);
    Ok(ExitCode::from(code.clamp(0, 255) as u8))
}

/// The workspace, whether it is a git repository, and its paused run's hand-over.
fn raw_run_of(
    config: &Config,
    cwd: &Path,
) -> anyhow::Result<(PathBuf, bool, Option<raw::RunContext>)> {
    let git = Git::new();
    let (repo, is_git) = git.workspace(cwd)?;
    if is_git {
        git.preflight(&repo)?;
    }
    let state = if is_git {
        onerig_core::store::latest_run(&repo)?
    } else {
        onerig_core::store::latest_plain_run(&repo)?
    };
    let run = state
        .as_ref()
        .map(|state| raw::prepare_run(&repo, &state.run_id, &config.memory))
        .transpose()
        .context("could not write the hand-over for /raw")?
        .flatten();
    Ok((repo, is_git, run))
}

/// Prints where the raw session came back from and the files it changed.
fn print_raw_end(session: &raw::RawRun, code: i32) {
    let changed = session.changed_files();
    match session.plan.handover {
        raw::Handover::Onerig => println!(
            "back from {} ({}), exit {code}",
            session.plan.lane, session.plan.harness
        ),
        raw::Handover::Copass => {
            println!("back from {} via copass, exit {code}", session.plan.lane);
        }
    }
    changed.iter().for_each(|line| println!("  {line}"));
}

fn run_session(
    session: &Session<'_>,
    runner: &mut lanes::Lanes,
    plain_wanted: bool,
) -> anyhow::Result<ExitCode> {
    if let Command::Run { .. } = session.command {
        warn_if_dirty(&Git::new(), session.cwd, session.config.run.worktree);
    }
    if let Some(warning) = lanes::vendor_terms_warning(session.config) {
        eprintln!("{warning}");
    }
    if let Some(warning) = lanes::cost_warning(session.config, session.data) {
        eprintln!("{warning}");
    }
    if plain_wanted || !std::io::stdout().is_terminal() {
        let mut printer = plain::Printer::default();
        execute(session, runner, &mut |record| {
            if let Some(line) = printer.line(record) {
                println!("{line}");
            }
        })
    } else {
        execute_on_screen(session, runner)
    }
}

fn execute(
    session: &Session<'_>,
    runner: &mut lanes::Lanes,
    sink: &mut dyn FnMut(&LogRecord),
) -> anyhow::Result<ExitCode> {
    let git = Git::new();
    let env = onerig_core::run::Env {
        git: &git,
        runner,
        clock: &now_ms,
        pid: std::process::id(),
        stop: session.stop,
        sink,
        data_home: session.data,
    };
    let finished = dispatch(session.command, session.config, session.cwd, env)?;
    Ok(exit_code(&finished))
}

/// The terminal UI owns the screen until the run stops; what it ended with
/// stays on the terminal afterwards.
fn execute_on_screen(session: &Session<'_>, runner: &mut lanes::Lanes) -> anyhow::Result<ExitCode> {
    let mut screen = tui::Screen::new(session.config);
    let finished = Arc::new(AtomicBool::new(false));
    let mut terminal = ratatui::init();
    let keys = tui::watch_keys(session.stop.clone(), Arc::clone(&finished));
    let _ = terminal.draw(|frame| screen.render(frame));
    let result = execute(session, runner, &mut |record| {
        screen.apply(record);
        let _ = terminal.draw(|frame| screen.render(frame));
    });
    finished.store(true, Ordering::Relaxed);
    let _ = keys.join();
    ratatui::restore();
    screen
        .closing_lines()
        .iter()
        .for_each(|line| println!("{line}"));
    result
}

fn dispatch<'a>(
    command: &Command,
    config: &'a Config,
    cwd: &Path,
    env: onerig_core::run::Env<'a>,
) -> Result<Finished, run::RunError> {
    match command {
        Command::Resume { run_id, .. } => run::resume(config, cwd, run_id.as_deref(), env),
        Command::Run {
            goal,
            profile,
            branch,
            ..
        } => {
            let new = run::NewRun {
                goal,
                plan: None,
                base: None,
                branch: branch.as_deref(),
            };
            run::start_with_profile(config, cwd, new, profile.as_deref(), env)
        }
        Command::Doctor
        | Command::Login { .. }
        | Command::Undo
        | Command::Clean { .. }
        | Command::Raw { .. }
        | Command::Lead { .. }
        | Command::Gateway { .. }
        | Command::Mcp { .. }
        | Command::Search(_)
        | Command::Runs { .. } => {
            unreachable!(
                "doctor, login, undo, clean, raw, lead, gateway, mcp, search and runs are answered before a run starts"
            )
        }
    }
}

/// `onerig undo`: restores the latest plain-folder run's start state.
fn run_undo(cwd: &Path, data: &Path) -> ExitCode {
    let git = Git::new();
    match onerig_core::undo::undo_latest(data, cwd, &git) {
        Ok(report) => {
            undo_lines(&report)
                .iter()
                .for_each(|line| println!("{line}"));
            if report.undid_anything() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(error) => {
            eprintln!("onerig: {error}");
            ExitCode::from(1)
        }
    }
}

/// The lines `onerig undo` prints for a report, in the order it prints them.
fn undo_lines(report: &onerig_core::undo::UndoReport) -> Vec<String> {
    if !report.undid_anything() {
        let mut lines = vec![format!("nothing to undo for run {}", report.run_id)];
        lines.extend(
            report
                .left
                .iter()
                .map(|path| format!("  left     {path} (changed after the run)")),
        );
        return lines;
    }
    let mut lines = vec![format!("undid run {}", report.run_id)];
    lines.extend(
        report
            .restored
            .iter()
            .map(|path| format!("  restored {path}")),
    );
    lines.extend(
        report
            .removed
            .iter()
            .map(|path| format!("  removed  {path}")),
    );
    lines.extend(
        report
            .left
            .iter()
            .map(|path| format!("  left     {path} (changed after the run)")),
    );
    lines
}

/// SIGINT, SIGTERM and SIGHUP set the quit flag; the run then pauses.
fn watch_signals() -> anyhow::Result<Halt> {
    let stop = Halt::new();
    #[cfg(unix)]
    let signals = [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ];
    #[cfg(windows)]
    let signals = [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM];
    for signal in signals {
        signal_hook::flag::register(signal, stop.quit_flag()).context("cannot watch signals")?;
    }
    Ok(stop)
}

fn data_dir() -> anyhow::Result<PathBuf> {
    env_data_home().context("set HOME or XDG_DATA_HOME so onerig knows where to put worktrees")
}

fn project_root(cwd: &Path) -> PathBuf {
    Git::new()
        .workspace(cwd)
        .map_or_else(|_| cwd.to_path_buf(), |(root, _)| root)
}

fn config_path(given: Option<&Path>) -> anyhow::Result<PathBuf> {
    match given {
        Some(path) => Ok(path.to_path_buf()),
        None => default_config_path(),
    }
}

fn default_config_path() -> anyhow::Result<PathBuf> {
    config::env_default_path().context("set HOME or pass --config")
}

/// Picks `--config`, else an approved project file, else the global file. The
/// flag is true only for the global default, which may be created on first use.
fn choose_config(
    given: Option<&Path>,
    project: &Path,
    global: PathBuf,
    data: &Path,
    terminal: bool,
    ask: &mut dyn FnMut(&[String]) -> bool,
) -> anyhow::Result<(PathBuf, bool)> {
    if let Some(path) = given {
        return Ok((path.to_path_buf(), false));
    }
    let local = onerig_core::project_config::local_path(project);
    if !local.exists() {
        return Ok((global, true));
    }
    let bytes = read_project_config(&local)?;
    if onerig_core::project_config::is_approved(data, project, &bytes) {
        return Ok((local, false));
    }
    let parsed = parse_project_config(&local, &bytes)?;
    if !terminal {
        bail!(
            "{} is this project's own onerig configuration and has not been approved; run onerig at a terminal to approve it, or pass --config",
            local.display()
        );
    }
    if ask(&onerig_core::project_config::summary(&parsed, &local)) {
        onerig_core::project_config::approve(data, project, &bytes)?;
        return Ok((local, false));
    }
    eprintln!(
        "using the global configuration instead of {}",
        local.display()
    );
    Ok((global, true))
}

fn read_project_config(path: &Path) -> anyhow::Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))
}

fn parse_project_config(path: &Path, bytes: &[u8]) -> anyhow::Result<Config> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
    config::parse(text, false).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))
}

/// Shows the project configuration and asks the owner to trust it.
fn confirm_project_config(lines: &[String]) -> bool {
    lines.iter().for_each(|line| eprintln!("{line}"));
    says_yes("Use this project's onerig configuration?")
}

/// Asks at the terminal; anything but a yes is a no.
fn says_yes(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// `None` when there is no configuration file and none was created; at a
/// terminal the default path is created automatically, `--config` offers `[Y/n]`,
/// and non-terminals print the example.
fn load_config(path: &Path, is_default: bool) -> anyhow::Result<Option<Config>> {
    let allow_fake = std::env::var_os("ONERIG_TEST").is_some();
    match config::load(path, allow_fake) {
        Ok(config) => Ok(Some(config)),
        Err(error @ ConfigError::Missing(_)) => {
            load_missing_config(path, &error, is_default, allow_fake, at_terminal())
        }
        Err(error) => Err(error.into()),
    }
}

fn load_missing_config(
    path: &Path,
    error: &ConfigError,
    is_default: bool,
    allow_fake: bool,
    is_tty: bool,
) -> anyhow::Result<Option<Config>> {
    if is_default && is_tty {
        write_example_config(path)?;
        return Ok(Some(config::load(path, allow_fake)?));
    }
    eprintln!("onerig: {error}");
    if is_tty && offer_example(path, &mut std::io::stdin().lock())? {
        return Ok(Some(config::load(path, allow_fake)?));
    }
    eprintln!("\n{}", config::EXAMPLE);
    Ok(None)
}

fn at_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Asks whether to write the example configuration to `path`; true if it did.
fn offer_example(path: &Path, input: &mut impl std::io::BufRead) -> anyhow::Result<bool> {
    eprint!(
        "Create it now from the example (Claude plans and reviews, DeepSeek and Antigravity work)? [Y/n] "
    );
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if matches!(answer.trim().to_lowercase().as_str(), "n" | "no") {
        return Ok(false);
    }
    write_example_config(path)?;
    Ok(true)
}

fn write_example_config(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(path, config::EXAMPLE)
        .with_context(|| format!("cannot write {}", path.display()))?;
    eprintln!(
        "onerig: created {} with defaults; edit it or use /model in chat",
        path.display()
    );
    Ok(())
}

fn warn_if_dirty(git: &Git, cwd: &Path, own_worktree: bool) {
    let dirty = git
        .checkout(cwd)
        .and_then(|checkout| git.is_dirty(&checkout))
        .unwrap_or(false);
    if dirty {
        eprintln!("onerig: note: {}", dirty_note(own_worktree));
    }
}

fn dirty_note(own_worktree: bool) -> &'static str {
    if own_worktree {
        "uncommitted changes in your checkout are not part of the run"
    } else {
        "your uncommitted changes stay uncommitted, except in a file the run changes too"
    }
}

fn exit_code(finished: &Finished) -> ExitCode {
    match finished.exit {
        Exit::Done => ExitCode::SUCCESS,
        Exit::Failed => ExitCode::from(1),
        Exit::Paused => ExitCode::from(3),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::io::Cursor;

    #[test]
    fn login_needs_a_terminal_and_shows_in_the_help() {
        assert!(require_terminal(true).is_ok());
        assert!(require_terminal(false).is_err());
        assert!(Cli::command().render_help().to_string().contains("login"));
    }

    #[test]
    fn undo_lines_report_what_changed() {
        let report = onerig_core::undo::UndoReport {
            run_id: "r1".into(),
            restored: vec!["a.txt".into()],
            removed: vec!["c.txt".into()],
            left: vec!["b.txt".into()],
        };

        let lines = undo_lines(&report);

        assert_eq!(
            lines,
            [
                "undid run r1",
                "  restored a.txt",
                "  removed  c.txt",
                "  left     b.txt (changed after the run)",
            ]
        );
    }

    #[test]
    fn undo_lines_say_nothing_was_undone_and_still_list_the_left_paths() {
        let report = onerig_core::undo::UndoReport {
            run_id: "r1".into(),
            left: vec!["a.txt".into()],
            ..onerig_core::undo::UndoReport::default()
        };

        let lines = undo_lines(&report);

        assert_eq!(
            lines,
            [
                "nothing to undo for run r1",
                "  left     a.txt (changed after the run)",
            ]
        );
    }

    #[test]
    fn the_example_is_written_unless_declined() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");

        assert!(!offer_example(&path, &mut Cursor::new("n\n")).unwrap());
        assert!(!path.exists());

        for answer in ["\n", "y\n", ""] {
            let path = dir.path().join(format!("{}.toml", answer.len()));
            assert!(offer_example(&path, &mut Cursor::new(answer)).unwrap());
            assert!(config::load(&path, false).is_ok());
        }
        assert!(offer_example(&path, &mut Cursor::new("Y\n")).unwrap());
        assert!(path.exists());

        let auto_path = dir.path().join("auto/config.toml");
        let missing = ConfigError::Missing(auto_path.clone());
        assert!(
            load_missing_config(&auto_path, &missing, false, false, false)
                .unwrap()
                .is_none()
        );
        assert!(!auto_path.exists());
        assert!(
            load_missing_config(&auto_path, &missing, true, false, true)
                .unwrap()
                .is_some()
        );
        assert!(auto_path.exists());
    }

    const PROJECT_CONFIG: &str = r#"
[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["deepseek"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.review]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
"#;

    struct ProjectDirs {
        _tmp: tempfile::TempDir,
        project: PathBuf,
        data: PathBuf,
        global: PathBuf,
    }

    fn project_dirs() -> ProjectDirs {
        let tmp = tempfile::tempdir().unwrap();
        let root = onerig_core::worktree::canonical(tmp.path()).unwrap();
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        ProjectDirs {
            _tmp: tmp,
            project,
            data: root.join("data"),
            global: root.join("global/config.toml"),
        }
    }

    #[test]
    fn a_given_config_is_used_without_asking() {
        let dirs = project_dirs();
        let given = dirs.project.join("chosen.toml");

        let (path, is_default) = choose_config(
            Some(&given),
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            true,
            &mut |_| panic!("must not ask"),
        )
        .unwrap();

        assert_eq!(path, given);
        assert!(!is_default);
    }

    #[test]
    fn without_a_project_file_the_global_configuration_is_the_default() {
        let dirs = project_dirs();

        let (path, is_default) = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            false,
            &mut |_| panic!("must not ask"),
        )
        .unwrap();

        assert_eq!(path, dirs.global);
        assert!(is_default);
    }

    #[test]
    fn an_approved_project_file_is_used_without_asking() {
        let dirs = project_dirs();
        let local = onerig_core::project_config::local_path(&dirs.project);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, PROJECT_CONFIG).unwrap();
        onerig_core::project_config::approve(&dirs.data, &dirs.project, PROJECT_CONFIG.as_bytes())
            .unwrap();

        let (path, is_default) = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            false,
            &mut |_| panic!("must not ask"),
        )
        .unwrap();

        assert_eq!(path, local);
        assert!(!is_default);
    }

    #[test]
    fn a_new_project_file_is_approved_when_the_owner_says_yes() {
        let dirs = project_dirs();
        let local = onerig_core::project_config::local_path(&dirs.project);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, PROJECT_CONFIG).unwrap();

        let (path, is_default) = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            true,
            &mut |lines| {
                assert!(lines[0].starts_with("project configuration: "));
                assert!(lines.iter().any(|line| line.contains("lane plan: claude")));
                true
            },
        )
        .unwrap();

        assert_eq!(path, local);
        assert!(!is_default);
        assert!(onerig_core::project_config::is_approved(
            &dirs.data,
            &dirs.project,
            PROJECT_CONFIG.as_bytes()
        ));
    }

    #[test]
    fn a_declined_project_file_falls_back_to_the_global_configuration() {
        let dirs = project_dirs();
        let local = onerig_core::project_config::local_path(&dirs.project);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, PROJECT_CONFIG).unwrap();

        let (path, is_default) = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            true,
            &mut |_| false,
        )
        .unwrap();

        assert_eq!(path, dirs.global);
        assert!(is_default);
        assert!(!onerig_core::project_config::is_approved(
            &dirs.data,
            &dirs.project,
            PROJECT_CONFIG.as_bytes()
        ));
    }

    #[test]
    fn without_a_terminal_an_unapproved_project_file_stops() {
        let dirs = project_dirs();
        let local = onerig_core::project_config::local_path(&dirs.project);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, PROJECT_CONFIG).unwrap();

        let error = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            false,
            &mut |_| panic!("must not ask"),
        )
        .unwrap_err();

        assert!(error.to_string().contains("has not been approved"));
    }

    #[test]
    fn a_project_file_that_does_not_parse_names_its_path() {
        let dirs = project_dirs();
        let local = onerig_core::project_config::local_path(&dirs.project);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, "not a configuration").unwrap();

        let error = choose_config(
            None,
            &dirs.project,
            dirs.global.clone(),
            &dirs.data,
            true,
            &mut |_| panic!("must not ask"),
        )
        .unwrap_err();

        assert!(error.to_string().contains(&local.display().to_string()));
    }

    #[test]
    fn mcp_takes_its_own_session_and_stays_out_of_help() {
        let cli = Cli::try_parse_from(["onerig", "mcp", "--session", "s1"]).unwrap();
        assert!(cli.sessions.is_empty());
        assert!(matches!(
            cli.command,
            Some(Command::Mcp { session, wait_max: 120, native: false }) if session == "s1"
        ));

        let cli =
            Cli::try_parse_from(["onerig", "mcp", "--session", "s1", "--wait-max", "45"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Mcp { session, wait_max: 45, native: false }) if session == "s1"
        ));
        let cli = Cli::try_parse_from(["onerig", "mcp", "--session", "s1", "--native"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Mcp { native: true, .. })
        ));
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("mcp"), "{help}");
        assert!(!help.contains("--session <ID>"), "{help}");
    }

    #[test]
    fn session_ids_are_repeatable_and_hidden() {
        let cli = Cli::try_parse_from(["onerig", "--session", "a", "--session", "b"]).unwrap();

        assert_eq!(cli.sessions, vec!["a", "b"]);
        assert!(
            !Cli::command()
                .render_help()
                .to_string()
                .contains("--session")
        );
    }

    #[test]
    fn every_standalone_flag_passes_without_a_subcommand() {
        for args in [
            vec!["onerig", "--continue"],
            vec!["onerig", "--session", "a"],
            vec!["onerig", "--updated-from", "0.2.8"],
            vec!["onerig", "--update-failed"],
        ] {
            let cli = Cli::try_parse_from(args.clone()).unwrap();
            assert!(
                answer_early(&cli).unwrap().is_none(),
                "{args:?} was refused"
            );
        }
    }

    #[test]
    fn every_standalone_flag_names_itself_when_a_subcommand_follows() {
        for (args, flag) in [
            (vec!["onerig", "--continue", "run", "x"], "--continue"),
            (vec!["onerig", "--session", "a", "run", "x"], "--session"),
            (
                vec!["onerig", "--updated-from", "0.2.8", "run", "x"],
                "--updated-from",
            ),
            (
                vec!["onerig", "--update-failed", "run", "x"],
                "--update-failed",
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            let message = answer_early(&cli).unwrap_err().to_string();
            assert!(message.contains(flag), "{flag} missing from {message}");
        }
    }

    #[test]
    fn the_update_flags_are_hidden_and_parse() {
        let cli =
            Cli::try_parse_from(["onerig", "--updated-from", "0.2.8", "--update-failed"]).unwrap();

        assert_eq!(cli.updated_from.as_deref(), Some("0.2.8"));
        assert!(cli.update_failed);
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("--updated-from"));
        assert!(!help.contains("--update-failed"));
    }

    #[test]
    fn ids_open_that_session_even_when_a_newer_one_exists() {
        let dir = tempfile::tempdir().unwrap();
        SessionDir::create(dir.path(), "s1").unwrap();
        SessionDir::create(dir.path(), "s2").unwrap();

        let opened = open_chat_session(
            dir.path(),
            false,
            &dir.path().join("projects.toml"),
            &Reopen::Ids(vec!["s1".into()]),
        )
        .unwrap();

        assert_eq!(opened.sessions[0].1.path().file_name().unwrap(), "s1");
        assert!(
            opened.sessions[0].0.plain_folder,
            "a folder with no git repository"
        );
    }

    #[test]
    fn ids_open_every_session_as_a_tab_in_order() {
        let dir = tempfile::tempdir().unwrap();
        SessionDir::create(dir.path(), "s1").unwrap();
        SessionDir::create(dir.path(), "s2").unwrap();

        let opened = open_chat_session(
            dir.path(),
            false,
            &dir.path().join("projects.toml"),
            &Reopen::Ids(vec!["s1".into(), "s2".into()]),
        )
        .unwrap();

        let names: Vec<String> = opened
            .sessions
            .iter()
            .map(|(_, session)| {
                session
                    .path()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["s1", "s2"]);
    }

    /// The sessions the command line's `--session` values reopen, for tests
    /// that start in a plain folder.
    fn opened_from(launch: &Path, projects_path: &Path, values: &[&str]) -> OpenedSessions {
        let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
        open_chat_session(launch, false, projects_path, &Reopen::Ids(values)).unwrap()
    }

    #[test]
    fn a_plain_id_and_an_id_with_a_folder_both_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let second_tmp = tempfile::tempdir().unwrap();
        let launch = onerig_core::worktree::canonical(dir.path()).unwrap();
        let second = onerig_core::worktree::canonical(second_tmp.path()).unwrap();
        SessionDir::create(&launch, "s1").unwrap();
        SessionDir::create(&second, "p1").unwrap();
        let with_folder = format!("p1@{}", second.display());

        let opened = opened_from(
            &launch,
            &dir.path().join("projects.toml"),
            &["s1", &with_folder],
        );

        assert_eq!(opened.sessions.len(), 2);
        assert_eq!(opened.sessions[0].0.repo, launch);
        assert_eq!(opened.sessions[0].1.path().file_name().unwrap(), "s1");
        assert_eq!(opened.sessions[1].0.repo, second);
        assert!(
            opened.sessions[1].0.plain_folder,
            "the second folder is no repository"
        );
        assert_eq!(opened.sessions[1].1.path().file_name().unwrap(), "p1");
        assert!(opened.notes.is_empty(), "{:?}", opened.notes);
    }

    #[test]
    fn a_registered_folder_reopens_with_its_project_name() {
        let dir = tempfile::tempdir().unwrap();
        let second_tmp = tempfile::tempdir().unwrap();
        let launch = onerig_core::worktree::canonical(dir.path()).unwrap();
        let second = onerig_core::worktree::canonical(second_tmp.path()).unwrap();
        SessionDir::create(&second, "p1").unwrap();
        let projects_path = dir.path().join("projects.toml");
        let mut projects = Projects::default();
        projects.add("other", second.clone()).unwrap();
        projects.save(&projects_path).unwrap();
        let with_folder = format!("p1@{}", second.display());

        let opened = opened_from(&launch, &projects_path, &[&with_folder]);

        assert_eq!(opened.sessions.len(), 1);
        assert_eq!(opened.sessions[0].0.project.as_deref(), Some("other"));
    }

    #[test]
    fn a_missing_folder_is_skipped_with_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let launch = onerig_core::worktree::canonical(dir.path()).unwrap();
        SessionDir::create(&launch, "s1").unwrap();
        let missing = dir.path().join("missing");
        let with_folder = format!("p1@{}", missing.display());

        let opened = opened_from(
            &launch,
            &dir.path().join("projects.toml"),
            &["s1", &with_folder],
        );

        assert_eq!(opened.sessions.len(), 1);
        assert_eq!(opened.sessions[0].1.path().file_name().unwrap(), "s1");
        assert_eq!(opened.notes.len(), 1);
        let note = &opened.notes[0];
        assert!(note.starts_with("cannot reopen session p1 in "), "{note:?}");
        assert!(note.contains(&missing.display().to_string()), "{note:?}");
    }

    #[test]
    fn when_every_value_fails_a_new_launch_session_opens() {
        let dir = tempfile::tempdir().unwrap();
        let launch = onerig_core::worktree::canonical(dir.path()).unwrap();

        let opened = opened_from(&launch, &dir.path().join("projects.toml"), &["nope"]);

        assert_eq!(opened.sessions.len(), 1);
        assert_eq!(opened.sessions[0].0.repo, launch);
        let id = opened.sessions[0]
            .1
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_ne!(id, "nope");
        assert_eq!(opened.notes.len(), 1);
        let note = &opened.notes[0];
        assert!(note.starts_with("cannot reopen session nope: "), "{note:?}");
    }

    #[test]
    fn the_first_at_splits_the_value() {
        assert_eq!(split_session_value("id"), ("id", None));
        assert_eq!(
            split_session_value("id@/a/b"),
            ("id", Some(Path::new("/a/b")))
        );
        assert_eq!(
            split_session_value("id@/a@b"),
            ("id", Some(Path::new("/a@b")))
        );
    }

    #[test]
    fn finishing_quits_cleanly_or_hands_the_update_to_the_installer() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(
            finish_chat(chat::ChatExit::Quit, dir.path(), dir.path(), None).unwrap(),
            ExitCode::SUCCESS
        );

        let error = finish_chat(
            chat::ChatExit::Update {
                sessions: vec!["s".into()],
                from_remote: false,
            },
            &dir.path().join("onerig"),
            dir.path(),
            None,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not installed with cargo install")
        );
    }

    #[test]
    fn run_takes_a_profile_flag() {
        let cli = Cli::try_parse_from(["onerig", "run", "--profile", "cheap", "the goal"]).unwrap();

        let Some(Command::Run {
            goal,
            profile,
            branch,
            ..
        }) = cli.command
        else {
            panic!("expected a run command");
        };
        assert_eq!(goal, "the goal");
        assert_eq!(profile.as_deref(), Some("cheap"));
        assert_eq!(branch, None);
    }

    #[test]
    fn lead_takes_an_optional_lane_and_shows_in_the_help() {
        let cli = Cli::try_parse_from(["onerig", "lead"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Lead { lane: None })));

        let cli = Cli::try_parse_from(["onerig", "lead", "opus"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Lead { lane: Some(ref lane) }) if lane == "opus"
        ));
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("Open the lead in"), "{help}");
    }

    #[test]
    fn search_parses_a_query_and_read_flags() {
        let cli = Cli::try_parse_from([
            "onerig",
            "search",
            "needle",
            "--scope",
            "runs",
            "--id",
            "r1",
            "--case-sensitive",
            "--limit",
            "5",
            "--json",
        ])
        .unwrap();
        let Some(Command::Search(args)) = cli.command else {
            panic!("expected a search command");
        };
        assert_eq!(args.query.as_deref(), Some("needle"));
        assert_eq!(args.scope, "runs");
        assert_eq!(args.id.as_deref(), Some("r1"));
        assert!(args.case_sensitive);
        assert_eq!(args.limit, 5);
        assert!(args.json);
        assert_eq!(args.read, None);
        assert_eq!(args.start, 1);
        assert_eq!(args.end, None);
        assert_eq!(args.max_bytes, None);

        let cli = Cli::try_parse_from([
            "onerig",
            "search",
            "--read",
            "run",
            "--id",
            "r1",
            "--start",
            "2",
            "--end",
            "9",
            "--max-bytes",
            "512",
        ])
        .unwrap();
        let Some(Command::Search(args)) = cli.command else {
            panic!("expected a search command");
        };
        assert_eq!(args.query, None);
        assert_eq!(args.read.as_deref(), Some("run"));
        assert_eq!(args.id.as_deref(), Some("r1"));
        assert_eq!(args.start, 2);
        assert_eq!(args.end, Some(9));
        assert_eq!(args.max_bytes, Some(512));
        assert!(!args.json);
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("Search past sessions"), "{help}");
    }

    #[test]
    fn raw_takes_an_optional_lane_and_a_copass_flag() {
        let cli = Cli::try_parse_from(["onerig", "raw"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Raw {
                lane: None,
                copass: false
            })
        ));

        let cli = Cli::try_parse_from(["onerig", "raw", "work"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Raw { lane: Some(ref lane), copass: false }) if lane == "work"
        ));

        let cli = Cli::try_parse_from(["onerig", "raw", "--copass", "work"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Raw { lane: Some(ref lane), copass: true }) if lane == "work"
        ));
        assert!(Cli::command().render_help().to_string().contains("raw"));
    }

    #[cfg(unix)]
    #[test]
    fn raw_runs_the_lane_attached_and_returns_its_exit_code() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cwd = onerig_core::worktree::canonical(dir.path()).unwrap();
        let marker = cwd.join("ran.txt");
        let script = cwd.join("raw-harness.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 3\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let text = format!(
            "[roles]\nplanner = [\"w\"]\nreviewer = [\"w\"]\nworker = [\"w\"]\n\n\
             [lanes.w]\nharness = \"claude\"\nmodel = \"m\"\nbin = '{}'\n",
            script.display()
        );
        let config = config::parse(&text, true).unwrap();
        let data = tempfile::tempdir().unwrap();

        let code = run_raw(&config, &cwd, data.path(), None, false).unwrap();

        assert_eq!(code, ExitCode::from(3));
        let passed = std::fs::read_to_string(&marker).unwrap();
        assert!(passed.contains("no run is in progress"), "{passed}");

        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        let code = run_raw(&config, &cwd, data.path(), None, false).unwrap();
        assert_eq!(code, ExitCode::from(0));
    }

    #[cfg(unix)]
    #[test]
    fn raw_copass_runs_copass_in_the_folder_and_reports_its_exit() {
        use crate::raw::{PATH_LOCK, PathGuard};
        use std::os::unix::fs::PermissionsExt;

        let _lock = PATH_LOCK.lock().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let marker = bin.path().join("copass-args.txt");
        let copass = bin.path().join("copass");
        std::fs::write(
            &copass,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 3\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&copass, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _path = PathGuard::prepend(&[bin.path()]);
        let dir = tempfile::tempdir().unwrap();
        let cwd = onerig_core::worktree::canonical(dir.path()).unwrap();
        let text = "[roles]\nplanner = [\"w\"]\nreviewer = [\"w\"]\nworker = [\"w\"]\n\n\
                    [lanes.w]\nharness = \"claude\"\nmodel = \"m\"\n";
        let config = config::parse(text, true).unwrap();
        let data = tempfile::tempdir().unwrap();

        let code = run_raw(&config, &cwd, data.path(), None, true).unwrap();

        assert_eq!(code, ExitCode::from(3));
        let passed = std::fs::read_to_string(&marker).unwrap();
        assert!(
            passed.contains(&format!("--dir\n{}\n", cwd.display())),
            "{passed}"
        );
        assert!(passed.contains("--to\nclaude-code\n"), "{passed}");
        assert!(passed.contains("--exclude\nonerig\n"), "{passed}");
        assert!(
            passed.contains("Continue the work in this repository."),
            "{passed}"
        );
    }

    #[test]
    fn gateway_forwards_every_argument_before_clap_sees_it() {
        for (argv, expected) in [
            (
                vec!["gateway", "serve", "--config", "g.toml"],
                vec!["serve", "--config", "g.toml"],
            ),
            (
                vec!["gateway", "--config", "g.toml", "check"],
                vec!["--config", "g.toml", "check"],
            ),
            (vec!["gateway", "--help"], vec!["--help"]),
            (vec!["gateway"], Vec::new()),
        ] {
            let args: Vec<String> = argv.iter().map(|arg| (*arg).to_string()).collect();
            assert_eq!(gateway_arguments(&args).unwrap(), expected, "{argv:?}");
        }
        let other = vec!["run".to_string(), "the goal".to_string()];
        assert!(gateway_arguments(&other).is_none());
    }

    #[test]
    fn gateway_shows_in_the_help() {
        assert!(Cli::command().render_help().to_string().contains("gateway"));
    }

    fn profile_config() -> Config {
        let text = format!(
            "{PROJECT_CONFIG}\n[profiles.best]\nplanner = [\"plan\"]\n\
             reviewer = [\"review\"]\nworker = [\"deepseek\"]\n\n[profiles.cheap]\n\
             planner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"deepseek\"]\n"
        );
        config::parse(&text, false).unwrap()
    }

    fn run_command(profile: &str) -> Command {
        Command::Run {
            branch: None,
            goal: "the goal".into(),
            profile: Some(profile.into()),
            options: Options { plain: false },
        }
    }

    #[test]
    fn an_unknown_run_profile_is_a_usage_error_naming_the_known_profiles() {
        let error = check_run_profile(&profile_config(), &run_command("fast")).unwrap_err();

        let message = error.to_string();
        assert!(message.contains("fast"), "{message}");
        assert!(message.contains("best, cheap"), "{message}");
    }

    #[test]
    fn a_known_run_profile_and_a_run_without_one_pass_the_check() {
        let config = profile_config();

        assert!(check_run_profile(&config, &run_command("cheap")).is_ok());
        assert!(
            check_run_profile(
                &config,
                &Command::Run {
                    branch: None,
                    goal: "the goal".into(),
                    profile: None,
                    options: Options { plain: false },
                }
            )
            .is_ok()
        );
    }
}
