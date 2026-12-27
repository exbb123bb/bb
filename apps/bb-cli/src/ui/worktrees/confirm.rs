use super::shorten_home;
use super::summary::{self, Metric, WorktreeSummary};
use crate::{
    store::Db,
    ui::view::{AMBER, Frame, MUTED, TEXT},
    worktree::{self, RepoContext, list::WorktreeInfo},
};
use anyhow::{Context, Result};

pub(super) fn check_base_safeguards(
    wt: &WorktreeInfo,
    active_repo: &str,
    initial_repo: &str,
    sum: &WorktreeSummary,
    verb: &str,
    main_reason: &str,
) -> Option<String> {
    if wt.main {
        return Some(main_reason.into());
    }
    if wt.path == active_repo {
        return Some(format!("Cannot {verb} the active worktree"));
    }
    if wt.path == initial_repo {
        return Some(format!("Cannot {verb} the checkout that launched bb ui"));
    }
    if wt.locked {
        return Some("Worktree is locked".into());
    }
    if wt.prunable {
        return Some("Worktree is stale · press P to prune".into());
    }
    if sum.review.is_unavailable() {
        return Some(format!("Cannot {verb} · review status unavailable"));
    }
    if sum.has_active_work() {
        return Some(format!("Cannot {verb} while reviews or fixes are running"));
    }
    None
}

pub(super) fn load_fresh_worktree(
    repo: &RepoContext,
    wt_path: &str,
) -> Result<(Vec<WorktreeInfo>, WorktreeInfo, WorktreeSummary)> {
    let db = Db::open()?;
    load_fresh_worktree_with_db(repo, wt_path, &db)
}

pub(super) fn load_fresh_worktree_with_db(
    repo: &RepoContext,
    wt_path: &str,
    db: &Db,
) -> Result<(Vec<WorktreeInfo>, WorktreeInfo, WorktreeSummary)> {
    let worktrees = worktree::list::list_worktrees(repo)?;
    let fresh_wt = worktrees
        .iter()
        .find(|w| w.path == wt_path)
        .context("Worktree no longer exists")?
        .clone();
    let fresh_sum = summary::summarize_worktree(db, &fresh_wt)
        .context("Cannot verify active reviews or fixes")?;
    Ok((worktrees, fresh_wt, fresh_sum))
}

pub(super) fn draw_worktree_summary(
    f: &mut Frame,
    first_label: &str,
    first_value: String,
    wt: &WorktreeInfo,
    sum: &WorktreeSummary,
) {
    let w = f.w;
    let dir = shorten_home(&wt.path);
    let changes = match &sum.changes {
        Metric::Available(c) if c.total() == 0 => "Clean".to_owned(),
        Metric::Available(c) if c.conflicts > 0 => format!(
            "{} conflict(s) · {} modified · {} untracked",
            c.conflicts, c.modified, c.untracked
        ),
        Metric::Available(c) => format!("{} modified · {} untracked", c.modified, c.untracked),
        Metric::Unavailable(reason) => format!("Unavailable ({reason})"),
    };
    let (reviews, findings) = match &sum.review {
        Metric::Available(r) => {
            let reviews = if r.running_jobs > 0 {
                format!("{} running", r.running_jobs)
            } else if r.active_fixes > 0 {
                format!("{} fix running", r.active_fixes)
            } else {
                "None running".to_owned()
            };
            let findings = format!("{} open · {} queued", r.open_findings, r.queued_findings);
            (reviews, findings)
        }
        Metric::Unavailable(reason) => {
            (format!("Unavailable ({reason})"), "Unavailable".to_owned())
        }
    };

    if !wt.main && f.h > 4 {
        f.line_ellipsis(
            2,
            2,
            w.saturating_sub(4),
            "Removal deletes local reviews, findings and notes.",
            AMBER,
            None,
        );
    }

    let info = [
        (first_label, first_value),
        ("Directory", dir),
        ("Changes", changes),
        ("Reviews", reviews),
        ("Findings", findings),
    ];
    for (i, (label, val)) in info.iter().enumerate() {
        let y = 4 + i;
        if y >= f.h.saturating_sub(3) {
            break;
        }
        f.line(2, y, 12, label, MUTED, None);
        f.line_ellipsis(15, y, w.saturating_sub(17), val, TEXT, None);
    }
}

pub(super) fn draw_branch_toggle(
    f: &mut Frame,
    wt: &WorktreeInfo,
    delete_branch: bool,
    label: &str,
) {
    let opt_y = 10;
    if opt_y < f.h.saturating_sub(3) && wt.branch.is_some() {
        let toggle = format!("[{}] {label}", if delete_branch { "x" } else { " " });
        f.line_ellipsis(2, opt_y, f.w.saturating_sub(4), &toggle, TEXT, None);
    }
}
