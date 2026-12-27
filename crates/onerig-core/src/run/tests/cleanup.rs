//! `onerig clean` on the worktrees that runs leave behind.

use super::*;
use crate::cleanup::{Leftover, leftovers, remove};

impl Fixture {
    /// A finished run with a worktree of its own, as a real one leaves it.
    fn finished(&self, run_id: &str) -> State {
        let folder = worktree_path(&self.data, &self.main, run_id);
        let branch = format!("onerig/{run_id}");
        self.git.ensure_excluded(&self.main).unwrap();
        self.git
            .create_run_worktree(&self.main, &folder, &branch, "HEAD")
            .unwrap();
        RunDir::create(&self.main, run_id).unwrap();
        let mut state = new_state(run_id, "goal", 1, self.main.clone(), folder, branch);
        state.phase = Phase::Done;
        self.save(&state);
        state
    }

    fn save(&self, state: &State) {
        RunDir::open(&self.main, &state.run_id)
            .unwrap()
            .write_state(state)
            .unwrap();
    }

    fn left(&self) -> Vec<Leftover> {
        leftovers(&self.git, &self.main, &self.main).unwrap()
    }

    /// Why the worktree of `state` stays.
    fn kept(&self, state: &State) -> Option<String> {
        let mut left = self.left();
        left.retain(|leftover| leftover.run_id == state.run_id);
        left.remove(0).kept
    }
}

#[test]
fn a_finished_runs_worktree_goes_and_its_branch_stays() {
    let f = fixture(
        r#"["w1"]"#,
        1,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    let run = f.start().state;
    assert!(f.kept(&run).unwrap().starts_with("the latest run"));
    let newer = f.finished("20990101-000000-0002");
    // What `on_create` or a build leaves is ignored by git and goes too.
    std::fs::write(run.worktree.join(".gitignore"), "built/\n").unwrap();
    f.git.must(&run.worktree, &["add", ".gitignore"]);
    f.git.must(&run.worktree, &["commit", "-q", "-m", "ignore"]);
    std::fs::create_dir(run.worktree.join("built")).unwrap();
    std::fs::write(run.worktree.join("built/app"), "x").unwrap();

    let left = f.left();

    assert_eq!(
        left.iter()
            .map(|leftover| (leftover.run_id.as_str(), leftover.kept.is_some()))
            .collect::<Vec<_>>(),
        [(newer.run_id.as_str(), true), (run.run_id.as_str(), false)]
    );
    remove(&f.git, &f.main, &left[1]).unwrap();
    assert!(!run.worktree.exists());
    assert_eq!(f.subjects(&run.branch), ["Task 1", "ignore"]);
    assert_eq!(f.left().len(), 1);
}

#[test]
fn a_worktree_with_work_that_is_not_on_a_branch_stays() {
    let f = fixture(r#"["w1"]"#, 1, vec![]);
    let run = f.finished("20260101-000000-0001");
    f.finished("20260101-000000-0002");
    assert_eq!(f.kept(&run), None);
    // Git's own check would miss the file with this setting.
    f.git
        .must(&f.main, &["config", "status.showUntrackedFiles", "no"]);
    let before = f.left().remove(1);

    std::fs::write(run.worktree.join("notes.txt"), "mine\n").unwrap();
    assert_eq!(
        f.kept(&run).as_deref(),
        Some("uncommitted or untracked files")
    );
    remove(&f.git, &f.main, &before).unwrap_err();
    assert!(run.worktree.join("notes.txt").exists());

    f.git.must(&run.worktree, &["add", "notes.txt"]);
    f.git.must(&run.worktree, &["checkout", "-q", "--detach"]);
    f.git.must(&run.worktree, &["commit", "-q", "-m", "loose"]);
    assert!(f.kept(&run).unwrap().contains("on no branch"));
}

#[test]
fn a_worktree_that_someone_still_needs_stays() {
    let f = fixture(r#"["w1"]"#, 1, vec![]);
    let mut run = f.finished("20260101-000000-0001");
    let mut later = f.finished("20260101-000000-0002");
    f.finished("20260101-000000-0003");

    let lock = Lock::acquire_file(f.git.checkout_lock(&run.worktree).unwrap()).unwrap();
    assert_eq!(f.kept(&run).as_deref(), Some("another onerig is using it"));
    drop(lock);
    let lock = Lock::acquire(&RunDir::open(&f.main, &run.run_id).unwrap()).unwrap();
    assert_eq!(f.kept(&run).as_deref(), Some("another onerig is using it"));
    drop(lock);

    let inside = run.worktree.join("src");
    std::fs::create_dir(&inside).unwrap();
    let inside = leftovers(&f.git, &f.main, &inside).unwrap();
    assert_eq!(inside[2].kept.as_deref(), Some("you are in it"));

    later.in_place = true;
    later.worktree = run.worktree.clone();
    later.phase = Phase::Paused;
    f.save(&later);
    assert_eq!(
        f.kept(&run).as_deref(),
        Some("run 20260101-000000-0002 works there and is not finished")
    );
    later.phase = Phase::Failed;
    f.save(&later);
    assert_eq!(f.kept(&run), None);

    run.phase = Phase::Paused;
    f.save(&run);
    assert_eq!(f.kept(&run).as_deref(), Some("the run is not finished"));
}

#[test]
fn runs_in_the_checkout_or_a_plain_folder_have_nothing_to_clean() {
    let f = fixture(r#"["w1"]"#, 1, vec![]);
    for (run_id, in_place, branch) in [
        ("20260101-000000-0001", true, "main"),
        ("20260101-000000-0002", false, ""),
    ] {
        RunDir::create(&f.main, run_id).unwrap();
        let (repo, folder) = (f.main.clone(), f.main.clone());
        let mut state = new_state(run_id, "goal", 1, repo, folder, branch.to_string());
        state.phase = Phase::Done;
        state.in_place = in_place;
        f.save(&state);
    }

    assert_eq!(f.left(), []);
}
