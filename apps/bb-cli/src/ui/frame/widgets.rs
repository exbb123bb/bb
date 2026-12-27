use super::Surface::Plain;
use super::{Frame, Hit};
use crate::ui::theme::*;
use std::borrow::Cow;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const RULE_CHARS: &str = "────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────";

pub(super) fn clean_cow(t: &str) -> Cow<'_, str> {
    if !t.chars().any(char::is_control) {
        Cow::Borrowed(t)
    } else {
        Cow::Owned(
            t.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect(),
        )
    }
}

#[cfg(test)]
pub(in crate::ui) fn clean(t: &str) -> String {
    clean_cow(t).into_owned()
}

pub(in crate::ui) fn truncate(t: &str, max: usize) -> String {
    let cleaned = clean_cow(t);
    if cleaned.width() <= max {
        return cleaned.into_owned();
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".into();
    }
    let mut out = String::with_capacity(cleaned.len().min(max * 4) + 3);
    let mut width = 0;
    for c in cleaned.chars() {
        let cw = c.width().unwrap_or(0);
        if width + cw > max - 1 {
            break;
        }
        out.push(c);
        width += cw;
    }
    out.push('…');
    out
}

pub(in crate::ui) fn wrap(t: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = vec![];
    for line in t.split('\n') {
        let mut part = String::new();
        let mut width = 0;
        for c in clean_cow(line).chars() {
            let n = c.width().unwrap_or(0);
            if width + n > w {
                if let Some(split) = part.trim_end().rfind(' ').filter(|i| *i > 0) {
                    let remainder = part[split + 1..].trim_start().to_owned();
                    part.truncate(split);
                    out.push(part);
                    part = remainder;
                } else if !part.is_empty() {
                    out.push(std::mem::take(&mut part));
                }
                width = part.width();
            }
            part.push(c);
            width += n;
        }
        out.push(part);
    }
    out
}

impl Frame {
    pub(crate) fn rule_h(&mut self, x: usize, y: usize, w: usize) {
        if w == 0 || x >= self.w || y >= self.h {
            return;
        }
        let mut rem = w.min(self.w - x);
        let mut cx = x;
        let prev = self.dim;
        self.dim(true);
        let chunk_chars = RULE_CHARS.len() / '─'.len_utf8();
        while rem > 0 {
            let take = rem.min(chunk_chars);
            self.line(
                cx,
                y,
                take,
                &RULE_CHARS[..take * '─'.len_utf8()],
                MUTED,
                None,
            );
            cx += take;
            rem -= take;
        }
        self.dim(prev);
    }

    pub(crate) fn border(&mut self, x: usize, y: usize, ch: &str, active: bool) {
        if active {
            self.line(x, y, ch.width(), ch, BLUE, None);
        } else {
            let prev = self.dim;
            self.dim(true);
            self.line(x, y, ch.width(), ch, MUTED, None);
            self.dim(prev);
        }
    }

    pub(crate) fn row_indicator(
        &mut self,
        x: usize,
        y: usize,
        active: bool,
        focused: bool,
        hit: Option<Hit>,
    ) {
        if active && focused {
            let prev = self.bold;
            self.bold(true);
            self.line(x, y, 1, "▎", BLUE, hit);
            self.bold(prev);
        } else if active {
            let prev = self.dim;
            self.dim(true);
            self.line(x, y, 1, "▎", MUTED, hit);
            self.dim(prev);
        } else {
            self.surface(Plain);
            self.line(x, y, 1, " ", TEXT, hit);
        }
    }

    pub(crate) fn scrollbar(
        &mut self,
        x: usize,
        y: usize,
        height: usize,
        total: usize,
        offset: usize,
    ) {
        if total <= height || height == 0 || x >= self.w {
            return;
        }
        let thumb_h = ((height * height) / total).max(1).min(height);
        let max_offset = total.saturating_sub(height);
        let clamped_offset = offset.min(max_offset);
        let track_range = height.saturating_sub(thumb_h);
        let thumb_start = (clamped_offset * track_range + max_offset / 2)
            .checked_div(max_offset)
            .unwrap_or(0);
        let thumb_end = thumb_start + thumb_h;
        let prev_dim = self.dim;
        for i in 0..height {
            if i >= thumb_start && i < thumb_end {
                self.dim(false);
                self.line(x, y + i, 1, "┃", MUTED, None);
            } else {
                self.dim(true);
                self.line(x, y + i, 1, "│", MUTED, None);
            }
        }
        self.dim(prev_dim);
    }

    pub(crate) fn empty_state(
        &mut self,
        origin: (usize, usize),
        size: (usize, usize),
        title: &str,
        subtitle: &str,
        title_color: crossterm::style::Color,
    ) {
        self.empty_state_with_action(origin, size, title, None, subtitle, title_color);
    }

