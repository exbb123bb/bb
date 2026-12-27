use super::super::components::viewport;
use super::*;

fn split_path(path: &str) -> (&str, Option<&str>) {
    match path.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (name, Some(dir)),
        _ => (path, None),
    }
}

impl Changes {
    pub(in crate::ui) fn draw(&self, f: &mut Frame) -> &'static str {
        let w = f.w;
        let bottom = f.h.saturating_sub(2);
        if let Some(dialog) = &self.dialog {
            return self.draw_dialog(f, dialog);
        }

        f.fill(0, 0, w, Plain);
        let mut x = 2;
        for (mode, key, label) in COMPARISONS {
            let active = mode == self.comparison;
            let text = if active {
                format!("● {key} {label}")
            } else {
                format!("{key} {label}")
            };
            let width = text.width();
            f.bold(active);
            f.line(
                x,
                0,
                width,
                &text,
                if active { BLUE } else { MUTED },
                Some(Hit::Key(key)),
            );
            f.bold(false);
            x += width + 2;
        }
        if x < w {
            f.dim(true);
            f.line(x, 0, 1, "│", MUTED, None);
            f.dim(false);
            x += 2;
        }
        if self.comparison == Comparison::Local {
            let actions: &[(char, &str, _)] = match self.rows.get(self.file).map(Row::group) {
                Some(Group::Unstaged) => &[('s', "Stage", SUCCESS), ('d', "Discard", ERROR)],
                Some(Group::Staged) => &[('u', "Unstage", TEXT)],
                Some(Group::Conflict) if self.entry().is_some() => &[
                    ('o', "Current", TEXT),
                    ('t', "Incoming", TEXT),
                    ('b', "Both", TEXT),
                    ('s', "Stage", SUCCESS),
                    ('x', "Delete", ERROR),
                ],
                _ => &[],
            };
            for &(key, label, color) in [('c', "Commit", SUCCESS)].iter().chain(actions) {
                let Some(end) = f.key_hint((x, 0), w, key, label, color) else {
                    break;
                };
                x = end + 2;
            }
        } else {
            f.line(x, 0, w.saturating_sub(x), "Read only", MUTED, None);
            x += 11;
        }
        if self.entry().is_some_and(|e| e.group != Group::Conflict) {
            let label = if self.expanded { "Collapse" } else { "Expand" };
            f.key_hint((x, 0), w, 'e', label, TEXT);
        }

        let split = if w >= 76 { (w / 3).clamp(24, 45) } else { 0 };
        self.split.set(split);

        f.rule_h(0, 1, w);
        if split > 0 {
            f.border(split - 1, 1, "┬", false);
        }

