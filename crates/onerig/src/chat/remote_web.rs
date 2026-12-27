//! The web channel beside the Telegram one (design sections 3.3 to 3.5):
//! starting the server, draining the page's lines, fanning outbound out to
//! both channels, the `/remote pair web` and `/remote unpair web` commands,
//! the ones that write `remote.toml`, and the channel's place in `/remote`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::remote::web::{self, WebState};
use crate::remote::{self, RemoteCommand, RemoteConfig, WebConfig};

use super::now_ms;
use super::remote::{RemoteControl, RemoteStatus, tab_remote_status};
use super::tabs::Screen;

/// The web server's state as `/remote` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WebStatus {
    Serving(std::net::SocketAddr),
    Failed(String),
    Off,
}

pub(super) struct WebControl {
    pub(super) state: Option<Arc<Mutex<WebState>>>,
    pub(super) status: WebStatus,
    pub(super) stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RemoteControl {
    pub(super) fn web_live(&self) -> bool {
        self.web
            .as_ref()
            .is_some_and(|web| matches!(web.status, WebStatus::Serving(_)))
    }

    pub(super) fn web_state(&self) -> Option<Arc<Mutex<WebState>>> {
        let web = self.web.as_ref()?;
        if !matches!(web.status, WebStatus::Serving(_)) {
            return None;
        }
        web.state.clone()
    }
}

impl Screen {
    /// Starts the web server for a `[web]` table; the bind result is kept for
    /// `/remote`. Never called from `new`, so tests never bind by accident.
    pub(super) fn start_web(&mut self, config: WebConfig) {
        let data_dir = self.base.data_home.join("onerig");
        let control = build_web(&config, &data_dir);
        if let Some(remote) = &mut self.remote {
            remote.web = Some(control);
        }
        self.refresh_remote_taps();
        self.sync_web_status();
    }

    /// Drains `POST /send` lines and handles them exactly like Telegram lines.
    pub(super) fn drain_web(&mut self) -> bool {
        let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state) else {
            return false;
        };
        let lines = match state.lock() {
            Ok(mut state) => state.take_inbound(),
            Err(_) => return false,
        };
        if lines.is_empty() {
            return false;
        }
        for line in lines {
            if let Some(expected) = &line.expected
                && !self.matches_web_target(&line.command, expected)
            {
                if let Ok(mut state) = state.lock() {
                    state.push_outbound(
                        "Not sent: target changed. Check the session and try again.",
                    );
                }
                continue;
            }
            self.handle_remote_command(line.command, &line.raw);
        }
        true
    }

    /// A tab number can be reused while a command is in flight.
    fn matches_web_target(&self, command: &RemoteCommand, expected: &str) -> bool {
        let index = match command {
            RemoteCommand::Tab(Some(n)) => (*n as usize).saturating_sub(1),
            _ => self.remote_target,
        };
        self.tabs
            .get(index)
            .is_some_and(|tab| tab.session_id() == expected)
    }

