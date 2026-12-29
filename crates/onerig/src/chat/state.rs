//! Pure chat screen state machine (design sections 6, 8 and 9).

use std::time::{Duration, Instant};

use onerig_core::catalog::ProviderId;
use onerig_core::config::{Config, HarnessKind, WorkMode};
use onerig_core::memory::EntryKind;
use onerig_core::runner::{HarnessEvent, Usage};
use onerig_core::session::{TranscriptEntry, hidden_note, without_hidden};
use onerig_core::store::{LogEntry, LogRecord, PolicyEvent, StateEvent, UsageTotals};
use onerig_core::turn::{ActiveRun, Proposal, TaskMark};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::chat::diff_view::DiffView;
use crate::chat::format::{LogFormatter, format_transcript_entry};
use crate::chat::models::{Fetched, ModelEfforts, ModelLists, list_key};
use crate::chat::picker::{ModelPicker, ModelScope, PickerAction, role_chain_summary};
use crate::lanes::lanes_in_roles;
use crate::plain;
use crate::remote::proposal_id;

const MAX_CHAT_LINES: usize = 2_000;

/// The lines a bare `/copy` takes: one screenful and a little more.
const COPY_DEFAULT_LINES: usize = 30;

/// How many of the newest lines the phone's progress step looks at for the
/// lead's last tool call.
const PROGRESS_STEP_LINES: usize = 6;

/// The longest step the phone's progress line carries.
const PROGRESS_STEP_CHARS: usize = 48;

/// The busy spinner's frames, the braille set a terminal agent turns while a
/// turn runs.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Every command, for Ctrl-K's palette.
pub fn slash_commands() -> &'static [SlashCommand] {
    &SLASH_COMMANDS
}

/// The spinner glyph of one frame.
pub fn spinner_frame(spin: u8) -> &'static str {
    SPINNER[usize::from(spin) % SPINNER.len()]
}

