mod widgets;

use super::theme::*;
use super::*;
use crossterm::style::Color as TermColor;
use std::fmt::Write as _;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[cfg(test)]
use widgets::clean;
use widgets::clean_cow;
pub(super) use widgets::{truncate, wrap};

pub(crate) const ATTR_BOLD: u8 = 1 << 0;
pub(crate) const ATTR_DIM: u8 = 1 << 1;
pub(crate) const ATTR_ITALIC: u8 = 1 << 2;
pub(crate) const ATTR_UNDERLINE: u8 = 1 << 3;
pub(crate) const ATTR_STRIKE: u8 = 1 << 4;
pub(crate) const ATTR_REVERSE: u8 = 1 << 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Cell {
    pub(crate) ch: char,
    pub(crate) fg: TermColor,
    pub(crate) attrs: u8,
}

impl Cell {
    pub(crate) const BLANK: Self = Self {
        ch: ' ',
        fg: TEXT,
        attrs: 0,
    };

    #[inline]
    pub(crate) fn is_continuation(self) -> bool {
        self.ch == '\0'
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::BLANK
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Surface {
    #[default]
    Plain,
    Selected,
}

use Surface::Selected;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Reviewer(usize),
    ReviewerAction(usize),
    Tab(Tab),
    Row(usize),
    Line(usize),
    Key(char),
    Back,
}

#[derive(Default)]
pub struct Frame {
    pub(super) hits: Vec<(usize, usize, usize, Hit)>,
    pub(super) dx: usize,
    pub(super) dy: usize,
    pub(super) top: usize,
    pub(super) cells: Vec<Cell>,
    pub(super) grid_w: usize,
    pub(super) grid_h: usize,
    pub(super) surface: Surface,
    pub(super) bold: bool,
    pub(super) dim: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(crate) w: usize,
    pub(crate) h: usize,
}

impl Frame {
    pub(super) fn init_grid(w: usize, h: usize, mut cells: Vec<Cell>) -> Self {
        let len = w.saturating_mul(h);
        cells.clear();
        cells.resize(len, Cell::BLANK);
        Self {
            w,
            h,
            grid_w: w,
            grid_h: h,
            cells,
            ..Self::default()
        }
    }

    #[inline]
    fn ensure_grid(&mut self) {
        let need_h = self.top.saturating_add(self.h).max(self.grid_h);
        let need_w = self.w.max(self.grid_w);
        if self.grid_w != need_w || self.grid_h != need_h || self.cells.len() != need_w * need_h {
            self.grid_w = need_w;
            self.grid_h = need_h;
            self.cells.resize(need_w * need_h, Cell::BLANK);
        }
    }

    #[inline]
    fn current_attrs(&self) -> u8 {
        let mut a = 0u8;
        if self.bold {
            a |= ATTR_BOLD;
        }
        if self.dim {
            a |= ATTR_DIM;
        }
        if self.italic {
            a |= ATTR_ITALIC;
        }
        if self.underline {
            a |= ATTR_UNDERLINE;
        }
        if self.strike {
            a |= ATTR_STRIKE;
        }
        if self.surface == Selected {
            a |= ATTR_REVERSE;
        }
        a
    }

    pub fn hit(&self, x: usize, y: usize) -> Option<Hit> {
        self.hits
            .iter()
            .find(|(a, b, r, _)| y == *r && x >= *a && x < *b)
            .map(|h| h.3)
    }

    pub fn detail(&self, x: usize, y: usize) -> bool {
        x >= self.dx && y >= self.top + self.dy
    }

    pub(crate) fn add_hit(&mut self, start: usize, end: usize, y: usize, hit: Hit) {
        self.hits.push((start, end, self.top + y, hit));
    }

