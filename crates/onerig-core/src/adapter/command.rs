//! A lane that runs any program reading a prompt on stdin and writing its
//! answer to stdout (build step 21). The program is run directly, never
//! through a shell, and every stdout line is shown as it comes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    Adapter, Output, Spawn, append_schema_instruction, classify_error_text, exit_message,
    prepend_role, structured_or_done,
};
use crate::config::Lane;
use crate::process;
use crate::runner::{HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport};

/// How much of a finished job's stdout the `Done` text keeps, in bytes.
const KEEP: usize = 256 * 1024;
/// How much of a failed job's stdout is searched for failure signs.
const TAIL: usize = 16 * 1024;
/// The version a lane reports when it has no probe and the program is found.
const UNKNOWN_VERSION: &str = "unknown";

pub struct Command {
    /// The program, resolved on `PATH` when the adapter is built.
    program: PathBuf,
    /// Whether `program` was found; a missing program fails the probe.
    found: bool,
    args: Vec<String>,
    probe: Option<Vec<String>>,
    quota_signs: Vec<String>,
    auth_signs: Vec<String>,
    idle_timeout: Option<Duration>,
}

impl Command {
    pub fn new(lane: &Lane) -> Command {
        let (program, found) = resolve(&lane.command[0]);
        Command {
            program,
            found,
            args: lane.command.iter().skip(1).cloned().collect(),
            probe: lane.probe.clone(),
            quota_signs: lane.quota_signs.clone(),
            auth_signs: lane.auth_signs.clone(),
            idle_timeout: lane.idle_timeout,
        }
    }

    fn signs<'a>(&self, signs: &'a [String]) -> Vec<&'a str> {
        signs.iter().map(String::as_str).collect()
    }

    fn failure(&self, output: &Output) -> Outcome {
        let stdout = output.stdout.join("\n");
        let tail = &stdout[tail_start(&stdout, TAIL)..];
        let mut message = exit_message("the command failed", output);
        if !tail.trim().is_empty() {
            message.push_str("\n--- stdout tail ---\n");
            message.push_str(tail);
        }
        classify_error_text(
            &self.signs(&self.quota_signs),
            &self.signs(&self.auth_signs),
            message,
        )
    }
}

/// A program is resolved against onerig's own `PATH`, before the worker guard
/// puts its folder first for the job. An absolute or multi-component path is
/// taken as it is.
fn resolve(program: &str) -> (PathBuf, bool) {
    match process::which(Path::new(program)) {
        Some(path) => (path, true),
        None => (PathBuf::from(program), false),
    }
}

impl Adapter for Command {
    fn probe_spawns(&self) -> Vec<Spawn> {
        if !self.found {
            return Vec::new();
        }
        match &self.probe {
            Some(probe) => vec![Spawn {
                program: PathBuf::from(&probe[0]),
                args: probe.iter().skip(1).cloned().collect(),
                ..Spawn::default()
            }],
            None => Vec::new(),
        }
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        if !self.found {
            return Err(ProbeError::Missing(format!(
                "program not found: {}",
                self.program.display()
            )));
        }
        let Some(probe) = &self.probe else {
            return Ok(Probe {
                version: UNKNOWN_VERSION.to_string(),
            });
        };
        let [output] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        if output.exit_code != Some(0) {
            return Err(ProbeError::Unsupported(format!(
                "`{}` failed",
                probe.join(" ")
            )));
        }
        Ok(Probe {
            version: output
                .stdout
                .first()
                .cloned()
                .unwrap_or_else(|| UNKNOWN_VERSION.to_string()),
        })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        let mut prompt = prepend_role(job.role, &job.prompt);
        if let Some(schema) = job.schema {
            append_schema_instruction(&mut prompt, schema);
        }
        Spawn {
            program: self.program.clone(),
            args: self.args.clone(),
            stdin: Some(prompt),
            ..Spawn::default()
        }
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        vec![HarnessEvent::Text {
            text: line.to_string(),
        }]
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        if output.exit_code == Some(0) {
            let stdout = output.stdout.join("\n");
            return structured_or_done("command", job, kept_stdout(&stdout));
        }
        self.failure(output)
    }

    fn idle_timeout(&self) -> Option<Duration> {
        self.idle_timeout
    }
}