/// The `/remote` usage line, shared by its parser error and `/help`.
macro_rules! remote_usage {
    () => {
        "/remote [off|pair [web]|unpair [web]|topics on|off|web <address>|web off|lanes <lane>|lanes none]"
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    pub takes_arg: bool,
}

const SLASH_COMMANDS: [SlashCommand; 33] = [
    SlashCommand {
        name: "/go",
        usage: "/go",
        description: "approve waiting plan or resume paused run",
        takes_arg: false,
    },
    SlashCommand {
        name: "/model",
        usage: "/model",
        description: "configure roles, providers, thinking & worker chains",
        takes_arg: false,
    },
    SlashCommand {
        name: "/config",
        usage: "/config history|undo",
        description: "list or restore configuration revisions",
        takes_arg: true,
    },
    SlashCommand {
        name: "/profile",
        usage: "/profile [<name>|save <name>]",
        description: "list profiles, switch to one or save the current roles",
        takes_arg: false,
    },
    SlashCommand {
        name: "/project",
        usage: "/project [<name>|add|rename|remove]",
        description: "list projects, open a session in one, or edit the list",
        takes_arg: false,
    },
    SlashCommand {
        name: "/mode",
        usage: "/mode [lead|pipeline]",
        description: "show or switch lead and pipeline mode",
        takes_arg: false,
    },
    SlashCommand {
        name: "/yolo",
        usage: "/yolo [on|off]",
        description: "show or switch whether the lead may run any command (merge, push)",
        takes_arg: false,
    },
    SlashCommand {
        name: "/settings",
        usage: "/settings [<key> [<value>|default]]",
        description: "list, show or change the other settings",
        takes_arg: false,
    },
    SlashCommand {
        name: "/btw",
        usage: "/btw <question>",
        description: "ask planner a side question while running",
        takes_arg: true,
    },
    SlashCommand {
        name: "/queue",
        usage: "/queue [<message>|clear]",
        description: "line up a message for when the tab is free",
        takes_arg: false,
    },
    SlashCommand {
        name: "/mute",
        usage: "/mute [<n>m|<n>h|<n>d|off]",
        description: "this tab's messages reach the phone without a sound",
        takes_arg: false,
    },
    SlashCommand {
        name: "/new",
        usage: "/new [<title>]",
        description: "open a new tab, optionally with a title",
        takes_arg: false,
    },
    SlashCommand {
        name: "/tab",
        usage: "/tab <n>",
        description: "switch to tab n",
        takes_arg: true,
    },
    SlashCommand {
        name: "/close",
        usage: "/close",
        description: "close this tab",
        takes_arg: false,
    },
    SlashCommand {
        name: "/sessions",
        usage: "/sessions",
        description: "open an earlier session in a tab",
        takes_arg: false,
    },
    SlashCommand {
        name: "/resume",
        usage: "/resume [<id|code|title>]",
        description: "reopen a session by id, code or title, or pick one",
        takes_arg: true,
    },
    SlashCommand {
        name: "/copy",
        usage: "/copy [<n>|all]",
        description: "copy the conversation to the clipboard",
        takes_arg: true,
    },
    SlashCommand {
        name: "/lanes",
        usage: "/lanes",
        description: "print every lane, its harness and its model",
        takes_arg: false,
    },
    SlashCommand {
        name: "/scroll",
        usage: "/scroll [<n>|all]",
        description: "print the conversation to the terminal's own screen",
        takes_arg: true,
    },
    SlashCommand {
        name: "/diff",
        usage: "/diff [<task>]",
        description: "show the run's changes, or one task's patch",
        takes_arg: true,
    },
    SlashCommand {
        name: "/corrections",
        usage: "/corrections [<task>]",
        description: "what the reviewer said after each attempt",
        takes_arg: true,
    },
    SlashCommand {
        name: "/debuglog",
        usage: "/debuglog [<n>]",
        description: "the path of onerig's own debug log and its newest lines",
        takes_arg: true,
    },
    SlashCommand {
        name: "/rewind",
        usage: "/rewind [<task>] [yes] [--force]",
        description: "take the run back to before an earlier task",
        takes_arg: true,
    },
    SlashCommand {
        name: "/clean",
        usage: "/clean [yes]",
        description: "list or remove worktrees of finished runs",
        takes_arg: false,
    },
    SlashCommand {
        name: "/export",
        usage: "/export [<path>]",
        description: "write this conversation as Markdown",
        takes_arg: true,
    },
    SlashCommand {
        name: "/title",
        usage: "/title [<name>]",
        description: "show or set this session's title",
        takes_arg: false,
    },
    SlashCommand {
        name: "/mouse",
        usage: "/mouse",
        description: "turn mouse clicks on or off",
        takes_arg: false,
    },
    SlashCommand {
        name: "/raw",
        usage: "/raw [--copass] [<lane>]",
        description: "open the lane's own screen, or copass's hand-over, in the run's folder",
        takes_arg: false,
    },
    SlashCommand {
        name: "/memory",
        usage: "/memory [add <text>|lesson <text>|edit]",
        description: "show, add to or edit the project memory",
        takes_arg: false,
    },
    SlashCommand {
        name: "/stop",
        usage: "/stop",
        description: "stop the active planner or worker run",
        takes_arg: false,
    },
    SlashCommand {
        name: "/remote",
        usage: remote_usage!(),
        description: "remote control: status, off, pair or unpair",
        takes_arg: false,
    },
    SlashCommand {
        name: "/update",
        usage: "/update",
        description: "install the newest onerig and reopen this session",
        takes_arg: false,
    },
    SlashCommand {
        name: "/quit",
        usage: "/quit",
        description: "exit onerig chat",
        takes_arg: false,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelLane {
    pub name: String,
    pub harness: &'static str,
    pub status: String,
    /// The pool's current report, as the panel shows it (step 14b).
    pub quota: Option<String>,
    /// What the lane used of its own `budget`, when it has one.
    pub budget: Option<String>,
}

const NOT_PROBED: &str = "not probed";

impl PanelLane {
    /// The lane's budget and its pool's report, whichever there are.
    pub fn quota_text(&self) -> Option<String> {
        let parts: Vec<&str> = [&self.budget, &self.quota]
            .into_iter()
            .filter_map(|part| part.as_deref())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// The status and the quota in one text, where there is room for both. The
    /// panel writes `…` while a probe has not answered; this says so.
    pub fn state(&self) -> String {
        match (self.quota_text(), self.status.as_str()) {
            (Some(quota), status) => format!("{status} · {quota}"),
            (None, "…") => NOT_PROBED.to_string(),
            (None, status) => status.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPanel {
    pub run_id: Option<String>,
    pub goal: String,
    pub tasks: Vec<(String, TaskMark)>,
    pub lane: Option<String>,
    pub attempt: Option<u32>,
    pub phase: Option<String>,
    /// The run's usage totals so far.
    pub usage: UsageTotals,
}

/// The `/remote` subcommands the screen answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAction {
    Status,
    Off,
    Pair,
    PairWeb,
    Unpair,
    UnpairWeb,
    Topics(bool),
    /// Serve the page on `listen`, for these host names too.
    Web {
        listen: String,
        host_names: Vec<String>,
    },
    WebOff,
    /// The lanes `@<lane>` may start from the phone and the page.
    Lanes(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandAction {
    None,
    SendPlanner(String),
    Go,
    DirectLane {
        lane: String,
        text: String,
    },
    Btw(String),
    /// Plain words typed while the tab is busy: shown at once, steered
    /// into a running lead's next tool result, or queued for the next
    /// turn when the work in flight ends.
    Steer(String),
    OpenModelPicker,
    SaveConfig(Config, String),
    SaveSessionConfig(Config, String),
    ResetSessionConfig,
    ConfigHistory,
    ConfigUndo,
    ConfigUndoYes,
    Profiles,
    ProfileApply(String),
    ProfileSave(String),
    /// `/mode`: show the mode, or switch to the one named.
    Mode(Option<WorkMode>),
    /// `/yolo`: show whether the lead may run any command, or switch it.
    Yolo(Option<bool>),
    /// `/settings`: list the settings, show one, or change it.
    Settings(Option<String>, Option<String>),
    Project(crate::chat::project_cmd::ProjectCmd),
    StopMain,
    Clean {
        confirm: bool,
    },
    Update,
    Quit,
    NewTab(Option<String>),
    NextTab,
    PrevTab,
    SwitchTab(usize),
    CloseTab,
    OpenSessions,
    /// `/resume [<query>]`: reopen a session by its id, a piece of one, its
    /// short code or its title, or pick one.
    Resume(Option<String>),
    /// `/copy`: the text for the clipboard and how many lines it is.
    Copy {
        text: String,
        lines: usize,
    },
    /// `/diff [<task>]`: the run's changes, or one committed task's patch.
    Diff(Option<usize>),
    /// `/corrections [<task>]`: every verdict the latest run recorded.
    Corrections(Option<usize>),
    /// `/debuglog [<n>]`: the newest lines of onerig's own debug log.
    DebugLog(Option<usize>),
    /// `/scroll`: text printed to the terminal's own screen.
    Scroll {
        text: String,
        lines: usize,
    },
    /// Ctrl-K: open the command palette.
    Palette,
    /// `/rewind [<task>] [yes] [--force]`: back to before an earlier task.
    Rewind {
        task: Option<usize>,
        confirm: bool,
        force: bool,
    },
    /// `/export [<path>]`: write this conversation as Markdown.
    Export(Option<String>),
    Title(Option<String>),
    ToggleMouse,
    Remote(RemoteAction),
    Raw {
        lane: Option<String>,
        copass: bool,
    },
    Memory,
    MemoryAdd {
        kind: EntryKind,
        text: String,
    },
    MemoryEdit,
    /// The owner's text while the lead waits in `ask_owner`.
    AnswerQuestion(String),
    /// Esc while a question waits: the lead goes on without an answer.
    DeclineQuestion,
}

#[derive(Debug)]
pub struct Chat {
    pub lines: Vec<String>,
    pub scroll_from_bottom: usize,
    /// How far the conversation can be scrolled before its first row: its
    /// wrapped rows less the rows on screen, set by each draw, so a message
    /// that wraps does not cut the owner's scroll short at the line count.
    pub max_scroll: usize,
    /// How many rows one page key moves: the rows a screen shows, set by each
    /// draw, so a long chat is crossed in pages rather than eight rows at a
    /// time.
    pub page_rows: usize,
    pub input: String,
    pub cursor: usize,
    /// The input's selection anchor in characters: the selection runs
    /// between this and the caret. A plain move or an edit clears it.
    pub selection_anchor: Option<usize>,
    pub history: Vec<String>,
    pub history_pos: Option<usize>,
    pub waiting_plan: Option<Proposal>,
    pub waiting_plan_id: Option<String>,
    pub main_busy: Option<String>,
    /// When the running action started, for the seconds beside the spinner.
    pub busy_since: Option<Instant>,
    /// The frame the busy spinner draws; the screen's loop turns it.
    pub spin: u8,
    pub side_busy: bool,
    pub active_run: Option<RunPanel>,
    pub lanes: Vec<PanelLane>,
    pub role_summary: [String; 3],
    /// The label the input box carries in its frame: the mode and where
    /// the next message goes (` lead · claude · opus (xhigh) `).
    pub context_chip: String,
    pub picker: Option<ModelPicker>,
    /// `/diff`'s scrolling card while it is open.
    pub diff: Option<DiffView>,
    pub models: ModelLists,
    /// Each codex model's reasoning levels, from the live list.
    pub efforts: ModelEfforts,
    pub slash_selected: usize,
    pub update_note: Option<String>,
    pub has_session_models: bool,
    /// The session's usage across its runs and planner turns.
    pub session_usage: UsageTotals,
    /// Counts lines pushed since the screen started, so a remote command can
    /// collect only the lines its own handling pushed.
    pub push_count: u64,
    /// What `/queue` lined up, first to go first. Kept only while onerig runs.
    pub later: Vec<String>,
    /// The tab's last work failed or paused, so `later` waits.
    pub work_failed: bool,
    /// `/mute`: until when (ms) this tab's messages reach the phone silently;
    /// 0 is not muted.
    pub muted_until: u64,
    /// The lead's open `ask_owner` question: the next submitted text answers
    /// it even while the tab is busy (step 46).
    pub pending_question: Option<(String, Vec<String>)>,
    /// The row the question chooser highlights: a choice's index, or
    /// `choices.len()` for the row that types the owner's own answer.
    pub question_selected: usize,
    /// Whether the owner picked the chooser's typing row (or just began
    /// typing): the modal is away and the input box answers the question.
    pub question_typing: bool,
    /// A mouse selection over the conversation in content cells: the
    /// column counted from the conversation's left, the row from the
    /// top of the whole conversation. The press's cell and the cell
    /// the pointer reaches are kept, so the highlight stays on its
    /// text while the conversation scrolls. Drawn reversed and copied
    /// when the button is released.
    pub text_selection: Option<((u16, usize), (u16, usize))>,
    /// A terminal that sends an arrow as Esc-prefixed meta (macOS
    /// Terminal.app's "Option as Esc+") delivers Option+Left as Alt+`[`
    /// followed by the rest of the arrow's letters: the rest is read
    /// as a word move instead of typed text.
    meta_escape: bool,
    /// Images attached to the message being typed: the `[image N]` token
    /// shown in the input and the file that holds the image.
    pub attachments: Vec<(String, std::path::PathBuf)>,
    /// Long pastes collapsed into `[Pasted text #N ...]` tokens in the input.
    pub pastes: Vec<(String, String)>,
    paste_seq: usize,
}

impl Chat {
    pub fn new(config: &Config) -> Chat {
        let mut chat = Chat {
            lines: Vec::new(),
            scroll_from_bottom: 0,
            max_scroll: 0,
            page_rows: 0,
            input: String::new(),
            cursor: 0,
            selection_anchor: None,
            history: Vec::new(),
            history_pos: None,
            waiting_plan: None,
            waiting_plan_id: None,
            main_busy: None,
            busy_since: None,
            spin: 0,
            side_busy: false,
            active_run: None,
            lanes: Vec::new(),
            role_summary: [String::new(), String::new(), String::new()],
            context_chip: String::new(),
            picker: None,
            diff: None,
            models: ModelLists::new(),
            efforts: ModelEfforts::new(),
            slash_selected: 0,
            update_note: None,
            has_session_models: false,
            session_usage: UsageTotals::default(),
            push_count: 0,
            later: Vec::new(),
            work_failed: false,
            muted_until: 0,
            pending_question: None,
            question_selected: 0,
            question_typing: false,
            text_selection: None,
            meta_escape: false,
            attachments: Vec::new(),
            pastes: Vec::new(),
            paste_seq: 0,
        };
        chat.refresh_config(config);
        chat
    }

    /// Whether this tab is working on something right now.
    pub fn is_busy(&self) -> bool {
        self.main_busy.is_some() || self.side_busy
    }

    /// The busy spinner's glyph for this frame.
    pub fn spinner(&self) -> &'static str {
        spinner_frame(self.spin)
    }

    /// How long the running action has been going.
    pub fn busy_for(&self) -> Option<Duration> {
        self.busy_since.map(|since| since.elapsed())
    }

    /// The phone's one line while this tab works: what the busy action is
    /// doing and how long it has been going, like Hermes's `Working — 24 min
    /// — terminal` — `⏳ Working — 24 min — ask_project PMS`. `None` when the
    /// tab is idle.
    pub fn progress_text(&self) -> Option<String> {
        if !self.is_busy() {
            return None;
        }
        Some(format!(
            "⏳ Working — {} — {}",
            progress_elapsed(self.busy_for().unwrap_or_default()),
            self.progress_step()
        ))
    }

    /// What the busy action is doing: the lead's last tool line when there is
    /// one, else the busy label (`lead`, `planner`, `run`, `btw`).
    fn progress_step(&self) -> String {
        let step = self
            .lines
            .iter()
            .rev()
            .take(PROGRESS_STEP_LINES)
            .find_map(|line| {
                line.strip_prefix("onerig  ")
                    .unwrap_or(line)
                    .strip_prefix("lead → ")
                    .map(clip_step)
            });
        step.or_else(|| self.main_busy.clone())
            .unwrap_or_else(|| "btw".to_string())
    }

    /// Starts the clock of an action that just began and clears a finished
    /// one's, so the seconds shown are the action's own.
    pub fn sync_busy_clock(&mut self) {
        if self.is_busy() {
            if self.busy_since.is_none() {
                self.busy_since = Some(Instant::now());
            }
        } else if self.busy_since.is_some() || self.spin != 0 {
            self.busy_since = None;
            self.spin = 0;
        }
    }

    pub fn slash_matches(&self) -> Vec<&'static SlashCommand> {
        if self.picker.is_some()
            || !self.input.starts_with('/')
            || self.input.contains(char::is_whitespace)
        {
            return Vec::new();
        }
        SLASH_COMMANDS
            .iter()
            .filter(|cmd| cmd.name.starts_with(self.input.as_str()))
            .collect()
    }

    pub fn refresh_config(&mut self, config: &Config) {
        let prev: std::collections::BTreeMap<String, (String, Option<String>)> = self
            .lanes
            .drain(..)
            .map(|l| (l.name, (l.status, l.quota)))
            .collect();
        self.lanes = lanes_in_roles(config)
            .into_iter()
            .map(|name| {
                let lane = &config.lanes[name];
                let status = if lane.is_off() {
                    "off".to_string()
                } else if lane.is_manual() {
                    "manual".to_string()
                } else {
                    prev.get(name)
                        .map(|(status, _)| status.clone())
                        .unwrap_or_else(|| "…".to_string())
                };
                PanelLane {
                    name: name.clone(),
                    harness: lane.harness.name(),
                    status,
                    quota: prev.get(name).and_then(|(_, quota)| quota.clone()),
                    budget: None,
                }
            })
            .collect();
        self.role_summary = [
            format!(
                "plan: {}",
                role_chain_summary(config, &config.roles.planner)
            ),
            format!(
                "rev : {}",
                role_chain_summary(config, &config.roles.reviewer)
            ),
            format!("work: {}", role_chain_summary(config, &config.roles.worker)),
        ];
        self.context_chip = context_chip(config);
        if let Some(picker) = &mut self.picker {
            picker.sync_config(config.clone());
        }
    }

    /// Reads each lane's report for the panel: what it spent of its own budget,
    /// then, for a lane on our gateway its group's, for any other its pool's. A stored report older than a
    /// window's reset is not shown.
    pub fn refresh_quota(&mut self, config: &Config, data_home: &std::path::Path, now_ms: u64) {
        let store = onerig_core::quota::QuotaStore::read(data_home);
        let gateway = onerig_core::gateway::View::read(data_home, now_ms);
        for row in &mut self.lanes {
            let Some(lane) = config.lanes.get(&row.name) else {
                continue;
            };
            row.quota = gateway.panel_text(lane, now_ms).or_else(|| {
                onerig_core::quota::current_for_lane(lane, &store, &gateway, now_ms)
                    .map(|(report, _)| onerig_core::quota::panel_text(&report))
            });
            row.budget = onerig_core::budget::panel_text(data_home, &row.name, lane, now_ms);
        }
    }

    pub fn push_lines(&mut self, new_lines: impl IntoIterator<Item = String>) {
        let before = self.lines.len();
        self.lines.extend(new_lines);
        let added = self.lines.len().saturating_sub(before);
        self.push_count = self.push_count.saturating_add(added as u64);
        let excess = self.lines.len().saturating_sub(MAX_CHAT_LINES);
        if excess > 0 {
            // The oldest lines drop off the top, which leaves the owner's
            // distance from the bottom alone.
            self.lines.drain(..excess);
        }
        // A new line does not move a transcript the owner has scrolled up:
        // the draw trims the scroll to what the conversation can reach.
    }

    /// Scrolls the transcript by `rows` from the bottom, within its bounds:
    /// the last draw's first row, and never less than the line count, so a
    /// chat that has not been drawn yet can still be scrolled.
    pub fn scroll_by(&mut self, rows: usize, up: bool) {
        self.scroll_from_bottom = if up {
            self.scroll_from_bottom
                .saturating_add(rows)
                .min(self.max_scroll.max(self.lines.len()))
        } else {
            self.scroll_from_bottom.saturating_sub(rows)
        };
    }

    /// Moves one page, the rows the conversation showed last draw.
    pub fn scroll_page(&mut self, up: bool) {
        self.scroll_by(self.page_rows.max(1), up);
    }

    /// Jumps to the conversation's first row: the last draw's top, or the line
    /// count for a chat that has not been drawn yet.
    pub fn scroll_to_top(&mut self) {
        self.scroll_from_bottom = if self.max_scroll > 0 {
            self.max_scroll
        } else {
            self.lines.len()
        };
    }

    /// Jumps back to the newest line.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
    }

    pub fn push_system(&mut self, text: &str) {
        self.push_lines(text.lines().map(|l| format!("onerig  {l}")));
    }

    /// Adds one planner turn's or job's usage to the session total.
    pub fn add_session_usage(&mut self, usage: &Usage, cost_micros: Option<u64>) {
        self.session_usage.add_job(usage, cost_micros);
    }

    pub fn apply_transcript(&mut self, entry: &TranscriptEntry) {
        self.apply_transcript_with(entry, None);
    }

    /// `auto` is why a plan this entry proposes runs without `/go`; the
    /// transcript line says so instead of asking the owner to type it.
    pub fn apply_transcript_with(&mut self, entry: &TranscriptEntry, auto: Option<&str>) {
        if let TranscriptEntry::Owner {
            text,
            btw: false,
            remote: false,
        } = entry
        {
            self.record_history(text);
        }
        if let TranscriptEntry::Planner {
            plan: Some(proposal),
            btw: false,
            ..
        } = entry
        {
            self.waiting_plan = Some(proposal.clone());
            self.waiting_plan_id = Some(proposal_id());
        }
        if let TranscriptEntry::Run {
            from_owner: false, ..
        } = entry
        {
            self.waiting_plan = None;
            self.waiting_plan_id = None;
        }
        self.push_lines(format_transcript_entry(entry, auto));
    }

    pub fn apply_log(&mut self, record: &LogRecord, formatter: &mut LogFormatter) {
        self.update_panel_from_log(record);
        self.push_lines(formatter.format(record));
    }

    fn update_panel_from_log(&mut self, record: &LogRecord) {
        match &record.entry {
            LogEntry::State(event) => self.update_run_panel(record, event),
            LogEntry::Policy(event) => self.update_lane_panel(record, event),
            LogEntry::Harness(HarnessEvent::Quota(event)) => {
                self.update_lane_quota(record, event);
            }
            LogEntry::Harness(_) | LogEntry::Outcome(_) => {}
        }
    }

    /// A quota event a job streamed updates its lane's row before the job
    /// ends, so the panel shows a spent window as soon as it is reported.
    fn update_lane_quota(&mut self, record: &LogRecord, event: &onerig_core::runner::QuotaEvent) {
        let Some(lane) = record.lane.as_deref() else {
            return;
        };
        let now = onerig_core::quota::now_ms();
        let Some(report) = onerig_core::quota::tightest(&event.windows, event.overage, now) else {
            return;
        };
        if let Some(row) = self.lanes.iter_mut().find(|row| row.name == lane) {
            row.quota = Some(onerig_core::quota::panel_text(&report));
        }
    }

    fn update_run_panel(&mut self, record: &LogRecord, event: &StateEvent) {
        match event {
            StateEvent::Run { run_id, goal, .. } => {
                self.active_run = Some(RunPanel {
                    run_id: Some(run_id.clone()),
                    goal: goal.clone(),
                    tasks: Vec::new(),
                    lane: None,
                    attempt: None,
                    phase: None,
                    usage: UsageTotals::default(),
                });
            }
            StateEvent::Plan { titles, .. } => {
                if let Some(panel) = &mut self.active_run {
                    panel.tasks = titles
                        .iter()
                        .map(|t| (t.clone(), TaskMark::Waiting))
                        .collect();
                }
            }
            StateEvent::Phase { phase } => {
                if let Some(panel) = &mut self.active_run {
                    panel.phase = Some(format!("{phase:?}").to_lowercase());
                }
            }
            StateEvent::Done { .. } => {
                if let Some(panel) = &mut self.active_run {
                    panel
                        .tasks
                        .iter_mut()
                        .for_each(|(_, mark)| *mark = TaskMark::Done);
                    panel.phase = Some("done".to_string());
                }
            }
            StateEvent::Paused { .. } => {
                if let Some(panel) = &mut self.active_run {
                    panel.phase = Some("paused".to_string());
                }
            }
            StateEvent::Failed { .. } => {
                if let Some(panel) = &mut self.active_run {
                    panel.phase = Some("failed".to_string());
                }
            }
            StateEvent::Verdict { .. }
            | StateEvent::Commit { .. }
            | StateEvent::Check { .. }
            | StateEvent::Worktree { .. } => {}
            StateEvent::JobUsage {
                usage, cost_micros, ..
            } => {
                if let Some(panel) = &mut self.active_run {
                    panel.usage.add_job(usage, *cost_micros);
                }
            }
        }
        if let Some(task) = record.task {
            self.mark_active_task(task);
        }
    }

    fn mark_active_task(&mut self, task: usize) {
        let Some(panel) = &mut self.active_run else {
            return;
        };
        let current_idx = task.saturating_sub(1);
        for (i, (_, mark)) in panel.tasks.iter_mut().enumerate() {
            if *mark != TaskMark::Done {
                *mark = match i.cmp(&current_idx) {
                    std::cmp::Ordering::Less => TaskMark::Done,
                    std::cmp::Ordering::Equal => TaskMark::Current,
                    std::cmp::Ordering::Greater => TaskMark::Waiting,
                };
            }
        }
    }

    fn update_lane_panel(&mut self, record: &LogRecord, event: &PolicyEvent) {
        if let PolicyEvent::LaneSelected { lane, .. } = event {
            if let Some(panel) = &mut self.active_run {
                panel.lane = Some(lane.clone());
                panel.attempt = record.attempt;
            }
            return;
        }
        if let Some((name, status)) = lane_status_from_policy(event)
            && let Some(row) = self.lanes.iter_mut().find(|r| &r.name == name)
        {
            row.status = status;
        }
    }

    pub fn active_run_snapshot(&self) -> Option<ActiveRun> {
        let panel = self.active_run.as_ref()?;
        Some(ActiveRun {
            goal: panel.goal.clone(),
            tasks: panel.tasks.clone(),
        })
    }

    pub fn open_picker(&mut self, config: &Config) {
        self.open_picker_with(config, config, false, true, None);
    }

    pub fn open_picker_with(
        &mut self,
        default_config: &Config,
        session_config: &Config,
        has_session_override: bool,
        can_edit_default: bool,
        installed: Option<Vec<HarnessKind>>,
    ) {
        let picker = ModelPicker::with_context(
            default_config.clone(),
            session_config.clone(),
            self.models.clone(),
            self.efforts.clone(),
            has_session_override,
            can_edit_default,
            installed,
        );
        self.picker = Some(picker);
    }

    pub fn set_models(&mut self, provider: ProviderId, fetched: Fetched) {
        self.models
            .insert(list_key(provider), fetched.models.clone());
        self.efforts.extend(fetched.efforts.clone());
        if let Some(picker) = &mut self.picker {
            picker.set_models(provider, fetched);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, config: &Config) -> CommandAction {
        if self.diff.is_some() {
            return self.handle_diff_key(key);
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key, config);
        }
        if let Some(action) = self.handle_question_key(key) {
            return action;
        }
        if let Some(action) = self.handle_slash_key(key, config) {
            return action;
        }
        if let Some(action) = self.handle_shortcut_key(key) {
            return action;
        }
        if key.code == KeyCode::Esc {
            if self.pending_question.is_some() {
                // Esc lifts a selection first, then leaves the typing
                // row back to the chooser; the chooser's own Esc declines
                // the question (step `handle_question_key`).
                if self.selection_anchor.is_some() {
                    self.selection_anchor = None;
                } else {
                    self.question_typing = false;
                }
                return CommandAction::None;
            }
            if self.selection_anchor.is_some() {
                self.selection_anchor = None;
                return CommandAction::None;
            }
            // Esc stops the lead's turn when nothing else wants it (step 46).
            if self.input.is_empty() {
                return CommandAction::StopMain;
            }
            return CommandAction::None;
        }
        match key.code {
            // Shift+Enter starts a new line in the message; so does Ctrl+Enter,
            // Option/Alt+Enter (a terminal that cannot tell Shift+Enter apart
            // often sends it as Esc+Enter) and Ctrl+J (see `control_key`).
            KeyCode::Enter if !key.modifiers.is_empty() => {
                self.insert_str("\n");
                CommandAction::None
            }
            KeyCode::Enter => self.submit(config),
            _ => {
                self.edit_key(key);
                CommandAction::None
            }
        }
    }

    /// Opens `/diff`'s card; the next key is handled by `handle_diff_key`.
    pub fn open_diff(&mut self, view: DiffView) {
        self.diff = Some(view);
    }

    /// The diff card's keys: arrows scroll a row, PgUp/PgDn (or Space) a
    /// screenful, Home/End the ends, and Esc/Enter/q close it.
    fn handle_diff_key(&mut self, key: KeyEvent) -> CommandAction {
        if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
            self.diff = None;
            return CommandAction::None;
        }
        let Some(diff) = self.diff.as_mut() else {
            return CommandAction::None;
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => diff.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => diff.scroll_by(1),
            KeyCode::PageUp | KeyCode::Char('b') => diff.scroll_by(-15),
            KeyCode::PageDown | KeyCode::Char(' ') => diff.scroll_by(15),
            KeyCode::Home => diff.scroll_to_top(),
            KeyCode::End => diff.scroll_to_end(),
            _ => {}
        }
        CommandAction::None
    }

    /// The lead's question as a chooser: Up/Down pick a row, a digit picks
    /// that choice at once, Enter takes the highlighted choice (or the
    /// last row, which puts the owner's own answer in the input box), Esc
    /// declines, and any other printable character starts typing that
    /// answer. `None` while the owner is typing, so the ordinary input
    /// keys (Enter sends the answer) apply.
    fn handle_question_key(&mut self, key: KeyEvent) -> Option<CommandAction> {
        let choices = self.pending_question.as_ref()?.1.clone();
        if self.question_typing {
            return None;
        }
        let rows = choices.len() + 1;
        self.question_selected = self.question_selected.min(rows - 1);
        match key.code {
            KeyCode::Up => {
                self.question_selected = self.question_selected.saturating_sub(1);
                Some(CommandAction::None)
            }
            KeyCode::Down => {
                self.question_selected = (self.question_selected + 1).min(rows - 1);
                Some(CommandAction::None)
            }
            KeyCode::Enter if key.modifiers.is_empty() => {
                if let Some(choice) = choices.get(self.question_selected) {
                    Some(self.answer_question_with(choice.clone()))
                } else {
                    self.question_typing = true;
                    Some(CommandAction::None)
                }
            }
            KeyCode::Esc => Some(CommandAction::DeclineQuestion),
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let picked = ch
                    .to_digit(10)
                    .filter(|digit| *digit > 0)
                    .and_then(|digit| choices.get(digit as usize - 1));
                if let Some(choice) = picked {
                    return Some(self.answer_question_with(choice.clone()));
                }
                self.question_typing = true;
                self.insert_str(&ch.to_string());
                Some(CommandAction::None)
            }
            _ => Some(CommandAction::None),
        }
    }

    fn answer_question_with(&mut self, choice: String) -> CommandAction {
        self.close_question();
        CommandAction::AnswerQuestion(choice)
    }

    /// The lead asks `text` with `choices` (possibly none): the chooser
    /// opens at its first row and the owner is not typing yet.
    pub fn open_question(&mut self, text: String, choices: Vec<String>) {
        self.pending_question = Some((text, choices));
        self.question_selected = 0;
        self.question_typing = false;
    }

    /// Closes the lead's question, whichever way it ended (answered,
    /// declined, or the turn finished without one).
    pub fn close_question(&mut self) {
        self.pending_question = None;
        self.question_selected = 0;
        self.question_typing = false;
    }

    /// Whether the question chooser's modal is on screen (the owner is
    /// picking a row rather than typing into the input box).
    pub fn question_modal_open(&self) -> bool {
        self.pending_question.is_some() && !self.question_typing
    }

    fn handle_slash_key(&mut self, key: KeyEvent, config: &Config) -> Option<CommandAction> {
        let matches = self.slash_matches();
        if matches.is_empty() {
            return None;
        }
        let idx = matches
            .iter()
            .position(|cmd| cmd.name == self.input)
            .unwrap_or_else(|| self.slash_selected.min(matches.len() - 1));
        match key.code {
            KeyCode::Up => {
                self.slash_selected = idx.saturating_sub(1);
                Some(CommandAction::None)
            }
            KeyCode::Down => {
                self.slash_selected = (idx + 1).min(matches.len() - 1);
                Some(CommandAction::None)
            }
            KeyCode::Esc => {
                self.clear_input();
                Some(CommandAction::None)
            }
            KeyCode::Tab => {
                self.fill_slash_command(matches[idx]);
                Some(CommandAction::None)
            }
            KeyCode::Enter if !key.modifiers.is_empty() => None,
            KeyCode::Enter if matches[idx].name == "/tab" => Some(self.submit(config)),
            KeyCode::Enter => Some(self.activate_slash_command(matches[idx], config)),
            _ => None,
        }
    }

    /// Puts a command in the input line, with its space when it takes an
    /// argument: what the `/` popup's Tab and Ctrl-K's Enter both do.
    pub fn fill_command(&mut self, cmd: &SlashCommand) {
        self.fill_slash_command(cmd);
    }

    fn fill_slash_command(&mut self, cmd: &SlashCommand) {
        self.input = if cmd.takes_arg {
            format!("{} ", cmd.name)
        } else {
            cmd.name.to_string()
        };
        self.cursor = self.input.chars().count();
        self.slash_selected = 0;
    }

    fn activate_slash_command(&mut self, cmd: &SlashCommand, config: &Config) -> CommandAction {
        self.fill_slash_command(cmd);
        if cmd.takes_arg {
            return CommandAction::None;
        }
        self.submit(config)
    }

    fn handle_picker_key(&mut self, key: KeyEvent, config: &Config) -> CommandAction {
        let Some(picker) = &mut self.picker else {
            return CommandAction::None;
        };
        match picker.handle_key(key) {
            PickerAction::None => CommandAction::None,
            PickerAction::Close => {
                self.picker = None;
                CommandAction::None
            }
            PickerAction::Apply {
                scope,
                config: chosen,
                summary,
            } => {
                // A lane named after its old harness and model follows the
                // change instead of lying about it (owner's ask, 2026-12-14).
                let mut chosen = chosen;
                let moves = onerig_core::config::follow_model_rename(config, &mut chosen);
                let summary = match moves.as_slice() {
                    [] => summary,
                    [(from, to)] => format!("{summary} · lane {from} → {to}"),
                    moves => format!(
                        "{summary} · lanes {}",
                        moves
                            .iter()
                            .map(|(from, to)| format!("{from} → {to}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                match scope {
                    ModelScope::Default => CommandAction::SaveConfig(chosen, summary),
                    ModelScope::Session => CommandAction::SaveSessionConfig(chosen, summary),
                }
            }
            PickerAction::ResetSession => CommandAction::ResetSessionConfig,
        }
    }

    fn handle_shortcut_key(&mut self, key: KeyEvent) -> Option<CommandAction> {
        if let Some(action) = self.control_key(key) {
            return Some(action);
        }
        match key.code {
            KeyCode::PageUp => {
                self.scroll_page(true);
                Some(CommandAction::None)
            }
            KeyCode::PageDown => {
                self.scroll_page(false);
                Some(CommandAction::None)
            }
            KeyCode::Up => {
                self.history_up();
                Some(CommandAction::None)
            }
            KeyCode::Down => {
                self.history_down();
                Some(CommandAction::None)
            }
            _ => None,
        }
    }

    /// The chat's control keys; `None` without the modifier or for other keys.
    fn control_key(&mut self, key: KeyEvent) -> Option<CommandAction> {
        if !key.modifiers.contains(KeyModifiers::CONTROL) {
            return None;
        }
        match key.code {
            KeyCode::Char('t') => Some(CommandAction::NewTab(None)),
            KeyCode::Char('n') => Some(CommandAction::NextTab),
            KeyCode::Char('p') => Some(CommandAction::PrevTab),
            KeyCode::Char('c') => Some(CommandAction::StopMain),
            KeyCode::Char('d') if self.input.is_empty() => Some(CommandAction::Quit),
            // Ctrl-K looks a command up; Ctrl-P stays the previous tab.
            KeyCode::Char('k') => Some(CommandAction::Palette),
            // Ctrl+J is the line feed terminals send when Shift+Enter cannot
            // be told from Enter; it starts a new line like Shift+Enter.
            KeyCode::Char('j') => {
                self.insert_str("\n");
                Some(CommandAction::None)
            }
            // Ctrl-Home and Ctrl-End jump the conversation; plain Home and End
            // stay with the input's own line.
            KeyCode::Home => {
                self.scroll_to_top();
                Some(CommandAction::None)
            }
            KeyCode::End => {
                self.scroll_to_bottom();
                Some(CommandAction::None)
            }
            _ => None,
        }
    }

    /// One key that edits the input: plain moves, word jumps with Ctrl/Alt
    /// (Option on macOS) or Cmd, Shift extends a selection, and Ctrl/Alt
    /// Backspace/Delete removes a word. A Ctrl chord with no binding is
    /// swallowed instead of typing its letter. macOS terminals send the
    /// Option chords either as Alt+Char (`b`/`f`/`d` from readline's
    /// bindings) or as an Esc-prefixed arrow; both are read as word moves.
    fn edit_key(&mut self, key: KeyEvent) {
        let key = if matches!(key.code, KeyCode::Char('\u{7f}')) {
            KeyEvent::new(KeyCode::Backspace, key.modifiers)
        } else {
            key
        };
        let mods = key.modifiers;
        let shift = mods.contains(KeyModifiers::SHIFT);
        let total = self.input.chars().count();
        if self.meta_escape {
            self.edit_meta_escape(key.code, shift, total);
            self.slash_selected = 0;
            return;
        }
        let word = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if !self.edit_move_key(key.code, word, shift, total) {
            match key.code {
                KeyCode::Backspace => self.edit_backspace(word),
                KeyCode::Delete => self.edit_delete(word, total),
                KeyCode::Char(ch) => self.edit_char_key(ch, mods, total),
                _ => {}
            }
        }
        self.slash_selected = 0;
    }

    fn edit_meta_escape(&mut self, code: KeyCode, shift: bool, total: usize) {
        self.meta_escape = false;
        let KeyCode::Char(ch) = code else {
            return;
        };
        let lower = ch.to_ascii_lowercase();
        if "13;[o".contains(lower) {
            self.meta_escape = true;
            return;
        }
        match lower {
            'd' => self.move_caret_to(word_left(&self.input, self.cursor), shift),
            'c' => self.move_caret_to(word_right(&self.input, self.cursor), shift),
            'a' => self.move_caret_to(0, shift),
            'b' => self.move_caret_to(total, shift),
            _ => {}
        }
    }

    fn edit_move_key(&mut self, code: KeyCode, word: bool, shift: bool, total: usize) -> bool {
        let to = match code {
            KeyCode::Left => {
                if word {
                    word_left(&self.input, self.cursor)
                } else {
                    self.cursor.saturating_sub(1)
                }
            }
            KeyCode::Right => {
                if word {
                    word_right(&self.input, self.cursor)
                } else {
                    (self.cursor + 1).min(total)
                }
            }
            KeyCode::Home => 0,
            KeyCode::End => total,
            _ => return false,
        };
        self.move_caret_to(to, shift);
        true
    }

    fn edit_backspace(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let start = if word {
            word_left(&self.input, self.cursor)
        } else {
            self.paste_token_before_caret()
                .unwrap_or_else(|| self.cursor.saturating_sub(1))
        };
        if start < self.cursor {
            self.replace_range(start, self.cursor, "");
        }
    }

    fn edit_delete(&mut self, word: bool, total: usize) {
        if self.delete_selection() {
            return;
        }
        let end = if word {
            word_right(&self.input, self.cursor)
        } else {
            (self.cursor + 1).min(total)
        };
        if end > self.cursor {
            self.replace_range(self.cursor, end, "");
        }
    }

    fn edit_char_key(&mut self, ch: char, mods: KeyModifiers, total: usize) {
        let ctrl_or_cmd = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
        let shift = mods.contains(KeyModifiers::SHIFT);
        if mods.contains(KeyModifiers::ALT) && !ctrl_or_cmd {
            self.edit_alt_char(ch, shift, total);
        } else if ctrl_or_cmd {
            self.edit_ctrl_char(ch, shift, total);
        } else {
            self.insert_str(&ch.to_string());
        }
    }

    // Option on macOS: iTerm2's natural editing and readline send
    // Esc b / Esc f / Esc d / Esc [ for word moves, and Terminal.app
    // with Option as Esc+ sends Esc Esc [ D, which arrives as
    // Alt+`[` then the arrow's letters. Other Option chords type
    // the characters of their own (Option+e then e is é).
    fn edit_alt_char(&mut self, ch: char, shift: bool, total: usize) {
        match ch.to_ascii_lowercase() {
            'b' => self.move_caret_to(word_left(&self.input, self.cursor), shift),
            'f' => self.move_caret_to(word_right(&self.input, self.cursor), shift),
            'd' => self.edit_delete(true, total),
            '[' | 'o' => self.meta_escape = true,
            _ => self.insert_str(&ch.to_string()),
        }
    }

    fn edit_ctrl_char(&mut self, ch: char, shift: bool, total: usize) {
        match ch.to_ascii_lowercase() {
            'a' => self.move_caret_to(0, shift),
            'e' => self.move_caret_to(total, shift),
            'u' => {
                let start = self.line_start();
                self.replace_range(start, self.cursor, "");
            }
            'w' => {
                let start = word_left(&self.input, self.cursor);
                self.replace_range(start, self.cursor, "");
            }
            _ => {}
        }
    }

    /// Moves the caret to `to`, starting or keeping a selection for Shift
    /// and dropping it otherwise.
    fn move_caret_to(&mut self, to: usize, extend: bool) {
        let to = to.min(self.input.chars().count());
        if extend {
            let anchor = self.selection_anchor.unwrap_or(self.cursor);
            self.cursor = to;
            self.selection_anchor = (anchor != to).then_some(anchor);
        } else {
            self.cursor = to;
            self.selection_anchor = None;
        }
    }

    /// The selected character range, low to high, when there is one.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        let (low, high) = if anchor <= self.cursor {
            (anchor, self.cursor)
        } else {
            (self.cursor, anchor)
        };
        (low < high).then_some((low, high))
    }

    /// Deletes the selected characters; true when there was a selection.
    fn delete_selection(&mut self) -> bool {
        let Some((low, high)) = self.selection() else {
            self.selection_anchor = None;
            return false;
        };
        self.replace_range(low, high, "");
        true
    }

    /// Replaces the characters `start..end` with `with` and leaves the
    /// caret after it; the selection is dropped.
    fn replace_range(&mut self, start: usize, end: usize, with: &str) {
        let start = start.min(end);
        let end_byte = char_to_byte(&self.input, end);
        let start_byte = char_to_byte(&self.input, start);
        if start_byte <= end_byte {
            self.input.replace_range(start_byte..end_byte, with);
        }
        self.cursor = start + with.chars().count();
        self.selection_anchor = None;
        self.pastes
            .retain(|(label, _)| self.input.contains(label.as_str()));
    }

    /// Attaches `path` to the message being typed and puts its `[image N]`
    /// token at the caret; returns the token that was shown.
    pub fn attach_image(&mut self, path: std::path::PathBuf) -> String {
        let label = format!("[image {}]", self.attachments.len() + 1);
        self.insert_str(&format!("{label} "));
        self.attachments.push((label.clone(), path));
        label
    }

    /// Text pasted into the input (bracketed paste or the clipboard): it
    /// replaces a selection and keeps its own newlines, collapsing long pastes
    /// into a `[Pasted text #N ...]` token while sending the whole text on
    /// submit. A paste while the lead's question is on screen counts as typing
    /// the answer.
    pub fn insert_paste(&mut self, text: &str) {
        if self.question_modal_open() {
            self.question_typing = true;
        }
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        if should_collapse_paste(&clean) {
            self.paste_seq += 1;
            let label = paste_label(self.paste_seq, &clean);
            self.insert_str(&format!("{label} "));
            self.pastes.push((label, clean));
        } else {
            self.insert_str(&clean);
        }
    }

    /// Returns the character start index if the text immediately before the
    /// caret ends with a collapsed paste token (with or without its trailing space).
    fn paste_token_before_caret(&self) -> Option<usize> {
        let before = &self.input[..char_to_byte(&self.input, self.cursor)];
        for (label, _) in &self.pastes {
            let spaced = format!("{label} ");
            for candidate in [spaced.as_str(), label.as_str()] {
                if before.ends_with(candidate) {
                    return Some(self.cursor.saturating_sub(candidate.chars().count()));
                }
            }
        }
        None
    }

    /// Replaces every collapsed paste token in `raw` with its stored text.
    fn expand_pastes(&self, raw: &str) -> String {
        if self.pastes.is_empty() {
            return raw.to_string();
        }
        let mut out = raw.to_string();
        for (label, content) in &self.pastes {
            out = out.replace(label.as_str(), content);
        }
        out
    }

    /// The line that is sent: every `[image N]` token taken out, and the
    /// attached files named after the message so the agent opens them as
    /// a reference (an image-only message still says something).
    fn expanded_message(&self, raw: &str) -> String {
        if self.attachments.is_empty() {
            return raw.to_string();
        }
        let mut text = raw.to_string();
        for (label, _) in &self.attachments {
            text = text.replace(label.as_str(), "");
        }
        crate::attachments::message(&text, &self.attachments)
    }

    /// Types `text` at the caret, replacing a selection.
    /// Whether the message ends in an odd run of backslashes at the caret,
    /// with a caret at the end: the continuation that `submit` turns into a
    /// newline (`\\` is a literal backslash).
    fn continues_on_backslash(&self) -> bool {
        let at_end = self.cursor == self.input.chars().count();
        let trailing = self
            .input
            .chars()
            .rev()
            .take_while(|ch| *ch == '\\')
            .count();
        at_end && trailing % 2 == 1
    }

    fn insert_str(&mut self, text: &str) {
        self.delete_selection();
        let byte = char_to_byte(&self.input, self.cursor);
        self.input.insert_str(byte, text);
        self.cursor += text.chars().count();
        self.slash_selected = 0;
    }

    /// The character index just after the last newline before the caret.
    fn line_start(&self) -> usize {
        let chars: Vec<char> = self.input.chars().take(self.cursor).collect();
        chars
            .iter()
            .rposition(|ch| *ch == '\n')
            .map_or(0, |index| index + 1)
    }

    fn submit(&mut self, config: &Config) -> CommandAction {
        // A line ending in a lone `\` continues on the next line, a newline
        // key that even a terminal which sends Shift+Enter as plain Enter has.
        if self.pending_question.is_none() && self.continues_on_backslash() {
            self.input.pop();
            self.cursor = self.input.chars().count();
            self.insert_str("\n");
            return CommandAction::None;
        }
        let expanded = self.expand_pastes(&self.input);
        let raw = expanded.trim().to_string();
        if raw.is_empty() && self.attachments.is_empty() {
            return CommandAction::None;
        }
        let (action, consumed) = self.submit_line(&raw, config, true);
        if consumed {
            self.clear_input();
        }
        action
    }

    /// Handles one line without touching the owner's input, so the phone can
    /// submit commands while the keyboard keeps a half-typed message.
    pub(crate) fn submit_text(&mut self, raw: &str, config: &Config) -> CommandAction {
        self.submit_line(raw.trim(), config, false).0
    }

    /// The action and whether the line was consumed (so `submit` may clear the
    /// input; a busy refusal keeps it for the owner to retry).
    fn submit_line(
        &mut self,
        raw: &str,
        config: &Config,
        record_history: bool,
    ) -> (CommandAction, bool) {
        let (shown, hidden) = without_hidden(raw);
        if let Some(note) = hidden_note(hidden) {
            self.push_system(&note);
        }
        let expanded = self.expanded_message(shown.trim());
        let raw = expanded.as_str();
        if raw.is_empty() {
            return (CommandAction::None, false);
        }
        if let Some(action) = end_command(raw) {
            return (action, true);
        }
        // Before an open question: neither is ever the answer to one.
        if self.queue_or_mute_line(raw, onerig_core::quota::now_ms()) {
            return (CommandAction::None, true);
        }
        if self.pending_question.is_some() {
            self.close_question();
            return (CommandAction::AnswerQuestion(raw.to_string()), true);
        }
        if let Some(parsed) = tab_command(raw) {
            return match parsed {
                Ok(action) => (action, true),
                Err(usage) => {
                    self.push_system(usage);
                    (CommandAction::None, true)
                }
            };
        }
        if let Some(result) = self.btw_line(raw, record_history) {
            return result;
        }
        if let Some(busy) = self.main_busy.clone() {
            if raw.starts_with('/') {
                // A command that needs an idle tab still waits for one.
                self.push_system(&format!("busy: {busy} — use /btw to ask meanwhile"));
                return (CommandAction::None, false);
            }
            // Plain words while the work runs are taken: a running lead
            // gets them with its next tool result, the rest goes as the
            // next message when the tab is free (owner's ask, 2026-12-15).
            if record_history {
                self.record_history(raw);
            }
            return (CommandAction::Steer(raw.to_string()), true);
        }
        (self.dispatch_idle(raw, config, record_history), true)
    }

    fn btw_line(&mut self, raw: &str, record_history: bool) -> Option<(CommandAction, bool)> {
        let rest = raw.strip_prefix("/btw")?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let text = rest.trim().to_string();
        if text.is_empty() {
            self.push_system("usage: /btw <question>");
            return Some((CommandAction::None, true));
        }
        if self.side_busy {
            self.push_system("busy: side turn already answering");
            return Some((CommandAction::None, false));
        }
        if record_history {
            self.record_history(raw);
        }
        Some((
            if self.main_busy.is_some() {
                CommandAction::Btw(text)
            } else {
                CommandAction::SendPlanner(text)
            },
            true,
        ))
    }

    fn dispatch_idle(&mut self, raw: &str, config: &Config, record_history: bool) -> CommandAction {
        if record_history {
            self.record_history(raw);
        }
        match raw {
            "/go" => CommandAction::Go,
            "/model" => CommandAction::OpenModelPicker,
            "/update" => CommandAction::Update,
            _ if raw.starts_with('@') => self.parse_direct_lane(raw, config),
            _ if raw.starts_with('/') => self.dispatch_with_args(raw, config),
            _ => CommandAction::SendPlanner(raw.to_string()),
        }
    }

    /// A slash command that may take words after its name, keyed on the name.
    fn dispatch_with_args(&mut self, raw: &str, config: &Config) -> CommandAction {
        match raw.split(' ').next().unwrap_or(raw) {
            "/copy" => self.copy_line(raw),
            "/scroll" => self.scroll_line(raw),
            "/lanes" => self.lanes_line(config),
            "/diff" => self.diff_line(raw),
            "/corrections" => self.corrections_line(raw),
            "/debuglog" => self.debuglog_line(raw),
            "/rewind" => self.rewind_line(raw),
            "/export" => export_line(raw),
            "/raw" => self.raw_line(raw),
            "/memory" => self.memory_line(raw),
            "/config" => self.config_line(raw),
            "/profile" => self.profile_line(raw),
            "/mode" => self.mode_line(raw),
            "/yolo" => self.yolo_line(raw),
            "/settings" => {
                let rest = raw.strip_prefix("/settings").unwrap_or_default();
                let (key, value) = crate::remote::parse_settings(rest);
                CommandAction::Settings(key, value)
            }
            _ => {
                self.push_system(&format!("unknown command: {raw}"));
                CommandAction::None
            }
        }
    }

    /// `/rewind [<task>] [yes] [--force]`: the task to go back to, and the two
    /// words that perform it.
    fn rewind_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/rewind").unwrap_or(raw).trim();
        let mut task = None;
        let mut confirm = false;
        let mut force = false;
        for part in rest.split_whitespace() {
            match part {
                "yes" => confirm = true,
                "--force" => force = true,
                other => match whole_number(other) {
                    Some(number) => task = Some(number),
                    None => {
                        self.push_system("usage: /rewind [<task>] [yes] [--force]");
                        return CommandAction::None;
                    }
                },
            }
        }
        CommandAction::Rewind {
            task,
            confirm,
            force,
        }
    }

    /// `/corrections [<task>]`: no argument, or a task number of one or more.
    fn corrections_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/corrections").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::Corrections(None);
        }
        match whole_number(rest) {
            Some(number) => CommandAction::Corrections(Some(number)),
            None => {
                self.push_system("usage: /corrections [<task>]");
                CommandAction::None
            }
        }
    }

    /// `/debuglog [<n>]`: no argument (the default count) or a line count of
    /// one or more.
    fn debuglog_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/debuglog").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::DebugLog(None);
        }
        match whole_number(rest) {
            Some(number) => CommandAction::DebugLog(Some(number)),
            None => {
                self.push_system("usage: /debuglog [<n>]");
                CommandAction::None
            }
        }
    }

    /// `/diff [<task>]`: no argument, or a task number of one or more.
    fn diff_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/diff").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::Diff(None);
        }
        match whole_number(rest) {
            Some(number) => CommandAction::Diff(Some(number)),
            None => {
                self.push_system("usage: /diff [<task>]");
                CommandAction::None
            }
        }
    }

    /// `/copy [<n>|all]`: the last `n` conversation lines (30 by default) or
    /// all of them, for the screen to put on the clipboard.
    fn copy_line(&mut self, raw: &str) -> CommandAction {
        match self.last_lines(raw, "/copy") {
            Some((text, lines)) => CommandAction::Copy { text, lines },
            None => CommandAction::None,
        }
    }

    /// `/scroll [<n>|all]`: the same lines `/copy` takes, printed to the
    /// terminal's own screen so native search and copy mode can reach them.
    fn scroll_line(&mut self, raw: &str) -> CommandAction {
        match self.last_lines(raw, "/scroll") {
            Some((text, lines)) => CommandAction::Scroll { text, lines },
            None => CommandAction::None,
        }
    }

    /// The last `n` conversation lines (`30` when bare, all for "all"), as the
    /// text and its count; a usage error or an empty chat says so and gives
    /// `None`.
    fn last_lines(&mut self, raw: &str, command: &str) -> Option<(String, usize)> {
        let rest = raw.strip_prefix(command).unwrap_or(raw).trim();
        let take = match rest {
            "" => COPY_DEFAULT_LINES,
            "all" => usize::MAX,
            other => match other.parse::<usize>() {
                Ok(count) if count >= 1 => count,
                _ => {
                    self.push_system(&format!("usage: {command} [<n>|all]"));
                    return None;
                }
            },
        };
        if self.lines.is_empty() {
            self.push_system("nothing here yet");
            return None;
        }
        let start = self.lines.len().saturating_sub(take);
        Some((
            format!("{}\n", self.lines[start..].join("\n")),
            self.lines.len() - start,
        ))
    }

    /// `/lanes`: every lane with its harness, its model and its state, and the
    /// three role chains, whole — the panel has no room for this and ends in
    /// `…` (owner's report, 2026-12-14).
    fn lanes_line(&mut self, config: &Config) -> CommandAction {
        if config.lanes.is_empty() {
            self.push_system("no lanes configured");
            return CommandAction::None;
        }
        let width = config
            .lanes
            .keys()
            .map(|name| name.chars().count())
            .max()
            .unwrap_or(4)
            .max(4);
        let mut lines = vec![format!("onerig  {} lanes", config.lanes.len())];
        for (name, lane) in &config.lanes {
            let model = lane.model.as_deref().unwrap_or("fake");
            let state = self
                .lanes
                .iter()
                .find(|row| &row.name == name)
                .map_or_else(|| NOT_PROBED.to_string(), PanelLane::state);
            lines.push(format!(
                "  {name:<width$}  {:<8}  {model:<24}  {state}",
                lane.harness.name()
            ));
        }
        lines.push("onerig  roles".to_string());
        for (role, chain) in [
            ("plan", &config.roles.planner),
            ("rev ", &config.roles.reviewer),
            ("work", &config.roles.worker),
        ] {
            lines.push(format!(
                "  {role}: {}",
                crate::chat::picker::role_chain_summary(config, chain)
            ));
        }
        self.push_lines(lines);
        CommandAction::None
    }

    /// `/raw`, `/raw --copass` and their optional lane name.
    fn raw_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/raw").unwrap_or(raw).trim();
        let mut lane = None;
        let mut copass = false;
        for part in rest.split_whitespace() {
            if part == "--copass" && !copass {
                copass = true;
            } else if lane.is_none() && !part.starts_with('-') {
                lane = Some(part.to_string());
            } else {
                self.push_system("usage: /raw [--copass] [<lane>]");
                return CommandAction::None;
            }
        }
        CommandAction::Raw { lane, copass }
    }

    /// `/memory`, `/memory add <text>`, `/memory lesson <text>` and
    /// `/memory edit`.
    fn memory_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/memory").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::Memory;
        }
        if rest == "edit" {
            return CommandAction::MemoryEdit;
        }
        for (word, kind) in [("add ", EntryKind::Note), ("lesson ", EntryKind::Lesson)] {
            if let Some(text) = rest.strip_prefix(word) {
                let text = text.trim();
                if !text.is_empty() {
                    return CommandAction::MemoryAdd {
                        kind,
                        text: text.to_string(),
                    };
                }
            }
        }
        self.push_system("usage: /memory [add <text>|lesson <text>|edit]");
        CommandAction::None
    }

    fn config_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/config").unwrap_or(raw).trim();
        match rest {
            "history" => CommandAction::ConfigHistory,
            "undo" => CommandAction::ConfigUndo,
            "undo yes" => CommandAction::ConfigUndoYes,
            _ => {
                self.push_system("usage: /config history|undo");
                CommandAction::None
            }
        }
    }

    fn profile_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/profile").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::Profiles;
        }
        if rest == "save" {
            self.push_system("usage: /profile save <name>");
            return CommandAction::None;
        }
        if let Some(name) = rest.strip_prefix("save ") {
            let name = name.trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                self.push_system("usage: /profile save <name>");
                return CommandAction::None;
            }
            return CommandAction::ProfileSave(name.to_string());
        }
        if rest.contains(char::is_whitespace) {
            self.push_system("usage: /profile [<name>|save <name>]");
            return CommandAction::None;
        }
        CommandAction::ProfileApply(rest.to_string())
    }

    /// `/mode`, `/mode lead` and `/mode pipeline`.
    fn mode_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/mode").unwrap_or(raw).trim();
        if rest.is_empty() {
            return CommandAction::Mode(None);
        }
        match WorkMode::from_name(rest) {
            Some(mode) => CommandAction::Mode(Some(mode)),
            None => {
                self.push_system("usage: /mode [lead|pipeline]");
                CommandAction::None
            }
        }
    }

    /// `/yolo`, `/yolo on` and `/yolo off`.
    fn yolo_line(&mut self, raw: &str) -> CommandAction {
        let rest = raw.strip_prefix("/yolo").unwrap_or(raw).trim();
        match rest {
            "" => CommandAction::Yolo(None),
            "on" => CommandAction::Yolo(Some(true)),
            "off" => CommandAction::Yolo(Some(false)),
            _ => {
                self.push_system("usage: /yolo [on|off]");
                CommandAction::None
            }
        }
    }

    fn parse_direct_lane(&mut self, raw: &str, config: &Config) -> CommandAction {
        let rest = &raw[1..];
        let Some((lane, text)) = rest.split_once(char::is_whitespace) else {
            self.push_system("usage: @<lane> <task>");
            return CommandAction::None;
        };
        let text = text.trim();
        if lane.is_empty() || text.is_empty() {
            self.push_system("usage: @<lane> <task>");
            return CommandAction::None;
        }
        if !config.roles.worker.iter().any(|w| w == lane) {
            self.push_system(&format!("lane {lane} is not in roles.worker"));
            return CommandAction::None;
        }
        if config.lanes[lane].is_off() {
            self.push_system(&format!("lane {lane} is off"));
            return CommandAction::None;
        }
        CommandAction::DirectLane {
            lane: lane.to_string(),
            text: text.to_string(),
        }
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.attachments.clear();
        self.pastes.clear();
        self.paste_seq = 0;
        self.history_pos = None;
        self.scroll_from_bottom = 0;
        self.slash_selected = 0;
    }

    fn record_history(&mut self, entry: &str) {
        if self.history.last().map(String::as_str) != Some(entry) {
            self.history.push(entry.to_string());
        }
    }

    fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_pos {
            None => self.history.len() - 1,
            Some(pos) => pos.saturating_sub(1),
        };
        self.history_pos = Some(next);
        self.input = self.history[next].clone();
        self.cursor = self.input.chars().count();
        self.selection_anchor = None;
        self.pastes.clear();
    }

    fn history_down(&mut self) {
        let Some(pos) = self.history_pos else {
            return;
        };
        if pos + 1 >= self.history.len() {
            self.history_pos = None;
            self.input.clear();
            self.cursor = 0;
            self.pastes.clear();
        } else {
            let next = pos + 1;
            self.history_pos = Some(next);
            self.input = self.history[next].clone();
            self.cursor = self.input.chars().count();
            self.selection_anchor = None;
            self.pastes.clear();
        }
    }
}

