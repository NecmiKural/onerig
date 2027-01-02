//! Builds the runner for a configuration: scripted lanes go to the fake
//! runner, every other lane to its harness adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use onerig_core::adapter::agy::Agy;
use onerig_core::adapter::claude::Claude;
use onerig_core::adapter::cline::Cline;
use onerig_core::adapter::codex::Codex;
use onerig_core::adapter::command::Command as CommandAdapter;
use onerig_core::adapter::copilot::Copilot;
use onerig_core::adapter::freehand::Freehand;
use onerig_core::adapter::goose::Goose;
use onerig_core::adapter::opencode::OpenCode;
use onerig_core::adapter::pi::Pi;
use onerig_core::adapter::{self, Adapter};
use onerig_core::budget;
use onerig_core::config::{self, Config, HarnessKind, Lane};
use onerig_core::fake::FakeRunner;
use onerig_core::halt::Halt;
use onerig_core::harness::HarnessRunner;
use onerig_core::process::Limits;
use onerig_core::quota::now_ms;
use onerig_core::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Runner, Usage,
};

pub struct Lanes {
    scripted: Option<FakeRunner>,
    scripted_lanes: BTreeSet<String>,
    harness: HarnessRunner,
    guard_warning: Option<String>,
    /// The lanes that have a budget; every job goes through `Lanes`, so what a
    /// planner, a reviewer, a worker or the lead uses counts on its lane.
    budgeted: BTreeMap<String, Lane>,
    data_home: PathBuf,
}

/// The binary's path, read once at start (design section 6.8).
static EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Remembers the path `main` read and canonicalised; a second set is ignored.
pub fn remember_exe(path: PathBuf) {
    let _ = EXE.set(path);
}

fn exe_or_current(remembered: Option<&PathBuf>) -> std::io::Result<PathBuf> {
    match remembered {
        Some(path) => Ok(path.clone()),
        None => std::env::current_exe(),
    }
}

impl Lanes {
    /// `data_home` is where lanes that need a directory of their own keep it.
    pub fn build(
        config: &Config,
        stop: &Halt,
        cwd: &Path,
        data_home: &Path,
    ) -> anyhow::Result<Lanes> {
        let Sorted {
            adapters,
            scripted_lanes,
            script,
        } = sort_lanes(config, data_home)?;
        let scripted = match script {
            Some(path) => {
                Some(FakeRunner::new(&path, stop.clone()).context("cannot load the fake script")?)
            }
            None => None,
        };
        let (guard, guard_warning) =
            match onerig_core::guard::install(data_home, &exe_or_current(EXE.get())?) {
                Ok(dir) => (Some(dir), None),
                Err(error) => (
                    None,
                    Some(format!(
                        "worker guard not installed: {error}; workers run without the PATH guard"
                    )),
                ),
            };
        let limits = Limits {
            idle: config.run.idle_timeout,
            total: config.run.job_timeout,
        };
        let keep_raw = std::env::var("ONERIG_KEEP_RAW_LOGS").is_ok_and(|value| value == "1");
        Ok(Lanes {
            scripted,
            scripted_lanes,
            harness: HarnessRunner::new(
                adapters,
                limits,
                stop.clone(),
                cwd.to_path_buf(),
                guard,
                keep_raw,
            )
            .with_worker_push(config.run.worker_push),
            guard_warning,
            budgeted: config
                .lanes
                .iter()
                .filter(|(_, lane)| lane.budget.is_some())
                .map(|(name, lane)| (name.clone(), lane.clone()))
                .collect(),
            data_home: data_home.to_path_buf(),
        })
    }

    /// Pauses harness idle timeouts while `pause` is held (used by lead turns).
    pub fn with_idle_pause(mut self, pause: onerig_core::process::IdlePause) -> Lanes {
        self.harness = self.harness.with_idle_pause(pause);
        self
    }

    /// Why the worker `PATH` guard is missing, when it could not be installed.
    pub fn guard_warning(&self) -> Option<&str> {
        self.guard_warning.as_deref()
    }

    fn pick(&mut self, lane: &str) -> &mut dyn Runner {
        match (&mut self.scripted, self.scripted_lanes.contains(lane)) {
            (Some(scripted), true) => scripted,
            _ => &mut self.harness,
        }
    }

