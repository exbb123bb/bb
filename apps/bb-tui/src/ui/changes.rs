mod actions;
mod commit;
mod diff;
mod input;
mod view;
use super::{
    K, Result,
    view::{AMBER, BLUE, ERROR, Frame, Hit, MUTED, SUCCESS, Surface::Plain, TEXT},
};
use crate::changes::{
    self, Action, Comparison, DiffStats, Entry, Group, Snapshot,
    conflict::{self, Choice},
    patch,
};
use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

const GROUPS: [Group; 3] = [Group::Conflict, Group::Staged, Group::Unstaged];
const COMPARISONS: [(Comparison, char, &str); 3] = [
    (Comparison::Local, '1', "Local"),
    (Comparison::Branch, '2', "Branch"),
    (Comparison::Last, '3', "Last commit"),
];

type DiffKey = (Group, String, bool);
type DiffMessage = (u64, DiffKey, bool, Result<String, String>);
type PrefetchMessage = (u64, HashMap<(Group, String), String>);

#[derive(Default)]
pub(super) struct Changes {
    repo: String,
    comparison: Comparison,
    snapshot: Option<Arc<Snapshot>>,
    snapshot_gen: u64,
    pending: Option<mpsc::Receiver<Result<Snapshot>>>,
    prefetch_rx: Option<mpsc::Receiver<PrefetchMessage>>,
    last_refresh: Option<Instant>,
    rows: Vec<Row>,
    file: usize,
    line: usize,
    column: usize,
    in_diff: bool,
    expanded: bool,
    text: String,
    diff_index: diff::DiffIndex,
    diff_cache: HashMap<DiffKey, Result<String, String>>,
    diff_gen: u64,
    diff_rx: Option<mpsc::Receiver<DiffMessage>>,
    diff_dirty: bool,
    diff_reset: bool,
    error: Option<String>,
    picks: BTreeSet<usize>,
    dialog: Option<Dialog>,
    split: Cell<usize>,
    page: Cell<usize>,
}

#[derive(Clone, PartialEq, Eq)]
enum Row {
    Group(Group, usize, DiffStats),
    File(Entry),
}

impl Row {
    fn group(&self) -> Group {
        match self {
            Self::Group(group, ..) => *group,
            Self::File(entry) => entry.group,
        }
    }
}

enum Dialog {
    Help,
    Confirm(Pending, String),
    Commit(commit::Editor),
}

enum Pending {
    Files(Vec<Entry>, Action),
    Lines,
}

impl Changes {
    pub(super) fn open(&mut self, repo: &str) -> Result<()> {
        if self.repo != repo {
            *self = Self {
                repo: repo.into(),
                ..Self::default()
            };
        }
        self.picks.clear();
        self.request_refresh();
        Ok(())
    }

    pub(super) fn is_loading(&self) -> bool {
        self.pending.is_some() || self.diff_rx.is_some() || self.diff_dirty
    }