/// The start of the last `max` bytes of `text`, moved forward to a character
/// boundary so a cut never splits one.
fn tail_start(text: &str, max: usize) -> usize {
    if text.len() <= max {
        return 0;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    start
}

/// The last 256 KiB of `text`, with a first line saying how many bytes were
/// left out before it.
fn kept_stdout(text: &str) -> String {
    let start = tail_start(text, KEEP);
    if start == 0 {
        return text.to_string();
    }
    format!("[{start} bytes of stdout left out]\n{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HarnessKind, Mode};
    use crate::runner::{FailureKind, Role};
    #[cfg(unix)]
    use std::sync::Mutex;

    fn lane_with(command: &[&str], probe: Option<&[&str]>) -> Lane {
        Lane {
            harness: HarnessKind::Command,
            bin: command[0].to_string(),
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
            command: command.iter().map(|arg| (*arg).to_string()).collect(),
            probe: probe.map(|args| args.iter().map(|arg| (*arg).to_string()).collect()),
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
            budget: None,
        }
    }

    /// A command whose first item is this test binary, so the probe finds it
    /// without starting anything.
    fn found(probe: Option<&[&str]>) -> Command {
        let exe = std::env::current_exe().unwrap();
        Command::new(&lane_with(&[exe.to_str().unwrap(), "--version"], probe))
    }

    fn signed(quota: &[&str], auth: &[&str]) -> Command {
        let mut lane = lane_with(&["/bin/true"], None);
        lane.quota_signs = quota.iter().map(|sign| sign.to_lowercase()).collect();
        lane.auth_signs = auth.iter().map(|sign| sign.to_lowercase()).collect();
        Command::new(&lane)
    }

    fn job(role: Role, schema: Option<&'static str>) -> Job {
        Job {
            role,
            prompt: "the task".into(),
            cwd: ".".into(),
            run_dir: ".".into(),
            raw_log: "raw.log".into(),
            schema,
            resume: None,
            persist: false,
            yolo: false,
        }
    }

    fn out(text: &str, exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn failure_kind(outcome: Outcome) -> FailureKind {
        match outcome {
            Outcome::Failed { kind, .. } => kind,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn the_spawn_is_the_command_itself_with_the_prompt_on_stdin() {
        let adapter = found(None);
        let worker = adapter.spawn(&job(Role::Worker, None));
        assert_eq!(worker.args, ["--version"]);
        assert_eq!(worker.stdin.as_deref(), Some("the task"));
        assert!(worker.env_set.is_empty() && worker.files.is_empty());

        let planner = adapter.spawn(&job(Role::Planner, Some(r#"{"type":"object"}"#)));
        let stdin = planner.stdin.unwrap();
        assert!(stdin.starts_with("You are the planner"), "{stdin}");
        assert!(stdin.contains("the task"), "{stdin}");
        assert!(stdin.contains("JSON Schema"), "{stdin}");
    }

    #[test]
    fn every_non_empty_stdout_line_is_a_text_event() {
        let adapter = found(None);

        assert_eq!(
            adapter.parse("hello"),
            [HarnessEvent::Text {
                text: "hello".into()
            }]
        );
        assert!(adapter.parse("").is_empty());
        assert!(adapter.parse(" \t").is_empty());
    }

    #[test]
    fn exit_zero_is_done_with_the_stdout_and_a_schema_takes_the_json_object() {
        let adapter = found(None);

        assert_eq!(
            adapter.outcome(&job(Role::Worker, None), &out("first\nsecond", Some(0))),
            Outcome::Done {
                text: "first\nsecond".into(),
                structured: None,
            }
        );
        assert_eq!(
            adapter.outcome(
                &job(Role::Planner, Some("{}")),
                &out("here:\n{\"tasks\": []}", Some(0)),
            ),
            Outcome::Done {
                text: "here:\n{\"tasks\": []}".into(),
                structured: Some(serde_json::json!({ "tasks": [] })),
            }
        );
        assert_eq!(
            failure_kind(
                adapter.outcome(&job(Role::Planner, Some("{}")), &out("no object", Some(0)),)
            ),
            FailureKind::Unknown
        );
    }

    #[test]
    fn a_failure_is_classified_by_the_lane_signs_without_case() {
        let adapter = signed(&["rate limit", "429"], &["unauthorized"]);

        let quota = adapter.outcome(
            &job(Role::Worker, None),
            &out("Rate Limit reached", Some(1)),
        );
        let auth = adapter.outcome(
            &job(Role::Worker, None),
            &Output {
                exit_code: Some(2),
                stdout: Vec::new(),
                stderr_tail: "UNAUTHORIZED".into(),
            },
        );
        let unknown = adapter.outcome(&job(Role::Worker, None), &out("boom", Some(1)));

        assert_eq!(failure_kind(quota), FailureKind::Quota);
        assert_eq!(failure_kind(auth), FailureKind::Auth);
        assert_eq!(failure_kind(unknown), FailureKind::Unknown);
    }

    #[test]
    fn without_signs_every_failure_is_unknown() {
        let adapter = found(None);

        let outcome = adapter.outcome(
            &job(Role::Worker, None),
            &Output {
                exit_code: Some(1),
                stdout: vec!["rate limit".into()],
                stderr_tail: "unauthorized".into(),
            },
        );

        assert_eq!(failure_kind(outcome), FailureKind::Unknown);
    }

    #[test]
    fn the_probe_without_one_passes_when_the_program_is_found() {
        let adapter = found(None);

        assert!(adapter.probe_spawns().is_empty());
        assert_eq!(
            adapter.probe_result(&[]),
            Ok(Probe {
                version: UNKNOWN_VERSION.into()
            })
        );
    }

    #[test]
    fn a_missing_program_or_a_failed_probe_fails_with_a_clear_message() {
        let missing = Command::new(&lane_with(&["/nonexistent/onerig-command"], None));
        assert!(missing.probe_spawns().is_empty());
        let error = missing.probe_result(&[]).unwrap_err();
        assert!(
            matches!(&error, ProbeError::Missing(message) if message.contains("program not found")),
            "{error:?}"
        );

        let adapter = found(Some(&["onerig-probe", "--version"]));
        let spawns = adapter.probe_spawns();
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].program, PathBuf::from("onerig-probe"));
        assert_eq!(spawns[0].args, ["--version"]);
        assert_eq!(
            adapter
                .probe_result(&[out("llm 1.2\nmore", Some(0))])
                .unwrap()
                .version,
            "llm 1.2"
        );
        assert!(matches!(
            adapter.probe_result(&[out("", Some(1))]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[]),
            Err(ProbeError::Unsupported(_))
        ));
        assert_eq!(
            adapter.probe_result(&[out("", Some(0))]).unwrap().version,
            UNKNOWN_VERSION
        );
    }

    #[test]
    fn the_done_text_keeps_the_last_256_kib_with_a_note_of_what_was_left_out() {
        let adapter = found(None);
        let big = "a".repeat(KEEP + 10_000);

        let outcome = adapter.outcome(
            &job(Role::Worker, None),
            &Output {
                exit_code: Some(0),
                stdout: vec![big.clone()],
                stderr_tail: String::new(),
            },
        );

        let Outcome::Done { text, .. } = outcome else {
            panic!("expected done, got {outcome:?}");
        };
        let (note, kept) = text.split_once('\n').unwrap();
        assert_eq!(note, format!("[{} bytes of stdout left out]", 10_000));
        assert_eq!(kept.len(), KEEP);
        assert_eq!(kept, &big[10_000..]);
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let text = "é".repeat(KEEP);

        let kept = kept_stdout(&text);

        let (note, body) = kept.split_once('\n').unwrap();
        assert!(note.contains("bytes of stdout left out"), "{note}");
        assert!(body.len() <= KEEP);
        assert!(body.chars().all(|c| c == 'é'));
    }

    #[cfg(unix)]
    #[test]
    fn a_bare_name_resolves_on_the_path_before_the_guard_folder() {
        use std::os::unix::fs::PermissionsExt;

        static PATH_LOCK: Mutex<()> = Mutex::new(());
        let _guard = PATH_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("git");
        std::fs::write(&program, "#!/bin/sh\necho real\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::env::var_os("PATH").unwrap();
        let mut dirs = vec![dir.path().to_path_buf()];
        dirs.extend(std::env::split_paths(&old));
        let path = std::env::join_paths(dirs).unwrap();
        // SAFETY: the lock keeps this test alone while it changes the
        // process-wide environment.
        unsafe { std::env::set_var("PATH", path) };
        let adapter = Command::new(&lane_with(&["git", "status"], None));
        unsafe { std::env::set_var("PATH", old) };

        assert_eq!(adapter.spawn(&job(Role::Worker, None)).program, program);
    }

    #[test]
    fn a_lane_idle_timeout_is_reported_to_the_runner() {
        let mut lane = lane_with(&["/bin/true"], None);
        lane.idle_timeout = Some(Duration::from_secs(600));

        assert_eq!(
            Command::new(&lane).idle_timeout(),
            Some(Duration::from_secs(600))
        );
        assert_eq!(found(None).idle_timeout(), None);
    }
}
