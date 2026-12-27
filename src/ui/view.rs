use super::*;
pub(super) use super::{components::MENU_TOP, frame::*, theme::*};
pub(super) use Surface::Plain;
use crossterm::{
    queue,
    style::{Attribute, SetAttribute},
};
use std::io::Write;
use unicode_width::UnicodeWidthStr;
pub(super) fn status_badge(message: &str) -> Option<(String, crossterm::style::Color)> {
    if message.is_empty() {
        return None;
    }
    if message.starts_with("Failed")
        || message.starts_with("Save failed")
        || message.starts_with("Refresh failed")
    {
        Some((format!("✗ {message}"), ERROR))
    } else if message.starts_with("Saved")
        || message.starts_with("Queued")
        || message.starts_with("Deleted")
        || (message.starts_with("Merged")
            && !message.contains("could not")
            && !message.contains("branch kept"))
        || message.starts_with("Review requested")
        || message.starts_with("Cancelled")
    {
        Some((format!("✓ {message}"), SUCCESS))
    } else {
        Some((message.to_owned(), AMBER))
    }
}

fn draw_tabs(f: &mut Frame, ui: &Ui) {
    f.fill(0, 0, f.w, Plain);
    f.fill(0, 1, f.w, Plain);
    let mut x = 1;
    let tabs = Tab::ALL;
    let minimum: usize = tabs.iter().map(|(_, label)| label.width() + 1).sum();
    let compact = f.w < minimum;
    let label_space = if compact { 2 * tabs.len() } else { minimum };
    let padding = (f.w.saturating_sub(label_space) / (2 * tabs.len())).min(2);
    let mut active_span = None;
    for (tab, label) in tabs {
        let label = if compact { &label[..1] } else { label };
        let active = ui.tab == tab;
        let width = label.width() + 2 * padding;
        let fg = if active { TEXT } else { MUTED };
        let (shortcut, rest) = label.split_at(1);

        f.bold(active);
        f.underline(true);
        f.line(x + padding, 0, 1, shortcut, fg, None);
        f.underline(false);
        f.line(x + padding + 1, 0, rest.width(), rest, fg, None);
        f.bold(false);
        if active {
            active_span = Some((x, width.min(f.w.saturating_sub(x))));
        }
        if !ui.editing() {
            f.add_hit(x, (x + width).min(f.w), 0, Hit::Tab(tab));
        }
        x += width + 1;
    }

    // Right side of Row 0: repo / branch + optional review job status badge.
    let repo = ui.repo().rsplit('/').next().unwrap_or_default();
    let branch = ui.snapshot.branch.as_str();
    let running: usize = MODES
        .iter()
        .map(|m| {
            items(&ui.snapshot.comparison(*m)["reviewers"])
                .iter()
                .filter(|r| r["running"] == true)
                .count()
        })
        .sum();
    let failed: usize = MODES
        .iter()
        .map(|m| {
            items(&ui.snapshot.comparison(*m)["reviewers"])
                .iter()
                .filter(|r| r["failure"].is_string())
                .count()
        })
        .sum();
    let job_tag = if running > 0 {
        Some((format!(" · ● {running} running"), BLUE))
    } else if failed > 0 {
        Some((format!(" · ● {failed} failed"), ERROR))
    } else {
        None
    };

    let mut right_w = repo.width();
    if !branch.is_empty() {
        right_w += 3 + branch.width();
    }
    if let Some((tag, _)) = &job_tag {
        right_w += tag.width();
    }
    if right_w > 0 && x + 2 + right_w < f.w {
        let mut rx = f.w.saturating_sub(1 + right_w);
        if !repo.is_empty() {
            f.bold(true);
            f.line(rx, 0, repo.width(), repo, TEXT, None);
            f.bold(false);
            rx += repo.width();
        }
        if !branch.is_empty() {
            f.dim(true);
            f.line(rx, 0, 3, " / ", MUTED, None);
            f.dim(false);
            rx += 3;
            f.line(rx, 0, branch.width(), branch, BLUE, None);
            rx += branch.width();
        }
        if let Some((tag, color)) = &job_tag {
            f.line(rx, 0, tag.width(), tag, *color, None);
        }
    }

    // Row 1: full-width dim divider with bold BLUE underline under active tab.
    f.rule_h(0, 1, f.w);
    if let Some((ax, aw)) = active_span
        && aw > 0
    {
        f.bold(true);
        f.line(ax, 1, aw, &"━".repeat(aw), BLUE, None);
        f.bold(false);
    }
}

