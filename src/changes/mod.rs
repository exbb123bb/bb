pub mod conflict;
mod fingerprint;
mod ops;
pub mod patch;
mod sort;
pub(crate) mod status;

use crate::{
    domain::Mode,
    git::{self, GitCmd},
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::process::Output;

const MAX_BATCH_DIFF_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Comparison {
    #[default]
    Local,
    Branch,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Conflict,
    Staged,
    Unstaged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub group: Group,
    pub path: String,
    pub from: Option<String>,
    pub code: char,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffStats {
    pub additions: usize,
    pub removals: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotCore {
    entries: Vec<Entry>,
    merge_message: String,
    mode: Comparison,
    root: String,
    git_dir: String,
    head: Option<String>,
    branch: String,
    range: Vec<String>,
    fingerprint: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
    pub merge_message: String,
    staged_stats: DiffStats,
    unstaged_stats: DiffStats,
    mode: Comparison,
    root: String,
    git_dir: String,
    head: Option<String>,
    branch: String,
    range: Vec<String>,
    fingerprint: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Discard,
    Ours,
    Theirs,
    Delete,
}

fn checked(output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        let detail = if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        };
        let detail = String::from_utf8_lossy(detail);
        if detail.trim().is_empty() {
            bail!("Git failed ({})", output.status);
        }
        bail!("{}", detail.trim());
    }
    Ok(output.stdout)
}

pub(crate) fn run_bytes(repo: &str, args: &[&str]) -> Result<Vec<u8>> {
    let out = GitCmd::new(repo)
        .no_optional_locks()
        .literal_pathspecs()
        .args(args)
        .output()?;
    checked(out)
}

pub(crate) fn run_utf8(repo: &str, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(run_bytes(repo, args)?)?)
}

fn load_with_stats(
    repo: &str,
    mode: Comparison,
    compute_stats: bool,
) -> Result<(SnapshotCore, DiffStats, DiffStats)> {
    let (root, git_dir) = if let Some((toplevel, git_dir_path, _)) =
        git::discover_repo_direct(std::path::Path::new(repo))
    {
        (
            toplevel.to_string_lossy().into_owned(),
            git_dir_path.to_string_lossy().into_owned(),
        )
    } else {
        let rev = run_utf8(
            repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
            ],
        )?;
        let mut rev_lines = rev.lines();
        (
            rev_lines.next().unwrap_or_default().to_owned(),
            rev_lines.next().unwrap_or_default().to_owned(),
        )
    };
    let repo = root.as_str();
    let (branch, head) = git::branch_and_head(repo)?;
    let mut range = Vec::new();
    let mut merge_message = String::new();
    let mut staged_stats = DiffStats::default();
    let mut unstaged_stats = DiffStats::default();
    let (mut entries, fingerprint) = if mode == Comparison::Local {
        let git_dir_path = std::path::Path::new(&git_dir);
        let (status_res, ls_stage_res, staged_res, unstaged_res) = std::thread::scope(|s| {
            let h_status = s.spawn(|| {
                run_utf8(
                    repo,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--untracked-files=all",
                        "--renames",
                        "--ignore-submodules=none",
                    ],
                )
            });
            let h_staged = compute_stats.then(|| s.spawn(|| status::numstat(repo, true)));
            let h_unstaged = compute_stats.then(|| s.spawn(|| status::numstat(repo, false)));
            let stage_bytes = if let Some(fp) = git::stage_fingerprint_direct(git_dir_path) {
                Ok(fp.to_vec())
            } else {
                run_bytes(repo, &["ls-files", "-v", "--stage", "-z"])
            };
            (
                h_status.join().unwrap(),
                stage_bytes,
                h_staged.map(|h| h.join().unwrap()).unwrap_or_default(),
                h_unstaged.map(|h| h.join().unwrap()).unwrap_or_default(),
            )
        });
        let status = status_res?;
        let ls_stage = ls_stage_res?;
        let entries = status::local_entries(&status)?;
        let (fp, msg, untracked_additions) = fingerprint::local_fingerprint_and_merge_message(
            repo,
            &git_dir,
            &status,
            &ls_stage,
            &entries,
            compute_stats,
        )?;
        merge_message = msg;
        staged_stats = staged_res;
        unstaged_stats = unstaged_res;
        unstaged_stats.additions += untracked_additions;
        (entries, fp)
    } else {
        let review_mode = if mode == Comparison::Branch {
            Mode::Branch
        } else {
            Mode::LastCommit
        };
        let target = git::target_at_head(repo, &branch, review_mode, head.as_deref())?;
        range.push(target.base);
        range.extend(target.tree);
        (status::comparison_entries(repo, &range)?, [0; 32])
    };
    if mode == Comparison::Local {
        entries.sort_by(|left, right| {
            left.group
                .cmp(&right.group)
                .then_with(|| sort::compare_paths(&left.path, &right.path))
        });
    }
    Ok((
        SnapshotCore {
            entries,
            merge_message,
            mode,
            root,
            git_dir,
            head,
            branch,
            range,
            fingerprint,
        },
        staged_stats,
        unstaged_stats,
    ))
}

