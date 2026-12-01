//! Builds the runner for a configuration: scripted lanes go to the fake
//! runner, every other lane to its harness adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use onerig_core::adapter::Adapter;
use onerig_core::adapter::agy::Agy;
use onerig_core::adapter::claude::Claude;
use onerig_core::adapter::codex::Codex;
use onerig_core::adapter::opencode::OpenCode;
use onerig_core::adapter::pi::Pi;
use onerig_core::config::{Config, HarnessKind, Lane};
use onerig_core::fake::FakeRunner;
use onerig_core::halt::Halt;
use onerig_core::harness::HarnessRunner;
use onerig_core::process::Limits;
use onerig_core::runner::{HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Runner};

pub struct Lanes {
    scripted: Option<FakeRunner>,
    scripted_lanes: BTreeSet<String>,
    harness: HarnessRunner,
    guard_warning: Option<String>,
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
            ),
            guard_warning,
        })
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
    for name in lanes_in_roles(config) {
        let lane = &config.lanes[name];
        if lane.is_off() || lane.is_manual() {
            continue;
        }
        if lane.harness == HarnessKind::Fake {
            sorted.scripted_lanes.insert(name.clone());
            sorted.script = lane.script.clone().or(sorted.script);
        } else {
            sorted
                .adapters
                .insert(name.clone(), adapter_for(name, lane, data_home)?);
        }
    }
    Ok(sorted)
}

/// Every lane named in a role, once, planner first.
pub fn lanes_in_roles(config: &Config) -> Vec<&String> {
    let roles = &config.roles;
    let mut names: Vec<&String> = Vec::new();
    for name in roles
        .planner
        .iter()
        .chain(&roles.reviewer)
        .chain(&roles.worker)
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn adapter_for(name: &str, lane: &Lane, data_home: &Path) -> anyhow::Result<Box<dyn Adapter>> {
    match lane.harness {
        HarnessKind::Claude => Ok(Box::new(Claude::new(lane))),
        HarnessKind::Codex => Ok(Box::new(Codex::new(name, lane, data_home))),
        HarnessKind::Agy => Ok(Box::new(Agy::new(lane))),
        HarnessKind::OpenCode => Ok(Box::new(OpenCode::new(lane))),
        HarnessKind::Pi => Ok(Box::new(Pi::new(name, lane, data_home))),
        HarnessKind::Fake => bail!("lane {name}: a scripted lane has no harness adapter"),
    }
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
        self.pick(lane).run(lane, job, on_spawn, on_event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config;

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
    fn scripted_lanes_go_to_the_fake_runner_and_manual_lanes_need_nothing() {
        let script = script();
        let config = config_with("\"w\", \"gemini\"", "", script.path());
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(
            lanes.quota("w"),
            Some(QuotaReport {
                remaining_fraction: 0.5,
                reset_at: None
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
        let opencode = "\n[lanes.flash]\nharness = \"opencode\"\nmodel = \"opencode-go/deepseek-v4.1-flash\"\n";
        let config = config_with("\"flash\"", opencode, script.path());
        let stop = Halt::new();

        let mut lanes = Lanes::build(&config, &stop, Path::new("."), Path::new("/data")).unwrap();

        assert_eq!(lanes.quota("flash"), None);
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
}
