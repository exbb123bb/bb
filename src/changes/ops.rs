use super::{Action, Comparison, Entry, Group, Snapshot, run_bytes};
use anyhow::{Result, bail, ensure};
use std::collections::BTreeSet;

impl Snapshot {
    pub fn apply(&self, repo: &str, entries: &[Entry], action: Action) -> Result<()> {
        ensure!(
            self.mode == Comparison::Local,
            "This comparison is read-only."
        );
        let Some(first) = entries.first() else {
            return Ok(());
        };
        for entry in entries {
            self.check_entry(entry)?;
            ensure!(entry.group == first.group, "Select a single change group.");
        }
        self.validate(repo)?;
        let repo = self.root.as_str();
        let group = first.group;
        let paths: BTreeSet<_> = entries
            .iter()
            .filter(|entry| action != Action::Discard || entry.code != 'U' || entries.len() == 1)
            .flat_map(|entry| {
                entry
                    .from
                    .as_deref()
                    .into_iter()
                    .chain(std::iter::once(entry.path.as_str()))
            })
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        let run_paths = |args: &[&str]| -> Result<()> {
            let args: Vec<_> = args
                .iter()
                .copied()
                .chain(["--"])
                .chain(paths.iter().copied())
                .collect();
            run_bytes(repo, &args)?;
            Ok(())
        };
        match (group, action) {
            (Group::Staged, Action::Toggle) if self.head.is_some() => {
                run_paths(&["restore", "--staged", "--source=HEAD"])
            }
            (Group::Staged, Action::Toggle) => run_paths(&["rm", "--cached", "-r", "-q", "-f"]),
            (_, Action::Toggle) => run_paths(&["add", "-A"]),
            (Group::Unstaged, Action::Discard) if entries.len() == 1 && first.code == 'U' => {
                run_paths(&["clean", "-f", "-q"])
            }
            (Group::Unstaged, Action::Discard) => run_paths(&["restore", "--worktree"]),
            (Group::Conflict, Action::Delete) => run_paths(&["rm", "-q", "-f"]),
            (Group::Conflict, Action::Ours | Action::Theirs) => {
                let side = if action == Action::Ours {
                    "--ours"
                } else {
                    "--theirs"
                };
                run_paths(&["checkout", side])?;
                run_paths(&["add", "-A"])
            }
            _ => bail!("That action is unavailable for this change."),
        }
    }

    pub fn commit(&self, repo: &str, message: &str) -> Result<()> {
        ensure!(
            self.mode == Comparison::Local,
            "This comparison is read-only."
        );
        let message = message.trim();
        ensure!(!message.is_empty(), "Write a commit message first.");
        self.validate(repo)?;
        run_bytes(&self.root, &["commit", "-q", "-m", message])?;
        Ok(())
    }
}
