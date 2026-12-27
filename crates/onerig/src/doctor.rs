//! `onerig doctor`: one line per lane on whether it can run. It makes no
//! model call; manual and off lanes are not probed. After the lane lines it
//! says when a harness program is out of date and how to update it the way it
//! was installed; that never changes whether the report is ready.

use std::path::Path;

use onerig_core::adapter::Spawn;
use onerig_core::config::Config;
use onerig_core::quota::{self, QuotaStore};
use onerig_core::runner::{ProbeError, Runner};

use crate::harness_update::{self, Install, InstallMethod};
use crate::lanes::lanes_in_roles;

/// What `report` needs from the machine to say whether a program is current.
pub trait Checker: Sync {
    /// Resolves a lane's `bin`, canonicalising it and reading a shim or a
    /// Homebrew install receipt when there is one.
    fn inspect(&self, bin: &str) -> Option<Install>;
    /// Runs the package manager's question and returns its stdout lines.
    fn latest(&self, spawn: &Spawn, cwd: &Path) -> Result<Vec<String>, String>;
}

/// The report lines, and whether every probed lane is ready. `checker` is
/// `None` when the update check is turned off. Quota reports come from the
/// runner when it has one, else from the store under `data_home`.
pub fn report(
    config: &Config,
    runner: &mut dyn Runner,
    data_home: &Path,
    checker: Option<&dyn Checker>,
) -> (Vec<String>, bool) {
    let mut ready = true;
    let mut probed = Vec::new();
    let names = lanes_in_roles(config);
    let now = quota::now_ms();
    let store = QuotaStore::read(data_home);
    let gateway = onerig_core::gateway::View::read(data_home, now);
    let mut lines: Vec<String> = names
        .iter()
        .map(|name| {
            let lane = &config.lanes[*name];
            let status = if lane.is_off() {
                "off".to_string()
            } else if lane.is_manual() {
                "manual, not probed".to_string()
            } else {
                match runner.preflight(name) {
                    Ok(probe) => {
                        // The out-of-date check knows the known harnesses only.
                        if lane.harness != onerig_core::config::HarnessKind::Command {
                            probed.push(Probed {
                                harness: lane.harness.name(),
                                bin: lane.bin.clone(),
                                version: probe.version.clone(),
                            });
                        }
                        with_quota(
                            format!("ok {}", probe.version),
                            runner,
                            config,
                            name,
                            &store,
                            &gateway,
                            now,
                        )
                    }
                    Err(error) => {
                        ready = false;
                        probe_failure(name, lane, &error)
                    }
                }
            };
            let budget = onerig_core::budget::panel_text(data_home, name, lane, now)
                .map(|text| format!("; {text}"))
                .unwrap_or_default();
            format!("{name:<10} {:<6} {status}{budget}", lane.harness.name())
        })
        .collect();
    let mut gateway_lines = gateway.doctor_lines(
        names
            .iter()
            .map(|name| &config.lanes[*name])
            .filter(|lane| !lane.is_off()),
        now,
    );
    gateway_lines.extend(onerig_core::gateway::silent_gateways(
        &gateway,
        names
            .iter()
            .map(|name| (*name, &config.lanes[*name]))
            .filter(|(_, lane)| !lane.is_off()),
    ));
    if !gateway_lines.is_empty() {
        lines.push(String::new());
        lines.extend(gateway_lines);
    }
    if let Some(checker) = checker {
        let updates = update_lines(&probed, checker);
        if !updates.is_empty() {
            lines.push(String::new());
            lines.extend(updates);
        }
    }
    (lines, ready)
}

/// A lane's probe failure. An account lane that is not signed in names the
/// command that signs it in, instead of the harness's own login.
fn probe_failure(name: &str, lane: &onerig_core::config::Lane, error: &ProbeError) -> String {
    if lane.account.is_some() && matches!(error, ProbeError::NotLoggedIn(_)) {
        return format!("failed: not logged in; run `onerig login {name}`");
    }
    format!("failed: {error}")
}

/// A lane whose probe succeeded, kept for the update lines.
struct Probed {
    harness: &'static str,
    bin: String,
    version: String,
}

impl Checker for harness_update::Checks {
    fn inspect(&self, bin: &str) -> Option<Install> {
        harness_update::Checks::inspect(self, bin)
    }

    fn latest(&self, spawn: &Spawn, cwd: &Path) -> Result<Vec<String>, String> {
        harness_update::Checks::latest(self, spawn, cwd)
    }
}

