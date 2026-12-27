use super::{Panel, RowItem, WORKTREE_ACTIONS};
use crate::ui::{
    K, Tab, Ui,
    components::edit_text,
    suspend_and_run_shell,
    view::{Frame, Hit},
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyModifiers, MouseEventKind as Mouse};

impl Ui {
    fn worktree_enter(&mut self) -> Result<bool> {
        match self.worktrees.panel {
            Panel::Worktrees => {
                match self.worktrees.selected_item() {
                    Some(RowItem::Worktree(wi)) => {
                        let wt = self.worktrees.worktrees[wi].clone();
                        if wt.prunable {
                            anyhow::bail!("Worktree is stale · press P to prune");
                        }
                        self.open_worktree(&wt.path)?;
                    }
                    Some(RowItem::LocalBranch(bi) | RowItem::RemoteBranch(bi)) => {
                        let b = self.worktrees.branches[bi].clone();
                        self.worktrees.open_new_form(Some(&b));
                    }
                    Some(RowItem::RemoteToggle(_)) => {
                        self.worktrees.toggle_remotes();
                    }
                    None => {}
                }
                Ok(false)
            }
            Panel::Actions(action_pos) => {
                self.worktrees.panel = Panel::Worktrees;
                if let Some((c, _)) = WORKTREE_ACTIONS.get(action_pos) {
                    return self.worktree_action(*c);
                }
                Ok(false)
            }
            Panel::Remove(_) => {
                let active = self.repo().to_owned();
                let initial = self.initial_repo.clone();
                self.message = self.worktrees.confirm_remove(&active, &initial, false)?;
                self.worktrees.refresh(&active)?;
                self.worktrees.panel = Panel::Worktrees;
                Ok(false)
            }
            Panel::DeleteBranch(_) => {
                let active = self.repo().to_owned();
                self.message = self.worktrees.confirm_delete_branch(false)?;
                self.worktrees.refresh(&active)?;
                self.worktrees.panel = Panel::Worktrees;
                Ok(false)
            }
            Panel::New(_) | Panel::Merge(_) | Panel::Includes(_) => Ok(false),
        }
    }

    fn worktree_panel_action(&mut self, c: char) -> Result<bool> {
        match self.worktrees.panel {
            Panel::Worktrees => self.worktree_action(c),
            Panel::Merge(_) => self.merge_action(c),
            Panel::Remove(_) => self.remove_action(c),
            Panel::DeleteBranch(_) => self.delete_branch_action(c),
            Panel::Includes(_) => self.includes_action(c),
            Panel::New(_) | Panel::Actions(_) => Ok(false),
        }
    }