    pub(crate) fn line(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        t: &str,
        color: TermColor,
        hit: Option<Hit>,
    ) {
        if x >= self.w || y >= self.h || w == 0 {
            return;
        }
        self.ensure_grid();
        let limit = w.min(self.w - x);
        let cleaned = clean_cow(t);
        let screen_y = self.top + y;
        let row_base = screen_y * self.grid_w;
        // Reverse the terminal defaults for selected cells so both colors come from
        // the same pair, even when a palette accent resembles the default foreground.
        let effective = if self.surface == Selected {
            TEXT
        } else {
            color
        };
        let attrs = self.current_attrs();
        let mut width = 0usize;
        for c in cleaned.chars() {
            let cw = c.width().unwrap_or(0);
            if cw == 0 {
                continue;
            }
            if width + cw > limit {
                break;
            }
            let cx = x + width;
            let idx = row_base + cx;
            // If overwriting the trailing continuation cell of a wide character, clear its lead.
            if cx > 0 && self.cells[idx].is_continuation() {
                self.cells[idx - 1] = Cell::BLANK;
            }
            if cw == 2 {
                if cx + 2 < self.grid_w && self.cells[idx + 2].is_continuation() {
                    self.cells[idx + 2] = Cell::BLANK;
                }
                self.cells[idx] = Cell {
                    ch: c,
                    fg: effective,
                    attrs,
                };
                self.cells[idx + 1] = Cell {
                    ch: '\0',
                    fg: effective,
                    attrs,
                };
            } else {
                if cx + 1 < self.grid_w && self.cells[idx + 1].is_continuation() {
                    self.cells[idx + 1] = Cell::BLANK;
                }
                self.cells[idx] = Cell {
                    ch: c,
                    fg: effective,
                    attrs,
                };
            }
            width += cw;
        }
        if let Some(hit) = hit {
            self.add_hit(x, x + width, y, hit);
        }
    }

    pub(crate) fn line_ellipsis(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        t: &str,
        color: TermColor,
        hit: Option<Hit>,
    ) {
        let max = w.min(self.w.saturating_sub(x));
        let cleaned = clean_cow(t);
        if cleaned.width() <= max {
            self.line(x, y, w, &cleaned, color, hit);
        } else {
            let clipped = truncate(&cleaned, max);
            self.line(x, y, w, &clipped, color, hit);
        }
    }

    pub(crate) fn strike(&mut self, on: bool) {
        self.strike = on;
    }

    pub(crate) fn bold(&mut self, on: bool) {
        self.bold = on;
    }

    pub(crate) fn dim(&mut self, on: bool) {
        self.dim = on;
    }

    pub(crate) fn italic(&mut self, on: bool) {
        self.italic = on;
    }

    pub(crate) fn underline(&mut self, on: bool) {
        self.underline = on;
    }

    pub(crate) fn surface(&mut self, surface: Surface) {
        self.surface = surface;
    }

    pub(crate) fn fill(&mut self, x: usize, y: usize, w: usize, surface: Surface) {
        self.surface(surface);
        if w == 0 || x >= self.w || y >= self.h {
            return;
        }
        self.ensure_grid();
        let screen_y = self.top + y;
        let row_base = screen_y * self.grid_w;
        let rem = w.min(self.w - x);
        let start = row_base + x;
        let end = start + rem;
        if x > 0 && self.cells[start].is_continuation() {
            self.cells[start - 1] = Cell::BLANK;
        }
        if x + rem < self.grid_w && self.cells[end].is_continuation() {
            self.cells[end] = Cell::BLANK;
        }
        let cell = Cell {
            ch: ' ',
            fg: TEXT,
            attrs: if surface == Selected { ATTR_REVERSE } else { 0 },
        };
        self.cells[start..end].fill(cell);
    }

