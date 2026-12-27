use super::Files;
use crate::ui::{
    Event, K, KeyModifiers, Mouse, Tab, Ui, event,
    view::{Frame, Hit},
};
use anyhow::Result;
use crossterm::event::MouseButton;

impl Files {
    pub(super) fn mouse(&mut self, m: event::MouseEvent, frame: &Frame) -> Result<Option<K>> {
        let (x, y) = (m.column as usize, m.row as usize);
        let split = self.split(frame.w);
        let stacked = self.stacked_header(frame.w, frame.h);
        let viewer =
            split == 0 || x > split || stacked.is_some_and(|header| y > frame.top + header);
        let first = frame.top + stacked.unwrap_or(0) + 2;
        let content = (first..frame.top + frame.h.saturating_sub(2)).contains(&y);
        let line = self.offset + y.saturating_sub(first);
        match m.kind {
            Mouse::Up(MouseButton::Left) if self.resizing => {
                self.resizing = false;
                self.save()?;
            }
            Mouse::Drag(MouseButton::Left) if self.resizing => {
                if frame.w >= 72 {
                    self.width = x.clamp(20, frame.w - 32);
                }
            }
            Mouse::Down(MouseButton::Left) if x == split && split > 0 && y >= frame.top => {
                self.resizing = true;
            }
            Mouse::Down(MouseButton::Left) => {
                if self.editing && frame.hit(x, y) == Some(Hit::Back) {
                    return Ok(Some(K::Esc));
                }
                self.editing = false;
                match frame.hit(x, y) {
                    Some(Hit::Key(c)) => return Ok(Some(K::Char(c))),
                    Some(Hit::Back) => return Ok(Some(K::Esc)),
                    Some(Hit::Row(i)) => {
                        self.focus = false;
                        self.pos = i;
                        self.activate()?;
                    }
                    _ if viewer && content && self.current_preview().is_some() => {
                        self.focus = true;
                        self.anchor = m
                            .modifiers
                            .contains(KeyModifiers::SHIFT)
                            .then_some(self.anchor.unwrap_or(self.line));
                        self.line = line.min(self.last_line());
                    }
                    _ => {}
                }
            }
            Mouse::Drag(MouseButton::Left) if self.focus && content => {
                self.anchor.get_or_insert(self.line);
                self.line = line.min(self.last_line());
            }
            Mouse::Down(MouseButton::Right)
                if viewer && content && self.current_preview().is_some() =>
            {
                self.focus = true;
                if self.anchor.is_none() {
                    self.line = line.min(self.last_line());
                }
                return Ok(Some(K::Char('y')));
            }
            Mouse::ScrollDown | Mouse::ScrollUp => {
                self.focus = !self.editing && viewer && self.current_preview().is_some();
                self.move_by(if m.kind == Mouse::ScrollDown { 3 } else { -3 });
            }
            Mouse::ScrollLeft | Mouse::ScrollRight if viewer => {
                self.horizontal = self
                    .horizontal
                    .saturating_add_signed(if m.kind == Mouse::ScrollLeft { -4 } else { 4 });
            }
            _ => {}
        }
        Ok(None)
    }
}

