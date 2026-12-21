//! Reviewing: asking the reviewer, applying the verdict and committing the
//! task.

use super::check::CheckEnd;
use super::*;
use crate::handover;

impl Machine<'_> {
    pub(super) fn review(&mut self) -> Result<(), RunError> {
        if self.state.approved {
            return self.commit();
        }
        if !self.brake(Phase::Reviewing)? {
            return Ok(());
        }
        if !matches!(self.check_before_review()?, Some(true)) {
            return Ok(());
        }
        let Some((prompt, diff)) = self.review_prompt()? else {
            return Ok(());
        };
        // The reviewer already asked for changes on this very diff; asking
        // again would only buy the same verdict (the owner's 2026-12-15
        // log: five identical "not pushed" reviews before the budget ran
        // out). The worker gets another go after the owner resumes.
        if self.state.revised_diff.as_deref() == Some(diff.as_str()) {
            let asked = self
                .state
                .issues
                .iter()
                .map(|issue| format!("{}: {}", issue.file, issue.note))
                .collect::<Vec<_>>()
                .join("; ");
            let message = format!(
                "the reviewer asked for the same changes twice and the diff did not change: {asked}. Nothing was attempted since; change the code or the criteria, then resume"
            );
            return self.pause(PauseReason::Stuck, Phase::Executing, message, None);
        }
        self.ask_reviewer(&prompt, &diff)
    }

    /// `Some(true)` to go on to the reviewer, `Some(false)` when a failed
    /// check sent the task back, `None` when the run paused or stopped.
    fn check_before_review(&mut self) -> Result<Option<bool>, RunError> {
        if !self.prepare_worktree()? {
            return Ok(None);
        }
        let Some(command) = self.config.run.check.clone() else {
            return Ok(Some(true));
        };
        match self.run_check(&command)? {
            Some(end) if !end.passed => {
                self.revise_after_check(end)?;
                Ok(Some(false))
            }
            Some(_) => Ok(Some(true)),
            None => Ok(None),
        }
    }

    fn ask_reviewer(&mut self, prompt: &str, diff: &str) -> Result<(), RunError> {
        let lanes = self.review_lanes();
        if lanes.is_empty() {
            let worker = self.state.lane.clone().unwrap_or_default();
            return self.pause(
                PauseReason::NoLane,
                Phase::Reviewing,
                format!("no reviewer lane on a model other than {worker}"),
                None,
            );
        }
        match self.ask(
            &lanes,
            Role::Reviewer,
            prompt,
            VERDICT_SCHEMA,
            parse_verdict,
        )? {
            Asked::Answer(verdict) => self.apply_verdict(verdict, diff),
            Asked::Pause(reason, message, until) => {
                self.pause(reason, Phase::Reviewing, message, until)
            }
            Asked::Failed(problem) => self.pause(
                PauseReason::JobFailed,
                Phase::Reviewing,
                format!("the reviewer failed twice: {problem}"),
                None,
            ),
            Asked::Stopped => Ok(()),
        }
    }

    /// The reviewer chain, minus the worker's own model when the run asks for
    /// another one (a delegated task, step 46).
    fn review_lanes(&self) -> Vec<String> {
        let reviewer = self.roles().reviewer.clone();
        if !self.config.run.review_other_model {
            return reviewer;
        }
        let Some(worker) = self.state.lane.as_deref() else {
            return reviewer;
        };
        let Some(worker_lane) = self.config.lanes.get(worker) else {
            return reviewer;
        };
        reviewer
            .into_iter()
            .filter(|name| match self.config.lanes.get(name) {
                Some(lane) => !same_model(name, lane, worker, worker_lane),
                None => true,
            })
            .collect()
    }

    /// `None` when the run has paused or failed instead.
    /// The reviewer's prompt and the fingerprint of the diff it shows;
    /// `None` when the run has paused or failed instead.
    fn review_prompt(&mut self) -> Result<Option<(String, String)>, RunError> {
        let (Some(task), Some(base)) = (self.task().cloned(), self.state.task_base.clone()) else {
            self.fail("the run has no current task to review".to_string())?;
            return Ok(None);
        };
        match self.review_changes(&base) {
            Ok((stat, diff)) => {
                let fingerprint = crate::shadow::stable_hash(format!("{stat}\n{diff}").as_bytes());
                Ok(Some((
                    prompt::reviewer_prompt(&self.state.goal, &task, &stat, &diff),
                    format!("{fingerprint:016x}"),
                )))
            }
            Err(error) => {
                self.pause(
                    PauseReason::GitError,
                    Phase::Reviewing,
                    error.to_string(),
                    None,
                )?;
                Ok(None)
            }
        }
    }

    /// The change the reviewer sees: a fixed note for a plain folder, the
    /// task diff in a repository.
    fn review_changes(&self, base: &str) -> Result<(String, String), GitError> {
        if self.tracked_branch().is_none() {
            return Ok((
                "(plain directory, no git)".to_string(),
                "(no git diff; inspect files directly in the workspace)".to_string(),
            ));
        }
        let diff = self.git.task_diff(&self.state.worktree, base)?;
        Ok((diff.stat, diff.diff))
    }

    fn apply_verdict(&mut self, verdict: Verdict, diff: &str) -> Result<(), RunError> {
        self.note(LogEntry::State(StateEvent::Verdict {
            verdict: verdict.verdict,
            summary: verdict.summary.clone(),
            issues: verdict.issues.clone(),
        }));
        match verdict.verdict {
            VerdictKind::Approve => {
                self.state.approved = true;
                self.state.revised_diff = None;
                self.state.session = None;
                self.save()?;
                self.commit()
            }
            VerdictKind::Revise => {
                self.state.revised_diff = Some(diff.to_string());
                self.revise(verdict.issues, LastEnd::Revise)
            }
        }
    }

    /// The path a `revise` verdict and a failed check share: the issues go to
    /// the next attempt on the same task.
    fn revise(&mut self, issues: Vec<Issue>, end: LastEnd) -> Result<(), RunError> {
        self.state.issues = issues;
        self.state.last_end = Some(end);
        self.set_phase(Phase::Executing);
        self.save()
    }

    fn revise_after_check(&mut self, end: CheckEnd) -> Result<(), RunError> {
        let issues = vec![Issue {
            file: "(check)".to_string(),
            note: end.note,
        }];
        self.revise(issues, LastEnd::Check)
    }

    /// The hand-over is cleared first: a failing clear stops the run before
    /// anything is committed.
    fn commit(&mut self) -> Result<(), RunError> {
        handover::clear(&self.state.worktree)?;
        let current = (
            self.task().cloned(),
            self.state.task_base.clone(),
            self.state.task_index,
        );
        let (Some(task), Some(base), Some(number)) = current else {
            return self.fail("the run has no current task to commit".to_string());
        };
        let Some(branch) = self.tracked_branch().map(str::to_string) else {
            self.state.approved = false;
            self.record_commit(&task, number, None);
            return self.next_task();
        };
        let committed = if self.state.in_place {
            self.commit_in_place(&base, &task.title)
        } else {
            self.git
                .commit_task(&self.state.worktree, &branch, &base, &task.title)
        };
        match committed {
            Err(error) => self.pause(
                PauseReason::GitError,
                Phase::Reviewing,
                error.to_string(),
                None,
            ),
            Ok(committed) => self.after_commit(&task, number, committed),
        }
    }

    /// Notes the task commit (in a repository) and moves on to the next task;
    /// the hand-over was cleared before the commit.
    fn after_commit(
        &mut self,
        task: &Task,
        number: usize,
        committed: Committed,
    ) -> Result<(), RunError> {
        let hash = match committed {
            Committed::Commit(hash) => Some(hash),
            Committed::Nothing => None,
        };
        if !self.state.branch.is_empty()
            && let Some(hash) = &hash
        {
            self.note(LogEntry::State(StateEvent::Commit {
                hash: hash.clone(),
                title: task.title.clone(),
            }));
        }
        self.state.approved = false;
        self.record_commit(task, number, hash.as_deref());
        self.next_task()
    }

    /// Adds the committed task's line to the run's earlier tasks.
    fn record_commit(&mut self, task: &Task, number: usize, committed: Option<&str>) {
        let line = handover::committed_task_line(&self.git, &self.state, number, task, committed);
        self.earlier.push(line);
    }

    fn next_task(&mut self) -> Result<(), RunError> {
        let index = self.state.task_index.unwrap_or(0);
        let total = self.plan.as_ref().map_or(0, |plan| plan.tasks.len());
        if index < total {
            return self.start_task(index + 1);
        }
        self.set_phase(Phase::Done);
        let branch = self.state.branch.clone();
        self.note(LogEntry::State(StateEvent::Done { branch }));
        self.save()?;
        self.append_memory();
        Ok(())
    }
}

/// Two lanes that would review with the worker's own model. A test-only
/// `fake` lane carries no model, so its lane name stands in for one.
pub(super) fn same_model(
    name: &str,
    lane: &config::Lane,
    worker: &str,
    worker_lane: &config::Lane,
) -> bool {
    if lane.harness == crate::config::HarnessKind::Fake
        || worker_lane.harness == crate::config::HarnessKind::Fake
    {
        return name == worker;
    }
    lane.harness == worker_lane.harness && lane.model == worker_lane.model
}