/// One line per distinct resolved program, checked on its own thread so the
/// whole report waits about one check.
fn update_lines(probed: &[Probed], checker: &dyn Checker) -> Vec<String> {
    let groups = group_by_program(probed, checker);
    if groups.is_empty() {
        return Vec::new();
    }
    let home = std::env::home_dir().unwrap_or_default();
    std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .iter()
            .map(|group| scope.spawn(|| line_for(group, checker, &home)))
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect()
    })
}

struct Group<'a> {
    probed: &'a Probed,
    install: Install,
}

fn group_by_program<'a>(probed: &'a [Probed], checker: &dyn Checker) -> Vec<Group<'a>> {
    let mut groups: Vec<Group<'a>> = Vec::new();
    for probed in probed {
        let Some(install) = checker.inspect(&probed.bin) else {
            continue;
        };
        if groups
            .iter()
            .any(|group| group.install.path == install.path)
        {
            continue;
        }
        groups.push(Group { probed, install });
    }
    groups
}

fn line_for(group: &Group<'_>, checker: &dyn Checker, home: &Path) -> Option<String> {
    let install = &group.install;
    let method = harness_update::apply_tap(
        harness_update::install_method(
            group.probed.harness,
            &install.path,
            install.shim_text.as_deref(),
        ),
        install.receipt.as_deref(),
    );
    let installed = harness_update::installed_version(&group.probed.version);
    let latest = if matches!(method, InstallMethod::Agy) || installed.is_none() {
        Ok(String::new())
    } else {
        let (spawn, cwd) = harness_update::latest_spawn(&method)?;
        checker
            .latest(&spawn, &cwd)
            .and_then(|output| harness_update::latest_from(&method, &output))
    };
    Some(harness_update::update_line(
        group.probed.harness,
        &install.path,
        home,
        &group.probed.version,
        latest,
        &method,
    ))
}

fn with_quota(
    status: String,
    runner: &mut dyn Runner,
    config: &Config,
    lane: &str,
    store: &QuotaStore,
    gateway: &onerig_core::gateway::View,
    now: u64,
) -> String {
    let Some(config_lane) = config.lanes.get(lane) else {
        return status;
    };
    // A lane on our gateway leaves its quota to the group line below.
    if gateway.is_ours(config_lane) {
        return status;
    }
    if let Some(report) = runner.quota(lane) {
        return quota_line(status, &report, None);
    }
    match quota::current_for_lane(config_lane, store, gateway, now) {
        Some((report, seen_at)) => {
            quota_line(status, &report, Some(quota::seen_ago_text(seen_at, now)))
        }
        None => status,
    }
}

