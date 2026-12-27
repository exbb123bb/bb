use super::exec::{GitCmd, format_failure, git, succeeds};
use crate::domain::{Mode, Target};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs::{self, FileTimes};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

pub(crate) fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn config_has_bare_or_worktree(common_dir: &Path) -> bool {
    let Ok(cfg) = fs::read_to_string(common_dir.join("config")) else {
        return false;
    };
    let mut in_core = false;
    for line in cfg.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_core = trimmed.eq_ignore_ascii_case("[core]");
            continue;
        }
        if in_core && let Some((key, val)) = trimmed.split_once('=') {
            let key = key.trim();
            if key.eq_ignore_ascii_case("bare") && val.trim().eq_ignore_ascii_case("true") {
                return true;
            }
            if key.eq_ignore_ascii_case("worktree") {
                return true;
            }
        }
    }
    false
}

/// Fast pure-Rust upward `.git` discovery returning `(toplevel, git_dir, common_dir)`
/// as canonical absolute paths. Returns `None` when Git environment overrides or
/// non-standard repository configurations require falling back to `git rev-parse`.
pub(crate) fn discover_repo_direct(dir: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    if std::env::var_os("GIT_DIR").is_some()
        || std::env::var_os("GIT_COMMON_DIR").is_some()
        || std::env::var_os("GIT_WORK_TREE").is_some()
        || std::env::var_os("GIT_CEILING_DIRECTORIES").is_some()
    {
        return None;
    }
    let start = fs::canonicalize(dir).ok()?;
    let mut cur = start.as_path();
    loop {
        let dot_git = cur.join(".git");
        if let Ok(meta) = fs::symlink_metadata(&dot_git) {
            if meta.file_type().is_symlink() {
                return None;
            }
            let git_dir = if meta.is_dir() {
                dot_git
            } else if meta.is_file() {
                let content = fs::read_to_string(&dot_git).ok()?;
                let raw = content.lines().next()?.strip_prefix("gitdir:")?.trim();
                let p = PathBuf::from(raw);
                let resolved = if p.is_absolute() { p } else { cur.join(p) };
                fs::canonicalize(resolved).ok()?
            } else {
                return None;
            };
            if !git_dir.join("HEAD").is_file() {
                return None;
            }
            let commondir_file = git_dir.join("commondir");
            let common_dir = if let Ok(raw) = fs::read_to_string(&commondir_file) {
                let raw = raw.trim();
                if raw.is_empty() {
                    git_dir.clone()
                } else {
                    let p = PathBuf::from(raw);
                    let resolved = if p.is_absolute() { p } else { git_dir.join(p) };
                    fs::canonicalize(resolved).ok()?
                }
            } else {
                git_dir.clone()
            };
            if config_has_bare_or_worktree(&common_dir) {
                return None;
            }
            return Some((cur.to_path_buf(), git_dir, common_dir));
        }
        cur = cur.parent()?;
    }
}

/// Fast read-only resolution of `(git_dir, common_dir)` directly from `<repo>/.git`
/// when standard filesystem ref storage is in use (no `GIT_DIR` override and no reftable).
pub(crate) fn direct_git_dirs(repo: &str) -> Option<(PathBuf, PathBuf)> {
    if std::env::var_os("GIT_DIR").is_some()
        || std::env::var_os("GIT_COMMON_DIR").is_some()
        || std::env::var_os("GIT_WORK_TREE").is_some()
    {
        return None;
    }
    let repo_path = Path::new(repo);
    let dot_git = repo_path.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let raw = content.lines().next()?.strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            repo_path.join(p)
        }
    } else {
        return None;
    };
    let commondir_file = git_dir.join("commondir");
    let common_dir = if let Ok(raw) = fs::read_to_string(&commondir_file) {
        let raw = raw.trim();
        if raw.is_empty() {
            git_dir.clone()
        } else {
            let p = PathBuf::from(raw);
            if p.is_absolute() { p } else { git_dir.join(p) }
        }
    } else {
        git_dir.clone()
    };
    if common_dir.join("reftable").exists() {
        return None;
    }
    Some((git_dir, common_dir))
}