        let visible = bottom.saturating_sub(3);
        self.page.set(visible);
        if split > 0 || !self.in_diff {
            self.draw_files(f, if split > 0 { split - 1 } else { w }, visible);
        }
        if split > 0 {
            f.surface(Plain);
            for y in 2..bottom {
                f.border(split - 1, y, "│", self.in_diff);
            }
        }
        if split > 0 || self.in_diff {
            self.draw_diff(f, split, visible);
        }
        if self.comparison == Comparison::Local {
            if self.in_diff
                && self
                    .entry()
                    .is_some_and(|entry| entry.group == Group::Unstaged)
            {
                "? Help · Tab focus · s stage line/selection · g stage group"
            } else {
                "? Help · Tab focus · s stage · u unstage · d discard"
            }
        } else {
            "? Help · Tab focus · e context · r refresh"
        }
    }

    fn draw_files(&self, f: &mut Frame, width: usize, visible: usize) {
        f.fill(0, 2, width, Plain);
        f.bold(!self.in_diff);
        f.line(
            1,
            2,
            width.saturating_sub(2),
            "Files",
            if self.in_diff { MUTED } else { BLUE },
            None,
        );
        f.bold(false);
        let has_scroll = self.rows.len() > visible && visible > 0;
        let content_w = if has_scroll {
            width.saturating_sub(1)
        } else {
            width
        };
        let start = viewport(self.file, visible, self.rows.len());
        for (i, row) in self.rows.iter().enumerate().skip(start).take(visible) {
            let y = 3 + i - start;
            let active = i == self.file;
            f.fill(0, y, content_w, Plain);
            f.row_indicator(0, y, active, !self.in_diff, Some(Hit::Row(i)));
            match row {
                Row::Group(group, count, stats) => {
                    let (label, color) = match group {
                        Group::Conflict => ("Merge Changes", AMBER),
                        Group::Staged => ("Staged Changes", SUCCESS),
                        Group::Unstaged => ("Changes", TEXT),
                    };
                    let max_w = content_w.saturating_sub(2);
                    let heading = format!("{label}  {count}");
                    f.bold(true);
                    f.line_ellipsis(1, y, max_w, &heading, color, None);
                    f.bold(false);
                    let mut x = 1 + heading.width() + 2;
                    let right = 1 + max_w;
                    if stats.additions > 0 && x < right {
                        let text = format!("+{}", stats.additions);
                        let w = text.width();
                        if x + w <= right {
                            f.line(x, y, w, &text, SUCCESS, None);
                            x += w + 1;
                        }
                    }
                    if stats.removals > 0 && x < right {
                        let text = format!("-{}", stats.removals);
                        let w = text.width();
                        if x + w <= right {
                            f.line(x, y, w, &text, ERROR, None);
                        }
                    }
                }
                Row::File(entry) => {
                    let color = match entry.code {
                        'D' => ERROR,
                        'A' | 'U' => SUCCESS,
                        _ => AMBER,
                    };
                    f.bold(active);
                    f.line(2, y, 1, &entry.code.to_string(), color, None);
                    let avail = content_w.saturating_sub(5);
                    let (name, dir) = split_path(&entry.path);
                    f.line_ellipsis(4, y, avail, name, TEXT, None);
                    f.bold(false);
                    let used = name.width();
                    if used + 1 < avail {
                        let secondary = if let Some(from) = &entry.from {
                            let (old_name, _) = split_path(from);
                            if old_name == name {
                                Some(format!("← {from}"))
                            } else {
                                Some(format!("← {old_name}"))
                            }
                        } else {
                            dir.map(str::to_owned)
                        };
                        if let Some(sec) = secondary {
                            f.dim(true);
                            f.line_ellipsis(
                                4 + used + 1,
                                y,
                                avail.saturating_sub(used + 1),
                                &sec,
                                MUTED,
                                None,
                            );
                            f.dim(false);
                        }
                    }
                }
            }
            f.add_hit(0, content_w, y, Hit::Row(i));
        }
        if has_scroll {
            f.scrollbar(width.saturating_sub(1), 3, visible, self.rows.len(), start);
        }
        if self.rows.is_empty() {
            f.surface(Plain);
            if let Some(error) = &self.error {
                f.line_ellipsis(1, 3, width.saturating_sub(2), error, ERROR, None);
            } else {
                f.empty_state(
                    (0, 3),
                    (width, visible),
                    "No changes",
                    "Working tree is clean",
                    MUTED,
                );
            }
        }
    }

    fn draw_dialog(&self, f: &mut Frame, dialog: &Dialog) -> &'static str {
        let width = f.w.saturating_sub(4);
        f.fill(0, 1, f.w, Plain);
        let title = match dialog {
            Dialog::Help => "Changes shortcuts",
            Dialog::Confirm(..) => "Confirm Git action",
            Dialog::Commit(_) => "Commit staged changes",
        };
        f.line(2, 1, width, title, BLUE, None);
        f.surface(Plain);
        match dialog {
            Dialog::Help => {
                let rows = [
                    "1 Local · 2 Branch · 3 Last commit · m cycle",
                    "Tab focus · j/k navigate · h/l pan · e full context",
                    "Space or click a changed line to select it",
                    "s stage file in list, line in diff, or selection · g stage group",
                    "u unstage · d discard · uppercase for group",
                    "o current · t incoming · b both · uppercase for all blocks",
                    "s stage resolved conflict · x accept deletion",
                    "c commit · Ctrl-S submit · r refresh · q quit",
                ];
                for (i, row) in rows.iter().enumerate().take(f.h.saturating_sub(5)) {
                    f.line_ellipsis(2, i + 3, width, row, TEXT, None);
                }
                "Esc close"
            }
            Dialog::Confirm(_, label) => {
                for (i, row) in crate::ui::frame::wrap(label, width)
                    .iter()
                    .enumerate()
                    .take(f.h.saturating_sub(6))
                {
                    f.line(2, 3 + i, width, row, AMBER, None);
                }
                let y = f.h.saturating_sub(3);
                f.line(2, y, width, "Y Confirm", AMBER, Some(Hit::Key('Y')));
                f.line(
                    14,
                    y,
                    width.saturating_sub(12),
                    "Cancel",
                    MUTED,
                    Some(Hit::Back),
                );
                "Y confirm · Esc cancel"
            }
            Dialog::Commit(editor) => editor.draw(f, width),
        }
    }
}