const COLLAPSE_LINES: usize = 6;
const COLLAPSE_CHARS: usize = 400;

fn should_collapse_paste(text: &str) -> bool {
    text.matches('\n').count() + 1 >= COLLAPSE_LINES || text.chars().count() > COLLAPSE_CHARS
}

fn paste_label(seq: usize, text: &str) -> String {
    let extra = text.matches('\n').count();
    if extra > 0 {
        format!("[Pasted text #{seq} +{extra} lines]")
    } else {
        format!("[Pasted text #{seq} {} chars]", text.chars().count())
    }
}

/// The label the input box carries in its frame: the mode and where the
/// next message goes, e.g. ` lead · claude · opus (xhigh) `. The model
/// drops its provider prefix (`opencode-go/deepseek-v4.1-flash` reads
/// `deepseek-v4.1-flash`).
fn context_chip(config: &Config) -> String {
    let (mode, chain) = match config.run.mode {
        WorkMode::Lead => ("lead", &config.roles.lead),
        WorkMode::Pipeline => ("pipeline", &config.roles.planner),
    };
    let Some(lane) = chain.first().and_then(|name| config.lanes.get(name)) else {
        return format!(" {mode} ");
    };
    let model = lane.model.as_deref().unwrap_or("default");
    let short = model.rsplit('/').next().unwrap_or(model);
    let effort = lane
        .effort
        .map(|effort| format!(" · {}", effort.as_str()))
        .unwrap_or_default();
    format!(" {mode} · {} · {short}{effort} ", lane.harness.name())
}

