use super::*;
use crate::ui::{
    Tab, Ui,
    view::{Frame, Hit},
};
use crossterm::event::{self, Event, KeyModifiers, MouseEventKind as Mouse};
impl Ui {
    pub(in crate::ui) fn settings_input(&mut self, ev: Event, frame: &Frame) -> Result<bool> {
        let settings = &mut self.settings;
        let key = match ev {
            Event::Paste(text) if settings.editing() => {
                settings.edit_model(
                    K::Null,
                    Some(text),
                    &mut self.snapshot.profiles,
                    &mut self.message,
                )?;
                return Ok(false);
            }
            Event::Mouse(mouse) => match mouse.kind {
                Mouse::Down(event::MouseButton::Left) => {
                    let hit = frame.hit(mouse.column as usize, mouse.row as usize);
                    match hit {
                        Some(Hit::Back) => K::Esc,
                        Some(Hit::Row(i)) if !settings.editing() => {
                            settings.pos = i;
                            K::Enter
                        }
                        Some(Hit::Key(c)) if !settings.editing() => K::Char(c),
                        _ => return Ok(false),
                    }
                }
                Mouse::ScrollDown | Mouse::ScrollUp if !settings.editing() => {
                    let delta = if mouse.kind == Mouse::ScrollDown {
                        1
                    } else {
                        -1
                    };
                    if settings.panel == Panel::Config
                        && frame.usage_at(mouse.column as usize, mouse.row as usize)
                    {
                        settings.usage.offset = settings.usage.offset.saturating_add_signed(delta);
                    } else {
                        settings.move_by(delta);
                    }
                    return Ok(false);
                }
                _ => return Ok(false),
            },
            Event::Key(k) if k.kind != event::KeyEventKind::Release => {
                if k.modifiers.contains(KeyModifiers::CONTROL) {
                    if k.code == K::Char('g') && settings.editing() {
                        settings.model_edit = None;
                        self.message.clear();
                    }
                    return Ok(false);
                }
                k.code
            }
            _ => return Ok(false),
        };
        if settings.editing() {
            settings.edit_model(key, None, &mut self.snapshot.profiles, &mut self.message)?;
            if key == K::Enter {
                self.refresh();
            }
            return Ok(false);
        }
        match key {
            K::Down | K::Char('j') | K::Tab => settings.move_by(1),
            K::Up | K::Char('k') => settings.move_by(-1),
            K::PageDown if settings.panel == Panel::Config => {
                settings.usage.offset = settings.usage.offset.saturating_add(frame.usage_height());
            }
            K::PageUp if settings.panel == Panel::Config => {
                settings.usage.offset = settings.usage.offset.saturating_sub(frame.usage_height());
            }
            K::PageDown => settings.move_by(8),
            K::PageUp => settings.move_by(-8),
            K::Enter => {
                let picking = settings.panel == Panel::ConfigPick;
                settings.enter(&mut self.snapshot.profiles, &mut self.message)?;
                if picking && !settings.editing() {
                    self.refresh();
                }
            }
            K::Esc if settings.panel == Panel::ConfigPick => {
                settings.panel = Panel::Config;
                settings.pos = settings.config_row;
            }
            K::Esc => self.switch_tab(Tab::Review)?,
            K::Char('u') if settings.panel == Panel::Config => settings.usage.refresh(),
            K::Char('q') => {
                self.flush()?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_ev(code: K, modifiers: KeyModifiers) -> Event {
        Event::Key(event::KeyEvent::new(code, modifiers))
    }

    #[test]
    fn ctrl_g_cancels_model_edit_and_esc_unwinds_hierarchy() {
        let mut ui = Ui {
            tab: Tab::Settings,
            message: "err".into(),
            ..Ui::default()
        };
        ui.settings.model_edit = Some(ModelEdit {
            role: Role::Review,
            text: "custom".into(),
            cursor: 6,
        });
        let frame = Frame {
            w: 80,
            h: 24,
            ..Frame::default()
        };

        // Ctrl-G cancels model edit
        ui.settings_input(key_ev(K::Char('g'), KeyModifiers::CONTROL), &frame)
            .unwrap();
        assert!(!ui.settings.editing());
        assert!(ui.message.is_empty());

        // Esc hierarchy: ModelEdit -> ConfigPick -> Config -> Review
        ui.settings.panel = Panel::ConfigPick;
        ui.settings.config_row = 2;
        ui.settings.pos = 0;
        ui.settings_input(key_ev(K::Esc, KeyModifiers::NONE), &frame)
            .unwrap();
        assert!(ui.settings.panel == Panel::Config);
        assert_eq!(ui.settings.pos, 2);

        ui.settings_input(key_ev(K::Esc, KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.tab, Tab::Review);
    }

    #[test]
    fn page_keys_and_mouse_wheel_scroll_usage_or_menu_by_context() {
        let mut ui = Ui {
            tab: Tab::Settings,
            ..Ui::default()
        };
        let frame = Frame {
            w: 80,
            h: 24,
            ..Frame::default()
        };
        let usage_h = frame.usage_height();
        assert!(usage_h > 0);

        // PageDown / PageUp on Config scroll usage offset
        ui.settings_input(key_ev(K::PageDown, KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.settings.usage.offset, usage_h);
        ui.settings_input(key_ev(K::PageUp, KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.settings.usage.offset, 0);

        // Mouse wheel over usage area scrolls usage; over menu area moves pos
        let usage_row = 14;
        assert!(frame.usage_at(5, usage_row));
        ui.settings_input(
            Event::Mouse(event::MouseEvent {
                kind: Mouse::ScrollDown,
                column: 5,
                row: usage_row as u16,
                modifiers: KeyModifiers::NONE,
            }),
            &frame,
        )
        .unwrap();
        assert_eq!(ui.settings.usage.offset, 1);
        assert_eq!(ui.settings.pos, 0);

        ui.settings_input(
            Event::Mouse(event::MouseEvent {
                kind: Mouse::ScrollDown,
                column: 5,
                row: 4,
                modifiers: KeyModifiers::NONE,
            }),
            &frame,
        )
        .unwrap();
        assert_eq!(ui.settings.pos, 1);

        // PageDown on ConfigPick jumps 8 rows (clamped to choices len - 1)
        ui.settings.panel = Panel::ConfigPick;
        ui.settings.pos = 0;
        ui.settings.config_choices = (0..12)
            .map(|i| ConfigChoice {
                value: Some(format!("m{i}")),
                label: format!("m{i}"),
                current: false,
            })
            .collect();
        ui.settings_input(key_ev(K::PageDown, KeyModifiers::NONE), &frame)
            .unwrap();
        assert_eq!(ui.settings.pos, 8);
    }
}
