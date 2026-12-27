use super::notes::Draft;
use super::*;
use crate::ui::view::{Frame, Hit};
impl Ui {
    fn enter(&mut self) -> Result<bool> {
        let i = self.review.pos;
        match self.review.panel {
            Panel::List => return self.action('e'),
            Panel::Actions => {
                self.review.panel = Panel::List;
                return self.action(ACTIONS[i].0);
            }
            Panel::Modes => {
                self.review.mode = i;
                launch::review(
                    self.repo(),
                    self.snap(),
                    (!self.review.filter.is_empty()).then_some(&self.review.filter),
                )?;
                self.message = "Review requested".into();
                self.refresh();
            }
            Panel::Filter => {
                self.review.filter = self.review.choices[i].clone();
                self.rebuild();
                self.review.offset = 0;
            }
            Panel::Queues => {
                self.preview(self.review.queue_modes[i])?;
                return Ok(false);
            }
            Panel::Jobs => {
                let jobs = self.jobs();
                let job = jobs.get(i).context("No reviewers")?;
                let snap = self.snapshot.comparison(job.mode);
                if let Some(id) = job.id {
                    data::cancel(self.repo(), snap, id)?;
                    self.message = "Cancelled".into();
                } else {
                    launch::review(self.repo(), snap, Some(job.name))?;
                    self.message = "Review requested".into();
                }
                self.refresh();
                return Ok(false);
            }
            Panel::Preview | Panel::Coverage => return Ok(false),
            Panel::Receipt => {}
        }
        self.review.panel = Panel::List;
        Ok(false)
    }

