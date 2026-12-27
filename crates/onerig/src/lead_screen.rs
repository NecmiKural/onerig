//! `onerig lead`: the lead in its harness's own screen
//! (`docs/designs/native-lead/design_draft.md`). onerig draws nothing; the host
//! the chat screen also uses runs the delegated tasks behind the harness.

use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use onerig_core::adapter::agy::Agy;
use onerig_core::adapter::claude::Claude;
use onerig_core::adapter::codex::Codex;
use onerig_core::adapter::opencode::OpenCode;
use onerig_core::config::{Config, HarnessKind};
use onerig_core::halt::Halt;
use onerig_core::lead::turn::write_native_mcp_config;
use onerig_core::lead::{HostEvent, TaskRecord};
use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord};
use onerig_core::store::{LogEntry, StateEvent, UsageTotals};

use crate::chat;
use crate::chat::lead_mode::{LeadMode, LeadStart, task_line};
use crate::raw::{self, Handover, RawPlan};
use crate::remote::web::now_ms;

/// What `onerig lead` starts from.
pub struct Context<'a> {
    pub config: &'a Config,
    pub config_path: &'a Path,
    pub cwd: &'a Path,
    pub data_home: &'a Path,
    /// The binary the harness starts as its MCP server.
    pub exe: &'a Path,
    pub stop: &'a Halt,
}

/// Opens the lead's screen, waits for it and for the tasks it left, and returns
/// the harness's exit code.
pub fn run(ctx: &Context<'_>, lane: Option<&str>) -> anyhow::Result<ExitCode> {
    let lane = choose_lane(ctx.config, lane).map_err(anyhow::Error::msg)?;
    let (repo, checkout, _) = chat::session_folders(ctx.cwd)?;
    let id = chat::new_session_id(std::process::id());
    let session = SessionDir::create(&repo, &id)?;
    let _lock = session.lock()?;
    write_native_mcp_config(session.path(), ctx.exe, &id)
        .context("cannot write the MCP configuration")?;
    // The limit is per message of the owner, and onerig does not see those here.
    let mut config = ctx.config.clone();
    config.lead.delegations = usize::MAX;
    let mut lead = LeadMode::start(LeadStart {
        config: &config,
        session_dir: session.path(),
        session_id: &id,
        halt: ctx.stop,
        repo: &checkout,
        data_home: ctx.data_home,
        projects_path: &onerig_core::projects::path(ctx.config_path),
    })
    .map_err(anyhow::Error::msg)?;
    lead.tools().set_active_lead_lane(Some(lane.to_string()));
    let plan = screen_plan(&config, lane, ctx.data_home, session.path(), &checkout);

    let ended = raw::run_attached(&plan);
    finish(&session, &mut lead)?;
    Ok(exit_code(ended?))
}

/// The harness's own code. A crash on Windows ends with a negative one, which
/// must not read as success.
fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Waits for the tasks the harness left, then keeps and prints what happened.
fn finish(session: &SessionDir, lead: &mut LeadMode) -> anyhow::Result<()> {
    let open = open_tasks(&lead.tools().tasks());
    if !open.is_empty() {
        println!(
            "waiting for {open}; Ctrl-C stops them, and onerig resume continues a stopped run"
        );
    }
    lead.stop();
    let mut totals = UsageTotals::default();
    while let Some(event) = lead.event() {
        let Some(entry) = entry_of(event, &mut totals) else {
            continue;
        };
        if let TranscriptEntry::System { text } = &entry {
            println!("{text}");
        }
        session.append(&TranscriptRecord {
            ts: now_ms(),
            entry,
        })?;
    }
    if !totals.is_empty() {
        session.write_usage(&totals)?;
    }
    Ok(())
}

/// The harnesses whose own screen onerig can open as the lead, as an answer
/// names them.
const LEAD_SCREENS: &str = "claude, codex, opencode or agy";

fn has_lead_screen(harness: HarnessKind) -> bool {
    use HarnessKind::{Agy, Claude, Codex, OpenCode};
    matches!(harness, Claude | Codex | OpenCode | Agy)
}

/// The named lane, or the first of `roles.lead` that can open here. A person
/// drives the screen, so an agy lane in `handover` mode opens too.
fn choose_lane<'a>(config: &'a Config, given: Option<&'a str>) -> Result<&'a str, String> {
    let Some(name) = given else {
        return config
            .roles
            .lead
            .iter()
            .find(|name| {
                let lane = config.lanes.get(*name);
                lane.is_some_and(|lane| has_lead_screen(lane.harness))
            })
            .map(String::as_str)
            .ok_or_else(|| {
                format!("no lane in roles.lead runs {LEAD_SCREENS}; name one: onerig lead <lane>")
            });
    };
    let lane = config
        .lanes
        .get(name)
        .ok_or_else(|| format!("there is no lane named {name}"))?;
    if !has_lead_screen(lane.harness) {
        return Err(format!(
            "lane {name} runs {}; onerig lead opens {LEAD_SCREENS} lanes",
            lane.harness.name()
        ));
    }
    if lane.is_off() {
        return Err(format!("lane {name} is off"));
    }
    Ok(name)
}

