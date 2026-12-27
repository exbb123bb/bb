use super::super::K;

/// Edit at a UTF-8 byte boundary. Report edits separately from cursor movement.
pub(in crate::ui) fn edit_text(
    text: &mut String,
    cursor: &mut usize,
    key: K,
    paste: Option<String>,
) -> bool {
    if let Some(value) = paste {
        text.insert_str(*cursor, &value);
        *cursor += value.len();
        return !value.is_empty();
    }
    let old_len = text.len();
    let previous = text[..*cursor]
        .char_indices()
        .next_back()
        .map_or(*cursor, |(i, _)| i);
    let next = *cursor + text[*cursor..].chars().next().map_or(0, char::len_utf8);
    match key {
        K::Char(c) if !c.is_control() => {
            text.insert(*cursor, c);
            *cursor += c.len_utf8();
        }
        K::Backspace => {
            text.drain(previous..*cursor);
            *cursor = previous;
        }
        K::Delete => {
            text.drain(*cursor..next);
        }
        K::Left => *cursor = previous,
        K::Right => *cursor = next,
        K::Home => *cursor = 0,
        K::End => *cursor = text.len(),
        _ => {}
    }
    old_len != text.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_moves_across_unicode_without_reporting_edits() {
        let mut text = String::new();
        let mut cursor = 0;
        let mut edit = |key, paste| edit_text(&mut text, &mut cursor, key, paste);
        assert!(edit(K::Null, Some("a中😊".into())));
        assert!(!edit(K::Left, None));
        assert!(edit(K::Backspace, None));
        assert!(edit(K::Delete, None));
        assert!(!edit(K::Delete, None));
        assert_eq!((text.as_str(), cursor), ("a", 1));
    }

    #[test]
    fn edit_text_handles_home_end_backspace_at_zero_empty_paste_control_chars_and_mid_utf8() {
        let mut text = "a中b".to_string();
        let mut cursor = text.len();

        // Empty paste returns false and leaves text unchanged.
        assert!(!edit_text(
            &mut text,
            &mut cursor,
            K::Null,
            Some(String::new())
        ));

        // Control char is rejected.
        assert!(!edit_text(&mut text, &mut cursor, K::Char('\x07'), None));

        // Home moves to 0 without reporting edit; Backspace at 0 is a no-op.
        assert!(!edit_text(&mut text, &mut cursor, K::Home, None));
        assert_eq!(cursor, 0);
        assert!(!edit_text(&mut text, &mut cursor, K::Backspace, None));
        assert_eq!(text, "a中b");

        // Move right once ('a') and insert UTF-8 in the middle of the string.
        assert!(!edit_text(&mut text, &mut cursor, K::Right, None));
        assert!(edit_text(&mut text, &mut cursor, K::Char('!'), None));
        assert_eq!(text, "a!中b");

        // End moves to end of string without reporting edit.
        assert!(!edit_text(&mut text, &mut cursor, K::End, None));
        assert_eq!(cursor, text.len());
    }
}