#[derive(Default)]
pub(super) struct Screen {
    size: Option<(usize, usize)>,
    prev: Vec<Cell>,
    packet: Vec<u8>,
    scratch: Vec<Cell>,
}

impl Screen {
    pub(super) fn present(
        &mut self,
        w: usize,
        h: usize,
        cells: Vec<Cell>,
        force_clear: bool,
        out: &mut impl Write,
    ) -> Result<bool> {
        let clear = force_clear || self.size != Some((w, h));
        if !clear && self.prev == cells {
            self.scratch = cells;
            return Ok(false);
        }
        self.packet.clear();
        queue!(
            self.packet,
            terminal::BeginSynchronizedUpdate,
            SetAttribute(Attribute::Reset)
        )?;
        if clear {
            queue!(self.packet, terminal::Clear(terminal::ClearType::All))?;
        }
        emit_diff(w, h, &cells, &self.prev, clear, &mut self.packet);
        queue!(
            self.packet,
            SetAttribute(Attribute::Reset),
            terminal::EndSynchronizedUpdate
        )?;
        out.write_all(&self.packet)?;
        out.flush()?;
        self.size = Some((w, h));
        self.scratch = std::mem::replace(&mut self.prev, cells);
        Ok(true)
    }
}

#[cfg(test)]
pub(super) fn render(ui: &mut Ui, w: usize, h: usize) -> Frame {
    render_with_cells(ui, w, h, Vec::new())
}

fn render_with_cells(ui: &mut Ui, w: usize, h: usize, cells: Vec<Cell>) -> Frame {
    let mut f = Frame::init_grid(w, h, cells);
    draw_tabs(&mut f, ui);
    f.top = 2;
    f.h = h.saturating_sub(f.top);
    let h = f.h;

    f.surface(Plain);
    if h < 13 || w < 24 {
        f.line(2, 0, w.saturating_sub(2), "Resize · q quit", AMBER, None);
    } else if ui.tab == Tab::Review && ui.review.is_list() {
        review::draw_panel(&mut f, ui);
    } else {
        let hint = match ui.tab {
            Tab::Review => review::draw_panel(&mut f, ui),
            Tab::Settings => ui.settings.draw(&mut f, &ui.snapshot.profiles),
            Tab::Files => files::view::draw(&mut f, &mut ui.files),
            Tab::Changes => ui.changes.draw(&mut f),
            Tab::Worktrees => ui.worktrees.draw(&mut f, &ui.active_repo, &ui.initial_repo),
        };
        // Sub-panel footer
        f.surface(Plain);
        f.rule_h(0, h - 2, w);
        f.fill(0, h - 1, w, Plain);
        let mut fx = 2;
        let back = "Esc Back";
        f.bold(true);
        f.line(fx, h - 1, 3, "Esc", BLUE, None);
        f.bold(false);
        f.line(fx + 4, h - 1, 4, "Back", MUTED, None);
        f.add_hit(fx, fx + back.width(), h - 1, Hit::Back);
        fx += back.width() + 2;
        if let Some((badge, color)) = status_badge(&ui.message) {
            f.dim(true);
            f.line(fx, h - 1, 1, "·", MUTED, None);
            f.dim(false);
            fx += 2;
            let bw = badge.width().min(w.saturating_sub(fx + 2));
            f.bold(true);
            f.line_ellipsis(fx, h - 1, bw, &badge, color, None);
            f.bold(false);
            fx += bw + 2;
        }
        if fx + 4 < w {
            f.dim(true);
            f.line(fx, h - 1, 1, "·", MUTED, None);
            f.dim(false);
            fx += 2;
            f.footer_hints(fx, h - 1, w.saturating_sub(1), hint);
        }
    }
    f
}

