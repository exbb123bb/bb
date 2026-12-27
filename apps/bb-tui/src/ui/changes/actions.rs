use super::*;
impl Changes {
    pub(super) fn execute(
        &mut self,
        repo: &str,
        action: Pending,
        message: &mut String,
    ) -> Result<()> {
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Changes unavailable"))?;
        match action {
            Pending::Files(entries, action) => snapshot.apply(repo, &entries, action)?,
            Pending::Lines => {
                snapshot.validate(repo)?;
                patch::apply(repo, self.entry().unwrap(), &self.text, &self.picks, true)?;
            }
        }
        self.picks.clear();
        *message = "Changes updated".into();
        self.refresh(repo)
    }

    pub(super) fn file_action(
        &mut self,
        repo: &str,
        key: char,
        message: &mut String,
    ) -> Result<()> {
        let Some(row) = self.rows.get(self.file) else {
            return Ok(());
        };
        let group = row.group();
        let key_lower = key.to_ascii_lowercase();
        let group_action = key.is_ascii_uppercase() || matches!(row, Row::Group(..));
        if self.comparison != Comparison::Local
            || match key_lower {
                's' => group == Group::Staged,
                'u' => group != Group::Staged,
                'd' => group != Group::Unstaged,
                _ => true,
            }
        {
            return Ok(());
        }
        if group == Group::Conflict {
            if group_action {
                *message = "Select a resolved file to stage".into();
                return Ok(());
            }
            if self.error.is_some()
                || self.text == "Binary conflict"
                || self.text.lines().any(|line| line.starts_with("<<<<<<<"))
            {
                *message = "Resolve the conflict before staging".into();
                return Ok(());
            }
        }
        let cursor_pick;
        let picks =
            if key == 's' && self.in_diff && group == Group::Unstaged && self.picks.is_empty() {
                if !self.cursor_is_changed_line() {
                    *message = "Move to a changed line or use the file list".into();
                    return Ok(());
                }
                cursor_pick = BTreeSet::from([self.line]);
                &cursor_pick
            } else {
                &self.picks
            };
        if !group_action && !picks.is_empty() {
            if key_lower == 'd' {
                self.dialog = Some(Dialog::Confirm(
                    Pending::Lines,
                    format!(
                        "Discard {} selected lines in {}?",
                        self.picks.len(),
                        self.entry().unwrap().path,
                    ),
                ));
            } else {
                self.snapshot.as_ref().unwrap().validate(repo)?;
                patch::apply(repo, self.entry().unwrap(), &self.text, picks, false)?;
                self.picks.clear();
                *message = if group == Group::Staged {
                    "Lines unstaged"
                } else {
                    "Lines staged"
                }
                .into();
                self.refresh(repo)?;
            }
            return Ok(());
        }
        let entries: Vec<Entry> = if group_action {
            self.snapshot
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .filter(|entry| entry.group == group && (key_lower != 'd' || entry.code != 'U'))
                .cloned()
                .collect()
        } else {
            self.entry().cloned().into_iter().collect()
        };
        if entries.is_empty() {
            return Ok(());
        }
        if key_lower == 'd' {
            let label = if group_action {
                format!("Discard changes in {} tracked files?", entries.len())
            } else if entries[0].code == 'U' {
                format!("Delete untracked file {}?", entries[0].path)
            } else {
                format!("Discard changes in {}?", entries[0].path)
            };
            self.dialog = Some(Dialog::Confirm(
                Pending::Files(entries, Action::Discard),
                label,
            ));
        } else {
            self.execute(repo, Pending::Files(entries, Action::Toggle), message)?;
        }
        Ok(())
    }