    fn action(&mut self, c: char) -> Result<bool> {
        if self.review.panel == Panel::Preview {
            return self.fix_action(c);
        }
        if self.review.panel == Panel::Coverage {
            if c == 'u' {
                self.message = "Refreshing…".into();
                self.refresh();
            }
            return Ok(false);
        }
        if self.review.panel != Panel::List {
            return Ok(false);
        }
        self.review.pos = 0;
        match c {
            'p' => {
                if let Some(prev) = self.prev_repo.clone() {
                    self.switch_worktree(&prev)?;
                } else {
                    self.message = "No previous worktree".into();
                }
            }
            'q' => {
                self.flush()?;
                return Ok(true);
            }
            '?' => self.review.panel = Panel::Actions,
            'V' => {
                self.review.choices = vec![String::new()];
                for m in MODES {
                    let snap = self.snapshot.comparison(m);
                    for name in items(&snap["reviewers"])
                        .iter()
                        .map(|r| s(&r["name"]))
                        .chain(items(&snap["findings"]).iter().map(|r| s(&r["reviewer"])))
                    {
                        if !self.review.choices.iter().any(|n| n == name) {
                            self.review.choices.push(name.into());
                        }
                    }
                }
                self.review.panel = Panel::Filter;
            }
            'J' => self.review.panel = Panel::Jobs,
            'w' => self.review.panel = Panel::Coverage,
            'r' => {
                self.review.panel = Panel::Modes;
                self.review.pos = if self.snap()["error"].is_string() {
                    MODES
                        .iter()
                        .position(|m| !self.snapshot.comparison(*m)["error"].is_string())
                        .unwrap_or(self.review.mode)
                } else {
                    self.review.mode
                };
            }
            'u' => {
                self.review.cached = None;
                self.review.excerpt = None;
                self.message = "Refreshing…".into();
                self.refresh();
            }
            'f' | 'd' | 'c' => self.mark(c)?,
            'D' => self.delete_finding()?,
            'a' => {
                let mut count = 0;
                for m in MODES {
                    let rows = self
                        .review
                        .rows
                        .iter()
                        .filter(|r| r.mode == m && r.eligible())
                        .map(|r| r.guard.clone())
                        .collect::<Vec<_>>();
                    if !rows.is_empty() {
                        let updated = data::update(
                            self.repo(),
                            self.snapshot.comparison(m),
                            &rows,
                            Some(Mark::Queued),
                            None,
                            true,
                        )?;
                        self.apply_rows(m, updated);
                        count += rows.len();
                    }
                }
                self.message = format!("Queued {count}");
                self.refresh();
            }
            'n' => {
                let row = self.row()?.clone();
                let text = row.note().to_owned();
                self.review.draft = Some(Draft {
                    snap: self.snapshot.comparison(row.mode).clone(),
                    row,
                    cursor: text.len(),
                    text,
                    due: None,
                });
                self.message = "Editing".into();
            }
            'e' => {
                self.review.offset = 0;
                if self.review.excerpt.take().is_none() {
                    let row = self.row()?;
                    let snap = self.snapshot.comparison(row.mode);
                    let key = excerpt_key(snap, &row.guard);
                    if let Some((_, text)) = self.review.cached.as_ref().filter(|(k, _)| *k == key)
                    {
                        self.review.excerpt = Some((key, text.clone()));
                    } else {
                        let repo = self.repo().to_owned();
                        let generation = self.generation;
                        let target = json!({"mode":snap["mode"],"scope":snap["scope"]});
                        let row = row.guard.clone();
                        let (tx, rx) = mpsc::channel();
                        self.review.pending = Some(rx);
                        self.review.excerpt = Some((key.clone(), "Loading file diff…".into()));
                        std::thread::spawn(move || {
                            let text = data::excerpt(&repo, &target, &row)
                                .unwrap_or_else(|e| format!("File diff unavailable · {e}"));
                            let _ = tx.send((generation, repo, key, text));
                        });
                    }
                    self.review.detail = true;
                }
            }
            'v' => {
                let current = data::Source::load(self.repo().into(), &Db::open()?)?.snapshot()?;
                ensure!(
                    current.branch == self.snapshot.branch,
                    "Branch changed. Refresh first."
                );
                self.accept(current);
                self.review.queue_modes = self.queued_modes();
                self.review.choices = self
                    .review
                    .queue_modes
                    .iter()
                    .map(|mode| mode.as_str().to_owned())
                    .collect();
                match self.review.choices.len() {
                    0 => self.message = "No queued findings".into(),
                    1 => self.preview(self.review.queue_modes[0])?,
                    _ => self.review.panel = Panel::Queues,
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

impl Ui {
    pub(in crate::ui) fn review_input(&mut self, ev: Event, frame: &Frame) -> Result<bool> {
        let key = match ev {
            Event::Paste(text) if self.review.editing() => {
                self.edit(K::Null, Some(text))?;
                return Ok(false);
            }
            Event::Mouse(mouse) => {
                let x = mouse.column as usize;
                let y = mouse.row as usize;
                match mouse.kind {
                    Mouse::Down(event::MouseButton::Left) => {
                        let hit = frame.hit(x, y);
                        if self.review.editing() && hit != Some(Hit::Back) {
                            return Ok(false);
                        }
                        match hit {
                            Some(Hit::Key(c)) => return self.action(c),
                            Some(Hit::Back) => K::Esc,
                            Some(Hit::Row(i)) if self.review.panel == Panel::List => {
                                self.select(i);
                                return Ok(false);
                            }
                            Some(Hit::Row(i)) => {
                                self.review.pos = i;
                                K::Enter
                            }
                            _ => return Ok(false),
                        }
                    }
                    Mouse::ScrollDown | Mouse::ScrollUp if !self.review.editing() => {
                        if self.review.panel == Panel::List {
                            self.review.detail = frame.detail(x, y);
                        }
                        self.move_by(if mouse.kind == Mouse::ScrollDown {
                            1
                        } else {
                            -1
                        });
                        return Ok(false);
                    }
                    _ => return Ok(false),
                }
            }
            Event::Key(k) if k.kind != event::KeyEventKind::Release => {
                if k.modifiers.contains(KeyModifiers::CONTROL) {
                    if self.review.editing() && k.code == K::Char('g') {
                        self.review.draft = None;
                        self.message = "Draft discarded".into();
                    }
                    return Ok(false);
                }
                k.code
            }
            _ => return Ok(false),
        };
        if self.review.editing() {
            self.edit(key, None)?;
            return Ok(false);
        }
        match key {
            K::Down | K::Char('j') => self.move_by(1),
            K::Up | K::Char('k') => self.move_by(-1),
            K::PageDown => self.move_by(8),
            K::PageUp => self.move_by(-8),
            K::Tab if self.review.panel == Panel::List => self.review.detail = !self.review.detail,
            K::Tab if self.review.panel == Panel::Preview => return self.action('h'),
            K::Tab => self.move_by(1),
            K::Enter => return self.enter(),
            K::Esc => {
                self.review.panel = Panel::List;
                self.review.detail = false;
                self.review.pos = 0;
            }
            K::Char(c) => return self.action(c),
            _ => {}
        }
        Ok(false)
    }

    pub(in crate::ui) fn poll_review(&mut self) -> bool {
        let mut dirty = false;
        if let Some(rx) = &self.review.pending
            && let Ok((generation, repo, key, text)) = rx.try_recv()
        {
            self.review.pending = None;
            if generation == self.generation
                && repo == self.repo()
                && self.review.excerpt.as_ref().is_some_and(|(k, _)| *k == key)
            {
                self.review.cached = Some((key.clone(), text.clone()));
                self.review.excerpt = Some((key, text));
                dirty = true;
            }
        }
        if let Some(d) = &mut self.review.draft
            && d.due.is_some_and(|t| t <= Instant::now())
        {
            d.due = None;
            if let Err(e) = self.flush() {
                self.message = format!("Save failed · {e}");
            }
            dirty = true;
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};

    fn key(code: K) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: Mouse::Down(event::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn capital_v_deduplicates_reviewers_across_modes() {
        let mut ui = Ui::default();
        ui.accept(Snapshot::fixture(json!({
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "reviewers": [{"name": "alpha"}, {"name": "beta"}],
                "findings": [{"reviewer": "beta", "key": "k1"}]
            },
            "uncommitted": {
                "scope": "s2",
                "reviewers": [{"name": "alpha"}],
                "findings": [{"reviewer": "gamma", "key": "k2"}]
            }
        })));

        let f = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        ui.review_input(key(K::Char('V')), &f).unwrap();
        assert!(ui.review.panel == Panel::Filter);
        assert_eq!(ui.review.choices, ["", "alpha", "beta", "gamma"]);
    }

    #[test]
    fn r_skips_errored_modes_when_opening_modes_panel() {
        let mut ui = Ui::default();
        ui.accept(Snapshot::fixture(json!({
            "branchName": "feat",
            "branch": {"scope": "s1", "error": "no base"},
            "uncommitted": {"scope": "s2", "findings": []}
        })));
        ui.review.mode = 0;

        let f = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        ui.review_input(key(K::Char('r')), &f).unwrap();
        assert!(ui.review.panel == Panel::Modes);
        assert_eq!(ui.review.pos, 1);
    }

    #[test]
    fn tab_toggles_detail_in_list_cycles_host_in_preview_and_advances_menus() {
        let mut ui = Ui::default();
        let f = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };

        // In List: toggles detail
        ui.review.panel = Panel::List;
        ui.review.detail = false;
        ui.review_input(key(K::Tab), &f).unwrap();
        assert!(ui.review.detail);

        // In Preview: cycles host
        ui.review.panel = Panel::Preview;
        ui.review.hosts = vec![launch::Host::Rex(None), launch::Host::Herdr];
        ui.review.host = 0;
        ui.review_input(key(K::Tab), &f).unwrap();
        assert_eq!(ui.review.host, 1);

        // In menu (Actions): advances pos
        ui.review.panel = Panel::Actions;
        ui.review.pos = 0;
        ui.review_input(key(K::Tab), &f).unwrap();
        assert_eq!(ui.review.pos, 1);
    }

    #[test]
    fn mouse_clicks_are_suppressed_while_editing_except_back() {
        let mut ui = Ui::default();
        let scope = json!("s1");
        let row = Finding::new(Mode::Branch, &scope, json!({"key": "k1", "note": "hi"}));
        ui.review.draft = Some(Draft {
            row,
            snap: json!({"scope": "s1"}),
            cursor: 2,
            text: "hi".into(),
            due: None,
        });

        let mut f = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        f.add_hit(0, 5, 0, Hit::Key('q'));
        f.add_hit(6, 10, 0, Hit::Back);

        // Clicking Hit::Key('q') is suppressed while editing.
        assert!(!ui.review_input(click(1, 0), &f).unwrap());
        assert!(ui.review.editing());

        // Clicking Hit::Back maps to Esc and closes the draft.
        assert!(!ui.review_input(click(7, 0), &f).unwrap());
        assert!(!ui.review.editing());
    }
}