/// The harness's command for [`raw::run_attached`]. `name` is a lane
/// [`choose_lane`] accepted.
fn screen_plan(
    config: &Config,
    name: &str,
    data_home: &Path,
    session_dir: &Path,
    checkout: &Path,
) -> RawPlan {
    let lane = &config.lanes[name];
    let yolo = config.lead.yolo;
    let spawn = match lane.harness {
        HarnessKind::Codex => Codex::new(name, lane, data_home).lead_screen(session_dir, yolo),
        HarnessKind::OpenCode => OpenCode::new(lane, data_home).lead_screen(session_dir, yolo),
        HarnessKind::Agy => Agy::new(lane).lead_screen(session_dir, yolo),
        _ => Claude::new(lane, data_home).lead_screen(session_dir, checkout, yolo),
    };
    RawPlan {
        lane: name.to_string(),
        harness: lane.harness.name(),
        program: spawn.program,
        args: spawn.args,
        env: spawn.env_set,
        env_remove: spawn.env_remove,
        files: spawn.files,
        dirs: spawn.dirs,
        folder: checkout.to_path_buf(),
        note: None,
        kept_session: None,
        run_id: None,
        handover: Handover::default(),
    }
}

/// The ids of the tasks that have not ended, as the owner reads them.
fn open_tasks(tasks: &[TaskRecord]) -> String {
    let open: Vec<&str> = tasks
        .iter()
        .filter(|task| !task.state.is_terminal())
        .map(|task| task.id.as_str())
        .collect();
    open.join(", ")
}

/// What the session's transcript keeps of one event, as the chat screen writes
/// it; a job's usage goes to `totals`.
fn entry_of(event: HostEvent, totals: &mut UsageTotals) -> Option<TranscriptEntry> {
    match event {
        HostEvent::TaskStarted { run, .. } => Some(TranscriptEntry::Run {
            run,
            from_owner: false,
            lead: true,
        }),
        HostEvent::TaskDone { task, outcome } => Some(TranscriptEntry::System {
            text: task_line(&task, &outcome),
        }),
        HostEvent::Record(record) => {
            if let LogEntry::State(StateEvent::JobUsage {
                usage, cost_micros, ..
            }) = &record.entry
            {
                totals.add_job(usage, *cost_micros);
            }
            None
        }
        HostEvent::ToolLine(_) | HostEvent::Question { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(lead: &str) -> Config {
        let text = format!(
            "[roles]\nplanner = [\"opus\"]\nreviewer = [\"opus\"]\nworker = [\"oc\"]\n\
             lead = [{lead}]\n\n\
             [lanes.opus]\nharness = \"claude\"\nmodel = \"m\"\n\n\
             [lanes.gpt]\nharness = \"codex\"\nmodel = \"m\"\n\n\
             [lanes.oc]\nharness = \"opencode\"\nmodel = \"p/m\"\n\n\
             [lanes.gemini]\nharness = \"agy\"\nmodel = \"m\"\n\n\
             [lanes.idle]\nharness = \"agy\"\nmodel = \"m\"\nmode = \"off\"\n\n\
             [lanes.cop]\nharness = \"copilot\"\nmodel = \"m\"\n"
        );
        onerig_core::config::parse(&text, false).unwrap()
    }

    #[test]
    fn without_a_name_the_first_lane_with_a_lead_screen_opens() {
        for (lead, expected) in [
            ("\"cop\", \"gpt\", \"opus\"", "gpt"),
            ("\"oc\", \"gpt\"", "oc"),
        ] {
            assert_eq!(choose_lane(&config(lead), None), Ok(expected));
        }
    }

    #[test]
    fn without_a_usable_lane_the_answer_asks_for_a_name() {
        let error = choose_lane(&config("\"cop\""), None).unwrap_err();

        assert!(error.contains("onerig lead <lane>"), "{error}");
    }

    #[test]
    fn a_named_lane_must_exist_and_have_a_lead_screen() {
        let config = config("\"opus\"");

        assert_eq!(choose_lane(&config, Some("gpt")), Ok("gpt"));
        // agy lanes are in handover mode by default.
        assert_eq!(choose_lane(&config, Some("gemini")), Ok("gemini"));
        for (name, expected) in [
            ("nope", "there is no lane named nope"),
            (
                "cop",
                "lane cop runs copilot; onerig lead opens claude, codex, opencode or agy lanes",
            ),
            ("idle", "lane idle is off"),
        ] {
            assert_eq!(choose_lane(&config, Some(name)), Err(expected.to_string()));
        }
    }

    #[test]
    fn a_crashed_harness_is_no_success() {
        assert_eq!(exit_code(0), ExitCode::SUCCESS);
        assert_eq!(exit_code(3), ExitCode::from(3));
        assert_eq!(exit_code(-1_073_741_819), ExitCode::from(1));
    }

    #[test]
    fn each_harness_gets_its_own_lead_command() {
        let config = config("\"opus\"");
        let dir = tempfile::tempdir().unwrap();
        let plan = |name| screen_plan(&config, name, dir.path(), dir.path(), dir.path());

        let claude = plan("opus");
        let codex = plan("gpt");
        let opencode = plan("oc");
        let agy = plan("gemini");

        assert_eq!(claude.harness, "claude");
        assert!(claude.args.iter().any(|arg| arg == "--mcp-config"));
        assert_eq!(codex.harness, "codex");
        assert!(codex.args.iter().any(|arg| arg == "--sandbox"));
        assert_eq!(opencode.harness, "opencode");
        assert_eq!(opencode.args, ["--standalone"]);
        assert_eq!(agy.harness, "agy");
        assert!(agy.args.iter().any(|arg| arg == "--add-dir"));
        assert_eq!(claude.folder, dir.path());
    }
}
