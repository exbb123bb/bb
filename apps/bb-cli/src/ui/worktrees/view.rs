use super::{
    Panel, RowItem, WORKTREE_ACTIONS, WorktreeManager, create, includes, merge, remove,
    shorten_home,
    summary::{
        ActivitySource, MergeReadiness, Metric, ReviewFreshness, WorktreeSummary,
        assess_merge_readiness,
    },
};
use crate::{
    domain::{Mode, now},
    git,
    ui::{
        components::viewport,
        view::{AMBER, BLUE, ERROR, Frame, Hit, MUTED, SUCCESS, Surface::Plain, TEXT},
    },
    worktree::{
        hook::HookState,
        list::{BranchCandidate, BranchKind, WorktreeInfo},
    },
};
use crossterm::style::Color;
use unicode_width::UnicodeWidthStr;

enum DisplayLine {
    Spacer,
    Header(&'static str, usize, bool),
    Columns,
    Item(usize, RowItem),
}

struct Columns {
    branch_x: usize,
    branch_w: usize,
    tag: Option<(usize, usize)>,
    compact_tag: bool,
    sync: Option<(usize, usize)>,
    changes: Option<(usize, usize)>,
    activity: Option<(usize, usize)>,
    review: Option<(usize, usize)>,
}

impl Columns {
    fn layout(w: usize) -> Self {
        let right = w.saturating_sub(2);
        let branch_x = 4;
        if w < 62 {
            let tag_w = 6;
            let branch_w = (w / 2)
                .clamp(10, 18)
                .min(right.saturating_sub(branch_x + tag_w + 2));
            let tag_x = branch_x + branch_w + 1;
            let changes_x = tag_x + tag_w + 1;
            let changes_w = right.saturating_sub(changes_x);
            return Self {
                branch_x,
                branch_w,
                tag: (tag_x + tag_w <= right).then_some((tag_x, tag_w)),
                compact_tag: true,
                sync: None,
                changes: (changes_w >= 6).then_some((changes_x, changes_w)),
                activity: None,
                review: None,
            };
        }

        let (branch_w, gap, sync_w, changes_w, activity_w, min_review_w) = if w >= 104 {
            (w.saturating_sub(82).clamp(18, 28), 2, 10, 16, Some(9), 6)
        } else if w >= 80 {
            (w.saturating_sub(64).clamp(14, 20), 1, 8, 13, Some(7), 6)
        } else {
            (15, 1, 8, 13, None, 5)
        };
        let tag_w = 14;
        let tag_x = branch_x + branch_w + gap;
        let sync_x = tag_x + tag_w + gap;
        let changes_x = sync_x + sync_w + gap;
        let (activity, review_x) = match activity_w {
            Some(aw) => {
                let ax = changes_x + changes_w + gap;
                (Some((ax, aw)), ax + aw + gap)
            }
            None => (None, changes_x + changes_w + gap),
        };
        let review_w = right.saturating_sub(review_x);
        Self {
            branch_x,
            branch_w,
            tag: Some((tag_x, tag_w)),
            compact_tag: false,
            sync: Some((sync_x, sync_w)),
            changes: Some((changes_x, changes_w)),
            activity,
            review: (review_w >= min_review_w).then_some((review_x, review_w)),
        }
    }
}

fn format_sync_cell(sum: Option<&WorktreeSummary>) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.divergence {
        Metric::Unavailable(_) => ("?".to_owned(), AMBER),
        Metric::Available(None) => ("—".to_owned(), MUTED),
        Metric::Available(Some(d)) => match (d.ahead, d.behind) {
            (0, 0) => ("=".to_owned(), MUTED),
            (a, 0) => (format!("↑{a}"), BLUE),
            (0, b) => (format!("↓{b}"), AMBER),
            (a, b) => (format!("↑{a} ↓{b}"), AMBER),
        },
    }
}

fn format_changes_cell(sum: Option<&WorktreeSummary>, max_w: usize) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.changes {
        Metric::Unavailable(_) => ("? status".to_owned(), ERROR),
        Metric::Available(c) if c.conflicts > 0 => (format!("! {} conf", c.conflicts), ERROR),
        Metric::Available(c) if c.additions > 0 || c.removals > 0 => {
            let text = if c.untracked > 0 && max_w >= 14 {
                format!("+{} -{} · {}?", c.additions, c.removals, c.untracked)
            } else {
                format!("+{} -{}", c.additions, c.removals)
            };
            (text, AMBER)
        }
        Metric::Available(c) if c.modified > 0 && c.untracked > 0 => {
            (format!("{} mod · {} new", c.modified, c.untracked), AMBER)
        }
        Metric::Available(c) if c.modified > 0 => (format!("{} modified", c.modified), AMBER),
        Metric::Available(c) if c.untracked > 0 => (format!("{} untracked", c.untracked), AMBER),
        Metric::Available(_) => ("✓ Clean".to_owned(), SUCCESS),
    }
}

fn format_activity_cell(sum: Option<&WorktreeSummary>, now_secs: u64) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.activity {
        Metric::Unavailable(_) => ("?".to_owned(), AMBER),
        Metric::Available(a) => (format_relative_time(a.timestamp, now_secs), MUTED),
    }
}

fn format_review_cell(sum: Option<&WorktreeSummary>, max_w: usize) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    let Some(r) = s.review.available() else {
        return ("? state".to_owned(), ERROR);
    };
    match s.review_freshness() {
        ReviewFreshness::Active => {
            if r.running_jobs > 0 && r.active_fixes > 0 {
                (
                    format!("{} rev · {} fix", r.running_jobs, r.active_fixes),
                    BLUE,
                )
            } else if r.running_jobs > 0 {
                (format!("{} running", r.running_jobs), BLUE)
            } else {
                (format!("{} fixing", r.active_fixes), BLUE)
            }
        }
        ReviewFreshness::Failed => (format!("{} failed", r.failed_jobs), ERROR),
        ReviewFreshness::OpenFindings => {
            let color = if r.critical_findings > 0 {
                ERROR
            } else {
                AMBER
            };
            if r.queued_findings > 0 && max_w >= 13 {
                (
                    format!("{} open · {} q", r.open_findings, r.queued_findings),
                    color,
                )
            } else {
                (format!("{} open", r.open_findings), color)
            }
        }
        ReviewFreshness::Stale => ("stale".to_owned(), AMBER),
        ReviewFreshness::Current => ("✓ current".to_owned(), SUCCESS),
        ReviewFreshness::CurrentScope(Mode::LastCommit) => ("commit ok".to_owned(), BLUE),
        ReviewFreshness::CurrentScope(Mode::Uncommitted) => ("local ok".to_owned(), BLUE),
        ReviewFreshness::CurrentScope(Mode::Branch) => ("base drift".to_owned(), AMBER),
        ReviewFreshness::Unavailable => ("? review".to_owned(), AMBER),
        ReviewFreshness::NoReviews => ("—".to_owned(), MUTED),
    }
}

