use super::super::{Event, KeyModifiers, Mouse, Tab, Ui, event};
use super::*;

impl Ui {
    pub(in crate::ui) fn changes_input(&mut self, ev: Event, frame: &Frame) -> Result<bool> {
        let repo = &self.active_repo;
        let key = match ev {
            Event::FocusGained => {
                self.changes.refresh(repo)?;
                return Ok(false);
            }
            Event::Paste(text) => {
                return self
                    .changes
                    .input(repo, K::Null, Some(text), &mut self.message);
            }
            Event::Key(k) if k.modifiers.contains(KeyModifiers::CONTROL) => {
                if k.code != K::Char('s') {
                    return Ok(false);
                }
                K::Char('\x13')
            }
            Event::Key(k) => k.code,
            Event::Mouse(m) => {
                let x = m.column as usize;
                match m.kind {
                    Mouse::Down(event::MouseButton::Left) => match frame.hit(x, m.row as usize) {
                        Some(Hit::Back) => K::Esc,
                        Some(hit) => return self.changes.click(repo, hit, &mut self.message),
                        None => return Ok(false),
                    },
                    Mouse::ScrollDown | Mouse::ScrollUp => {
                        self.changes
                            .scroll(x, if m.kind == Mouse::ScrollDown { 1 } else { -1 });
                        return Ok(false);
                    }
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        if key == K::Esc && !self.changes.editing() && !self.changes.in_diff() {
            self.switch_tab(Tab::Review)?;
            return Ok(false);
        }
        self.changes.input(repo, key, None, &mut self.message)
    }
}
impl Changes {
    fn input(
        &mut self,
        repo: &str,
        key: K,
        paste: Option<String>,
        message: &mut String,
    ) -> Result<bool> {
        message.clear();
        if let Some(Dialog::Commit(editor)) = &mut self.dialog {
            let snapshot = self.snapshot.as_ref().expect("commit opened with snapshot");
            match editor.input(key, paste, repo, snapshot) {
                commit::Outcome::Editing => {}
                commit::Outcome::Cancelled => self.dialog = None,
                commit::Outcome::Committed => {
                    self.dialog = None;
                    self.picks.clear();
                    *message = "Commit created".into();
                    self.refresh(repo)?;
                }
            }
            return Ok(false);
        }
        if paste.is_some() {
            return Ok(false);
        }
        if self.dialog.is_some() {
            match key {
                K::Esc | K::Char('n') => self.dialog = None,
                K::Char('?') if matches!(self.dialog, Some(Dialog::Help)) => self.dialog = None,
                K::Char('Y') if matches!(self.dialog, Some(Dialog::Confirm(..))) => {
                    let Some(Dialog::Confirm(action, _)) = self.dialog.take() else {
                        unreachable!()
                    };
                    self.execute(repo, action, message)?;
                }
                _ => {}
            }
            return Ok(false);
        }
        match key {
            K::Char('q') => return Ok(true),
            K::Esc => {
                self.in_diff = false;
                self.picks.clear();
            }
            K::Tab | K::BackTab => self.in_diff = !self.in_diff,
            K::Enter => self.in_diff = true,
            K::Up | K::Char('k') => self.move_by(-1),
            K::Down | K::Char('j') => self.move_by(1),
            K::PageUp => self.move_by(-(self.page.get() as isize)),
            K::PageDown => self.move_by(self.page.get() as isize),
            K::Home => self.move_by(isize::MIN),
            K::End => self.move_by(isize::MAX),
            K::Left | K::Char('h') if self.in_diff => self.column = self.column.saturating_sub(8),
            K::Right | K::Char('l') if self.in_diff => {
                self.column = (self.column + 8).min(self.max_line_width());
            }
            K::Char(' ') if self.in_diff => self.toggle_pick(),
            K::Char(key @ '1'..='3') => {
                self.select_mode(repo, COMPARISONS[(key as u8 - b'1') as usize].0)?
            }
            K::Char('m') => {
                let next = match self.comparison {
                    Comparison::Local => Comparison::Branch,
                    Comparison::Branch => Comparison::Last,
                    Comparison::Last => Comparison::Local,
                };
                self.select_mode(repo, next)?;
            }
            K::Char('r') => {
                self.picks.clear();
                self.refresh(repo)?;
            }
            K::Char('?') => self.dialog = Some(Dialog::Help),
            K::Char('e') if self.entry().is_some_and(|e| e.group != Group::Conflict) => {
                self.expanded = !self.expanded;
                self.load_diff(true);
            }
            K::Char('g') => self.file_action(repo, 'S', message)?,
            K::Char(key @ ('s' | 'u' | 'U' | 'd' | 'D')) => self.file_action(repo, key, message)?,
            K::Char(key @ ('o' | 'O' | 't' | 'T' | 'b' | 'B')) => {
                self.resolve(repo, key, message)?
            }
            K::Char('x') => {
                if let Some(entry) = self.entry().filter(|e| e.group == Group::Conflict) {
                    self.dialog = Some(Dialog::Confirm(
                        Pending::Files(vec![entry.clone()], Action::Delete),
                        format!("Resolve conflict by deleting {}?", entry.path),
                    ));
                }
            }
            K::Char('c') if self.comparison == Comparison::Local => {
                if let Some(snapshot) = &self.snapshot {
                    self.dialog = Some(Dialog::Commit(commit::Editor::new(
                        snapshot.merge_message.clone(),
                    )));
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn click(&mut self, repo: &str, hit: Hit, message: &mut String) -> Result<bool> {
        match hit {
            Hit::Key(key) => self.input(repo, K::Char(key), None, message),
            Hit::Row(index) if !self.editing() => {
                self.in_diff = false;
                self.select_file(index);
                Ok(false)
            }
            Hit::Line(index) if !self.editing() => {
                self.in_diff = true;
                self.line = index;
                self.toggle_pick();
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn scroll(&mut self, x: usize, delta: isize) {
        if !self.editing() {
            if self.split.get() > 0 {
                self.in_diff = x >= self.split.get();
            }
            self.move_by(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn confirm_dialog_accepts_uppercase_y_and_rejects_lowercase_y() {
        let mut msg = String::new();
        let mut c = Changes {
            dialog: Some(Dialog::Confirm(
                Pending::Files(vec![], Action::Discard),
                "Discard?".into(),
            )),
            ..Changes::default()
        };

        // Lowercase 'y' is ignored and keeps the confirm dialog open.
        assert!(!c.input("", K::Char('y'), None, &mut msg).unwrap());
        assert!(matches!(c.dialog, Some(Dialog::Confirm(..))));

        // Uppercase 'Y' consumes the dialog and calls execute (which errors without a snapshot).
        let err = c.input("", K::Char('Y'), None, &mut msg).unwrap_err();
        assert_eq!(err.to_string(), "Changes unavailable");
        assert!(c.dialog.is_none());
    }

    #[test]
    fn esc_unwinds_dialog_then_diff_and_clears_picks() {
        let mut msg = String::new();
        let mut c = Changes {
            in_diff: true,
            picks: BTreeSet::from([3]),
            dialog: Some(Dialog::Help),
            ..Changes::default()
        };

        // First Esc closes the dialog without touching in_diff or picks.
        c.input("", K::Esc, None, &mut msg).unwrap();
        assert!(c.dialog.is_none());
        assert!(c.in_diff);
        assert_eq!(c.picks, BTreeSet::from([3]));

        // Second Esc exits diff and clears picks.
        c.input("", K::Esc, None, &mut msg).unwrap();
        assert!(!c.in_diff);
        assert!(c.picks.is_empty());
    }

    #[test]
    fn m_cycles_comparison_local_branch_last_local() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap().to_string();
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["init", "-b", "main"])
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(dir.path().join("a.txt"), "hi\n").unwrap();
        for args in [&["add", "."][..], &["commit", "-m", "init"]] {
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .env(
                        "GIT_CONFIG_GLOBAL",
                        concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                    )
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }

        let mut msg = String::new();
        let mut c = Changes {
            repo: repo.clone(),
            comparison: Comparison::Local,
            ..Changes::default()
        };

        c.input(&repo, K::Char('m'), None, &mut msg).unwrap();
        assert_eq!(c.comparison, Comparison::Branch);

        c.input(&repo, K::Char('m'), None, &mut msg).unwrap();
        assert_eq!(c.comparison, Comparison::Last);

        c.input(&repo, K::Char('m'), None, &mut msg).unwrap();
        assert_eq!(c.comparison, Comparison::Local);
    }

    #[test]
    fn commit_dialog_takes_precedence_and_closes_on_esc() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap().to_string();
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["init", "-b", "main"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let snap = changes::load(&repo, Comparison::Local).unwrap();
        let mut msg = String::new();
        let mut c = Changes {
            repo: repo.clone(),
            snapshot: Some(Arc::new(snap)),
            dialog: Some(Dialog::Commit(commit::Editor::new("hello".into()))),
            ..Changes::default()
        };

        // 'q' while Commit dialog is open edits text instead of quitting.
        assert!(!c.input(&repo, K::Char('q'), None, &mut msg).unwrap());
        assert!(matches!(c.dialog, Some(Dialog::Commit(_))));

        // Esc cancels the Commit dialog.
        assert!(!c.input(&repo, K::Esc, None, &mut msg).unwrap());
        assert!(c.dialog.is_none());
    }
}