    #[cfg(test)]
    pub(crate) fn render_text(&self) -> String {
        if self.grid_w == 0 || self.grid_h == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(self.cells.len() + self.grid_h);
        for y in 0..self.grid_h {
            let row = &self.cells[y * self.grid_w..(y + 1) * self.grid_w];
            for cell in row {
                if !cell.is_continuation() {
                    out.push(cell.ch);
                }
            }
            out.push('\n');
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn render_ansi(&self) -> String {
        let mut out = Vec::new();
        emit_diff(self.grid_w, self.grid_h, &self.cells, &[], true, &mut out);
        String::from_utf8(out).unwrap()
    }
}

fn push_usize(buf: &mut Vec<u8>, mut n: usize) {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if n == 0 {
        buf.push(b'0');
        return;
    }
    while n > 0 {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    buf.extend_from_slice(&tmp[i..]);
}

fn push_move_to(buf: &mut Vec<u8>, x: usize, y: usize) {
    buf.extend_from_slice(b"\x1b[");
    push_usize(buf, y + 1);
    buf.push(b';');
    push_usize(buf, x + 1);
    buf.push(b'H');
}

fn push_fg(buf: &mut Vec<u8>, fg: TermColor) {
    match fg {
        TermColor::Reset => buf.extend_from_slice(b"\x1b[39m"),
        TermColor::DarkGrey => buf.extend_from_slice(b"\x1b[90m"),
        TermColor::Blue => buf.extend_from_slice(b"\x1b[94m"),
        TermColor::DarkYellow => buf.extend_from_slice(b"\x1b[33m"),
        TermColor::DarkGreen => buf.extend_from_slice(b"\x1b[32m"),
        TermColor::DarkRed => buf.extend_from_slice(b"\x1b[31m"),
        TermColor::DarkCyan => buf.extend_from_slice(b"\x1b[36m"),
        other => {
            let mut s = String::new();
            let _ = write!(s, "{}", crossterm::style::SetForegroundColor(other));
            buf.extend_from_slice(s.as_bytes());
        }
    }
}

fn push_sgr_delta(
    buf: &mut Vec<u8>,
    cur_fg: &mut Option<TermColor>,
    cur_attrs: &mut u8,
    fg: TermColor,
    attrs: u8,
) {
    let prev = *cur_attrs;
    if prev != attrs {
        let turned_off = prev & !attrs;
        let turned_on = attrs & !prev;
        if (turned_off & (ATTR_BOLD | ATTR_DIM)) != 0 {
            buf.extend_from_slice(b"\x1b[22m");
            if (attrs & ATTR_BOLD) != 0 {
                buf.extend_from_slice(b"\x1b[1m");
            }
            if (attrs & ATTR_DIM) != 0 {
                buf.extend_from_slice(b"\x1b[2m");
            }
        } else {
            if (turned_on & ATTR_BOLD) != 0 {
                buf.extend_from_slice(b"\x1b[1m");
            }
            if (turned_on & ATTR_DIM) != 0 {
                buf.extend_from_slice(b"\x1b[2m");
            }
        }
        if (turned_off & ATTR_ITALIC) != 0 {
            buf.extend_from_slice(b"\x1b[23m");
        } else if (turned_on & ATTR_ITALIC) != 0 {
            buf.extend_from_slice(b"\x1b[3m");
        }
        if (turned_off & ATTR_UNDERLINE) != 0 {
            buf.extend_from_slice(b"\x1b[24m");
        } else if (turned_on & ATTR_UNDERLINE) != 0 {
            buf.extend_from_slice(b"\x1b[4m");
        }
        if (turned_off & ATTR_REVERSE) != 0 {
            buf.extend_from_slice(b"\x1b[27m");
        } else if (turned_on & ATTR_REVERSE) != 0 {
            buf.extend_from_slice(b"\x1b[7m");
        }
        if (turned_off & ATTR_STRIKE) != 0 {
            buf.extend_from_slice(b"\x1b[29m");
        } else if (turned_on & ATTR_STRIKE) != 0 {
            buf.extend_from_slice(b"\x1b[9m");
        }
        *cur_attrs = attrs;
    }
    if *cur_fg != Some(fg) {
        push_fg(buf, fg);
        *cur_fg = Some(fg);
    }
}

/// Emit minimal differential ANSI output comparing `curr` against `prev` (or full screen
/// when `full_clear` is true) into `out`.
pub(super) fn emit_diff(
    w: usize,
    h: usize,
    curr: &[Cell],
    prev: &[Cell],
    full_clear: bool,
    out: &mut Vec<u8>,
) {
    if w == 0 || h == 0 || curr.len() < w * h {
        return;
    }
    let has_prev = !full_clear && prev.len() == curr.len();
    let mut cursor: Option<(usize, usize)> = None;
    let mut cur_fg: Option<TermColor> = None;
    let mut cur_attrs: u8 = 0;
    let mut utf8_buf = [0u8; 4];

    for y in 0..h {
        let row_start = y * w;
        let curr_row = &curr[row_start..row_start + w];
        let prev_row = has_prev.then(|| &prev[row_start..row_start + w]);

        if let Some(pr) = prev_row
            && curr_row == pr
        {
            continue;
        }

        // Find the last non-blank cell on this row so trailing plain spaces can use `\x1b[K`
        // (or be skipped entirely on a freshly cleared screen).
        let curr_last = curr_row
            .iter()
            .rposition(|c| *c != Cell::BLANK)
            .map_or(0, |i| i + 1);
        let prev_last = prev_row.map_or(0, |pr| {
            pr.iter()
                .rposition(|c| *c != Cell::BLANK)
                .map_or(0, |i| i + 1)
        });

        let mut x = 0usize;
        while x < curr_last {
            if let Some(pr) = prev_row
                && curr_row[x] == pr[x]
            {
                // If the next cell is a changed continuation of this wide char, emit from here.
                let next_cont_changed =
                    x + 1 < w && curr_row[x + 1].is_continuation() && curr_row[x + 1] != pr[x + 1];
                if !next_cont_changed {
                    x += 1;
                    continue;
                }
            }
            if curr_row[x].is_continuation() {
                if x > 0 {
                    // Back up to emit the wide char's lead cell.
                    x -= 1;
                } else {
                    x += 1;
                    continue;
                }
            }
            let cell = curr_row[x];
            if cursor != Some((x, y)) {
                push_move_to(out, x, y);
            }
            push_sgr_delta(out, &mut cur_fg, &mut cur_attrs, cell.fg, cell.attrs);
            let s = cell.ch.encode_utf8(&mut utf8_buf);
            out.extend_from_slice(s.as_bytes());
            let step = if x + 1 < w && curr_row[x + 1].is_continuation() {
                2
            } else {
                1
            };
            x += step;
            cursor = Some((x, y));
        }

        // Clear any leftover non-blank tail from the previous frame with a single EL (`\x1b[K`).
        if prev_last > curr_last {
            if cursor != Some((curr_last, y)) {
                push_move_to(out, curr_last, y);
            }
            if cur_attrs != 0 {
                push_sgr_delta(out, &mut cur_fg, &mut cur_attrs, TEXT, 0);
            }
            out.extend_from_slice(b"\x1b[K");
            cursor = Some((curr_last, y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_regions_follow_clipped_cells_and_control_sequences_are_inert() {
        let mut frame = Frame {
            w: 6,
            h: 4,
            ..Frame::default()
        };
        frame.line(1, 2, 3, "中xy", TEXT, Some(Hit::Row(2)));
        assert_eq!(frame.hit(3, 2), Some(Hit::Row(2)));
        assert_eq!(frame.hit(4, 2), None);
        assert_eq!(clean("\x1b]52;evil\x07\r"), " ]52;evil  ");
        assert_eq!(wrap("x中y", 3), ["x中", "y"]);
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
    }

    #[test]
    fn diff_emitter_only_emits_changed_cells_and_uses_erase_to_eol_for_cleared_tails() {
        let mut f1 = Frame::init_grid(10, 3, Vec::new());
        f1.line(0, 0, 10, "hello", TEXT, None);
        f1.line(0, 1, 10, "world12345", TEXT, None);

        let mut f2 = Frame::init_grid(10, 3, Vec::new());
        f2.line(0, 0, 10, "hello", TEXT, None);
        f2.line(0, 1, 10, "world", TEXT, None);

        let mut delta = Vec::new();
        emit_diff(10, 3, &f2.cells, &f1.cells, false, &mut delta);
        let delta_str = String::from_utf8(delta).unwrap();
        // Unchanged row 0 and unchanged prefix "world" are NOT re-emitted.
        assert!(!delta_str.contains("hello"));
        assert!(!delta_str.contains("world"));
        // Trailing "12345" cleared with single Erase-to-EOL.
        assert!(delta_str.contains("\x1b[2;6H"));
        assert!(delta_str.contains("\x1b[K"));
    }

    #[test]
    fn detail_and_hit_respect_top_offsets_and_half_open_bounds() {
        let mut f = Frame {
            w: 40,
            h: 20,
            top: 2,
            dx: 10,
            dy: 3,
            ..Frame::default()
        };
        assert!(!f.detail(9, 5));
        assert!(!f.detail(10, 4));
        assert!(f.detail(10, 5));

        f.add_hit(4, 7, 1, Hit::Key('a')); // row = top + 1 = 3, x in [4, 7)
        assert_eq!(f.hit(3, 3), None);
        assert_eq!(f.hit(4, 3), Some(Hit::Key('a')));
        assert_eq!(f.hit(6, 3), Some(Hit::Key('a')));
        assert_eq!(f.hit(7, 3), None);
        assert_eq!(f.hit(4, 1), None);
    }
}