fn lane_status_from_policy(event: &PolicyEvent) -> Option<(&String, String)> {
    match event {
        PolicyEvent::Probe { lane, ok, .. } => {
            Some((lane, if *ok { "ok" } else { "failed" }.to_string()))
        }
        PolicyEvent::LaneExhausted { lane, .. } => Some((lane, "exhausted".to_string())),
        PolicyEvent::LaneSkipped { lane } => Some((lane, "skipped".to_string())),
        PolicyEvent::Quota {
            lane,
            remaining_fraction,
            ..
        } => Some((lane, plain::percent_left(*remaining_fraction))),
        PolicyEvent::LaneSelected { .. }
        | PolicyEvent::Handover { .. }
        | PolicyEvent::Resumed { .. }
        | PolicyEvent::Memory { .. }
        | PolicyEvent::OwnBranch { .. }
        | PolicyEvent::Kibitz { .. }
        | PolicyEvent::Rewound { .. } => None,
    }
}

/// The phone's progress line changes no more than once a minute: `under a
/// minute` first, then the whole minutes.
fn progress_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        "under a minute".to_string()
    } else {
        format!("{} min", seconds / 60)
    }
}

/// A progress step cut to one line and `PROGRESS_STEP_CHARS` characters.
fn clip_step(step: &str) -> String {
    let line = step.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= PROGRESS_STEP_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(PROGRESS_STEP_CHARS).collect();
    format!("{}…", cut.trim_end())
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Where the word left of `from` starts: the whitespace just before it
/// skipped, then the run of the same kind (word characters or
/// punctuation). A word jump lands where the next word begins.
fn word_left(text: &str, from: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = from.min(chars.len());
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    if i > 0 {
        let kind = char_kind(chars[i - 1]);
        while i > 0 && !chars[i - 1].is_whitespace() && char_kind(chars[i - 1]) == kind {
            i -= 1;
        }
    }
    i
}

/// Where the word right of `from` ends: the whitespace just after it
/// skipped, then the run of the same kind. A word jump lands after the
/// word. A trailing run of whitespace moves to the end of the text.
fn word_right(text: &str, from: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = from.min(chars.len());
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i < chars.len() {
        let kind = char_kind(chars[i]);
        while i < chars.len() && !chars[i].is_whitespace() && char_kind(chars[i]) == kind {
            i += 1;
        }
    }
    i
}

fn char_kind(ch: char) -> u8 {
    if ch.is_alphanumeric() || ch == '_' {
        0
    } else {
        1
    }
}

/// The two commands that are taken whatever the tab does.
fn end_command(raw: &str) -> Option<CommandAction> {
    match raw {
        "/stop" => Some(CommandAction::StopMain),
        "/quit" => Some(CommandAction::Quit),
        _ => None,
    }
}

/// The tab commands; `Some` only for commands that work while a tab is busy.
fn tab_command(raw: &str) -> Option<Result<CommandAction, &'static str>> {
    let (name, rest) = match raw.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, Some(rest.trim())),
        None => (raw, None),
    };
    match name {
        "/close" => Some(Ok(CommandAction::CloseTab)),
        "/sessions" => Some(Ok(CommandAction::OpenSessions)),
        "/resume" => Some(Ok(CommandAction::Resume(optional_arg(rest)))),
        "/title" => Some(Ok(CommandAction::Title(optional_arg(rest)))),
        "/tab" => Some(switch_command(rest)),
        _ => open_command(name, rest).or_else(|| screen_toggle_command(name, rest)),
    }
}

