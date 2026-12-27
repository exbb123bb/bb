use super::{Panel, WorktreeManager, shorten_home};
use crate::{
    ui::{
        K, Ui,
        components::edit_text,
        view::{AMBER, BLUE, ERROR, Frame, MUTED, Surface::Plain, TEXT},
    },
    worktree::{
        self,
        list::{BranchCandidate, BranchKind, WorktreeInfo},
    },
};
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct NewForm {
    branch: String,
    base: String,
    directory: String,
    dir_edited: bool,
    remote: Option<String>,
    copy_includes: bool,
    switch_after: bool,
    field: usize,
    cursor: usize,
    confirm_large_path: Option<String>,
    large_matched: usize,
    retry_copy_path: Option<String>,
}

impl NewForm {
    fn empty(repo_name: &str, default_base: &str) -> Self {
        Self {
            branch: String::new(),
            base: default_base.to_owned(),
            directory: default_dir(repo_name, ""),
            dir_edited: false,
            remote: None,
            copy_includes: true,
            switch_after: true,
            field: 0,
            cursor: 0,
            confirm_large_path: None,
            large_matched: 0,
            retry_copy_path: None,
        }
    }

    fn from_branch(repo_name: &str, b: &BranchCandidate, default_base: &str) -> Self {
        let remote = if b.kind == BranchKind::Remote {
            b.r#ref
                .as_deref()
                .and_then(|r| r.split_once('/').map(|(rem, _)| rem.to_owned()))
        } else {
            None
        };
        let branch = b.name.clone();
        let directory = default_dir(repo_name, &branch);
        let cursor = branch.len();
        Self {
            branch,
            base: default_base.to_owned(),
            directory,
            dir_edited: false,
            remote,
            copy_includes: true,
            switch_after: true,
            field: 0,
            cursor,
            confirm_large_path: None,
            large_matched: 0,
            retry_copy_path: None,
        }
    }

    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.branch),
            1 => Some(&mut self.base),
            2 => Some(&mut self.directory),
            _ => None,
        }
    }

    fn active_text(&self) -> Option<&str> {
        match self.field {
            0 => Some(&self.branch),
            1 => Some(&self.base),
            2 => Some(&self.directory),
            _ => None,
        }
    }

    fn sync_cursor(&mut self) {
        self.cursor = self.active_text().map_or(0, str::len);
    }

    fn update_auto_dir(&mut self, repo_name: &str) {
        if !self.dir_edited {
            self.directory = default_dir(repo_name, self.branch.trim());
        }
    }
}

fn default_dir(repo_name: &str, branch: &str) -> String {
    if branch.is_empty() {
        return format!("~/.worktrees/{repo_name}/");
    }
    worktree::add::resolve_destination(Path::new("."), repo_name, branch, None)
        .map(|p| shorten_home(&p.to_string_lossy()))
        .unwrap_or_else(|_| format!("~/.worktrees/{repo_name}/{}", branch.replace('/', "-")))
}

fn expand_home(path: &str) -> String {
    crate::host::expand_home(path)
}

impl WorktreeManager {
    pub(super) fn default_base(&self) -> String {
        self.worktrees
            .iter()
            .find(|w| w.main)
            .and_then(|w| w.branch.clone())
            .unwrap_or_else(|| "main".into())
    }

    pub(super) fn existing_worktree_for_branch(&self, branch: &str) -> Option<&WorktreeInfo> {
        let trimmed = branch.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some(trimmed) && !w.prunable)
    }

    pub(super) fn open_new_form(&mut self, from_branch: Option<&BranchCandidate>) {
        let repo_name = self.repo_name().to_owned();
        let base = self.default_base();
        let form = match from_branch {
            Some(b) => NewForm::from_branch(&repo_name, b, &base),
            None => NewForm::empty(&repo_name, &base),
        };
        self.panel = Panel::New(form);
    }
}

fn edit_field(form: &mut NewForm, repo_name: &str, key: K, paste: Option<String>) {
    let mut cursor = form.cursor;
    let Some(text) = form.active_text_mut() else {
        return;
    };
    let changed = edit_text(text, &mut cursor, key, paste);
    form.cursor = cursor;
    if changed {
        match form.field {
            0 => form.update_auto_dir(repo_name),
            2 => form.dir_edited = true,
            _ => {}
        }
    }
}