    /// The page's status line: the target tab and what it is doing.
    pub(super) fn sync_web_status(&self) {
        let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state) else {
            return;
        };
        let text = match self.tabs.get(self.remote_target) {
            Some(tab) => format!("tab {}: {}", self.remote_target + 1, tab_remote_status(tab)),
            None => String::new(),
        };
        let village = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| village_tab(tab, i == self.remote_target))
            .collect();
        if let Ok(mut state) = state.lock() {
            state.set_status(text, village);
            state.set_settings(onerig_core::settings::all(&self.base.config));
        }
    }

    /// The web channel's lines in `/remote`.
    pub(super) fn web_status_lines(&self) -> Vec<String> {
        let Some(web) = self.remote.as_ref().and_then(|remote| remote.web.as_ref()) else {
            return Vec::new();
        };
        match &web.status {
            WebStatus::Serving(addr) => {
                let paired = web
                    .state
                    .as_ref()
                    .and_then(|state| {
                        state
                            .lock()
                            .ok()
                            .map(|mut state| state.has_sessions(now_ms()))
                    })
                    .unwrap_or(false);
                let pairing = if paired { "paired" } else { "not paired" };
                vec![format!("web: serving {addr} ({pairing})")]
            }
            WebStatus::Failed(reason) => vec![format!("web: {reason}")],
            WebStatus::Off => vec!["web: off".to_string()],
        }
    }

    /// `/remote pair web`: a six-digit code in the running server's state.
    pub(super) fn remote_pair_web(&mut self, index: usize) {
        let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state) else {
            let reason = self.web_unavailable_reason();
            self.say_to(index, &format!("web pairing is not available: {reason}"));
            return;
        };
        let code = match state.lock() {
            Ok(mut state) => state.offer_pairing(now_ms()),
            Err(_) => {
                self.say_to(index, "web pairing is not available");
                return;
            }
        };
        self.say_to(
            index,
            &format!("web pairing code: {code} (valid for 5 minutes)"),
        );
    }

    /// `/remote unpair web`: forgets every session on disk and in memory.
    pub(super) fn remote_unpair_web(&mut self, index: usize) {
        let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state) else {
            let reason = self.web_unavailable_reason();
            self.say_to(index, &format!("web is not serving: {reason}"));
            return;
        };
        match state.lock() {
            Ok(mut state) => {
                state.revoke_sessions();
                self.say_to(index, "web sessions removed");
            }
            Err(_) => self.say_to(index, "cannot remove web sessions"),
        }
    }

    /// `/remote web <address> [<host name>…]`: writes the `[web]` table and
    /// serves the page at once. What is not given stays as it was.
    pub(super) fn remote_web_on(&mut self, index: usize, listen: String, names: Vec<String>) {
        let changed = self.change_remote_config(index, |config| {
            let known = config.web.take();
            let lanes = match (&known, &config.telegram) {
                (Some(web), _) => web.lanes.clone(),
                (None, Some(telegram)) => telegram.lanes.clone(),
                (None, None) => Vec::new(),
            };
            let known = known.unwrap_or(WebConfig {
                listen: String::new(),
                host_names: Vec::new(),
                lanes,
                allow_any_address: false,
            });
            web::check_listen(&listen, known.allow_any_address)?;
            config.web = Some(WebConfig {
                listen,
                host_names: if names.is_empty() {
                    known.host_names.clone()
                } else {
                    names
                },
                ..known
            });
            Ok(())
        });
        if changed {
            let mut line = self.web_status_lines().join("\n");
            if line.ends_with("(not paired)") {
                line.push_str("; /remote pair web shows a code");
            }
            self.say_to(index, &line);
        }
    }

    /// `/remote web off`: takes the `[web]` table out and stops the page.
    pub(super) fn remote_web_off(&mut self, index: usize) {
        let changed = self.change_remote_config(index, |config| {
            let web = config.web.take();
            web.map(|_| ()).ok_or("web is not configured".to_string())
        });
        if changed {
            self.say_to(index, "the web page is off, and stays off after a restart");
        }
    }

    /// `/remote lanes <lane>…|none`: the lanes `@<lane>` may start from the
    /// phone. Only the screen says so, or the list would be no limit.
    pub(super) fn remote_lanes(&mut self, index: usize, lanes: Vec<String>) {
        let known = &self.base.config.lanes;
        if let Some(lane) = lanes.iter().find(|lane| !known.contains_key(*lane)) {
            let text = format!("there is no lane named {lane}");
            self.say_to(index, &text);
            return;
        }
        let changed = self.change_remote_config(index, |config| {
            if config.telegram.is_none() && config.web.is_none() {
                return Err("first /remote pair, or /remote web <address>".to_string());
            }
            if let Some(telegram) = &mut config.telegram {
                telegram.lanes = lanes.clone();
            }
            if let Some(web) = &mut config.web {
                web.lanes = lanes.clone();
            }
            Ok(())
        });
        if changed && let Ok(config) = self.read_remote_config() {
            self.say_to(index, &open_lanes_lines(&config).join("\n"));
        }
    }

    /// Writes `remote.toml` with `change` and works by it; false when it was
    /// refused or could not be written, which `index` was told.
    fn change_remote_config(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut RemoteConfig) -> Result<(), String>,
    ) -> bool {
        let written = self
            .read_remote_config()
            .map_err(|error| format!("cannot read remote.toml: {error}"))
            .and_then(|mut config| {
                change(&mut config)?;
                remote::save(&self.base.remote_path, &config)
                    .map_err(|error| format!("cannot write remote.toml: {error}"))?;
                Ok(config)
            });
        match written {
            Ok(config) => self.adopt_remote_config(index, config),
            Err(error) => {
                self.say_to(index, &error);
                false
            }
        }
    }

    /// False when nothing runs by the new configuration before a restart.
    fn adopt_remote_config(&mut self, index: usize, config: RemoteConfig) -> bool {
        let Some(remote) = &mut self.remote else {
            self.start_remote();
            return true;
        };
        let web = config.web.clone();
        remote.config = config;
        if remote.status == RemoteStatus::Off {
            self.say_to(index, "saved; remote control is off until onerig restarts");
            return false;
        }
        let old = remote.web.take();
        match (web, old) {
            (Some(web), Some(old)) if old.serves(&web.listen) => {
                old.set_config(web);
                remote.web = Some(old);
            }
            (web, old) => {
                if let Some(old) = old {
                    old.stop();
                }
                if let Some(web) = web {
                    self.start_web(web);
                }
            }
        }
        self.refresh_remote_taps();
        true
    }

    fn web_unavailable_reason(&self) -> String {
        match self.remote.as_ref().and_then(|remote| remote.web.as_ref()) {
            Some(web) => match &web.status {
                WebStatus::Failed(reason) => reason.clone(),
                WebStatus::Off => "web is off".to_string(),
                WebStatus::Serving(_) => "the web state is unavailable".to_string(),
            },
            None => "web is not configured".to_string(),
        }
    }

    #[cfg(test)]
    pub(super) fn install_test_web(
        &mut self,
        config: WebConfig,
        data_dir: &Path,
    ) -> Arc<Mutex<WebState>> {
        if self.remote.is_none() {
            let _ = self.install_test_remote(
                crate::remote::RemoteConfig::default(),
                self.base.remote_path.clone(),
            );
        }
        let listen = web::check_listen(&config.listen, config.allow_any_address).unwrap();
        let state = Arc::new(Mutex::new(WebState::new(config, data_dir).unwrap()));
        if let Some(remote) = &mut self.remote {
            remote.web = Some(WebControl {
                state: Some(Arc::clone(&state)),
                status: WebStatus::Serving(listen),
                stop: Arc::new(AtomicBool::new(false)),
                thread: None,
            });
        }
        self.refresh_remote_taps();
        self.sync_web_status();
        state
    }

    #[cfg(test)]
    pub(super) fn remote_web_pairing_code(&self) -> Option<String> {
        let state = self.remote.as_ref()?.web_state()?;
        state.lock().ok()?.pairing_code()
    }
}