fn load_core(repo: &str, mode: Comparison) -> Result<SnapshotCore> {
    load_with_stats(repo, mode, false).map(|(core, _, _)| core)
}

pub fn load(repo: &str, mode: Comparison) -> Result<Snapshot> {
    let (core, staged_stats, unstaged_stats) = load_with_stats(repo, mode, true)?;
    Ok(Snapshot {
        entries: core.entries,
        merge_message: core.merge_message,
        staged_stats,
        unstaged_stats,
        mode: core.mode,
        root: core.root,
        git_dir: core.git_dir,
        head: core.head,
        branch: core.branch,
        range: core.range,
        fingerprint: core.fingerprint,
    })
}

impl Snapshot {
    pub fn mode(&self) -> Comparison {
        self.mode
    }

    fn core(&self) -> SnapshotCore {
        SnapshotCore {
            entries: self.entries.clone(),
            merge_message: self.merge_message.clone(),
            mode: self.mode,
            root: self.root.clone(),
            git_dir: self.git_dir.clone(),
            head: self.head.clone(),
            branch: self.branch.clone(),
            range: self.range.clone(),
            fingerprint: self.fingerprint,
        }
    }

    pub fn stats(&self, group: Group) -> DiffStats {
        match group {
            Group::Staged => self.staged_stats,
            Group::Unstaged => self.unstaged_stats,
            Group::Conflict => DiffStats::default(),
        }
    }

    pub(crate) fn check_entry(&self, entry: &Entry) -> Result<()> {
        ensure!(
            self.entries.contains(entry),
            "The selected change is no longer available."
        );
        Ok(())
    }

    pub fn diff(&self, repo: &str, entry: &Entry, expanded: bool) -> Result<String> {
        self.check_entry(entry)?;
        if repo != self.root {
            let root = run_utf8(repo, &["rev-parse", "--show-toplevel"])?;
            ensure!(
                root.strip_suffix('\n').unwrap_or(&root) == self.root,
                "The selected worktree changed."
            );
        }
        let repo = self.root.as_str();
        if entry.group == Group::Conflict {
            let Some(path) = fingerprint::worktree_path(repo, &entry.path) else {
                return Ok(String::new());
            };
            let data = match path.symlink_metadata() {
                Ok(meta) if meta.is_file() => fs::read(path)?,
                Ok(_) => return Ok("Binary conflict".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
                Err(error) => return Err(error.into()),
            };
            return Ok(match String::from_utf8(data) {
                Ok(s) if !s.contains('\0') => s,
                _ => "Binary conflict".into(),
            });
        }
        let context = if expanded {
            "--unified=1000000"
        } else {
            "--unified=3"
        };
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            context,
        ];
        if self.mode != Comparison::Local {
            args.push("--ignore-submodules=dirty");
            args.extend(self.range.iter().map(String::as_str));
        } else if entry.group == Group::Staged {
            args.push("--cached");
        } else if entry.code == 'U' {
            return untracked_file_diff(repo, &entry.path);
        }
        args.push("--");
        args.extend(entry.from.as_deref());
        args.push(&entry.path);
        String::from_utf8(run_bytes(repo, &args)?).context("The patch contains non-UTF-8 text.")
    }