/// `ok 2.1.330, 14% of 7-day left (seen 2 h ago), resets Tue 13:00`.
fn quota_line(
    status: String,
    report: &onerig_core::runner::QuotaReport,
    seen: Option<String>,
) -> String {
    let mut line = format!("{status}, {}", quota::describe(report));
    if let Some(seen) = seen {
        line.push_str(&format!(" (seen {seen})"));
    }
    if let Some(reset_at) = report.reset_at {
        line.push_str(&format!(", {}", quota::reset_text(reset_at)));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use onerig_core::config;
    use onerig_core::runner::{
        HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, QuotaWindow, QuotaWindowReport,
    };

    fn report_without_store(
        config: &Config,
        runner: &mut dyn Runner,
        checker: Option<&dyn Checker>,
    ) -> (Vec<String>, bool) {
        let data = tempfile::tempdir().unwrap();
        report(config, runner, data.path(), checker)
    }

    struct Answers;

    impl Runner for Answers {
        fn preflight(&mut self, lane: &str) -> Result<Probe, ProbeError> {
            match lane {
                "plan" => Ok(Probe {
                    version: "2.1.330".into(),
                }),
                _ => Err(ProbeError::NotLoggedIn(
                    "DEEPSEEK_API_KEY is not set".into(),
                )),
            }
        }

        fn quota(&mut self, lane: &str) -> Option<QuotaReport> {
            (lane == "plan").then_some(QuotaReport {
                remaining_fraction: 0.42,
                reset_at: None,
                window: None,
                overage: false,
            })
        }

        fn run(
            &mut self,
            _: &str,
            _: &Job,
            _: &mut dyn FnMut(i32),
            _: &mut dyn FnMut(HarnessEvent),
        ) -> Outcome {
            unreachable!("doctor never runs a job")
        }
    }

    /// The real adapter under the real runner, with a stand-in `codex` that
    /// answers the two probe calls: a gateway lane must show `ok` without a key.
    #[test]
    fn a_stored_quota_report_appears_in_the_lane_line() {
        let config = config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan"]

[lanes.plan]
harness = "claude"
bin = "claude"
model = "sonnet"
"#,
            false,
        )
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let now = onerig_core::quota::now_ms();
        let reset = now + 3 * 86_400_000;
        let mut store = QuotaStore::default();
        store.record(
            "claude:default",
            &[QuotaWindowReport {
                window: QuotaWindow::SevenDay,
                remaining_fraction: 0.14,
                reset_at: Some(reset),
            }],
            false,
            now - 2 * 3_600_000,
        );
        store.save(data.path()).unwrap();

        let (lines, ready) = report(&config, &mut Probes, data.path(), None);

        assert!(ready);
        assert_eq!(
            lines,
            [format!(
                "plan       claude ok 2.1.330 (Claude Code), 14% of 7-day left (seen 2 h ago), {}",
                onerig_core::quota::reset_text(reset)
            )]
        );
    }

    #[test]
    fn a_stored_window_past_its_reset_is_not_shown() {
        let config = config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan"]

[lanes.plan]
harness = "claude"
bin = "claude"
model = "sonnet"
"#,
            false,
        )
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let now = onerig_core::quota::now_ms();
        let mut store = QuotaStore::default();
        store.record(
            "claude:default",
            &[QuotaWindowReport {
                window: QuotaWindow::SevenDay,
                remaining_fraction: 0.14,
                reset_at: Some(now - 1),
            }],
            false,
            now - 2 * 3_600_000,
        );
        store.save(data.path()).unwrap();

        let (lines, _) = report(&config, &mut Probes, data.path(), None);

        assert_eq!(lines, ["plan       claude ok 2.1.330 (Claude Code)"]);
    }

    fn ours_config() -> Config {
        config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan"]

[lanes.plan]
harness = "claude"
bin = "claude"
model = "g"
base_url = "http://127.0.0.1:4610"
"#,
            false,
        )
        .unwrap()
    }

    fn ours_status(now: u64) -> onerig_core::gateway::Status {
        onerig_core::gateway::Status {
            v: 1,
            pid: 4242,
            listen: "127.0.0.1:4610".into(),
            updated_at: now,
            groups: BTreeMap::from([(
                "g".to_string(),
                onerig_core::gateway::GroupStatus {
                    api: "messages".into(),
                    members: vec![onerig_core::gateway::MemberStatus {
                        name: "key".into(),
                        vendor: "api.anthropic.com".into(),
                        state: onerig_core::gateway::MemberState::Ready,
                        until: None,
                        retry_at: None,
                        reason: None,
                    }],
                },
            )]),
        }
    }

    #[test]
    fn an_ours_lane_shows_its_lane_line_and_then_its_group() {
        let config = ours_config();
        let data = tempfile::tempdir().unwrap();
        let now = onerig_core::quota::now_ms();
        onerig_core::gateway::write_endpoint(data.path(), "127.0.0.1:4610").unwrap();
        onerig_core::gateway::write_status(data.path(), &ours_status(now)).unwrap();
        let mut store = QuotaStore::default();
        store.record(
            &quota::pool_key(&config.lanes["plan"]),
            &[QuotaWindowReport {
                window: QuotaWindow::SevenDay,
                remaining_fraction: 0.14,
                reset_at: Some(now + 3 * 86_400_000),
            }],
            false,
            now,
        );
        store.save(data.path()).unwrap();

        let (lines, ready) = report(&config, &mut Probes, data.path(), None);

        assert_eq!(
            lines,
            [
                "plan       claude ok 2.1.330 (Claude Code)",
                "",
                "gateway g (messages): key ready",
            ]
        );
        assert!(ready);
    }

    #[test]
    fn an_ours_lane_without_a_status_file_says_the_gateway_is_not_running() {
        let config = ours_config();
        let data = tempfile::tempdir().unwrap();
        onerig_core::gateway::write_endpoint(data.path(), "127.0.0.1:4610").unwrap();

        let (lines, ready) = report(&config, &mut Probes, data.path(), None);

        assert_eq!(
            lines,
            [
                "plan       claude ok 2.1.330 (Claude Code)",
                "",
                "gateway: onerig-gateway is not running",
            ]
        );
        assert!(ready);
    }

    #[cfg(unix)]
    #[test]
    fn a_gateway_codex_lane_is_ok_and_asks_for_no_key() {
        use std::os::unix::fs::PermissionsExt;

        use crate::lanes::Lanes;
        use onerig_core::halt::Halt;

        let dir = tempfile::tempdir().unwrap();
        // Doctor names a gateway that takes no connection, so this one does.
        let gateway = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = gateway.local_addr().unwrap();
        let bin = dir.path().join("codex");
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --version) echo 'codex-cli 0.171.0' ;;\n\
             exec) printf '      --json\\n' ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = config::parse(
            &format!(
                "[roles]\nplanner = [\"pool\"]\nreviewer = [\"pool\"]\nworker = [\"pool\"]\n\n\
                 [lanes.pool]\nharness = \"codex\"\nprovider = \"gateway\"\n\
                 model = \"group/gpt-anywhere\"\nbase_url = \"http://{address}\"\n\
                 bin = '{}'\n",
                bin.display()
            ),
            false,
        )
        .unwrap();
        let mut lanes = Lanes::build(&config, &Halt::new(), dir.path(), dir.path()).unwrap();

        let (lines, ready) = report_without_store(&config, &mut lanes, None);

        assert_eq!(lines, ["pool       codex  ok codex-cli 0.171.0"]);
        assert!(ready);
        assert!(!lines[0].to_lowercase().contains("key"), "{:?}", lines);
    }

    #[cfg(unix)]
    #[test]
    fn a_gateway_opencode_lane_is_ok_and_asks_for_nothing_else() {
        use std::os::unix::fs::PermissionsExt;

        use crate::lanes::Lanes;
        use onerig_core::halt::Halt;

        let dir = tempfile::tempdir().unwrap();
        // Doctor names a gateway that takes no connection, so this one does.
        let gateway = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = gateway.local_addr().unwrap();
        let bin = dir.path().join("opencode");
        std::fs::write(&bin, "#!/bin/sh\necho 'opencode 2.4.1'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = config::parse(
            &format!(
                "[roles]\nplanner = [\"pool\"]\nreviewer = [\"pool\"]\nworker = [\"pool\"]\n\n\
                 [lanes.pool]\nharness = \"opencode\"\n\
                 model = \"group/coder-anywhere\"\nbase_url = \"http://{address}\"\n\
                 bin = '{}'\n",
                bin.display()
            ),
            false,
        )
        .unwrap();
        let mut lanes = Lanes::build(&config, &Halt::new(), dir.path(), dir.path()).unwrap();

        let (lines, ready) = report_without_store(&config, &mut lanes, None);

        assert_eq!(lines, ["pool       opencode ok opencode 2.4.1"]);
        assert!(ready);
    }

    #[test]
    fn every_lane_gets_one_line_and_a_failed_probe_makes_the_report_unready() {
        let config = config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["deepseek", "gemini", "spare"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"

[lanes.gemini]
harness = "agy"
model = "m"

[lanes.spare]
harness = "agy"
model = "m"
mode = "off"
"#,
            false,
        )
        .unwrap();

        let (lines, ready) = report_without_store(&config, &mut Answers, None);

        assert_eq!(
            lines,
            [
                "plan       claude ok 2.1.330, 42% quota left",
                "deepseek   codex  failed: DEEPSEEK_API_KEY is not set",
                "gemini     agy    manual, not probed",
                "spare      agy    off",
            ]
        );
        assert!(!ready);
    }

    struct NoUpdates;

    impl Checker for NoUpdates {
        fn inspect(&self, _: &str) -> Option<Install> {
            panic!("a command lane must not be checked for updates")
        }

        fn latest(&self, _: &Spawn, _: &Path) -> Result<Vec<String>, String> {
            panic!("a command lane must not be checked for updates")
        }
    }

    #[test]
    fn a_command_lane_is_probed_but_skips_the_out_of_date_check() {
        let config = config::parse(
            r#"
[roles]
planner = ["local"]
reviewer = ["local"]
worker = ["local"]

[lanes.local]
harness = "command"
command = ["llm", "-m", "qwen-coder"]
"#,
            false,
        )
        .unwrap();

        let (lines, ready) = report_without_store(&config, &mut Probes, Some(&NoUpdates));

        assert_eq!(lines, ["local      command ok unknown"]);
        assert!(ready);
    }

    struct LoggedOut;

    impl Runner for LoggedOut {
        fn preflight(&mut self, _: &str) -> Result<Probe, ProbeError> {
            Err(ProbeError::NotLoggedIn(
                "Claude Code is not logged in; run `claude auth login`".into(),
            ))
        }

        fn quota(&mut self, _: &str) -> Option<QuotaReport> {
            None
        }

        fn run(
            &mut self,
            _: &str,
            _: &Job,
            _: &mut dyn FnMut(i32),
            _: &mut dyn FnMut(HarnessEvent),
        ) -> Outcome {
            unreachable!("doctor never runs a job")
        }
    }

    #[test]
    fn an_account_lane_that_is_not_signed_in_names_onerig_login() {
        let config = config::parse(
            r#"
[roles]
planner = ["work"]
reviewer = ["work"]
worker = ["work"]

[lanes.work]
harness = "claude"
model = "opus"
account = "work"
"#,
            false,
        )
        .unwrap();

        let (lines, ready) = report_without_store(&config, &mut LoggedOut, None);

        assert_eq!(
            lines,
            ["work       claude failed: not logged in; run `onerig login work`"]
        );
        assert!(!ready);
    }

    /// Probes answer by lane name; `broken` fails.
    struct Probes;
    impl Runner for Probes {
        fn preflight(&mut self, lane: &str) -> Result<Probe, ProbeError> {
            let version = match lane {
                "plan" => "2.1.330 (Claude Code)",
                "work" => "opencode 2.4.1",
                "up" => "codex-cli 0.171.0",
                "old" => "0.9.1",
                "fail" => "codex-cli 0.5.0",
                "gemini" => "agy 1.5.14",
                "local" => "unknown",
                "dup-a" | "dup-b" => "opencode 2.5.0",
                "broken" => return Err(ProbeError::NotLoggedIn("no key".into())),
                other => panic!("unexpected lane {other}"),
            };
            Ok(Probe {
                version: version.into(),
            })
        }

        fn quota(&mut self, _: &str) -> Option<QuotaReport> {
            None
        }

        fn run(
            &mut self,
            _: &str,
            _: &Job,
            _: &mut dyn FnMut(i32),
            _: &mut dyn FnMut(HarnessEvent),
        ) -> Outcome {
            unreachable!("doctor never runs a job")
        }
    }

    struct Fake {
        installs: BTreeMap<&'static str, Install>,
        answers: BTreeMap<String, Result<Vec<String>, String>>,
    }

    impl Checker for Fake {
        fn inspect(&self, bin: &str) -> Option<Install> {
            self.installs.get(bin).cloned()
        }

        fn latest(&self, spawn: &Spawn, _: &Path) -> Result<Vec<String>, String> {
            self.answers
                .get(&spawn.args.join(" "))
                .cloned()
                .unwrap_or_else(|| Err("no fake answer".into()))
        }
    }

    fn install(path: PathBuf) -> Install {
        Install {
            path,
            shim_text: None,
            receipt: None,
        }
    }

    fn updates_config() -> Config {
        config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["work"]
worker = ["up", "old", "fail", "gemini", "spare", "manual", "broken", "dup-a", "dup-b"]

[lanes.plan]
harness = "claude"
bin = "claude"
model = "sonnet"

[lanes.work]
harness = "opencode"
bin = "opencode"
model = "m"

[lanes.up]
harness = "codex"
bin = "codex"
model = "m"

[lanes.old]
harness = "pi"
bin = "pi"
model = "m"
base_url = "https://proxy.invalid/v1"
accept_vendor_terms_risk = true

[lanes.fail]
harness = "codex"
bin = "fail-codex"
model = "m"

[lanes.gemini]
harness = "agy"
bin = "agy"
model = "m"
mode = "direct"
quota_group = "G"
accept_vendor_terms_risk = true

[lanes.spare]
harness = "agy"
bin = "spare"
model = "m"
mode = "off"

[lanes.manual]
harness = "agy"
bin = "manual"
model = "m"

[lanes.broken]
harness = "claude"
bin = "broken"
model = "sonnet"

[lanes.dup-a]
harness = "opencode"
bin = "dup-a"
model = "m"

[lanes.dup-b]
harness = "opencode"
bin = "dup-b"
model = "m"
"#,
            false,
        )
        .unwrap()
    }

    fn fake() -> Fake {
        let home = std::env::home_dir().unwrap();
        let mut installs = BTreeMap::new();
        installs.insert(
            "claude",
            install(home.join(".local/share/claude/versions/2.1.330")),
        );
        installs.insert(
            "opencode",
            install(home.join(".npm-global/lib/node_modules/opencode-ai/bin/opencode")),
        );
        installs.insert(
            "codex",
            install(PathBuf::from(
                "/opt/homebrew/Cellar/codex/0.171.0/bin/codex",
            )),
        );
        installs.insert("pi", install(PathBuf::from("/usr/bin/pi")));
        installs.insert("fail-codex", install(PathBuf::from("/opt/fail/bin/codex")));
        installs.insert("agy", install(PathBuf::from("/usr/bin/agy")));
        installs.insert("dup-a", install(PathBuf::from("/opt/dup/opencode")));
        installs.insert("dup-b", install(PathBuf::from("/opt/dup/opencode")));
        installs.insert(
            "broken",
            install(home.join(".local/share/claude/versions/9.9.9")),
        );
        installs.insert("spare", install(PathBuf::from("/usr/bin/spare")));
        installs.insert("manual", install(PathBuf::from("/usr/bin/manual")));

        let answers = BTreeMap::from([
            (
                "view @anthropic-ai/claude-code version".to_string(),
                Ok(vec!["2.1.342".to_string()]),
            ),
            (
                "view @openai/codex version".to_string(),
                Err("npm not found".to_string()),
            ),
            (
                "view @mariozechner/pi-coding-agent version".to_string(),
                Ok(vec!["1.0.0".to_string()]),
            ),
            (
                "view opencode-ai version".to_string(),
                Ok(vec!["2.5.0".to_string()]),
            ),
            (
                "info --json=v2 homebrew/core/codex".to_string(),
                Ok(vec![
                    r#"{"formulae":[{"versions":{"stable":"0.171.0"}}]}"#.to_string(),
                ]),
            ),
        ]);
        Fake { installs, answers }
    }

    #[cfg(unix)]
    #[test]
    fn update_lines_follow_the_lane_lines_once_per_program_and_never_change_ready() {
        let config = updates_config();
        let fake = fake();

        let (lines, ready) = report_without_store(&config, &mut Probes, Some(&fake));

        let updates: Vec<&str> = lines[lines.len() - 8..]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            updates,
            [
                "",
                "claude 2.1.330 (~/.local/share/claude/versions/2.1.330): 2.1.342 is out; \
                 it updates itself, or run `claude update`",
                "opencode 2.4.1 (~/.npm-global/lib/node_modules/opencode-ai/bin/opencode): \
                 2.5.0 is out; it updates itself, or run `npm install -g opencode-ai@latest`",
                "codex 0.171.0 (/opt/homebrew/Cellar/codex/0.171.0/bin/codex): up to date",
                "pi 0.9.1 (/usr/bin/pi): 1.0.0 is out; update it the way you installed it",
                "codex 0.5.0 (/opt/fail/bin/codex): could not check (npm not found)",
                "agy 1.5.14: updates itself",
                "opencode 2.5.0 (/opt/dup/opencode): up to date",
            ]
        );
        assert_eq!(
            lines.iter().filter(|line| line.starts_with("agy ")).count(),
            1
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("claude "))
                .count(),
            1
        );
        assert!(!ready, "the broken probe still makes doctor unready");
    }

    #[test]
    fn an_outdated_program_leaves_a_ready_report_ready() {
        let config = updates_config();
        let fake = fake();

        let (_, ready) = report_without_store(&config, &mut Probes, Some(&fake));

        assert!(!ready);

        let only_ok = config::parse(
            r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan"]

[lanes.plan]
harness = "claude"
bin = "claude"
model = "sonnet"
"#,
            false,
        )
        .unwrap();

        let (lines, ready) = report_without_store(&only_ok, &mut Probes, Some(&fake));

        assert!(ready);
        assert!(
            lines.last().unwrap().contains("2.1.342 is out"),
            "{lines:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn with_the_check_off_no_update_line_or_blank_line_is_printed() {
        let config = updates_config();
        let fake = fake();

        let (lines, _) = report_without_store(&config, &mut Probes, None);

        assert_eq!(lines.len(), 11);
        assert!(!lines.iter().any(|line| line.is_empty()));
        assert!(!lines.iter().any(|line| line.contains(" is out")));
        assert!(!lines.iter().any(|line| line.contains("up to date")));
        assert!(!lines.iter().any(|line| line.contains("updates itself")));

        let (with_fake, _) = report_without_store(&config, &mut Probes, Some(&fake));
        assert!(with_fake.len() > lines.len());
    }
}
