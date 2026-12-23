//! What the window shows, and what its keys and buttons ask of onerig. No
//! drawing and no network: an [`Ask`] goes out through a channel, and the
//! answers come back as method calls.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;

use rune::{Key, KeyEvent, TextEdit, Tx};
use serde::Deserialize;

/// The most feed lines kept, the same number the server keeps.
const FEED_LINES: usize = 200;
/// The key of the message field, for the focus.
pub const PROMPT: &str = "prompt";

/// One open session, as `/events` sends it. A missing field takes its default,
/// so an onerig a little older or newer still shows.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub project: String,
    pub target: bool,
    pub mode: String,
    pub busy: Option<String>,
    pub busy_secs: Option<u64>,
    pub side: bool,
    pub question: Option<String>,
    pub plan: Option<String>,
    pub proposal: Option<String>,
    pub phase: Option<String>,
    pub lane: Option<String>,
    pub task: Option<String>,
    pub done: usize,
    pub total: usize,
    pub run_usage: Option<String>,
    pub session_usage: Option<String>,
    pub agents: Vec<Agent>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Agent {
    pub role: String,
    pub lane: String,
    pub harness: String,
    pub state: String,
    pub task: Option<String>,
    pub quota: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Message {
    pub n: u64,
    pub text: String,
}

/// One answer of `/events`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Events {
    pub boot: String,
    pub view: String,
    pub messages: Vec<Message>,
    pub village: Vec<Tab>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DiffLine {
    pub kind: String,
    pub text: String,
    pub number: Option<u32>,
}

/// The diff pane: whose changes, and the answer once it is there.
#[derive(Debug, Clone, Default)]
pub struct Diff {
    pub tab: String,
    /// A committed task, or the one in progress.
    pub task: Option<usize>,
    pub title: String,
    pub lines: Vec<DiffLine>,
}

/// What the lamp beside a session or an agent says; the word is always shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lamp {
    Working,
    Waiting,
    Failed,
    Sleeping,
    Idle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Connecting,
    Pairing,
    Live,
}

/// What the window wants from onerig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Pair(String),
    /// A line for the session `expected`; onerig drops it if another session
    /// is the target by then.
    Send {
        text: String,
        expected: String,
    },
    Diff {
        tab: String,
        task: Option<usize>,
    },
}

#[derive(Default)]
pub struct State {
    pub address: String,
    pub stage: Stage,
    /// The last thing that went wrong, until something goes right.
    pub note: String,
    pub tabs: Vec<Tab>,
    pub selected: String,
    pub feed: VecDeque<String>,
    pub prompt: TextEdit,
    pub drafts: HashMap<String, TextEdit>,
    pub code: TextEdit,
    pub diff: Option<Diff>,
    /// Stop was pressed once; the second press stops.
    pub stopping: bool,
    pub asks: Option<Sender<Ask>>,
}

impl Tab {
    pub fn name(&self) -> String {
        if self.project.is_empty() {
            return self.title.clone();
        }
        format!("{} · {}", self.project, self.title)
    }

    /// The session's lamp and its word, by the same rules as the web page.
    pub fn activity(&self) -> (Lamp, String) {
        let phase = self.phase.as_deref();
        if self.question.is_some() {
            return (Lamp::Waiting, "question".into());
        }
        if self.plan.is_some() {
            return (Lamp::Waiting, "plan ready".into());
        }
        if self.busy.is_some() || self.side {
            let word = phase
                .filter(|phase| ["planning", "reviewing", "executing"].contains(phase))
                .or(self.busy.as_deref())
                .unwrap_or("side chat");
            return (Lamp::Working, busy_word(word, self.busy_secs));
        }
        match phase {
            Some(phase @ ("failed" | "paused")) => (Lamp::Failed, phase.into()),
            Some("done") => (Lamp::Idle, "done".into()),
            _ => (Lamp::Idle, "idle".into()),
        }
    }

    /// Waiting for the owner, or stopped until they act.
    pub fn needs_owner(&self) -> bool {
        matches!(self.activity().0, Lamp::Waiting | Lamp::Failed)
    }
}

/// `⠋ executing 41s`: what the terminal's status chip says.
fn busy_word(word: &str, secs: Option<u64>) -> String {
    const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let secs = secs.unwrap_or(0);
    let frame = SPINNER[secs as usize % SPINNER.len()];
    if secs == 0 {
        return format!("{frame} {word}");
    }
    format!("{frame} {word} {secs}s")
}

