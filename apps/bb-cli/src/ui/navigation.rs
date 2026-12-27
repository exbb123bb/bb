use super::{
    Event, K, KeyModifiers, Mouse, event,
    view::{Frame, Hit},
};
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Tab {
    Worktrees,
    Files,
    #[default]
    Changes,
    Review,
    Settings,
}

impl Tab {
    // The underlined initial is the shortcut in both wide and compact layouts.
    pub(super) const ALL: [(Self, &'static str); 5] = [
        (Self::Worktrees, "Worktrees"),
        (Self::Files, "Files"),
        (Self::Changes, "Changes"),
        (Self::Review, "Review"),
        (Self::Settings, "Settings"),
    ];

    pub(super) fn target(input: &Event, frame: &Frame) -> Option<Self> {
        match input {
            Event::Key(k)
                if k.kind != event::KeyEventKind::Release
                    && !k.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                let K::Char(c) = k.code else { return None };
                Self::ALL
                    .iter()
                    .find(|(_, label)| label.starts_with(c))
                    .map(|(tab, _)| *tab)
            }
            Event::Mouse(m) if m.kind == Mouse::Down(event::MouseButton::Left) => {
                match frame.hit(m.column as usize, m.row as usize) {
                    Some(Hit::Tab(tab)) => Some(tab),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_tab_has_a_unique_shortcut_and_click_target() {
        let mut frame = Frame::default();
        for (x, (tab, label)) in Tab::ALL.into_iter().enumerate() {
            let key = K::Char(label.chars().next().unwrap());
            assert_eq!(Tab::target(&Event::Key(key.into()), &frame), Some(tab));
            frame.add_hit(x, x + 1, 0, Hit::Tab(tab));
            let click = event::MouseEvent {
                kind: Mouse::Down(event::MouseButton::Left),
                column: x as u16,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(Tab::target(&Event::Mouse(click), &frame), Some(tab));
        }
    }

    #[test]
    fn tab_target_ignores_ctrl_modifiers_key_release_lowercase_and_right_click() {
        let mut frame = Frame::default();
        frame.add_hit(0, 5, 0, Hit::Tab(Tab::Worktrees));

        // Ctrl+W and Ctrl+R are ignored.
        for c in ['W', 'R'] {
            let ev = Event::Key(event::KeyEvent::new(K::Char(c), KeyModifiers::CONTROL));
            assert_eq!(Tab::target(&ev, &frame), None);
        }

        // KeyEventKind::Release is ignored.
        let release = Event::Key(event::KeyEvent::new_with_kind(
            K::Char('W'),
            KeyModifiers::NONE,
            event::KeyEventKind::Release,
        ));
        assert_eq!(Tab::target(&release, &frame), None);

        // Lowercase 'w' / 'r' are ignored.
        for c in ['w', 'r'] {
            let ev = Event::Key(event::KeyEvent::new(K::Char(c), KeyModifiers::NONE));
            assert_eq!(Tab::target(&ev, &frame), None);
        }

        // Right-click on a tab hit is ignored.
        let right_click = Event::Mouse(event::MouseEvent {
            kind: Mouse::Down(event::MouseButton::Right),
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(Tab::target(&right_click, &frame), None);
    }
}