fn draw_search_header(f: &mut Frame, mgr: &WorktreeManager) {
    let w = f.w;
    f.fill(0, 0, w, Plain);
    let wt_count = mgr.worktrees.len();
    let br_count = mgr.branches.len();
    let count_label = if br_count > 0 {
        format!(
            "{wt_count} worktree{} · {br_count} branch{}",
            if wt_count == 1 { "" } else { "s" },
            if br_count == 1 { "" } else { "es" }
        )
    } else {
        format!(
            "{wt_count} worktree{}",
            if wt_count == 1 { "" } else { "s" }
        )
    };
    let show_count = count_label.width() + 8 < w;
    let search_w = if show_count {
        w.saturating_sub(count_label.width() + 6)
    } else {
        w.saturating_sub(4)
    };
    if mgr.search_active {
        let mut q = mgr.query.clone();
        q.insert(mgr.query_cursor.min(q.len()), '█');
        f.line_ellipsis(2, 0, search_w, &format!("/ {q}"), TEXT, None);
    } else if !mgr.query.is_empty() {
        f.bold(true);
        f.line_ellipsis(2, 0, search_w, &format!("/ {}", mgr.query), BLUE, None);
        f.bold(false);
    } else {
        f.dim(true);
        f.line_ellipsis(
            2,
            0,
            search_w,
            "/ Search worktrees and branches…",
            MUTED,
            None,
        );
        f.dim(false);
    }
    if show_count {
        f.line(
            w.saturating_sub(count_label.width() + 2),
            0,
            count_label.width(),
            &count_label,
            MUTED,
            None,
        );
    }
    f.surface(Plain);
    f.rule_h(0, 1, w);
}

fn build_display_lines(items: &[RowItem]) -> Vec<DisplayLine> {
    let wt_shown = items
        .iter()
        .filter(|i| matches!(i, RowItem::Worktree(_)))
        .count();
    let local_shown = items
        .iter()
        .filter(|i| matches!(i, RowItem::LocalBranch(_)))
        .count();
    let remote_shown = items
        .iter()
        .filter(|i| matches!(i, RowItem::RemoteBranch(_)))
        .count();

    let mut lines = Vec::new();
    let mut added_wt = false;
    let mut added_local = false;
    let mut added_remote = false;
    for (idx, item) in items.iter().enumerate() {
        match item {
            RowItem::Worktree(_) if !added_wt => {
                lines.push(DisplayLine::Header("WORKTREES", wt_shown, true));
                lines.push(DisplayLine::Columns);
                added_wt = true;
            }
            RowItem::LocalBranch(_) if !added_local => {
                if !lines.is_empty() {
                    lines.push(DisplayLine::Spacer);
                }
                lines.push(DisplayLine::Header("LOCAL BRANCHES", local_shown, false));
                added_local = true;
            }
            RowItem::RemoteToggle(_) if !lines.is_empty() => {
                lines.push(DisplayLine::Spacer);
            }
            RowItem::RemoteBranch(_) if !added_remote => {
                if !lines.is_empty() {
                    lines.push(DisplayLine::Spacer);
                }
                lines.push(DisplayLine::Header("REMOTE BRANCHES", remote_shown, false));
                added_remote = true;
            }
            _ => {}
        }
        lines.push(DisplayLine::Item(idx, item.clone()));
    }
    lines
}

fn draw_section_header(f: &mut Frame, y: usize, heading: &str, count: usize, primary: bool) {
    let w = f.w;
    f.fill(0, y, w, Plain);
    let heading_color = if primary { BLUE } else { MUTED };
    f.bold(true);
    f.line(2, y, w.saturating_sub(4), heading, heading_color, None);
    f.bold(false);
    let count_str = format!(" ({count})");
    let count_x = 2 + heading.width();
    if count_x + count_str.width() < w.saturating_sub(2) {
        f.line(count_x, y, count_str.width(), &count_str, MUTED, None);
    }
    let rule_x = count_x + count_str.width() + 1;
    if rule_x + 2 < w.saturating_sub(2) {
        f.rule_h(rule_x, y, w.saturating_sub(rule_x + 2));
    }
}

fn draw_columns_header(f: &mut Frame, y: usize, cols: &Columns) {
    f.fill(0, y, f.w, Plain);
    f.dim(true);
    f.line_ellipsis(cols.branch_x, y, cols.branch_w, "Branch", MUTED, None);
    if let Some((x, w)) = cols.tag {
        f.line_ellipsis(x, y, w, "State", MUTED, None);
    }
    if let Some((x, w)) = cols.sync {
        f.line_ellipsis(x, y, w, "Sync", MUTED, None);
    }
    if let Some((x, w)) = cols.changes {
        f.line_ellipsis(x, y, w, "Changes", MUTED, None);
    }
    if let Some((x, w)) = cols.activity {
        f.line_ellipsis(x, y, w, "Activity", MUTED, None);
    }
    if let Some((x, w)) = cols.review {
        f.line_ellipsis(x, y, w, "Review", MUTED, None);
    }
    f.dim(false);
}

fn worktree_tag(wt: &WorktreeInfo, is_active: bool, compact: bool) -> (&'static str, Color) {
    if wt.prunable {
        ("Stale", ERROR)
    } else if wt.locked {
        (if compact { "Lock" } else { "Locked" }, AMBER)
    } else if is_active && wt.main {
        (if compact { "Main*" } else { "Main · Current" }, BLUE)
    } else if is_active {
        (if compact { "Curr" } else { "Current" }, BLUE)
    } else if wt.main {
        ("Main", MUTED)
    } else {
        ("", MUTED)
    }
}