fn village_tab(tab: &super::Tab, target: bool) -> web::VillageTab {
    use onerig_core::turn::TaskMark;
    let chat = &tab.chat;
    let run = chat.active_run.as_ref();
    let tasks = run.map_or(&[][..], |run| run.tasks.as_slice());
    let current = tasks.iter().find(|(_, mark)| *mark == TaskMark::Current);
    let task = current
        .map(|(title, _)| title)
        .or_else(|| run.map(|run| &run.goal));
    let lead = tab.lead_lanes();
    web::VillageTab {
        id: tab.session_id(),
        title: tab.title().chars().take(80).collect(),
        project: tab.project_label(),
        target,
        mode: tab.config.run.mode.name(),
        workers: tab.config.roles.worker.clone(),
        reviewers: tab.config.roles.reviewer.clone(),
        leads: lead.clone(),
        planners: tab.config.roles.planner.clone(),
        busy: chat.main_busy.clone(),
        busy_secs: chat.busy_for().map(|elapsed| elapsed.as_secs()),
        side: chat.side_busy,
        question: chat.pending_question.as_ref().map(|(question, choices)| {
            std::iter::once(question)
                .chain(choices)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        }),
        plan: chat.waiting_plan_id.clone(),
        proposal: chat
            .waiting_plan
            .as_ref()
            .zip(chat.waiting_plan_id.as_ref())
            .map(|(plan, id)| super::proposal_text("", plan, id, None)),
        phase: run.and_then(|r| r.phase.clone()),
        lane: run.and_then(|r| r.lane.clone()),
        task: task.map(|s| s.chars().take(160).collect()),
        done: tasks
            .iter()
            .filter(|(_, mark)| *mark == TaskMark::Done)
            .count(),
        total: tasks.len(),
        run_usage: run.and_then(|run| usage_text(&run.usage)),
        session_usage: usage_text(&chat.session_usage),
        folder: tab.folder().repo,
        run: tab.run_id(),
        agents: {
            let lead_mode = tab.config.run.mode == onerig_core::config::WorkMode::Lead;
            let roles = &tab.config.roles;
            let chains = super::village::Chains {
                lead: (lead_mode && !lead.is_empty()).then_some(lead.as_slice()),
                planner: &roles.planner,
                worker: &roles.worker,
                reviewer: &roles.reviewer,
            };
            let lanes = &tab.config.lanes;
            super::village::agents(&super::village::Activity::of(chat), &chains, &|name| {
                lanes
                    .get(name)
                    .map_or("unknown", |lane| lane.harness.name())
            })
        },
    }
}

