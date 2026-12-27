use super::*;
use crate::ui::components::viewport;
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

pub(super) struct DiffLine {
    start: usize,
    end: usize,
    pub(super) number: Option<usize>,
}

#[derive(Default)]
pub(super) struct DiffIndex {
    text_len: usize,
    pub(super) lines: Vec<DiffLine>,
    pub(super) max_width: usize,
    pub(super) first_hunk: Option<usize>,
}

impl DiffIndex {
    pub(super) fn build(text: &str, conflict: bool) -> Self {
        let mut lines = Vec::new();
        let mut max_width = 0usize;
        let mut first_hunk = None;
        let mut numbers = None;
        let base_ptr = text.as_ptr() as usize;
        for (idx, line) in text.lines().enumerate() {
            let start = line.as_ptr() as usize - base_ptr;
            let end = start + line.len();
            if first_hunk.is_none() && line.starts_with("@@ ") {
                first_hunk = Some(idx);
            }
            let number = if conflict {
                Some(idx + 1)
            } else {
                diff_number(line, &mut numbers)
            };
            let w = line.width();
            if w > max_width {
                max_width = w;
            }
            lines.push(DiffLine { start, end, number });
        }
        Self {
            text_len: text.len(),
            lines,
            max_width,
            first_hunk,
        }
    }

    pub(super) fn is_valid_for(&self, text: &str) -> bool {
        self.text_len == text.len() && (text.is_empty() || !self.lines.is_empty())
    }

    pub(super) fn line_str<'a>(&self, text: &'a str, idx: usize) -> Option<&'a str> {
        let dl = self.lines.get(idx)?;
        text.get(dl.start..dl.end)
    }
}

fn trim_col(text: &str, column: usize) -> &str {
    let mut cells = 0;
    text.trim_start_matches(|c: char| {
        use unicode_width::UnicodeWidthChar;
        if cells >= column {
            return false;
        }
        cells += c.width().unwrap_or(0);
        true
    })
}

fn scroll_text(s: &str, column: usize) -> Cow<'_, str> {
    if column == 0 && !s.as_bytes().contains(&b'\t') {
        return Cow::Borrowed(s);
    }
    if s.as_bytes().contains(&b'\t') {
        let expanded = s.replace('\t', "    ");
        if column == 0 {
            Cow::Owned(expanded)
        } else {
            Cow::Owned(trim_col(&expanded, column).to_owned())
        }
    } else {
        Cow::Borrowed(trim_col(s, column))
    }
}

fn is_git_header(line: &str) -> bool {
    line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
}

