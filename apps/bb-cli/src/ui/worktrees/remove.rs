use super::{
    Panel, WorktreeManager, confirm,
    summary::{self, WorktreeSummary},
};
use crate::{
    error::{CodedError, ErrorCode},
    store::Db,
    ui::{
        Ui,
        view::{AMBER, ERROR, Frame, MUTED, TEXT},
    },
    worktree::{self, list::WorktreeInfo, remove::RemoveResult},
};
use anyhow::{Context, Result, bail};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct RemoveState {
    wt: WorktreeInfo,
    summary: WorktreeSummary,
    delete_branch: bool,
    force_armed: bool,
    block_reason: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct DeleteBranchState {
    pub(super) branch: String,
    pub(super) force_armed: bool,
}

impl WorktreeManager {
    pub(super) fn open_remove(&mut self, active_repo: &str, initial_repo: &str) -> Result<()> {
        let wt = self
            .selected_worktree()
            .context("Select a worktree to remove")?
            .clone();
        let db = Db::open()?;
        let sum = summary::summarize_worktree(&db, &wt)
            .context("Cannot verify active reviews or fixes")?;
        let block_reason = check_remove_safeguards(&wt, active_repo, initial_repo, &sum);
        let force_armed = block_reason.is_none() && sum.is_dirty();
        self.panel = Panel::Remove(RemoveState {
            wt,
            summary: sum,
            delete_branch: false,
            force_armed,
            block_reason,
        });
        Ok(())
    }

    pub(super) fn confirm_remove(
        &mut self,
        active_repo: &str,
        initial_repo: &str,
        force: bool,
    ) -> Result<String> {
        let Panel::Remove(state) = &self.panel else {
            bail!("No removal in progress");
        };
        if force && !state.force_armed {
            bail!("Worktree has uncommitted changes · press X to force remove");
        }
        let db = Db::open()?;
        self.confirm_remove_with_db(&db, active_repo, initial_repo, force)
    }

    pub(super) fn confirm_remove_with_db(
        &mut self,
        db: &Db,
        active_repo: &str,
        initial_repo: &str,
        force: bool,
    ) -> Result<String> {
        let Panel::Remove(state) = &self.panel else {
            bail!("No removal in progress");
        };
        if force && !state.force_armed {
            bail!("Worktree has uncommitted changes · press X to force remove");
        }
        let wt_path = state.wt.path.clone();
        let delete_branch = state.delete_branch;
        let repo = self.repo.as_ref().context("No repository context")?;

        // Repeat all safeguards fresh on confirmation.
        let (_, fresh_wt, fresh_sum) = confirm::load_fresh_worktree_with_db(repo, &wt_path, db)?;
        if let Some(reason) =
            check_remove_safeguards(&fresh_wt, active_repo, initial_repo, &fresh_sum)
        {
            if let Panel::Remove(st) = &mut self.panel {
                st.summary = fresh_sum;
                st.block_reason = Some(reason.clone());
            }
            bail!("{reason}");
        }
        if fresh_sum.is_dirty() && !force {
            if let Panel::Remove(st) = &mut self.panel {
                st.summary = fresh_sum;
                st.force_armed = true;
            }
            bail!("Worktree has uncommitted changes · press X to force remove");
        }

        let (result, ok) =
            worktree::remove::remove_in(Path::new(&repo.main), &wt_path, force, delete_branch)?;
        let label = fresh_wt
            .branch
            .as_deref()
            .unwrap_or(wt_path.as_str())
            .to_owned();
        self.panel = Panel::Worktrees;
        Ok(format_remove_message(&label, &result, ok))
    }

    pub(super) fn prune(&mut self) -> Result<String> {
        let repo = self.repo.as_ref().context("No repository context")?;
        let res = worktree::remove::prune_in(repo)?;
        Ok(format_prune_message(res.pruned.len()))
    }

    pub(super) fn open_delete_branch(&mut self) -> Result<()> {
        let branch = self
            .selected_local_branch()
            .context("Select a local branch to delete")?
            .name
            .clone();
        self.panel = Panel::DeleteBranch(DeleteBranchState {
            branch,
            force_armed: false,
        });
        Ok(())
    }

    pub(super) fn confirm_delete_branch(&mut self, force: bool) -> Result<String> {
        let Panel::DeleteBranch(state) = &self.panel else {
            bail!("No branch deletion in progress");
        };
        if force && !state.force_armed {
            bail!("Branch is not fully merged · press X to force delete");
        }
        let branch = state.branch.clone();
        let repo = self.repo.as_ref().context("No repository context")?;
        match worktree::remove::delete_branch_in(Path::new(&repo.main), &branch, force) {
            Ok(()) => {
                self.panel = Panel::Worktrees;
                Ok(format!("Deleted branch {branch}"))
            }
            Err(err) => {
                if !force
                    && err
                        .downcast_ref::<CodedError>()
                        .is_some_and(|c| c.code == ErrorCode::UnmergedBranch)
                {
                    if let Panel::DeleteBranch(st) = &mut self.panel {
                        st.force_armed = true;
                    }
                    bail!("Branch is not fully merged · press X to force delete");
                }
                Err(err)
            }
        }
    }
}

fn format_remove_message(label: &str, result: &RemoveResult, ok: bool) -> String {
    let mut message = if !ok {
        let err = result
            .branch_delete_error
            .as_deref()
            .unwrap_or("branch deletion failed");
        format!("Removed {label} · branch kept ({err})")
    } else if result.branch_deleted {
        format!("Removed {label} · deleted branch")
    } else {
        format!("Removed {label}")
    };
    if let Some(err) = result.tab_close_error.as_deref() {
        message.push_str(&format!(" · could not close tab ({err})"));
    }
    message
}

fn format_prune_message(pruned: usize) -> String {
    if pruned == 0 {
        "No stale worktrees to prune".into()
    } else {
        format!("Pruned {pruned} stale worktree(s)")
    }
}

fn check_remove_safeguards(
    wt: &WorktreeInfo,
    active_repo: &str,
    initial_repo: &str,
    sum: &WorktreeSummary,
) -> Option<String> {
    if let Some(reason) = confirm::check_base_safeguards(
        wt,
        active_repo,
        initial_repo,
        sum,
        "remove",
        "Cannot remove the main checkout",
    ) {
        return Some(reason);
    }
    if let Some(reason) = sum.changes.unavailable_reason() {
        return Some(format!("Cannot verify worktree status ({reason})"));
    }
    None
}

impl Ui {
    pub(super) fn remove_action(&mut self, c: char) -> Result<bool> {
        match c {
            ' ' => {
                if let Panel::Remove(st) = &mut self.worktrees.panel
                    && st.wt.branch.is_some()
                {
                    st.delete_branch = !st.delete_branch;
                }
            }
            'X' => {
                if matches!(
                    &self.worktrees.panel,
                    Panel::Remove(st) if st.force_armed && st.block_reason.is_none()
                ) {
                    let active = self.repo().to_owned();
                    let initial = self.initial_repo.clone();
                    self.message = self.worktrees.confirm_remove(&active, &initial, true)?;
                    self.worktrees.refresh(&active)?;
                    self.worktrees.panel = Panel::Worktrees;
                }
            }
            _ => {}
        }
        Ok(false)
    }

    pub(super) fn delete_branch_action(&mut self, c: char) -> Result<bool> {
        if c == 'X'
            && matches!(
                &self.worktrees.panel,
                Panel::DeleteBranch(st) if st.force_armed
            )
        {
            let active = self.repo().to_owned();
            self.message = self.worktrees.confirm_delete_branch(true)?;
            self.worktrees.refresh(&active)?;
            self.worktrees.panel = Panel::Worktrees;
        }
        Ok(false)
    }
}

pub(super) fn draw_delete_branch(f: &mut Frame, st: &DeleteBranchState) -> &'static str {
    let w = f.w;
    f.dialog_title("Delete local branch?", ERROR);

    if 4 < f.h.saturating_sub(3) {
        f.line(2, 4, 12, "Branch", MUTED, None);
        f.line_ellipsis(15, 4, w.saturating_sub(17), &st.branch, TEXT, None);
    }

    if st.force_armed {
        if 6 < f.h.saturating_sub(2) {
            f.line_ellipsis(
                2,
                6,
                w.saturating_sub(4),
                "Branch is not fully merged · press X to force delete",
                AMBER,
                None,
            );
        }
        return "X force delete · Esc cancel";
    }

    "Enter delete · Esc cancel"
}

