use super::*;

pub(super) fn draw(f: &mut Frame, ui: &mut Ui) {
    let w = f.w;
    let h = f.h;

    f.surface(Plain);
    f.fill(0, 0, w, Plain);

    let warning = coverage::banner(ui);
    let rule_y = if let Some(msg) = &warning {
        f.fill(0, 1, w, Plain);
        let max_x = w.saturating_sub(2);
        let suffix = " · ";
        let hint_label = "Show paths";
        let hint_w = suffix.width() + 2 + hint_label.width();
        let avail_msg = max_x.saturating_sub(4);
        let msg_w = avail_msg.saturating_sub(if avail_msg > hint_w + 10 { hint_w } else { 0 });
        f.bold(true);
        f.line(2, 1, 1, "⚠", AMBER, None);
        f.bold(false);
        let clipped = truncate(msg, msg_w);
        f.line(4, 1, msg_w, &clipped, AMBER, None);
        let mut bx = 4 + clipped.width();
        if bx + hint_w <= max_x {
            f.dim(true);
            f.line(bx, 1, suffix.width(), suffix, MUTED, None);
            f.dim(false);
            bx += suffix.width();
            f.key_hint((bx, 1), max_x, 'w', hint_label, AMBER);
        }
        f.add_hit(0, w, 1, Hit::Key('w'));
        2
    } else {
        1
    };

    let rule_y = actions::reviewers(f, ui, rule_y);
    let top = rule_y + 1;
    let footer = h - 2;
    if ui.review.rows.is_empty() {
        f.rule_h(0, rule_y, w);
        f.dx = 0;
        f.dy = top;
        detail::draw(f, ui, footer);
        draw_footer(f, ui, footer, false, 0);
        return;
    }
    let wide = w >= 88;
    let lw = if wide { w * 38 / 100 } else { w };
    let height = if wide {
        footer.saturating_sub(top)
    } else {
        footer.saturating_sub(top) / 2
    };
    let list_width = lw.saturating_sub(usize::from(wide));

    f.rule_h(0, rule_y, w);
    if wide {
        f.border(list_width, rule_y, "┬", false);
    }

    for y in top..footer {
        if wide || y < top + height {
            f.fill(0, y, list_width, Plain);
        }
        if wide {
            f.border(list_width, y, "│", ui.review.detail);
        }
    }

    let mut hx = 2;
    f.bold(true);
    let heading = "Findings";
    f.line(
        hx,
        top,
        list_width.saturating_sub(hx + 1),
        heading,
        if ui.review.detail || ui.review.reviewers {
            MUTED
        } else {
            BLUE
        },
        None,
    );
    f.bold(false);
    hx += heading.width();
    let count_str = format!(" ({})", ui.review.rows.len());
    f.line(
        hx,
        top,
        list_width.saturating_sub(hx + 1),
        &count_str,
        MUTED,
        None,
    );
    let breather = usize::from(height >= 7);
    let list_start = top + 1 + breather;
    let avail = (top + height).saturating_sub(list_start);
    let step = match avail {
        9.. => 3,
        4.. => 2,
        _ => 1,
    };
    let n = (avail / step).max(1);
    let start = ui
        .review
        .index
        .saturating_sub(n / 2)
        .min(ui.review.rows.len().saturating_sub(n));

    let multi_mode = ui
        .review
        .rows
        .iter()
        .map(|r| r.mode.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len()
        > 1;

    for (i, r) in ui.review.rows.iter().enumerate().skip(start).take(n) {
        let active = i == ui.review.index;
        let y = list_start + (i - start) * step;
        if y >= top + height {
            break;
        }
        let (sev_label, sev_color) = severity_style(r.severity.as_str());
        let row_lines = step.min(2).min((top + height).saturating_sub(y));
        for row_y in y..y + row_lines {
            f.fill(0, row_y, list_width, Plain);
            f.row_indicator(
                0,
                row_y,
                active,
                !ui.review.detail && !ui.review.reviewers,
                Some(Hit::Row(i)),
            );
            f.add_hit(1, list_width, row_y, Hit::Row(i));
        }

        let title_x = if step == 1 { sev_label.width() + 4 } else { 2 };
        if step == 1 {
            f.bold(true);
            f.line(2, y, sev_label.width(), sev_label, sev_color, None);
            f.bold(false);
        }
        f.bold(active);
        f.line_ellipsis(
            title_x,
            y,
            list_width.saturating_sub(title_x + 2),
            r.title.as_str(),
            TEXT,
            None,
        );
        f.bold(false);

        if step > 1 && y + 1 < top + height {
            let meta_y = y + 1;
            let decision = decision_style(r.mark.as_str());
            let badge_reserve = decision.map_or(0, |(label, _, _)| label.width() + 2);
            if let Some((badge, color, bold)) = decision {
                let bx = list_width.saturating_sub(2 + badge.width());
                f.bold(bold);
                f.line(bx, meta_y, badge.width(), badge, color, None);
                f.bold(false);
            }
            f.bold(true);
            f.line(2, meta_y, sev_label.width(), sev_label, sev_color, None);
            f.bold(false);

            let meta_x = 2 + sev_label.width();
            let reviewer = r.reviewer.as_str().trim_start_matches("reviewer-");
            let mode_part = if multi_mode {
                format!(" · {}", r.mode.as_str())
            } else {
                String::new()
            };
            let metadata = format!(" · {reviewer}{mode_part}{}", flags(&r.guard));
            let meta_w = list_width.saturating_sub(meta_x + 2 + badge_reserve);
            f.line_ellipsis(meta_x, meta_y, meta_w, &metadata, MUTED, None);
        }
    }

    if ui.review.rows.len() > n {
        f.scrollbar(
            list_width.saturating_sub(1),
            list_start,
            avail,
            ui.review.rows.len() * step,
            start * step,
        );
    }

    f.dx = if wide { lw } else { 0 };
    f.dy = if wide { top } else { top + height + 1 };
    f.surface(Plain);
    if !wide {
        if ui.review.detail {
            f.line(0, f.dy - 1, w, &"─".repeat(w), BLUE, None);
        } else {
            f.rule_h(0, f.dy - 1, w);
        }
    }
    for y in f.dy..footer {
        f.fill(f.dx, y, w.saturating_sub(f.dx), Plain);
    }
    detail::draw(f, ui, footer);

    draw_footer(f, ui, footer, wide, list_width);
}
fn draw_footer(f: &mut Frame, ui: &Ui, footer: usize, wide: bool, list_width: usize) {
    let (w, h) = (f.w, f.h);
    f.rule_h(0, footer, w);
    if wide {
        f.border(list_width, footer, "┴", false);
    }
    f.fill(0, h - 1, w, Plain);
    let mut fx = 2;
    let max_fx = w.saturating_sub(2);
    if let Some((badge, color)) = status_badge(&ui.message) {
        let bw = badge.width().min(max_fx.saturating_sub(fx));
        f.bold(true);
        f.line_ellipsis(fx, h - 1, bw, &badge, color, None);
        f.bold(false);
        fx += bw + 1;
        if fx + 2 < max_fx {
            f.dim(true);
            f.line(fx, h - 1, 1, "·", MUTED, None);
            f.dim(false);
            fx += 2;
        }
    }
    let footer_keys: &[(char, &str)] = if ui.review.reviewers {
        &[
            (' ', "Toggle"),
            (
                '\n',
                if ui.jobs().get(ui.review.cursor).is_some_and(|j| j.running) {
                    "Cancel"
                } else {
                    "Run one"
                },
            ),
            ('A', "Toggle all"),
            ('r', "Run selected"),
            ('?', "More"),
        ]
    } else if ui.review.rows.is_empty() {
        &[('b', "Reviewers"), ('r', "Run selected"), ('?', "More")]
    } else if ui.review.detail {
        &[
            ('j', "Down"),
            ('k', "Up"),
            ('f', "Queue"),
            ('d', "Dismiss"),
            ('n', "Note"),
            ('e', "Diff"),
            ('?', "More"),
        ]
    } else {
        &[
            ('f', "Queue"),
            ('d', "Dismiss"),
            ('n', "Note"),
            ('e', "Diff"),
            ('v', "Fix queued"),
            ('?', "More"),
        ]
    };
    for &(key, label) in footer_keys {
        if let Some(next_x) = f.key_hint((fx, h - 1), max_fx, key, label, MUTED) {
            fx = next_x + 2;
        } else {
            break;
        }
    }
    let focus_label = if ui.review.reviewers {
        "Findings"
    } else if ui.review.detail {
        "Reviewers"
    } else {
        "Detail"
    };
    let focus_w = 3 + 1 + focus_label.width();
    if fx + focus_w + 2 <= max_fx {
        let tx = max_fx.saturating_sub(focus_w);
        f.bold(true);
        f.line(tx, h - 1, 3, "Tab", BLUE, None);
        f.bold(false);
        f.line(tx + 4, h - 1, focus_label.width(), focus_label, MUTED, None);
    }
}