impl Agent {
    pub fn name(&self) -> String {
        if self.lane == self.harness {
            return format!("{} · {}", self.role, self.harness);
        }
        format!("{} · {} ({})", self.role, self.harness, self.lane)
    }

    pub fn activity(&self) -> (Lamp, &'static str) {
        match self.state.as_str() {
            "working" => (Lamp::Working, "working"),
            "waiting_for_owner" => (Lamp::Waiting, "needs you"),
            "out_of_quota" => (Lamp::Sleeping, "out of quota"),
            "failed" => (Lamp::Failed, "failed"),
            _ => (Lamp::Idle, "idle"),
        }
    }
}

/// The tab a feed line names: `tab 3: …` belongs to the third.
pub fn line_tab(line: &str) -> Option<usize> {
    line.strip_prefix("tab ")?.split_once(':')?.0.parse().ok()
}

impl State {
    pub fn current(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == self.selected)
    }

    /// The selected session's number, as the feed and `/tab` count.
    pub fn current_number(&self) -> usize {
        let at = self.tabs.iter().position(|tab| tab.id == self.selected);
        at.map_or(0, |at| at + 1)
    }

    /// Takes one answer of `/events`. True when a session began to need the
    /// owner, so the caller can call them to the window.
    pub fn take(&mut self, events: Events) -> bool {
        self.stage = Stage::Live;
        for message in events.messages {
            self.feed.push_back(message.text);
        }
        while self.feed.len() > FEED_LINES {
            self.feed.pop_front();
        }
        let target = |tabs: &[Tab]| tabs.iter().find(|tab| tab.target).map(|tab| tab.id.clone());
        let old_target = target(&self.tabs);
        let waited: Vec<String> = self
            .tabs
            .iter()
            .filter(|tab| tab.needs_owner())
            .map(|tab| tab.id.clone())
            .collect();
        self.tabs = events.village;
        self.drafts
            .retain(|id, _| self.tabs.iter().any(|tab| tab.id == *id));
        let new_target = target(&self.tabs);
        if self.current().is_none() || new_target != old_target {
            let id = new_target.or_else(|| self.tabs.first().map(|tab| tab.id.clone()));
            self.select(id.unwrap_or_default());
        }
        self.tabs
            .iter()
            .any(|tab| tab.needs_owner() && !waited.contains(&tab.id))
    }

    /// onerig restarted: its feed begins again.
    pub fn restarted(&mut self) {
        self.feed.clear();
    }

    /// The pairing is gone, and with it everything it showed.
    pub fn unpaired(&mut self) {
        let (asks, address) = (self.asks.take(), std::mem::take(&mut self.address));
        *self = State {
            asks,
            address,
            stage: Stage::Pairing,
            ..State::default()
        };
        // The one thing to do now is to type the code.
        self.code.focused = true;
    }

    pub fn select(&mut self, id: String) {
        if id == self.selected {
            return;
        }
        let next = self.drafts.remove(&id).unwrap_or_default();
        let draft = std::mem::replace(&mut self.prompt, next);
        if self.current().is_some() && !draft.text.is_empty() {
            self.drafts.insert(self.selected.clone(), draft);
        }
        self.selected = id;
        self.stopping = false;
        self.diff = None;
    }

    fn select_at(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get(index) {
            self.select(tab.id.clone());
        }
    }

    fn ask(&self, ask: Ask) {
        if let Some(asks) = &self.asks {
            let _ = asks.send(ask);
        }
    }

    /// Sends a line to the target session, or `/tab N` to the one it names.
    pub fn send(&mut self, text: &str) {
        self.stopping = false;
        let named = text
            .trim()
            .strip_prefix("/tab ")
            .and_then(|n| n.trim().parse::<usize>().ok());
        let expected = match named {
            Some(n) => n.checked_sub(1).and_then(|at| self.tabs.get(at)),
            None => self.tabs.iter().find(|tab| tab.target),
        };
        let Some(expected) = expected.map(|tab| tab.id.clone()) else {
            self.note = "no such session".into();
            return;
        };
        self.ask(Ask::Send {
            text: text.to_string(),
            expected,
        });
    }

    /// Enter in the message field. The text stays until onerig took it.
    pub fn submit(&mut self) {
        let text = self.prompt.text.clone();
        if !text.trim().is_empty() && self.can_write() {
            self.send(&text);
        }
    }

    /// Only the target session takes messages.
    pub fn can_write(&self) -> bool {
        self.stage == Stage::Live && self.current().is_some_and(|tab| tab.target)
    }

    pub fn sent(&mut self, text: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.note.clear();
                if self.prompt.text == text {
                    self.prompt = TextEdit::default();
                }
            }
            Err(error) => self.note = error,
        }
    }

    pub fn submit_code(&mut self) {
        let code = self.code.text.trim().to_string();
        if !code.is_empty() {
            self.ask(Ask::Pair(code));
        }
    }

    pub fn make_target(&mut self) {
        let target = self.current().is_none_or(|tab| tab.target);
        if !target {
            self.send(&format!("/tab {}", self.current_number()));
        }
    }

    /// The plan the owner can approve now.
    pub fn approvable(&self) -> Option<&str> {
        let tab = self.current().filter(|tab| tab.target)?;
        tab.proposal.as_ref()?;
        tab.plan.as_deref().filter(|_| tab.question.is_none())
    }

    pub fn approve(&mut self) {
        if let Some(plan) = self.approvable().map(str::to_string) {
            self.send(&format!("/go {plan}"));
        }
    }

    pub fn can_stop(&self) -> bool {
        self.current()
            .is_some_and(|tab| tab.target && tab.busy.is_some())
    }

    /// The first press asks, the second stops.
    pub fn stop(&mut self) {
        if !self.can_stop() {
            return;
        }
        if self.stopping {
            self.send("/stop");
        } else {
            self.stopping = true;
        }
    }

    pub fn toggle_diff(&mut self) {
        if self.diff.take().is_none() {
            self.show_diff(None);
        }
    }

    pub fn show_diff(&mut self, task: Option<usize>) {
        let Some(tab) = self.current().map(|tab| tab.id.clone()) else {
            return;
        };
        self.ask(Ask::Diff {
            tab: tab.clone(),
            task,
        });
        self.diff = Some(Diff {
            tab,
            task,
            title: "loading…".into(),
            lines: Vec::new(),
        });
    }

    /// The next or the previous task's diff; the task in progress comes last.
    fn step_diff(&mut self, forward: bool) {
        let (Some(diff), Some(tab)) = (&self.diff, self.current()) else {
            return;
        };
        let last = tab.done + 1;
        let at = diff.task.unwrap_or(last);
        let next = if forward {
            (at + 1).min(last)
        } else {
            at.saturating_sub(1).max(1)
        };
        if next != at {
            self.show_diff((next != last).then_some(next));
        }
    }

    /// An answer for a diff that is no longer asked for is dropped.
    pub fn take_diff(&mut self, answer: Diff) {
        if let Some(diff) = &mut self.diff
            && diff.tab == answer.tab
            && diff.task == answer.task
        {
            *diff = answer;
        }
    }

    /// Puts `start` in an empty message field and moves there.
    pub fn write(&mut self, start: &str, tx: &mut Tx) {
        if !self.can_write() {
            self.note = "t makes this session the target".into();
            return;
        }
        if self.prompt.text.is_empty() {
            self.prompt = TextEdit::new(start);
        }
        tx.focus(PROMPT, false);
    }

    fn escape(&mut self, tx: &mut Tx) {
        if tx.text_focused() {
            tx.blur();
        } else if self.stopping {
            self.stopping = false;
        } else {
            self.diff = None;
        }
    }

    /// One letter, one action. Approve and Stop have no key: a stray one must
    /// not do either.
    pub fn letter(&mut self, letter: &str, tx: &mut Tx) -> bool {
        if let Some(start) = message_start(letter) {
            self.write(start, tx);
            return true;
        }
        if let Some(index) = self.session_at(letter) {
            self.select_at(index);
            return true;
        }
        match letter {
            "t" => self.make_target(),
            "d" => self.toggle_diff(),
            "[" => self.step_diff(false),
            "]" => self.step_diff(true),
            _ => return false,
        }
        true
    }

    /// The place in the list, from zero, that a selecting key means.
    fn session_at(&self, letter: &str) -> Option<usize> {
        match letter {
            "j" => Some(self.current_number()),
            "k" => Some(self.current_number().saturating_sub(2)),
            digit => digit.parse::<usize>().ok()?.checked_sub(1),
        }
    }
}