    /// Runs a job only while its lane's budget has room, and counts what the
    /// job used. A spent budget ends it as a spent quota does, so every chain
    /// goes on with its next lane.
    fn run_on_budget(
        &mut self,
        (name, lane): (&str, &Lane),
        job: &Job,
        on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> Outcome {
        if let Some(spent) = budget::blocked(&self.data_home, name, lane, now_ms()) {
            return Outcome::Failed {
                kind: FailureKind::Quota,
                message: format!("lane {name}: {}", spent.reason),
                reset_at: spent.until,
            };
        }
        let mut usage = Usage::default();
        let mut session = None;
        let outcome = self.pick(name).run(name, job, on_spawn, &mut |event| {
            match &event {
                HarnessEvent::Usage(reported) => usage.add(*reported),
                HarnessEvent::Session { id } => session = Some(id.clone()),
                _ => {}
            }
            on_event(event);
        });
        // The job's answer must not be lost because its usage cannot be written.
        let _ = budget::record(
            &self.data_home,
            name,
            lane,
            job,
            session.as_deref(),
            usage,
            now_ms(),
        );
        outcome
    }
}

/// The lanes a run can start, sorted by who runs them.
struct Sorted {
    adapters: BTreeMap<String, Box<dyn Adapter>>,
    scripted_lanes: BTreeSet<String>,
    script: Option<PathBuf>,
}

fn sort_lanes(config: &Config, data_home: &Path) -> anyhow::Result<Sorted> {
    let mut sorted = Sorted {
        adapters: BTreeMap::new(),
        scripted_lanes: BTreeSet::new(),
        script: None,
    };
    // A kibitzer lane sits in no role chain, and a run still starts it before
    // every task's first attempt, so its adapter has to exist beside the
    // chains' own (`[run] kibitzer`, kibitzer design section 4).
    let mut names: Vec<&String> = lanes_in_roles(config);
    if let Some(kibitzer) = config.run.kibitzer.as_ref()
        && config.lanes.contains_key(kibitzer)
        && !names.contains(&kibitzer)
    {
        names.push(kibitzer);
    }
    for name in names {
        let lane = &config.lanes[name];
        if lane.is_off() || lane.is_manual() {
            continue;
        }
        if lane.harness == HarnessKind::Fake {
            sorted.scripted_lanes.insert(name.clone());
            sorted.script = lane.script.clone().or(sorted.script);
        } else {
            sorted.adapters.insert(
                name.clone(),
                adapter_for(name, lane, data_home, config.run.worker_push)?,
            );
        }
    }
    Ok(sorted)
}

/// Every lane named in a role, lead included, once, planner first.
pub fn lanes_in_roles(config: &Config) -> Vec<&String> {
    let roles = &config.roles;
    let mut names: Vec<&String> = Vec::new();
    for name in roles
        .planner
        .iter()
        .chain(&roles.reviewer)
        .chain(&roles.worker)
        .chain(&roles.lead)
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn adapter_for(
    name: &str,
    lane: &Lane,
    data_home: &Path,
    worker_push: bool,
) -> anyhow::Result<Box<dyn Adapter>> {
    match lane.harness {
        HarnessKind::Claude => Ok(Box::new(
            Claude::new(lane, data_home).with_worker_push(worker_push),
        )),
        HarnessKind::Codex => Ok(Box::new(Codex::new(name, lane, data_home))),
        HarnessKind::Agy => Ok(Box::new(Agy::new(lane))),
        HarnessKind::OpenCode => Ok(Box::new(
            OpenCode::new(lane, data_home).with_worker_push(worker_push),
        )),
        HarnessKind::Pi => Ok(Box::new(Pi::new(name, lane, data_home))),
        // The capture showed that a one-shot Hermes turn runs in the Hermes
        // gateway, so killing the CLI leaves the turn and its commands running.
        HarnessKind::Hermes => bail!(
            "lane {name}: onerig does not run Hermes lanes: a one-shot Hermes turn runs in the \
             Hermes gateway, which onerig cannot stop, so a stopped job could keep editing the \
             worktree (docs/designs/hermes/design_draft.md section 3.10)"
        ),
        HarnessKind::Copilot => Ok(Box::new(Copilot::new(lane))),
        HarnessKind::Freehand => Ok(Box::new(Freehand::new(lane))),
        HarnessKind::Cline => Ok(Box::new(Cline::new(lane, data_home))),
        HarnessKind::Goose => Ok(Box::new(Goose::new(lane, data_home))),
        HarnessKind::Command => Ok(Box::new(CommandAdapter::new(lane))),
        HarnessKind::Fake => bail!("lane {name}: a scripted lane has no harness adapter"),
    }
}

/// One `onerig login` command, described but not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// The account folder the command signs in to.
    pub home: PathBuf,
}

/// What `onerig login <lane>` runs for `lane`, or why it cannot sign it in.
/// It starts nothing, so it is tested without a terminal or a harness.
pub fn login_command(name: &str, lane: &Lane, data_home: &Path) -> Result<LoginCommand, String> {
    let args: &[&str] = match lane.harness {
        HarnessKind::Claude => &["auth", "login"],
        HarnessKind::Codex => &["login"],
        HarnessKind::OpenCode => &["auth", "login"],
        HarnessKind::Cline => &["auth"],
        HarnessKind::Goose => &["configure"],
        HarnessKind::Agy
        | HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Freehand
        | HarnessKind::Copilot
        | HarnessKind::Command
        | HarnessKind::Fake => {
            let harness = lane.harness.name();
            return Err(format!(
                "lane {name}: {harness} has no login command onerig can run; sign in with \
                 {harness} itself"
            ));
        }
    };
    let Some(account) = lane.account.as_deref() else {
        let harness = lane.harness.name();
        return Err(format!(
            "lane {name} uses {harness}'s usual login; sign in with {harness} itself"
        ));
    };
    let home = config::account_home(data_home, lane.harness, account);
    Ok(LoginCommand {
        program: lane.bin.clone().into(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        env_set: adapter::account_env(lane.harness, &home),
        env_remove: adapter::account_removals(lane.harness)
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
        home,
    })
}

/// The warnings section 10 and section 15 of the design ask for: one when
/// onerig itself will drive `agy`, one when a `pi` lane sends code to
/// Microsoft 365 Copilot. Both are returned, joined by a newline.
pub fn vendor_terms_warning(config: &Config) -> Option<String> {
    let mut agy = None;
    let mut pi = None;
    for name in lanes_in_roles(config) {
        let lane = &config.lanes[name];
        if lane.is_off() || lane.is_manual() {
            continue;
        }
        match lane.harness {
            HarnessKind::Agy if agy.is_none() => agy = Some(vendor_warning(name, AGY_MESSAGE)),
            HarnessKind::Pi if pi.is_none() => pi = Some(vendor_warning(name, PI_MESSAGE)),
            _ => {}
        }
    }
    let warnings: Vec<String> = agy.into_iter().chain(pi).collect();
    (!warnings.is_empty()).then(|| warnings.join("\n"))
}

const AGY_MESSAGE: &str = "drives agy directly. Google's Antigravity terms and FAQ treat \
                           driving agy from another agent on a consumer sign-in as a breach \
                           that can lead to account suspension; you enabled it at your own risk.";

const PI_MESSAGE: &str = "sends code to Microsoft 365 Copilot through an unofficial proxy on \
                          your work account; your employer's policy or Microsoft's terms may \
                          forbid this.";

fn vendor_warning(name: &str, message: &str) -> String {
    format!("onerig: warning: lane {name} {message}")
}

/// Warns when `max_cost_usd` is set but no lane in the run can report a cost
/// or work one out from its tokens, so the brake could never fire, and when a
/// lane has a budget in dollars and no cost to count against it.
pub fn cost_warning(config: &Config, data_home: &Path) -> Option<String> {
    let running: Vec<(&String, bool)> = lanes_in_roles(config)
        .into_iter()
        .filter(|name| !config.lanes[*name].is_off() && !config.lanes[*name].is_manual())
        .map(|name| (name, has_cost(name, &config.lanes[name], data_home)))
        .collect();
    let mut warnings = Vec::new();
    if let Some(max) = config.run.max_cost_usd
        && !running.iter().any(|(_, has_cost)| *has_cost)
    {
        warnings.push(format!(
            "onerig: warning: max_cost_usd = {max} is set, but no lane in this run reports or \
             can work out a cost; the brake cannot stop the run"
        ));
    }
    let in_dollars = |name: &String| config.lanes[name].budget.is_some_and(|b| b.usd.is_some());
    for (name, _) in running
        .iter()
        .filter(|(name, has_cost)| !has_cost && in_dollars(name))
    {
        warnings.push(format!(
            "onerig: warning: lane {name} has a budget in dollars, but its harness reports no \
             cost; give the lane a price or a budget in tokens, or the budget cannot stop it"
        ));
    }
    (!warnings.is_empty()).then(|| warnings.join("\n"))
}

/// Whether a job on the lane has a cost: from its price or from its harness.
fn has_cost(name: &str, lane: &Lane, data_home: &Path) -> bool {
    lane.price.is_some()
        || adapter_for(name, lane, data_home, false).is_ok_and(|a| a.reports_cost())
}

impl Runner for Lanes {
    fn preflight(&mut self, lane: &str) -> Result<Probe, ProbeError> {
        self.pick(lane).preflight(lane)
    }

    fn quota(&mut self, lane: &str) -> Option<QuotaReport> {
        self.pick(lane).quota(lane)
    }

    fn run(
        &mut self,
        lane: &str,
        job: &Job,
        on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> Outcome {
        match self.budgeted.get(lane).cloned() {
            Some(budgeted) => self.run_on_budget((lane, &budgeted), job, on_spawn, on_event),
            None => self.pick(lane).run(lane, job, on_spawn, on_event),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{self, CodexProvider, Mode};
    use onerig_core::gateway;
    use onerig_core::runner::Role;

    fn claude_gateway_lane(base_url: &str) -> Lane {
        let text = format!(
            "[roles]\nplanner = [\"gw\"]\nreviewer = [\"gw\"]\nworker = [\"gw\"]\n\n\
             [lanes.gw]\nharness = \"claude\"\nmodel = \"group/opus\"\nbase_url = \"{base_url}\"\n"
        );
        config::parse(&text, true).unwrap().lanes["gw"].clone()
    }

    fn config_with(worker: &str, extra: &str, script: &Path) -> Config {
        let text = format!(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [{worker}]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.w]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.gemini]\nharness = \"agy\"\nmodel = \"m\"\n{extra}",
            script.display()
        );
        config::parse(&text, true).unwrap()
    }

    fn script() -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            r#"{ "quota": { "w": { "remaining_fraction": 0.5, "reset_at": null } }, "steps": [] }"#,
        )
        .unwrap();
        file
    }

    #[test]
    fn a_lane_that_is_ours_sends_the_gateway_token_and_any_other_the_fallback() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(gateway::dir(data.path())).unwrap();
        std::fs::write(
            gateway::endpoint_path(data.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610"}"#,
        )
        .unwrap();
        std::fs::write(gateway::token_path(data.path()), "abc").unwrap();
        let job = Job {
            role: Role::Worker,
            prompt: String::new(),
            cwd: PathBuf::from("/w"),
            run_dir: PathBuf::from("/r"),
            raw_log: PathBuf::from("/r/raw.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        };

        for (base_url, expected) in [
            ("http://127.0.0.1:4610", "abc"),
            ("http://127.0.0.1:3425", "onerig"),
        ] {
            let lane = claude_gateway_lane(base_url);
            let adapter = adapter_for("gw", &lane, data.path(), false).unwrap();
            let spawn = adapter.spawn(&job);
            assert!(
                spawn
                    .env_set
                    .contains(&("ANTHROPIC_AUTH_TOKEN".to_string(), expected.to_string())),
                "{base_url}: {:?}",
                spawn.env_set
            );
        }
    }

    #[test]
    fn scripted_lanes_go_to_the_fake_runner_and_manual_lanes_need_nothing() {
        let script = script();
        let config = config_with("\"w\", \"gemini\"", "", script.path());
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(
            lanes.quota("w"),
            Some(QuotaReport {
                remaining_fraction: 0.5,
                reset_at: None,
                window: None,
                overage: false,
            })
        );
        assert_eq!(lanes.quota("plan"), None);
    }

    #[test]
    fn a_direct_agy_lane_gets_its_adapter_and_a_warning() {
        let script = script();
        let direct = "mode = \"direct\"\nquota_group = \"G\"\naccept_vendor_terms_risk = true\n";
        let config = config_with("\"gemini\"", direct, script.path());
        let manual = config_with("\"gemini\"", "", script.path());
        let stop = Halt::new();

        assert!(Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).is_ok());
        assert!(
            vendor_terms_warning(&config)
                .unwrap()
                .contains("lane gemini drives agy directly")
        );
        assert_eq!(vendor_terms_warning(&manual), None);
    }

    #[test]
    fn a_codex_lane_gets_its_adapter() {
        let script = script();
        let codex = "\n[lanes.deepseek]\nharness = \"codex\"\nmodel = \"deepseek-flash\"\n";
        let config = config_with("\"deepseek\"", codex, script.path());
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(lanes.quota("deepseek"), None);
    }

    #[test]
    fn an_opencode_lane_gets_its_adapter() {
        let script = script();
        let opencode = "\n[lanes.flash]\nharness = \"opencode\"\nmodel = \"opencode/big-pickle\"\n";
        let config = config_with("\"flash\"", opencode, script.path());
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(lanes.quota("flash"), None);
    }

    #[test]
    fn a_command_lane_gets_its_adapter() {
        let text = r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["local"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.local]
harness = "command"
command = ["llm", "-m", "qwen-coder"]
"#;
        let config = config::parse(text, false).unwrap();
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(lanes.quota("local"), None);
    }

    fn can_move_to_a_thread<T: Send>() {}

    #[cfg(unix)]
    #[test]
    fn a_successful_guard_install_leaves_no_warning() {
        let data = tempfile::tempdir().unwrap();
        let script = script();
        let config = config_with("\"w\"", "", script.path());

        let lanes = Lanes::build(&config, &Halt::new(), Path::new("."), data.path()).unwrap();

        assert_eq!(lanes.guard_warning(), None);
        assert!(data.path().join("onerig").join("guard").is_dir());
    }

    #[test]
    fn a_failed_guard_install_keeps_the_lanes_and_warns() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let script = script();
        let config = config_with("\"w\"", "", script.path());

        let lanes = Lanes::build(&config, &Halt::new(), Path::new("."), file.path()).unwrap();

        let warning = lanes.guard_warning().expect("install must fail");
        assert!(warning.contains("worker guard not installed"));
        assert!(warning.contains("workers run without the PATH guard"));
    }

    #[test]
    fn the_lanes_runner_can_move_to_a_worker_thread() {
        can_move_to_a_thread::<Lanes>();
    }

    #[test]
    fn the_remembered_exe_wins_over_the_running_binary() {
        let remembered = PathBuf::from("/somewhere/onerig");

        assert_eq!(exe_or_current(Some(&remembered)).unwrap(), remembered);
        assert_eq!(
            exe_or_current(None).unwrap(),
            std::env::current_exe().unwrap()
        );
    }

    const PI_LANE: &str = "\n[lanes.m365]\nharness = \"pi\"\nmodel = \"gpt-5.5-think-deeper\"\n\
                           base_url = \"http://127.0.0.1:4143/v1\"\naccept_vendor_terms_risk = true\n";

    const PI_WARNING: &str = "onerig: warning: lane m365 sends code to Microsoft 365 Copilot \
                              through an unofficial proxy on your work account; your employer's \
                              policy or Microsoft's terms may forbid this.";

    fn config_with_pi(extra: &str) -> Config {
        let text = format!(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"m365\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n{PI_LANE}{extra}"
        );
        config::parse(&text, true).unwrap()
    }

    #[test]
    fn a_pi_lane_gets_its_adapter_and_warns_about_microsoft() {
        let config = config_with_pi("");
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(lanes.quota("m365"), None);
        assert_eq!(vendor_terms_warning(&config).as_deref(), Some(PI_WARNING));
    }

    #[test]
    fn a_hermes_lane_is_refused_because_onerig_cannot_stop_a_turn_in_the_hermes_gateway() {
        let text = "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"h\"]\n\n\
                    [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
                    [lanes.h]\nharness = \"hermes\"\nmodel = \"deepseek-v4-flash\"\n";
        let config = config::parse(text, false).unwrap();

        let error = adapter_for("h", &config.lanes["h"], Path::new("/data"), false)
            .err()
            .unwrap()
            .to_string();

        assert!(error.starts_with("lane h: "), "{error}");
        assert!(error.contains("gateway"), "{error}");
        assert!(error.contains("cannot stop"), "{error}");
        assert!(error.contains("section 3.10"), "{error}");
        assert!(sort_lanes(&config, Path::new("/data")).is_err());
        assert_eq!(vendor_terms_warning(&config), None);
    }

    fn login_lane(harness: HarnessKind, account: Option<&str>) -> Lane {
        Lane {
            harness,
            bin: harness.name().into(),
            provider: (harness == HarnessKind::Codex).then_some(CodexProvider::Openai),
            model: Some("m".into()),
            base_url: None,
            account: account.map(str::to_string),
            effort: None,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: Vec::new(),
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
            budget: None,
        }
    }

    #[test]
    fn login_runs_each_harnesss_own_command_with_the_account_folder() {
        let cases = [
            (
                HarnessKind::Claude,
                vec!["auth", "login"],
                "CLAUDE_CONFIG_DIR",
                vec!["CLAUDE_CODE_OAUTH_TOKEN"],
            ),
            (
                HarnessKind::Codex,
                vec!["login"],
                "CODEX_HOME",
                vec!["CODEX_API_KEY", "OPENAI_API_KEY"],
            ),
            (
                HarnessKind::OpenCode,
                vec!["auth", "login"],
                "XDG_DATA_HOME",
                vec!["ANTHROPIC_API_KEY", "OPENAI_API_KEY"],
            ),
            (
                HarnessKind::Cline,
                vec!["auth"],
                "CLINE_DATA_DIR",
                vec![
                    "ANTHROPIC_API_KEY",
                    "CLINE_API_KEY",
                    "OPENAI_API_KEY",
                    "OPENROUTER_API_KEY",
                ],
            ),
            (
                HarnessKind::Goose,
                vec!["configure"],
                "GOOSE_PATH_ROOT",
                vec![
                    "ANTHROPIC_API_KEY",
                    "DEEPSEEK_API_KEY",
                    "GOOGLE_API_KEY",
                    "OPENAI_API_KEY",
                    "OPENROUTER_API_KEY",
                ],
            ),
        ];
        for (harness, args, variable, removed) in cases {
            let lane = login_lane(harness, Some("work"));

            let command = login_command("work", &lane, Path::new("/data")).unwrap();

            assert_eq!(command.program, PathBuf::from(harness.name()));
            assert_eq!(command.args, args, "{}", harness.name());
            assert_eq!(
                command.home,
                Path::new("/data")
                    .join("onerig/accounts")
                    .join(harness.name())
                    .join("work")
            );
            assert_eq!(
                command.env_set[0],
                (variable.to_string(), command.home.display().to_string())
            );
            // goose's keyring is one for every folder, so an account leaves it.
            let more: &[(String, String)] = match harness {
                HarnessKind::Goose => &[("GOOSE_DISABLE_KEYRING".into(), "1".into())],
                _ => &[],
            };
            assert_eq!(&command.env_set[1..], more);
            assert_eq!(command.env_remove, removed, "{}", harness.name());
        }
    }

    #[test]
    fn login_refuses_a_lane_without_an_account_and_a_harness_without_a_login() {
        let error = login_command(
            "plain",
            &login_lane(HarnessKind::Claude, None),
            Path::new("/data"),
        )
        .unwrap_err();
        assert_eq!(
            error,
            "lane plain uses claude's usual login; sign in with claude itself"
        );

        for harness in [
            HarnessKind::Agy,
            HarnessKind::Pi,
            HarnessKind::Hermes,
            HarnessKind::Copilot,
        ] {
            let error =
                login_command("x", &login_lane(harness, None), Path::new("/data")).unwrap_err();
            assert!(
                error.contains("has no login command"),
                "{harness:?}: {error}"
            );
        }
    }

    #[test]
    fn max_cost_warns_when_no_lane_can_report_or_work_out_a_cost() {
        let text = r#"
[run]
max_cost_usd = 5.0

[roles]
planner = ["d"]
reviewer = ["d"]
worker = ["d"]

[lanes.d]
harness = "codex"
model = "deepseek-flash"
"#;
        let mut config = config::parse(text, false).unwrap();
        let data = Path::new("/data");

        let warning = cost_warning(&config, data).unwrap();
        assert!(warning.contains("max_cost_usd = 5"), "{warning}");

        config.lanes.get_mut("d").unwrap().price = Some(config::Price {
            input: Some(0.27),
            output: None,
            cache_read: None,
            cache_write: None,
        });
        assert_eq!(cost_warning(&config, data), None);
    }

    #[test]
    fn a_dollar_budget_warns_on_a_lane_that_has_no_cost() {
        let text = |budget: &str| {
            format!(
                "[roles]\nplanner = [\"c\"]\nreviewer = [\"c\"]\nworker = [\"d\", \"c\"]\n\n\
                 [lanes.c]\nharness = \"claude\"\nmodel = \"sonnet\"\n\
                 budget = {{ usd = 5, per = \"day\" }}\n\n\
                 [lanes.d]\nharness = \"codex\"\nmodel = \"m\"\n{budget}\n"
            )
        };
        let warning = |budget: &str| {
            let config = config::parse(&text(budget), false).unwrap();
            cost_warning(&config, Path::new("/data"))
        };

        let shown = warning("budget = { usd = 5, per = \"day\" }").unwrap();
        assert!(shown.contains("lane d has a budget in dollars"), "{shown}");
        assert_eq!(shown.lines().count(), 1, "{shown}");
        assert_eq!(warning("budget = { tokens = 5, per = \"day\" }"), None);
        assert_eq!(
            warning("budget = { usd = 5, per = \"day\" }\nprice = { input = 0.1 }"),
            None
        );
    }

    #[test]
    fn a_lane_at_its_budget_starts_no_job_and_says_when_it_can_again() {
        let data = tempfile::tempdir().unwrap();
        let script = data.path().join("script.json");
        let step = r#"{ "lane": "w", "usage": { "input": 60 },
                        "outcome": { "type": "done", "text": "ok", "structured": null } }"#;
        std::fs::write(
            &script,
            format!("{{ \"steps\": [{step}, {step}, {step}] }}"),
        )
        .unwrap();
        let mut config = config_with("\"w\"", "", &script);
        config.lanes.get_mut("w").unwrap().budget = Some(config::Budget {
            usd: None,
            tokens: Some(100),
            per: config::Period::Day,
        });
        let job = Job {
            role: Role::Worker,
            prompt: String::new(),
            cwd: data.path().to_path_buf(),
            run_dir: data.path().to_path_buf(),
            raw_log: data.path().join("raw.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        };
        let build = || Lanes::build(&config, &Halt::new(), Path::new("."), data.path()).unwrap();
        let mut lanes = build();
        let mut seen = 0;
        let mut run = |lanes: &mut Lanes| lanes.run("w", &job, &mut |_| {}, &mut |_| seen += 1);

        assert!(matches!(run(&mut lanes), Outcome::Done { .. }));
        assert!(matches!(run(&mut lanes), Outcome::Done { .. }));
        // The sum is in a file, so another onerig stops at it too.
        for mut lanes in [lanes, build()] {
            let Outcome::Failed {
                kind,
                message,
                reset_at,
            } = run(&mut lanes)
            else {
                panic!("the lane went over its budget");
            };
            assert_eq!(kind, FailureKind::Quota);
            assert_eq!(message, "lane w: budget used up, 120 of 100 tokens a day");
            assert!(reset_at.is_some_and(|at| at > now_ms()));
        }
        assert_eq!(seen, 2, "the usage events still reach the caller");
    }

    #[test]
    fn max_cost_is_quiet_when_a_lane_reports_cost_or_is_unset() {
        let text = r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan"]

[lanes.plan]
harness = "claude"
model = "sonnet"
"#;
        let mut config = config::parse(text, false).unwrap();
        assert_eq!(cost_warning(&config, Path::new("/data")), None);

        config.run.max_cost_usd = Some(5.0);
        assert_eq!(cost_warning(&config, Path::new("/data")), None);
    }

    #[test]
    fn an_agy_warning_and_a_pi_warning_are_both_returned() {
        let direct = "mode = \"direct\"\nquota_group = \"G\"\naccept_vendor_terms_risk = true\n";
        let text = format!(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"gemini\", \"m365\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.gemini]\nharness = \"agy\"\nmodel = \"m\"\n{direct}{PI_LANE}"
        );
        let config = config::parse(&text, true).unwrap();

        let warning = vendor_terms_warning(&config).unwrap();
        let lines: Vec<&str> = warning.lines().collect();

        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("lane gemini drives agy directly"));
        assert_eq!(lines[1], PI_WARNING);
    }

    #[test]
    fn a_kibitzer_lane_gets_its_adapter_though_no_chain_names_it() {
        let text = "[run]\nkibitzer = \"kb\"\n\n\
                    [roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"plan\"]\n\n\
                    [lanes.plan]\nharness = \"command\"\ncommand = [\"answer\"]\n\n\
                    [lanes.kb]\nharness = \"command\"\ncommand = [\"answer\"]\n";
        let config = config::parse(text, true).unwrap();

        assert!(
            !lanes_in_roles(&config)
                .iter()
                .any(|name| name.as_str() == "kb"),
            "the lane is in no chain"
        );
        assert!(
            sort_lanes(&config, Path::new("/data"))
                .unwrap()
                .adapters
                .contains_key("kb"),
            "a run still starts it before every task"
        );
    }

    #[test]
    fn a_lead_only_lane_gets_its_adapter() {
        let text = "[roles]\nplanner = ['plan']\nreviewer = ['plan']\nworker = ['plan']\n\
                    lead = ['claude']\n\n\
                    [lanes.plan]\nharness = 'claude'\nmodel = 'sonnet'\n\n\
                    [lanes.claude]\nharness = 'claude'\nmodel = 'opus'\n";
        let config = config::parse(text, true).unwrap();

        assert_eq!(
            lanes_in_roles(&config)
                .into_iter()
                .filter(|name| name.as_str() == "claude")
                .count(),
            1
        );
        assert!(
            sort_lanes(&config, Path::new("/data"))
                .unwrap()
                .adapters
                .contains_key("claude")
        );
    }

    #[cfg(unix)]
    #[test]
    fn with_idle_pause_keeps_a_silent_command_lane_alive_while_held() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let text = "[roles]\nplanner = ['cmd']\nreviewer = ['cmd']\nworker = ['cmd']\n\n\
                    [lanes.cmd]\nharness = 'command'\n\
                    command = ['/bin/sh', '-c', 'sleep 0.5; echo ok']\n";
        let mut config = config::parse(text, true).unwrap();
        config.lanes.get_mut("cmd").unwrap().idle_timeout =
            Some(std::time::Duration::from_millis(200));
        let pause = onerig_core::process::IdlePause::new();
        let guard = pause.enter();
        let mut lanes = Lanes::build(&config, &Halt::new(), dir.path(), data.path())
            .unwrap()
            .with_idle_pause(pause);
        let job = Job {
            role: onerig_core::runner::Role::Planner,
            prompt: String::new(),
            cwd: dir.path().to_path_buf(),
            run_dir: dir.path().to_path_buf(),
            raw_log: dir.path().join("raw.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        };

        let outcome = std::thread::scope(|scope| {
            let running = scope.spawn(|| lanes.run("cmd", &job, &mut |_| {}, &mut |_| {}));
            std::thread::sleep(std::time::Duration::from_millis(450));
            drop(guard);
            running.join().unwrap()
        });

        assert_eq!(
            outcome,
            Outcome::Done {
                text: "ok".into(),
                structured: None,
            }
        );
    }
}