pub(super) fn draw(f: &mut Frame, st: &RemoveState) -> &'static str {
    f.dialog_title("Remove worktree?", ERROR);

    let branch = st.wt.branch.as_deref().unwrap_or("(detached)").to_owned();
    confirm::draw_worktree_summary(f, "Branch", branch, &st.wt, &st.summary);
    confirm::draw_branch_toggle(
        f,
        &st.wt,
        st.delete_branch,
        "Delete branch if merged (Space)",
    );

    let warn_y = 12;
    if warn_y < f.h.saturating_sub(2) {
        if let Some(reason) = &st.block_reason {
            f.line_ellipsis(2, warn_y, f.w.saturating_sub(4), reason, ERROR, None);
            return "Esc cancel";
        }
        if st.force_armed || st.summary.is_dirty() {
            f.line_ellipsis(
                2,
                warn_y,
                f.w.saturating_sub(4),
                "This worktree has uncommitted changes · press X to force remove",
                AMBER,
                None,
            );
            return "Space toggle branch · X force remove · Esc cancel";
        }
    }

    "Space toggle branch · Enter remove · Esc cancel"
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample_wt;
    use super::*;
    use crate::{
        store::ReviewSummary,
        ui::worktrees::summary::{GitChanges, Metric},
    };

    #[test]
    fn remove_safeguards_block_main_active_initial_locked_stale_and_running() {
        let clean = WorktreeSummary::default();
        let main_wt = sample_wt("/repo", Some("main"), true);
        assert!(check_remove_safeguards(&main_wt, "/wt-a", "/wt-b", &clean).is_some());

        let wt = sample_wt("/wt-a", Some("feat/a"), false);
        assert!(check_remove_safeguards(&wt, "/wt-a", "/repo", &clean).is_some());
        assert!(check_remove_safeguards(&wt, "/repo", "/wt-a", &clean).is_some());
        assert!(check_remove_safeguards(&wt, "/repo", "/repo", &clean).is_none());

        let mut locked = wt.clone();
        locked.locked = true;
        assert!(check_remove_safeguards(&locked, "/repo", "/repo", &clean).is_some());

        let mut stale = wt.clone();
        stale.prunable = true;
        assert!(check_remove_safeguards(&stale, "/repo", "/repo", &clean).is_some());

        let running = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                running_jobs: 1,
                ..ReviewSummary::default()
            }),
            ..WorktreeSummary::default()
        };
        assert!(check_remove_safeguards(&wt, "/repo", "/repo", &running).is_some());

        let fixing = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                active_fixes: 1,
                ..ReviewSummary::default()
            }),
            ..WorktreeSummary::default()
        };
        assert!(check_remove_safeguards(&wt, "/repo", "/repo", &fixing).is_some());
    }

    #[test]
    fn space_toggles_delete_branch_only_when_branch_exists() {
        let mut ui = Ui::default();
        ui.worktrees.panel = Panel::Remove(RemoveState {
            wt: sample_wt("/wt/a", Some("feat/a"), false),
            summary: WorktreeSummary::default(),
            delete_branch: false,
            force_armed: false,
            block_reason: None,
        });
        ui.remove_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(st) if st.delete_branch
        ));
        ui.remove_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(st) if !st.delete_branch
        ));

        // Detached HEAD: Space must not enable delete_branch.
        if let Panel::Remove(st) = &mut ui.worktrees.panel {
            st.wt.branch = None;
        }
        ui.remove_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(st) if !st.delete_branch
        ));
    }

    #[test]
    fn format_remove_and_prune_messages_cover_all_outcomes() {
        let base = RemoveResult {
            path: "/wt/a".into(),
            branch: Some("feat/a".into()),
            removed: true,
            branch_deleted: false,
            branch_delete_error: None,
            tab_close_error: None,
        };
        assert_eq!(
            format_remove_message("feat/a", &base, true),
            "Removed feat/a"
        );
        assert_eq!(
            format_remove_message(
                "feat/a",
                &RemoveResult {
                    branch_deleted: true,
                    ..base.clone()
                },
                true
            ),
            "Removed feat/a · deleted branch"
        );
        assert_eq!(
            format_remove_message(
                "feat/a",
                &RemoveResult {
                    branch_delete_error: Some("not merged".into()),
                    tab_close_error: Some("no tty".into()),
                    ..base
                },
                false
            ),
            "Removed feat/a · branch kept (not merged) · could not close tab (no tty)"
        );
        assert_eq!(format_prune_message(0), "No stale worktrees to prune");
        assert_eq!(format_prune_message(2), "Pruned 2 stale worktree(s)");
    }

    #[test]
    fn draw_remove_prompts_force_for_dirty_worktree_and_cancel_when_blocked() {
        let mut st = RemoveState {
            wt: sample_wt("/wt/a", Some("feat/a"), false),
            summary: WorktreeSummary {
                changes: Metric::Available(GitChanges {
                    modified: 1,
                    ..GitChanges::default()
                }),
                ..WorktreeSummary::default()
            },
            delete_branch: false,
            force_armed: false,
            block_reason: None,
        };
        let mut frame = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        assert_eq!(
            draw(&mut frame, &st),
            "Space toggle branch · X force remove · Esc cancel"
        );
        assert!(
            frame
                .render_text()
                .contains("Removal deletes local reviews, findings and notes.")
        );

        st.block_reason = Some("Worktree is locked".into());
        assert_eq!(draw(&mut frame, &st), "Esc cancel");
    }

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "init\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "initial"]);
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        let out = std::process::Command::new("git")
            .current_dir(repo)
            .args(["branch", "--list", branch])
            .output()
            .unwrap();
        assert!(out.status.success());
        !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    }

    #[test]
    fn delete_branch_x_requires_force_armed_before_force_deleting_unmerged_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        // Create an unmerged branch with a unique commit.
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["checkout", "-b", "feat/unmerged"]);
        std::fs::write(repo.join("unmerged.txt"), "wip\n").unwrap();
        run(&["add", "unmerged.txt"]);
        run(&["commit", "-m", "unmerged commit"]);
        run(&["checkout", "main"]);

        let repo_str = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        let mut ui = Ui {
            active_repo: repo_str.clone(),
            initial_repo: repo_str.clone(),
            ..Ui::default()
        };
        ui.worktrees.refresh(&repo_str).unwrap();
        ui.worktrees.panel = Panel::DeleteBranch(DeleteBranchState {
            branch: "feat/unmerged".into(),
            force_armed: false,
        });

        // Pressing X before force is armed must NOT delete the unmerged branch.
        ui.delete_branch_action('X').unwrap();
        assert!(
            branch_exists(&repo, "feat/unmerged"),
            "X bypassed force_armed and deleted unmerged branch"
        );
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::DeleteBranch(st) if !st.force_armed
        ));

        // Direct confirm_delete_branch(true) before force is armed must also refuse.
        assert!(ui.worktrees.confirm_delete_branch(true).is_err());
        assert!(branch_exists(&repo, "feat/unmerged"));

        // Safe delete fails with UnmergedBranch and arms force_armed.
        let err = ui.worktrees.confirm_delete_branch(false).unwrap_err();
        assert!(err.to_string().contains("not fully merged"), "{err}");
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::DeleteBranch(st) if st.force_armed
        ));

        // Now pressing X force-deletes the branch.
        ui.delete_branch_action('X').unwrap();
        assert!(!branch_exists(&repo, "feat/unmerged"));
        assert!(matches!(&ui.worktrees.panel, Panel::Worktrees));
    }

    #[test]
    fn remove_worktree_x_requires_force_armed_when_dirty_after_open() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let wt = tmp.path().join("wt-clean");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        let status = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "add", "-b", "feat/clean", wt.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success());

        let repo_str = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        let wt_str = wt.canonicalize().unwrap().to_string_lossy().into_owned();
        let db = Db::open_at(&repo).unwrap();
        let mut ui = Ui {
            active_repo: repo_str.clone(),
            initial_repo: repo_str.clone(),
            ..Ui::default()
        };
        ui.worktrees.refresh(&repo_str).unwrap();
        ui.worktrees.panel = Panel::Remove(RemoveState {
            wt: sample_wt(&wt_str, Some("feat/clean"), false),
            summary: WorktreeSummary::default(),
            delete_branch: false,
            force_armed: false,
            block_reason: None,
        });

        // Worktree becomes dirty after the Remove dialog was opened.
        std::fs::write(wt.join("unsaved.txt"), "important\n").unwrap();

        // Pressing X while force_armed is false must NOT force-remove the worktree.
        ui.remove_action('X').unwrap();
        assert!(
            wt.exists(),
            "X bypassed force_armed and destroyed dirty worktree"
        );
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(st) if !st.force_armed
        ));

        // Direct force confirmation before force is armed must also refuse.
        assert!(
            ui.worktrees
                .confirm_remove_with_db(&db, &repo_str, &repo_str, true)
                .is_err()
        );
        assert!(wt.exists());

        // Safe Enter check detects uncommitted changes and arms force_armed.
        let err = ui
            .worktrees
            .confirm_remove_with_db(&db, &repo_str, &repo_str, false)
            .unwrap_err();
        assert!(err.to_string().contains("uncommitted changes"), "{err}");
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(st) if st.force_armed
        ));

        // Once force_armed is true, force removal succeeds.
        ui.worktrees
            .confirm_remove_with_db(&db, &repo_str, &repo_str, true)
            .unwrap();
        assert!(!wt.exists());
        assert!(matches!(&ui.worktrees.panel, Panel::Worktrees));
    }

    #[test]
    fn remove_blocks_and_never_arms_force_when_git_status_is_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let wt = tmp.path().join("wt-corrupt");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        let status = std::process::Command::new("git")
            .current_dir(&repo)
            .args([
                "worktree",
                "add",
                "-b",
                "feat/corrupt",
                wt.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());

        let wt_info = sample_wt(
            &wt.canonicalize().unwrap().to_string_lossy(),
            Some("feat/corrupt"),
            false,
        );
        let unavail_sum = WorktreeSummary {
            changes: Metric::Unavailable("corrupt index".into()),
            ..WorktreeSummary::default()
        };
        let block = check_remove_safeguards(&wt_info, "/repo", "/repo", &unavail_sum);
        assert!(
            block.as_deref().is_some_and(
                |m| m.contains("Cannot verify worktree status") && m.contains("corrupt index")
            ),
            "{block:?}"
        );

        // Rendering blocks with Esc cancel and never shows the dirty-worktree X prompt.
        let st = RemoveState {
            wt: wt_info.clone(),
            summary: unavail_sum,
            delete_branch: false,
            force_armed: false,
            block_reason: block,
        };
        let mut frame = Frame {
            w: 100,
            h: 20,
            ..Frame::default()
        };
        assert_eq!(draw(&mut frame, &st), "Esc cancel");
        let rendered = frame.render_text();
        assert!(
            rendered.contains("Cannot verify worktree status"),
            "{rendered}"
        );
        assert!(!rendered.contains("uncommitted changes"), "{rendered}");

        // Corrupt the linked worktree's index file after opening Remove dialog -> confirmation
        // blocks, never arms force_armed, and keeps the worktree intact.
        let repo_str = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        let wt_gitdir = repo.join(".git/worktrees/wt-corrupt");
        let db = Db::open_at(&repo).unwrap();
        let mut ui = Ui {
            active_repo: repo_str.clone(),
            initial_repo: repo_str.clone(),
            ..Ui::default()
        };
        ui.worktrees.refresh(&repo_str).unwrap();
        ui.worktrees.panel = Panel::Remove(RemoveState {
            wt: wt_info,
            summary: WorktreeSummary::default(),
            delete_branch: false,
            force_armed: false,
            block_reason: None,
        });

        std::fs::write(wt_gitdir.join("index"), b"not-a-valid-git-index").unwrap();
        let err = ui
            .worktrees
            .confirm_remove_with_db(&db, &repo_str, &repo_str, false)
            .unwrap_err();
        assert!(
            err.to_string().contains("Cannot verify worktree status"),
            "{err}"
        );
        assert!(wt.exists());
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Remove(s) if !s.force_armed && s.block_reason.is_some()
        ));
        // Pressing X must do nothing while blocked.
        ui.remove_action('X').unwrap();
        assert!(wt.exists());
    }
}
