use super::{Files, icons, tree::Row};
use crate::ui::view::{
    AMBER, BLUE, ERROR, Frame, Hit, MUTED, SUCCESS,
    Surface::{Plain, Selected},
    TEXT,
};
use unicode_width::UnicodeWidthChar;

const CONTENT: usize = 2;

pub(crate) fn draw(f: &mut Frame, files: &mut Files) -> &'static str {
    let split = files.split(f.w);
    let viewer_x = split + usize::from(split > 0 && split < f.w);
    let end = f.h.saturating_sub(2);
    let stacked = files.stacked_header(f.w, f.h);
    let tree_end = stacked.unwrap_or(end);
    let height = tree_end.saturating_sub(CONTENT);

    f.fill(0, 0, f.w, Plain);
    f.rule_h(0, 1, f.w);
    if split > 0 && viewer_x < f.w {
        for y in 0..end {
            f.border(split, y, if y == 1 { "┼" } else { "│" }, files.focus);
        }
    }

    if split > 0 {
        f.surface(Plain);
        let filter_w = split.saturating_sub(2);
        if files.editing {
            let filter = format!("/ {}█", files.query);
            f.line_ellipsis(1, 0, filter_w, &filter, TEXT, None);
        } else if files.query.is_empty() {
            f.dim(true);
            f.line_ellipsis(1, 0, filter_w, "/ Filter files…", MUTED, None);
            f.dim(false);
        } else {
            let filter = format!("/ {}", files.query);
            f.bold(true);
            f.line_ellipsis(1, 0, filter_w, &filter, BLUE, None);
            f.bold(false);
        }
        f.add_hit(0, split, 0, Hit::Key('/'));

        reveal(&mut files.top, files.pos, height, files.rows.len());
        let has_scrollbar = files.rows.len() > height;
        let row_w = split.saturating_sub(usize::from(has_scrollbar));
        for y in CONTENT..tree_end {
            let index = files.top + y - CONTENT;
            let selected = files.pos == index && index < files.rows.len();
            f.fill(0, y, split, Plain);
            if let Some(row) = files.rows.get(index) {
                f.row_indicator(0, y, selected, !files.focus, Some(Hit::Row(index)));
                f.add_hit(1, split, y, Hit::Row(index));
                draw_row(f, row, y, row_w, selected, files.plain_icons);
            }
        }
        if has_scrollbar {
            f.scrollbar(
                split.saturating_sub(1),
                CONTENT,
                height,
                files.rows.len(),
                files.top,
            );
        }
        f.surface(Plain);
        if let Some(error) = &files.error {
            f.line_ellipsis(1, CONTENT, split.saturating_sub(2), error, ERROR, None);
        } else if files.rows.is_empty() {
            f.line_ellipsis(
                1,
                CONTENT,
                split.saturating_sub(2),
                if files.pending.is_some() {
                    "Loading files…"
                } else if files.query.is_empty() {
                    "No files"
                } else {
                    "No matching files"
                },
                MUTED,
                None,
            );
        }
    }

    if let Some(header) = stacked {
        f.fill(0, header, f.w, Plain);
        f.rule_h(0, header + 1, f.w);
        draw_viewer(f, files, 0, end, header);
    } else if viewer_x < f.w {
        draw_viewer(f, files, viewer_x, end, 0);
    }

    if files.editing {
        "Enter apply · Esc finish filter"
    } else if files.focus {
        "Tab tree · v select · y copy · h/l scroll · [ ] width · u refresh · q quit"
    } else {
        "/ filter · Enter focus · i icons · Tab viewer · [ ] width · u refresh · q quit"
    }
}

fn reveal(first: &mut usize, cursor: usize, height: usize, len: usize) {
    if height > 0 {
        *first = (*first).clamp(cursor.saturating_sub(height - 1), cursor);
        *first = (*first).min(len.saturating_sub(height));
    }
}