    pub(super) fn editing(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn in_diff(&self) -> bool {
        self.in_diff || !self.picks.is_empty()
    }

    fn request_refresh(&mut self) {
        if self.editing() || !self.picks.is_empty() || self.repo.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repo = self.repo.clone();
        let mode = self.comparison;
        std::thread::spawn(move || {
            let _ = tx.send(changes::load(&repo, mode));
        });
        self.pending = Some(rx);
    }

    pub(super) fn refresh(&mut self, repo: &str) -> Result<()> {
        if self.editing() || !self.picks.is_empty() {
            return Ok(());
        }
        anyhow::ensure!(self.repo == repo, "Changes belongs to another worktree");
        // A foreground refresh supersedes any read started before a write or mode switch.
        self.pending = None;
        self.accept(changes::load(repo, self.comparison));
        Ok(())
    }

    pub(super) fn poll(&mut self) -> bool {
        if self.editing() || !self.picks.is_empty() {
            self.pending = None;
            return false;
        }
        let mut changed = false;
        if let Some(rx) = &self.prefetch_rx {
            match rx.try_recv() {
                Ok((gen_id, map)) => {
                    self.prefetch_rx = None;
                    if gen_id == self.snapshot_gen {
                        for ((group, path), diff_text) in map {
                            self.diff_cache
                                .entry((group, path, false))
                                .or_insert(Ok(diff_text));
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.prefetch_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.diff_rx {
            match rx.try_recv() {
                Ok((gen_id, key, reset, result)) => {
                    self.diff_rx = None;
                    if gen_id == self.diff_gen {
                        self.diff_cache.insert(key, result.clone());
                        changed |= self.apply_diff_result(result, reset);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.diff_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.diff_dirty && self.diff_rx.is_none() {
            self.diff_dirty = false;
            self.spawn_diff_load(self.diff_reset);
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    changed |= self.accept(result);
                    return changed;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => return changed,
            }
        }
        if self
            .last_refresh
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            self.request_refresh();
        }
        changed
    }

    fn set_text(&mut self, text: String) {
        let conflict = self
            .entry()
            .is_some_and(|entry| entry.group == Group::Conflict);
        self.diff_index = diff::DiffIndex::build(&text, conflict);
        self.text = text;
    }

    fn apply_diff_result(&mut self, diff: Result<String, String>, reset: bool) -> bool {
        let before_error = self.error.clone();
        let before_len = self.text.len();
        let before_changed = match &diff {
            Ok(next) => self.text != *next || self.error.is_some(),
            Err(err) => self.error.as_deref() != Some(err.as_str()) || !self.text.is_empty(),
        };
        self.error = None;
        match diff {
            Ok(text) => self.set_text(text),
            Err(error) => {
                self.set_text(String::new());
                self.error = Some(error);
            }
        }
        if reset {
            self.reset_lines();
        } else if before_changed {
            self.line = self.line.min(self.line_count().saturating_sub(1));
            self.picks.clear();
        }
        before_changed || before_error != self.error || before_len != self.text.len()
    }

    fn spawn_diff_load(&mut self, reset: bool) {
        let Some((snapshot, entry)) = self.snapshot.clone().zip(self.entry().cloned()) else {
            self.apply_diff_result(Ok(String::new()), reset);
            return;
        };
        let key: DiffKey = (entry.group, entry.path.clone(), self.expanded);
        if let Some(cached) = self.diff_cache.get(&key).cloned() {
            self.apply_diff_result(cached, reset);
            return;
        }
        let gen_id = self.diff_gen;
        let repo = self.repo.clone();
        let expanded = self.expanded;
        let (tx, rx) = mpsc::channel();
        self.diff_rx = Some(rx);
        std::thread::spawn(move || {
            let res = snapshot
                .diff(&repo, &entry, expanded)
                .map_err(|e| e.to_string());
            let _ = tx.send((gen_id, key, reset, res));
        });
    }

    fn queue_diff(&mut self, reset: bool) {
        self.diff_gen += 1;
        self.diff_rx = None;
        let Some(entry) = self.entry() else {
            self.diff_dirty = false;
            self.apply_diff_result(Ok(String::new()), reset);
            return;
        };
        let key: DiffKey = (entry.group, entry.path.clone(), self.expanded);
        if let Some(cached) = self.diff_cache.get(&key).cloned() {
            self.diff_dirty = false;
            self.apply_diff_result(cached, reset);
            return;
        }
        if reset {
            self.reset_lines();
        }
        self.diff_dirty = false;
        self.diff_reset = reset;
        self.spawn_diff_load(reset);
    }

    fn accept(&mut self, result: Result<Snapshot>) -> bool {
        self.last_refresh = Some(Instant::now());
        let selected = self.rows.get(self.file).cloned();
        let before_error = self.error.clone();
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let msg = Some(error.to_string());
                let changed = self.error != msg
                    || self.snapshot.is_some()
                    || !self.rows.is_empty()
                    || !self.text.is_empty();
                self.error = msg;
                self.snapshot = None;
                self.diff_cache.clear();
                self.diff_rx = None;
                self.diff_dirty = false;
                self.rows.clear();
                self.set_text(String::new());
                self.reset_lines();
                return changed;
            }
        };
        let same_snapshot = self.snapshot.as_deref() == Some(&snapshot);
        if same_snapshot && self.error.is_none() {
            return false;
        }
        let same_mode = self
            .snapshot
            .as_ref()
            .is_some_and(|prev| prev.mode() == snapshot.mode());
        let group_idx = match &selected {
            Some(Row::File(before)) => self.rows[..self.file.min(self.rows.len())]
                .iter()
                .filter(|row| matches!(row, Row::File(e) if e.group == before.group))
                .count(),
            _ => 0,
        };
        let mut rows = vec![];
        for group in GROUPS {
            let entries: Vec<_> = snapshot
                .entries
                .iter()
                .filter(|e| e.group == group)
                .collect();
            if !entries.is_empty() {
                if self.comparison == Comparison::Local {
                    rows.push(Row::Group(group, entries.len(), snapshot.stats(group)));
                }
                rows.extend(entries.into_iter().cloned().map(Row::File));
            }
        }
        let find = |group_match: bool| {
            rows.iter().position(|row| match (&selected, row) {
                (Some(Row::File(before)), Row::File(after)) => {
                    before.path == after.path && (!group_match || before.group == after.group)
                }
                (Some(Row::Group(group, ..)), Row::Group(after, ..)) => group == after,
                _ => false,
            })
        };
        let same_group_fallback = || match &selected {
            Some(Row::File(before)) => {
                let mut last = None;
                let mut seen = 0;
                for (i, row) in rows.iter().enumerate() {
                    if matches!(row, Row::File(e) if e.group == before.group) {
                        if seen == group_idx {
                            return Some(i);
                        }
                        last = Some(i);
                        seen += 1;
                    }
                }
                last
            }
            _ => None,
        };
        let nearest_file_fallback = || {
            let capped = self.file.min(rows.len().saturating_sub(1));
            rows.get(..=capped)
                .and_then(|prefix| prefix.iter().rposition(|row| matches!(row, Row::File(_))))
        };
        self.file = if same_mode {
            find(true)
                .or_else(same_group_fallback)
                .or_else(nearest_file_fallback)
                .or_else(|| rows.iter().position(|row| matches!(row, Row::File(_))))
                .unwrap_or(0)
        } else {
            find(true)
                .or_else(|| find(false))
                .or_else(|| rows.iter().position(|row| matches!(row, Row::File(_))))
                .unwrap_or(0)
        };
        let same_file = selected.as_ref() == rows.get(self.file);
        if !same_file || !same_snapshot {
            self.picks.clear();
        }
        if !same_snapshot {
            self.diff_cache.clear();
            self.snapshot_gen += 1;
            self.prefetch_rx = None;
        }
        self.rows = rows;
        let arc_snap = Arc::new(snapshot);
        self.snapshot = Some(arc_snap.clone());
        let before_text_empty = self.text.is_empty();
        self.load_diff(!same_file);
        if !same_snapshot && arc_snap.entries.len() > 1 && arc_snap.entries.len() <= 100 {
            let (tx, rx) = mpsc::channel();
            let snap_gen = self.snapshot_gen;
            let repo = self.repo.clone();
            self.prefetch_rx = Some(rx);
            std::thread::spawn(move || {
                let map = arc_snap.batch_diffs(&repo);
                let _ = tx.send((snap_gen, map));
            });
        }
        !same_snapshot
            || !same_file
            || before_error != self.error
            || (before_text_empty != self.text.is_empty())
    }

    fn reset_lines(&mut self) {
        self.line = 0;
        self.column = 0;
        self.picks.clear();
    }

    fn entry(&self) -> Option<&Entry> {
        match self.rows.get(self.file)? {
            Row::File(entry) => Some(entry),
            Row::Group(..) => None,
        }
    }

    fn line_count(&self) -> usize {
        if self.diff_index.is_valid_for(&self.text) {
            self.diff_index.lines.len()
        } else {
            self.text.lines().count()
        }
    }

    fn max_line_width(&self) -> usize {
        if self.diff_index.is_valid_for(&self.text) {
            self.diff_index.max_width
        } else {
            self.text
                .lines()
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or(0)
        }
    }

    fn load_diff(&mut self, reset: bool) {
        self.diff_gen += 1;
        self.diff_rx = None;
        self.diff_dirty = false;
        let Some((snapshot, entry)) = self.snapshot.as_ref().zip(self.entry()) else {
            self.apply_diff_result(Ok(String::new()), reset);
            return;
        };
        let key: DiffKey = (entry.group, entry.path.clone(), self.expanded);
        let diff = if let Some(cached) = self.diff_cache.get(&key) {
            cached.clone()
        } else {
            let res = snapshot
                .diff(&self.repo, entry, self.expanded)
                .map_err(|e| e.to_string());
            self.diff_cache.insert(key, res.clone());
            res
        };
        self.apply_diff_result(diff, reset);
    }

    fn select_file(&mut self, row: usize) {
        if row != self.file && row < self.rows.len() {
            self.file = row;
            self.expanded = false;
            self.queue_diff(true);
        }
    }

    fn select_mode(&mut self, repo: &str, mode: Comparison) -> Result<()> {
        if mode != self.comparison {
            self.comparison = mode;
            self.expanded = false;
            self.reset_lines();
            self.diff_cache.clear();
            self.diff_rx = None;
            self.diff_dirty = false;
            self.refresh(repo)?;
        }
        Ok(())
    }

    fn move_by(&mut self, delta: isize) {
        if self.in_diff {
            self.line = self
                .line
                .saturating_add_signed(delta)
                .min(self.line_count().saturating_sub(1));
        } else {
            let row = self
                .file
                .saturating_add_signed(delta)
                .min(self.rows.len().saturating_sub(1));
            self.select_file(row);
        }
    }

    fn cursor_is_changed_line(&self) -> bool {
        if self.comparison != Comparison::Local
            || self.error.is_some()
            || !self.entry().is_some_and(|entry| {
                entry.group != Group::Conflict
                    && matches!(entry.code, 'A' | 'M' | 'D')
                    && entry.from.is_none()
            })
        {
            return false;
        }
        // Patch headers precede the first hunk and may also start with + or -.
        if self.diff_index.is_valid_for(&self.text) {
            let Some(first_hunk) = self.diff_index.first_hunk else {
                return false;
            };
            if self.line <= first_hunk {
                return false;
            }
            return self
                .diff_index
                .line_str(&self.text, self.line)
                .is_some_and(|line| line.starts_with(['+', '-']));
        }
        let mut rows = self.text.lines().take(self.line + 1);
        rows.by_ref().any(|line| line.starts_with("@@ "))
            && rows.last().is_some_and(|line| line.starts_with(['+', '-']))
    }

    fn toggle_pick(&mut self) {
        if self.cursor_is_changed_line() && !self.picks.remove(&self.line) {
            self.picks.insert(self.line);
        }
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

    fn init_repo() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir.path())
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "alpha\nbeta\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
        dir
    }

    fn sample_diff() -> String {
        [
            "diff --git a/a.txt b/a.txt",
            "--- a/a.txt",
            "+++ b/a.txt",
            "@@ -1,2 +1,2 @@",
            " one",
            "-two",
            "+TWO",
        ]
        .join("\n")
    }

    #[test]
    fn cursor_is_changed_line_rejects_headers_and_ineligible_entries_and_accepts_hunk_changes() {
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))],
            file: 0,
            text: sample_diff(),
            ..Changes::default()
        };

        // Patch headers before first `@@ ` are rejected even though they start with - / +.
        c.line = 1; // "--- a/a.txt"
        assert!(!c.cursor_is_changed_line());
        c.line = 2; // "+++ b/a.txt"
        assert!(!c.cursor_is_changed_line());
        c.line = 3; // "@@ -1,2 +1,2 @@"
        assert!(!c.cursor_is_changed_line());
        c.line = 4; // " one" (context)
        assert!(!c.cursor_is_changed_line());

        // '+' and '-' inside hunk are accepted.
        c.line = 5; // "-two"
        assert!(c.cursor_is_changed_line());
        c.line = 6; // "+TWO"
        assert!(c.cursor_is_changed_line());

        // Non-Local comparison rejected.
        c.comparison = Comparison::Branch;
        assert!(!c.cursor_is_changed_line());
        c.comparison = Comparison::Local;

        // Error present rejected.
        c.error = Some("diff failed".into());
        assert!(!c.cursor_is_changed_line());
        c.error = None;

        // Conflict group rejected.
        c.rows = vec![Row::File(entry(Group::Conflict, "a.txt", 'U'))];
        assert!(!c.cursor_is_changed_line());

        // Untracked 'U' rejected.
        c.rows = vec![Row::File(entry(Group::Unstaged, "a.txt", 'U'))];
        assert!(!c.cursor_is_changed_line());

        // Renamed entry (from.is_some()) rejected.
        let mut renamed = entry(Group::Staged, "b.txt", 'M');
        renamed.from = Some("a.txt".into());
        c.rows = vec![Row::File(renamed)];
        assert!(!c.cursor_is_changed_line());
    }

    #[test]
    fn toggle_pick_adds_and_removes_only_changed_lines() {
        let mut c = Changes {
            comparison: Comparison::Local,
            rows: vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))],
            file: 0,
            text: sample_diff(),
            line: 4, // context line
            ..Changes::default()
        };

        c.toggle_pick();
        assert!(c.picks.is_empty());

        c.line = 5; // "-two"
        c.toggle_pick();
        assert_eq!(c.picks, BTreeSet::from([5]));

        c.toggle_pick();
        assert!(c.picks.is_empty());
    }

    #[test]
    fn accept_builds_grouped_rows_only_in_local_and_preserves_selection_precedence() {
        let dir = init_repo();
        let repo = dir.path().to_str().unwrap().to_string();
        std::fs::write(dir.path().join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "alpha\nBETA\n").unwrap();
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["add", "a.txt"])
                .status()
                .unwrap()
                .success()
        );
        let snap_local = changes::load(&repo, Comparison::Local).unwrap();

        let mut c = Changes {
            repo: repo.clone(),
            comparison: Comparison::Local,
            ..Changes::default()
        };
        assert!(c.accept(Ok(snap_local.clone())));
        // Local includes Group headers with diff stats.
        assert!(matches!(
            c.rows[0],
            Row::Group(
                Group::Staged,
                1,
                DiffStats {
                    additions: 1,
                    removals: 1
                }
            )
        ));
        assert!(matches!(c.rows[1], Row::File(ref e) if e.path == "a.txt"));
        assert!(matches!(
            c.rows[2],
            Row::Group(
                Group::Unstaged,
                1,
                DiffStats {
                    additions: 1,
                    removals: 1
                }
            )
        ));
        assert!(matches!(c.rows[3], Row::File(ref e) if e.path == "b.txt"));
        // Initial selection lands on first file (index 1).
        assert_eq!(c.file, 1);

        // Select b.txt (index 3) and add a pick; accepting a changed snapshot clears picks.
        c.file = 3;
        c.picks.insert(5);
        // Stage b.txt so it moves from Unstaged -> Staged (same path, different group).
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["add", "b.txt"])
                .status()
                .unwrap()
                .success()
        );
        let snap_moved = changes::load(&repo, Comparison::Local).unwrap();
        assert!(c.accept(Ok(snap_moved)));
        assert!(c.picks.is_empty());
        // Unstaged is now empty, so selection stays at the nearest remaining file (b.txt in Staged).
        assert_eq!(c.entry().unwrap().path, "b.txt");
        assert_eq!(c.entry().unwrap().group, Group::Staged);

        // Flat rows (no Group headers) in Last comparison.
        let snap_last = changes::load(&repo, Comparison::Last).unwrap();
        c.comparison = Comparison::Last;
        c.accept(Ok(snap_last));
        assert!(c.rows.iter().all(|r| matches!(r, Row::File(_))));
    }

    #[test]
    fn consecutive_stage_and_unstage_keep_selection_index_in_group() {
        let dir = init_repo();
        let repo = dir.path().to_str().unwrap().to_string();
        std::fs::write(dir.path().join("c.txt"), "gamma\n").unwrap();
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["add", "c.txt"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["commit", "-m", "add c"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(dir.path().join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "alpha\nBETA\n").unwrap();
        std::fs::write(dir.path().join("c.txt"), "GAMMA\n").unwrap();

        let mut c = Changes {
            repo: repo.clone(),
            comparison: Comparison::Local,
            ..Changes::default()
        };
        c.refresh(&repo).unwrap();
        assert_eq!(c.entry().unwrap().path, "a.txt");
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);

        // Tapping `s` three times stages a.txt, b.txt, c.txt in a row without arrow keys.
        let mut msg = String::new();
        c.file_action(&repo, 's', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().path, "b.txt");
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);

        c.file_action(&repo, 's', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().path, "c.txt");
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);

        c.file_action(&repo, 's', &mut msg).unwrap();
        // All three are now staged; Unstaged is empty.
        assert_eq!(c.entry().unwrap().group, Group::Staged);
        assert_eq!(c.entry().unwrap().path, "c.txt");

        // Move to first staged file (a.txt) and tap `u` three times to unstage all in a row.
        c.file = 1;
        assert_eq!(c.entry().unwrap().path, "a.txt");
        c.file_action(&repo, 'u', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().path, "b.txt");
        assert_eq!(c.entry().unwrap().group, Group::Staged);

        c.file_action(&repo, 'u', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().path, "c.txt");
        assert_eq!(c.entry().unwrap().group, Group::Staged);

        c.file_action(&repo, 'u', &mut msg).unwrap();
        // Staged is now empty; selection stays at row 1 (a.txt) instead of jumping down to c.txt.
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);
        assert_eq!(c.entry().unwrap().path, "a.txt");
    }

    #[test]
    fn removing_middle_or_last_file_stays_at_same_or_clamped_index_in_group() {
        let dir = init_repo();
        let repo = dir.path().to_str().unwrap().to_string();
        std::fs::write(dir.path().join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "alpha\nBETA\n").unwrap();
        std::fs::write(dir.path().join("c.txt"), "new\n").unwrap();

        let mut c = Changes {
            repo: repo.clone(),
            comparison: Comparison::Local,
            ..Changes::default()
        };
        c.refresh(&repo).unwrap();
        // Rows: [Group(Unstaged), a.txt, b.txt, c.txt]. Select middle item b.txt (index 2).
        c.file = 2;
        assert_eq!(c.entry().unwrap().path, "b.txt");

        // Stage b.txt -> lands on c.txt (next file at same index in Unstaged).
        let mut msg = String::new();
        c.file_action(&repo, 's', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().path, "c.txt");
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);

        // Discard c.txt (now last in Unstaged) -> clamps to a.txt in Unstaged instead of jumping to Staged.
        c.execute(
            &repo,
            Pending::Files(vec![c.entry().unwrap().clone()], Action::Discard),
            &mut msg,
        )
        .unwrap();
        assert_eq!(c.entry().unwrap().path, "a.txt");
        assert_eq!(c.entry().unwrap().group, Group::Unstaged);

        // Stage last remaining unstaged file a.txt -> Unstaged disappears, stays at bottom of Staged (b.txt).
        c.file_action(&repo, 's', &mut msg).unwrap();
        assert_eq!(c.entry().unwrap().group, Group::Staged);
        assert_eq!(c.entry().unwrap().path, "b.txt");
    }

    #[test]
    fn accept_err_resets_state_and_reports_change_once() {
        let mut c = Changes {
            rows: vec![Row::File(entry(Group::Unstaged, "a.txt", 'M'))],
            text: "diff".into(),
            line: 2,
            column: 4,
            picks: BTreeSet::from([2]),
            ..Changes::default()
        };

        assert!(c.accept(Err(anyhow::anyhow!("boom"))));
        assert_eq!(c.error.as_deref(), Some("boom"));
        assert!(c.snapshot.is_none());
        assert!(c.rows.is_empty());
        assert!(c.text.is_empty());
        assert_eq!(c.line, 0);
        assert_eq!(c.column, 0);
        assert!(c.picks.is_empty());

        // Same error again reports no change.
        assert!(!c.accept(Err(anyhow::anyhow!("boom"))));
    }

    #[test]
    fn poll_is_paused_while_editing_or_with_active_picks() {
        let (_tx, rx) = mpsc::channel();
        let mut c = Changes {
            pending: Some(rx),
            dialog: Some(Dialog::Help),
            ..Changes::default()
        };
        assert!(!c.poll());
        assert!(c.pending.is_none());

        let (_tx2, rx2) = mpsc::channel();
        c.dialog = None;
        c.picks.insert(1);
        c.pending = Some(rx2);
        assert!(!c.poll());
        assert!(c.pending.is_none());
    }
}
