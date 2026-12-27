//! Executing: choosing the lane, running a worker attempt, writing the
//! hand-over and handling a failed worker job.

use super::*;
use crate::config::Routing;
use crate::handover;
use crate::memory::WorkerMemory;

/// What one worker job call left behind.
struct AttemptRun {
    outcome: Outcome,
    text: String,
    /// A `Text` or `Tool` event: the session was not simply refused.
    had_output: bool,
}

impl Machine<'_> {
    pub(super) fn execute(&mut self) -> Result<(), RunError> {
        if self.state.task_base.is_none()
            && let Err(error) = self.mark_task_start()
        {
            let message = error.to_string();
            return self.pause(PauseReason::GitError, Phase::Executing, message, None);
        }
        // Only now is the run where it stays: a plan may name another branch.
        if !self.prepare_worktree()? {
            return Ok(());
        }
        if policy::budget_exhausted(self.state.attempts_used, self.config.run.max_attempts) {
            let message = format!(
                "task {} used {} attempts without an approval",
                self.state.task_index.unwrap_or(0),
                self.state.attempts_used
            );
            return self.pause(
                PauseReason::AttemptsExhausted,
                Phase::Executing,
                message,
                None,
            );
        }
        let Selected {
            selection,
            new_marks,
        } = self.select();
        for (lane, mark) in new_marks {
            self.apply_mark(&lane, mark);
        }
        match selection {
            Selection::NoLane { message, until } => {
                self.pause(PauseReason::NoLane, Phase::Executing, message, until)
            }
            Selection::Lane { name, manual } => self.attempt(name, manual),
        }
    }

    fn select(&mut self) -> Selected {
        let now = self.now();
        let gateway = crate::gateway::View::read(&self.data_home, now);
        let store = crate::quota::QuotaStore::read(&self.data_home);
        // An owner's task pinned to a lane never falls back to another one.
        let pinned = self.task().and_then(|task| task.lane.clone());
        let workers = self.roles().worker.clone();
        let infos: Vec<(String, bool, bool, Option<String>, LaneMark, _, _, _)> = workers
            .iter()
            .filter(|name| pinned.as_ref().is_none_or(|lane| lane == *name))
            .map(|name| {
                let lane = &self.config.lanes[name];
                let automatic = !lane.is_off() && !lane.is_manual();
                let live = if automatic {
                    self.runner.quota(name)
                } else {
                    None
                };
                let (quota, seen_at) = match live {
                    Some(report) => (Some(report), None),
                    None => match crate::quota::current_for_lane(lane, &store, &gateway, now) {
                        Some((report, seen_at)) => (Some(report), Some(seen_at)),
                        None => (None, None),
                    },
                };
                let mark = self.state.lanes.get(name).copied().unwrap_or_default();
                let probe = self.probes.failed.get(name).cloned();
                (
                    name.clone(),
                    lane.is_off(),
                    lane.is_manual(),
                    probe,
                    mark,
                    quota,
                    seen_at,
                    self.budget_spent(name),
                )
            })
            .collect();
        for (lane, report) in infos
            .iter()
            .filter_map(|i| i.6.is_none().then_some((&i.0, i.5?)))
        {
            self.log.record(
                self.state.task_index,
                None,
                None,
                LogEntry::Policy(PolicyEvent::Quota {
                    lane: lane.clone(),
                    remaining_fraction: report.remaining_fraction,
                    reset_at: report.reset_at,
                }),
            );
        }
        let views: Vec<LaneView<'_>> = infos
            .iter()
            .map(
                |(name, off, manual, probe, mark, quota, seen_at, budget)| LaneView {
                    name,
                    off: *off,
                    manual: *manual,
                    probe_error: probe.as_deref(),
                    mark: *mark,
                    quota: *quota,
                    quota_seen_at: *seen_at,
                    budget: budget.as_ref(),
                },
            )
            .collect();
        policy::select(
            &views,
            self.state.lane.as_deref(),
            &self.state.skipped,
            self.config.policy.min_remaining,
            now,
            self.config.policy.routing,
        )
    }

    /// Marks a lane and the lanes its limit stops too: every lane on the same
    /// login, or only those on the same model when the tightest window the
    /// login last reported is that model's own.
    ///
    /// A budget the job's own usage used up stops that one lane and is read
    /// again before each job, so it marks none.
    pub(super) fn mark_exhausted(&mut self, lane: &str, until: Option<u64>) {
        if self.budget_spent(lane).is_some() {
            return;
        }
        let now = self.now();
        let mark = LaneMark {
            exhausted: true,
            exhausted_until: until,
            marked_at: Some(now),
        };
        self.mark_lane(lane, mark, until);
        let Some(current) = self.config.lanes.get(lane) else {
            return;
        };
        let key = crate::quota::pool_key(current);
        let spent = crate::quota::QuotaStore::read(&self.data_home)
            .current_seen(current, now)
            .and_then(|(report, _)| report.window);
        let shared: Vec<String> = self
            .config
            .lanes
            .iter()
            .filter(|(name, other)| name.as_str() != lane && crate::quota::pool_key(other) == key)
            .filter(|(_, other)| spent.is_none_or(|window| crate::quota::limits(window, other)))
            .map(|(name, _)| name.clone())
            .collect();
        for name in shared {
            self.mark_lane(&name, mark, until);
        }
    }

    /// Application of a mark selection made: an exhausted mark is shared by
    /// the pool, while a cleared one only touches the lane that reported.
    fn apply_mark(&mut self, lane: &str, mark: LaneMark) {
        if mark.exhausted {
            self.mark_exhausted(lane, mark.exhausted_until);
        } else {
            self.state
                .lanes
                .insert(lane.to_string(), LaneMark::default());
        }
    }

    fn mark_lane(&mut self, lane: &str, mark: LaneMark, until: Option<u64>) {
        self.state.lanes.insert(lane.to_string(), mark);
        self.note(LogEntry::Policy(PolicyEvent::LaneExhausted {
            lane: lane.to_string(),
            until,
        }));
    }

    /// The kibitzer's one call per run (design section 4): a lane named by
    /// `[run] kibitzer` reads the lessons against the current task, read-only,
    /// and its lines go into every worker hand-over of the run. Nothing here
    /// can stop a run: no lane, no lessons, a refusal, an empty answer or a
    /// failed call only leaves the state as it was and says so in the log. The
    /// answer is kept in the state, so a resumed run never pays twice.
    fn kibitz(&mut self) -> Result<(), RunError> {
        let Some(lane) = self.config.run.kibitzer.clone() else {
            return Ok(());
        };
        if self.state.kibitz.is_some() {
            return Ok(());
        }
        if self.state.task_index.is_none() || self.state.task_index == Some(0) {
            return Ok(());
        }
        let skipped = |machine: &mut Self, reason: &str| {
            machine.note(LogEntry::Policy(PolicyEvent::Kibitz {
                lane: lane.clone(),
                lines: None,
                skipped: Some(reason.to_string()),
            }));
        };
        let lessons = match self.memory.as_ref().map(WorkerMemory::part) {
            Some(crate::prompt::MemoryPart::Read {
                lessons: Some(text),
                ..
            }) if !text.trim().is_empty() => text.to_string(),
            _ => {
                return {
                    skipped(self, "the project has no lessons to check");
                    Ok(())
                };
            }
        };
        let (Some(task), Some(plan), Some(index)) =
            (self.task(), self.plan.as_ref(), self.state.task_index)
        else {
            return Ok(());
        };
        let request = crate::kibitz::request(&crate::kibitz::Request {
            goal: &self.state.goal,
            task_number: index,
            task_total: plan.tasks.len(),
            task,
            lessons: &lessons,
        });
        // A read-only role, so the kibitzer can read the project but never
        // change the worktree a worker is about to receive.
        let Some((outcome, _)) = self.job(&lane, Role::Reviewer, request, None, None)? else {
            return Ok(());
        };
        let Outcome::Done { text, .. } = outcome else {
            // The harness's own sentence, so a reader can act on it instead of
            // guessing why the lessons were not checked.
            let reason = match &outcome {
                Outcome::Failed { message, .. } => {
                    format!("the kibitzer's call failed: {message}")
                }
                Outcome::Done { .. } => unreachable!("a done outcome was matched above"),
            };
            skipped(self, &reason);
            self.save()?;
            return Ok(());
        };
        match crate::kibitz::answer(&text) {
            Some(lines) => {
                let count = lines.lines().count();
                self.state.kibitz = Some(lines);
                self.note(LogEntry::Policy(PolicyEvent::Kibitz {
                    lane,
                    lines: Some(count),
                    skipped: None,
                }));
            }
            None => skipped(self, "the kibitzer named no trap"),
        }
        self.save()?;
        Ok(())
    }

    fn attempt(&mut self, name: String, manual: bool) -> Result<(), RunError> {
        if !manual && !self.brake(Phase::Executing)? {
            return Ok(());
        }
        self.kibitz()?;
        let Some((attempt, handover)) = self.prepare_attempt(&name, manual)? else {
            return Ok(());
        };
        if manual {
            return self.pause_for_human(&name);
        }
        match self.run_attempt(&name, attempt, &handover)? {
            Some(run) => self.after_worker(&name, run.outcome, &run.text),
            None => Ok(()),
        }
    }

    /// Runs the worker, resuming its session when one is kept; `None` when the
    /// run paused or was stopped.
    fn run_attempt(
        &mut self,
        name: &str,
        attempt: u32,
        handover: &Handover,
    ) -> Result<Option<AttemptRun>, RunError> {
        let resume = self.session_to_resume(name);
        let prompt = match &resume {
            Some(id) => {
                let check_file = has_file(handover, "check.txt");
                match self.resumed_job_prompt(name, id, attempt, check_file)? {
                    Some(prompt) => prompt,
                    None => return Ok(None),
                }
            }
            None => handover.text.clone(),
        };
        let resumed = resume.is_some();
        let Some(run) = self.run_worker_job(name, prompt, resume)? else {
            return Ok(None);
        };
        self.retry_cold(name, attempt, resumed, handover, run)
    }

    /// Starts an attempt and writes its hand-over; `None` when a git error
    /// paused the run.
    fn prepare_attempt(
        &mut self,
        name: &str,
        manual: bool,
    ) -> Result<Option<(u32, Handover)>, RunError> {
        let attempt = self.begin_attempt(name, manual);
        let Some(handover) = self.handover_or_pause(attempt, manual, false)? else {
            return Ok(None);
        };
        self.write_handover(attempt, &handover)?;
        Ok(Some((attempt, handover)))
    }

    /// Marks the start of an attempt and returns its number.
    fn begin_attempt(&mut self, name: &str, manual: bool) -> u32 {
        if self.state.lane.as_deref() != Some(name) {
            self.state.unknown_streak = 0;
        }
        self.state.lane = Some(name.to_string());
        let attempt = self.state.attempt.unwrap_or(0) + 1;
        self.state.attempt = Some(attempt);
        self.state.attempts_used += 1;
        let routing =
            (self.config.policy.routing != Routing::Order).then_some(self.config.policy.routing);
        self.note(LogEntry::Policy(PolicyEvent::LaneSelected {
            lane: name.to_string(),
            manual,
            routing,
        }));
        attempt
    }

    /// The hand-over for the attempt; a git error pauses the run.
    fn handover_or_pause(
        &mut self,
        attempt: u32,
        manual: bool,
        show_steps: bool,
    ) -> Result<Option<Handover>, RunError> {
        match self.worker_handover(attempt, manual, show_steps) {
            Ok(handover) => Ok(Some(handover)),
            Err(error) => {
                self.pause(
                    PauseReason::GitError,
                    Phase::Executing,
                    error.to_string(),
                    None,
                )?;
                Ok(None)
            }
        }
    }

    /// The short prompt that resumes `id`, kept beside the full hand-over.
    fn resumed_job_prompt(
        &mut self,
        name: &str,
        id: &str,
        attempt: u32,
        check_file: bool,
    ) -> Result<Option<String>, RunError> {
        let Some(short) = self.short_prompt(attempt, check_file) else {
            self.pause(
                PauseReason::GitError,
                Phase::Executing,
                "the run has no current task".to_string(),
                None,
            )?;
            return Ok(None);
        };
        self.archive_short_prompt(attempt, &short)?;
        self.note(LogEntry::Policy(PolicyEvent::Resumed {
            lane: name.to_string(),
            session: id.to_string(),
        }));
        Ok(Some(short))
    }

    /// A session the harness no longer knows fails before it says anything;
    /// clear it and try the same attempt once more cold.
    fn retry_if_session_lost(
        &mut self,
        name: &str,
        handover: &Handover,
        run: AttemptRun,
    ) -> Result<Option<AttemptRun>, RunError> {
        if !self.session_was_lost(&run) {
            return Ok(Some(run));
        }
        self.state.session = None;
        self.save()?;
        self.run_worker_job(name, handover.text.clone(), None)
    }

    /// A resumed job that overflowed falls back once to a fresh session with a
    /// rebuilt hand-over; every other resumed failure keeps the lost-session
    /// retry.
    fn retry_cold(
        &mut self,
        name: &str,
        attempt: u32,
        resumed: bool,
        handover: &Handover,
        run: AttemptRun,
    ) -> Result<Option<AttemptRun>, RunError> {
        if !resumed {
            return Ok(Some(run));
        }
        if let Outcome::Failed {
            kind: FailureKind::ContextOverflow,
            message,
            ..
        } = &run.outcome
        {
            return self.fall_back_after_overflow(name, attempt, &run.text, message);
        }
        self.retry_if_session_lost(name, handover, run)
    }

    /// Keeps the resumed job's text as the last output, clears its session and
    /// runs its rebuilt hand-over in a fresh session.
    fn fall_back_after_overflow(
        &mut self,
        name: &str,
        attempt: u32,
        text: &str,
        message: &str,
    ) -> Result<Option<AttemptRun>, RunError> {
        self.set_last_output(shown(text, message))?;
        self.state.session = None;
        self.save()?;
        let Some(cold) = self.handover_or_pause(attempt, false, true)? else {
            return Ok(None);
        };
        let archive = handover::write_cold(&self.log.dir, &self.state, attempt, &cold)?;
        self.note_handover(archive);
        self.run_worker_job(name, cold.text.clone(), None)
    }

    /// The session to continue: only after a review or a failed check, on the
    /// lane that ran it, in a git-worktree run that still has the feature on.
    fn session_to_resume(&self, lane: &str) -> Option<String> {
        if !self.config.run.resume_sessions || self.state.branch.is_empty() {
            return None;
        }
        if !matches!(self.state.last_end, Some(LastEnd::Revise | LastEnd::Check)) {
            return None;
        }
        let session = self.state.session.as_ref()?;
        let account = self
            .config
            .lanes
            .get(lane)
            .and_then(|lane| lane.account.clone());
        (session.lane == lane && session.account == account).then(|| session.id.clone())
    }

    /// A failed resumed job with no text or tool event, other than quota or
    /// auth, means the harness did not know the session.
    fn session_was_lost(&self, run: &AttemptRun) -> bool {
        if run.had_output {
            return false;
        }
        match &run.outcome {
            Outcome::Failed { kind, .. } => !matches!(kind, FailureKind::Quota | FailureKind::Auth),
            Outcome::Done { .. } => false,
        }
    }

    fn run_worker_job(
        &mut self,
        lane: &str,
        prompt: String,
        resume: Option<String>,
    ) -> Result<Option<AttemptRun>, RunError> {
        let before = self.memory_hash();
        let result = self.job(lane, Role::Worker, prompt, None, resume);
        let after = self.memory_hash();
        let blocked = self.note_guard_blocks();
        self.note_left_folder();
        self.note_worker_branch();
        self.note_memory_change(before, after);
        let stopped = result.as_ref().is_ok_and(|outcome| outcome.is_none());
        let result = result?;
        let had_output = self.job_had_output;
        self.remember_attempt(&blocked, stopped)?;
        Ok(result.map(|(outcome, text)| AttemptRun {
            outcome,
            text,
            had_output,
        }))
    }

    /// The content hash of the main folder's memory, checked in every run
    /// because workers read the memory; the shadow history leaves `.onerig/`
    /// out, so it would never see a plain-folder change.
    fn memory_hash(&self) -> Option<u64> {
        crate::nofollow::read_regular(
            &crate::memory::path(&self.state.repo),
            crate::memory::MEMORY_READ_LIMIT,
        )
        .ok()
        .map(|bytes| crate::shadow::stable_hash(&bytes))
    }

    fn note_memory_change(&mut self, before: Option<u64>, after: Option<u64>) {
        if before == after {
            return;
        }
        let message = crate::memory::WORKER_CHANGED.to_string();
        self.note(LogEntry::Policy(PolicyEvent::Memory { message }));
    }

    /// The short prompt of section 3e.3; the full hand-over is in the file it names.
    fn short_prompt(&self, attempt: u32, check_file: bool) -> Option<String> {
        let (task, plan, index) = (self.task()?, self.plan.as_ref()?, self.state.task_index?);
        let handover = self.log.dir.handover_path(index, attempt);
        Some(prompt::resumed_prompt(&prompt::ResumedPrompt {
            run_id: &self.state.run_id,
            goal: &self.state.goal,
            task,
            task_number: index,
            task_total: plan.tasks.len(),
            attempt,
            handover: &handover,
            issues: &self.state.issues,
            check_file,
        }))
    }

    /// The short prompt is kept beside the full hand-over for the record.
    fn archive_short_prompt(&self, attempt: u32, text: &str) -> Result<(), RunError> {
        let path = self
            .log
            .dir
            .resumed_path(self.state.task_index.unwrap_or(0), attempt);
        std::fs::write(&path, text).map_err(|e| StoreError::Io {
            path,
            message: e.to_string(),
        })?;
        Ok(())
    }

    /// Keeps what the attempt did for the next lane's hand-over: its tool
    /// calls, the commands the guard blocked, and the text of a stopped job.
    fn remember_attempt(&mut self, blocked: &[String], stopped: bool) -> Result<(), RunError> {
        let mut steps = std::mem::take(&mut self.job_steps);
        steps.extend(blocked.iter().map(|command| Step {
            name: "blocked".to_string(),
            detail: command.clone(),
        }));
        if !steps.is_empty() {
            self.state.last_steps = steps;
        }
        if stopped && !self.job_text.trim().is_empty() {
            let text = self.job_text.clone();
            self.set_last_output(&text)?;
        }
        self.save()
    }

    /// Sets the stored 4096-byte tail and keeps the whole text in the run
    /// directory when it is longer, before the state that goes with it.
    fn set_last_output(&mut self, text: &str) -> Result<(), RunError> {
        self.state.last_output_tail = prompt::output_tail(text).to_string();
        handover::keep_record(&self.log.dir.last_output_path(), text, true)?;
        Ok(())
    }

    /// Each line the worker guard wrote becomes a blocked record; the file is
    /// removed so the next attempt starts clean.
    fn note_guard_blocks(&mut self) -> Vec<String> {
        let path = self.state.worktree.join(".onerig").join("guard.log");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        let commands: Vec<String> = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        for command in &commands {
            self.note(LogEntry::Harness(HarnessEvent::Blocked {
                command: command.clone(),
            }));
        }
        let _ = std::fs::remove_file(&path);
        commands
    }

    /// Saves what the attempt left in a plain folder under a ref of its own, so
    /// a later undo can still see edits the run never committed.
    fn note_left_folder(&mut self) {
        if self.state.shadow_branch.is_empty() {
            return;
        }
        let _ = crate::shadow::save_folder(
            &self.git,
            &self.state.worktree,
            &format!("refs/onerig/left-{}", self.state.run_id),
            &format!("after attempt of run {}", self.state.run_id),
        );
    }

    pub(super) fn worker_handover(
        &self,
        attempt: u32,
        tell_user: bool,
        show_steps: bool,
    ) -> Result<Handover, GitError> {
        let state = &self.state;
        let (Some(_), Some(plan), Some(_), Some(_)) =
            (self.task(), &self.plan, &state.task_base, state.task_index)
        else {
            return Err(GitError::Preflight("the run has no current task".into()));
        };
        let diff = handover::diff_for(&self.git, state)?;
        handover::build(&handover::Input {
            dir: &self.log.dir,
            state,
            plan,
            diff: diff.as_ref(),
            earlier: &self.earlier,
            memory: self.memory.as_ref().map(WorkerMemory::part),
            attempt,
            tell_user,
            show_steps,
        })
        .ok_or_else(|| GitError::Preflight("the run has no current task".into()))
    }

    /// The archive copy in the run directory and the notes in the worktree.
    pub(super) fn write_handover(
        &mut self,
        attempt: u32,
        handover: &Handover,
    ) -> Result<(), RunError> {
        let archive = handover::write(&self.log.dir, &self.state, attempt, handover)?;
        self.note_handover(archive);
        Ok(())
    }

    fn note_handover(&mut self, path: PathBuf) {
        self.note(LogEntry::Policy(PolicyEvent::Handover { path }));
    }

    fn pause_for_human(&mut self, lane: &str) -> Result<(), RunError> {
        let message = format!(
            "cd {} && {}\n\
             First message: Read .onerig/handover.md and follow its Instruction section.\n\
             When you are done (do not commit): onerig resume {}",
            self.state.worktree.display(),
            self.config.lanes[lane].bin,
            self.state.run_id
        );
        self.pause(PauseReason::Handover, Phase::Reviewing, message, None)
    }

    fn after_worker(&mut self, lane: &str, outcome: Outcome, text: &str) -> Result<(), RunError> {
        match outcome {
            Outcome::Done {
                text: final_text, ..
            } => {
                let chosen = shown(text, final_text.as_str());
                self.set_last_output(chosen)?;
                self.state.unknown_streak = 0;
                self.set_phase(Phase::Reviewing);
                self.save()
            }
            Outcome::Failed {
                kind,
                message,
                reset_at,
            } => {
                // A lane that said nothing says no more than the earlier one
                // did; the reason alone already goes into the hand-over.
                let keeps_earlier = text.is_empty() && !self.state.last_output_tail.is_empty();
                if !keeps_earlier {
                    let chosen = shown(text, message.as_str());
                    self.set_last_output(chosen)?;
                }
                self.state.last_end = Some(policy::last_end(kind));
                self.after_failure(lane, kind, reset_at, message)
            }
        }
    }

    fn after_failure(
        &mut self,
        lane: &str,
        kind: FailureKind,
        reset_at: Option<u64>,
        message: String,
    ) -> Result<(), RunError> {
        let streak = self.state.unknown_streak;
        let action = policy::after_failure(kind, reset_at, streak, self.now());
        // Only a retry on the same lane continues the run of Unknown failures.
        self.state.unknown_streak = if action == AfterFailure::RetrySameLane {
            streak + 1
        } else {
            0
        };
        match action {
            AfterFailure::MarkExhausted { until } => self.mark_exhausted(lane, until),
            AfterFailure::PauseAuth => {
                return self.pause(PauseReason::Auth, Phase::Executing, message, None);
            }
            AfterFailure::SkipLane => {
                self.state.skipped.push(lane.to_string());
                self.note(LogEntry::Policy(PolicyEvent::LaneSkipped {
                    lane: lane.to_string(),
                }));
            }
            AfterFailure::RetrySameLane => {}
        }
        self.save()
    }
}

/// Whether a hand-over names a record under `.onerig/handover/`.
fn has_file(handover: &Handover, name: &str) -> bool {
    handover.files.iter().any(|(file, _)| *file == name)
}

/// The text an outcome shows: its own when it said something, else the fallback.
fn shown<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}
