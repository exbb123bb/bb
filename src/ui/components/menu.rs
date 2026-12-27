use super::super::view::*;
use unicode_width::UnicodeWidthStr;
pub(in crate::ui) const MENU_TOP: usize = 2;
impl Frame {
    pub(crate) fn menu(
        &mut self,
        pos: usize,
        rows: Vec<(String, Option<(String, crossterm::style::Color)>)>,
    ) {
        let top = MENU_TOP;
        let h = self.h.saturating_sub(top + 2);
        let start = super::viewport(pos, h, rows.len());
        let has_scroll = rows.len() > h && h > 0;
        let right_pad = if has_scroll { 3 } else { 2 };
        for (i, (label, badge)) in rows.iter().enumerate().skip(start).take(h) {
            let active = pos == i;
            let y = top + (i - start);
            self.fill(0, y, self.w, Plain);
            self.row_indicator(0, y, active, true, Some(Hit::Row(i)));
            let badge_w = badge.as_ref().map_or(0, |(b, _)| b.width() + 3);
            let label_w = self.w.saturating_sub(2 + right_pad + badge_w);
            self.bold(active);
            self.line_ellipsis(
                2,
                y,
                label_w,
                label,
                if active { TEXT } else { MUTED },
                Some(Hit::Row(i)),
            );
            if let Some((btext, bcolor)) = badge {
                let bx = self.w.saturating_sub(right_pad + btext.width());
                if bx > 2 + label_w.min(label.width()) + 1 {
                    self.line(bx, y, btext.width(), btext, *bcolor, Some(Hit::Row(i)));
                }
            }
            self.bold(false);
            self.add_hit(0, self.w, y, Hit::Row(i));
        }
        if has_scroll {
            self.scrollbar(self.w.saturating_sub(1), top, h, rows.len(), start);
        }
        self.surface(Plain);
    }
    pub(in crate::ui) fn scroll(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        text: &str,
        offset: &mut usize,
    ) {
        let h = self.h.saturating_sub(y + 2);
        let rows = wrap(text, w);
        *offset = (*offset).min(rows.len().saturating_sub(h));
        for (i, row) in rows.iter().skip(*offset).take(h).enumerate() {
            self.line(
                x,
                y + i,
                w,
                row,
                if i == 0 && *offset == 0 { BLUE } else { TEXT },
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_draws_rows_with_hit_regions_and_scrolls_to_active_pos() {
        let mut f = Frame {
            w: 40,
            h: 7, // h - (MENU_TOP + 2) = 3 visible rows
            ..Frame::default()
        };
        let rows = (0..5)
            .map(|i| (format!("Item {i}"), Some((format!("B{i}"), AMBER))))
            .collect();
        f.menu(4, rows);

        // With 5 rows and 3 visible, viewport(4, 3, 5) = 2 -> rows 2, 3, 4 at y = 2, 3, 4.
        assert_eq!(f.hit(5, MENU_TOP), Some(Hit::Row(2)));
        assert_eq!(f.hit(5, MENU_TOP + 1), Some(Hit::Row(3)));
        assert_eq!(f.hit(5, MENU_TOP + 2), Some(Hit::Row(4)));
        let out = f.render_text();
        assert!(out.contains("▎"));
        assert!(out.contains("Item 4"));
        assert!(out.contains("B4"));
        assert!(out.contains("┃"));
    }

    #[test]
    fn scroll_clamps_offset_to_available_overflow() {
        let mut f = Frame {
            w: 20,
            h: 8, // y=3 -> visible h = 8 - 5 = 3
            ..Frame::default()
        };
        let mut offset = 99;
        f.scroll(2, 3, 16, "l1\nl2\nl3\nl4\nl5", &mut offset);
        assert_eq!(offset, 2);
        let out = f.render_text();
        assert!(out.contains("l3"));
        assert!(out.contains("l5"));
        assert!(!out.contains("l1"));
    }
}