/// The commands that open a tab: `/new`, and `/project` (which also edits the
/// project list); `None` for any other name.
fn open_command(name: &str, rest: Option<&str>) -> Option<Result<CommandAction, &'static str>> {
    if name == "/new" {
        Some(Ok(CommandAction::NewTab(optional_arg(rest))))
    } else if name == "/project" {
        Some(
            crate::chat::project_cmd::parse_project(rest.unwrap_or("")).map(CommandAction::Project),
        )
    } else {
        None
    }
}

fn screen_toggle_command(
    name: &str,
    rest: Option<&str>,
) -> Option<Result<CommandAction, &'static str>> {
    match name {
        "/mouse" => Some(mouse_command(rest)),
        "/remote" => Some(remote_command(rest)),
        "/clean" => Some(
            crate::chat::clean_cmd::parse_clean(rest)
                .map(|confirm| CommandAction::Clean { confirm }),
        ),
        _ => None,
    }
}

fn optional_arg(rest: Option<&str>) -> Option<String> {
    rest.filter(|s| !s.is_empty()).map(str::to_string)
}

/// The `/tab` argument: a whole number of one or more.
fn switch_command(rest: Option<&str>) -> Result<CommandAction, &'static str> {
    match rest.and_then(whole_number) {
        Some(number) => Ok(CommandAction::SwitchTab(number)),
        None => Err("usage: /tab <n>"),
    }
}

/// `/export`: no argument, or a path.
fn export_line(raw: &str) -> CommandAction {
    let rest = raw.strip_prefix("/export").unwrap_or(raw).trim();
    CommandAction::Export(optional_arg((!rest.is_empty()).then_some(rest)))
}

/// A whole number of one or more, as `/tab` takes it.
pub(crate) fn whole_number(text: &str) -> Option<usize> {
    text.parse::<usize>().ok().filter(|number| *number >= 1)
}

/// A bare `/mouse` turns clicks on or off; any argument is a usage error.
fn mouse_command(rest: Option<&str>) -> Result<CommandAction, &'static str> {
    match rest {
        None => Ok(CommandAction::ToggleMouse),
        Some(_) => Err("usage: /mouse"),
    }
}

/// The `/remote` forms that change a setting; anything else is a usage error.
fn remote_setting(rest: &str) -> Result<CommandAction, &'static str> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let owned = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
    let action = match words.as_slice() {
        ["topics", "on"] => RemoteAction::Topics(true),
        ["topics", "off"] => RemoteAction::Topics(false),
        ["web", "off"] => RemoteAction::WebOff,
        ["web", listen, host_names @ ..] => RemoteAction::Web {
            listen: listen.to_string(),
            host_names: owned(host_names),
        },
        ["lanes", "none"] => RemoteAction::Lanes(Vec::new()),
        ["lanes", lanes @ ..] if !lanes.is_empty() => RemoteAction::Lanes(owned(lanes)),
        _ => return Err(concat!("usage: ", remote_usage!())),
    };
    Ok(CommandAction::Remote(action))
}

