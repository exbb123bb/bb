use super::*;

enum DetailRow {
    Text(String, crossterm::style::Color, bool),
    RichText(String),
    Meta(
        &'static str,
        crossterm::style::Color,
        Option<(&'static str, crossterm::style::Color, bool)>,
        String,
    ),
    Rule,
    DiffLine(String, crossterm::style::Color),
    CalloutHeading(&'static str),
    CalloutLine(String),
}

fn detail(ui: &Ui, width: usize) -> Vec<DetailRow> {
    let mut rows = Vec::new();
    let add = |rows: &mut Vec<_>, text: &str, color, bold| {
        rows.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| DetailRow::Text(line, color, bold)),
        );
    };
    let Ok(r) = ui.row() else {
        return rows;
    };
    add(&mut rows, r.title.as_str(), TEXT, true);
    let (sev_label, sev_color) = severity_style(r.severity.as_str());
    let decision = decision_style(r.mark.as_str());
    let meta_tail = format!(
        "{} · {}{}",
        r.mode.as_str(),
        r.reviewer.as_str().trim_start_matches("reviewer-"),
        flags(&r.guard),
    );
    rows.push(DetailRow::Meta(sev_label, sev_color, decision, meta_tail));
    rows.push(DetailRow::Rule);

    let excerpt = ui
        .review
        .excerpt
        .as_ref()
        .filter(|(key, _)| *key == excerpt_key(ui.snapshot.comparison(r.mode), &r.guard));
    if let Some((_, excerpt)) = excerpt {
        add(&mut rows, "", TEXT, false);
        add(&mut rows, "File diff", BLUE, true);
        for line in excerpt.lines() {
            let color = match line.as_bytes().first() {
                Some(b'+') => SUCCESS,
                Some(b'-') => ERROR,
                _ => MUTED,
            };
            for wrapped in wrap(line, width.saturating_sub(2)) {
                rows.push(DetailRow::DiffLine(wrapped, color));
            }
        }
    }

    if let Some(sections) = r.sections() {
        for (k, v) in sections {
            let heading = match k.as_str() {
                "excess" => "What can be simplified",
                "case" => "Why it matters",
                _ => k,
            };
            add(&mut rows, "", TEXT, false);
            add(&mut rows, heading, BLUE, true);
            rows.extend(wrap(s(v), width).into_iter().map(DetailRow::RichText));
        }
    }
    if let Some(suggestion) = r.suggestion() {
        add(&mut rows, "", TEXT, false);
        rows.push(DetailRow::CalloutHeading("Suggested change"));
        rows.extend(
            wrap(suggestion, width.saturating_sub(3))
                .into_iter()
                .map(DetailRow::CalloutLine),
        );
    }
    let note = r.note();
    if !note.is_empty() {
        add(&mut rows, "", TEXT, false);
        add(&mut rows, "Note", AMBER, true);
        add(&mut rows, note, TEXT, false);
    }
    rows
}

fn draw_no_reviewers(f: &mut Frame, pane_w: usize, pane_h: usize) {
    let x = f.dx + 2;
    let width = pane_w.saturating_sub(4);
    if width == 0 || pane_h == 0 {
        return;
    }
    let sections: &[(&str, crossterm::style::Color, bool)] = &[
        ("No reviewers installed", AMBER, true),
        ("", TEXT, false),
        (
            "bb discovers reviewer Markdown files with `ai-review: reviewer` frontmatter from:",
            TEXT,
            false,
        ),
        (
            "  Project   .claude/agents/ · .codex/agents/ · .agents/agents/",
            MUTED,
            false,
        ),
        (
            "  User      ~/.claude/agents/ · ~/.codex/agents/ · ~/.gemini/config/agents/",
            MUTED,
            false,
        ),
        ("", TEXT, false),
        ("Minimal reviewer example", BLUE, true),
        ("  ---", MUTED, false),
        ("  ai-review: reviewer", MUTED, false),
        ("  name: reviewer-bugs", MUTED, false),
        (
            "  description: Find logic bugs and edge cases",
            MUTED,
            false,
        ),
        ("  ---", MUTED, false),
        ("  Review the diff for bugs and edge cases.", MUTED, false),
        ("", TEXT, false),
        ("Press u to refresh after adding a reviewer.", MUTED, false),
    ];
    let mut lines = Vec::new();
    for &(text, color, bold) in sections {
        if text.is_empty() {
            lines.push((String::new(), color, bold));
        } else {
            for wrapped in wrap(text, width) {
                lines.push((wrapped, color, bold));
            }
        }
    }
    let start_y = f.dy + pane_h.saturating_sub(lines.len()) / 2;
    for (i, (line, color, bold)) in lines.into_iter().enumerate() {
        let y = start_y + i;
        if y >= f.dy + pane_h {
            break;
        }
        if !line.is_empty() {
            f.bold(bold);
            f.line(x, y, width, &line, color, None);
            f.bold(false);
        }
    }
}