fn draw_worktree_row(
    f: &mut Frame,
    mgr: &WorktreeManager,
    cols: &Columns,
    y: usize,
    idx: usize,
    wi: usize,
    now_secs: u64,
) {
    let active = idx == mgr.pos;
    let wt = &mgr.worktrees[wi];
    let name = wt.branch.as_deref().unwrap_or("(detached)");
    let is_active = mgr
        .repo
        .as_ref()
        .is_some_and(|repo| wt.path == repo.current);
    let sum = mgr.summary_for(wt);
    let has_conflict = sum
        .and_then(|s| s.changes.available())
        .is_some_and(|c| c.conflicts > 0);
    let dot_color = if wt.prunable || has_conflict {
        ERROR
    } else if wt.locked {
        AMBER
    } else if is_active {
        BLUE
    } else {
        TEXT
    };
    let tag = worktree_tag(wt, is_active, cols.compact_tag);

    f.line(2, y, 1, "●", dot_color, Some(Hit::Row(idx)));
    f.bold(active || is_active);
    f.line_ellipsis(
        cols.branch_x,
        y,
        cols.branch_w,
        name,
        TEXT,
        Some(Hit::Row(idx)),
    );
    f.bold(false);

    if let Some((x, w)) = cols.tag
        && !tag.0.is_empty()
    {
        f.line_ellipsis(x, y, w, tag.0, tag.1, Some(Hit::Row(idx)));
    }
    if let Some((x, w)) = cols.sync {
        let (text, color) = format_sync_cell(sum);
        f.line_ellipsis(x, y, w, &text, color, Some(Hit::Row(idx)));
    }
    if let Some((x, w)) = cols.changes {
        let (text, color) = format_changes_cell(sum, w);
        f.line_ellipsis(x, y, w, &text, color, Some(Hit::Row(idx)));
    }
    if let Some((x, w)) = cols.activity {
        let (text, color) = format_activity_cell(sum, now_secs);
        f.line_ellipsis(x, y, w, &text, color, Some(Hit::Row(idx)));
    }
    if let Some((x, w)) = cols.review {
        let (text, color) = format_review_cell(sum, w);
        f.line_ellipsis(x, y, w, &text, color, Some(Hit::Row(idx)));
    }
}

fn draw_branch_row(f: &mut Frame, b: &BranchCandidate, y: usize, idx: usize, active: bool) {
    let w = f.w;
    if active {
        f.line(2, y, 1, "+", BLUE, Some(Hit::Row(idx)));
    } else {
        f.dim(true);
        f.line(2, y, 1, "○", MUTED, Some(Hit::Row(idx)));
        f.dim(false);
    }
    let hint = "+ create worktree";
    let show_hint = active && w > hint.width() + 20;
    let max_name_w = if show_hint {
        w.saturating_sub(hint.width() + 8)
    } else {
        w.saturating_sub(6)
    };
    let label = if b.kind == BranchKind::Remote {
        b.r#ref.as_deref().unwrap_or(&b.name)
    } else {
        &b.name
    };
    if b.kind == BranchKind::Remote
        && let Some(slash) = label.find('/')
    {
        let prefix = &label[..=slash];
        let rest = &label[slash + 1..];
        let prefix_w = prefix.width();
        if prefix_w < max_name_w {
            f.dim(true);
            f.line(4, y, prefix_w, prefix, MUTED, Some(Hit::Row(idx)));
            f.dim(false);
            f.bold(active);
            f.line_ellipsis(
                4 + prefix_w,
                y,
                max_name_w - prefix_w,
                rest,
                TEXT,
                Some(Hit::Row(idx)),
            );
            f.bold(false);
        } else {
            f.bold(active);
            f.line_ellipsis(4, y, max_name_w, label, TEXT, Some(Hit::Row(idx)));
            f.bold(false);
        }
    } else {
        f.bold(active);
        f.line_ellipsis(4, y, max_name_w, label, TEXT, Some(Hit::Row(idx)));
        f.bold(false);
    }
    if show_hint {
        let hx = w.saturating_sub(hint.width() + 2);
        f.line(hx, y, hint.width(), hint, BLUE, Some(Hit::Row(idx)));
    }
}

fn draw_remote_toggle_row(f: &mut Frame, count: usize, y: usize, idx: usize, active: bool) {
    let w = f.w;
    f.line(
        2,
        y,
        1,
        "▸",
        if active { BLUE } else { MUTED },
        Some(Hit::Row(idx)),
    );
    let label = format!("Remote branches ({count})");
    let hint = "Enter or R to expand";
    let show_hint = active && w > label.width() + hint.width() + 10;
    let max_label_w = if show_hint {
        w.saturating_sub(hint.width() + 8)
    } else {
        w.saturating_sub(6)
    };
    f.bold(active);
    f.line_ellipsis(
        4,
        y,
        max_label_w,
        &label,
        if active { TEXT } else { MUTED },
        Some(Hit::Row(idx)),
    );
    f.bold(false);
    if show_hint {
        let hx = w.saturating_sub(hint.width() + 2);
        f.dim(true);
        f.line(hx, y, hint.width(), hint, MUTED, Some(Hit::Row(idx)));
        f.dim(false);
    }
}

fn format_detail_sync(sum: Option<&WorktreeSummary>) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.divergence {
        Metric::Unavailable(reason) => (format!("unavailable ({reason})"), AMBER),
        Metric::Available(None) => ("—".to_owned(), MUTED),
        Metric::Available(Some(d)) if d.ahead == 0 && d.behind == 0 => {
            (format!("in sync with {}", d.base), MUTED)
        }
        Metric::Available(Some(d)) => {
            let (badge, color) = format_sync_cell(sum);
            (format!("{badge} vs {}", d.base), color)
        }
    }
}

fn format_detail_changes(sum: Option<&WorktreeSummary>) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.changes {
        Metric::Unavailable(reason) => (format!("unavailable ({reason})"), ERROR),
        Metric::Available(c) if !c.is_dirty() => ("✓ Clean".to_owned(), SUCCESS),
        Metric::Available(c) => {
            let mut parts = Vec::new();
            if c.conflicts > 0 {
                parts.push(format!("{} conflict(s)", c.conflicts));
            }
            if c.additions > 0 || c.removals > 0 {
                parts.push(format!("+{} -{}", c.additions, c.removals));
            }
            if c.modified > 0 {
                parts.push(format!("{} mod", c.modified));
            }
            if c.untracked > 0 {
                parts.push(format!("{} new", c.untracked));
            }
            let color = if c.conflicts > 0 { ERROR } else { AMBER };
            (parts.join(" · "), color)
        }
    }
}

