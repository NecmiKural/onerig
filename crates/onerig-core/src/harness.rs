//! The real `Runner`: one adapter per lane, run through the process driver.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::adapter::{Adapter, Output, Spawn};
use crate::halt::Halt;
use crate::loop_guard::LoopGuard;
use crate::process::{self, Ended, Limits};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role, Runner,
};

/// Probes and quota calls must answer within this time.
const PROBE_LIMIT: Duration = Duration::from_secs(30);

pub struct HarnessRunner {
    adapters: BTreeMap<String, Box<dyn Adapter>>,
    limits: Limits,
    stop: Halt,
    /// Working directory of probe and quota calls: the main checkout.
    probe_cwd: PathBuf,
    /// The guard scripts' directory, put on a worker job's `PATH`.
    guard: Option<PathBuf>,
    /// Keep every job's raw output, not only a failed one's.
    keep_raw: bool,
    /// `[run] worker_push`: the guard lets a worker job's `git push` through.
    worker_push: bool,
    /// Shared pause flag that suspends a job's idle timer during active waits.
    idle_pause: Option<process::IdlePause>,
}

impl HarnessRunner {
    pub fn new(
        adapters: BTreeMap<String, Box<dyn Adapter>>,
        limits: Limits,
        stop: Halt,
        probe_cwd: PathBuf,
        guard: Option<PathBuf>,
        keep_raw: bool,
    ) -> HarnessRunner {
        HarnessRunner {
            adapters,
            limits,
            stop,
            probe_cwd,
            guard,
            keep_raw,
            worker_push: false,
            idle_pause: None,
        }
    }

    /// Hands the guard a job's `worker_push` setting; `[run] worker_push`.
    pub fn with_worker_push(mut self, push_allowed: bool) -> HarnessRunner {
        self.worker_push = push_allowed;
        self
    }

    /// Suspends the idle timer of every job while `pause` has a guard held.
    pub fn with_idle_pause(mut self, pause: process::IdlePause) -> HarnessRunner {
        self.idle_pause = Some(pause);
        self
    }

    /// Runs a probe or quota call; `Err` when it gives no output to judge.
    fn quick(&self, spawn: &Spawn) -> Result<Output, String> {
        let limits = Limits {
            idle: PROBE_LIMIT,
            total: PROBE_LIMIT,
        };
        match process::run(
            spawn,
            &self.probe_cwd,
            limits,
            &self.stop,
            &mut |_| {},
            &mut |_| {},
        ) {
            Ended::Exited(output) => Ok(output),
            Ended::SpawnFailed(message) => Err(message),
            Ended::IdleTimeout(_) | Ended::JobTimeout(_) => Err(format!(
                "`{}` did not answer within {} s",
                spawn.program.display(),
                PROBE_LIMIT.as_secs()
            )),
            Ended::Stopped(_) | Ended::Aborted(_) => Err("stopped".to_string()),
        }
    }
}

impl Runner for HarnessRunner {
    fn preflight(&mut self, lane: &str) -> Result<Probe, ProbeError> {
        let adapter = self
            .adapters
            .get(lane)
            .ok_or_else(|| ProbeError::Missing(format!("lane {lane} has no adapter")))?;
        let outputs = adapter
            .probe_spawns()
            .iter()
            .map(|spawn| self.quick(spawn))
            .collect::<Result<Vec<_>, _>>()
            .map_err(ProbeError::Missing)?;
        adapter.probe_result(&outputs)
    }

    fn quota(&mut self, lane: &str) -> Option<QuotaReport> {
        let adapter = self.adapters.get(lane)?;
        if let Some(report) = adapter.quota() {
            return Some(report);
        }
        let output = self.quick(&adapter.quota_spawn()?).ok()?;
        adapter.quota_result(&output)
    }