    pub(super) fn resolve(&mut self, repo: &str, key: char, message: &mut String) -> Result<()> {
        let Some(entry) = self.entry().filter(|e| e.group == Group::Conflict) else {
            return Ok(());
        };
        if self.error.is_some() {
            return Ok(());
        }
        let choice = match key.to_ascii_lowercase() {
            'o' => Choice::Current,
            't' => Choice::Incoming,
            _ => Choice::Both,
        };
        if self.text == "Binary conflict" || self.text.is_empty() {
            let action = match choice {
                Choice::Current => Action::Ours,
                Choice::Incoming => Action::Theirs,
                Choice::Both => return Ok(()),
            };
            self.dialog = Some(Dialog::Confirm(
                Pending::Files(vec![entry.clone()], action),
                format!("Take {choice:?} side for {}?", entry.path),
            ));
        } else {
            let snapshot = self.snapshot.as_ref().unwrap();
            snapshot.validate(repo)?;
            conflict::resolve(
                repo,
                entry,
                &self.text,
                key.is_ascii_lowercase().then_some(self.line),
                choice,
            )?;
            *message = "Conflict markers updated".into();
            self.refresh(repo)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn entry(group: Group, path: &str, code: char) -> Entry {
        Entry {
            group,
            path: path.into(),
            from: None,
            code,
        }
    }

    fn init_repo_with_unstaged() -> (TempDir, String, Snapshot) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap().to_string();
        let run = |args: &[&str]| {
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
        };
        run(&["init", "-b", "main"]);
        std::fs::write(dir.path().join("tracked.txt"), "old\n").unwrap();
        run(&["add", "tracked.txt"]);
        run(&["commit", "-m", "init"]);
        std::fs::write(dir.path().join("tracked.txt"), "new\n").unwrap();
        std::fs::write(dir.path().join("untracked.txt"), "hello\n").unwrap();
        let snap = changes::load(&repo, Comparison::Local).unwrap();
        (dir, repo, snap)
    }

    #[test]
    fn file_action_blocks_invalid_group_and_comparison_combinations() {
        let mut msg = String::new();

        // 's' blocked on Staged
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![Row::File(entry(Group::Staged, "a.txt", 'M'))],
            ..Changes::default()
        };
        c.file_action("", 's', &mut msg).unwrap();
        assert!(msg.is_empty() && c.dialog.is_none());

        // 'u' blocked on Unstaged
        c.rows = vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))];
        c.file_action("", 'u', &mut msg).unwrap();
        assert!(msg.is_empty() && c.dialog.is_none());

        // 'd' blocked on Staged
        c.rows = vec![Row::File(entry(Group::Staged, "a.txt", 'M'))];
        c.file_action("", 'd', &mut msg).unwrap();
        assert!(msg.is_empty() && c.dialog.is_none());

        // All blocked on Branch/Last
        c.rows = vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))];
        c.comparison = Comparison::Branch;
        c.file_action("", 'd', &mut msg).unwrap();
        assert!(msg.is_empty() && c.dialog.is_none());
        c.comparison = Comparison::Last;
        c.file_action("", 'd', &mut msg).unwrap();
        assert!(msg.is_empty() && c.dialog.is_none());
    }

    #[test]
    fn file_action_rejects_conflict_group_action_and_unresolved_conflicts() {
        let mut msg = String::new();
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![
                Row::Group(Group::Conflict, 1, DiffStats::default()),
                Row::File(entry(Group::Conflict, "c.txt", 'U')),
            ],
            file: 0,
            ..Changes::default()
        };

        // Group action on Conflict rejected.
        c.file_action("", 's', &mut msg).unwrap();
        assert_eq!(msg, "Select a resolved file to stage");

        // Unresolved conflict markers block 's'.
        c.file = 1;
        c.text = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> other\n".into();
        c.file_action("", 's', &mut msg).unwrap();
        assert_eq!(msg, "Resolve the conflict before staging");

        // Binary conflict blocks 's'.
        msg.clear();
        c.text = "Binary conflict".into();
        c.file_action("", 's', &mut msg).unwrap();
        assert_eq!(msg, "Resolve the conflict before staging");
    }

    #[test]
    fn file_action_in_diff_s_requires_changed_line_when_picks_empty_but_uses_explicit_picks() {
        let mut msg = String::new();
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))],
            in_diff: true,
            text: "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n ctx\n-old\n+new\n".into(),
            line: 3, // " ctx" (not a changed line)
            ..Changes::default()
        };

        c.file_action("", 's', &mut msg).unwrap();
        assert_eq!(msg, "Move to a changed line or use the file list");

        // Explicit picks win even when cursor is on a context line; 'd' opens confirm for selected lines.
        msg.clear();
        c.picks.insert(4);
        c.file_action("", 'd', &mut msg).unwrap();
        match &c.dialog {
            Some(Dialog::Confirm(Pending::Lines, label)) => {
                assert_eq!(label, "Discard 1 selected lines in a.txt?");
            }
            _ => panic!("expected Pending::Lines confirm dialog"),
        }
    }

    #[test]
    fn file_action_discard_prompts_for_group_skipping_untracked_and_single_untracked_vs_tracked() {
        let (_dir, repo, snap) = init_repo_with_unstaged();
        let mut c = Changes {
            repo: repo.clone(),
            comparison: Comparison::Local,
            ..Changes::default()
        };
        assert!(c.accept(Ok(snap)));

        let mut msg = String::new();
        // Group discard 'D' skips untracked 'U' and targets only tracked.txt.
        c.file_action(&repo, 'D', &mut msg).unwrap();
        match c.dialog.take() {
            Some(Dialog::Confirm(Pending::Files(entries, Action::Discard), label)) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].path, "tracked.txt");
                assert_eq!(label, "Discard changes in 1 tracked files?");
            }
            _ => panic!("expected group discard confirm dialog"),
        }

        // Single tracked file discard prompt.
        let tracked_idx = c
            .rows
            .iter()
            .position(|r| matches!(r, Row::File(e) if e.path == "tracked.txt"))
            .unwrap();
        c.file = tracked_idx;
        c.file_action(&repo, 'd', &mut msg).unwrap();
        match c.dialog.take() {
            Some(Dialog::Confirm(Pending::Files(_, Action::Discard), label)) => {
                assert_eq!(label, "Discard changes in tracked.txt?");
            }
            _ => panic!("expected single tracked discard confirm dialog"),
        }

        // Single untracked file discard prompt.
        let untracked_idx = c
            .rows
            .iter()
            .position(|r| matches!(r, Row::File(e) if e.path == "untracked.txt"))
            .unwrap();
        c.file = untracked_idx;
        c.file_action(&repo, 'd', &mut msg).unwrap();
        match c.dialog.take() {
            Some(Dialog::Confirm(Pending::Files(_, Action::Discard), label)) => {
                assert_eq!(label, "Delete untracked file untracked.txt?");
            }
            _ => panic!("expected untracked delete confirm dialog"),
        }
    }

    #[test]
    fn resolve_binary_conflict_confirms_ours_and_theirs_and_ignores_both() {
        let mut msg = String::new();
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![Row::File(entry(Group::Conflict, "bin.dat", 'U'))],
            text: "Binary conflict".into(),
            ..Changes::default()
        };

        c.resolve("", 'o', &mut msg).unwrap();
        match c.dialog.take() {
            Some(Dialog::Confirm(Pending::Files(entries, Action::Ours), label)) => {
                assert_eq!(entries[0].path, "bin.dat");
                assert_eq!(label, "Take Current side for bin.dat?");
            }
            _ => panic!("expected Ours confirm dialog"),
        }

        c.resolve("", 'T', &mut msg).unwrap();
        match c.dialog.take() {
            Some(Dialog::Confirm(Pending::Files(_, Action::Theirs), label)) => {
                assert_eq!(label, "Take Incoming side for bin.dat?");
            }
            _ => panic!("expected Theirs confirm dialog"),
        }

        c.resolve("", 'b', &mut msg).unwrap();
        assert!(c.dialog.is_none());
        c.resolve("", 'B', &mut msg).unwrap();
        assert!(c.dialog.is_none());
    }
}