fn format_detail_review(sum: Option<&WorktreeSummary>) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    let r = match &s.review {
        Metric::Available(r) => r,
        Metric::Unavailable(reason) => return (format!("unavailable ({reason})"), ERROR),
    };
    match s.review_freshness() {
        ReviewFreshness::Active => {
            let mut parts = Vec::new();
            if r.running_jobs > 0 {
                let phase = r.active_phase.as_deref().unwrap_or("Running");
                parts.push(format!("{} running ({phase})", r.running_jobs));
            }
            if r.active_fixes > 0 {
                parts.push(format!("{} fix active", r.active_fixes));
            }
            (parts.join(" · "), BLUE)
        }
        ReviewFreshness::Failed => {
            let mut text = format!("{} failed", r.failed_jobs);
            if r.open_findings > 0 {
                text.push_str(&format!(" · {} open", r.open_findings));
            }
            (text, ERROR)
        }
        ReviewFreshness::OpenFindings => {
            let mut details = Vec::new();
            if r.critical_findings > 0 {
                details.push(format!("{} critical", r.critical_findings));
            }
            if r.queued_findings > 0 {
                details.push(format!("{} queued", r.queued_findings));
            }
            if r.fixing_findings > 0 {
                details.push(format!("{} fixing", r.fixing_findings));
            }
            let text = if details.is_empty() {
                format!("{} open", r.open_findings)
            } else {
                format!("{} open ({})", r.open_findings, details.join(", "))
            };
            let color = if r.critical_findings > 0 {
                ERROR
            } else {
                AMBER
            };
            (text, color)
        }
        freshness @ (ReviewFreshness::Stale
        | ReviewFreshness::Current
        | ReviewFreshness::CurrentScope(_)) => {
            let runner = r
                .latest_runner
                .as_deref()
                .map(|name| format!(" · {name}"))
                .unwrap_or_default();
            match freshness {
                ReviewFreshness::Stale => (format!("stale (changed since review{runner})"), AMBER),
                ReviewFreshness::Current => (
                    format!(
                        "✓ current ({} review{}{runner})",
                        r.completed_reviews,
                        if r.completed_reviews == 1 { "" } else { "s" }
                    ),
                    SUCCESS,
                ),
                ReviewFreshness::CurrentScope(Mode::LastCommit) => {
                    (format!("last-commit current{runner}"), BLUE)
                }
                ReviewFreshness::CurrentScope(Mode::Uncommitted) => {
                    (format!("local edits current{runner}"), BLUE)
                }
                ReviewFreshness::CurrentScope(Mode::Branch) => {
                    (format!("branch review base differs{runner}"), AMBER)
                }
                _ => unreachable!(),
            }
        }
        ReviewFreshness::Unavailable => ("freshness unavailable".to_owned(), AMBER),
        ReviewFreshness::NoReviews => ("No reviews yet".to_owned(), MUTED),
    }
}

fn format_detail_activity(sum: Option<&WorktreeSummary>, now_secs: u64) -> (String, Color) {
    let Some(s) = sum else {
        return ("…".to_owned(), MUTED);
    };
    match &s.activity {
        Metric::Unavailable(reason) => (format!("unavailable ({reason})"), AMBER),
        Metric::Available(a) => {
            let rel = format_relative_time(a.timestamp, now_secs);
            let label = match a.source {
                ActivitySource::WorkingTree => format!("edited {rel}"),
                ActivitySource::Review => format!("reviewed {rel}"),
                ActivitySource::Commit => format!("committed {rel}"),
            };
            (label, MUTED)
        }
    }
}

fn format_merge_readiness(readiness: &MergeReadiness) -> (String, Color) {
    match readiness {
        MergeReadiness::MainTarget => ("Main checkout · merge target".to_owned(), BLUE),
        MergeReadiness::Loading => ("Checking predicted conflicts & blockers…".to_owned(), MUTED),
        MergeReadiness::Blocked { blockers, warnings } => {
            let mut items = blockers.clone();
            if items.len() < 3 {
                items.extend(warnings.iter().take(3 - items.len()).cloned());
            }
            (format!("Blocked · {}", items.join(" · ")), ERROR)
        }
        MergeReadiness::Unavailable { reasons, warnings } => {
            let mut items = reasons.clone();
            items.extend(warnings.iter().take(2).cloned());
            (format!("Unavailable · {}", items.join(" · ")), AMBER)
        }
        MergeReadiness::NeedsAttention { target, warnings } => (
            format!("Clean local merge into {target} · {}", warnings.join(" · ")),
            AMBER,
        ),
        MergeReadiness::Ready { target } => (
            format!("✓ Local merge ready into {target} (PR checked on merge)"),
            SUCCESS,
        ),
    }
}

fn draw_kv_at(
    f: &mut Frame,
    dx: &mut usize,
    y: usize,
    max_x: usize,
    label: &str,
    val: &str,
    color: Color,
) {
    let lw = label.width();
    if *dx + lw + 2 >= max_x {
        return;
    }
    f.dim(true);
    f.line(*dx, y, lw, label, MUTED, None);
    f.dim(false);
    *dx += lw + 1;
    let avail = max_x.saturating_sub(*dx);
    if avail == 0 {
        return;
    }
    f.line_ellipsis(*dx, y, avail, val, color, None);
    *dx += val.width().min(avail) + 3;
}

#[derive(Clone, Copy)]
struct RenderCtx<'a> {
    active_repo: &'a str,
    initial_repo: &'a str,
    now_secs: u64,
}