    /// Fetch compact (`--unified=3`) diffs for all entries in this snapshot using at most
    /// two batched `git diff` commands plus pure-Rust untracked diff synthesis, enabling
    /// instant zero-spawn scrolling in the TUI `Changes` tab.
    pub fn batch_diffs(&self, repo: &str) -> HashMap<(Group, String), String> {
        let mut out = HashMap::new();
        if self.entries.is_empty() || repo != self.root {
            return out;
        }
        let repo = self.root.as_str();
        let common = [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "--unified=3",
        ];

        if self.mode != Comparison::Local {
            let mut args: Vec<&str> = common.to_vec();
            args.push("--ignore-submodules=dirty");
            args.extend(self.range.iter().map(String::as_str));
            args.push("--");
            if let Ok(bytes) = run_bytes(repo, &args)
                && bytes.len() <= MAX_BATCH_DIFF_BYTES
                && let Ok(text) = String::from_utf8(bytes)
            {
                split_unified_diff(&text, Group::Unstaged, &mut out);
            }
            return out;
        }

        let has_staged = self.entries.iter().any(|e| e.group == Group::Staged);
        let has_unstaged = self
            .entries
            .iter()
            .any(|e| e.group == Group::Unstaged && e.code != 'U');
        let (staged_bytes, unstaged_bytes) = std::thread::scope(|s| {
            let h_staged = has_staged.then(|| {
                s.spawn(|| {
                    let mut args = common.to_vec();
                    args.push("--cached");
                    args.push("--");
                    run_bytes(repo, &args).ok()
                })
            });
            let h_unstaged = has_unstaged.then(|| {
                s.spawn(|| {
                    let mut args = common.to_vec();
                    args.push("--");
                    run_bytes(repo, &args).ok()
                })
            });
            (
                h_staged.and_then(|h| h.join().unwrap()),
                h_unstaged.and_then(|h| h.join().unwrap()),
            )
        });

        if let Some(bytes) = staged_bytes
            && bytes.len() <= MAX_BATCH_DIFF_BYTES
            && let Ok(text) = String::from_utf8(bytes)
        {
            split_unified_diff(&text, Group::Staged, &mut out);
        }
        if let Some(bytes) = unstaged_bytes
            && bytes.len() <= MAX_BATCH_DIFF_BYTES
            && let Ok(text) = String::from_utf8(bytes)
        {
            split_unified_diff(&text, Group::Unstaged, &mut out);
        }
        for entry in &self.entries {
            if entry.group == Group::Unstaged
                && entry.code == 'U'
                && let Ok(patch) = untracked_file_diff(repo, &entry.path)
            {
                out.insert((Group::Unstaged, entry.path.clone()), patch);
            }
        }
        out
    }

    pub fn validate(&self, repo: &str) -> Result<()> {
        ensure!(
            self.core() == load_core(repo, self.mode)?,
            "Checkout changed. Refresh and retry."
        );
        Ok(())
    }
}

fn parse_diff_dest_path(diff_chunk: &str) -> Option<String> {
    let mut path: Option<&str> = None;
    for line in diff_chunk.lines() {
        if let Some(names) = line.strip_prefix("diff --git ") {
            let names = names.strip_prefix("a/").unwrap_or(names);
            path = names
                .match_indices(" b/")
                .find_map(|(idx, _)| {
                    let (from, to) = names.split_at(idx);
                    (from == &to[3..]).then_some(from)
                })
                .or_else(|| names.rsplit_once(" b/").map(|(_, to)| to))
                .or(Some(names));
        } else if line.starts_with("@@") {
            break;
        } else if let Some(to) = line.strip_prefix("rename to ") {
            path = Some(to);
        } else if let Some(to) = line.strip_prefix("copy to ") {
            path = Some(to);
        }
    }
    path.map(str::to_owned)
}

fn split_unified_diff(text: &str, group: Group, out: &mut HashMap<(Group, String), String>) {
    if text.is_empty() {
        return;
    }
    let mut starts = Vec::new();
    let bytes = text.as_bytes();
    if text.starts_with("diff --git ") {
        starts.push(0);
    }
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("\ndiff --git ") {
        let idx = pos + rel + 1;
        starts.push(idx);
        pos = idx + 11;
    }
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(bytes.len());
        let chunk = &text[start..end];
        if let Some(path) = parse_diff_dest_path(chunk) {
            out.insert((group, path), chunk.to_owned());
        }
    }
}