/// What a key puts in the message field as it goes there.
fn message_start(letter: &str) -> Option<&'static str> {
    match letter {
        "m" => Some(""),
        "/" => Some("/"),
        "n" => Some("/new "),
        "s" => Some("/settings "),
        _ => None,
    }
}

/// The window's keys, when no field took them.
pub fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.key == Key::Escape {
        state.escape(tx);
        return true;
    }
    // Not `mods.ctrl || mods.alt`: `[` typed with AltGr has both.
    let held = event.is_command_chord() || event.mods.logo;
    if held || tx.text_focused() || state.stage != Stage::Live {
        return false;
    }
    match &event.key {
        Key::Text(letter) => state.letter(letter, tx),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;

    fn tab(id: &str) -> Tab {
        Tab {
            id: id.into(),
            title: id.into(),
            ..Tab::default()
        }
    }

    /// Two sessions, the first the target, and what the window asks for.
    fn live() -> (State, Receiver<Ask>) {
        let (asks, asked) = channel();
        let mut state = State {
            asks: Some(asks),
            ..State::default()
        };
        let mut first = tab("a");
        first.target = true;
        state.take(events(vec![first, tab("b")]));
        (state, asked)
    }

    fn events(village: Vec<Tab>) -> Events {
        Events {
            village,
            ..Events::default()
        }
    }

    fn sent(text: &str, expected: &str) -> Ask {
        Ask::Send {
            text: text.into(),
            expected: expected.into(),
        }
    }

    #[test]
    fn an_answer_with_unknown_and_missing_fields_is_read() {
        let events: Events = serde_json::from_str(
            r#"{"boot":"b","status":"","view":"4","messages":[{"n":1,"text":"hi"}],
                "village":[{"id":"a","title":"t","new_field":3,"busy":null,
                "agents":[{"role":"lead","lane":"opus","harness":"claude","state":"idle"}]}]}"#,
        )
        .unwrap();
        assert_eq!(events.village[0].agents[0].name(), "lead · claude (opus)");
        assert_eq!(events.village[0].activity(), (Lamp::Idle, "idle".into()));
    }

    #[test]
    fn activity_puts_the_owner_first_and_counts_the_seconds() {
        let mut tab = tab("a");
        tab.busy = Some("lead".into());
        tab.busy_secs = Some(11);
        assert_eq!(tab.activity(), (Lamp::Working, "⠙ lead 11s".into()));
        tab.phase = Some("executing".into());
        assert_eq!(tab.activity().1, "⠙ executing 11s");
        tab.plan = Some("p1".into());
        assert_eq!(tab.activity(), (Lamp::Waiting, "plan ready".into()));
        tab.question = Some("which?".into());
        assert_eq!(tab.activity(), (Lamp::Waiting, "question".into()));
        let failed = Tab {
            phase: Some("failed".into()),
            ..Tab::default()
        };
        assert_eq!(failed.activity(), (Lamp::Failed, "failed".into()));
    }

    #[test]
    fn the_owner_is_called_once_when_a_session_begins_to_need_them() {
        let (mut state, _asked) = live();
        let mut village = state.tabs.clone();
        village[1].question = Some("which?".into());
        assert!(state.take(events(village.clone())));
        assert!(!state.take(events(village)));
    }

    #[test]
    fn the_selection_follows_the_target_and_survives_a_closed_session() {
        let (mut state, _asked) = live();
        assert_eq!(state.selected, "a");
        state.select("b".into());
        state.take(events(state.tabs.clone()));
        assert_eq!(state.selected, "b", "the owner's choice stays");
        let mut second = tab("b");
        second.target = true;
        state.take(events(vec![tab("a"), second, tab("c")]));
        state.select("c".into());
        state.take(events(vec![tab("a")]));
        assert_eq!(state.selected, "a");
    }

    #[test]
    fn a_draft_stays_with_its_session() {
        let (mut state, _asked) = live();
        state.prompt = TextEdit::new("half a thought");
        state.select("b".into());
        assert_eq!(state.prompt.text, "");
        state.select("a".into());
        assert_eq!(state.prompt.text, "half a thought");
    }

    #[test]
    fn a_line_names_the_session_it_is_meant_for() {
        let (mut state, asked) = live();
        state.send("hello");
        assert_eq!(asked.try_recv().unwrap(), sent("hello", "a"));
        state.select("b".into());
        state.make_target();
        assert_eq!(asked.try_recv().unwrap(), sent("/tab 2", "b"));
        state.send("/tab 9");
        assert!(asked.try_recv().is_err());
        assert_eq!(state.note, "no such session");
    }

    #[test]
    fn only_the_target_takes_a_message_and_it_stays_until_it_was_taken() {
        let (mut state, asked) = live();
        state.prompt = TextEdit::new("hello");
        state.submit();
        assert_eq!(asked.try_recv().unwrap(), sent("hello", "a"));
        state.sent("hello", Err("onerig did not answer".into()));
        assert_eq!(
            (state.prompt.text.as_str(), state.note.as_str()),
            ("hello", "onerig did not answer")
        );
        state.sent("hello", Ok(()));
        assert_eq!((state.prompt.text.as_str(), state.note.as_str()), ("", ""));
        state.select("b".into());
        state.prompt = TextEdit::new("hello");
        state.submit();
        assert!(asked.try_recv().is_err());
    }

    #[test]
    fn a_plan_is_approved_only_when_nothing_else_is_asked() {
        let (mut state, asked) = live();
        state.approve();
        assert!(asked.try_recv().is_err());
        state.tabs[0].plan = Some("tyio".into());
        state.tabs[0].proposal = Some("One task.".into());
        state.approve();
        assert_eq!(asked.try_recv().unwrap(), sent("/go tyio", "a"));
        state.tabs[0].question = Some("which?".into());
        state.approve();
        assert!(asked.try_recv().is_err());
    }

    #[test]
    fn stopping_takes_two_presses() {
        let (mut state, asked) = live();
        state.stop();
        assert!(!state.stopping, "nothing runs");
        state.tabs[0].busy = Some("lead".into());
        state.stop();
        assert!(asked.try_recv().is_err());
        state.stop();
        assert_eq!(asked.try_recv().unwrap(), sent("/stop", "a"));
        assert!(!state.stopping);
    }

    #[test]
    fn the_diff_walks_the_tasks_and_drops_a_late_answer() {
        let (mut state, asked) = live();
        state.tabs[0].done = 2;
        let diff = |task| Ask::Diff {
            tab: "a".into(),
            task,
        };
        state.toggle_diff();
        assert_eq!(asked.try_recv().unwrap(), diff(None));
        state.step_diff(true);
        assert!(asked.try_recv().is_err(), "nothing after the last");
        state.step_diff(false);
        assert_eq!(asked.try_recv().unwrap(), diff(Some(2)));
        let answer = |task, title: &str| Diff {
            tab: "a".into(),
            task,
            title: title.into(),
            lines: Vec::new(),
        };
        state.take_diff(answer(None, "late"));
        assert_eq!(state.diff.as_ref().unwrap().title, "loading…");
        state.take_diff(answer(Some(2), "task 2"));
        assert_eq!(state.diff.as_ref().unwrap().title, "task 2");
        state.toggle_diff();
        assert!(state.diff.is_none());
    }

    #[test]
    fn the_feed_keeps_its_last_lines_and_knows_whose_they_are() {
        let (mut state, _asked) = live();
        let messages = (1..=250)
            .map(|n| Message {
                n,
                text: format!("line {n}"),
            })
            .collect();
        state.take(Events {
            messages,
            ..events(vec![tab("a")])
        });
        assert_eq!((state.feed.len(), state.feed[0].as_str()), (200, "line 51"));
        assert_eq!(line_tab("tab 12: run r7 started"), Some(12));
        assert_eq!(line_tab("codex is out of quota: wait"), None);
    }

    #[test]
    fn a_lost_pairing_leaves_nothing_behind() {
        let (mut state, _asked) = live();
        state.address = "127.0.0.1:1".into();
        state.feed.push_back("secret".into());
        state.unpaired();
        assert_eq!(state.stage, Stage::Pairing);
        assert!(state.feed.is_empty() && state.tabs.is_empty());
        assert!(state.asks.is_some() && state.address == "127.0.0.1:1");
        assert!(state.code.focused);
    }
}