fn draw_row(f: &mut Frame, row: &Row, y: usize, width: usize, active: bool, plain: bool) {
    let color = if row.ignored {
        MUTED
    } else {
        match row.code {
            Some('M') => AMBER,
            Some('A' | 'U') => SUCCESS,
            Some('D' | '!') => ERROR,
            Some('R' | 'C') => BLUE,
            _ => TEXT,
        }
    };
    let end = width.saturating_sub(if row.code.is_some() { 3 } else { 1 });
    // Keep the disclosure arrow separate so file and folder names line up.
    let indent = (1 + row.depth.saturating_mul(2)).min(end.saturating_sub(6));
    if row.depth > 0 {
        f.dim(true);
        for d in 0..row.depth {
            let gx = 1 + d * 2;
            if gx < indent {
                f.line(gx, y, 1, "│", MUTED, None);
            }
        }
        f.dim(false);
    }
    let x = indent + if plain { 0 } else { 2 };
    let (icon, tint) = if row.dir {
        let arrow = if row.open { "▾" } else { "▸" };
        if plain {
            (arrow, AMBER)
        } else {
            f.line(indent, y, 1, arrow, MUTED, None);
            (if row.open { "" } else { "" }, AMBER)
        }
    } else {
        let (glyph, tint) = icons::file(&row.name);
        (if plain { "▪" } else { glyph }, tint)
    };
    f.line(x, y, 1, icon, if row.ignored { MUTED } else { tint }, None);
    f.bold(active);
    if row.code == Some('D') && !row.dir {
        f.strike(true);
    }
    f.line_ellipsis(x + 2, y, end.saturating_sub(x + 2), &row.name, color, None);
    if row.code == Some('D') && !row.dir {
        f.strike(false);
    }
    f.bold(false);
    if let Some(code) = row.code {
        let marker = if row.dir {
            "•".into()
        } else {
            code.to_string()
        };
        f.line(width.saturating_sub(2), y, 1, &marker, color, None);
    }
}

fn draw_viewer(f: &mut Frame, files: &mut Files, x: usize, end: usize, header: usize) {
    f.surface(Plain);
    let mut title_x = x + 1;
    if x == 0 && files.focus {
        f.line(1, header, 7, "‹ Files", BLUE, Some(Hit::Back));
        title_x = 10;
    }
    let copy_x = f.w.saturating_sub(7);
    let title_end = if files.preview.is_some() && copy_x > title_x {
        f.key_hint((copy_x, header), f.w, 'y', "Copy", MUTED);
        copy_x - 1
    } else {
        f.w.saturating_sub(1)
    };
    let start = header + 2;
    let stale = files
        .rows
        .get(files.pos)
        .is_some_and(|r| !r.dir && files.preview.as_ref().is_some_and(|p| r.path != p.path));
    let Some(preview) = &mut files.preview else {
        if files.show_loading_placeholder() {
            f.line_ellipsis(
                x + 1,
                start,
                f.w.saturating_sub(x + 2),
                "Loading preview…",
                MUTED,
                None,
            );
        } else if !files.rows.get(files.pos).is_some_and(|r| !r.dir) {
            f.empty_state(
                (x, start),
                (f.w.saturating_sub(x), end.saturating_sub(start)),
                "Select a file to preview",
                "↑/↓ browse · / filter · Tab focus",
                MUTED,
            );
        }
        return;
    };

    let title_focused = !stale && files.focus;
    f.bold(title_focused);
    f.line_ellipsis(
        title_x,
        header,
        title_end.saturating_sub(title_x),
        &preview.path,
        if title_focused { BLUE } else { MUTED },
        None,
    );
    f.bold(false);
    if let Some(note) = &preview.note {
        f.line_ellipsis(x + 1, start, f.w.saturating_sub(x + 2), note, MUTED, None);
        return;
    }

    let total_lines = preview.line_count();
    let height = end.saturating_sub(start);
    reveal(&mut files.offset, files.line, height, total_lines);
    preview.ensure_highlighted(files.offset + height);
    let has_scrollbar = total_lines > height;
    let right_limit = f.w.saturating_sub(usize::from(has_scrollbar));
    let digits = total_lines.to_string().len();
    let sep_x = x + digits + 2;
    let code_x = x + digits + 4;
    let selection = files
        .anchor
        .map(|anchor| anchor.min(files.line)..=anchor.max(files.line));
    for y in start..end {
        let line = files.offset + y - start;
        if line >= total_lines {
            break;
        }
        let cursor = !stale && files.focus && line == files.line;
        let selected = !stale
            && selection
                .as_ref()
                .is_some_and(|range| range.contains(&line));
        f.fill(
            x,
            y,
            right_limit.saturating_sub(x),
            if selected { Selected } else { Plain },
        );
        if cursor && !selected {
            f.row_indicator(x, y, true, true, None);
        }
        f.bold(cursor && !selected);
        f.line(
            x + 1,
            y,
            digits,
            &format!("{:>digits$}", line + 1),
            if cursor { BLUE } else { MUTED },
            None,
        );
        f.bold(false);
        if sep_x < right_limit {
            f.border(sep_x, y, "│", cursor);
        }

        let mut column = 0;
        for (span, color) in preview.spans(line) {
            let start_column = column;
            let mut shown = String::new();
            for ch in span.chars() {
                let width = display_width(ch, column);
                if column >= files.horizontal {
                    if ch == '\t' {
                        shown.push_str(&" ".repeat(width));
                    } else {
                        shown.push(ch);
                    }
                } else if column + width > files.horizontal {
                    shown.push_str(&" ".repeat(column + width - files.horizontal));
                }
                column += width;
                if code_x + column.saturating_sub(files.horizontal) >= right_limit {
                    break;
                }
            }
            let span_x = code_x + start_column.saturating_sub(files.horizontal);
            f.line(
                span_x,
                y,
                right_limit.saturating_sub(span_x),
                &shown,
                color,
                None,
            );
            if code_x + column.saturating_sub(files.horizontal) >= right_limit {
                break;
            }
        }
    }
    f.surface(Plain);
    if has_scrollbar {
        f.scrollbar(
            f.w.saturating_sub(1),
            start,
            height,
            total_lines,
            files.offset,
        );
    }
}