impl Changes {
    pub(super) fn draw_diff(&self, f: &mut Frame, x: usize, visible: usize) {
        let width = f.w.saturating_sub(x);
        f.fill(x, 2, width, Plain);
        let Some(entry) = self.entry() else {
            f.line(x + 1, 2, width.saturating_sub(2), "Diff", MUTED, None);
            if let Some(row) = self.rows.get(self.file) {
                let hint = match row.group() {
                    Group::Conflict => "s stage resolved files",
                    Group::Staged => "u unstage group",
                    Group::Unstaged => "s stage group · d discard tracked changes",
                };
                f.empty_state((x, 3), (width, visible), "Group selected", hint, MUTED);
            } else if self.error.is_none() {
                f.empty_state(
                    (x, 3),
                    (width, visible),
                    "No diff",
                    "Select a changed file",
                    MUTED,
                );
            }
            return;
        };
        let conflict = entry.group == Group::Conflict;
        let detail = if conflict {
            "Conflict"
        } else if self.expanded {
            "Full context"
        } else {
            "Diff"
        };
        let heading = if self.picks.is_empty() {
            format!("{detail} · {}", entry.path)
        } else {
            format!("{detail} · {} selected · {}", self.picks.len(), entry.path)
        };
        f.bold(self.in_diff);
        f.line_ellipsis(
            x + 1,
            2,
            width.saturating_sub(2),
            &heading,
            if self.in_diff { BLUE } else { MUTED },
            None,
        );
        f.bold(false);

        if let Some(error) = &self.error {
            f.line_ellipsis(x + 1, 3, width.saturating_sub(2), error, ERROR, None);
            return;
        }
        if self.text.is_empty() {
            let (title, subtitle) = if conflict {
                ("File absent", "o/t take side · x accept deletion")
            } else {
                ("No text diff", "")
            };
            f.empty_state((x, 3), (width, visible), title, subtitle, MUTED);
            return;
        }

        let total_lines = self.line_count();
        let has_scroll = total_lines > visible && visible > 0;
        let content_w = if has_scroll {
            width.saturating_sub(1)
        } else {
            width
        };
        let start = viewport(self.line, visible, total_lines);
        let end = (start + visible).min(total_lines);
        let indexed = self.diff_index.is_valid_for(&self.text);
        let fallback_lines: Vec<(&str, Option<usize>)> = if indexed {
            Vec::new()
        } else {
            let mut numbers = None;
            self.text
                .lines()
                .enumerate()
                .take(end)
                .map(|(i, line)| {
                    let n = if conflict {
                        Some(i + 1)
                    } else {
                        diff_number(line, &mut numbers)
                    };
                    (line, n)
                })
                .collect()
        };
        for i in start..end {
            let (line, number) = if indexed {
                let dl = &self.diff_index.lines[i];
                (&self.text[dl.start..dl.end], dl.number)
            } else {
                fallback_lines[i]
            };
            let y = 3 + i - start;
            let active = i == self.line && self.in_diff;
            let picked = self.picks.contains(&i);
            f.fill(x, y, content_w, Plain);

            // Gutter indicator at x
            if picked {
                f.bold(true);
                f.line(x, y, 1, "✓", SUCCESS, None);
                f.bold(false);
            } else if active {
                f.bold(true);
                f.line(x, y, 1, "▎", BLUE, None);
                f.bold(false);
            } else {
                f.line(x, y, 1, " ", TEXT, None);
            }

            // Line number (when content_w >= 40)
            let bar_x = if content_w >= 40 {
                if let Some(n) = number {
                    if active {
                        f.bold(true);
                        f.line(x + 1, y, 5, &format!("{n:>5}"), BLUE, None);
                        f.bold(false);
                    } else {
                        f.dim(true);
                        f.line(x + 1, y, 5, &format!("{n:>5}"), MUTED, None);
                        f.dim(false);
                    }
                }
                x + 7
            } else {
                x + 1
            };

            let header = !conflict && is_git_header(line);
            let hunk = !conflict && line.starts_with("@@ ");
            let is_add = !conflict && !header && line.starts_with('+');
            let is_del = !conflict && !header && line.starts_with('-');
            let is_ctx = !conflict && !header && line.starts_with(' ');

            // Colored change bar / gutter separator
            if is_add {
                f.line(bar_x, y, 1, "┃", SUCCESS, None);
            } else if is_del {
                f.line(bar_x, y, 1, "┃", ERROR, None);
            } else if hunk {
                f.line(bar_x, y, 1, "│", BLUE, None);
            } else {
                f.dim(true);
                f.line(bar_x, y, 1, "│", MUTED, None);
                f.dim(false);
            }

            let code_x = bar_x + 2;
            let code_w = (x + content_w).saturating_sub(code_x);

            if conflict {
                let is_marker = ["<<<<<<<", "|||||||", "=======", ">>>>>>>"]
                    .iter()
                    .any(|marker| line.starts_with(marker));
                let color = if is_marker { AMBER } else { TEXT };
                let text = scroll_text(line, self.column);
                f.bold(active);
                f.line_ellipsis(code_x, y, code_w, &text, color, None);
                f.bold(false);
            } else if header {
                let text = scroll_text(line, self.column);
                f.dim(true);
                f.bold(active);
                f.line_ellipsis(code_x, y, code_w, &text, MUTED, None);
                f.bold(false);
                f.dim(false);
            } else if hunk {
                if self.column == 0
                    && let Some(end) = line[2..].find("@@")
                {
                    let split_at = 2 + end + 2;
                    let range = &line[..split_at];
                    let ctx = &line[split_at..];
                    f.bold(true);
                    f.line_ellipsis(code_x, y, code_w, range, BLUE, None);
                    f.bold(false);
                    let rw = range.width();
                    if !ctx.is_empty() && rw < code_w {
                        f.italic(true);
                        f.line_ellipsis(
                            code_x + rw,
                            y,
                            code_w.saturating_sub(rw),
                            ctx,
                            MUTED,
                            None,
                        );
                        f.italic(false);
                    }
                } else {
                    let text = scroll_text(line, self.column);
                    f.bold(true);
                    f.line_ellipsis(code_x, y, code_w, &text, BLUE, None);
                    f.bold(false);
                }
            } else if is_add || is_del || is_ctx {
                let (sign, sign_color, code_color) = if is_add {
                    ("+", SUCCESS, SUCCESS)
                } else if is_del {
                    ("-", ERROR, ERROR)
                } else {
                    (" ", MUTED, TEXT)
                };
                let body = scroll_text(&line[1..], self.column);
                f.bold(active);
                f.line(code_x, y, 1.min(code_w), sign, sign_color, None);
                if code_w > 2 {
                    f.line_ellipsis(
                        code_x + 2,
                        y,
                        code_w.saturating_sub(2),
                        &body,
                        code_color,
                        None,
                    );
                }
                f.bold(false);
            } else {
                let text = scroll_text(line, self.column);
                f.dim(true);
                f.bold(active);
                f.line_ellipsis(code_x, y, code_w, &text, MUTED, None);
                f.bold(false);
                f.dim(false);
            }
            f.add_hit(x, x + content_w, y, Hit::Line(i));
        }
        if has_scroll {
            f.scrollbar(f.w.saturating_sub(1), 3, visible, total_lines, start);
        }
    }
}
// Unified diffs number removals on the old side and other lines on the new side.
fn diff_number(line: &str, numbers: &mut Option<(usize, usize)>) -> Option<usize> {
    if let Some(header) = line.strip_prefix("@@ -") {
        let (old, rest) = header.split_once(" +")?;
        let new = rest.split_whitespace().next()?;
        *numbers = Some((
            old.split(',').next()?.parse().ok()?,
            new.split(',').next()?.parse().ok()?,
        ));
        return None;
    }
    let (old, new) = numbers.as_mut()?;
    let result = match line.as_bytes().first()? {
        b'-' => *old,
        b'+' | b' ' => *new,
        _ => return None,
    };
    if !line.starts_with('+') {
        *old += 1;
    }
    if !line.starts_with('-') {
        *new += 1;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::diff_number;

    #[test]
    fn diff_number_tracks_multi_hunk_old_and_new_line_numbers() {
        let cases: &[(&str, Option<usize>)] = &[
            ("diff --git a/f.rs b/f.rs", None),
            ("--- a/f.rs", None),
            ("+++ b/f.rs", None),
            ("@@ -10,4 +20,5 @@ fn demo()", None),
            (" context", Some(20)),
            ("-removed_a", Some(11)),
            ("-removed_b", Some(12)),
            ("+added_a", Some(21)),
            ("+added_b", Some(22)),
            ("+added_c", Some(23)),
            (" tail", Some(24)),
            ("\\ No newline at end of file", None),
            ("@@ -1 +1 @@", None),
            ("-old_single", Some(1)),
            ("+new_single", Some(1)),
        ];

        let mut numbers = None;
        for &(line, expected) in cases {
            assert_eq!(
                diff_number(line, &mut numbers),
                expected,
                "unexpected line number for {line:?}"
            );
        }
    }
}