    fn run(
        &mut self,
        lane: &str,
        job: &Job,
        on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> Outcome {
        let Some(adapter) = self.adapters.get(lane) else {
            return Outcome::failed(FailureKind::Unknown, format!("lane {lane} has no adapter"));
        };
        let spawn = with_guard(
            adapter.spawn(job),
            self.guard.as_deref(),
            job,
            self.worker_push,
        );
        let limits = Limits {
            idle: adapter.idle_timeout().unwrap_or(self.limits.idle),
            total: self.limits.total,
        };
        // A run already holds this; a planner's or lead's turn in the chat does not.
        let _awake = crate::awake::hold();
        let abort = AtomicBool::new(false);
        let mut guard = (job.role == Role::Worker).then(LoopGuard::new);
        let control = process::RunControl {
            stop: &self.stop,
            abort: &abort,
            idle_pause: self.idle_pause.as_ref(),
        };
        let ended =
            process::run_controlled(&spawn, &job.cwd, limits, control, on_spawn, &mut |line| {
                handle_line(adapter.as_ref(), line, guard.as_mut(), &abort, on_event);
            });
        adapter.finish(job).into_iter().for_each(&mut *on_event);
        if let Some(usage) = adapter.job_usage(job) {
            on_event(HarnessEvent::Usage(usage));
        }
        let aborted_reason = guard.as_ref().and_then(LoopGuard::tripped);
        let (outcome, output) = judge(adapter.as_ref(), job, ended, limits, aborted_reason);
        let failed = matches!(&outcome, Outcome::Failed { .. });
        if let Some(output) = &output
            && (failed || self.keep_raw)
        {
            // The raw output only helps a person diagnose the job; not
            // being able to keep it changes nothing about the run.
            let _ = write_raw_log(&job.raw_log, output);
        }
        outcome
    }
}

/// Worker jobs get the guard scripts first on `PATH` and the job's root, so
/// the scripts can tell a safe `rm` from a destructive one. Adapter entries
/// come first, so these win.
fn with_guard(spawn: Spawn, guard: Option<&Path>, job: &Job, worker_push: bool) -> Spawn {
    let Some(dir) = guard.filter(|_| job.role == Role::Worker) else {
        return spawn;
    };
    let mut spawn = spawn;
    spawn.env_set.push(("PATH".to_string(), guard_path(dir)));
    spawn.env_set.push((
        "ONERIG_GUARD_DIR".to_string(),
        dir.to_string_lossy().into_owned(),
    ));
    spawn.env_set.push((
        "ONERIG_GUARD_ROOT".to_string(),
        job.cwd.to_string_lossy().into_owned(),
    ));
    if worker_push {
        spawn
            .env_set
            .push(("ONERIG_GUARD_PUSH".to_string(), "1".to_string()));
    }
    spawn
}

/// The guard directory, then the process's own `PATH`.
fn guard_path(dir: &Path) -> String {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).map_or_else(
        |_| dir.to_string_lossy().into_owned(),
        |joined| joined.to_string_lossy().into_owned(),
    )
}

fn handle_line(
    adapter: &dyn Adapter,
    line: &str,
    guard: Option<&mut LoopGuard>,
    abort: &AtomicBool,
    on_event: &mut dyn FnMut(HarnessEvent),
) {
    let events = adapter.parse(line);
    if let Some(guard) = guard
        && guard.observe_line(&events, line).is_some()
    {
        abort.store(true, Ordering::Relaxed);
    }
    events.into_iter().for_each(on_event);
}

/// The outcome of an ended job, with its output when there is one.
fn judge(
    adapter: &dyn Adapter,
    job: &Job,
    ended: Ended,
    limits: Limits,
    aborted_reason: Option<&str>,
) -> (Outcome, Option<Output>) {
    match ended {
        Ended::Exited(output) => (adapter.outcome(job, &output), Some(output)),
        Ended::IdleTimeout(output) => timed_out(
            |output| adapter.outcome(job, output),
            output,
            format!("no output for {}", minutes(limits.idle)),
        ),
        Ended::JobTimeout(output) => timed_out(
            |output| adapter.outcome(job, output),
            output,
            format!("still running after {}", minutes(limits.total)),
        ),
        Ended::Stopped(output) => (
            Outcome::failed(FailureKind::Unknown, "stopped".to_string()),
            Some(output),
        ),
        Ended::Aborted(output) => (
            Outcome::failed(
                FailureKind::Unknown,
                aborted_reason.unwrap_or("stopped").to_string(),
            ),
            Some(output),
        ),
        Ended::SpawnFailed(message) => (Outcome::failed(FailureKind::Unknown, message), None),
    }
}