fn read_packed_ref(packed: &str, ref_name: &str) -> Option<String> {
    for line in packed.lines() {
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = line.split_once(' ')
            && name == ref_name
            && is_hex_oid(oid)
        {
            return Some(oid.to_owned());
        }
    }
    None
}

/// Resolve a full ref name (e.g. `refs/heads/main`) to its hex OID using loose refs and
/// `packed-refs`. Returns `Ok(Some(oid))` if found, `Ok(None)` if definitely unborn/missing,
/// or `Err(())` if we should fall back to `git`.
fn resolve_ref_direct(
    common_dir: &Path,
    packed: &mut Option<Option<String>>,
    ref_name: &str,
    depth: u8,
) -> std::result::Result<Option<String>, ()> {
    if depth > 8 || ref_name.contains("..") {
        return Err(());
    }
    let loose = common_dir.join(ref_name);
    if let Ok(content) = fs::read_to_string(&loose) {
        let trimmed = content.trim();
        if let Some(target) = trimmed.strip_prefix("ref:") {
            return resolve_ref_direct(common_dir, packed, target.trim(), depth + 1);
        }
        if is_hex_oid(trimmed) {
            return Ok(Some(trimmed.to_owned()));
        }
        return Err(());
    }
    let packed_str =
        packed.get_or_insert_with(|| fs::read_to_string(common_dir.join("packed-refs")).ok());
    if let Some(content) = packed_str.as_deref()
        && let Some(oid) = read_packed_ref(content, ref_name)
    {
        return Ok(Some(oid));
    }
    Ok(None)
}

fn read_symref_direct(common_dir: &Path, ref_name: &str) -> Option<String> {
    let content = fs::read_to_string(common_dir.join(ref_name)).ok()?;
    content
        .trim()
        .strip_prefix("ref:")
        .map(|s| s.trim().to_owned())
}

/// Read a worktree's `HEAD` file directly, returning `(branch_name_if_attached, head_oid_if_born)`.
pub(crate) fn read_head_direct(
    git_dir: &Path,
    common_dir: &Path,
    packed: &mut Option<Option<String>>,
) -> Option<(Option<String>, Option<String>)> {
    let head_raw = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head_raw.trim();
    if let Some(target) = trimmed.strip_prefix("ref:") {
        let target = target.trim();
        let branch = target.strip_prefix("refs/heads/")?;
        let oid = resolve_ref_direct(common_dir, packed, target, 0).ok()?;
        Some((Some(branch.to_owned()), oid))
    } else if is_hex_oid(trimmed) {
        Some((None, Some(trimmed.to_owned())))
    } else {
        None
    }
}

fn branch_and_head_direct(repo: &str) -> Option<(String, Option<String>)> {
    let (git_dir, common_dir) = direct_git_dirs(repo)?;
    let mut packed = None;
    let (branch, oid) = read_head_direct(&git_dir, &common_dir, &mut packed)?;
    Some((branch.unwrap_or_else(|| "HEAD".to_owned()), oid))
}

pub fn repo() -> Result<String> {
    if let Ok(cwd) = std::env::current_dir()
        && let Some((toplevel, _, _)) = discover_repo_direct(&cwd)
        && let Some(s) = toplevel.to_str()
    {
        return Ok(s.to_owned());
    }
    Ok(git(".", &["rev-parse", "--show-toplevel"])
        .map_err(|_| anyhow::anyhow!("Not in a Git repository"))?
        .trim()
        .to_owned())
}

pub fn branch_and_head(repo: &str) -> Result<(String, Option<String>)> {
    if let Some(pair) = branch_and_head_direct(repo) {
        return Ok(pair);
    }
    Ok((branch(repo)?, head(repo)))
}

pub fn branch(repo: &str) -> Result<String> {
    if let Some((branch, _)) = branch_and_head_direct(repo) {
        return Ok(branch);
    }
    let branch = git(repo, &["branch", "--show-current"]).unwrap_or_default();
    Ok(if branch.trim().is_empty() {
        "HEAD"
    } else {
        branch.trim()
    }
    .to_owned())
}

pub fn ref_exists(cwd: &Path, reference: &str) -> bool {
    GitCmd::new(cwd)
        .args(["show-ref", "--verify", "--quiet", reference])
        .succeeds()
}