    fn worktree_action(&mut self, c: char) -> Result<bool> {
        match c {
            '/' => {
                self.worktrees.search_active = true;
                self.worktrees.query_cursor = self.worktrees.query.len();
            }
            'n' => {
                self.worktrees.open_new_form(None);
            }
            'M' => {
                let active = self.repo().to_owned();
                let initial = self.initial_repo.clone();
                self.worktrees.open_merge(&active, &initial)?;
            }
            'D' => {
                let active = self.repo().to_owned();
                let initial = self.initial_repo.clone();
                self.worktrees.open_remove(&active, &initial)?;
            }
            'P' => {
                self.message = self.worktrees.prune()?;
                let active = self.repo().to_owned();
                self.worktrees.refresh(&active)?;
            }
            'i' => {
                self.worktrees.open_includes()?;
            }
            'h' => {
                self.message = self.worktrees.toggle_hook()?;
            }
            'u' => {
                let active = self.repo().to_owned();
                self.worktrees.refresh(&active)?;
                self.message = "Refreshed".into();
            }
            '?' => {
                self.worktrees.panel = Panel::Actions(0);
            }
            'p' => {
                if let Some(prev) = self.prev_repo.clone() {
                    self.switch_worktree(&prev)?;
                } else {
                    self.message = "No previous worktree".into();
                }
            }
            'R' => {
                self.worktrees.toggle_remotes();
            }
            'q' => {
                self.flush()?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn edit_worktree_search(&mut self, key: K, paste: Option<String>) {
        let manager = &mut self.worktrees;
        match key {
            K::Esc => {
                manager.query.clear();
                manager.query_cursor = 0;
                manager.search_active = false;
            }
            K::Enter => {
                manager.search_active = false;
                return;
            }
            K::Down => {
                manager.move_by(1);
                return;
            }
            K::Up => {
                manager.move_by(-1);
                return;
            }
            K::Char(_) | K::Backspace | K::Null => {
                let paste = paste.map(|text| text.chars().filter(|c| !c.is_control()).collect());
                if !edit_text(&mut manager.query, &mut manager.query_cursor, key, paste) {
                    return;
                }
            }
            _ => return,
        }
        manager.pos = 0;
        manager.request_selected_detail();
    }

    pub(super) fn open_worktree(&mut self, path: &str) -> Result<()> {
        self.open_worktree_in(path, None)
    }

    pub(super) fn open_worktree_in(
        &mut self,
        path: &str,
        app: Option<crate::domain::OpenApp>,
    ) -> Result<()> {
        let cwd = std::path::PathBuf::from(self.repo());
        let mut suspended = false;
        let result = crate::worktree::open::open_in_with(&cwd, Some(path), app, |target| {
            suspended = true;
            suspend_and_run_shell(target)
        });
        if suspended {
            self.reset_screen = true;
        }
        self.message = result?.message;
        Ok(())
    }

    pub(in crate::ui) fn worktrees_input(&mut self, ev: Event, frame: &Frame) -> Result<bool> {
        let key = match ev {
            Event::Paste(text) if matches!(self.worktrees.panel, Panel::New(_)) => {
                self.edit_worktree_new(K::Null, Some(text))?;
                return Ok(false);
            }
            Event::Paste(text) if self.worktrees.search_active => {
                self.edit_worktree_search(K::Null, Some(text));
                return Ok(false);
            }
            Event::Mouse(mouse) => match mouse.kind {
                Mouse::Down(event::MouseButton::Left) => {
                    let hit = frame.hit(mouse.column as usize, mouse.row as usize);
                    match hit {
                        Some(Hit::Back) => K::Esc,
                        Some(Hit::Row(i)) if matches!(self.worktrees.panel, Panel::Worktrees) => {
                            self.worktrees.pos = i;
                            self.worktrees.request_selected_detail();
                            K::Enter
                        }
                        Some(Hit::Row(i)) if matches!(self.worktrees.panel, Panel::Actions(_)) => {
                            self.worktrees.panel = Panel::Actions(i);
                            K::Enter
                        }
                        Some(Hit::Key(c)) => {
                            return self.worktree_panel_action(c);
                        }
                        _ => return Ok(false),
                    }
                }
                Mouse::ScrollDown | Mouse::ScrollUp => {
                    let delta = if mouse.kind == Mouse::ScrollDown {
                        1
                    } else {
                        -1
                    };
                    self.worktrees.move_panel(delta);
                    return Ok(false);
                }
                _ => return Ok(false),
            },
            Event::Key(k)
                if k.kind != event::KeyEventKind::Release
                    && !k.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                k.code
            }
            _ => return Ok(false),
        };
        if matches!(self.worktrees.panel, Panel::New(_)) {
            self.edit_worktree_new(key, None)?;
            return Ok(false);
        }
        if self.worktrees.search_active {
            self.edit_worktree_search(key, None);
            return Ok(false);
        }
        match key {
            K::Down | K::Char('j') | K::Tab => self.worktrees.move_panel(1),
            K::Up | K::Char('k') => self.worktrees.move_panel(-1),
            K::PageDown => self.worktrees.move_panel(8),
            K::PageUp => self.worktrees.move_panel(-8),
            K::Enter => return self.worktree_enter(),
            K::Delete | K::Backspace if matches!(self.worktrees.panel, Panel::Worktrees) => {
                match self.worktrees.selected_item() {
                    Some(RowItem::Worktree(_)) => {
                        let active = self.repo().to_owned();
                        let initial = self.initial_repo.clone();
                        self.worktrees.open_remove(&active, &initial)?;
                    }
                    Some(RowItem::LocalBranch(_)) => {
                        self.worktrees.open_delete_branch()?;
                    }
                    _ => anyhow::bail!("Select a worktree or local branch to delete"),
                }
            }
            K::Esc if !matches!(self.worktrees.panel, Panel::Worktrees) => {
                self.worktrees.panel = Panel::Worktrees;
            }
            K::Esc => self.switch_tab(Tab::Review)?,
            K::Char(c) => return self.worktree_panel_action(c),
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample_wt;
    use super::*;

    #[test]
    fn edit_worktree_search_handles_navigation_enter_and_esc() {
        let mut ui = Ui::default();
        ui.worktrees.worktrees = vec![
            sample_wt("/repo", Some("main"), true),
            sample_wt("/wt/feat", Some("feat/a"), false),
        ];
        ui.worktrees.search_active = true;

        ui.edit_worktree_search(K::Down, None);
        assert_eq!(ui.worktrees.pos, 1);
        ui.edit_worktree_search(K::Up, None);
        assert_eq!(ui.worktrees.pos, 0);

        ui.edit_worktree_search(K::Char('f'), None);
        assert_eq!(ui.worktrees.query, "f");
        assert_eq!(ui.worktrees.pos, 0);

        // Enter keeps query and exits search mode
        ui.edit_worktree_search(K::Enter, None);
        assert!(!ui.worktrees.search_active);
        assert_eq!(ui.worktrees.query, "f");

        // Esc clears query, exits search mode, and resets pos
        ui.worktrees.search_active = true;
        ui.worktrees.pos = 1;
        ui.edit_worktree_search(K::Esc, None);
        assert!(!ui.worktrees.search_active);
        assert!(ui.worktrees.query.is_empty());
        assert_eq!(ui.worktrees.pos, 0);
    }

    #[test]
    fn remote_toggle_via_key_r_and_enter_expands_and_collapses() {
        use crate::worktree::list::{BranchCandidate, BranchKind};

        let mut ui = Ui::default();
        ui.worktrees.worktrees = vec![sample_wt("/repo", Some("main"), true)];
        ui.worktrees.branches = vec![BranchCandidate {
            name: "fix/a".into(),
            kind: BranchKind::Remote,
            r#ref: Some("origin/fix/a".into()),
        }];
        assert!(!ui.worktrees.remotes_expanded);

        // Select the RemoteToggle row (index 1) and press Enter.
        ui.worktrees.pos = 1;
        ui.worktree_enter().unwrap();
        assert!(ui.worktrees.remotes_expanded);

        // Press 'R' to collapse again.
        ui.worktree_action('R').unwrap();
        assert!(!ui.worktrees.remotes_expanded);
    }
}