/// The tokens and cost the terminal's panel shows, or nothing before a job.
pub(super) fn usage_text(usage: &onerig_core::store::UsageTotals) -> Option<String> {
    (!usage.is_empty()).then(|| usage.summary())
}

/// One line per configured channel: the lanes its `@<lane>` may start.
pub(super) fn open_lanes_lines(config: &RemoteConfig) -> Vec<String> {
    let telegram = config.telegram.as_ref().map(|table| &table.lanes);
    let web = config.web.as_ref().map(|table| &table.lanes);
    [("telegram", telegram), ("web", web)]
        .into_iter()
        .filter_map(|(channel, lanes)| {
            let lanes = match lanes?.join(", ") {
                none if none.is_empty() => "no lane".to_string(),
                lanes => lanes,
            };
            Some(format!("{channel}: @<lane> starts {lanes}"))
        })
        .collect()
}

fn build_web(config: &WebConfig, data_dir: &Path) -> WebControl {
    let listen = config.listen.clone();
    if listen.is_empty() {
        return WebControl::failed("[web] has no listen".to_string());
    }
    if let Err(error) = web::check_listen(&listen, config.allow_any_address) {
        return WebControl::failed(error);
    }
    let state = match WebState::new(config.clone(), data_dir) {
        Ok(state) => state,
        Err(error) => return WebControl::failed(error),
    };
    let addr = state.local_addr();
    let state = Arc::new(Mutex::new(state));
    let stop = Arc::new(AtomicBool::new(false));
    let (report_tx, report_rx) = mpsc::channel();
    let thread_state = Arc::clone(&state);
    let thread_stop = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let _ = web::serve_reporting(addr, thread_state, thread_stop, Some(report_tx));
    });
    match report_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(bound)) => WebControl {
            state: Some(state),
            status: WebStatus::Serving(bound),
            stop,
            thread: Some(handle),
        },
        Ok(Err(error)) => {
            let _ = handle.join();
            WebControl {
                state: None,
                status: WebStatus::Failed(friendly_bind_error(error, &listen)),
                stop,
                thread: None,
            }
        }
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            WebControl {
                state: None,
                status: WebStatus::Failed(format!("web did not start on {listen}")),
                stop,
                thread: None,
            }
        }
    }
}

impl WebControl {
    fn serves(&self, listen: &str) -> bool {
        matches!(self.status, WebStatus::Serving(bound) if listen.trim().parse() == Ok(bound))
    }

    fn set_config(&self, config: WebConfig) {
        if let Some(mut state) = self.state.as_ref().and_then(|state| state.lock().ok()) {
            state.set_config(config);
        }
    }