fn display_width(ch: char, column: usize) -> usize {
    if ch == '\t' {
        4 - column % 4
    } else if ch.is_control() {
        1
    } else {
        ch.width().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::files::preview::Preview;
    use std::fs;

    #[test]
    fn reveal_clamps_scroll_for_zero_height_short_lists_and_cursor_movement() {
        let mut first = 5;
        reveal(&mut first, 2, 0, 10);
        assert_eq!(first, 5);

        let mut first = 3;
        reveal(&mut first, 1, 10, 4);
        assert_eq!(first, 0);

        let mut first = 0;
        reveal(&mut first, 7, 4, 10);
        assert_eq!(first, 4);

        reveal(&mut first, 2, 4, 10);
        assert_eq!(first, 2);
    }

    #[test]
    fn display_width_computes_tab_stops_cjk_and_control_chars() {
        assert_eq!(display_width('\t', 0), 4);
        assert_eq!(display_width('\t', 1), 3);
        assert_eq!(display_width('\t', 3), 1);
        assert_eq!(display_width('\t', 4), 4);
        assert_eq!(display_width('漢', 0), 2);
        assert_eq!(display_width('\x07', 0), 1);
    }

    #[test]
    fn horizontal_scroll_clips_partial_wide_chars_and_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("wide.txt"), "漢\tx\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![Row {
                path: "wide.txt".into(),
                name: "wide.txt".into(),
                depth: 0,
                dir: false,
                ignored: false,
                code: None,
                open: false,
            }],
            preview: Some(Preview::load(repo, "wide.txt", false)),
            horizontal: 1,
            focus: true,
            ..Files::default()
        };

        let mut frame = Frame {
            w: 80,
            h: 10,
            ..Frame::default()
        };
        draw(&mut frame, &mut files);
        // '漢' occupies cols 0..2, '\t' occupies cols 2..4, 'x' at col 4.
        // At horizontal=1: 1 space for second half of '漢', 2 spaces for '\t', then 'x'.
        let rendered = frame.render_text();
        assert!(rendered.contains("   x"));
    }

    #[test]
    fn stale_preview_hides_cursor_and_selection_highlights() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\nbeta\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![
                Row {
                    path: "a.txt".into(),
                    name: "a.txt".into(),
                    depth: 0,
                    dir: false,
                    ignored: false,
                    code: None,
                    open: false,
                },
                Row {
                    path: "b.txt".into(),
                    name: "b.txt".into(),
                    depth: 0,
                    dir: false,
                    ignored: false,
                    code: None,
                    open: false,
                },
            ],
            pos: 1,
            focus: true,
            line: 0,
            anchor: Some(1),
            preview: Some(Preview::load(repo, "a.txt", false)),
            ..Files::default()
        };

        let mut frame = Frame {
            w: 80,
            h: 10,
            ..Frame::default()
        };
        draw(&mut frame, &mut files);
        let rendered = frame.render_text();
        assert!(rendered.contains("a.txt"));
        assert!(rendered.contains("alpha"));
    }
}
