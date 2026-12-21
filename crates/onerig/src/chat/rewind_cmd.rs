//! `/rewind`: taking a run back to before an earlier task, with a preview the
//! owner confirms (rewind design section 4, the owner's answers of
//! 2026-12-14: preview then `yes`, a dirty worktree refused without `--force`,
//! the memory entry left alone, the run left paused at the task).

use onerig_core::quota::now_ms;
use onerig_core::rewind::{self, RewindPlan};
use onerig_core::store::{self, Phase};
use onerig_core::worktree::Git;

use super::Tab;
use super::state::Chat;

/// How many dropped commits the preview names before it counts the rest.
const NAMED: usize = 5;

pub(super) fn rewind(tab: &mut Tab, task: Option<usize>, confirm: bool, force: bool) {
    if tab.chat.is_busy() {
        tab.chat
            .push_system("busy: stop this tab's work before rewinding it");
        return;
    }
    let repo = tab.folder().repo;
    let state = match store::latest_run(&repo) {
        Ok(Some(state)) => state,
        Ok(None) => {
            tab.chat
                .push_system("no run in this folder yet, so nothing to rewind");
            return;
        }
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot read the latest run: {error}"));
            return;
        }
    };
    if !matches!(state.phase, Phase::Paused | Phase::Done) {
        tab.chat.push_system(&format!(
            "the run is not paused (phase {}); /stop it first",
            phase_name(state.phase)
        ));
        return;
    }
    let git = Git::new();
    let plan = match rewind::plan(&git, &repo, &state, task) {
        Ok(plan) => plan,
        Err(error) => {
            tab.chat.push_system(&format!("cannot rewind: {error}"));
            return;
        }
    };
    if !confirm {
        preview(&mut tab.chat, &state, &plan);
        return;
    }
    match rewind::apply(&git, &repo, &state, &plan, force, now_ms()) {
        Ok(_) => {
            tab.chat.push_lines([
                format!(
                    "onerig  rewound to task {}: the branch is at {}",
                    plan.task,
                    short(&plan.target)
                ),
                format!(
                    "onerig  the run is paused (rewound); /go continues at task {}",
                    plan.task
                ),
                "onerig  the dropped commits stay in the branch's reflog".to_string(),
            ]);
            // The panel's task marks belong to the run the owner just undid.
            tab.chat.active_run = None;
        }
        Err(error) => tab.chat.push_system(&format!("cannot rewind: {error}")),
    }
}

/// What a rewind would do, and the line that performs it.
fn preview(chat: &mut Chat, state: &store::State, plan: &RewindPlan) {
    let titled = |(hash, title): &(String, String)| format!("{} ({title})", short(hash));
    let mut named: Vec<String> = plan.dropped.iter().take(NAMED).map(titled).collect();
    if plan.dropped.len() > NAMED {
        named.push(format!("and {} more", plan.dropped.len() - NAMED));
    }
    let mut lines = vec![format!(
        "onerig  rewind {} to task {}: the branch and worktree go to {}",
        state.run_id,
        plan.task,
        short(&plan.target)
    )];
    lines.push(match named.is_empty() {
        true => "onerig  no commit to drop: the task in the worktree is discarded".to_string(),
        false => format!(
            "onerig  drops {} commit(s): {}",
            plan.dropped.len(),
            named.join(", ")
        ),
    });
    lines.push(match plan.dirty.is_empty() {
        true => "onerig  worktree: clean".to_string(),
        false => format!(
            "onerig  worktree: {} change(s) would be lost: {}",
            plan.dirty.len(),
            plan.dirty
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ),
    });
    if plan.memory_entry {
        lines.push(
            "onerig  memory: this run's entry names the commits being dropped; it stays (yours to edit with /memory edit)"
                .to_string(),
        );
    }
    let mut perform = format!("onerig  run /rewind {} yes", plan.task);
    if !plan.dirty.is_empty() {
        perform.push_str(" --force");
    }
    perform.push_str(" to do it");
    lines.push(perform);
    chat.push_lines(lines);
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

/// The phase as the screen's own lines name it.
fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Planning => "planning",
        Phase::Executing => "executing",
        Phase::Reviewing => "reviewing",
        Phase::Paused => "paused",
        Phase::Done => "done",
        Phase::Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::session::SessionDir;

    fn tab(case: &crate::chat::test_support::Fixture) -> Tab {
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        Tab::new(&case.base, session, false).unwrap()
    }

    #[test]
    fn the_preview_names_the_task_the_commits_and_the_line_that_does_it() {
        let case = crate::chat::test_support::fixture(vec![]);
        let mut tab = tab(&case);
        let state = onerig_core::store::State {
            v: onerig_core::store::STATE_VERSION,
            run_id: "r1".into(),
            goal: "goal".into(),
            updated_at: 1,
            repo: case.base.main_repo.clone(),
            worktree: case.base.main_repo.clone(),
            branch: "onerig/r1".into(),
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase: Phase::Paused,
            paused: None,
            task_index: Some(3),
            task_base: None,
            task_head: None,
            attempt: None,
            attempts_used: 0,
            lane: None,
            unknown_streak: 0,
            skipped: vec![],
            last_end: None,
            approved: false,
            issues: vec![],
            revised_diff: None,
            last_output_tail: String::new(),
            last_steps: vec![],
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: Default::default(),
            usage: Default::default(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
        };
        let plan = RewindPlan {
            task: 2,
            target: "1234567890abcdef".into(),
            dropped: vec![
                ("aaaa1111".into(), "task 3".into()),
                ("bbbb2222".into(), "task 2".into()),
            ],
            dirty: vec![" M src/a.rs".into()],
            memory_entry: true,
        };

        preview(&mut tab.chat, &state, &plan);

        let text = tab.chat.lines.join("\n");
        assert!(text.contains("rewind r1 to task 2"), "{text}");
        assert!(
            text.contains("the branch and worktree go to 1234567"),
            "{text}"
        );
        assert!(
            text.contains("drops 2 commit(s): aaaa111 (task 3), bbbb222 (task 2)"),
            "{text}"
        );
        assert!(text.contains("1 change(s) would be lost"), "{text}");
        assert!(text.contains("memory: this run's entry"), "{text}");
        assert!(
            text.contains("run /rewind 2 yes --force to do it"),
            "a dirty worktree needs the flag: {text}"
        );
    }

    #[test]
    fn a_folder_without_a_run_says_so_before_anything_is_touched() {
        let case = crate::chat::test_support::fixture(vec![]);
        let mut tab = tab(&case);

        rewind(&mut tab, Some(2), true, true);

        let said = tab.chat.lines.last().unwrap();
        assert!(said.contains("no run in this folder yet"), "{said}");
    }

    #[test]
    fn a_busy_tab_refuses_before_reading_anything() {
        let case = crate::chat::test_support::fixture(vec![]);
        let mut tab = tab(&case);
        tab.chat.main_busy = Some("run".into());

        rewind(&mut tab, None, false, false);

        let said = tab.chat.lines.last().unwrap();
        assert!(said.contains("busy: stop this tab's work"), "{said}");
    }
}