    /// Ends the server. A request that hangs is not waited for longer than two
    /// seconds: the screen is still while this runs.
    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        let until = Instant::now() + Duration::from_secs(2);
        let running = || self.thread.as_ref().is_some_and(|it| !it.is_finished());
        while running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn failed(reason: String) -> Self {
        Self {
            state: None,
            status: WebStatus::Failed(reason),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

fn friendly_bind_error(error: String, listen: &str) -> String {
    if error.ends_with("the port is in use") {
        format!("another onerig screen is serving {listen}")
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::render::RemoteBadge;
    use crate::chat::state::{CommandAction, RemoteAction};
    use crate::chat::test_support::{fixture, git_repo, type_line};
    use crate::remote::TelegramConfig;
    use crate::remote::web::{WebRequest, route};
    use onerig_core::session::SessionDir;
    use serde_json::Value;
    use std::net::TcpListener;
    use std::time::Instant;

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<super::super::Tab> {
        ids.iter()
            .map(|id| {
                let session = SessionDir::create(&case.base.main_repo, id).unwrap();
                super::super::Tab::new(&case.base, session, false).unwrap()
            })
            .collect()
    }

    fn paired_remote() -> crate::remote::RemoteConfig {
        crate::remote::RemoteConfig {
            telegram: Some(TelegramConfig {
                chat_id: 700,
                user_id: 800,
                lanes: Vec::new(),
            }),
            web: None,
        }
    }

    fn web_config(listen: &str) -> WebConfig {
        WebConfig {
            listen: listen.to_string(),
            host_names: Vec::new(),
            lanes: vec!["work".to_string()],
            allow_any_address: false,
        }
    }

    fn request(
        state: &Arc<Mutex<WebState>>,
        method: &str,
        path: &str,
        cookie: Option<&str>,
        body: &str,
    ) -> crate::remote::web::WebResponse {
        let host = state.lock().unwrap().local_addr().to_string();
        let origin = format!("http://{host}");
        let mut headers = vec![
            ("Host".to_string(), host),
            ("Origin".to_string(), origin),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Content-Length".to_string(), body.len().to_string()),
        ];
        if let Some(cookie) = cookie {
            headers.push(("Cookie".to_string(), cookie.to_string()));
        }
        let web_request = WebRequest {
            method: method.to_string(),
            path: path.to_string(),
            headers,
            body: body.as_bytes().to_vec(),
        };
        let mut state = state.lock().unwrap();
        match route(&web_request, &mut state, now_ms()) {
            crate::remote::web::Routed::Respond(response) => response,
            _ => panic!("expected a response"),
        }
    }

    fn send_line(state: &Arc<Mutex<WebState>>, session: &str, text: &str) {
        let body = format!("{{\"text\":{}}}", serde_json::to_string(text).unwrap());
        let response = request(
            state,
            "POST",
            "/send",
            Some(&format!("onerig_session={session}")),
            &body,
        );
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
    }

    #[test]
    fn the_village_names_each_tabs_project() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let other = git_repo(case._tmp.path(), "other");
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        type_line(&mut screen, &mut terminal, "/project other");
        assert_eq!(screen.tabs.len(), 2, "the launch tab and the project tab");

        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let session = state.lock().unwrap().test_session(now_ms());
        let response = request(
            &state,
            "GET",
            "/events?after=0&view=",
            Some(&format!("onerig_session={session}")),
            "",
        );
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        let tabs = &body["village"];
        assert_eq!(tabs[0]["project"], "repo", "the launch folder's name");
        assert_eq!(tabs[1]["project"], "other", "the project's name");
    }

    fn events_texts(state: &Arc<Mutex<WebState>>, session: &str) -> Vec<String> {
        let response = request(
            state,
            "GET",
            "/events?after=0",
            Some(&format!("onerig_session={session}")),
            "",
        );
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["text"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn village_shows_every_tab_and_rejects_stale_commands() {
        use super::super::state::RunPanel;
        use onerig_core::turn::TaskMark;
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[0].chat.pending_question = Some(("which?".into(), vec![]));
        screen.tabs[1].chat.main_busy = Some("run".into());
        screen.tabs[1].chat.busy_since = Some(Instant::now());
        screen.tabs[1].chat.active_run = Some(RunPanel {
            run_id: None,
            goal: "release".into(),
            tasks: vec![
                ("write".into(), TaskMark::Done),
                ("test".into(), TaskMark::Current),
            ],
            lane: Some("work".into()),
            attempt: Some(2),
            phase: Some("reviewing".into()),
            usage: Default::default(),
        });
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let path = "/events?after=0&view=";
        assert_eq!(request(&state, "GET", path, None, "").status, 401);
        let session = state.lock().unwrap().test_session(now_ms());
        let cookie = format!("onerig_session={session}");
        let read = |path| {
            let response = request(&state, "GET", path, Some(&cookie), "");
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        let body = read(path);
        let tabs = &body["village"];
        assert_eq!(tabs[0]["question"], "which?");
        assert_eq!(tabs[0]["target"], true);
        assert_eq!(tabs[1]["lane"], "work");
        // The page turns its own spinner from this: the seconds so far.
        assert_eq!(tabs[1]["busy_secs"], 0);
        assert!(tabs[0]["busy_secs"].is_null(), "an idle tab has no clock");
        assert_eq!(tabs[1]["workers"][0], "w1");
        assert_eq!(tabs[1]["task"], "test");
        assert_eq!(tabs[1]["done"], 1);
        assert_eq!(tabs[1]["phase"], "reviewing");
        let agents = tabs[1]["agents"].as_array().unwrap();
        let reviewer = agents
            .iter()
            .find(|agent| agent["role"] == "reviewer")
            .unwrap();
        assert_eq!(reviewer["state"], "working");
        assert_eq!(reviewer["task"], "test");
        let worker = agents
            .iter()
            .find(|agent| agent["role"] == "worker" && agent["lane"] == "w1")
            .unwrap();
        assert_eq!(worker["state"], "idle");
        screen.tabs[0].chat.pending_question = None;
        screen.sync_web_status();
        let next = read(&format!("{path}{}", body["view"].as_str().unwrap()));
        assert_ne!(body["view"], next["view"]);
        assert!(next["village"][0]["question"].is_null());
        for (text, expected) in [("/tab 2", "s2"), ("/stop", "s1"), ("/tab 1", "s2")] {
            let post = serde_json::json!({"text":text, "expected":expected});
            assert_eq!(
                request(&state, "POST", "/send", Some(&cookie), &post.to_string()).status,
                200
            );
        }
        screen.drain_all();
        assert_eq!(screen.remote_target, 1);
        assert!(!screen.tabs[1].chat.lines.join("\n").contains("/stop"));
        assert!(
            events_texts(&state, &session)
                .iter()
                .any(|line| line.contains("target changed"))
        );
    }

    #[test]
    fn a_web_line_reaches_the_target_tab_like_a_telegram_line() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        screen.active = 1;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        let session = state.lock().unwrap().test_session(now_ms());

        send_line(&state, &session, "/status");
        send_line(&state, &session, "@pi run it");
        screen.drain_all();

        let target = screen.tabs[0].chat.lines.join("\n");
        let active = screen.tabs[1].chat.lines.join("\n");
        assert!(target.contains("you (remote): /status"), "{target}");
        assert!(target.contains("tabs:"), "{target}");
        assert!(
            target.contains("@pi is not open to remote control"),
            "{target}"
        );
        assert!(!active.contains("@pi is not open"), "{active}");
    }

    #[test]
    fn the_page_changes_a_setting_and_reads_it_back() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let session = state.lock().unwrap().test_session(now_ms());
        let shown = |state: &Arc<Mutex<WebState>>, key: &str| {
            let cookie = format!("onerig_session={session}");
            let response = request(state, "GET", "/settings", Some(&cookie), "");
            let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            let settings = body["settings"].as_array().unwrap().clone();
            let found = settings.into_iter().find(|s| s["key"] == key);
            found.unwrap()["value"].clone()
        };
        assert_eq!(shown(&state, "run.check"), "");

        send_line(&state, &session, "/settings run.check cargo test");
        let budget = "/settings lanes.w1.budget usd=5 per=day";
        send_line(&state, &session, budget);
        assert!(screen.drain_web());
        screen.sync_web_status();

        assert_eq!(screen.base.config.run.check.as_deref(), Some("cargo test"));
        assert_eq!(shown(&state, "run.check"), "cargo test");
        assert!(screen.base.config.lanes["w1"].budget.is_some());
        assert_eq!(shown(&state, "lanes.w1.budget"), "usd=5 per=day");
    }

    #[test]
    fn the_page_shows_what_the_session_used_once_a_job_ran() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        assert_eq!(village_tab(&screen.tabs[0], true).session_usage, None);
        let usage = onerig_core::runner::Usage {
            input: 1200,
            output: 30,
            ..Default::default()
        };
        screen.tabs[0].chat.add_session_usage(&usage, Some(420_000));
        let tab = village_tab(&screen.tabs[0], true);
        assert_eq!(
            tab.session_usage.as_deref(),
            Some("in 1200 out 30 (cache 0 read) $0.42")
        );
        assert_eq!(tab.run_usage, None);
    }

    #[test]
    fn outbound_reaches_telegram_and_the_web_buffer() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let session = state.lock().unwrap().test_session(now_ms());

        screen.tabs[0].append_record(onerig_core::session::TranscriptEntry::Planner {
            text: "an answer".to_string(),
            plan: None,
            btw: false,
        });

        let sent: Vec<String> = out
            .try_iter()
            .filter_map(|outbound| match outbound {
                crate::remote::Outbound::Text { text, .. } => Some(text),
                crate::remote::Outbound::Progress { .. }
                | crate::remote::Outbound::Typing { .. }
                | crate::remote::Outbound::Choices { .. }
                | crate::remote::Outbound::Answer { .. }
                | crate::remote::Outbound::Commands { .. }
                | crate::remote::Outbound::Settings { .. }
                | crate::remote::Outbound::RenameTopic { .. }
                | crate::remote::Outbound::CreateTopic { .. }
                | crate::remote::Outbound::DownloadPhoto { .. } => None,
            })
            .collect();
        assert_eq!(sent, ["an answer"]);
        assert_eq!(events_texts(&state, &session), ["an answer"]);
    }

    #[test]
    fn the_badge_and_status_name_both_channels() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);

        assert_eq!(screen.remote_badge(), Some(RemoteBadge::TelegramWeb));
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("remote: telegram+web"), "{lines}");
        assert!(lines.contains("web: serving 127.0.0.1:8765"), "{lines}");

        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.install_test_remote(
            crate::remote::RemoteConfig::default(),
            case.base.remote_path.clone(),
        );
        screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        assert_eq!(screen.remote_badge(), Some(RemoteBadge::Web));
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("remote: web"), "{lines}");
        assert!(lines.contains("web: serving 127.0.0.1:8765"), "{lines}");
    }

    #[test]
    fn pair_web_offers_a_code_and_the_router_pairs_the_page() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::PairWeb))
            .unwrap();
        let code = screen.remote_web_pairing_code().unwrap();
        assert_eq!(code.len(), 6);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("web pairing code:"),
            "{}",
            screen.tabs[0].chat.lines.join("\n")
        );

        let body = format!("{{\"code\":\"{code}\"}}");
        let response = request(&state, "POST", "/pair", None, &body);
        assert_eq!(response.status, 200);
        let set_cookie = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Set-Cookie"))
            .unwrap()
            .1
            .clone();
        let cookie = set_cookie
            .strip_prefix("onerig_session=")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert_eq!(state.lock().unwrap().pairing_code(), None);
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("web: serving 127.0.0.1:8765 (paired)"),
            "{}",
            screen.tabs[0].chat.lines.join("\n")
        );

        let response = request(
            &state,
            "POST",
            "/send",
            Some(&format!("onerig_session={cookie}")),
            "{\"text\":\"/status\"}",
        );
        assert_eq!(response.status, 200);
        screen.drain_all();
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("you (remote): /status"),
            "{}",
            screen.tabs[0].chat.lines.join("\n")
        );
    }

    #[test]
    fn unpair_web_revokes_every_session() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let state = screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let session = state.lock().unwrap().test_session(now_ms());

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::UnpairWeb))
            .unwrap();
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("web sessions removed")
        );
        let response = request(
            &state,
            "GET",
            "/events?after=0",
            Some(&format!("onerig_session={session}")),
            "",
        );
        assert_eq!(response.status, 401);
    }

    #[test]
    fn web_starts_without_telegram_or_a_token() {
        let case = fixture(vec![]);
        std::fs::write(&case.base.remote_path, "[web]\nlisten = \"127.0.0.1:0\"\n").unwrap();
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.start_remote();

        assert!(screen.remote.is_some());
        assert!(screen.remote.as_ref().unwrap().web_live());
        assert_eq!(screen.remote_badge(), Some(RemoteBadge::Web));
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("web: serving 127.0.0.1:"), "{lines}");
        assert!(!lines.contains("ONERIG_TELEGRAM_TOKEN"), "{lines}");
        screen.stop_remote();
        std::thread::sleep(Duration::from_millis(300));
    }

    /// `/remote web` and `/remote lanes` from the screen, from no file at all
    /// to a page that is on, changed and off again.
    #[test]
    fn the_screen_turns_the_page_on_opens_lanes_and_turns_it_off() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let run = |screen: &mut Screen, line: &str| {
            screen.tabs[0].chat.lines.clear();
            let config = screen.base.config.clone();
            let action = screen.tabs[0].chat.submit_text(line, &config);
            screen.handle_action_on(0, action).unwrap();
            screen.tabs[0].chat.lines.join("\n")
        };
        let saved = || crate::remote::load(&case.base.remote_path).unwrap();
        let free = || {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().to_string()
        };

        let refused = run(&mut screen, "/remote lanes w1");
        assert!(refused.contains("first /remote pair"), "{refused}");
        let refused = run(&mut screen, "/remote web 8.8.8.8:80");
        assert!(refused.contains("not loopback or Tailscale"), "{refused}");
        assert_eq!(saved(), RemoteConfig::default());
        assert!(screen.remote.is_none());

        let first = free();
        let on = run(&mut screen, &format!("/remote web {first} box.ts.net"));
        assert!(on.contains(&format!("web: serving {first}")), "{on}");
        assert!(on.contains("/remote pair web shows a code"), "{on}");
        assert!(std::net::TcpStream::connect(&first).is_ok());
        assert_eq!(saved().web.unwrap().host_names, ["box.ts.net"]);

        let state = screen.remote.as_ref().unwrap().web_state().unwrap();
        let unknown = run(&mut screen, "/remote lanes w1 nobody");
        assert!(unknown.contains("no lane named nobody"), "{unknown}");
        let opened = run(&mut screen, "/remote lanes w1");
        assert_eq!(saved().web.unwrap().lanes, ["w1"]);
        assert!(opened.contains("web: @<lane> starts w1"), "{opened}");
        let same = screen.remote.as_ref().unwrap().web_state().unwrap();
        assert!(Arc::ptr_eq(&state, &same), "the page was not restarted");
        let session = state.lock().unwrap().test_session(now_ms());
        send_line(&state, &session, "@w1 hello");
        let line = state.lock().unwrap().take_inbound().remove(0);
        assert!(
            matches!(line.command, RemoteCommand::Lane { .. }),
            "{:?}",
            line.command
        );

        let second = free();
        run(&mut screen, &format!("/remote web {second}"));
        let web = saved().web.unwrap();
        assert_eq!(
            (web.listen, web.host_names, web.lanes),
            (second.clone(), vec!["box.ts.net".into()], vec!["w1".into()])
        );
        assert!(std::net::TcpStream::connect(&second).is_ok());

        run(&mut screen, "/remote web off");
        assert_eq!(saved(), RemoteConfig::default());
        assert!(!screen.remote.as_ref().unwrap().web_live());
        let again = run(&mut screen, "/remote web off");
        assert!(again.contains("web is not configured"), "{again}");
    }

    #[test]
    fn a_page_set_while_remote_control_is_off_waits_for_the_restart() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        for action in [
            RemoteAction::Off,
            RemoteAction::Web {
                listen: "127.0.0.1:0".into(),
                host_names: Vec::new(),
            },
        ] {
            screen
                .handle_action_on(0, CommandAction::Remote(action))
                .unwrap();
        }
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("saved; remote control is off"), "{lines}");
        assert!(!screen.remote.as_ref().unwrap().web_live());
        let web = crate::remote::load(&case.base.remote_path).unwrap().web;
        assert_eq!(web.unwrap().listen, "127.0.0.1:0");
    }

    #[test]
    fn a_bind_error_is_shown_in_remote() {
        let case = fixture(vec![]);
        let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = blocker.local_addr().unwrap();
        std::fs::write(
            &case.base.remote_path,
            format!("[web]\nlisten = \"{addr}\"\n"),
        )
        .unwrap();
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.start_remote();

        let web = screen.remote.as_ref().unwrap().web.as_ref().unwrap();
        assert!(matches!(web.status, WebStatus::Failed(_)));
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains(&format!("web: another onerig screen is serving {addr}")),
            "{lines}"
        );
        drop(blocker);
    }

    #[test]
    fn remote_off_stops_both_channels() {
        let case = fixture(vec![]);
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.install_test_web(web_config("127.0.0.1:8765"), &case.base.data_home);
        let web_stop = screen
            .remote
            .as_ref()
            .unwrap()
            .web
            .as_ref()
            .unwrap()
            .stop
            .clone();

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Off))
            .unwrap();

        assert_eq!(screen.remote_badge(), None);
        assert!(screen.remote.as_ref().unwrap().web_state().is_none());
        assert!(!screen.remote.as_ref().unwrap().web_live());
        assert!(web_stop.load(Ordering::Relaxed));
        assert!(screen.tabs.iter().all(|tab| tab.outbound.is_none()));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote control off until onerig restarts")
        );
    }

    #[test]
    fn a_web_table_with_a_bad_address_names_the_reason() {
        let case = fixture(vec![]);
        std::fs::write(&case.base.remote_path, "[web]\nlisten = \"8.8.8.8:80\"\n").unwrap();
        let mut screen = super::super::Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.start_remote();
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("web: "), "{lines}");
        assert!(lines.contains("allow_any_address"), "{lines}");
        assert!(!screen.remote.as_ref().unwrap().web_live());
    }
}