impl Ui {
    pub(in crate::ui) fn files_input(&mut self, ev: Event, frame: &Frame) -> Result<bool> {
        let files = &mut self.files;
        let key = match ev {
            Event::FocusGained => {
                files.refresh();
                return Ok(false);
            }
            Event::Paste(text) if files.editing => {
                files.query.extend(text.chars().filter(|c| !c.is_control()));
                files.filter();
                return Ok(false);
            }
            Event::Mouse(m) => {
                let Some(key) = files.mouse(m, frame)? else {
                    return Ok(false);
                };
                key
            }
            Event::Key(k) if k.kind != event::KeyEventKind::Release => {
                if k.modifiers.contains(KeyModifiers::CONTROL) {
                    if k.code != K::Char('c') {
                        return Ok(false);
                    }
                    if !files.focus || files.anchor.is_none() {
                        return Ok(true);
                    }
                    K::Char('y')
                } else {
                    if files.focus
                        && k.modifiers.contains(KeyModifiers::SHIFT)
                        && matches!(k.code, K::Up | K::Down)
                    {
                        files.anchor.get_or_insert(files.line);
                    }
                    k.code
                }
            }
            _ => return Ok(false),
        };
        self.message.clear();
        if files.editing {
            match key {
                K::Esc | K::Enter => {
                    files.editing = false;
                    return Ok(false);
                }
                K::Backspace => {
                    files.query.pop();
                }
                K::Char(c) => files.query.push(c),
                _ => return Ok(false),
            }
            files.filter();
            return Ok(false);
        }
        let page = frame.h.saturating_sub(4) as isize;
        match key {
            K::Char('q') => return Ok(true),
            K::Char('u') => files.refresh(),
            K::Char('i') => {
                files.plain_icons = !files.plain_icons;
                files.save()?;
            }
            K::Char('/') => {
                files.focus = false;
                files.editing = true;
            }
            K::Esc if files.focus => {
                files.focus = false;
                files.anchor = None;
            }
            K::Esc if !files.query.is_empty() => {
                files.query.clear();
                files.rebuild();
            }
            K::Esc => self.switch_tab(Tab::Review)?,
            K::Tab | K::BackTab if files.rows.get(files.pos).is_some_and(|r| !r.dir) => {
                files.focus = !files.focus
            }
            K::Down | K::Char('j') => files.move_by(1),
            K::Up | K::Char('k') => files.move_by(-1),
            K::PageDown => files.move_by(page),
            K::PageUp => files.move_by(-page),
            K::Home => files.move_by(isize::MIN),
            K::End => files.move_by(isize::MAX),
            K::Char('v') if files.focus => {
                files.anchor = if files.anchor.is_some() {
                    None
                } else {
                    Some(files.line)
                };
            }
            K::Char('y') => {
                files.copy()?;
                self.message = "Sent to terminal clipboard".into();
            }
            K::Char('[' | ']') if frame.w >= 72 => {
                files.width = files
                    .split(frame.w)
                    .saturating_add_signed(if key == K::Char('[') { -3 } else { 3 })
                    .clamp(20, frame.w - 32);
                files.save()?;
            }
            K::Left | K::Char('h') if files.focus => {
                files.horizontal = files.horizontal.saturating_sub(4)
            }
            K::Right | K::Char('l') if files.focus => files.horizontal += 4,
            K::Left | K::Char('h') => {
                if let Some(row) = files.rows.get(files.pos) {
                    if row.open && files.query.is_empty() {
                        files.activate()?;
                    } else if let Some((parent, _)) = row.path.rsplit_once('/')
                        && let Some(i) = files.rows.iter().position(|r| r.path == parent)
                    {
                        files.pos = i;
                    }
                }
            }
            K::Right | K::Char('l') if files.rows.get(files.pos).is_some_and(|r| r.open) => {
                files.move_by(1)
            }
            K::Enter | K::Right | K::Char('l') if !files.focus => files.activate()?,
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::super::preview::Preview;
    use super::super::tests::{dir_row, file_row};
    use super::*;
    use std::fs;

    fn key_ev(code: K, modifiers: KeyModifiers) -> Event {
        Event::Key(event::KeyEvent::new(code, modifiers))
    }

    #[test]
    fn files_input_handles_ctrl_c_esc_unwind_selection_and_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "line1\nline2\nline3\n").unwrap();

        let mut ui = Ui {
            tab: Tab::Files,
            files: Files {
                repo: repo.into(),
                rows: vec![dir_row("src", true), file_row("src/a.txt")],
                pos: 1,
                focus: false,
                query: "a".into(),
                preview: Some(Preview::stub(
                    "src/a.txt",
                    vec!["line1".into(), "line2".into(), "line3".into()],
                )),
                ..Files::default()
            },
            ..Ui::default()
        };
        let frame = Frame {
            w: 100,
            h: 20,
            ..Frame::default()
        };

        // Ctrl-C quits when unfocused
        assert!(
            ui.files_input(key_ev(K::Char('c'), KeyModifiers::CONTROL), &frame)
                .unwrap()
        );

        // Tab focuses viewer; Ctrl-C still quits without anchor
        ui.files_input(key_ev(K::Tab, KeyModifiers::NONE), &frame)
            .unwrap();
        assert!(ui.files.focus);
        assert!(
            ui.files_input(key_ev(K::Char('c'), KeyModifiers::CONTROL), &frame)
                .unwrap()
        );

        // Shift+Down sets anchor and moves line
        ui.files_input(key_ev(K::Down, KeyModifiers::SHIFT), &frame)
            .unwrap();
        assert_eq!(ui.files.anchor, Some(0));
        assert_eq!(ui.files.line, 1);

        // v toggles anchor off then on
        ui.files_input(key_ev(K::Char('v'), KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.files.anchor, None);
        ui.files_input(key_ev(K::Char('v'), KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.files.anchor, Some(1));

        // Esc 1: unfocus & clear anchor
        ui.files_input(key_ev(K::Esc, KeyModifiers::NONE), &frame)
            .unwrap();
        assert!(!ui.files.focus);
        assert_eq!(ui.files.anchor, None);

        // h on child jumps to parent dir
        ui.files_input(key_ev(K::Char('h'), KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.files.pos, 0);

        // l on open dir steps into first child
        ui.files_input(key_ev(K::Char('l'), KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.files.pos, 1);

        // Esc 2: clears query
        ui.files_input(key_ev(K::Esc, KeyModifiers::NONE), &frame)
            .unwrap();
        assert!(ui.files.query.is_empty());

        // Esc 3: switches to Review tab
        ui.files_input(key_ev(K::Esc, KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.tab, Tab::Review);
    }

    #[test]
    fn mouse_handles_divider_drag_shift_click_and_drag_selection() {
        let frame = Frame {
            w: 100,
            h: 20,
            top: 2,
            ..Frame::default()
        };
        let mut files = Files {
            rows: vec![file_row("a.txt")],
            preview: Some(Preview::stub(
                "a.txt",
                vec!["l0".into(), "l1".into(), "l2".into(), "l3".into()],
            )),
            ..Files::default()
        };

        let split = files.split(frame.w);
        files
            .mouse(
                event::MouseEvent {
                    kind: Mouse::Down(MouseButton::Left),
                    column: split as u16,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                },
                &frame,
            )
            .unwrap();
        assert!(files.resizing);

        files
            .mouse(
                event::MouseEvent {
                    kind: Mouse::Drag(MouseButton::Left),
                    column: 10,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                },
                &frame,
            )
            .unwrap();
        assert_eq!(files.width, 20);
        files.resizing = false;

        // Click line 1 (row = first(4) + 1 = 5) in viewer
        files
            .mouse(
                event::MouseEvent {
                    kind: Mouse::Down(MouseButton::Left),
                    column: 50,
                    row: 5,
                    modifiers: KeyModifiers::NONE,
                },
                &frame,
            )
            .unwrap();
        assert!(files.focus);
        assert_eq!(files.line, 1);
        assert_eq!(files.anchor, None);

        // Shift+Click line 3 (row 7) extends selection from line 1
        files
            .mouse(
                event::MouseEvent {
                    kind: Mouse::Down(MouseButton::Left),
                    column: 50,
                    row: 7,
                    modifiers: KeyModifiers::SHIFT,
                },
                &frame,
            )
            .unwrap();
        assert_eq!(files.anchor, Some(1));
        assert_eq!(files.line, 3);

        // Drag to line 2 (row 6) updates line while preserving anchor
        files
            .mouse(
                event::MouseEvent {
                    kind: Mouse::Drag(MouseButton::Left),
                    column: 50,
                    row: 6,
                    modifiers: KeyModifiers::NONE,
                },
                &frame,
            )
            .unwrap();
        assert_eq!(files.anchor, Some(1));
        assert_eq!(files.line, 2);
    }
}