/// `/remote` and its forms; it works while a tab is busy, like `/new`.
fn remote_command(rest: Option<&str>) -> Result<CommandAction, &'static str> {
    match rest {
        None => Ok(CommandAction::Remote(RemoteAction::Status)),
        Some("off") => Ok(CommandAction::Remote(RemoteAction::Off)),
        Some("pair") => Ok(CommandAction::Remote(RemoteAction::Pair)),
        Some("pair web") => Ok(CommandAction::Remote(RemoteAction::PairWeb)),
        Some("unpair") => Ok(CommandAction::Remote(RemoteAction::Unpair)),
        Some("unpair web") => Ok(CommandAction::Remote(RemoteAction::UnpairWeb)),
        Some(other) => remote_setting(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{EXAMPLE, parse};

    fn cfg() -> Config {
        parse(EXAMPLE, false).unwrap()
    }

    fn type_line(chat: &mut Chat, cfg: &Config, line: &str) -> CommandAction {
        for ch in line.chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), cfg);
        }
        chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), cfg)
    }

    #[test]
    fn refresh_quota_reads_each_lanes_pool_into_the_panel() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let data = tempfile::tempdir().unwrap();
        let now = 1_795_464_900_000;
        let reset = now + 3 * 86_400_000;
        let lane = &cfg.lanes["deepseek"];
        let mut store = onerig_core::quota::QuotaStore::default();
        store.record(
            &onerig_core::quota::pool_key(lane),
            &[onerig_core::runner::QuotaWindowReport {
                window: onerig_core::runner::QuotaWindow::SevenDay,
                remaining_fraction: 0.14,
                reset_at: Some(reset),
            }],
            true,
            now,
        );
        store.save(data.path()).unwrap();

        chat.refresh_quota(&cfg, data.path(), now);

        let row = chat
            .lanes
            .iter()
            .find(|row| row.name == "deepseek")
            .unwrap();
        let report = onerig_core::quota::QuotaStore::read(data.path())
            .current("codex:default", now)
            .unwrap();
        assert_eq!(
            row.quota.as_deref(),
            Some(onerig_core::quota::panel_text(&report).as_str())
        );
    }

    #[test]
    fn a_lane_with_a_budget_shows_what_it_used_beside_its_quota() {
        let mut cfg = cfg();
        cfg.lanes.get_mut("deepseek").unwrap().budget = Some(onerig_core::config::Budget {
            usd: Some(5.0),
            tokens: None,
            per: onerig_core::config::Period::Day,
        });
        let mut chat = Chat::new(&cfg);
        let data = tempfile::tempdir().unwrap();

        chat.refresh_quota(&cfg, data.path(), 1_795_464_900_000);

        let row = chat
            .lanes
            .iter_mut()
            .find(|row| row.name == "deepseek")
            .unwrap();
        assert_eq!(row.quota_text().as_deref(), Some("$0.00 of $5.00 a day"));
        row.quota = Some("14% of 7-day left".into());
        row.status = "ok".into();
        assert_eq!(row.state(), "ok · $0.00 of $5.00 a day · 14% of 7-day left");
        assert!(
            chat.lanes
                .iter()
                .all(|row| row.name == "deepseek" || row.budget.is_none())
        );
    }

    fn ours_status(now: u64) -> onerig_core::gateway::Status {
        onerig_core::gateway::Status {
            v: 1,
            pid: 4242,
            listen: "127.0.0.1:4610".into(),
            updated_at: now,
            groups: std::collections::BTreeMap::from([(
                "g".to_string(),
                onerig_core::gateway::GroupStatus {
                    api: "messages".into(),
                    members: vec![
                        onerig_core::gateway::MemberStatus {
                            name: "ready".into(),
                            vendor: "api.anthropic.com".into(),
                            state: onerig_core::gateway::MemberState::Ready,
                            until: None,
                            retry_at: None,
                            reason: None,
                        },
                        onerig_core::gateway::MemberStatus {
                            name: "cooling".into(),
                            vendor: "api.anthropic.com".into(),
                            state: onerig_core::gateway::MemberState::Cooling,
                            until: Some(now + 5_000),
                            retry_at: None,
                            reason: None,
                        },
                    ],
                },
            )]),
        }
    }

    #[test]
    fn refresh_quota_shows_an_ours_lane_by_its_group() {
        let mut cfg = cfg();
        let lane = cfg.lanes.get_mut("deepseek").unwrap();
        lane.base_url = Some("http://127.0.0.1:4610".into());
        lane.model = Some("g".into());
        let mut chat = Chat::new(&cfg);
        let data = tempfile::tempdir().unwrap();
        let now = 1_000_000;
        onerig_core::gateway::write_endpoint(data.path(), "127.0.0.1:4610").unwrap();
        onerig_core::gateway::write_status(data.path(), &ours_status(now)).unwrap();

        chat.refresh_quota(&cfg, data.path(), now);

        let row = chat
            .lanes
            .iter()
            .find(|row| row.name == "deepseek")
            .unwrap();
        assert_eq!(row.quota.as_deref(), Some("gateway 1/2"));

        let empty = tempfile::tempdir().unwrap();
        onerig_core::gateway::write_endpoint(empty.path(), "127.0.0.1:4610").unwrap();
        chat.refresh_quota(&cfg, empty.path(), now);
        let row = chat
            .lanes
            .iter()
            .find(|row| row.name == "deepseek")
            .unwrap();
        assert_eq!(row.quota.as_deref(), Some("gateway not running"));
    }

    #[test]
    fn a_quota_record_updates_the_lanes_panel_text() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let now = onerig_core::quota::now_ms();
        let record = LogRecord {
            ts: now,
            task: None,
            attempt: None,
            lane: Some("deepseek".into()),
            entry: LogEntry::Harness(HarnessEvent::Quota(onerig_core::runner::QuotaEvent {
                windows: vec![onerig_core::runner::QuotaWindowReport {
                    window: onerig_core::runner::QuotaWindow::SevenDay,
                    remaining_fraction: 0.14,
                    reset_at: Some(now + 3_600_000),
                }],
                overage: true,
            })),
        };

        chat.apply_log(&record, &mut LogFormatter::default());

        let row = chat
            .lanes
            .iter()
            .find(|row| row.name == "deepseek")
            .unwrap();
        let text = row.quota.as_deref().unwrap();
        assert!(text.starts_with("14% of 7-day left"), "{text}");
        assert!(text.ends_with(", using overage"), "{text}");
    }

    #[test]
    fn busy_plain_text_is_taken_as_a_steer_and_slash_commands_wait_for_idle() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());

        assert_eq!(
            type_line(&mut chat, &cfg, "new goal"),
            CommandAction::Steer("new goal".into())
        );
        assert!(chat.input.is_empty(), "the taken words leave the input");

        // A command that needs an idle tab still says busy and keeps its line.
        assert_eq!(type_line(&mut chat, &cfg, "/update"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("busy: run"));
        assert_eq!(chat.input, "/update");
        chat.input.clear();
        chat.cursor = 0;

        assert_eq!(
            type_line(&mut chat, &cfg, "/btw how far?"),
            CommandAction::Btw("how far?".into())
        );
        assert!(chat.input.is_empty());

        chat.side_busy = true;
        assert_eq!(
            type_line(&mut chat, &cfg, "/btw again"),
            CommandAction::None
        );
        assert!(chat.lines.last().unwrap().contains("side turn"));

        assert_eq!(
            chat.handle_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &cfg
            ),
            CommandAction::StopMain
        );
    }

    #[test]
    fn direct_lane_validates_worker_membership_and_history_navigates() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "@plan nope"),
            CommandAction::None
        );
        assert!(chat.lines.last().unwrap().contains("not in roles.worker"));

        assert_eq!(
            type_line(&mut chat, &cfg, "@deepseek fix typo"),
            CommandAction::DirectLane {
                lane: "deepseek".into(),
                text: "fix typo".into()
            }
        );

        chat.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &cfg);
        assert_eq!(chat.input, "@deepseek fix typo");
        chat.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &cfg);
        assert!(chat.input.is_empty());
    }

    #[test]
    fn editing_scroll_commands_picker_and_panel_updates_work() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        // Input editing: Left, Right, Home, End, Backspace, Delete.
        for c in "abcd".chars() {
            chat.handle_key(key(KeyCode::Char(c)), &cfg);
        }
        chat.handle_key(key(KeyCode::Left), &cfg);
        chat.handle_key(key(KeyCode::Backspace), &cfg);
        assert_eq!(chat.input, "abd");
        chat.handle_key(key(KeyCode::Home), &cfg);
        chat.handle_key(key(KeyCode::Delete), &cfg);
        chat.handle_key(key(KeyCode::End), &cfg);
        chat.handle_key(key(KeyCode::Left), &cfg);
        chat.handle_key(key(KeyCode::Right), &cfg);
        assert_eq!(chat.input, "bd");

        chat.input.clear();
        chat.cursor = 0;
        assert_eq!(
            chat.handle_key(
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
                &cfg
            ),
            CommandAction::Quit
        );

        assert_eq!(type_line(&mut chat, &cfg, "/go"), CommandAction::Go);
        assert_eq!(
            type_line(&mut chat, &cfg, "/model"),
            CommandAction::OpenModelPicker
        );
        assert_eq!(type_line(&mut chat, &cfg, "/quit"), CommandAction::Quit);
        assert_eq!(type_line(&mut chat, &cfg, "/stop"), CommandAction::StopMain);
        assert_eq!(type_line(&mut chat, &cfg, "/bogus"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("unknown command"));

        // Scroll PageUp / PageDown.
        for i in 0..20 {
            chat.push_system(&format!("line {i}"));
        }
        chat.handle_key(key(KeyCode::PageUp), &cfg);
        assert!(chat.scroll_from_bottom > 0);
        chat.handle_key(key(KeyCode::PageDown), &cfg);
        assert_eq!(chat.scroll_from_bottom, 0);

        // Picker intercepts keys and closes cleanly.
        chat.open_picker(&cfg);
        chat.set_models(
            ProviderId::AgyDirect,
            Fetched {
                models: vec![("gemini-4".into(), "Gemini".into())],
                efforts: ModelEfforts::new(),
            },
        );
        chat.set_models(
            ProviderId::OpenCode,
            Fetched {
                models: vec![("opencode-go/deepseek-v4.1-flash".into(), "Flash".into())],
                efforts: ModelEfforts::new(),
            },
        );
        assert_eq!(
            chat.handle_key(key(KeyCode::Esc), &cfg),
            CommandAction::None
        );
        assert!(chat.picker.is_none());

        // Panel policy & run updates.
        let mut fmt = LogFormatter::default();
        let rec = |task, entry| LogRecord {
            ts: 1,
            task,
            attempt: Some(1),
            lane: None,
            entry,
        };
        chat.apply_log(
            &rec(
                None,
                LogEntry::Policy(PolicyEvent::Probe {
                    lane: "plan".into(),
                    ok: true,
                    message: "v1".into(),
                }),
            ),
            &mut fmt,
        );
        chat.apply_log(
            &rec(
                None,
                LogEntry::Policy(PolicyEvent::LaneSkipped {
                    lane: "deepseek".into(),
                }),
            ),
            &mut fmt,
        );
        assert!(
            chat.lanes
                .iter()
                .any(|l| l.name == "deepseek" && l.status == "skipped")
        );
        chat.apply_log(
            &rec(
                Some(1),
                LogEntry::State(StateEvent::Plan {
                    tasks: 2,
                    titles: vec!["one".into(), "two".into()],
                }),
            ),
            &mut fmt,
        );
        assert!(chat.active_run_snapshot().is_none());
    }

    #[test]
    fn slash_menu_filters_navigates_completes_and_executes() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        chat.handle_key(key(KeyCode::Char('/')), &cfg);
        assert_eq!(chat.slash_matches().len(), SLASH_COMMANDS.len());

        // Move Down -> /model (index 1), Enter runs OpenModelPicker immediately.
        chat.handle_key(key(KeyCode::Down), &cfg);
        assert_eq!(chat.slash_selected, 1);
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter), &cfg),
            CommandAction::OpenModelPicker
        );

        // Filter "/b" -> /btw, Tab completes with trailing space, then Enter works.
        chat.handle_key(key(KeyCode::Char('/')), &cfg);
        chat.handle_key(key(KeyCode::Char('b')), &cfg);
        assert_eq!(chat.slash_matches().len(), 1);
        chat.handle_key(key(KeyCode::Tab), &cfg);
        assert_eq!(chat.input, "/btw ");
        assert!(chat.slash_matches().is_empty());

        // Esc dismisses slash menu; Enter on "/b" fills "/btw " without submitting.
        chat.clear_input();
        chat.handle_key(key(KeyCode::Char('/')), &cfg);
        chat.handle_key(key(KeyCode::Char('b')), &cfg);
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter), &cfg),
            CommandAction::None
        );
        assert_eq!(chat.input, "/btw ");
        chat.clear_input();
        chat.handle_key(key(KeyCode::Char('/')), &cfg);
        chat.handle_key(key(KeyCode::Up), &cfg);
        chat.handle_key(key(KeyCode::Esc), &cfg);
        assert!(chat.input.is_empty());
    }

    #[test]
    fn update_is_dispatched_only_when_idle() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(type_line(&mut chat, &cfg, "/update"), CommandAction::Update);

        chat.main_busy = Some("run".into());
        assert_eq!(type_line(&mut chat, &cfg, "/update"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("busy: run"));
    }

    #[test]
    fn config_and_profile_commands_parse() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/config history"),
            CommandAction::ConfigHistory
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/config undo"),
            CommandAction::ConfigUndo
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/config undo yes"),
            CommandAction::ConfigUndoYes
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/profile"),
            CommandAction::Profiles
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/profile cheap"),
            CommandAction::ProfileApply("cheap".into())
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/profile save best"),
            CommandAction::ProfileSave("best".into())
        );

        // A bare `/config` only completes the command; submitting it asks for
        // the argument.
        assert_eq!(chat.submit_text("/config", &cfg), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /config"));
        for bad in ["/config nope", "/config undo later"] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
            assert!(
                chat.lines.last().unwrap().contains("usage: /config"),
                "{bad}: {:?}",
                chat.lines.last()
            );
        }
        for bad in ["/profile save", "/profile two words"] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
            assert!(
                chat.lines.last().unwrap().contains("usage: /profile"),
                "{bad}: {:?}",
                chat.lines.last()
            );
        }
    }

    #[test]
    fn mode_parses_bare_lead_and_pipeline_and_refuses_the_rest() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(chat.submit_text("/mode", &cfg), CommandAction::Mode(None));
        assert_eq!(
            type_line(&mut chat, &cfg, "/mode lead"),
            CommandAction::Mode(Some(WorkMode::Lead))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/mode pipeline"),
            CommandAction::Mode(Some(WorkMode::Pipeline))
        );
        for bad in ["/mode auto", "/mode lead now", "/mode 1"] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
            assert!(
                chat.lines.last().unwrap().contains("usage: /mode"),
                "{bad}: {:?}",
                chat.lines.last()
            );
        }
    }

    #[test]
    fn the_phone_progress_line_says_what_and_how_long() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        assert_eq!(
            chat.progress_text(),
            None,
            "an idle tab has no progress line"
        );

        chat.main_busy = Some("lead".into());
        chat.busy_since = Some(Instant::now() - Duration::from_secs(40));
        assert_eq!(
            chat.progress_text().as_deref(),
            Some("⏳ Working — under a minute — lead")
        );

        // A side turn alone is named btw.
        chat.main_busy = None;
        chat.side_busy = true;
        assert_eq!(
            chat.progress_text().as_deref(),
            Some("⏳ Working — under a minute — btw")
        );

        // The lead's last tool line is the step, and the minutes count up.
        chat.side_busy = false;
        chat.main_busy = Some("lead".into());
        chat.busy_since = Some(Instant::now() - Duration::from_secs(24 * 60 + 5));
        chat.push_system("lead → delegate \"Add retry\" · queued");
        assert_eq!(
            chat.progress_text().as_deref(),
            Some("⏳ Working — 24 min — delegate \"Add retry\" · queued")
        );
    }

    #[test]
    fn a_long_progress_step_is_cut_to_one_line() {
        assert_eq!(clip_step("  first line\nsecond"), "first line");

        let long = "x".repeat(PROGRESS_STEP_CHARS + 10);
        let cut = clip_step(&long);
        assert_eq!(cut.chars().count(), PROGRESS_STEP_CHARS + 1);
        assert!(cut.ends_with('…'), "{cut}");
    }

    #[test]
    fn shift_enter_starts_a_new_line_and_enter_sends_the_whole_message() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code, modifiers| KeyEvent::new(code, modifiers);

        for ch in "first line".chars() {
            chat.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT), &cfg),
            CommandAction::None,
            "Shift+Enter does not send"
        );
        for ch in "second line".chars() {
            chat.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(chat.input, "first line\nsecond line");
        assert_eq!(chat.cursor, "first line\nsecond line".chars().count());

        let sent = chat.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), &cfg);

        assert_eq!(
            sent,
            CommandAction::SendPlanner("first line\nsecond line".to_string())
        );
        assert!(chat.input.is_empty(), "the line was cleared after sending");
    }

    #[test]
    fn ctrl_j_and_ctrl_enter_are_the_newline_too() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        for ch in "one".chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            chat.handle_key(
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
                &cfg
            ),
            CommandAction::None
        );
        for ch in "two".chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            chat.handle_key(
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
                &cfg
            ),
            CommandAction::None
        );
        assert_eq!(chat.input, "one\ntwo\n", "Ctrl+J is the line feed");

        chat.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE), &cfg);
        assert_eq!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL), &cfg),
            CommandAction::None
        );
        assert_eq!(chat.input, "one\ntwo\n3\n");
    }

    #[test]
    fn alt_enter_and_a_trailing_backslash_start_a_new_line_too() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        for ch in "option".chars() {
            chat.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter, KeyModifiers::ALT), &cfg),
            CommandAction::None,
            "Option/Alt+Enter does not send"
        );
        for ch in "one".chars() {
            chat.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        chat.handle_key(key(KeyCode::Char('\\'), KeyModifiers::NONE), &cfg);
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), &cfg),
            CommandAction::None,
            "a trailing backslash continues the line"
        );
        assert_eq!(chat.input, "option\none\n");
        for ch in "two".chars() {
            chat.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        let sent = chat.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), &cfg);
        assert_eq!(
            sent,
            CommandAction::SendPlanner("option\none\ntwo".to_string())
        );

        // Two backslashes are a literal backslash at the end of the message.
        let mut literal = Chat::new(&cfg);
        for ch in "path \\\\".chars() {
            literal.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            literal.handle_key(key(KeyCode::Enter, KeyModifiers::NONE), &cfg),
            CommandAction::SendPlanner("path \\\\".to_string())
        );
    }

    #[test]
    fn shift_enter_inside_the_slash_menu_starts_a_line_not_a_command() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        for ch in "/mode".chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }

        assert_eq!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT), &cfg),
            CommandAction::None
        );
        assert_eq!(chat.input, "/mode\n", "no command was completed or run");

        chat.clear_input();
        for ch in "/mode".chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &cfg);
        }
        assert_eq!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), &cfg),
            CommandAction::None
        );
        assert_eq!(chat.input, "/mode\n", "Option+Enter does not run it either");
    }

    #[test]
    fn typing_mode_exactly_submits_the_mode_not_the_model_picker() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/mode"),
            CommandAction::Mode(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/mode pipeline"),
            CommandAction::Mode(Some(WorkMode::Pipeline))
        );
    }

    #[test]
    fn yolo_parses_bare_on_and_off_and_refuses_the_rest() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(chat.submit_text("/yolo", &cfg), CommandAction::Yolo(None));
        assert_eq!(
            type_line(&mut chat, &cfg, "/yolo on"),
            CommandAction::Yolo(Some(true))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/yolo off"),
            CommandAction::Yolo(Some(false))
        );
        for bad in ["/yolo yes", "/yolo on now", "/yolo 1"] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
            assert!(
                chat.lines.last().unwrap().contains("usage: /yolo"),
                "{bad}: {:?}",
                chat.lines.last()
            );
        }
    }

    #[test]
    fn the_slash_menu_lists_yolo_right_after_mode() {
        let mode = SLASH_COMMANDS
            .iter()
            .position(|command| command.name == "/mode")
            .unwrap();
        assert_eq!(SLASH_COMMANDS[mode + 1].name, "/yolo");
        assert_eq!(SLASH_COMMANDS[mode + 1].usage, "/yolo [on|off]");
        assert_eq!(
            SLASH_COMMANDS[mode + 1].description,
            "show or switch whether the lead may run any command (merge, push)"
        );
    }

    #[test]
    fn configuration_commands_wait_for_the_tab_to_be_idle() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());

        for line in ["/config undo", "/profile", "/profile cheap"] {
            assert_eq!(
                type_line(&mut chat, &cfg, line),
                CommandAction::None,
                "{line}"
            );
            assert!(
                chat.lines.last().unwrap().contains("busy: run"),
                "{line}: {:?}",
                chat.lines.last()
            );
        }
    }

    #[test]
    fn the_slash_menu_lists_and_completes_config_and_profile() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        chat.handle_key(key(KeyCode::Char('/')), &cfg);
        let names: Vec<&str> = chat.slash_matches().iter().map(|cmd| cmd.name).collect();
        assert!(names.contains(&"/config"), "{names:?}");
        assert!(names.contains(&"/profile"), "{names:?}");

        chat.clear_input();
        for ch in "/conf".chars() {
            chat.handle_key(key(KeyCode::Char(ch)), &cfg);
        }
        let names: Vec<&str> = chat.slash_matches().iter().map(|cmd| cmd.name).collect();
        assert_eq!(names, ["/config"]);

        chat.clear_input();
        for ch in "/pro".chars() {
            chat.handle_key(key(KeyCode::Char(ch)), &cfg);
        }
        let names: Vec<&str> = chat.slash_matches().iter().map(|cmd| cmd.name).collect();
        assert_eq!(names, ["/profile", "/project"]);
    }

    #[test]
    fn the_slash_popup_lists_update_for_up() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        for ch in "/up".chars() {
            chat.handle_key(key(KeyCode::Char(ch)), &cfg);
        }

        let names: Vec<&str> = chat.slash_matches().iter().map(|cmd| cmd.name).collect();
        assert_eq!(names, ["/update"]);
    }

    #[test]
    fn tab_commands_work_while_the_tab_works() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        chat.main_busy = Some("run".into());

        assert_eq!(
            type_line(&mut chat, &cfg, "/new"),
            CommandAction::NewTab(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/new   my task  "),
            CommandAction::NewTab(Some("my task".into()))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/title"),
            CommandAction::Title(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/title   my title "),
            CommandAction::Title(Some("my title".into()))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/close"),
            CommandAction::CloseTab
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/sessions"),
            CommandAction::OpenSessions
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/tab 2"),
            CommandAction::SwitchTab(2)
        );
        assert!(chat.input.is_empty());

        assert_eq!(type_line(&mut chat, &cfg, "/tab 0"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /tab <n>"));
        assert_eq!(type_line(&mut chat, &cfg, "/tab x"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /tab <n>"));
        // A bare `/tab` submits at once and reports the usage line.
        for ch in "/tab".chars() {
            chat.handle_key(key(KeyCode::Char(ch)), &cfg);
        }
        assert_eq!(
            chat.handle_key(key(KeyCode::Enter), &cfg),
            CommandAction::None
        );
        assert!(chat.lines.last().unwrap().contains("usage: /tab <n>"));
        assert!(chat.input.is_empty());

        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        assert_eq!(
            chat.handle_key(ctrl('t'), &cfg),
            CommandAction::NewTab(None)
        );
        assert_eq!(chat.handle_key(ctrl('n'), &cfg), CommandAction::NextTab);
        assert_eq!(chat.handle_key(ctrl('p'), &cfg), CommandAction::PrevTab);

        chat.clear_input();
        chat.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE), &cfg);
        assert_eq!(chat.input, "t");
    }

    #[test]
    fn project_commands_parse_and_work_while_the_tab_works() {
        use crate::chat::project_cmd::{PROJECT_USAGE, ProjectCmd};
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());

        assert_eq!(
            type_line(&mut chat, &cfg, "/project"),
            CommandAction::Project(ProjectCmd::List)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/project add x"),
            CommandAction::Project(ProjectCmd::Add {
                name: "x".into(),
                folder: None,
            })
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/project rename a"),
            CommandAction::None
        );
        assert_eq!(
            chat.lines.last().unwrap(),
            &format!("onerig  {PROJECT_USAGE}")
        );
    }

    #[test]
    fn tab_numbers_start_at_one() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/tab 1"),
            CommandAction::SwitchTab(1)
        );
        assert!(chat.input.is_empty());

        assert_eq!(type_line(&mut chat, &cfg, "/tab 0"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /tab <n>"));
        assert_eq!(type_line(&mut chat, &cfg, "/tab 00"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /tab <n>"));
    }

    #[test]
    fn the_mouse_toggles_with_a_bare_command_and_works_while_the_tab_works() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());

        assert_eq!(
            type_line(&mut chat, &cfg, "/mouse"),
            CommandAction::ToggleMouse
        );

        assert_eq!(type_line(&mut chat, &cfg, "/mouse x"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /mouse"));
    }

    #[test]
    fn the_wheel_scrolls_by_three_within_the_transcript() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..20).map(|i| format!("line {i}")));

        chat.scroll_by(3, true);
        chat.scroll_by(3, true);
        assert_eq!(chat.scroll_from_bottom, 6);

        chat.scroll_by(3, false);
        assert_eq!(chat.scroll_from_bottom, 3);

        // Never less than the line count, so a chat that has not been drawn
        // yet can still be scrolled; a draw raises this to the wrapped rows.
        chat.scroll_by(1000, true);
        assert_eq!(chat.scroll_from_bottom, chat.lines.len());
    }

    #[test]
    fn copy_takes_the_last_lines_the_number_asked_or_all_of_them() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        for i in 0..50 {
            chat.push_system(&format!("line {i}"));
        }

        match chat.copy_line("/copy") {
            CommandAction::Copy { text, lines } => {
                assert_eq!(lines, COPY_DEFAULT_LINES);
                assert_eq!(text.lines().count(), 30);
                assert!(text.contains("line 49"), "the newest line is there");
                assert!(!text.contains("line 19"), "and only the newest thirty");
            }
            other => panic!("{other:?}"),
        }

        match chat.copy_line("/copy 5") {
            CommandAction::Copy { text, lines } => {
                assert_eq!(lines, 5);
                assert_eq!(text.lines().count(), 5);
            }
            other => panic!("{other:?}"),
        }

        match chat.copy_line("/copy all") {
            CommandAction::Copy { lines, .. } => assert_eq!(lines, 50),
            other => panic!("{other:?}"),
        }

        let before = chat.lines.len();
        assert_eq!(chat.copy_line("/copy none"), CommandAction::None);
        assert_eq!(chat.lines.len(), before + 1);
        assert!(chat.lines.last().unwrap().contains("usage: /copy"));

        let mut empty = Chat::new(&cfg);
        assert_eq!(empty.copy_line("/copy"), CommandAction::None);
    }

    #[test]
    fn lanes_lists_every_lane_its_harness_its_model_and_the_chains() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(type_line(&mut chat, &cfg, "/lanes"), CommandAction::None);

        let text = chat.lines.join("\n");
        assert!(text.contains("4 lanes"), "{text}");
        for expected in [
            "plan",
            "claude",
            "opus",
            "deepseek",
            "codex",
            "deepseek-flash",
            "gemini",
            "agy",
            "gemini-4-hydrogen-medium",
        ] {
            assert!(text.contains(expected), "{expected} missing: {text}");
        }
        assert!(text.contains("work: "), "the role chains are there: {text}");
        // Whole lines: the panel's `…` is what this command exists to replace.
        assert!(!text.contains('…'), "{text}");
    }

    #[test]
    fn scroll_takes_the_lines_copy_takes_and_says_what_it_printed() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        for i in 0..40 {
            chat.push_system(&format!("line {i}"));
        }

        match chat.scroll_line("/scroll") {
            CommandAction::Scroll { text, lines } => {
                assert_eq!(lines, COPY_DEFAULT_LINES);
                assert!(text.contains("line 39"));
                assert!(!text.contains("line 9"));
            }
            other => panic!("{other:?}"),
        }
        match chat.scroll_line("/scroll all") {
            CommandAction::Scroll { lines, .. } => assert_eq!(lines, 40),
            other => panic!("{other:?}"),
        }
        assert_eq!(chat.scroll_line("/scroll none"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /scroll"));
    }

    #[test]
    fn rewind_takes_a_task_and_the_two_words_that_perform_it() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/rewind "),
            CommandAction::Rewind {
                task: None,
                confirm: false,
                force: false
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/rewind 2 yes --force"),
            CommandAction::Rewind {
                task: Some(2),
                confirm: true,
                force: true
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/rewind yes 3"),
            CommandAction::Rewind {
                task: Some(3),
                confirm: true,
                force: false
            },
            "the words come in any order"
        );
        assert_eq!(type_line(&mut chat, &cfg, "/rewind x"), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /rewind"));
    }

    #[test]
    fn corrections_takes_a_task_number_or_nothing() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        // The trailing space closes the slash menu, which Enter would
        // otherwise complete instead of running the command.
        assert_eq!(
            type_line(&mut chat, &cfg, "/corrections "),
            CommandAction::Corrections(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/corrections 2"),
            CommandAction::Corrections(Some(2))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/corrections x"),
            CommandAction::None
        );
        assert!(
            chat.lines.last().unwrap().contains("usage: /corrections"),
            "{:?}",
            chat.lines.last()
        );
    }

    #[test]
    fn the_diff_card_scrolls_and_closes_with_esc() {
        use crate::chat::diff_view::{DiffLine, DiffLineKind};
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let lines: Vec<DiffLine> = (0..40)
            .map(|index| DiffLine::new(DiffLineKind::Context, format!(" line {index}")))
            .collect();
        chat.open_diff(DiffView::new(" Diff ", lines));
        assert!(chat.diff.is_some());

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        chat.handle_key(key(KeyCode::PageDown), &cfg);
        assert_eq!(chat.diff.as_ref().unwrap().scroll, 15);
        chat.handle_key(key(KeyCode::Down), &cfg);
        assert_eq!(chat.diff.as_ref().unwrap().scroll, 16);
        chat.handle_key(key(KeyCode::Home), &cfg);
        assert_eq!(chat.diff.as_ref().unwrap().scroll, 0);
        chat.handle_key(key(KeyCode::End), &cfg);
        assert_eq!(chat.diff.as_ref().unwrap().scroll, 39);

        chat.handle_key(key(KeyCode::Esc), &cfg);
        assert!(chat.diff.is_none());
    }

    #[test]
    fn diff_takes_a_task_number_and_export_takes_a_path() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        // The popup completes a bare name first; the space is the second Enter.
        assert_eq!(
            type_line(&mut chat, &cfg, "/diff "),
            CommandAction::Diff(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/diff 2"),
            CommandAction::Diff(Some(2))
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/diff zero"),
            CommandAction::None
        );
        assert!(chat.lines.last().unwrap().contains("usage: /diff"));

        assert_eq!(
            type_line(&mut chat, &cfg, "/export "),
            CommandAction::Export(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/export notes/run.md"),
            CommandAction::Export(Some("notes/run.md".into()))
        );
    }

    #[test]
    fn resume_takes_a_session_id_or_opens_the_picker() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/resume 20261214-031005-ab12"),
            CommandAction::Resume(Some("20261214-031005-ab12".into()))
        );
        // A bare name completes from the popup first, so the space is what a
        // second Enter submits.
        assert_eq!(
            type_line(&mut chat, &cfg, "/resume "),
            CommandAction::Resume(None)
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/sessions"),
            CommandAction::OpenSessions
        );
    }

    #[test]
    fn a_page_moves_a_screen_and_the_home_and_end_keys_jump() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..300).map(|i| format!("line {i}")));
        chat.max_scroll = 280;
        chat.page_rows = 23;

        let press = |chat: &mut Chat, code: KeyCode, modifiers| {
            chat.handle_key(KeyEvent::new(code, modifiers), &cfg);
        };
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;

        press(&mut chat, KeyCode::PageUp, none);
        assert_eq!(chat.scroll_from_bottom, 23, "a page is the body's rows");
        press(&mut chat, KeyCode::PageDown, none);
        assert_eq!(chat.scroll_from_bottom, 0);

        // Ctrl-Home and Ctrl-End jump; plain Home and End stay with the input.
        press(&mut chat, KeyCode::Home, ctrl);
        assert_eq!(chat.scroll_from_bottom, 280, "the first row");
        press(&mut chat, KeyCode::End, ctrl);
        assert_eq!(chat.scroll_from_bottom, 0, "the newest line");

        chat.input = "abc".into();
        chat.cursor = 3;
        press(&mut chat, KeyCode::Home, none);
        assert_eq!(chat.cursor, 0, "Home still moves the input's cursor");
        press(&mut chat, KeyCode::End, none);
        assert_eq!(chat.cursor, 3);
        assert_eq!(chat.scroll_from_bottom, 0, "and never scrolls the chat");
    }

    #[test]
    fn a_new_line_does_not_pull_a_scrolled_transcript_back_down() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..20).map(|i| format!("line {i}")));
        // As a draw of long, wrapped lines would: the conversation is taller
        // than its line count.
        chat.max_scroll = 90;
        chat.scroll_by(40, true);

        chat.push_lines(["a new line".to_string()]);

        assert_eq!(chat.scroll_from_bottom, 40, "the owner keeps their place");
        // The new line does not cap the scroll either.
        chat.scroll_by(1000, true);
        assert_eq!(chat.scroll_from_bottom, 90);
    }

    #[test]
    fn hidden_characters_are_taken_out_of_a_message_and_the_owner_is_told() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "fix\u{E0041}\u{E0042} it \u{200B}"),
            CommandAction::SendPlanner("fix it".into())
        );
        let told = "onerig  took 3 hidden characters out of your message";
        assert!(chat.lines.last().unwrap().starts_with(told));

        // The history holds what was sent, so a second time says nothing.
        let lines = chat.lines.len();
        assert_eq!(chat.history, ["fix it"]);
        chat.submit_text("fix it", &cfg);
        assert_eq!(chat.lines.len(), lines);

        chat.submit_text("\u{200B}", &cfg);
        assert!(
            chat.lines
                .last()
                .unwrap()
                .contains("took 1 hidden character out")
        );
    }

    #[test]
    fn a_remote_line_leaves_the_owner_input_untouched() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.input = "half typed".into();
        chat.cursor = 4;
        chat.history_pos = Some(0);

        assert_eq!(
            chat.submit_text("hello there", &cfg),
            CommandAction::SendPlanner("hello there".into())
        );

        assert_eq!(chat.input, "half typed");
        assert_eq!(chat.cursor, 4);
        assert_eq!(chat.history_pos, Some(0));
        assert!(
            chat.history.is_empty(),
            "remote lines are not input history"
        );
    }

    #[test]
    fn remote_subcommands_are_parsed_without_touching_the_input() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.input = "/draft".into();

        for (line, action) in [
            ("/remote", RemoteAction::Status),
            ("/remote off", RemoteAction::Off),
            ("/remote pair", RemoteAction::Pair),
            ("/remote pair web", RemoteAction::PairWeb),
            ("/remote unpair", RemoteAction::Unpair),
            ("/remote unpair web", RemoteAction::UnpairWeb),
            ("/remote topics on", RemoteAction::Topics(true)),
            ("/remote topics off", RemoteAction::Topics(false)),
            (
                "/remote web 100.64.0.1:8765  box.ts.net",
                RemoteAction::Web {
                    listen: "100.64.0.1:8765".into(),
                    host_names: vec!["box.ts.net".into()],
                },
            ),
            ("/remote web off", RemoteAction::WebOff),
            (
                "/remote lanes pi w1",
                RemoteAction::Lanes(vec!["pi".into(), "w1".into()]),
            ),
            ("/remote lanes none", RemoteAction::Lanes(Vec::new())),
        ] {
            assert_eq!(chat.submit_text(line, &cfg), CommandAction::Remote(action));
            assert_eq!(chat.input, "/draft");
        }

        assert_eq!(chat.submit_text("/remote nope", &cfg), CommandAction::None);
        assert!(chat.lines.last().unwrap().contains("usage: /remote"));
        assert_eq!(chat.input, "/draft");

        for bad in [
            "/remote topics",
            "/remote topics maybe",
            "/remote web",
            "/remote lanes",
        ] {
            assert_eq!(chat.submit_text(bad, &cfg), CommandAction::None);
            let usage = chat.lines.last().unwrap();
            assert!(
                usage.contains("usage: /remote [off|pair [web]|unpair [web]|topics on|off|web"),
                "{usage}"
            );
            assert_eq!(chat.input, "/draft");
        }

        chat.main_busy = Some("run".into());
        assert_eq!(
            chat.submit_text("/remote off", &cfg),
            CommandAction::Remote(RemoteAction::Off)
        );
        assert_eq!(chat.input, "/draft");
    }

    #[test]
    fn the_slash_popup_lists_the_new_tab_commands() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), &cfg);

        let names: Vec<&str> = chat.slash_matches().iter().map(|cmd| cmd.name).collect();
        assert!(names.contains(&"/new"));
        assert!(names.contains(&"/tab"));
        assert!(names.contains(&"/close"));
        assert!(names.contains(&"/sessions"));
        assert!(names.contains(&"/mouse"));
        assert!(names.contains(&"/remote"));
        assert!(names.contains(&"/raw"));
        assert!(names.contains(&"/memory"));
    }

    #[test]
    fn memory_shows_adds_and_edits_with_a_usage_line() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(type_line(&mut chat, &cfg, "/memory"), CommandAction::Memory);
        assert_eq!(
            type_line(&mut chat, &cfg, "/memory add a note here"),
            CommandAction::MemoryAdd {
                kind: EntryKind::Note,
                text: "a note here".into()
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/memory lesson some text"),
            CommandAction::MemoryAdd {
                kind: EntryKind::Lesson,
                text: "some text".into()
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/memory edit"),
            CommandAction::MemoryEdit
        );
        for bad in [
            "/memory add",
            "/memory add   ",
            "/memory lesson",
            "/memory lesson   ",
            "/memory nope",
        ] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
            assert!(
                chat.lines.last().unwrap().contains("usage: /memory"),
                "{bad}"
            );
        }
    }

    #[test]
    fn raw_takes_an_optional_lane_and_refuses_two_words() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/raw"),
            CommandAction::Raw {
                lane: None,
                copass: false
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/raw deepseek"),
            CommandAction::Raw {
                lane: Some("deepseek".into()),
                copass: false
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/raw two words"),
            CommandAction::None
        );
        assert!(chat.lines.last().unwrap().contains("usage: /raw"));
    }

    #[test]
    fn raw_copass_takes_a_lane_before_or_after_the_flag() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        assert_eq!(
            type_line(&mut chat, &cfg, "/raw --copass"),
            CommandAction::Raw {
                lane: None,
                copass: true
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/raw --copass deepseek"),
            CommandAction::Raw {
                lane: Some("deepseek".into()),
                copass: true
            }
        );
        assert_eq!(
            type_line(&mut chat, &cfg, "/raw deepseek --copass"),
            CommandAction::Raw {
                lane: Some("deepseek".into()),
                copass: true
            }
        );
        for bad in [
            "/raw --copass --copass",
            "/raw --copass a b",
            "/raw --other",
        ] {
            assert_eq!(
                type_line(&mut chat, &cfg, bad),
                CommandAction::None,
                "{bad}"
            );
        }
        assert!(chat.lines.last().unwrap().contains("usage: /raw"));
    }

    /// Types `text` as plain keys and leaves the caret at `cursor`.
    fn with_input(chat: &mut Chat, cfg: &Config, text: &str) {
        for ch in text.chars() {
            chat.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), cfg);
        }
    }

    fn press(chat: &mut Chat, cfg: &Config, code: KeyCode, mods: KeyModifiers) {
        chat.handle_key(KeyEvent::new(code, mods), cfg);
    }

    #[test]
    fn ctrl_alt_and_cmd_left_right_jump_word_by_word() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "add two words");

        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(chat.cursor, 8, "Ctrl+Left jumps over the last word");
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::ALT);
        assert_eq!(chat.cursor, 4, "Alt+Left (Option on macOS) too");
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::SUPER);
        assert_eq!(chat.cursor, 0, "Cmd+Left jumps to the start");

        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(chat.cursor, 3, "Alt+Right lands after the word");
        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(chat.cursor, 7);
        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::SUPER);
        assert_eq!(chat.cursor, 13);
    }

    #[test]
    fn mac_option_b_f_d_and_escaped_arrows_jump_words_and_delete_them() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "one two three");

        // iTerm2's natural editing and readline send Esc b / Esc f.
        press(&mut chat, &cfg, KeyCode::Char('b'), KeyModifiers::ALT);
        assert_eq!(chat.cursor, 8, "Alt+B jumps a word left");
        assert_eq!(chat.input, "one two three", "and types no letter");
        press(&mut chat, &cfg, KeyCode::Char('f'), KeyModifiers::ALT);
        assert_eq!(chat.cursor, 13, "Alt+F jumps a word right");

        // Terminal.app's Option as Esc+ sends Esc Esc [ D, which arrives
        // as Alt+`[` and then the arrow's letters.
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('D'), KeyModifiers::NONE);
        assert_eq!(chat.cursor, 8, "the escaped arrow jumps a word left");
        assert_eq!(chat.input, "one two three", "and types nothing");
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('C'), KeyModifiers::NONE);
        assert_eq!(chat.cursor, 13, "and the right one a word right");

        // Escaped A/B jump to line start/end, unknown letter is ignored, and a non-char clears meta_escape.
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('A'), KeyModifiers::NONE);
        assert_eq!(chat.cursor, 0);
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('B'), KeyModifiers::NONE);
        assert_eq!(chat.cursor, 13);
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('X'), KeyModifiers::NONE);
        assert_eq!(chat.cursor, 13);
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(chat.cursor, 13);
        assert_eq!(chat.input, "one two three");
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(chat.cursor, 12);
        press(&mut chat, &cfg, KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(chat.input, "one two thre");
        press(&mut chat, &cfg, KeyCode::Char('e'), KeyModifiers::NONE);

        // A CSI arrow with parameters arrives letter by letter too.
        press(&mut chat, &cfg, KeyCode::Char('['), KeyModifiers::ALT);
        for ch in ['1', ';', '3', 'D'] {
            press(&mut chat, &cfg, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(chat.cursor, 8);
        assert_eq!(chat.input, "one two three");

        // Option+Delete reaches the same word delete in every dialect.
        press(&mut chat, &cfg, KeyCode::Char('d'), KeyModifiers::ALT);
        assert_eq!(chat.input, "one two ", "Alt+D deletes the word after");
        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(chat.input, "one ", "Alt+Backspace deletes the word before");
        press(&mut chat, &cfg, KeyCode::Char('\u{7f}'), KeyModifiers::ALT);
        assert_eq!(chat.input, "", "a raw DEL with Option too");
    }

    #[test]
    fn ctrl_home_end_and_a_e_move_the_line_and_an_unbound_ctrl_letter_is_swallowed() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "hello world");

        press(&mut chat, &cfg, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(chat.cursor, 0, "Ctrl+A is the line start");
        press(&mut chat, &cfg, KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert_eq!(chat.cursor, 11, "Ctrl+E is the line end");
        press(&mut chat, &cfg, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert_eq!(chat.input, "hello world", "Ctrl+B types no letter");
        press(&mut chat, &cfg, KeyCode::Char('q'), KeyModifiers::CONTROL);
        assert_eq!(chat.input, "hello world");
        press(&mut chat, &cfg, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(chat.cursor, 0);
        press(&mut chat, &cfg, KeyCode::End, KeyModifiers::NONE);
        assert_eq!(chat.cursor, 11);
    }

    #[test]
    fn ctrl_backspace_and_ctrl_w_delete_the_word_before_the_caret() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "one two three");

        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(chat.input, "one two ");
        assert_eq!(chat.cursor, 8);
        press(&mut chat, &cfg, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(chat.input, "one ");
        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(chat.input, "");
    }

    #[test]
    fn ctrl_u_clears_to_the_start_of_the_line_not_the_whole_input() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "first line");
        press(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::SHIFT);
        with_input(&mut chat, &cfg, "second line");

        press(&mut chat, &cfg, KeyCode::Char('u'), KeyModifiers::CONTROL);

        assert_eq!(chat.input, "first line\n");
        assert_eq!(chat.cursor, 11);
    }

    #[test]
    fn shift_left_and_right_select_and_typing_replaces_the_selection() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "hello world");

        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::SHIFT);
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::SHIFT);
        press(&mut chat, &cfg, KeyCode::Left, KeyModifiers::SHIFT);
        assert_eq!(chat.selection(), Some((8, 11)), "Shift+Left selects `rld`");

        // Shift+Right shrinks the selection back to nothing and drops it.
        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::SHIFT);
        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::SHIFT);
        press(&mut chat, &cfg, KeyCode::Right, KeyModifiers::SHIFT);
        assert_eq!(chat.selection(), None);

        press(
            &mut chat,
            &cfg,
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert_eq!(
            chat.selection(),
            Some((6, 11)),
            "Ctrl+Shift+Left takes the word"
        );

        with_input(&mut chat, &cfg, "there");
        assert_eq!(chat.input, "hello there");
        assert_eq!(chat.cursor, 11);
        assert_eq!(chat.selection(), None);
    }

    #[test]
    fn backspace_and_delete_remove_a_selection_and_ctrl_home_end_select_to_the_edges() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "abc def");

        press(&mut chat, &cfg, KeyCode::Home, KeyModifiers::SHIFT);
        assert_eq!(chat.selection(), Some((0, 7)));
        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(chat.input, "");
        assert_eq!(chat.cursor, 0);

        with_input(&mut chat, &cfg, "abc def");
        press(&mut chat, &cfg, KeyCode::Home, KeyModifiers::NONE);
        press(&mut chat, &cfg, KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(chat.input, " def");
    }

    #[test]
    fn an_alt_character_is_typed_as_itself() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);

        press(&mut chat, &cfg, KeyCode::Char('é'), KeyModifiers::ALT);
        press(&mut chat, &cfg, KeyCode::Char('a'), KeyModifiers::NONE);

        assert_eq!(chat.input, "éa");
    }

    fn asking(chat: &mut Chat) {
        chat.open_question("which one?".into(), vec!["dev".into(), "prod".into()]);
    }

    #[test]
    fn the_question_chooser_moves_with_the_arrows_and_enter_answers_the_highlighted_choice() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        asking(&mut chat);
        assert!(chat.question_modal_open());

        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(chat.question_selected, 1);
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(chat.question_selected, 2, "the typing row is last");
        press(&mut chat, &cfg, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(chat.question_selected, 1);

        let action = press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(action, CommandAction::AnswerQuestion("prod".into()));
        assert!(
            chat.pending_question.is_none(),
            "answering closes the chooser"
        );
        assert!(!chat.question_typing);
    }

    #[test]
    fn a_digit_answers_that_choice_at_once_and_a_letter_starts_typing_it() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        asking(&mut chat);

        press(&mut chat, &cfg, KeyCode::Char('1'), KeyModifiers::NONE);

        assert!(chat.pending_question.is_none());

        asking(&mut chat);
        press(&mut chat, &cfg, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(chat.input, "y");
        assert!(!chat.question_modal_open(), "typing hides the chooser");
        assert!(chat.question_typing);
        chat.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE), &cfg);
        chat.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE), &cfg);

        assert_eq!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &cfg),
            CommandAction::AnswerQuestion("yes".into())
        );
    }

    #[test]
    fn enter_on_the_typing_row_hands_the_input_back_and_esc_walks_back_to_the_chooser() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        asking(&mut chat);
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);

        press(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE);
        assert!(chat.question_typing);
        assert!(!chat.question_modal_open());

        press(&mut chat, &cfg, KeyCode::Esc, KeyModifiers::NONE);
        assert!(
            chat.question_modal_open(),
            "Esc from typing returns to the chooser"
        );
        assert!(chat.pending_question.is_some());

        let action = press_action(&mut chat, &cfg, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(action, CommandAction::DeclineQuestion);
    }

    #[test]
    fn a_question_without_choices_opens_on_the_typing_row() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.open_question("what now?".into(), vec![]);
        press(&mut chat, &cfg, KeyCode::Char('d'), KeyModifiers::NONE);
        press(&mut chat, &cfg, KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(chat.input, "do");
        assert_eq!(
            press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::AnswerQuestion("do".into())
        );
    }

    /// The action `handle_key` returns, since `press` drops it.
    fn press_action(
        chat: &mut Chat,
        cfg: &Config,
        code: KeyCode,
        mods: KeyModifiers,
    ) -> CommandAction {
        chat.handle_key(KeyEvent::new(code, mods), cfg)
    }

    #[test]
    fn an_attached_image_shows_a_token_and_the_sent_message_names_its_file() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let image = std::path::PathBuf::from(r"C:\tmp\shot.png");

        let label = chat.attach_image(image.clone());

        assert_eq!(label, "[image 1]");
        assert_eq!(chat.input, "[image 1] ");
        with_input(&mut chat, &cfg, "what is this?");
        let action = press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE);
        let CommandAction::SendPlanner(text) = action else {
            panic!("{action:?}");
        };
        assert!(text.starts_with("what is this?"), "{text}");
        assert!(
            text.contains("- [image 1]: C:\\tmp\\shot.png"),
            "the file is named after the message: {text}"
        );
        assert!(
            !text.contains("[image 1] "),
            "the token itself is gone: {text}"
        );
        assert!(
            chat.attachments.is_empty(),
            "sending clears the attachments"
        );
        assert!(chat.input.is_empty());
        assert_eq!(chat.cursor, 0);
    }

    #[test]
    fn an_image_only_message_still_sends_the_file_and_clearing_the_input_drops_it() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.attach_image(std::path::PathBuf::from("/tmp/one.png"));
        // The owner deleted the token by hand: the attachment stays.
        chat.input.clear();
        chat.cursor = 0;

        let action = press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE);

        let CommandAction::SendPlanner(text) = action else {
            panic!("{action:?}");
        };
        assert!(
            text.starts_with("See the attached image(s) for reference."),
            "{text}"
        );
        assert!(text.contains("- [image 1]: /tmp/one.png"), "{text}");

        let mut other = Chat::new(&cfg);
        other.attach_image(std::path::PathBuf::from("/tmp/two.png"));
        other.clear_input();
        assert!(
            other.attachments.is_empty(),
            "a cleared input drops its images"
        );
        assert_eq!(
            press_action(&mut other, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::None
        );
    }

    #[test]
    fn the_context_chip_names_the_mode_and_the_lane_that_takes_the_message() {
        let cfg = cfg();
        let chat = Chat::new(&cfg);
        assert_eq!(chat.context_chip, " lead · claude · opus · medium ");

        let mut pipeline = cfg.clone();
        pipeline.run.mode = WorkMode::Pipeline;
        let chat = Chat::new(&pipeline);
        assert_eq!(chat.context_chip, " pipeline · claude · opus · medium ");

        let mut opencode = cfg.clone();
        opencode.lanes.get_mut("plan").unwrap().model =
            Some("opencode-go/deepseek-v4.1-flash".into());
        opencode.lanes.get_mut("plan").unwrap().effort = None;
        let chat = Chat::new(&opencode);
        assert_eq!(chat.context_chip, " lead · claude · deepseek-v4.1-flash ");
    }

    #[test]
    fn paste_inserts_multi_line_text_whole_and_replaces_a_selection() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        with_input(&mut chat, &cfg, "hello world");
        press(
            &mut chat,
            &cfg,
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );

        chat.insert_paste("line one\r\nline two");

        assert_eq!(chat.input, "hello line one\nline two");
        assert_eq!(chat.cursor, "hello line one\nline two".chars().count());
        assert_eq!(chat.selection(), None);
        assert_eq!(
            press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::SendPlanner("hello line one\nline two".to_string())
        );
    }

    #[test]
    fn long_multi_line_and_single_line_pastes_collapse_and_expand_on_enter() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let six_lines = "l1\nl2\nl3\nl4\nl5\nl6";
        chat.insert_paste(six_lines);
        assert_eq!(chat.input, "[Pasted text #1 +5 lines] ");
        assert_eq!(chat.pastes.len(), 1);
        assert_eq!(
            press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::SendPlanner(six_lines.to_string())
        );
        assert!(chat.pastes.is_empty());
        assert!(chat.input.is_empty());

        let long_one_line = "a".repeat(401);
        chat.insert_paste(&long_one_line);
        assert_eq!(chat.input, "[Pasted text #1 401 chars] ");
        assert_eq!(
            press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::SendPlanner(long_one_line)
        );

        let two_long_lines = format!("{}\n{}", "a".repeat(201), "b".repeat(200));
        chat.insert_paste(&two_long_lines);
        assert_eq!(chat.input, "[Pasted text #1 +1 lines] ");
        assert_eq!(
            press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE),
            CommandAction::SendPlanner(two_long_lines)
        );
    }

    #[test]
    fn pastes_at_or_below_thresholds_stay_inline() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let five_lines = "l1\nl2\nl3\nl4\nl5";
        chat.insert_paste(five_lines);
        assert_eq!(chat.input, five_lines);
        assert!(chat.pastes.is_empty());

        chat.clear_input();
        let exact_400 = "b".repeat(400);
        chat.insert_paste(&exact_400);
        assert_eq!(chat.input, exact_400);
        assert!(chat.pastes.is_empty());
    }

    #[test]
    fn plain_backspace_removes_collapsed_paste_token_and_keeps_monotonic_ids() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let six = "1\n2\n3\n4\n5\n6";
        chat.insert_paste(six);
        assert_eq!(chat.input, "[Pasted text #1 +5 lines] ");
        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::NONE);
        assert!(chat.input.is_empty());
        assert!(chat.pastes.is_empty());

        // Next paste after deleting #1 gets #2 (not reset until clear_input).
        chat.insert_paste(six);
        assert_eq!(chat.input, "[Pasted text #2 +5 lines] ");
        // Delete only the trailing space via replace_range, then Backspace removes bare token.
        let len = chat.input.chars().count();
        chat.replace_range(len - 1, len, "");
        assert_eq!(chat.input, "[Pasted text #2 +5 lines]");
        assert_eq!(chat.pastes.len(), 1);
        press(&mut chat, &cfg, KeyCode::Backspace, KeyModifiers::NONE);
        assert!(chat.input.is_empty());
        assert!(chat.pastes.is_empty());
    }

    #[test]
    fn collapsed_paste_strips_hidden_chars_combines_with_images_and_isolates_submit_text() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        let hidden = "l1\u{200B}\nl2\nl3\nl4\nl5\nl6";
        chat.insert_paste(hidden);
        chat.insert_paste(&"x".repeat(401));
        chat.insert_str("look ");
        chat.attach_image(std::path::PathBuf::from("/tmp/shot.png"));

        // submit_text must not expand or clear the TUI paste buffer.
        let _ = chat.submit_text("hello", &cfg);
        assert_eq!(chat.pastes.len(), 2);
        assert!(chat.input.contains("[Pasted text #1 +5 lines]"));

        let action = press_action(&mut chat, &cfg, KeyCode::Enter, KeyModifiers::NONE);
        let CommandAction::SendPlanner(sent) = action else {
            panic!("{action:?}");
        };
        assert!(sent.contains("l1\nl2\nl3\nl4\nl5\nl6"), "{sent}");
        assert!(sent.contains(&"x".repeat(401)), "{sent}");
        assert!(sent.contains("look"), "{sent}");
        assert!(sent.contains("- [image 1]: /tmp/shot.png"), "{sent}");
        assert!(!sent.contains('\u{200B}'), "{sent}");
        assert!(
            chat.lines.iter().any(|line| line.contains("hidden")),
            "{:?}",
            chat.lines
        );
    }

    #[test]
    fn clear_input_and_history_navigation_drop_collapsed_pastes() {
        let cfg = cfg();
        let mut chat = Chat::new(&cfg);
        chat.history.push("first".to_string());
        chat.history.push("second".to_string());

        chat.insert_paste("1\n2\n3\n4\n5\n6");
        assert_eq!(chat.pastes.len(), 1);
        chat.clear_input();
        assert!(chat.pastes.is_empty());
        chat.insert_paste("1\n2\n3\n4\n5\n6");
        assert_eq!(chat.input, "[Pasted text #1 +5 lines] ");

        press(&mut chat, &cfg, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(chat.input, "second");
        assert!(chat.pastes.is_empty());

        chat.insert_paste("1\n2\n3\n4\n5\n6");
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        assert!(chat.input.is_empty());
        assert!(chat.pastes.is_empty());

        chat.history_pos = Some(0);
        chat.insert_paste("1\n2\n3\n4\n5\n6");
        press(&mut chat, &cfg, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(chat.input, "second");
        assert!(chat.pastes.is_empty());
    }
}