pub(super) fn draw(f: &mut Frame, ui: &mut Ui, footer: usize) {
    let w = f.w;
    let pane_w = w.saturating_sub(f.dx);
    let pane_h = footer.saturating_sub(f.dy);
    let Ok(r) = ui.row() else {
        let has_valid_comparison = MODES
            .iter()
            .any(|m| !ui.snapshot.comparison(*m)["error"].is_string());
        let has_reviewers = MODES
            .iter()
            .any(|m| !items(&ui.snapshot.comparison(*m)["reviewers"]).is_empty());
        if !ui.snapshot.is_loading()
            && ui.review.filter.is_empty()
            && has_valid_comparison
            && !has_reviewers
        {
            draw_no_reviewers(f, pane_w, pane_h);
            return;
        }
        let warning = (!ui.snapshot.is_loading())
            .then(|| coverage::banner(ui))
            .flatten();
        let current_comp = MODES.iter().find_map(|m| {
            let snap = ui.snapshot.comparison(*m);
            if snap["error"].is_string() {
                return None;
            }
            let has_current = items(&snap["reviewers"])
                .iter()
                .any(|v| v["ran"] == true && v["stale"] != true);
            has_current.then(|| {
                let tracked = snap["coverage"]["trackedCount"]
                    .as_u64()
                    .or_else(|| snap["fileCount"].as_u64())
                    .unwrap_or(0) as usize;
                let reviewed = snap["coverage"]["reviewedCount"].as_u64().unwrap_or(0) as usize;
                (*m, tracked, reviewed)
            })
        });
        let has_stale = MODES.iter().any(|m| {
            items(&ui.snapshot.comparison(*m)["reviewers"])
                .iter()
                .any(|v| v["ran"] == true && v["stale"] == true)
        });
        let (title, subtitle, color) = if !ui.review.filter.is_empty() {
            (
                "No matching findings".to_owned(),
                "No findings for this reviewer · V filter".to_owned(),
                MUTED,
            )
        } else if let Some((mode, tracked, reviewed)) = current_comp {
            if reviewed > 0 {
                let noun = if reviewed == 1 { "file" } else { "files" };
                (
                    format!(
                        "✓ Clean review · {} · {reviewed} tracked {noun} reviewed",
                        mode.as_str()
                    ),
                    "No findings · r run all · V filter".to_owned(),
                    SUCCESS,
                )
            } else if tracked > 0 {
                (
                    format!("No files reviewed · {}", mode.as_str()),
                    "All changed files were skipped by reviewer globs · w coverage".to_owned(),
                    AMBER,
                )
            } else {
                (
                    format!("✓ Clean review · {}", mode.as_str()),
                    "No findings · r run all · V filter".to_owned(),
                    SUCCESS,
                )
            }
        } else if has_stale {
            (
                "Review out of date".to_owned(),
                "Changes since last review · r run all · V filter".to_owned(),
                AMBER,
            )
        } else if ui.snapshot.is_loading() {
            ("Loading reviews…".to_owned(), String::new(), MUTED)
        } else {
            (
                "No runs yet".to_owned(),
                "Press r to run a review".to_owned(),
                MUTED,
            )
        };
        let warn_line = warning.map(|warn| format!("{warn} · w Show paths"));
        f.empty_state_with_action(
            (f.dx, f.dy),
            (pane_w, pane_h),
            &title,
            warn_line
                .as_deref()
                .map(|line| (line, AMBER, Some(Hit::Key('w')))),
            &subtitle,
            color,
        );
        return;
    };

    let detail_width = w.saturating_sub(f.dx + 4).max(1);
    let loc = location(&r.guard);
    let heading = if loc.is_empty() { "Details" } else { &loc };
    f.bold(true);
    f.line_ellipsis(
        f.dx + 2,
        f.dy,
        detail_width,
        heading,
        if ui.review.detail { BLUE } else { MUTED },
        None,
    );
    f.bold(false);

    let breather = usize::from(pane_h >= 7);
    let content_y = f.dy + 1 + breather;
    let visible = footer.saturating_sub(content_y);
    let rows = detail(ui, detail_width);
    ui.review.offset = ui.review.offset.min(rows.len().saturating_sub(visible));
    for (i, row) in rows.iter().skip(ui.review.offset).take(visible).enumerate() {
        let x = f.dx + 2;
        let y = content_y + i;
        match row {
            DetailRow::Text(text, color, bold) => {
                f.bold(*bold);
                f.line(x, y, detail_width, text, *color, None);
                f.bold(false);
            }
            DetailRow::RichText(text) => {
                f.inline_code_line(x, y, detail_width, text);
            }
            DetailRow::Meta(sev, sev_color, decision, tail) => {
                let mut mx = x;
                let max_x = x + detail_width;
                f.bold(true);
                f.line(mx, y, max_x.saturating_sub(mx), sev, *sev_color, None);
                f.bold(false);
                mx += sev.width();
                if let Some((badge, bcolor, bbold)) = decision {
                    f.line(mx, y, max_x.saturating_sub(mx), " · ", MUTED, None);
                    mx += 3;
                    f.bold(*bbold);
                    f.line(mx, y, max_x.saturating_sub(mx), badge, *bcolor, None);
                    f.bold(false);
                    mx += badge.width();
                }
                let rest = format!(" · {tail}");
                f.line_ellipsis(mx, y, max_x.saturating_sub(mx), &rest, MUTED, None);
            }
            DetailRow::Rule => {
                f.rule_h(x, y, detail_width);
            }
            DetailRow::DiffLine(text, color) => {
                f.line(x + 1, y, detail_width.saturating_sub(2), text, *color, None);
            }
            DetailRow::CalloutHeading(heading) => {
                f.line(x, y, 1, "▎", SUCCESS, None);
                f.bold(true);
                f.line(
                    x + 2,
                    y,
                    detail_width.saturating_sub(3),
                    heading,
                    SUCCESS,
                    None,
                );
                f.bold(false);
            }
            DetailRow::CalloutLine(text) => {
                f.line(x, y, 1, "▎", SUCCESS, None);
                f.inline_code_line(x + 2, y, detail_width.saturating_sub(3), text);
            }
        }
    }

    if rows.len() > visible {
        f.scrollbar(
            w.saturating_sub(1),
            content_y,
            visible,
            rows.len(),
            ui.review.offset,
        );
    }
}