pub fn draw(ui: &mut Ui, screen: &mut Screen) -> Result<Frame> {
    let (w, h) = terminal::size()?;
    let (w, h) = (w as usize, h as usize);
    let scratch = std::mem::take(&mut screen.scratch);
    let mut f = render_with_cells(ui, w, h, scratch);
    let cells = std::mem::take(&mut f.cells);
    let force_clear = std::mem::take(&mut ui.reset_screen);
    let mut out = io::stdout().lock();
    screen.present(w, h, cells, force_clear, &mut out)?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_grid(w: usize, h: usize, text: &str) -> Vec<Cell> {
        let mut f = Frame::init_grid(w, h, Vec::new());
        f.line(0, 0, w, text, TEXT, None);
        f.cells
    }

    #[test]
    fn screen_uses_synchronized_updates_skips_identical_frames_and_clears_only_when_needed() {
        let mut screen = Screen::default();
        let mut out = Vec::new();

        // First frame wraps in DEC 2026 sync markers and clears the screen.
        assert!(
            screen
                .present(80, 24, make_grid(80, 24, "frame-1"), false, &mut out)
                .unwrap()
        );
        let first = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(first.starts_with("\x1b[?2026h"));
        assert!(first.ends_with("\x1b[?2026l"));
        assert!(first.contains("\x1b[2J"));
        assert!(first.contains("frame-1"));

        // Identical frame at the same size writes nothing.
        assert!(
            !screen
                .present(80, 24, make_grid(80, 24, "frame-1"), false, &mut out)
                .unwrap()
        );
        assert!(out.is_empty());

        // Changed frame at the same size updates atomically without ClearType::All,
        // emitting only the changed character '2'.
        assert!(
            screen
                .present(80, 24, make_grid(80, 24, "frame-2"), false, &mut out)
                .unwrap()
        );
        let second = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(second.starts_with("\x1b[?2026h"));
        assert!(second.ends_with("\x1b[?2026l"));
        assert!(!second.contains("\x1b[2J"));
        assert!(second.contains('2'));
        assert!(!second.contains("frame-"));

        // Resize clears again even if the text matches.
        assert!(
            screen
                .present(100, 24, make_grid(100, 24, "frame-2"), false, &mut out)
                .unwrap()
        );
        let resized = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(resized.contains("\x1b[2J"));
        assert!(resized.contains("frame-2"));

        // Forced clear (e.g. after returning from an external shell) repaints identical body.
        assert!(
            screen
                .present(100, 24, make_grid(100, 24, "frame-2"), true, &mut out)
                .unwrap()
        );
        let forced = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(forced.contains("\x1b[2J"));
        assert!(forced.contains("frame-2"));
    }

    #[test]
    fn status_badge_classifies_error_success_amber_and_empty_messages() {
        assert_eq!(status_badge(""), None);
        assert_eq!(
            status_badge("Failed · boom"),
            Some(("✗ Failed · boom".into(), ERROR))
        );
        assert_eq!(
            status_badge("Save failed · io"),
            Some(("✗ Save failed · io".into(), ERROR))
        );
        assert_eq!(
            status_badge("Refresh failed · git"),
            Some(("✗ Refresh failed · git".into(), ERROR))
        );
        assert_eq!(status_badge("Saved"), Some(("✓ Saved".into(), SUCCESS)));
        assert_eq!(
            status_badge("Queued 3"),
            Some(("✓ Queued 3".into(), SUCCESS))
        );
        assert_eq!(status_badge("Deleted"), Some(("✓ Deleted".into(), SUCCESS)));
        assert_eq!(
            status_badge("Review requested"),
            Some(("✓ Review requested".into(), SUCCESS))
        );
        assert_eq!(
            status_badge("Cancelled"),
            Some(("✓ Cancelled".into(), SUCCESS))
        );
        assert_eq!(status_badge("Saving…"), Some(("Saving…".into(), AMBER)));
    }

    #[test]
    fn draw_tabs_uses_compact_labels_and_suppresses_hits_while_editing() {
        let mut ui = Ui {
            tab: Tab::Files,
            ..Ui::default()
        };
        // Narrow frame triggers compact single-letter tab labels.
        let mut f = Frame {
            w: 15,
            h: 5,
            ..Frame::default()
        };
        draw_tabs(&mut f, &ui);
        let out = f.render_text();
        assert!(!out.contains("Worktrees"));
        assert!((0..15).any(|x| f.hit(x, 0) == Some(Hit::Tab(Tab::Worktrees))));

        // While editing, tab hits are suppressed.
        ui.files.editing = true;
        let mut f2 = Frame {
            w: 80,
            h: 5,
            ..Frame::default()
        };
        draw_tabs(&mut f2, &ui);
        assert!((0..80).all(|x| f2.hit(x, 0).is_none()));
    }

    #[test]
    fn render_shows_resize_guard_when_terminal_is_too_small() {
        let mut ui = Ui::default();
        let f_short = render(&mut ui, 80, 12); // f.h = 11 < 13
        let out_short = f_short.render_text();
        assert!(out_short.contains("Resize · q quit"));

        let f_narrow = render(&mut ui, 23, 24); // w = 23 < 24
        let out_narrow = f_narrow.render_text();
        assert!(out_narrow.contains("Resize · q quit"));
    }
}
