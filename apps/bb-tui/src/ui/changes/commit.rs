use super::*;
use crate::ui::components::{edit_text, viewport};

pub(super) struct Editor {
    text: String,
    cursor: usize,
    error: Option<String>,
}

pub(super) enum Outcome {
    Editing,
    Cancelled,
    Committed,
}

impl Editor {
    pub(super) fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            text,
            error: None,
        }
    }

    /// Keep a rejected message editable so the user can fix it and retry.
    pub(super) fn input(
        &mut self,
        key: K,
        paste: Option<String>,
        repo: &str,
        snapshot: &Snapshot,
    ) -> Outcome {
        match (key, paste) {
            (K::Esc, None) => Outcome::Cancelled,
            (K::Char('\x13'), None) => match snapshot.commit(repo, &self.text) {
                Ok(()) => Outcome::Committed,
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    Outcome::Editing
                }
            },
            (key, paste) => {
                edit_commit(&mut self.text, &mut self.cursor, key, paste);
                Outcome::Editing
            }
        }
    }
    pub(super) fn draw(&self, f: &mut Frame, width: usize) -> &'static str {
        let Self {
            text,
            cursor,
            error,
        } = self;
        let mut display = text.clone();
        display.insert(*cursor, '█');
        let rows = crate::ui::frame::wrap(&display, width);
        let current = crate::ui::frame::wrap(&display[..*cursor], width)
            .len()
            .saturating_sub(1);
        let mut visible = f.h.saturating_sub(6);
        if let Some(error) = error {
            let lines = crate::ui::frame::wrap(error, width);
            let count = lines.len().min(visible / 2);
            visible -= count;
            for (i, line) in lines.iter().rev().take(count).enumerate() {
                f.line(2, f.h - 4 - i, width, line, ERROR, None);
            }
        }
        let start = viewport(current, visible, rows.len());
        for (i, row) in rows.iter().skip(start).take(visible).enumerate() {
            f.line(2, 3 + i, width, row, TEXT, None);
        }
        f.line(
            2,
            f.h.saturating_sub(3),
            width,
            "Ctrl-S Commit",
            SUCCESS,
            Some(Hit::Key('\x13')),
        );
        "Ctrl-S commit · Esc cancel"
    }
}

fn edit_commit(text: &mut String, cursor: &mut usize, key: K, paste: Option<String>) {
    if let Some(paste) = paste {
        let paste = paste.replace("\r\n", "\n").replace('\r', "\n");
        let paste: String = paste
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
            .collect();
        edit_text(text, cursor, key, Some(paste));
        return;
    }
    if key == K::Enter {
        edit_text(text, cursor, key, Some("\n".into()));
        return;
    }
    if !matches!(key, K::Home | K::End | K::Up | K::Down) {
        edit_text(text, cursor, key, None);
        return;
    }
    let start = text[..*cursor].rfind('\n').map_or(0, |i| i + 1);
    let end = text[*cursor..]
        .find('\n')
        .map_or(text.len(), |i| i + *cursor);
    let column = text[start..*cursor].chars().count();
    match key {
        K::Home => *cursor = start,
        K::End => *cursor = end,
        K::Up if start > 0 => {
            let previous_end = start - 1;
            let previous_start = text[..previous_end].rfind('\n').map_or(0, |i| i + 1);
            *cursor = text[previous_start..previous_end]
                .char_indices()
                .nth(column)
                .map_or(previous_end, |(i, _)| previous_start + i);
        }
        K::Down if end < text.len() => {
            let next_start = end + 1;
            let next_end = text[next_start..]
                .find('\n')
                .map_or(text.len(), |i| i + next_start);
            *cursor = text[next_start..next_end]
                .char_indices()
                .nth(column)
                .map_or(next_end, |(i, _)| next_start + i);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commit_cursor_tracks_character_columns_after_paste() {
        let mut text = String::new();
        let mut cursor = 0;
        edit_commit(&mut text, &mut cursor, K::Null, Some("中x\r\n😊".into()));
        assert_eq!(text, "中x\n😊");
        edit_commit(&mut text, &mut cursor, K::Up, None);
        assert_eq!(cursor, "中".len());
        edit_commit(&mut text, &mut cursor, K::Enter, None);
        assert_eq!(text, "中\nx\n😊");
    }

    #[test]
    fn edit_commit_moves_down_home_end_and_clamps_short_lines() {
        let mut text = "abcdef\nxy\n12345".to_string();
        let mut cursor = 5; // 'f' on line 1 (col 5)

        // Down clamps to end of shorter line 2 ("xy").
        edit_commit(&mut text, &mut cursor, K::Down, None);
        assert_eq!(cursor, "abcdef\nxy".len());

        // Home moves to start of line 2.
        edit_commit(&mut text, &mut cursor, K::Home, None);
        assert_eq!(cursor, "abcdef\n".len());

        // End moves to end of line 2.
        edit_commit(&mut text, &mut cursor, K::End, None);
        assert_eq!(cursor, "abcdef\nxy".len());

        // Down to line 3 keeps col 2 ('3').
        edit_commit(&mut text, &mut cursor, K::Down, None);
        assert_eq!(cursor, "abcdef\nxy\n12".len());
    }

    #[test]
    fn edit_commit_paste_strips_control_chars_except_tab_and_newline() {
        let mut text = String::new();
        let mut cursor = 0;
        edit_commit(
            &mut text,
            &mut cursor,
            K::Null,
            Some("a\x00\x07\tb\r\nc\rd".into()),
        );
        assert_eq!(text, "a\tb\nc\nd");
        assert_eq!(cursor, text.len());
    }
}