pub fn git_path(cwd: &Path, name: &str) -> Result<PathBuf> {
    let path = GitCmd::new(cwd)
        .no_optional_locks()
        .args(["rev-parse", "--path-format=absolute", "--git-path", name])
        .stdout_utf8()?;
    Ok(PathBuf::from(path.trim_end_matches('\n')))
}

pub fn main_branch(repo: &str) -> Option<String> {
    if let Some((_, common_dir)) = direct_git_dirs(repo) {
        let mut packed = None;
        if let Some(symref) = read_symref_direct(&common_dir, "refs/remotes/origin/HEAD")
            && let Some(short) = symref.strip_prefix("refs/remotes/")
            && let Ok(Some(_)) = resolve_ref_direct(&common_dir, &mut packed, &symref, 0)
        {
            return Some(short.to_owned());
        }
        for (name, reference) in [
            ("origin/main", "refs/remotes/origin/main"),
            ("origin/master", "refs/remotes/origin/master"),
            ("main", "refs/heads/main"),
            ("master", "refs/heads/master"),
        ] {
            if let Ok(Some(_)) = resolve_ref_direct(&common_dir, &mut packed, reference, 0) {
                return Some(name.to_owned());
            }
        }
        return None;
    }

    // Batched fallback when direct ref reading is unavailable (e.g. reftable or GIT_DIR).
    if let Ok(out) = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(symref)",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            "refs/remotes/origin/master",
            "refs/heads/main",
            "refs/heads/master",
        ],
    ) {
        let mut existing = HashSet::new();
        let mut origin_head_target: Option<String> = None;
        for line in out.lines() {
            let (name, symref) = line.split_once('\0').unwrap_or((line, ""));
            if name == "refs/remotes/origin/HEAD" && !symref.is_empty() {
                origin_head_target = Some(symref.to_owned());
            } else if !name.is_empty() {
                existing.insert(name);
            }
        }
        if let Some(target) = origin_head_target
            && let Some(short) = target.strip_prefix("refs/remotes/")
            && (existing.contains(target.as_str())
                || succeeds(repo, &["show-ref", "--verify", "--quiet", &target]))
        {
            return Some(short.to_owned());
        }
        for (name, reference) in [
            ("origin/main", "refs/remotes/origin/main"),
            ("origin/master", "refs/remotes/origin/master"),
            ("main", "refs/heads/main"),
            ("master", "refs/heads/master"),
        ] {
            if existing.contains(reference) {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// Resolve the local main branch name (`origin/HEAD` stripped, `main`, or `master`)
/// when a local `refs/heads/<name>` branch exists.
pub fn local_main_branch(cwd: &Path) -> Option<String> {
    if let Some(repo_str) = cwd.to_str()
        && let Some((_, common_dir)) = direct_git_dirs(repo_str)
    {
        let mut packed = None;
        if let Some(symref) = read_symref_direct(&common_dir, "refs/remotes/origin/HEAD") {
            let short = symref
                .strip_prefix("refs/remotes/")
                .or_else(|| symref.strip_prefix("refs/heads/"))
                .unwrap_or(&symref);
            let local = short.strip_prefix("origin/").unwrap_or(short);
            if !local.is_empty()
                && let Ok(Some(_)) =
                    resolve_ref_direct(&common_dir, &mut packed, &format!("refs/heads/{local}"), 0)
            {
                return Some(local.to_owned());
            }
        }
        for name in ["main", "master"] {
            if let Ok(Some(_)) =
                resolve_ref_direct(&common_dir, &mut packed, &format!("refs/heads/{name}"), 0)
            {
                return Some(name.to_owned());
            }
        }
        return None;
    }

    if let Ok(sym) = GitCmd::new(cwd)
        .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .trimmed()
    {
        let local = sym.strip_prefix("origin/").unwrap_or(&sym);
        if !local.is_empty() && ref_exists(cwd, &format!("refs/heads/{local}")) {
            return Some(local.to_owned());
        }
    }
    for name in ["main", "master"] {
        if ref_exists(cwd, &format!("refs/heads/{name}")) {
            return Some(name.to_owned());
        }
    }
    None
}

pub fn head(repo: &str) -> Option<String> {
    if let Some((_, head)) = branch_and_head_direct(repo) {
        return head;
    }
    git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .ok()
        .map(|head| head.trim().to_owned())
}

pub fn target(repo: &str, branch: &str, mode: Mode) -> Result<Target> {
    target_at_head(repo, branch, mode, head(repo).as_deref())
}

fn batch_check_objects(repo: &str, specs: &[String]) -> Result<Vec<Option<(String, String)>>> {
    let mut child = GitCmd::new(repo)
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .into_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        for spec in specs {
            writeln!(stdin, "{spec}")?;
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                "Git comparison failed"
            } else {
                msg
            }
        );
    }
    let output = String::from_utf8_lossy(&out.stdout);
    Ok(output
        .lines()
        .map(|line| {
            if line.ends_with(" missing") || line.ends_with(" ambiguous") {
                return None;
            }
            let (oid, kind) = line.split_once(' ')?;
            Some((oid.to_owned(), kind.to_owned()))
        })
        .collect())
}

pub fn target_at_head(repo: &str, branch: &str, mode: Mode, head: Option<&str>) -> Result<Target> {
    let (base, tree) = match mode {
        Mode::Branch => {
            let error = || anyhow::anyhow!("No main branch found (origin/HEAD, main or master).");
            let main = main_branch(repo).ok_or_else(error)?;
            if branch == main.strip_prefix("origin/").unwrap_or(&main) {
                bail!("On {branch}: branch review is unavailable.");
            }
            (
                git(repo, &["merge-base", head.ok_or_else(error)?, &main]).map_err(|_| error())?,
                None,
            )
        }
        Mode::Uncommitted | Mode::LastCommit => {
            let head = head.context("No commits yet.")?;
            if matches!(mode, Mode::Uncommitted) {
                (head.to_owned(), None)
            } else {
                let specs = [
                    format!("{head}^{{tree}}"),
                    format!("{head}^1"),
                    format!("{head}^1^{{tree}}"),
                ];
                let checked_objs = batch_check_objects(repo, &specs)?;
                let tree = checked_objs
                    .first()
                    .and_then(|o| o.as_ref())
                    .filter(|(_, kind)| kind == "tree")
                    .map(|(oid, _)| oid.clone())
                    .context("Could not read the last commit tree.")?;
                let parent = checked_objs
                    .get(1)
                    .and_then(|o| o.as_ref())
                    .map(|(oid, _)| oid.clone());
                let parent_tree_ok = checked_objs
                    .get(2)
                    .and_then(|o| o.as_ref())
                    .is_some_and(|(_, kind)| kind == "tree");
                let base = if let Some(parent) = parent {
                    if !parent_tree_ok {
                        bail!("Fetch the last commit’s first parent to review it.");
                    }
                    parent
                } else {
                    let commit = git(repo, &["cat-file", "commit", head])
                        .context("Could not read the last commit.")?;
                    if commit
                        .split("\n\n")
                        .next()
                        .unwrap_or("")
                        .lines()
                        .any(|line| line.starts_with("parent "))
                    {
                        bail!("Fetch the last commit’s first parent to review it.");
                    }
                    if head.len() == 40 {
                        EMPTY_TREE_SHA1.to_owned()
                    } else {
                        git(repo, &["hash-object", "-t", "tree", "/dev/null"])
                            .context("Could not resolve the empty tree.")?
                    }
                };
                (base, Some(tree))
            }
        }
    };
    Ok(Target {
        repo: repo.into(),
        branch: branch.into(),
        mode,
        base: base.trim().into(),
        tree,
    })
}

fn restore_file_times(path: &Path, times: Option<FileTimes>) {
    if let Some(times) = times
        && let Ok(file) = fs::OpenOptions::new().write(true).open(path)
    {
        let _ = file.set_times(times);
    }
}

pub(crate) fn tracked_tree_in(
    source_index: &Path,
    temp_index: &Path,
    mut make_cmd: impl FnMut() -> GitCmd,
) -> Result<String> {
    let mut saved_times = None;
    let copied = if let Ok(meta) = fs::metadata(source_index) {
        fs::copy(source_index, temp_index).context("failed to copy index for snapshot")?;
        // Preserve timestamps so Git detects edits made close to an index write.
        let mut times = FileTimes::new();
        if let Ok(accessed) = meta.accessed() {
            times = times.set_accessed(accessed);
        }
        if let Ok(modified) = meta.modified() {
            times = times.set_modified(modified);
        }
        restore_file_times(temp_index, Some(times));
        saved_times = Some(times);
        true
    } else {
        false
    };
    if copied && super::index::is_split_index(temp_index) {
        make_cmd()
            .args([
                "-c",
                "core.splitIndex=false",
                "update-index",
                "--no-split-index",
            ])
            .env("GIT_INDEX_FILE", temp_index)
            .stdout()
            .context("failed to flatten split index for snapshot")?;
        restore_file_times(temp_index, saved_times);
    }
    make_cmd()
        .args(["-c", "core.splitIndex=false", "add", "-u", "--", ":/"])
        .env("GIT_INDEX_FILE", temp_index)
        .stdout()
        .context("failed to snapshot tracked edits")?;
    let tree = make_cmd()
        .args(["-c", "core.splitIndex=false", "write-tree"])
        .env("GIT_INDEX_FILE", temp_index)
        .trimmed()
        .context("failed to write snapshot tree")?;
    if !is_hex_oid(&tree) {
        bail!("git write-tree returned an invalid object ID");
    }
    Ok(tree)
}

pub fn tracked_tree(repo: &str) -> Result<String> {
    let temporary = tempfile::Builder::new().prefix("bb-index-").tempdir()?;
    let index = temporary.path().join("index");
    let source = if std::env::var_os("GIT_INDEX_FILE").is_none()
        && let Some((git_dir, _)) = direct_git_dirs(repo)
    {
        git_dir.join("index")
    } else {
        git_path(Path::new(repo), "index")?
    };
    tracked_tree_in(&source, &index, || {
        GitCmd::new(repo).fallback_error("Git comparison failed")
    })
}

pub fn untracked(repo: &str, paths: &[String]) -> Result<HashSet<String>> {
    if paths.is_empty() {
        return Ok(HashSet::new());
    }
    if let Some(found) = super::index::untracked_direct(repo, paths) {
        return Ok(found);
    }
    let mut seen = HashSet::with_capacity(paths.len());
    let mut args = vec!["ls-files", "--others", "-z", "--"];
    for path in paths {
        if seen.insert(path.as_str()) {
            args.push(path.as_str());
        }
    }
    let out = GitCmd::new(repo)
        .literal_pathspecs()
        .args(args)
        .fallback_error("Git comparison failed")
        .stdout()?;
    Ok(out.split_terminator('\0').map(str::to_owned).collect())
}

pub(super) fn decode_git_path(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return std::borrow::Cow::Borrowed(s);
    }
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch == '\\' {
                out.push_str("\\\\");
            } else {
                out.push(ch);
            }
        }
        for &b in chunk.invalid() {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Enumerate non-ignored untracked repo-relative file paths in the working tree.
pub fn untracked_files(repo: &str) -> Result<Vec<String>> {
    let out = GitCmd::new(repo)
        .no_optional_locks()
        .args(["ls-files", "-z", "--others", "--exclude-standard"])
        .output()?;
    if !out.status.success() {
        bail!(
            "{}",
            format_failure(&out, Some("Git comparison failed"), "ls-files")
        );
    }
    let mut raw_paths: Vec<&[u8]> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    raw_paths.sort_unstable();
    raw_paths.dedup();
    Ok(raw_paths
        .into_iter()
        .map(|raw| decode_git_path(raw).into_owned())
        .collect())
}

/// Enumerate tracked and non-ignored untracked repo-relative paths.
pub fn repo_files(repo: &Path) -> Result<Vec<String>> {
    let out = GitCmd::new(repo)
        .no_optional_locks()
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("git ls-files failed: {}", stderr.trim());
    }
    let mut files: Vec<String> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| std::str::from_utf8(entry).ok().map(str::to_owned))
        .collect();
    files.sort_unstable();
    files.dedup();
    Ok(files)
}
