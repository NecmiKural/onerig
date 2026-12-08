//! The chat screen's lead mode (design sections 7, 9 and 10): a thin adapter
//! from the core `Host`'s events to the tab's channel, plus the runner the
//! host runs tasks with.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use onerig_core::config::Config;
use onerig_core::halt::Halt;
use onerig_core::lead::{Host, HostConfig, HostEvent, LeadTools};

use super::BgEvent;
use crate::lanes::Lanes;

/// One tab's lead machinery. Dropped or stopped with the tab.
pub(super) struct LeadMode {
    host: Host,
}

impl LeadMode {
    pub fn start(
        config: &Config,
        session_dir: &Path,
        session_id: &str,
        halt: &Halt,
        repo: &Path,
        data_home: &Path,
        tx: Sender<BgEvent>,
    ) -> Result<LeadMode, String> {
        let build_halt = halt.clone();
        let build_repo = repo.to_path_buf();
        let build_data = data_home.to_path_buf();
        let make_runner = Box::new(move |task_config: &Config| {
            Lanes::build(task_config, &build_halt, &build_repo, &build_data)
                .ok()
                .map(|runner| Box::new(runner) as Box<dyn onerig_core::runner::Runner + Send>)
        });
        let host = Host::start(
            HostConfig {
                config,
                session_dir,
                session_id,
                repo,
                data_home,
                stop: halt,
            },
            make_runner,
        )?;
        // The tab polls the host's events itself; this channel is kept so a
        // later slice can send questions from the host without a new API.
        let _ = tx;
        Ok(LeadMode { host })
    }

    pub fn tools(&self) -> Arc<LeadTools> {
        Arc::clone(&self.host.tools)
    }

    /// One host event, when there is one. Called from the tab's own loop.
    pub fn event(&self) -> Option<HostEvent> {
        self.host.events().try_recv().ok()
    }

    pub fn stop(&mut self) {
        self.host.stop();
    }
}
