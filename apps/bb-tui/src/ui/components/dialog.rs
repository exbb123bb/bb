use crate::ui::view::{AMBER, Frame, wrap};
use crossterm::style::Color;

impl Frame {
    pub(in crate::ui) fn dialog_title(&mut self, title: &str, color: Color) {
        self.bold(true);
        self.line_ellipsis(2, 0, self.w.saturating_sub(4), title, color, None);
        self.bold(false);
        self.rule_h(0, 1, self.w);
    }

    pub(in crate::ui) fn text_dialog(&mut self, title: &str, text: &str, cursor: usize) {
        self.dialog_title(title, AMBER);
        let width = self.w.saturating_sub(4);
        let mut offset = wrap(&text[..cursor], width)
            .len()
            .saturating_sub(self.h.saturating_sub(4) / 2);
        let mut display = text.to_owned();
        display.insert(cursor, '█');
        self.scroll(2, 2, width, &display, &mut offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_dialog_renders_title_and_cursor_block_at_position() {
        let mut f = Frame {
            w: 30,
            h: 10,
            ..Frame::default()
        };
        f.text_dialog("Edit note", "hello", 2);
        let out = f.render_text();
        assert!(out.contains("Edit note"));
        assert!(out.contains("he█llo"));
    }
}