impl Ui {
    pub(super) fn edit_worktree_new(&mut self, key: K, paste: Option<String>) -> Result<()> {
        let repo_name = self.worktrees.repo_name().to_owned();
        if let Some(text) = paste {
            let clean = text.chars().filter(|c| !c.is_control()).collect();
            if let Panel::New(form) = &mut self.worktrees.panel {
                edit_field(form, &repo_name, K::Null, Some(clean));
            }
            return Ok(());
        }

        // Handle post-create confirmations (large include copy or retry copy).
        if let Panel::New(form) = &self.worktrees.panel {
            if let Some(path) = form.confirm_large_path.clone() {
                match key {
                    K::Char('Y') => {
                        let new_repo = crate::worktree::resolve_repo(std::path::Path::new(&path))?;
                        let (report, ok) =
                            crate::worktree::include::execute(&new_repo, false, true)?;
                        let switch_after = form.switch_after;
                        let branch = form.branch.clone();
                        self.worktrees.panel = Panel::Worktrees;
                        self.finish_worktree_create(
                            &path,
                            if ok {
                                format!("Created {branch} · copied {} files", report.copied.len())
                            } else {
                                format!("Created {branch} · some includes failed")
                            },
                            switch_after,
                        )?;
                    }
                    K::Esc => {
                        let switch_after = form.switch_after;
                        let branch = form.branch.clone();
                        self.worktrees.panel = Panel::Worktrees;
                        self.finish_worktree_create(
                            &path,
                            format!("Created {branch} · skipped includes"),
                            switch_after,
                        )?;
                    }
                    _ => {}
                }
                return Ok(());
            }
            if let Some(path) = form.retry_copy_path.clone() {
                match key {
                    K::Char('c') => {
                        let new_repo = crate::worktree::resolve_repo(std::path::Path::new(&path))?;
                        let (report, ok) =
                            crate::worktree::include::execute(&new_repo, false, false)?;
                        if ok {
                            let switch_after = form.switch_after;
                            let branch = form.branch.clone();
                            self.worktrees.panel = Panel::Worktrees;
                            self.finish_worktree_create(
                                &path,
                                format!("Created {branch} · copied {} files", report.copied.len()),
                                switch_after,
                            )?;
                        } else {
                            self.message = "Include copy failed again".into();
                        }
                    }
                    K::Esc => {
                        let switch_after = form.switch_after;
                        let branch = form.branch.clone();
                        self.worktrees.panel = Panel::Worktrees;
                        self.finish_worktree_create(
                            &path,
                            format!("Created {branch}"),
                            switch_after,
                        )?;
                    }
                    _ => {}
                }
                return Ok(());
            }
        }

        match key {
            K::Esc => {
                self.worktrees.panel = Panel::Worktrees;
            }
            K::Tab | K::Down => {
                if let Panel::New(form) = &mut self.worktrees.panel {
                    form.field = (form.field + 1) % 5;
                    form.sync_cursor();
                }
            }
            K::BackTab | K::Up => {
                if let Panel::New(form) = &mut self.worktrees.panel {
                    form.field = if form.field == 0 { 4 } else { form.field - 1 };
                    form.sync_cursor();
                }
            }
            K::Char(' ') => {
                if let Panel::New(form) = &mut self.worktrees.panel {
                    match form.field {
                        3 => form.copy_includes = !form.copy_includes,
                        4 => form.switch_after = !form.switch_after,
                        _ => edit_field(form, &repo_name, key, None),
                    }
                }
            }
            K::Enter => {
                let Panel::New(form) = &self.worktrees.panel else {
                    bail!("No creation form open");
                };
                let form = form.clone();
                let branch = form.branch.trim().to_owned();
                ensure!(!branch.is_empty(), "Branch name is required");
                if let Some(existing) = self
                    .worktrees
                    .existing_worktree_for_branch(&branch)
                    .cloned()
                {
                    self.worktrees.panel = Panel::Worktrees;
                    if let Some(app) = crate::worktree::open::current_host_app() {
                        self.open_worktree_in(&existing.path, Some(app))?;
                    } else {
                        self.switch_worktree(&existing.path)?;
                    }
                    return Ok(());
                }
                let repo = self
                    .worktrees
                    .repo
                    .clone()
                    .context("No repository context")?;
                let base = (!form.base.trim().is_empty()).then_some(form.base.trim());
                let custom_dir = if form.dir_edited && !form.directory.trim().is_empty() {
                    Some(expand_home(form.directory.trim()))
                } else {
                    None
                };
                let (result, ok) = crate::worktree::add::run_in(
                    &repo,
                    std::path::Path::new(&repo.current),
                    &branch,
                    base,
                    custom_dir.as_deref(),
                    form.remote.as_deref(),
                    !form.copy_includes,
                )?;
                let created_path = result.path;
                if let Some(inc) = &result.includes
                    && inc.requires_confirmation
                {
                    if let Panel::New(f) = &mut self.worktrees.panel {
                        f.confirm_large_path = Some(created_path);
                        f.large_matched = inc.matched;
                    }
                    return Ok(());
                }
                if !ok {
                    if let Panel::New(f) = &mut self.worktrees.panel {
                        f.retry_copy_path = Some(created_path);
                    }
                    self.message = "Worktree created · include copy failed".into();
                    return Ok(());
                }
                let copied = result.includes.as_ref().map_or(0, |i| i.copied);
                let msg = if form.copy_includes && copied > 0 {
                    format!("Created {branch} · copied {copied} files")
                } else {
                    format!("Created {branch}")
                };
                self.worktrees.panel = Panel::Worktrees;
                self.finish_worktree_create(&created_path, msg, form.switch_after)?;
            }
            K::Char(_) | K::Backspace | K::Left | K::Right => {
                if let Panel::New(form) = &mut self.worktrees.panel {
                    edit_field(form, &repo_name, key, None);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish_worktree_create(
        &mut self,
        path: &str,
        msg: String,
        switch_after: bool,
    ) -> Result<()> {
        if let Some(app) = crate::worktree::open::current_host_app() {
            let active = self.repo().to_owned();
            self.worktrees.refresh(&active)?;
            self.worktrees.panel = Panel::Worktrees;
            if switch_after {
                self.open_worktree_in(path, Some(app))?;
            } else {
                self.message = msg;
            }
        } else if switch_after {
            self.switch_worktree(path)?;
            self.message = msg;
        } else {
            let active = self.repo().to_owned();
            self.worktrees.refresh(&active)?;
            self.worktrees.panel = Panel::Worktrees;
            self.message = msg;
        }
        Ok(())
    }
}

pub(super) fn draw(f: &mut Frame, form: &NewForm, mgr: &WorktreeManager) -> &'static str {
    let w = f.w;
    f.dialog_title("New worktree", BLUE);

    let field_val = |idx: usize, val: &str| -> String {
        if form.field == idx {
            let mut s = val.to_owned();
            s.insert(form.cursor.min(s.len()), '█');
            s
        } else {
            val.to_owned()
        }
    };

    let rows: [(&str, String, bool); 5] = [
        ("Branch", field_val(0, &form.branch), form.field == 0),
        (
            "Base",
            if let Some(rem) = &form.remote {
                format!("{rem}/{} (tracking)", form.branch)
            } else {
                field_val(1, &form.base)
            },
            form.field == 1,
        ),
        ("Directory", field_val(2, &form.directory), form.field == 2),
        (
            "",
            format!(
                "[{}] Copy .worktreeinclude files",
                if form.copy_includes { "x" } else { " " }
            ),
            form.field == 3,
        ),
        (
            "",
            format!(
                "[{}] Switch to worktree after creation",
                if form.switch_after { "x" } else { " " }
            ),
            form.field == 4,
        ),
    ];

    for (i, (label, val, active)) in rows.iter().enumerate() {
        let y = 4 + i + usize::from(i >= 3);
        if y >= f.h.saturating_sub(3) {
            break;
        }
        f.fill(0, y, w, Plain);
        f.row_indicator(0, y, *active, true, None);
        if label.is_empty() {
            f.bold(*active);
            f.line_ellipsis(
                2,
                y,
                w.saturating_sub(4),
                val,
                if *active { TEXT } else { MUTED },
                None,
            );
            f.bold(false);
        } else {
            f.line(2, y, 12, label, MUTED, None);
            f.bold(*active);
            f.line_ellipsis(
                15,
                y,
                w.saturating_sub(17),
                val,
                if *active { TEXT } else { MUTED },
                None,
            );
            f.bold(false);
        }
    }

    let info_y = 11;
    if info_y < f.h.saturating_sub(2) {
        if form.confirm_large_path.is_some() {
            f.line_ellipsis(
                2,
                info_y,
                w.saturating_sub(4),
                &format!(
                    "{} files match .worktreeinclude · press Y to copy anyway or Esc to skip",
                    form.large_matched
                ),
                AMBER,
                None,
            );
            return "Y copy anyway · Esc skip";
        }
        if form.retry_copy_path.is_some() {
            f.line_ellipsis(
                2,
                info_y,
                w.saturating_sub(4),
                "Worktree created, but copying includes failed · press c to retry or Esc to close",
                ERROR,
                None,
            );
            return "c retry copy · Esc close";
        }
        if mgr.existing_worktree_for_branch(&form.branch).is_some() {
            f.line_ellipsis(
                2,
                info_y,
                w.saturating_sub(4),
                "Branch already has a worktree · press Enter to switch to it",
                AMBER,
                None,
            );
            return "Enter switch · Esc cancel";
        }
    }

    "Tab next field · Space toggle · Enter create · Esc cancel"
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample_wt;
    use super::*;

    #[test]
    fn from_branch_extracts_remote_and_update_auto_dir_respects_manual_edit() {
        let remote_b = BranchCandidate {
            name: "feat/x".into(),
            kind: BranchKind::Remote,
            r#ref: Some("origin/feat/x".into()),
        };
        let mut form = NewForm::from_branch("demo", &remote_b, "main");
        assert_eq!(form.remote.as_deref(), Some("origin"));
        assert_eq!(form.branch, "feat/x");
        assert_eq!(form.cursor, 6);

        form.branch = "feat/y".into();
        form.update_auto_dir("demo");
        assert!(form.directory.contains("feat-y"));

        form.dir_edited = true;
        form.directory = "/custom/path".into();
        form.branch = "feat/z".into();
        form.update_auto_dir("demo");
        assert_eq!(form.directory, "/custom/path");
    }

    #[test]
    fn expand_home_default_base_and_existing_worktree_lookup() {
        assert_eq!(expand_home("/abs/path"), "/abs/path");
        assert_eq!(expand_home("relative/path"), "relative/path");
        if let Ok(home) = std::env::var("HOME") {
            assert_eq!(expand_home("~/wt/a"), format!("{home}/wt/a"));
        }

        let mut stale = sample_wt("/wt/stale", Some("feat/stale"), false);
        stale.prunable = true;
        let mgr = WorktreeManager {
            worktrees: vec![
                sample_wt("/repo", Some("develop"), true),
                sample_wt("/wt/a", Some("feat/a"), false),
                stale,
            ],
            ..WorktreeManager::default()
        };
        assert_eq!(mgr.default_base(), "develop");
        assert_eq!(
            mgr.existing_worktree_for_branch("  feat/a  ")
                .map(|w| w.path.as_str()),
            Some("/wt/a")
        );
        assert!(mgr.existing_worktree_for_branch("feat/stale").is_none());
        assert!(mgr.existing_worktree_for_branch("   ").is_none());
    }

    #[test]
    fn edit_worktree_new_cycles_fields_toggles_checkboxes_and_rejects_blank_branch() {
        let mut ui = Ui::default();
        ui.worktrees.open_new_form(None);

        // Blank branch rejected on Enter
        assert_eq!(
            ui.edit_worktree_new(K::Enter, None)
                .unwrap_err()
                .to_string(),
            "Branch name is required"
        );

        // Space in text field 0 inserts space
        ui.edit_worktree_new(K::Char('a'), None).unwrap();
        ui.edit_worktree_new(K::Char(' '), None).unwrap();
        assert!(matches!(&ui.worktrees.panel, Panel::New(f) if f.branch == "a "));

        // Cycle forward through all 5 fields and wrap around
        for expected in [1, 2, 3, 4, 0] {
            ui.edit_worktree_new(K::Tab, None).unwrap();
            assert!(matches!(&ui.worktrees.panel, Panel::New(f) if f.field == expected));
        }
        // BackTab wraps from 0 to 4
        ui.edit_worktree_new(K::BackTab, None).unwrap();
        assert!(matches!(&ui.worktrees.panel, Panel::New(f) if f.field == 4));

        // Space toggles checkboxes on fields 4, 3
        ui.edit_worktree_new(K::Char(' '), None).unwrap();
        assert!(matches!(&ui.worktrees.panel, Panel::New(f) if !f.switch_after));

        ui.edit_worktree_new(K::Up, None).unwrap();
        ui.edit_worktree_new(K::Char(' '), None).unwrap();
        assert!(matches!(&ui.worktrees.panel, Panel::New(f) if !f.copy_includes));
    }

    #[test]
    fn draw_new_form_shows_confirm_large_and_retry_copy_prompts() {
        let mgr = WorktreeManager::default();
        let mut form = NewForm::empty("", "main");
        let mut frame = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };

        form.confirm_large_path = Some("/wt/new".into());
        form.large_matched = 42;
        assert_eq!(draw(&mut frame, &form, &mgr), "Y copy anyway · Esc skip");

        form.confirm_large_path = None;
        form.retry_copy_path = Some("/wt/new".into());
        assert_eq!(draw(&mut frame, &form, &mgr), "c retry copy · Esc close");
    }
}