fn draw_worktree_details(
    f: &mut Frame,
    mgr: &WorktreeManager,
    wt: &WorktreeInfo,
    details_top: usize,
    tall: bool,
    ctx: RenderCtx<'_>,
) {
    let w = f.w;
    let max_x = w.saturating_sub(2);
    let sum = mgr.summary_for(wt);
    let detail = mgr.detail_for(wt);
    let readiness = assess_merge_readiness(
        wt,
        ctx.active_repo,
        ctx.initial_repo,
        sum,
        detail,
        mgr.main_checkout_status.as_ref(),
    );
    let (merge_text, merge_color) = format_merge_readiness(&readiness);

    let short_path = shorten_home(&wt.path);
    let right_note = if tall {
        sum.and_then(|s| s.activity.available()).and_then(|a| {
            let subj = a.commit_subject.as_deref()?;
            let rel = a.commit_at.map(|ts| format_relative_time(ts, ctx.now_secs));
            Some((
                match rel {
                    Some(r) => format!("{r} · {subj}"),
                    None => subj.to_owned(),
                },
                MUTED,
                true,
            ))
        })
    } else {
        Some((merge_text.clone(), merge_color, false))
    };
    let compact_merge_on_row1 = !tall && w >= 56;
    if let Some((note, color, dimmed)) = right_note
        && w >= 56
    {
        let left_w = (w / 2).clamp(20, 48).min(w.saturating_sub(6));
        f.line_ellipsis(2, details_top + 1, left_w, &short_path, TEXT, None);
        let rx = 2 + short_path.width().min(left_w) + 3;
        if rx + 8 < max_x {
            let avail = max_x.saturating_sub(rx);
            f.dim(dimmed);
            f.line_ellipsis(rx, details_top + 1, avail, &note, color, None);
            f.dim(false);
        }
    } else {
        f.line_ellipsis(
            2,
            details_top + 1,
            w.saturating_sub(4),
            &short_path,
            TEXT,
            None,
        );
    }

    let head = wt
        .head
        .as_deref()
        .filter(|h| !git::is_zero_oid(h))
        .map(|h| &h[..h.len().min(7)])
        .unwrap_or("—");
    let mut dx = 2;
    draw_kv_at(f, &mut dx, details_top + 2, max_x, "HEAD", head, TEXT);

    if tall {
        let (sync_text, sync_color) = format_detail_sync(sum);
        draw_kv_at(
            f,
            &mut dx,
            details_top + 2,
            max_x,
            "Sync",
            &sync_text,
            sync_color,
        );
        let (chg_text, chg_color) = format_detail_changes(sum);
        draw_kv_at(
            f,
            &mut dx,
            details_top + 2,
            max_x,
            "Changes",
            &chg_text,
            chg_color,
        );
    } else if !compact_merge_on_row1 {
        draw_kv_at(
            f,
            &mut dx,
            details_top + 2,
            max_x,
            "Merge",
            &merge_text,
            merge_color,
        );
    }

    if !wt.prunable
        && let Some(d) = mgr.includes_cache.get(&wt.path)
    {
        let copied = format!("{} copied", d.copied.len());
        draw_kv_at(
            f,
            &mut dx,
            details_top + 2,
            max_x,
            "Includes",
            &copied,
            TEXT,
        );
        let (hook_val, hook_color) = match d.hook.state {
            HookState::On => ("● on", SUCCESS),
            HookState::Off => ("○ off", MUTED),
            other => (other.as_str(), MUTED),
        };
        draw_kv_at(
            f,
            &mut dx,
            details_top + 2,
            max_x,
            "Hook",
            hook_val,
            hook_color,
        );
    } else if !tall {
        if wt.prunable {
            let avail = max_x.saturating_sub(dx);
            f.line_ellipsis(
                dx,
                details_top + 2,
                avail,
                "Stale worktree · press P to prune",
                AMBER,
                None,
            );
        } else if compact_merge_on_row1 {
            draw_kv_at(f, &mut dx, details_top + 2, max_x, "Includes", "…", MUTED);
        }
    }

    if tall {
        let mut rx = 2;
        let (rev_text, rev_color) = format_detail_review(sum);
        draw_kv_at(
            f,
            &mut rx,
            details_top + 3,
            max_x,
            "Review",
            &rev_text,
            rev_color,
        );
        let (act_text, act_color) = format_detail_activity(sum, ctx.now_secs);
        draw_kv_at(
            f,
            &mut rx,
            details_top + 3,
            max_x,
            "Activity",
            &act_text,
            act_color,
        );

        let mut mx = 2;
        draw_kv_at(
            f,
            &mut mx,
            details_top + 4,
            max_x,
            "Merge",
            &merge_text,
            merge_color,
        );
    }
}

fn draw_details_pane(
    f: &mut Frame,
    mgr: &WorktreeManager,
    details_top: usize,
    tall: bool,
    selected_item: Option<&RowItem>,
    ctx: RenderCtx<'_>,
) {
    let w = f.w;
    let body_rows = if tall { 4 } else { 2 };
    f.surface(Plain);
    f.rule_h(0, details_top, w);
    for i in 1..=body_rows {
        f.fill(0, details_top + i, w, Plain);
    }
    let selected_wt = match selected_item {
        Some(RowItem::Worktree(i)) => mgr.worktrees.get(*i),
        _ => None,
    };
    if let Some(wt) = selected_wt {
        draw_worktree_details(f, mgr, wt, details_top, tall, ctx);
    } else if let Some(RowItem::LocalBranch(bi) | RowItem::RemoteBranch(bi)) = selected_item {
        let b = &mgr.branches[*bi];
        let kind_label = if b.kind == BranchKind::Remote {
            "Remote branch"
        } else {
            "Local branch"
        };
        let target = b.r#ref.as_deref().unwrap_or(&b.name);
        f.line_ellipsis(
            2,
            details_top + 1,
            w.saturating_sub(4),
            &format!("{kind_label} · {target}"),
            TEXT,
            None,
        );
        let detail_hint = if b.kind == BranchKind::Local {
            "No worktree yet · Enter create worktree · Del delete branch".to_owned()
        } else {
            format!("No worktree yet · press Enter to create one for {}", b.name)
        };
        f.line_ellipsis(
            2,
            details_top + 2,
            w.saturating_sub(4),
            &detail_hint,
            MUTED,
            None,
        );
    } else if let Some(RowItem::RemoteToggle(count)) = selected_item {
        f.line_ellipsis(
            2,
            details_top + 1,
            w.saturating_sub(4),
            &format!("Remote branches · {count} hidden"),
            TEXT,
            None,
        );
        f.line_ellipsis(
            2,
            details_top + 2,
            w.saturating_sub(4),
            "Press Enter or R to expand · / to search all branches",
            MUTED,
            None,
        );
    }
}

fn draw_manager_at(
    f: &mut Frame,
    mgr: &WorktreeManager,
    active_repo: &str,
    initial_repo: &str,
    now_secs: u64,
) -> &'static str {
    let w = f.w;
    let h = f.h;
    draw_search_header(f, mgr);

    let tall_details = h >= 19;
    let show_details = h >= 16;
    let details_top = if tall_details {
        h - 7
    } else if show_details {
        h - 5
    } else {
        h - 2
    };
    let list_top = 2;
    let list_h = details_top.saturating_sub(list_top);

    let items = mgr.filtered_rows();
    let lines = build_display_lines(&items);
    let selected_line = lines
        .iter()
        .position(|l| matches!(l, DisplayLine::Item(idx, _) if *idx == mgr.pos))
        .unwrap_or(0);
    let start = viewport(selected_line, list_h, lines.len());
    let cols = Columns::layout(w);

    if lines.is_empty() {
        f.empty_state(
            (0, list_top),
            (w, list_h),
            "No matching worktrees or branches",
            "Esc clear filter · n new worktree",
            MUTED,
        );
    } else {
        for (row_offset, line) in lines.iter().skip(start).take(list_h).enumerate() {
            let y = list_top + row_offset;
            match line {
                DisplayLine::Spacer => f.fill(0, y, w, Plain),
                DisplayLine::Header(heading, count, primary) => {
                    draw_section_header(f, y, heading, *count, *primary);
                }
                DisplayLine::Columns => {
                    draw_columns_header(f, y, &cols);
                }
                DisplayLine::Item(idx, item) => {
                    let active = *idx == mgr.pos;
                    f.fill(0, y, w, Plain);
                    f.row_indicator(0, y, active, true, Some(Hit::Row(*idx)));
                    match item {
                        RowItem::Worktree(wi) => {
                            draw_worktree_row(f, mgr, &cols, y, *idx, *wi, now_secs);
                        }
                        RowItem::LocalBranch(bi) | RowItem::RemoteBranch(bi) => {
                            draw_branch_row(f, &mgr.branches[*bi], y, *idx, active);
                        }
                        RowItem::RemoteToggle(count) => {
                            draw_remote_toggle_row(f, *count, y, *idx, active);
                        }
                    }
                    f.add_hit(0, w, y, Hit::Row(*idx));
                }
            }
        }
        f.scrollbar(w.saturating_sub(1), list_top, list_h, lines.len(), start);
    }

    let selected_item = items.get(mgr.pos);
    if show_details {
        draw_details_pane(
            f,
            mgr,
            details_top,
            tall_details,
            selected_item,
            RenderCtx {
                active_repo,
                initial_repo,
                now_secs,
            },
        );
    }

    f.surface(Plain);
    if mgr.search_active {
        "Type to filter · Enter accept · Esc clear"
    } else if matches!(selected_item, Some(RowItem::Worktree(_))) {
        "Enter open · n new · M merge · Del remove · ? more"
    } else if matches!(selected_item, Some(RowItem::RemoteToggle(_))) {
        "Enter expand remotes · R toggle · / search · ? more"
    } else if matches!(selected_item, Some(RowItem::LocalBranch(_))) {
        "Enter create worktree · Del delete · / search · ? more"
    } else {
        "Enter create worktree · n new · / search · ? more"
    }
}

