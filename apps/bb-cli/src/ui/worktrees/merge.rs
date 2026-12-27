use super::{
    Panel, WorktreeManager, confirm,
    summary::{self, WorktreeSummary},
};
use crate::{
    store::Db,
    ui::{
        Ui,
        view::{BLUE, ERROR, Frame},
    },
    worktree::{self, RepoContext, list::WorktreeInfo, merge::MergeResult},
};
use anyhow::{Context, Result, bail};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct MergeState {
    wt: WorktreeInfo,
    target_branch: Option<String>,
    pr: Option<worktree::merge::github::PullRequest>,
    summary: WorktreeSummary,
    delete_branch: bool,
    block_reason: Option<String>,
}

impl WorktreeManager {
    pub(super) fn open_merge(&mut self, active_repo: &str, initial_repo: &str) -> Result<()> {
        let wt = self
            .selected_worktree()
            .context("Select a worktree to merge")?
            .clone();
        let repo = self.repo.as_ref().context("No repository context")?;
        let db = Db::open()?;
        let sum = summary::summarize_worktree(&db, &wt)
            .context("Cannot verify active reviews or fixes")?;
        let target_branch = worktree::merge::resolve_main_branch(Path::new(&repo.main)).ok();
        let block_reason =
            check_merge_safeguards(&wt, active_repo, initial_repo, &sum, repo, &self.worktrees);
        let pr = match (&wt.branch, &wt.head, &target_branch) {
            (Some(branch), Some(head), Some(base)) if block_reason.is_none() => {
                worktree::merge::github::lookup(Path::new(&repo.main), branch, head, base)?
            }
            _ => None,
        };
        self.panel = Panel::Merge(MergeState {
            pr,
            wt,
            target_branch,
            summary: sum,
            delete_branch: true,
            block_reason,
        });
        Ok(())
    }

    pub(super) fn confirm_merge(
        &mut self,
        active_repo: &str,
        initial_repo: &str,
    ) -> Result<String> {
        let Panel::Merge(state) = &self.panel else {
            bail!("No merge in progress");
        };
        if let Some(reason) = &state.block_reason {
            bail!("{reason}");
        }
        let wt_path = state.wt.path.clone();
        let delete_branch = state.delete_branch;
        let repo = self.repo.as_ref().context("No repository context")?;

        // Repeat all safeguards fresh on confirmation.
        let (worktrees, fresh_wt, fresh_sum) = confirm::load_fresh_worktree(repo, &wt_path)?;
        let target_branch = worktree::merge::resolve_main_branch(Path::new(&repo.main)).ok();
        if let Some(reason) = check_merge_safeguards(
            &fresh_wt,
            active_repo,
            initial_repo,
            &fresh_sum,
            repo,
            &worktrees,
        ) {
            if let Panel::Merge(st) = &mut self.panel {
                st.target_branch = target_branch;
                st.summary = fresh_sum;
                st.block_reason = Some(reason.clone());
            }
            bail!("{reason}");
        }

        if fresh_wt.branch != state.wt.branch
            || fresh_wt.head != state.wt.head
            || state.target_branch != target_branch
        {
            bail!("Worktree or target changed. Reopen the merge dialog");
        }
        let (result, ok) = worktree::merge::merge_confirmed(
            Path::new(&repo.main),
            Some(&wt_path),
            !delete_branch,
            Some(&state.pr),
        )?;
        let branch = fresh_wt
            .branch
            .as_deref()
            .unwrap_or(wt_path.as_str())
            .to_owned();
        let target = if !result.target_branch.is_empty() {
            result.target_branch.clone()
        } else {
            target_branch.unwrap_or_else(|| "main".into())
        };
        self.panel = Panel::Worktrees;
        Ok(format_merge_message(&branch, &target, &result, ok))
    }
}

fn format_merge_message(branch: &str, target: &str, result: &MergeResult, ok: bool) -> String {
    let mut message = if let Some(number) = result.pr_number {
        format!("Merged GitHub PR #{number} into {target}")
    } else if result.already_up_to_date {
        format!("Merged {branch} (already in {target})")
    } else {
        format!("Merged {branch} into {target}")
    };
    if result.removed {
        if !ok {
            let err = result
                .branch_delete_error
                .as_deref()
                .unwrap_or("branch deletion failed");
            message.push_str(&format!(" · removed worktree · branch kept ({err})"));
        } else if result.branch_deleted {
            message.push_str(" · removed & deleted branch");
        } else {
            message.push_str(" · removed worktree");
        }
    } else if let Some(err) = result.remove_error.as_deref() {
        message.push_str(&format!(" · could not remove worktree ({err})"));
    }
    if let Some(err) = result.tab_close_error.as_deref() {
        message.push_str(&format!(" · could not close tab ({err})"));
    }
    message
}