    pub(crate) fn empty_state_with_action(
        &mut self,
        (x, y): (usize, usize),
        (w, h): (usize, usize),
        title: &str,
        action: Option<(&str, crossterm::style::Color, Option<Hit>)>,
        subtitle: &str,
        title_color: crossterm::style::Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let has_action = action.is_some_and(|(text, _, _)| !text.is_empty()) && h >= 2;
        let has_sub = !subtitle.is_empty() && h >= if has_action { 3 } else { 2 };
        let lines = 1 + usize::from(has_action) + usize::from(has_sub);
        let mut row_y = y + h.saturating_sub(lines) / 2;

        let title_clipped = truncate(title, w);
        let title_x = x + w.saturating_sub(title_clipped.width()) / 2;
        let prev_bold = self.bold;
        self.bold(true);
        self.line(title_x, row_y, w, &title_clipped, title_color, None);
        self.bold(prev_bold);
        row_y += 1;

        if has_action && let Some((text, color, hit)) = action {
            let clipped = truncate(text, w);
            let ax = x + w.saturating_sub(clipped.width()) / 2;
            self.line(ax, row_y, w, &clipped, color, hit);
            row_y += 1;
        }

        if has_sub {
            let sub_clipped = truncate(subtitle, w);
            let sub_x = x + w.saturating_sub(sub_clipped.width()) / 2;
            self.line(sub_x, row_y, w, &sub_clipped, MUTED, None);
        }
    }

    pub(crate) fn footer_hints(&mut self, x: usize, y: usize, max_x: usize, hint: &str) {
        let limit = max_x.min(self.w);
        let mut cx = x;
        let mut first = true;
        for seg in hint.split(" · ").map(str::trim).filter(|s| !s.is_empty()) {
            let sep_w = if first { 0 } else { 2 };
            let (key, label) = if let Some(rest) = seg.strip_prefix("[ ] ") {
                ("[ ]", rest.trim_start())
            } else if let Some((k, l)) = seg.split_once(char::is_whitespace) {
                (k, l.trim_start())
            } else {
                ("", seg)
            };
            let seg_w = if key.is_empty() {
                label.width()
            } else if label.is_empty() {
                key.width()
            } else {
                key.width() + 1 + label.width()
            };
            if cx + sep_w + seg_w > limit {
                break;
            }
            cx += sep_w;
            if !key.is_empty() {
                let prev = self.bold;
                self.bold(true);
                self.line(cx, y, key.width(), key, BLUE, None);
                self.bold(prev);
                cx += key.width();
                if !label.is_empty() {
                    cx += 1;
                    self.line(cx, y, label.width(), label, MUTED, None);
                    cx += label.width();
                }
            } else {
                self.line(cx, y, label.width(), label, MUTED, None);
                cx += label.width();
            }
            first = false;
        }
    }

    pub(in crate::ui) fn key_hint(
        &mut self,
        (x, y): (usize, usize),
        max_x: usize,
        key: char,
        label: &str,
        label_color: crossterm::style::Color,
    ) -> Option<usize> {
        let k = match key {
            ' ' => "Space".to_owned(),
            '\n' => "Enter".to_owned(),
            _ => key.to_string(),
        };
        let total = k.width() + 1 + label.width();
        if x + total > max_x {
            return None;
        }
        self.bold(true);
        self.line(x, y, k.width(), &k, BLUE, None);
        self.bold(false);
        self.line(
            x + k.width() + 1,
            y,
            label.width(),
            label,
            label_color,
            None,
        );
        self.add_hit(x, x + total, y, Hit::Key(key));
        Some(x + total)
    }

    pub(in crate::ui) fn accent_pill(
        &mut self,
        (x, y): (usize, usize),
        max_x: usize,
        key: char,
        label: &str,
    ) -> Option<usize> {
        let text = format!(" {key} {label} ");
        let tw = text.width();
        if x + tw > max_x {
            return None;
        }
        self.bold(true);
        self.line(x, y, tw, &text, SUCCESS, Some(Hit::Key(key)));
        self.bold(false);
        Some(x + tw)
    }

