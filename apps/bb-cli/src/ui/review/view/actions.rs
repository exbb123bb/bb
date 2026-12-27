use super::*;

pub(super) fn reviewers(f: &mut Frame, ui: &Ui, top: usize) -> usize {
    let jobs = ui.jobs();
    let selected = jobs
        .iter()
        .filter(|j| !ui.review.excluded.contains(j.name))
        .count();
    let spinner = SPINNER[ui.review.spinner];
    let running = jobs.iter().filter(|j| j.running).count();
    let mut heading = format!("Reviewers {selected}/{}", jobs.len());
    if running > 0 {
        heading.push_str(&format!("  {spinner} {running} running"));
    }
    let focus = ui.review.reviewers;
    let color = if focus { BLUE } else { MUTED };
    f.key_hint((2, 0), f.w, '?', "Actions", MUTED);
    let mut x = 13;
    for (key, label) in [
        ('b', heading),
        ('m', MODES[ui.review.mode].as_str().into()),
        ('r', "Run selected".into()),
        (
            'B',
            if ui.review.collapsed {
                "Expand"
            } else {
                "Collapse"
            }
            .into(),
        ),
    ] {
        if let Some(end) = f.key_hint((x, 0), f.w, key, &label, color) {
            x = end + 2;
        }
    }
    let n = if ui.review.collapsed {
        0
    } else {
        jobs.len().min(f.h.saturating_sub(top + 8)).min(7)
    };
    let start = ui.review.cursor.saturating_sub(n / 2).min(jobs.len() - n);
    for (i, j) in jobs.into_iter().enumerate().skip(start).take(n) {
        let y = top + i - start;
        let active = focus && i == ui.review.cursor;
        let check = if ui.review.excluded.contains(j.name) {
            "[ ]"
        } else {
            "[✓]"
        };
        let running = j.running;
        let (label, action, tint) = job_row(j);
        let label = if running {
            format!("{spinner} {label}")
        } else {
            label
        };
        f.row_indicator(0, y, active, focus, None);
        f.bold(active || running);
        f.line(2, y, 3, check, color, None);
        f.line_ellipsis(
            6,
            y,
            f.w.saturating_sub(17),
            &label,
            if running {
                BLUE
            } else if active {
                TEXT
            } else {
                MUTED
            },
            None,
        );
        f.bold(false);
        let action_x = f.w.saturating_sub(9);
        f.add_hit(0, action_x, y, Hit::Reviewer(i));
        f.add_hit(action_x, f.w, y, Hit::ReviewerAction(i));
        f.line(action_x, y, 8, action, tint, None);
    }
    top + n
}