fn untracked_file_diff(repo: &str, rel_path: &str) -> Result<String> {
    let path = fingerprint::worktree_path(repo, rel_path.trim_end_matches('/'))
        .context("The untracked path changed.")?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() && !metadata.is_symlink() {
        return Ok(String::new());
    }
    if metadata.is_symlink() {
        let target = fs::read_link(&path)?;
        let target_str = target
            .to_str()
            .context("The patch contains non-UTF-8 text.")?;
        let mut out = String::with_capacity(rel_path.len() * 3 + target_str.len() + 96);
        let _ = writeln!(out, "diff --git a/{rel_path} b/{rel_path}");
        out.push_str("new file mode 120000\n");
        out.push_str("--- /dev/null\n");
        let _ = writeln!(out, "+++ b/{rel_path}");
        out.push_str("@@ -0,0 +1 @@\n");
        let _ = writeln!(out, "+{target_str}");
        out.push_str("\\ No newline at end of file\n");
        return Ok(out);
    }
    #[cfg(unix)]
    let mode_str = {
        use std::os::unix::fs::PermissionsExt;
        if (metadata.permissions().mode() & 0o111) != 0 {
            "100755"
        } else {
            "100644"
        }
    };
    #[cfg(not(unix))]
    let mode_str = "100644";

    let data = fs::read(&path)?;
    if data.is_empty() {
        return Ok(format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode {mode_str}\n"
        ));
    }
    let sample = &data[..data.len().min(8000)];
    if sample.contains(&0) {
        return Ok(format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode {mode_str}\nBinary files /dev/null and b/{rel_path} differ\n"
        ));
    }
    let text = String::from_utf8(data).context("The patch contains non-UTF-8 text.")?;
    let ends_newline = text.ends_with('\n');
    let body = text.strip_suffix('\n').unwrap_or(&text);
    let line_count = body.split('\n').count();
    let mut out = String::with_capacity(text.len() + line_count + rel_path.len() * 3 + 96);
    let _ = writeln!(out, "diff --git a/{rel_path} b/{rel_path}");
    let _ = writeln!(out, "new file mode {mode_str}");
    out.push_str("--- /dev/null\n");
    let _ = writeln!(out, "+++ b/{rel_path}");
    if line_count == 1 {
        out.push_str("@@ -0,0 +1 @@\n");
    } else {
        let _ = writeln!(out, "@@ -0,0 +1,{line_count} @@");
    }
    for line in body.split('\n') {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if !ends_newline {
        out.push_str("\\ No newline at end of file\n");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::status::{count_lines, parse_numstat, path_entry};
    use super::*;

    fn init(repo: &str) -> Result<()> {
        run_bytes(repo, &["init", "-b", "main"])?;
        Ok(())
    }

    #[test]
    fn local_separates_partial_staging_and_rejects_same_status_edit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path().to_str().unwrap();
        init(repo)?;
        let name = ":(literal)[foo]\ntext";
        let file = directory.path().join(name);
        fs::write(&file, "old\n")?;
        run_bytes(repo, &["add", "--", name])?;
        run_bytes(repo, &["commit", "-m", "root"])?;
        fs::write(&file, "staged\n")?;
        run_bytes(repo, &["add", "--", name])?;
        fs::write(&file, "worktree\n")?;

        let snapshot = load(repo, Comparison::Local)?;
        assert_eq!(snapshot.entries.len(), 2);
        let staged = &snapshot.entries[0];
        let unstaged = &snapshot.entries[1];
        assert_eq!(staged.group, Group::Staged);
        assert_eq!(unstaged.group, Group::Unstaged);
        assert_eq!(staged.path, name);
        assert!(
            snapshot
                .diff(repo, staged, false)?
                .contains("-old\n+staged\n")
        );
        assert!(
            snapshot
                .diff(repo, unstaged, false)?
                .contains("-staged\n+worktree\n")
        );

        fs::write(&file, "modified\n")?;
        assert_eq!(
            snapshot
                .apply(repo, std::slice::from_ref(unstaged), Action::Discard)
                .unwrap_err()
                .to_string(),
            "Checkout changed. Refresh and retry."
        );
        assert_eq!(fs::read_to_string(&file)?, "modified\n");
        let current = load(repo, Comparison::Local)?;
        current.apply(repo, &current.entries[1..], Action::Discard)?;
        assert_eq!(fs::read_to_string(&file)?, "staged\n");
        Ok(())
    }

    #[test]
    fn staged_rename_toggles_both_paths_and_last_uses_committed_tree() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path().to_str().unwrap();
        init(repo)?;
        fs::write(directory.path().join("old"), "original\n")?;
        run_bytes(repo, &["add", "old"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;
        run_bytes(repo, &["mv", "old", "new"])?;
        let snapshot = load(repo, Comparison::Local)?;
        assert_eq!(snapshot.entries[0].from.as_deref(), Some("old"));
        assert!(
            snapshot
                .diff(repo, &snapshot.entries[0], false)?
                .contains("rename to new")
        );
        snapshot.apply(repo, &snapshot.entries, Action::Toggle)?;
        assert!(run_utf8(repo, &["diff", "--cached"])?.is_empty());
        assert!(directory.path().join("new").exists());

        let last = load(repo, Comparison::Last)?;
        assert_eq!(last.entries[0].path, "old");
        assert!(
            last.diff(repo, &last.entries[0], false)?
                .contains("+original")
        );
        assert_eq!(
            last.apply(repo, &last.entries, Action::Toggle)
                .unwrap_err()
                .to_string(),
            "This comparison is read-only."
        );
        Ok(())
    }

    #[test]
    fn resolves_binary_conflict_and_commits_only_staged_paths() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path().to_str().unwrap();
        init(repo)?;
        let file = directory.path().join("binary");
        fs::write(&file, b"base\0")?;
        run_bytes(repo, &["add", "binary"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;
        run_bytes(repo, &["switch", "-c", "incoming"])?;
        fs::write(&file, b"incoming\0")?;
        run_bytes(repo, &["commit", "-am", "incoming"])?;
        run_bytes(repo, &["switch", "main"])?;
        fs::write(&file, b"current\0")?;
        run_bytes(repo, &["commit", "-am", "current"])?;
        assert!(!GitCmd::new(repo).args(["merge", "incoming"]).succeeds());

        let snapshot = load(repo, Comparison::Local)?;
        assert_eq!(snapshot.entries.len(), 1);
        assert_eq!(snapshot.entries[0].group, Group::Conflict);
        assert_eq!(
            snapshot.diff(repo, &snapshot.entries[0], false)?,
            "Binary conflict"
        );
        assert!(!snapshot.merge_message.is_empty());
        assert!(
            snapshot
                .merge_message
                .lines()
                .all(|line| !line.starts_with('#'))
        );
        snapshot.apply(repo, &snapshot.entries, Action::Theirs)?;
        assert_eq!(fs::read(&file)?, b"incoming\0");

        fs::write(directory.path().join("untracked"), "leave this")?;
        let resolved = load(repo, Comparison::Local)?;
        resolved.commit(repo, "Resolve incoming changes")?;
        assert_eq!(
            run_utf8(repo, &["status", "--porcelain"])?,
            "?? untracked\n"
        );
        assert_eq!(run_bytes(repo, &["show", "HEAD:binary"])?, b"incoming\0");
        let parents = run_utf8(repo, &["rev-list", "--parents", "-n", "1", "HEAD"])?;
        assert_eq!(parents.split_whitespace().count(), 3);
        Ok(())
    }

    #[test]
    fn apply_handles_unborn_toggle_and_single_untracked_discard() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;

        fs::write(dir.path().join("unborn.txt"), "hello\n")?;
        run_bytes(repo, &["add", "unborn.txt"])?;
        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &snap.entries, Action::Toggle)?;
        assert_eq!(
            run_utf8(repo, &["status", "--porcelain"])?,
            "?? unborn.txt\n"
        );

        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &snap.entries, Action::Discard)?;
        assert!(!dir.path().join("unborn.txt").exists());

        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &[], Action::Toggle)?;
        Ok(())
    }

    #[test]
    fn apply_handles_mixed_discard_and_guards() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("tracked.txt"), "base\n")?;
        run_bytes(repo, &["add", "tracked.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        fs::write(dir.path().join("tracked.txt"), "dirty\n")?;
        fs::write(dir.path().join("keep_untracked.txt"), "keep\n")?;
        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &snap.entries, Action::Discard)?;
        assert_eq!(
            fs::read_to_string(dir.path().join("tracked.txt"))?,
            "base\n"
        );
        assert!(dir.path().join("keep_untracked.txt").exists());
        fs::remove_file(dir.path().join("keep_untracked.txt"))?;

        fs::write(dir.path().join("tracked.txt"), "staged\n")?;
        run_bytes(repo, &["add", "tracked.txt"])?;
        fs::write(dir.path().join("tracked.txt"), "work\n")?;
        let snap = load(repo, Comparison::Local)?;
        let unknown = path_entry(Group::Unstaged, 'M', "nope.txt", None);
        assert_eq!(
            snap.apply(repo, &[unknown], Action::Toggle)
                .unwrap_err()
                .to_string(),
            "The selected change is no longer available."
        );
        assert_eq!(
            snap.apply(repo, &snap.entries, Action::Toggle)
                .unwrap_err()
                .to_string(),
            "Select a single change group."
        );
        assert_eq!(
            snap.apply(repo, &snap.entries[..1], Action::Discard)
                .unwrap_err()
                .to_string(),
            "That action is unavailable for this change."
        );
        assert_eq!(
            snap.apply(repo, &snap.entries[1..], Action::Ours)
                .unwrap_err()
                .to_string(),
            "That action is unavailable for this change."
        );
        Ok(())
    }

    #[test]
    fn apply_handles_branch_read_only_and_conflict_actions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        for name in ["ours.txt", "toggle.txt", "delete.txt"] {
            fs::write(dir.path().join(name), "base\n")?;
        }
        run_bytes(repo, &["add", "."])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        run_bytes(repo, &["switch", "-c", "feat"])?;
        for name in ["ours.txt", "toggle.txt", "delete.txt"] {
            fs::write(dir.path().join(name), "feat\n")?;
        }
        run_bytes(repo, &["commit", "-am", "feat"])?;
        let branch_snap = load(repo, Comparison::Branch)?;
        assert_eq!(
            branch_snap
                .apply(repo, &branch_snap.entries, Action::Toggle)
                .unwrap_err()
                .to_string(),
            "This comparison is read-only."
        );

        run_bytes(repo, &["switch", "main"])?;
        for name in ["ours.txt", "toggle.txt", "delete.txt"] {
            fs::write(dir.path().join(name), "main\n")?;
        }
        run_bytes(repo, &["commit", "-am", "main"])?;
        assert!(!GitCmd::new(repo).args(["merge", "feat"]).succeeds());

        let find_entry = |snap: &Snapshot, name: &str| {
            snap.entries
                .iter()
                .find(|e| e.path == name)
                .cloned()
                .unwrap()
        };

        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &[find_entry(&snap, "ours.txt")], Action::Ours)?;
        assert_eq!(fs::read_to_string(dir.path().join("ours.txt"))?, "main\n");

        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &[find_entry(&snap, "toggle.txt")], Action::Toggle)?;
        assert_eq!(
            find_entry(&load(repo, Comparison::Local)?, "toggle.txt").group,
            Group::Staged
        );

        let snap = load(repo, Comparison::Local)?;
        snap.apply(repo, &[find_entry(&snap, "delete.txt")], Action::Delete)?;
        assert!(!dir.path().join("delete.txt").exists());
        Ok(())
    }

    #[test]
    fn diff_handles_expanded_untracked_and_wrong_worktree() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        let lines: String = (1..=20).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), &lines)?;
        run_bytes(repo, &["add", "long.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        let mut modified = lines.clone();
        modified.push_str("line 21\n");
        fs::write(dir.path().join("long.txt"), &modified)?;
        fs::write(dir.path().join("u_reg.txt"), "hello\n")?;
        fs::write(dir.path().join("u_empty.txt"), "")?;
        fs::write(dir.path().join("u_bad_utf8.bin"), b"\xff\xfe\n")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("u_reg.txt", dir.path().join("u_link"))?;

        let snap = load(repo, Comparison::Local)?;
        let find = |p: &str| snap.entries.iter().find(|e| e.path == p).unwrap();
        let compact = snap.diff(repo, find("long.txt"), false)?;
        let expanded = snap.diff(repo, find("long.txt"), true)?;
        assert!(!compact.contains("line 1\n"));
        assert!(expanded.contains(" line 1\n"));

        let other = tempfile::tempdir()?;
        init(other.path().to_str().unwrap())?;
        assert_eq!(
            snap.diff(other.path().to_str().unwrap(), find("long.txt"), false)
                .unwrap_err()
                .to_string(),
            "The selected worktree changed."
        );

        assert!(
            snap.diff(repo, find("u_reg.txt"), false)?
                .contains("+hello")
        );
        assert!(
            snap.diff(repo, find("u_empty.txt"), false)?
                .contains("new file mode")
        );
        assert_eq!(
            snap.diff(repo, find("u_bad_utf8.bin"), false)
                .unwrap_err()
                .to_string(),
            "The patch contains non-UTF-8 text."
        );
        #[cfg(unix)]
        assert!(
            snap.diff(repo, find("u_link"), false)?
                .contains("+u_reg.txt")
        );
        Ok(())
    }

    #[test]
    fn diff_handles_conflict_text_deleted_and_symlink() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("long.txt"), "base\n")?;
        run_bytes(repo, &["add", "long.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;
        run_bytes(repo, &["switch", "-c", "side"])?;
        fs::write(dir.path().join("long.txt"), "side\n")?;
        run_bytes(repo, &["commit", "-am", "side"])?;
        run_bytes(repo, &["switch", "main"])?;
        fs::write(dir.path().join("long.txt"), "main\n")?;
        run_bytes(repo, &["commit", "-am", "main"])?;
        assert!(!GitCmd::new(repo).args(["merge", "side"]).succeeds());

        let snap = load(repo, Comparison::Local)?;
        let conflict = &snap.entries[0];
        assert!(snap.diff(repo, conflict, false)?.contains("<<<<<<<"));

        fs::remove_file(dir.path().join("long.txt"))?;
        assert_eq!(snap.diff(repo, conflict, false)?, "");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("target", dir.path().join("long.txt"))?;
            assert_eq!(snap.diff(repo, conflict, false)?, "Binary conflict");
        }
        Ok(())
    }

    #[test]
    fn fingerprint_detects_staged_blob_and_chmod_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("f.txt"), "v1\n")?;
        run_bytes(repo, &["add", "f.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        fs::write(dir.path().join("f.txt"), "v2\n")?;
        run_bytes(repo, &["add", "f.txt"])?;
        let snap1 = load(repo, Comparison::Local)?;
        fs::write(dir.path().join("f.txt"), "v3\n")?;
        run_bytes(repo, &["add", "f.txt"])?;
        assert_eq!(
            snap1.validate(repo).unwrap_err().to_string(),
            "Checkout changed. Refresh and retry."
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let snap2 = load(repo, Comparison::Local)?;
            fs::set_permissions(dir.path().join("f.txt"), fs::Permissions::from_mode(0o755))?;
            assert_eq!(
                snap2.validate(repo).unwrap_err().to_string(),
                "Checkout changed. Refresh and retry."
            );
        }
        Ok(())
    }

    #[test]
    fn fingerprint_detects_symlink_and_head_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("f.txt"), "v1\n")?;
        run_bytes(repo, &["add", "f.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a", dir.path().join("lnk"))?;
            let snap3 = load(repo, Comparison::Local)?;
            fs::remove_file(dir.path().join("lnk"))?;
            std::os::unix::fs::symlink("b", dir.path().join("lnk"))?;
            assert_eq!(
                snap3.validate(repo).unwrap_err().to_string(),
                "Checkout changed. Refresh and retry."
            );
        }

        let snap4 = load(repo, Comparison::Local)?;
        run_bytes(repo, &["commit", "--allow-empty", "-m", "move head"])?;
        assert_eq!(
            snap4.validate(repo).unwrap_err().to_string(),
            "Checkout changed. Refresh and retry."
        );
        Ok(())
    }

    #[test]
    fn commit_trims_handles_unborn_and_rejects_empty_and_read_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;

        fs::write(dir.path().join("init.txt"), "hi\n")?;
        run_bytes(repo, &["add", "init.txt"])?;
        let snap = load(repo, Comparison::Local)?;
        assert_eq!(
            snap.commit(repo, "   \n\t ").unwrap_err().to_string(),
            "Write a commit message first."
        );
        snap.commit(repo, "  initial commit  \n")?;
        assert_eq!(
            run_utf8(repo, &["log", "-1", "--pretty=%s"])?.trim(),
            "initial commit"
        );

        let last = load(repo, Comparison::Last)?;
        assert_eq!(
            last.commit(repo, "nope").unwrap_err().to_string(),
            "This comparison is read-only."
        );
        Ok(())
    }

    #[test]
    fn commit_rejects_stale_snapshot_and_pre_commit_hook_failure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("init.txt"), "hi\n")?;
        run_bytes(repo, &["add", "init.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        fs::write(dir.path().join("init.txt"), "v2\n")?;
        run_bytes(repo, &["add", "init.txt"])?;
        let snap = load(repo, Comparison::Local)?;
        fs::write(dir.path().join("extra.txt"), "x\n")?;
        assert_eq!(
            snap.commit(repo, "stale").unwrap_err().to_string(),
            "Checkout changed. Refresh and retry."
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let hooks = dir.path().join("hooks");
            fs::create_dir(&hooks)?;
            let hook = hooks.join("pre-commit");
            fs::write(&hook, "#!/bin/sh\necho 'hook blocked' >&2\nexit 1\n")?;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
            run_bytes(repo, &["config", "core.hooksPath", hooks.to_str().unwrap()])?;
            let fresh = load(repo, Comparison::Local)?;
            assert_eq!(
                fresh.commit(repo, "blocked").unwrap_err().to_string(),
                "hook blocked"
            );
        }
        Ok(())
    }

    #[test]
    fn load_works_from_subdirectory_handles_unborn_and_branch_rename() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;

        assert!(load(repo, Comparison::Local)?.entries.is_empty());
        assert_eq!(
            load(repo, Comparison::Branch).unwrap_err().to_string(),
            "No main branch found (origin/HEAD, main or master)."
        );
        assert_eq!(
            load(repo, Comparison::Last).unwrap_err().to_string(),
            "No commits yet."
        );

        let sub = dir.path().join("sub");
        fs::create_dir(&sub)?;
        fs::write(sub.join("a.txt"), "hello\n")?;
        let snap = load(sub.to_str().unwrap(), Comparison::Local)?;
        assert_eq!(
            snap.entries,
            vec![path_entry(Group::Unstaged, 'U', "sub/a.txt", None)]
        );

        run_bytes(repo, &["add", "sub/a.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;
        run_bytes(repo, &["switch", "-c", "feat"])?;
        run_bytes(repo, &["mv", "sub/a.txt", "sub/b.txt"])?;
        run_bytes(repo, &["commit", "-m", "rename"])?;
        let branch_snap = load(repo, Comparison::Branch)?;
        assert_eq!(
            branch_snap.entries,
            vec![path_entry(
                Group::Unstaged,
                'R',
                "sub/b.txt",
                Some("sub/a.txt")
            )]
        );
        Ok(())
    }

    #[test]
    fn parse_numstat_and_local_stats_count_staged_unstaged_and_untracked() -> Result<()> {
        assert_eq!(
            parse_numstat(concat!(
                "3\t1\ta.txt\0",
                "-\t-\tbin.dat\0",
                "2\t0\t\0old\tname\0new\tname\0",
            )),
            DiffStats {
                additions: 5,
                removals: 1,
            }
        );
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"one"), 1);
        assert_eq!(count_lines(b"one\n"), 1);
        assert_eq!(count_lines(b"one\ntwo\n"), 2);
        assert_eq!(count_lines(b"one\ntwo"), 2);

        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        init(repo)?;
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n")?;
        run_bytes(repo, &["add", "a.txt"])?;
        run_bytes(repo, &["commit", "-m", "root"])?;

        fs::write(dir.path().join("a.txt"), "one\nTWO\nTHREE\nfour\n")?;
        run_bytes(repo, &["add", "a.txt"])?;
        fs::write(dir.path().join("a.txt"), "one\nTWO\nTHREE\n")?;
        fs::write(dir.path().join("new.txt"), "alpha\nbeta\n")?;
        fs::write(dir.path().join("bin.dat"), b"\0\x01\x02")?;

        let snap = load(repo, Comparison::Local)?;
        assert_eq!(
            snap.stats(Group::Staged),
            DiffStats {
                additions: 3,
                removals: 2,
            }
        );
        assert_eq!(
            snap.stats(Group::Unstaged),
            DiffStats {
                additions: 2,
                removals: 1,
            }
        );
        Ok(())
    }
}