    pub(in crate::ui) fn inline_code_line(&mut self, x: usize, y: usize, w: usize, text: &str) {
        let mut cursor_x = x;
        let max_x = (x + w).min(self.w);
        let mut rest = text;
        while !rest.is_empty() && cursor_x < max_x {
            if let Some(open) = rest.find('`') {
                let before = &rest[..open];
                if !before.is_empty() {
                    let avail = max_x.saturating_sub(cursor_x);
                    self.line(cursor_x, y, avail, before, TEXT, None);
                    cursor_x += before.width();
                }
                let after_open = &rest[open + 1..];
                if let Some(close) = after_open.find('`').filter(|c| *c > 0) {
                    let code = &after_open[..close];
                    let avail = max_x.saturating_sub(cursor_x);
                    self.line(cursor_x, y, avail, code, CODE, None);
                    cursor_x += code.width();
                    rest = &after_open[close + 1..];
                } else {
                    let avail = max_x.saturating_sub(cursor_x);
                    self.line(cursor_x, y, avail, &rest[open..], TEXT, None);
                    break;
                }
            } else {
                let avail = max_x.saturating_sub(cursor_x);
                self.line(cursor_x, y, avail, rest, TEXT, None);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_and_wrap_handle_edge_widths_and_word_boundaries() {
        assert_eq!(truncate("hello", 0), "");
        assert_eq!(truncate("hello", 1), "…");
        // CJK char is width 2; max=2 leaves max-1=1 cell before '…', so CJK doesn't fit.
        assert_eq!(truncate("中a", 2), "…");
        assert_eq!(truncate("a中b", 4), "a中b");
        assert_eq!(truncate("a中bc", 4), "a中…");

        assert_eq!(wrap("hello world", 7), ["hello", "world"]);
        assert_eq!(wrap("a\n\nb", 5), ["a", "", "b"]);
        assert_eq!(wrap("ab", 0), ["a", "b"]);
    }

    #[test]
    fn inline_code_line_renders_multiple_spans_empty_and_unclosed_backticks() {
        let mut f = Frame {
            w: 40,
            h: 5,
            ..Frame::default()
        };
        f.inline_code_line(0, 0, 40, "a `one` b `two`");
        let out = f.render_text();
        assert!(out.contains("one"));
        assert!(out.contains("two"));
        assert!(!out.contains('`'));

        // Empty `` and unclosed ` are rendered literally as plain text.
        let mut f2 = Frame {
            w: 40,
            h: 5,
            ..Frame::default()
        };
        f2.inline_code_line(0, 0, 40, "x `` y `unclosed");
        let out2 = f2.render_text();
        assert!(out2.contains("`` y `unclosed"));

        // Truncated to width w.
        let mut f3 = Frame {
            w: 40,
            h: 5,
            ..Frame::default()
        };
        f3.inline_code_line(0, 0, 5, "abc `defgh`");
        let out3 = f3.render_text();
        assert!(out3.contains("abc "));
        assert!(out3.contains('d'));
        assert!(!out3.contains("defgh"));
    }

    #[test]
    fn key_hint_and_accent_pill_return_none_on_overflow() {
        let mut f = Frame {
            w: 20,
            h: 5,
            ..Frame::default()
        };
        // "h Host" is 6 cells: fits in [10, 16], overflows [10, 15].
        assert_eq!(f.key_hint((10, 0), 15, 'h', "Host", TEXT), None);
        assert_eq!(f.key_hint((10, 0), 16, 'h', "Host", TEXT), Some(16));

        // " Y Launch " is 10 cells: overflows [10, 19], fits in [10, 20].
        assert_eq!(f.accent_pill((10, 1), 19, 'Y', "Launch"), None);
        assert_eq!(f.accent_pill((10, 1), 20, 'Y', "Launch"), Some(20));
    }

    #[test]
    fn bold_and_dim_track_independently_and_new_primitives_render() {
        let mut f = Frame {
            w: 40,
            h: 10,
            ..Frame::default()
        };
        f.dim(true);
        f.bold(true);
        f.line(0, 0, 1, "A", TEXT, None);
        f.bold(false);
        f.line(1, 0, 1, "B", TEXT, None);
        // Turning off bold while dim is active re-emits Dim (\x1b[2m) after NormalIntensity (\x1b[22m).
        let out = f.render_ansi();
        assert!(out.contains("\x1b[22m\x1b[2m"));
        assert!(f.dim);
        assert!(!f.bold);
        f.dim(false);

        f.italic(true);
        f.italic(false);
        f.rule_h(0, 0, 5);
        f.border(0, 1, "│", true);
        f.border(1, 1, "│", false);
        f.row_indicator(0, 2, true, true, Some(Hit::Row(0)));
        f.row_indicator(0, 3, true, false, Some(Hit::Row(1)));
        f.row_indicator(0, 4, false, true, None);
        f.scrollbar(39, 0, 4, 12, 4);
        f.empty_state((0, 5), (20, 3), "Empty", "Nothing here", MUTED);
        f.footer_hints(0, 9, 40, "/ filter · [ ] width · u refresh");

        let rendered = f.render_text();
        assert!(rendered.contains("─────"));
        assert!(rendered.contains("▎"));
        assert!(rendered.contains("┃"));
        assert!(rendered.contains("│"));
        assert!(rendered.contains("Empty"));
        assert!(rendered.contains("Nothing here"));
        assert!(rendered.contains("[ ]"));
        assert!(rendered.contains("width"));
    }
}
