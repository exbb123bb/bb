mod dialog;
mod menu;
mod text_input;

pub(super) use menu::MENU_TOP;
pub(super) use text_input::edit_text;
pub(super) fn viewport(cursor: usize, visible: usize, total: usize) -> usize {
    cursor
        .saturating_sub(visible / 2)
        .min(total.saturating_sub(visible))
}

#[cfg(test)]
mod tests {
    use super::viewport;

    #[test]
    fn viewport_centers_cursor_and_clamps_at_edges() {
        assert_eq!(viewport(0, 10, 20), 0);
        assert_eq!(viewport(5, 10, 20), 0);
        assert_eq!(viewport(10, 10, 20), 5);
        assert_eq!(viewport(19, 10, 20), 10);
        assert_eq!(viewport(3, 10, 5), 0);
    }
}