fn check_worktree_merge_safeguards(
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
        "merge",
        "Cannot merge the main checkout into itself",
    ) {
        return Some(reason);
    }
    if wt.branch.is_none() {
        return Some("Cannot merge a detached worktree without a branch".into());
    }
    if let Some(reason) = sum.changes.unavailable_reason() {
        return Some(format!("Cannot verify worktree status ({reason})"));
    }
    if sum.is_dirty() {
        return Some("Worktree has uncommitted changes · commit or discard them first".into());
    }
    None
}

fn check_merge_safeguards(
    wt: &WorktreeInfo,
    active_repo: &str,
    initial_repo: &str,
    sum: &WorktreeSummary,
    repo: &RepoContext,
    worktrees: &[WorktreeInfo],
) -> Option<String> {
    if let Some(reason) = check_worktree_merge_safeguards(wt, active_repo, initial_repo, sum) {
        return Some(reason);
    }
    match worktree::merge::check_main_checkout(repo, worktrees) {
        Ok(main_branch) => {
            if wt.branch.as_deref() == Some(main_branch.as_str()) {
                return Some(format!("Worktree is already on '{main_branch}'"));
            }
            None
        }
        Err(err) => Some(err.to_string()),
    }
}

impl Ui {
    pub(super) fn merge_action(&mut self, c: char) -> Result<bool> {
        match c {
            ' ' => {
                if let Panel::Merge(st) = &mut self.worktrees.panel
                    && st.wt.branch.is_some()
                {
                    st.delete_branch = !st.delete_branch;
                }
            }
            'Y' => {
                let active = self.repo().to_owned();
                let initial = self.initial_repo.clone();
                self.message = self.worktrees.confirm_merge(&active, &initial)?;
                self.worktrees.refresh(&active)?;
                self.refresh();
                self.worktrees.panel = Panel::Worktrees;
            }
            _ => {}
        }
        Ok(false)
    }
}