fn draw_actions(f: &mut Frame, action_pos: usize) -> &'static str {
    f.dialog_title("Worktree actions", BLUE);
    f.menu(
        action_pos,
        WORKTREE_ACTIONS
            .iter()
            .map(|(k, label)| (format!("{k}   {label}"), None))
            .collect(),
    );
    "Enter select · Esc back"
}

impl WorktreeManager {
    pub(in crate::ui) fn draw(
        &self,
        frame: &mut Frame,
        active_repo: &str,
        initial_repo: &str,
    ) -> &'static str {
        match &self.panel {
            Panel::Worktrees => {
                draw_manager_at(frame, self, active_repo, initial_repo, now() / 1_000)
            }
            Panel::New(form) => create::draw(frame, form, self),
            Panel::Merge(st) => merge::draw(frame, st),
            Panel::Remove(st) => remove::draw(frame, st),
            Panel::DeleteBranch(st) => remove::draw_delete_branch(frame, st),
            Panel::Includes(st) => includes::draw(frame, st),
            Panel::Actions(pos) => draw_actions(frame, *pos),
        }
    }
}

fn format_relative_time(ts_secs: u64, now_secs: u64) -> String {
    let diff = now_secs.saturating_sub(ts_secs);
    if diff < 60 {
        "just now".to_owned()
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else if diff < 86_400 * 30 {
        format!("{}d ago", diff / 86_400)
    } else if diff < 86_400 * 365 {
        format!("{}mo ago", diff / (86_400 * 30))
    } else {
        format!("{}y ago", diff / (86_400 * 365))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        DetailKey, SummaryEntry,
        summary::{
            ActivityInfo, ActivitySource, BaseRef, BranchDivergence, GitChanges, IncludeDetails,
            MainCheckoutStatus, MergePrediction, Metric, ReviewMatch, WorktreeDetail,
            WorktreeSummary,
        },
        tests::sample_wt,
    };
    use super::*;
    use crate::{
        store::ReviewSummary,
        worktree::hook::{HookState, HookStatus},
    };

    fn insert_sum(mgr: &mut WorktreeManager, wt: &WorktreeInfo, summary: WorktreeSummary) {
        mgr.summaries.insert(
            wt.path.clone(),
            SummaryEntry {
                head: wt.head.clone(),
                branch: wt.branch.clone(),
                summary,
            },
        );
    }

    fn clean_detail() -> WorktreeDetail {
        WorktreeDetail {
            target_branch: Some("main".into()),
            merge_prediction: Metric::Available(MergePrediction::Clean),
            target_untracked_collisions: Metric::Available(Vec::new()),
            policy_issue: Metric::Available(None),
        }
    }

    #[test]
    fn format_relative_time_covers_all_buckets_and_future_skew() {
        let now = 1_700_000_000;
        assert_eq!(format_relative_time(now + 10, now), "just now");
        assert_eq!(format_relative_time(now - 59, now), "just now");
        assert_eq!(format_relative_time(now - 60, now), "1m ago");
        assert_eq!(format_relative_time(now - 3_599, now), "59m ago");
        assert_eq!(format_relative_time(now - 3_600, now), "1h ago");
        assert_eq!(format_relative_time(now - 86_400, now), "1d ago");
        assert_eq!(format_relative_time(now - 86_400 * 30, now), "1mo ago");
        assert_eq!(format_relative_time(now - 86_400 * 365, now), "1y ago");
    }

    #[test]
    fn draw_manager_renders_details_only_when_tall_and_formats_remote_prefix() {
        let mut mgr = WorktreeManager {
            worktrees: vec![sample_wt("/repo/main", Some("main"), true)],
            branches: vec![BranchCandidate {
                name: "fix/bug".into(),
                kind: BranchKind::Remote,
                r#ref: Some("origin/fix/bug".into()),
            }],
            pos: 0,
            ..WorktreeManager::default()
        };

        let mut collapsed_frame = Frame {
            w: 80,
            h: 15,
            ..Frame::default()
        };
        draw_manager_at(
            &mut collapsed_frame,
            &mgr,
            "/repo/main",
            "/repo/main",
            1_700_000_000,
        );
        let collapsed_out = collapsed_frame.render_text();
        assert!(collapsed_out.contains("Remote branches (1)"));
        assert!(!collapsed_out.contains("origin/"));
        assert!(!collapsed_out.contains("a18f621"));

        mgr.remotes_expanded = true;
        let mut short_frame = Frame {
            w: 80,
            h: 15,
            ..Frame::default()
        };
        draw_manager_at(
            &mut short_frame,
            &mgr,
            "/repo/main",
            "/repo/main",
            1_700_000_000,
        );
        let short_out = short_frame.render_text();
        assert!(!short_out.contains("a18f621"));
        assert!(short_out.contains("origin/"));
        assert!(short_out.contains("fix/bug"));

        let mut tall_frame = Frame {
            w: 80,
            h: 16,
            ..Frame::default()
        };
        draw_manager_at(
            &mut tall_frame,
            &mgr,
            "/repo/main",
            "/repo/main",
            1_700_000_000,
        );
        let tall_out = tall_frame.render_text();
        assert!(tall_out.contains("HEAD"));
        assert!(tall_out.contains("a18f621"));
    }

    #[test]
    fn draw_dashboard_renders_columns_detail_pane_and_distinguishes_unavailable_from_pass() {
        let now_secs = 1_700_000_600;
        let main_wt = sample_wt("/repo/main", Some("main"), true);
        let mut auth_wt = sample_wt("/wt/auth", Some("feat/auth"), false);
        auth_wt.head = Some("bbbbbbb".into());
        let mut broken_wt = sample_wt("/wt/broken", Some("fix/broken"), false);
        broken_wt.head = Some("ccccccc".into());
        let target = BaseRef {
            label: "main".into(),
            oid: "a18f621".into(),
        };

        let mut mgr = WorktreeManager {
            worktrees: vec![main_wt.clone(), auth_wt.clone(), broken_wt.clone()],
            merge_target: Some(target.clone()),
            main_checkout_status: Some(MainCheckoutStatus::Clean),
            pos: 1,
            ..WorktreeManager::default()
        };
        insert_sum(
            &mut mgr,
            &main_wt,
            WorktreeSummary {
                changes: Metric::Available(GitChanges::default()),
                divergence: Metric::Available(None),
                activity: Metric::Available(ActivityInfo {
                    timestamp: now_secs - 7_200,
                    source: ActivitySource::Commit,
                    commit_at: Some(now_secs - 7_200),
                    commit_subject: Some("release".into()),
                }),
                review: Metric::Available(ReviewSummary::default()),
                review_match: None,
            },
        );
        insert_sum(
            &mut mgr,
            &auth_wt,
            WorktreeSummary {
                changes: Metric::Available(GitChanges {
                    modified: 2,
                    untracked: 1,
                    conflicts: 0,
                    additions: 324,
                    removals: 82,
                }),
                divergence: Metric::Available(Some(BranchDivergence {
                    base: "main".into(),
                    ahead: 3,
                    behind: 1,
                })),
                activity: Metric::Available(ActivityInfo {
                    timestamp: now_secs - 180,
                    source: ActivitySource::WorkingTree,
                    commit_at: Some(now_secs - 600),
                    commit_subject: Some("add oauth flow".into()),
                }),
                review: Metric::Available(ReviewSummary {
                    open_findings: 2,
                    queued_findings: 1,
                    completed_reviews: 1,
                    ..ReviewSummary::default()
                }),
                review_match: None,
            },
        );
        insert_sum(
            &mut mgr,
            &broken_wt,
            WorktreeSummary {
                changes: Metric::Unavailable("git status failed".into()),
                divergence: Metric::Unavailable("bad rev".into()),
                activity: Metric::Unavailable("no commit".into()),
                review: Metric::Unavailable("cannot read review.json".into()),
                review_match: None,
            },
        );
        mgr.details.insert(
            DetailKey {
                path: "/wt/auth".into(),
                head: auth_wt.head.clone(),
                target: Some(target),
            },
            WorktreeDetail {
                merge_prediction: Metric::Available(MergePrediction::Conflicts(vec![
                    "src/auth.rs".into(),
                ])),
                ..clean_detail()
            },
        );

        let mut frame = Frame {
            w: 120,
            h: 22,
            ..Frame::default()
        };
        draw_manager_at(&mut frame, &mgr, "/repo/main", "/repo/main", now_secs);
        let text = frame.render_text();

        assert!(text.contains("Branch"));
        assert!(text.contains("Sync"));
        assert!(text.contains("Changes"));
        assert!(text.contains("Activity"));
        assert!(text.contains("Review"));
        assert!(text.contains("↑3 ↓1"));
        assert!(text.contains("+324 -82"));
        assert!(text.contains("3m ago"));
        assert!(text.contains("2 open"));

        let broken_line = text
            .lines()
            .find(|l| l.contains("fix/broken"))
            .expect("broken row");
        assert!(broken_line.contains("? status"), "{broken_line}");
        assert!(broken_line.contains("? state"), "{broken_line}");
        assert!(!broken_line.contains("Clean"), "{broken_line}");
        assert!(!broken_line.contains("current"), "{broken_line}");

        assert!(text.contains("add oauth flow"), "{text}");
        assert!(text.contains("Predicted conflict: src/auth.rs"), "{text}");
        assert!(text.contains("Uncommitted changes"), "{text}");
    }

    #[test]
    fn draw_dashboard_shows_active_fix_failed_reviews_and_dirty_main_blocker() {
        let now_secs = 1_700_000_600;
        let main_wt = sample_wt("/repo/main", Some("main"), true);
        let mut wt_run = sample_wt("/wt/run", Some("feat/run"), false);
        wt_run.head = Some("1111111".into());
        let mut wt_fix = sample_wt("/wt/fix", Some("feat/fix"), false);
        wt_fix.head = Some("2222222".into());
        let mut wt_fail = sample_wt("/wt/fail", Some("feat/fail"), false);
        wt_fail.head = Some("3333333".into());
        let mut wt_ready = sample_wt("/wt/ready", Some("feat/ready"), false);
        wt_ready.head = Some("4444444".into());
        let target = BaseRef {
            label: "main".into(),
            oid: "a18f621".into(),
        };

        let mut mgr = WorktreeManager {
            worktrees: vec![
                main_wt,
                wt_run.clone(),
                wt_fix.clone(),
                wt_fail.clone(),
                wt_ready.clone(),
            ],
            merge_target: Some(target.clone()),
            main_checkout_status: Some(MainCheckoutStatus::Blocked(
                "Main checkout has uncommitted changes".into(),
            )),
            pos: 1,
            ..WorktreeManager::default()
        };
        insert_sum(
            &mut mgr,
            &wt_run,
            WorktreeSummary {
                review: Metric::Available(ReviewSummary {
                    completed_reviews: 1,
                    running_jobs: 1,
                    active_phase: Some("Synthesizing".into()),
                    ..ReviewSummary::default()
                }),
                review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
                ..WorktreeSummary::default()
            },
        );
        insert_sum(
            &mut mgr,
            &wt_fix,
            WorktreeSummary {
                review: Metric::Available(ReviewSummary {
                    completed_reviews: 1,
                    active_fixes: 1,
                    ..ReviewSummary::default()
                }),
                review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
                ..WorktreeSummary::default()
            },
        );
        insert_sum(
            &mut mgr,
            &wt_fail,
            WorktreeSummary {
                review: Metric::Available(ReviewSummary {
                    completed_reviews: 1,
                    failed_jobs: 1,
                    ..ReviewSummary::default()
                }),
                review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
                ..WorktreeSummary::default()
            },
        );
        insert_sum(
            &mut mgr,
            &wt_ready,
            WorktreeSummary {
                review: Metric::Available(ReviewSummary {
                    completed_reviews: 1,
                    ..ReviewSummary::default()
                }),
                review_match: Some(Metric::Available(ReviewMatch::BranchCurrent)),
                ..WorktreeSummary::default()
            },
        );
        mgr.details.insert(
            DetailKey {
                path: "/wt/ready".into(),
                head: wt_ready.head.clone(),
                target: Some(target),
            },
            clean_detail(),
        );

        let mut frame = Frame {
            w: 120,
            h: 22,
            ..Frame::default()
        };
        draw_manager_at(&mut frame, &mgr, "/repo/main", "/repo/main", now_secs);
        let out = frame.render_text();
        let run_line = out.lines().find(|l| l.contains("feat/run")).unwrap();
        let fix_line = out.lines().find(|l| l.contains("feat/fix")).unwrap();
        let fail_line = out.lines().find(|l| l.contains("feat/fail")).unwrap();
        assert!(run_line.contains("1 running") && !run_line.contains("current"));
        assert!(fix_line.contains("1 fixing") && !fix_line.contains("current"));
        assert!(fail_line.contains("1 failed") && !fail_line.contains("current"));
        assert!(out.contains("1 running (Synthesizing)"), "{out}");

        mgr.pos = 2;
        let mut f_fix = Frame {
            w: 120,
            h: 22,
            ..Frame::default()
        };
        draw_manager_at(&mut f_fix, &mgr, "/repo/main", "/repo/main", now_secs);
        assert!(f_fix.render_text().contains("1 fix active"));

        mgr.pos = 3;
        let mut f_fail = Frame {
            w: 120,
            h: 22,
            ..Frame::default()
        };
        draw_manager_at(&mut f_fail, &mgr, "/repo/main", "/repo/main", now_secs);
        assert!(f_fail.render_text().contains("Review 1 failed"));

        mgr.pos = 4;
        let mut f_ready = Frame {
            w: 120,
            h: 22,
            ..Frame::default()
        };
        draw_manager_at(&mut f_ready, &mgr, "/repo/main", "/repo/main", now_secs);
        let ready_out = f_ready.render_text();
        assert!(
            ready_out.contains("Blocked · Main checkout has uncommitted changes"),
            "{ready_out}"
        );
        assert!(!ready_out.contains("Local merge ready"), "{ready_out}");
    }

    #[test]
    fn draw_dashboard_preserves_changes_textual_state_and_compact_merge_across_widths() {
        let now_secs = 1_700_000_600;
        let main_wt = sample_wt("/repo/main", Some("main"), true);
        let mut dirty_wt = sample_wt("/wt/dirty", Some("feat/dirty"), false);
        dirty_wt.head = Some("bbbbbbb".into());
        dirty_wt.locked = true;
        let target = BaseRef {
            label: "main".into(),
            oid: "a18f621".into(),
        };

        let mut mgr = WorktreeManager {
            worktrees: vec![main_wt, dirty_wt.clone()],
            merge_target: Some(target.clone()),
            main_checkout_status: Some(MainCheckoutStatus::Clean),
            pos: 1,
            ..WorktreeManager::default()
        };
        insert_sum(
            &mut mgr,
            &dirty_wt,
            WorktreeSummary {
                changes: Metric::Available(GitChanges {
                    modified: 2,
                    additions: 14,
                    removals: 3,
                    ..GitChanges::default()
                }),
                divergence: Metric::Available(Some(BranchDivergence {
                    base: "main".into(),
                    ahead: 2,
                    behind: 0,
                })),
                activity: Metric::Available(ActivityInfo {
                    timestamp: now_secs - 120,
                    source: ActivitySource::Commit,
                    commit_at: Some(now_secs - 120),
                    commit_subject: Some("wip".into()),
                }),
                review: Metric::Available(ReviewSummary::default()),
                review_match: None,
            },
        );
        mgr.details.insert(
            DetailKey {
                path: "/wt/dirty".into(),
                head: dirty_wt.head.clone(),
                target: Some(target),
            },
            WorktreeDetail {
                merge_prediction: Metric::Available(MergePrediction::Conflicts(vec![
                    "app.rs".into(),
                ])),
                ..clean_detail()
            },
        );
        mgr.includes_cache.insert(
            "/wt/dirty".into(),
            IncludeDetails {
                path: "/wt/dirty".into(),
                main: "/repo/main".into(),
                exists: true,
                matched: 1,
                copied: vec![".env".into()],
                hook: HookStatus {
                    state: HookState::On,
                    note: None,
                    needs_update: false,
                },
            },
        );

        // Narrow (55 cols, compact height 17): keeps Branch, compact textual State (Lock), Changes (+14 -3),
        // AND keeps Merge status visible in the compact detail pane even with includes populated!
        let mut f55 = Frame {
            w: 55,
            h: 17,
            ..Frame::default()
        };
        draw_manager_at(&mut f55, &mgr, "/repo/main", "/repo/main", now_secs);
        let out55 = f55.render_text();
        assert!(out55.contains("Branch") && out55.contains("State") && out55.contains("Changes"));
        assert!(
            !out55.contains("Sync") && !out55.contains("Activity") && !out55.contains("Review")
        );
        let row55 = out55.lines().find(|l| l.contains("feat/dirty")).unwrap();
        assert!(row55.contains("Lock"), "{row55}");
        assert!(row55.contains("+14 -3"), "{row55}");
        assert!(out55.contains("Merge Blocked"), "{out55}");

        // Medium (62 cols, compact detail height 17): shows Sync & Changes & Review, omits Activity;
        // compact detail keeps BOTH Includes AND Merge conflict visible!
        let mut f62 = Frame {
            w: 62,
            h: 17,
            ..Frame::default()
        };
        draw_manager_at(&mut f62, &mgr, "/repo/main", "/repo/main", now_secs);
        let out62 = f62.render_text();
        assert!(out62.contains("Sync") && out62.contains("Changes") && !out62.contains("Activity"));
        assert!(out62.contains("1 copied"), "{out62}");
        assert!(out62.contains("Blocked"), "{out62}");

        // Wide (80 cols): Activity appears too.
        let mut f80 = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        draw_manager_at(&mut f80, &mgr, "/repo/main", "/repo/main", now_secs);
        let out80 = f80.render_text();
        assert!(
            out80.contains("Activity") && out80.contains("2m ago"),
            "{out80}"
        );
    }
}