/// A job its limits stopped by time. A harness that already printed its
/// finished result is done, not timed out: Claude Code keeps its process alive
/// while a background task of its own runs past the final result, and the
/// answer it printed must not be thrown away as "no output".
fn timed_out(
    finished: impl FnOnce(&Output) -> Outcome,
    output: Output,
    message: String,
) -> (Outcome, Option<Output>) {
    let outcome = finished(&output);
    match outcome {
        Outcome::Done { .. } => (outcome, Some(output)),
        Outcome::Failed { .. } => (Outcome::failed(FailureKind::Timeout, message), Some(output)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::runner::Role;
    use std::sync::Mutex;

    /// Runs `sh -c <script>`; each stdout line becomes a text event, and the
    /// outcome is Done for exit 0. The whole module drives `/bin/sh`, so it is
    /// Unix-only.
    struct Shell {
        script: &'static str,
        probes: Vec<&'static str>,
        quota: Option<&'static str>,
        usage: Option<crate::runner::Usage>,
    }

    fn sh(script: &str) -> Spawn {
        Spawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Spawn::default()
        }
    }

    impl Adapter for Shell {
        fn probe_spawns(&self) -> Vec<Spawn> {
            self.probes.iter().map(|script| sh(script)).collect()
        }

        fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
            Ok(Probe {
                version: outputs
                    .iter()
                    .flat_map(|o| o.stdout.clone())
                    .collect::<Vec<_>>()
                    .join("+"),
            })
        }

        fn quota_spawn(&self) -> Option<Spawn> {
            self.quota.map(sh)
        }

        fn quota_result(&self, output: &Output) -> Option<QuotaReport> {
            Some(QuotaReport {
                remaining_fraction: output.stdout.first()?.parse().ok()?,
                reset_at: None,
                window: None,
                overage: false,
            })
        }

        fn spawn(&self, _job: &Job) -> Spawn {
            sh(self.script)
        }

        fn parse(&self, line: &str) -> Vec<HarnessEvent> {
            vec![HarnessEvent::Text {
                text: line.to_string(),
            }]
        }

        fn outcome(&self, _job: &Job, output: &Output) -> Outcome {
            match output.exit_code {
                Some(0) => Outcome::Done {
                    text: output.stdout.join("\n"),
                    structured: None,
                },
                _ => Outcome::failed(FailureKind::Unknown, "exit".to_string()),
            }
        }

        fn job_usage(&self, _job: &Job) -> Option<crate::runner::Usage> {
            self.usage
        }

        fn finish(&self, job: &Job) -> Vec<HarnessEvent> {
            let id = job.resume.clone();
            id.map(|id| HarnessEvent::Session { id })
                .into_iter()
                .collect()
        }
    }

    fn runner(adapter: Shell, limits: Limits) -> HarnessRunner {
        runner_with(adapter, limits, false)
    }

    fn runner_with(adapter: Shell, limits: Limits, keep_raw: bool) -> HarnessRunner {
        let adapters: BTreeMap<String, Box<dyn Adapter>> =
            BTreeMap::from([("lane".to_string(), Box::new(adapter) as Box<dyn Adapter>)]);
        HarnessRunner::new(
            adapters,
            limits,
            Halt::new(),
            std::env::temp_dir(),
            None,
            keep_raw,
        )
    }

    fn shell(script: &'static str) -> Shell {
        Shell {
            script,
            probes: vec![],
            quota: None,
            usage: None,
        }
    }

    const ROOMY: Limits = Limits {
        idle: Duration::from_secs(10),
        total: Duration::from_secs(10),
    };

    fn job(dir: &Path) -> Job {
        Job {
            role: Role::Worker,
            prompt: String::new(),
            cwd: dir.to_path_buf(),
            run_dir: dir.to_path_buf(),
            raw_log: dir.join("raw-1.log"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        }
    }

    #[test]
    fn a_job_streams_its_events_reports_its_group_and_ends_with_the_adapters_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let events = Mutex::new(Vec::new());
        let mut groups = Vec::new();

        let outcome = runner(shell("echo one; echo two"), ROOMY).run(
            "lane",
            &job(dir.path()),
            &mut |pgid| groups.push(pgid),
            &mut |event| events.lock().unwrap().push(event),
        );

        assert_eq!(
            outcome,
            Outcome::Done {
                text: "one\ntwo".into(),
                structured: None
            }
        );
        assert_eq!(events.lock().unwrap().len(), 2);
        assert_eq!(groups.len(), 1);
        assert!(!dir.path().join("raw-1.log").exists());
    }

    /// Unix is covered end to end, with a helper program in place of the
    /// system's.
    #[cfg(windows)]
    #[test]
    fn a_job_keeps_the_computer_awake_while_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        crate::awake::enable();
        let mut asked = Vec::new();

        runner(shell("echo one"), ROOMY).run("lane", &job(dir.path()), &mut |_| {}, &mut |_| {
            asked.push(crate::awake::asked())
        });

        assert_eq!(asked, [true]);
        assert!(!crate::awake::asked());
    }

    #[test]
    fn a_job_reports_the_usage_its_adapter_reads_after_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let usage = crate::runner::Usage {
            input: 5,
            output: 2,
            cache_read: 3,
            cache_write: 0,
            cost_micros: None,
        };
        let adapter = Shell {
            usage: Some(usage),
            ..shell("echo one")
        };
        let events = Mutex::new(Vec::new());

        runner(adapter, ROOMY).run("lane", &job(dir.path()), &mut |_| {}, &mut |event| {
            events.lock().unwrap().push(event)
        });

        assert_eq!(
            *events.lock().unwrap(),
            [
                HarnessEvent::Text { text: "one".into() },
                HarnessEvent::Usage(usage),
            ]
        );
    }

    #[test]
    fn a_failed_job_keeps_its_raw_output() {
        let dir = tempfile::tempdir().unwrap();

        let outcome = runner(shell("echo out; echo err >&2; exit 4"), ROOMY).run(
            "lane",
            &job(dir.path()),
            &mut |_| {},
            &mut |_| {},
        );

        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
        let raw = std::fs::read_to_string(dir.path().join("raw-1.log")).unwrap();
        assert_eq!(
            raw,
            "exit code: 4\n--- stdout ---\nout\n--- stderr (tail) ---\nerr\n"
        );
    }

    #[test]
    fn keep_raw_writes_the_output_of_a_successful_job() {
        let dir = tempfile::tempdir().unwrap();

        let outcome = runner_with(shell("echo out; echo err >&2"), ROOMY, true).run(
            "lane",
            &job(dir.path()),
            &mut |_| {},
            &mut |_| {},
        );

        assert!(matches!(outcome, Outcome::Done { .. }));
        let raw = std::fs::read_to_string(dir.path().join("raw-1.log")).unwrap();
        assert_eq!(
            raw,
            "exit code: 0\n--- stdout ---\nout\n--- stderr (tail) ---\nerr\n"
        );
    }

    #[test]
    fn without_keep_raw_a_successful_job_writes_no_raw_output() {
        let dir = tempfile::tempdir().unwrap();

        let outcome = runner_with(shell("echo out"), ROOMY, false).run(
            "lane",
            &job(dir.path()),
            &mut |_| {},
            &mut |_| {},
        );

        assert!(matches!(outcome, Outcome::Done { .. }));
        assert!(!dir.path().join("raw-1.log").exists());
    }

    #[test]
    fn a_silent_job_times_out_without_asking_the_adapter() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            idle: Duration::from_millis(200),
            total: Duration::from_secs(10),
        };

        let outcome = runner(shell("sleep 5"), limits).run(
            "lane",
            &job(dir.path()),
            &mut |_| {},
            &mut |_| {},
        );

        assert_eq!(
            outcome,
            Outcome::failed(FailureKind::Timeout, "no output for 0 s".to_string())
        );
        assert!(dir.path().join("raw-1.log").exists());
    }

    #[test]
    fn a_lane_without_an_adapter_fails_its_probe_and_its_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner = runner(shell("true"), ROOMY);

        let probe = runner.preflight("other");
        let outcome = runner.run("other", &job(dir.path()), &mut |_| {}, &mut |_| {});

        assert!(matches!(probe, Err(ProbeError::Missing(_))));
        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
        assert_eq!(runner.quota("other"), None);
    }

    #[test]
    fn probes_pass_every_output_to_the_adapter() {
        let adapter = Shell {
            probes: vec!["echo 1.2", "echo ok"],
            ..shell("true")
        };

        let probe = runner(adapter, ROOMY).preflight("lane");

        assert_eq!(
            probe,
            Ok(Probe {
                version: "1.2+ok".into()
            })
        );
    }

    #[test]
    fn a_probe_program_that_cannot_start_means_the_harness_is_missing() {
        let adapter = Shell {
            probes: vec![],
            ..shell("true")
        };
        let mut runner = runner(adapter, ROOMY);
        runner
            .adapters
            .insert("missing".into(), Box::new(Missing) as Box<dyn Adapter>);

        assert!(
            matches!(runner.preflight("missing"), Err(ProbeError::Missing(m)) if m.contains("onerig-no-such-harness"))
        );
    }

    #[test]
    fn quota_comes_from_the_adapters_quota_call() {
        let adapter = Shell {
            quota: Some("echo 0.25"),
            ..shell("true")
        };
        let mut runner = runner(adapter, ROOMY);

        assert_eq!(
            runner.quota("lane"),
            Some(QuotaReport {
                remaining_fraction: 0.25,
                reset_at: None,
                window: None,
                overage: false,
            })
        );
    }

    #[test]
    fn durations_read_in_minutes_when_they_are_whole_minutes() {
        assert_eq!(minutes(Duration::from_secs(300)), "5 min");
        assert_eq!(minutes(Duration::from_secs(90)), "90 s");
    }

    #[test]
    fn minutes_switches_to_minutes_at_sixty_seconds() {
        assert_eq!(minutes(Duration::from_secs(60)), "1 min");
        assert_eq!(minutes(Duration::from_secs(120)), "2 min");
        assert_eq!(minutes(Duration::from_secs(90)), "90 s");
    }

    fn guarded(job: &Job, guard: Option<&Path>) -> std::collections::BTreeMap<String, String> {
        guarded_pushing(job, guard, false)
    }

    fn guarded_pushing(
        job: &Job,
        guard: Option<&Path>,
        worker_push: bool,
    ) -> std::collections::BTreeMap<String, String> {
        let spawn = Spawn {
            program: "/bin/sh".into(),
            ..Spawn::default()
        };
        with_guard(spawn, guard, job, worker_push)
            .env_set
            .into_iter()
            .collect()
    }

    #[test]
    fn a_worker_spawn_gets_the_guard_on_path_and_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let guard = Path::new("/data/onerig/guard/abc");
        let job = job(dir.path());

        let env = guarded(&job, Some(guard));

        assert_eq!(
            env.get("ONERIG_GUARD_DIR").map(String::as_str),
            Some("/data/onerig/guard/abc")
        );
        assert_eq!(
            env.get("ONERIG_GUARD_ROOT").map(String::as_str),
            Some(dir.path().to_str().unwrap())
        );
        let first = std::env::split_paths(&env["PATH"]).next().unwrap();
        assert_eq!(first, guard);
        assert!(env["PATH"].starts_with("/data/onerig/guard/abc"));
    }

    #[test]
    fn worker_push_hands_the_guard_the_push_setting() {
        let dir = tempfile::tempdir().unwrap();
        let guard = Path::new("/data/onerig/guard/abc");
        let job = job(dir.path());

        let off = guarded(&job, Some(guard));
        assert!(!off.contains_key("ONERIG_GUARD_PUSH"));

        let on = guarded_pushing(&job, Some(guard), true);
        assert_eq!(on.get("ONERIG_GUARD_PUSH").map(String::as_str), Some("1"));

        let planner = Job {
            role: Role::Planner,
            ..job
        };
        assert!(guarded_pushing(&planner, Some(guard), true).is_empty());
    }

    #[test]
    fn a_planner_spawn_does_not_get_the_guard() {
        let dir = tempfile::tempdir().unwrap();
        let guard = Path::new("/data/onerig/guard/abc");
        let job = Job {
            role: Role::Planner,
            ..job(dir.path())
        };

        assert!(guarded(&job, Some(guard)).is_empty());
    }

    #[test]
    fn no_guard_directory_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let job = job(dir.path());

        assert!(guarded(&job, None).is_empty());
    }

    struct Missing;

    impl Adapter for Missing {
        fn probe_spawns(&self) -> Vec<Spawn> {
            vec![Spawn {
                program: "/nonexistent/onerig-no-such-harness".into(),
                ..Spawn::default()
            }]
        }
        fn probe_result(&self, _: &[Output]) -> Result<Probe, ProbeError> {
            unreachable!("a spawn failure never reaches the adapter")
        }
        fn quota_spawn(&self) -> Option<Spawn> {
            None
        }
        fn quota_result(&self, _: &Output) -> Option<QuotaReport> {
            None
        }
        fn spawn(&self, _: &Job) -> Spawn {
            Spawn::default()
        }
        fn parse(&self, _: &str) -> Vec<HarnessEvent> {
            vec![]
        }
        fn outcome(&self, _: &Job, _: &Output) -> Outcome {
            Outcome::failed(FailureKind::Unknown, String::new())
        }
    }

    #[test]
    fn what_the_adapter_gives_at_the_end_comes_after_the_stream_however_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Job {
            resume: Some("s1".to_string()),
            ..job(dir.path())
        };
        for script in ["echo hi", "echo hi; exit 3"] {
            let mut events = Vec::new();

            runner(shell(script), ROOMY)
                .run("lane", &kept, &mut |_| {}, &mut |event| events.push(event));

            assert_eq!(
                events,
                [
                    HarnessEvent::Text { text: "hi".into() },
                    HarnessEvent::Session { id: "s1".into() },
                ],
                "{script}"
            );
        }
    }

    fn command_runner(
        script: &str,
        idle: Duration,
        pause: Option<process::IdlePause>,
    ) -> HarnessRunner {
        use crate::config::{HarnessKind, Lane, Mode};

        let lane = Lane {
            harness: HarnessKind::Command,
            bin: "/bin/sh".into(),
            provider: None,
            model: None,
            base_url: None,
            account: None,
            effort: None,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: vec!["/bin/sh".into(), "-c".into(), script.into()],
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: Some(idle),
            price: None,
            budget: None,
        };
        let adapters: BTreeMap<String, Box<dyn Adapter>> = BTreeMap::from([(
            "lane".to_string(),
            Box::new(crate::adapter::command::Command::new(&lane)) as Box<dyn Adapter>,
        )]);
        let runner = HarnessRunner::new(
            adapters,
            ROOMY,
            Halt::new(),
            std::env::temp_dir(),
            None,
            false,
        );
        match pause {
            Some(pause) => runner.with_idle_pause(pause),
            None => runner,
        }
    }

    #[test]
    fn a_lane_idle_timeout_overrides_the_runners_idle_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner = command_runner("sleep 5", Duration::from_millis(200), None);
        let started = std::time::Instant::now();

        let outcome = runner.run("lane", &job(dir.path()), &mut |_| {}, &mut |_| {});

        assert_eq!(
            outcome,
            Outcome::failed(FailureKind::Timeout, "no output for 0 s".to_string())
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn an_idle_pause_suspends_even_a_short_lane_idle_timeout_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let pause = process::IdlePause::new();
        let guard = pause.enter();
        let mut runner = command_runner(
            "sleep 0.5; echo ok",
            Duration::from_millis(200),
            Some(pause),
        );
        let task = job(dir.path());

        let outcome = std::thread::scope(|scope| {
            let running = scope.spawn(|| runner.run("lane", &task, &mut |_| {}, &mut |_| {}));
            std::thread::sleep(Duration::from_millis(450));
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

        let pause = process::IdlePause::new();
        let guard = pause.enter();
        let mut runner = command_runner("sleep 5", Duration::from_millis(200), Some(pause));

        let outcome = std::thread::scope(|scope| {
            let running = scope.spawn(|| runner.run("lane", &task, &mut |_| {}, &mut |_| {}));
            std::thread::sleep(Duration::from_millis(300));
            drop(guard);
            running.join().unwrap()
        });

        assert!(
            matches!(
                outcome,
                Outcome::Failed {
                    kind: FailureKind::Timeout,
                    ..
                }
            ),
            "{outcome:?}"
        );
    }

    struct ToolLines {
        script: &'static str,
    }

    impl Adapter for ToolLines {
        fn probe_spawns(&self) -> Vec<Spawn> {
            Vec::new()
        }

        fn probe_result(&self, _: &[Output]) -> Result<Probe, ProbeError> {
            Ok(Probe {
                version: String::new(),
            })
        }

        fn quota_spawn(&self) -> Option<Spawn> {
            None
        }

        fn quota_result(&self, _: &Output) -> Option<QuotaReport> {
            None
        }

        fn spawn(&self, _job: &Job) -> Spawn {
            sh(self.script)
        }

        fn parse(&self, line: &str) -> Vec<HarnessEvent> {
            match line
                .strip_prefix("tool:")
                .and_then(|rest| rest.split_once(':'))
            {
                Some((name, detail)) => vec![HarnessEvent::Tool {
                    name: name.to_string(),
                    detail: detail.to_string(),
                }],
                None => vec![HarnessEvent::Text {
                    text: line.to_string(),
                }],
            }
        }

        fn outcome(&self, _job: &Job, output: &Output) -> Outcome {
            match output.exit_code {
                Some(0) => Outcome::Done {
                    text: output.stdout.join("\n"),
                    structured: None,
                },
                _ => Outcome::failed(FailureKind::Unknown, "exit".to_string()),
            }
        }
    }

    fn tool_runner(script: &'static str) -> HarnessRunner {
        let adapters: BTreeMap<String, Box<dyn Adapter>> = BTreeMap::from([(
            "lane".to_string(),
            Box::new(ToolLines { script }) as Box<dyn Adapter>,
        )]);
        HarnessRunner::new(
            adapters,
            ROOMY,
            Halt::new(),
            std::env::temp_dir(),
            None,
            false,
        )
    }

    #[test]
    fn a_worker_repeating_one_tool_call_twenty_times_is_aborted_by_the_loop_guard() {
        let dir = tempfile::tempdir().unwrap();
        let script = "i=0; while [ \"$i\" -lt 20 ]; do echo 'tool:bash:cargo test'; \
                      i=$((i + 1)); done; sleep 30";
        let mut runner = tool_runner(script);
        let started = std::time::Instant::now();

        let outcome = runner.run("lane", &job(dir.path()), &mut |_| {}, &mut |_| {});

        assert!(started.elapsed() < Duration::from_secs(2));
        let Outcome::Failed {
            kind: FailureKind::Unknown,
            message,
            ..
        } = outcome
        else {
            panic!("expected a loop-guard failure, got {outcome:?}");
        };
        assert!(message.contains("stuck worker loop"), "{message}");
        assert!(message.contains("bash: cargo test"), "{message}");
        assert!(dir.path().join("raw-1.log").exists());
        assert!(!runner.stop.is_set());
    }

    #[test]
    fn a_lead_repeating_one_tool_call_is_not_aborted_by_the_loop_guard() {
        let dir = tempfile::tempdir().unwrap();
        let script = "i=0; while [ \"$i\" -lt 25 ]; do echo 'tool:wait:t1'; \
                      i=$((i + 1)); done";
        let lead = Job {
            role: Role::Lead,
            ..job(dir.path())
        };

        let outcome = tool_runner(script).run("lane", &lead, &mut |_| {}, &mut |_| {});

        assert!(matches!(outcome, Outcome::Done { .. }), "{outcome:?}");
    }

    #[test]
    fn a_worker_alternating_edit_and_bash_calls_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let script = "i=0; while [ \"$i\" -lt 25 ]; do echo 'tool:edit:a.rs'; \
                      echo 'tool:bash:cargo test'; i=$((i + 1)); done";

        let outcome = tool_runner(script).run("lane", &job(dir.path()), &mut |_| {}, &mut |_| {});

        assert!(matches!(outcome, Outcome::Done { .. }), "{outcome:?}");
    }

    #[test]
    fn a_worker_emitting_a_full_window_of_periodic_text_is_aborted() {
        let dir = tempfile::tempdir().unwrap();
        let script =
            r#"awk 'BEGIN { for (i = 0; i < 16384; i++) printf "a"; printf "\n" }'; sleep 30"#;
        let started = std::time::Instant::now();

        let outcome = tool_runner(script).run("lane", &job(dir.path()), &mut |_| {}, &mut |_| {});

        assert!(started.elapsed() < Duration::from_secs(2));
        let Outcome::Failed {
            kind: FailureKind::Unknown,
            message,
            ..
        } = outcome
        else {
            panic!("expected a runaway failure, got {outcome:?}");
        };
        assert!(message.contains("runaway repeating output"), "{message}");
    }

    fn can_move_to_a_thread<T: Send>() {}

    #[test]
    fn runners_can_move_to_a_worker_thread() {
        can_move_to_a_thread::<HarnessRunner>();
        can_move_to_a_thread::<crate::fake::FakeRunner>();
    }
}