pub(super) fn draw(f: &mut Frame, st: &MergeState) -> &'static str {
    f.dialog_title("Merge worktree?", BLUE);

    let branch = st.wt.branch.as_deref().unwrap_or("(detached)");
    let merge_route = match st.target_branch.as_deref() {
        Some(target) => format!(
            "{branch} → {target}{}",
            st.pr
                .as_ref()
                .map(|pr| format!(" via GitHub PR #{}", pr.number))
                .unwrap_or_default()
        ),
        None => branch.to_owned(),
    };
    confirm::draw_worktree_summary(f, "Merge", merge_route, &st.wt, &st.summary);
    confirm::draw_branch_toggle(
        f,
        &st.wt,
        st.delete_branch,
        "Delete branch after merge (Space)",
    );

    let warn_y = 12;
    if warn_y < f.h.saturating_sub(2)
        && let Some(reason) = &st.block_reason
    {
        f.line_ellipsis(2, warn_y, f.w.saturating_sub(4), reason, ERROR, None);
        return "Esc cancel";
    }

    "Space toggle branch · Y merge & remove · Esc cancel"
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
    fn merge_safeguards_block_main_active_initial_locked_stale_detached_dirty_and_running() {
        let clean = WorktreeSummary::default();
        let main_wt = sample_wt("/repo", Some("main"), true);
        assert!(check_worktree_merge_safeguards(&main_wt, "/wt-a", "/wt-b", &clean).is_some());

        let wt = sample_wt("/wt-a", Some("feat/a"), false);
        assert!(check_worktree_merge_safeguards(&wt, "/wt-a", "/repo", &clean).is_some());
        assert!(check_worktree_merge_safeguards(&wt, "/repo", "/wt-a", &clean).is_some());
        assert!(check_worktree_merge_safeguards(&wt, "/repo", "/repo", &clean).is_none());

        let mut locked = wt.clone();
        locked.locked = true;
        assert!(check_worktree_merge_safeguards(&locked, "/repo", "/repo", &clean).is_some());

        let mut stale = wt.clone();
        stale.prunable = true;
        assert!(check_worktree_merge_safeguards(&stale, "/repo", "/repo", &clean).is_some());

        let detached = sample_wt("/wt-a", None, false);
        assert!(check_worktree_merge_safeguards(&detached, "/repo", "/repo", &clean).is_some());

        let dirty = WorktreeSummary {
            changes: Metric::Available(GitChanges {
                modified: 1,
                ..GitChanges::default()
            }),
            ..WorktreeSummary::default()
        };
        assert!(check_worktree_merge_safeguards(&wt, "/repo", "/repo", &dirty).is_some());

        let unavail = WorktreeSummary {
            changes: Metric::Unavailable("git status failed".into()),
            ..WorktreeSummary::default()
        };
        assert!(check_worktree_merge_safeguards(&wt, "/repo", "/repo", &unavail).is_some());

        let running = WorktreeSummary {
            review: Metric::Available(ReviewSummary {
                running_jobs: 1,
                ..ReviewSummary::default()
            }),
            ..WorktreeSummary::default()
        };
        assert!(check_worktree_merge_safeguards(&wt, "/repo", "/repo", &running).is_some());
    }

    #[test]
    fn space_toggles_delete_branch_only_when_branch_exists() {
        let mut ui = Ui::default();
        ui.worktrees.panel = Panel::Merge(MergeState {
            wt: sample_wt("/wt/a", Some("feat/a"), false),
            pr: None,
            target_branch: Some("main".into()),
            summary: WorktreeSummary::default(),
            delete_branch: true,
            block_reason: None,
        });
        ui.merge_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Merge(st) if !st.delete_branch
        ));
        ui.merge_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Merge(st) if st.delete_branch
        ));

        if let Panel::Merge(st) = &mut ui.worktrees.panel {
            st.wt.branch = None;
            st.delete_branch = false;
        }
        ui.merge_action(' ').unwrap();
        assert!(matches!(
            &ui.worktrees.panel,
            Panel::Merge(st) if !st.delete_branch
        ));
    }

    #[test]
    fn format_merge_message_covers_all_outcomes() {
        let base = MergeResult {
            path: "/wt/a".into(),
            branch: "feat/a".into(),
            target_branch: "main".into(),
            target_path: "/repo".into(),
            merged: true,
            pr_number: None,
            already_up_to_date: false,
            fast_forward: false,
            head: "abc".into(),
            removed: true,
            branch_deleted: true,
            remove_error: None,
            branch_delete_error: None,
            tab_close_error: None,
        };
        assert_eq!(
            format_merge_message("feat/a", "main", &base, true),
            "Merged feat/a into main · removed & deleted branch"
        );
        assert_eq!(
            format_merge_message(
                "feat/a",
                "main",
                &MergeResult {
                    already_up_to_date: true,
                    branch_deleted: false,
                    ..base.clone()
                },
                true
            ),
            "Merged feat/a (already in main) · removed worktree"
        );
        assert_eq!(
            format_merge_message(
                "feat/a",
                "main",
                &MergeResult {
                    removed: false,
                    branch_deleted: false,
                    remove_error: Some("busy".into()),
                    tab_close_error: Some("no tty".into()),
                    ..base
                },
                false
            ),
            "Merged feat/a into main · could not remove worktree (busy) · could not close tab (no tty)"
        );
    }

    #[test]
    fn draw_merge_shows_route_and_cancel_when_blocked() {
        let mut st = MergeState {
            wt: sample_wt("/wt/a", Some("feat/a"), false),
            pr: None,
            target_branch: Some("main".into()),
            summary: WorktreeSummary::default(),
            delete_branch: true,
            block_reason: None,
        };
        let mut frame = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        assert_eq!(
            draw(&mut frame, &st),
            "Space toggle branch · Y merge & remove · Esc cancel"
        );
        let out = frame.render_text();
        assert!(out.contains("Merge worktree?"));
        assert!(out.contains("Removal deletes local reviews, findings and notes."));
        assert!(out.contains("feat/a → main"));

        st.block_reason = Some("Worktree is locked".into());
        assert_eq!(draw(&mut frame, &st), "Esc cancel");
    }
}