fn minutes(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

fn write_raw_log(path: &Path, output: &Output) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let exit = output.exit_code.map_or_else(
        || "none (killed by a signal)".to_string(),
        |code| code.to_string(),
    );
    let text = format!(
        "exit code: {exit}\n--- stdout ---\n{}\n--- stderr (tail) ---\n{}",
        output.stdout.join("\n"),
        output.stderr_tail
    );
    std::fs::write(path, text)
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    fn printed(lines: &[&str]) -> Output {
        Output {
            exit_code: None,
            stdout: lines.iter().map(|line| line.to_string()).collect(),
            stderr_tail: String::new(),
        }
    }

    #[test]
    fn a_timeout_keeps_the_result_the_harness_already_printed() {
        let answer = || Outcome::Done {
            text: "the answer".to_string(),
            structured: None,
        };

        let (outcome, kept) = timed_out(
            |_| answer(),
            printed(&["{\"type\":\"result\",\"subtype\":\"success\"}"]),
            "no output for 6 min".to_string(),
        );

        assert_eq!(outcome, answer());
        assert!(kept.is_some(), "the output stays for the raw log");
    }

    #[test]
    fn a_timeout_without_a_finished_result_fails_as_before() {
        let (outcome, _) = timed_out(
            |_| Outcome::failed(FailureKind::Unknown, "claude ended without a result"),
            printed(&["{\"type\":\"assistant\"}"]),
            "no output for 6 min".to_string(),
        );

        assert_eq!(
            outcome,
            Outcome::failed(FailureKind::Timeout, "no output for 6 min")
        );
    }
}
