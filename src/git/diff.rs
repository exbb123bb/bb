use super::exec::{GitCmd, git};
use super::rev::{branch_and_head, decode_git_path, discover_repo_direct, tracked_tree};
use crate::domain::Target;
use crate::glob::GlobSet;
use anyhow::{Context, Result, bail};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffSummary {
    pub hash: String,
    pub file_count: usize,
    pub paths: Vec<String>,
}

pub(crate) fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

fn git_blob_oid(bytes: &[u8], sha256: bool) -> String {
    let header = format!("blob {}\0", bytes.len());
    if sha256 {
        format!(
            "{:x}",
            Sha256::new()
                .chain_update(header.as_bytes())
                .chain_update(bytes)
                .finalize()
        )
    } else {
        format!(
            "{:x}",
            Sha1::new()
                .chain_update(header.as_bytes())
                .chain_update(bytes)
                .finalize()
        )
    }
}

fn resolve_worktree_oid(repo: &str, path: &str, new_mode: &str, sha256: bool) -> String {
    if new_mode == "000000" {
        return if sha256 {
            "0".repeat(64)
        } else {
            "0".repeat(40)
        };
    }
    let full = Path::new(repo).join(path);
    if new_mode == "120000" {
        if let Ok(target) = fs::read_link(&full) {
            return git_blob_oid(target.as_os_str().as_encoded_bytes(), sha256);
        }
        return "missing".to_owned();
    }
    if new_mode == "160000" {
        if let Some(sub) = full.to_str()
            && let Ok((_, Some(head))) = branch_and_head(sub)
        {
            return head;
        }
        return "submodule".to_owned();
    }
    match fs::read(&full) {
        Ok(bytes) => git_blob_oid(&bytes, sha256),
        Err(_) => "missing".to_owned(),
    }
}

fn file_has_non_comment_lines(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    text.lines().any(|line| {
        let t = line.trim();
        !t.is_empty() && !t.starts_with('#')
    })
}

fn expand_config_include_path(raw: &str, base_dir: &Path) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { base_dir.join(p) }
}

fn config_file_may_filter(path: &Path, depth: u8) -> bool {
    if depth > 4 {
        return true;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let mut in_include = false;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("/"));
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("[filter") || lower.starts_with("[includeif") {
                return true;
            }
            in_include = lower.starts_with("[include]");
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim();
            let val = val
                .split(['#', ';'])
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"');
            if in_include && key.eq_ignore_ascii_case("path") {
                if !val.is_empty()
                    && config_file_may_filter(&expand_config_include_path(val, base_dir), depth + 1)
                {
                    return true;
                }
                continue;
            }
            if key.eq_ignore_ascii_case("autocrlf") {
                if !val.eq_ignore_ascii_case("false") && val != "0" {
                    return true;
                }
            } else if key.eq_ignore_ascii_case("eol")
                || key.eq_ignore_ascii_case("attributesfile")
                || key.eq_ignore_ascii_case("working-tree-encoding")
                || key.eq_ignore_ascii_case("clean")
            {
                return true;
            }
        }
    }
    false
}

/// Conservatively determines whether Git clean filters, CRLF conversion, or `.gitattributes`
/// could make Git's cleaned blob OID differ from raw working-tree bytes for any of `paths`.
fn may_have_clean_filters(repo: &str, paths: &[&str]) -> bool {
    if std::env::var_os("GIT_CONFIG_PARAMETERS").is_some()
        || std::env::var_os("GIT_CONFIG_COUNT").is_some()
        || std::env::var_os("GIT_CONFIG").is_some()
    {
        return true;
    }

    let Some((toplevel, git_dir, common_dir)) = discover_repo_direct(Path::new(repo)) else {
        return true;
    };

    // Check repo-level and per-ancestor `.gitattributes`.
    let mut checked_dirs: HashSet<&Path> = HashSet::new();
    if toplevel.join(".gitattributes").exists() {
        return true;
    }
    for rel in paths {
        let mut cur = Path::new(rel).parent();
        while let Some(dir) = cur {
            if dir.as_os_str().is_empty() {
                break;
            }
            if checked_dirs.insert(dir) && toplevel.join(dir).join(".gitattributes").exists() {
                return true;
            }
            cur = dir.parent();
        }
    }

    // Check repo info/attributes, user XDG attributes, and system attributes.
    if file_has_non_comment_lines(&common_dir.join("info/attributes")) {
        return true;
    }
    let xdg_attrs = std::env::var_os("XDG_CONFIG_HOME")
        .map(|d| PathBuf::from(d).join("git/attributes"))
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/git/attributes"))
        });
    if xdg_attrs.is_some_and(|p| file_has_non_comment_lines(&p)) {
        return true;
    }
    if std::env::var_os("GIT_ATTR_NOSYSTEM").is_none()
        && file_has_non_comment_lines(Path::new("/etc/gitattributes"))
    {
        return true;
    }

    // Check repo, worktree, global, and system Git configs.
    if config_file_may_filter(&common_dir.join("config"), 0)
        || config_file_may_filter(&git_dir.join("config.worktree"), 0)
    {
        return true;
    }
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global.is_empty() && config_file_may_filter(Path::new(&global), 0) {
            return true;
        }
    } else {
        if let Some(home) = std::env::var_os("HOME")
            && config_file_may_filter(&PathBuf::from(&home).join(".gitconfig"), 0)
        {
            return true;
        }
        let xdg_cfg = std::env::var_os("XDG_CONFIG_HOME")
            .map(|d| PathBuf::from(d).join("git/config"))
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/git/config"))
            });
        if xdg_cfg.is_some_and(|p| config_file_may_filter(&p, 0)) {
            return true;
        }
    }
    if std::env::var_os("GIT_CONFIG_NOSYSTEM").is_none() {
        let sys_cfg = std::env::var_os("GIT_CONFIG_SYSTEM")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/gitconfig"));
        if config_file_may_filter(&sys_cfg, 0) {
            return true;
        }
    }

    false
}

/// Hash unstaged regular files through Git (`git hash-object`) so clean filters, CRLF
/// normalization, and `.gitattributes` produce the exact same OID as `tracked_tree`.
fn git_hash_objects(repo: &str, paths: &[&str]) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(paths.len());
    for chunk in paths.chunks(200) {
        let mut args = Vec::with_capacity(chunk.len() + 2);
        args.push("hash-object");
        args.push("--");
        args.extend_from_slice(chunk);
        if let Ok(out) = GitCmd::new(repo)
            .no_optional_locks()
            .literal_pathspecs()
            .args(args)
            .output()
            && out.status.success()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let oids: Vec<&str> = stdout.lines().collect();
            if oids.len() == chunk.len() {
                for (&p, oid) in chunk.iter().zip(oids) {
                    map.insert(p.to_owned(), oid.trim().to_owned());
                }
                continue;
            }
        }
        // Per-file fallback if any file disappeared concurrently.
        for &p in chunk {
            let oid = GitCmd::new(repo)
                .no_optional_locks()
                .literal_pathspecs()
                .args(["hash-object", "--", p])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "missing".to_owned());
            map.insert(p.to_owned(), oid);
        }
    }
    map
}

struct RawRecord<'a> {
    old_mode: &'a str,
    new_mode: &'a str,
    old_oid: &'a str,
    new_oid: &'a str,
    status: &'a str,
    path1: std::borrow::Cow<'a, str>,
    path2: Option<std::borrow::Cow<'a, str>>,
}

/// Parse NUL-delimited `--raw --no-abbrev -z` records from the prefix of `bytes`,
/// returning `(DiffSummary, rest_after_separator)`.
///
/// When produced by `git diff --raw --no-abbrev -z -p`, the raw section terminates with an
/// empty NUL record (`\0\0` after the last path) followed immediately by the unified patch.
fn parse_raw_prefix<'a>(repo: &str, base: &str, bytes: &'a [u8]) -> (DiffSummary, &'a [u8]) {
    let mut records: Vec<RawRecord<'a>> = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == 0 {
            // Empty NUL-terminated record separates raw header from `-p` patch payload.
            pos += 1;
            break;
        }
        if bytes[pos] != b':' {
            break;
        }
        let Some(rel_nul) = bytes[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let Ok(meta_str) = std::str::from_utf8(&bytes[pos + 1..pos + rel_nul]) else {
            break;
        };
        pos += rel_nul + 1;

        let mut parts = meta_str.split(' ');
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(status)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            break;
        };

        let Some(p1_nul) = bytes[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let path1 = decode_git_path(&bytes[pos..pos + p1_nul]);
        pos += p1_nul + 1;

        let is_pair = status.starts_with('R') || status.starts_with('C');
        let path2 = if is_pair {
            let Some(p2_nul) = bytes[pos..].iter().position(|&b| b == 0) else {
                break;
            };
            let p2 = decode_git_path(&bytes[pos..pos + p2_nul]);
            pos += p2_nul + 1;
            Some(p2)
        } else {
            None
        };

        records.push(RawRecord {
            old_mode,
            new_mode,
            old_oid,
            new_oid,
            status,
            path1,
            path2,
        });
    }

    let zero_regular_paths: Vec<&str> = records
        .iter()
        .filter(|r| {
            is_zero_oid(r.new_oid)
                && r.new_mode != "000000"
                && r.new_mode != "120000"
                && r.new_mode != "160000"
        })
        .map(|r| r.path2.as_deref().unwrap_or(r.path1.as_ref()))
        .collect();
    let cleaned_oids =
        if !zero_regular_paths.is_empty() && may_have_clean_filters(repo, &zero_regular_paths) {
            Some(git_hash_objects(repo, &zero_regular_paths))
        } else {
            None
        };

    let mut hasher = Sha1::new();
    hasher.update(b"bb-raw-v1\0");
    hasher.update(base.as_bytes());
    hasher.update(b"\0");

    let mut paths = Vec::with_capacity(records.len());
    for rec in records {
        let dest_path = rec.path2.as_deref().unwrap_or(rec.path1.as_ref());
        let resolved_new_oid;
        let effective_new_oid = if is_zero_oid(rec.new_oid) && rec.new_mode != "000000" {
            if let Some(oid) = cleaned_oids.as_ref().and_then(|m| m.get(dest_path)) {
                oid.as_str()
            } else {
                let sha256 = rec.old_oid.len() == 64 || rec.new_oid.len() == 64;
                resolved_new_oid = resolve_worktree_oid(repo, dest_path, rec.new_mode, sha256);
                resolved_new_oid.as_str()
            }
        } else {
            rec.new_oid
        };

        hasher.update(rec.old_mode.as_bytes());
        hasher.update(b" ");
        hasher.update(rec.new_mode.as_bytes());
        hasher.update(b" ");
        hasher.update(rec.old_oid.as_bytes());
        hasher.update(b" ");
        hasher.update(effective_new_oid.as_bytes());
        hasher.update(b" ");
        hasher.update(rec.status.as_bytes());
        hasher.update(b"\0");
        hasher.update(rec.path1.as_bytes());
        hasher.update(b"\0");
        if let Some(p2) = &rec.path2 {
            hasher.update(p2.as_bytes());
            hasher.update(b"\0");
        }
        paths.push(dest_path.to_owned());
    }

    let summary = DiffSummary {
        hash: format!("{:x}", hasher.finalize()),
        file_count: paths.len(),
        paths,
    };
    (summary, &bytes[pos..])
}

/// Fast metadata-only diff (`git diff --raw --no-abbrev -z -M`) computing the canonical
/// comparison hash, changed file count, and changed paths without generating unified patches.
pub fn diff_summary(repo: &str, base: &str, tree: Option<&str>) -> Result<DiffSummary> {
    let mut args = vec![
        "diff",
        "--raw",
        "--no-abbrev",
        "-z",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "-M",
        base,
    ];
    args.extend(tree);
    args.push("--");
    let out = GitCmd::new(repo)
        .no_optional_locks()
        .literal_pathspecs()
        .args(args)
        .fallback_error("Git comparison failed")
        .output()?;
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
    let (summary, _) = parse_raw_prefix(repo, base, &out.stdout);
    Ok(summary)
}

/// Combined raw summary + full unified diff in a single `git diff --raw -p` invocation,
/// guaranteeing the exact same canonical hash as [`diff_summary`].
pub fn diff_with_summary(
    repo: &str,
    base: &str,
    tree: Option<&str>,
) -> Result<(String, DiffSummary)> {
    let mut args = vec![
        "diff",
        "--raw",
        "--no-abbrev",
        "-z",
        "-p",
        "--no-color",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "-M",
        base,
    ];
    args.extend(tree);
    args.push("--");
    let out = GitCmd::new(repo)
        .no_optional_locks()
        .literal_pathspecs()
        .args(args)
        .fallback_error("Git comparison failed")
        .output()?;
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
    let (summary, diff_bytes) = parse_raw_prefix(repo, base, &out.stdout);
    let diff = String::from_utf8_lossy(diff_bytes).into_owned();
    Ok((diff, summary))
}

fn tree_diff(repo: &str, base: &str, tree: Option<&str>, paths: &[String]) -> Result<String> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "-M",
        base,
    ];
    args.extend(tree);
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    GitCmd::new(repo)
        .no_optional_locks()
        .literal_pathspecs()
        .args(args)
        .fallback_error("Git comparison failed")
        .stdout()
}

pub fn diff(repo: &str, base: &str, tree: Option<&str>) -> Result<String> {
    tree_diff(repo, base, tree, &[])
}

pub fn diff_names(repo: &str, base: &str, tree: Option<&str>) -> Result<Vec<String>> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "--name-only",
        "-z",
        "-M",
        base,
    ];
    args.extend(tree);
    args.push("--");
    Ok(GitCmd::new(repo)
        .no_optional_locks()
        .literal_pathspecs()
        .args(args)
        .fallback_error("Git comparison failed")
        .stdout()?
        .split_terminator('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffTreeSpec {
    Explicit(String),
    FromTarget(String),
    TrackedSnapshot,
    Worktree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSpec {
    pub reference: String,
    pub tree: DiffTreeSpec,
}

/// Pure resolution of `--base` / `--since` / `--tree` / fallback target options.
pub fn resolve_diff_spec(
    target: Option<&Target>,
    base: Option<&str>,
    since: Option<&str>,
    tree: Option<&str>,
) -> Result<DiffSpec> {
    if base.is_some() && since.is_some() {
        bail!("Use either --base or --since");
    }
    let reference = since
        .or(base)
        .or_else(|| target.map(|t| t.base.as_str()))
        .context("Missing comparison base")?
        .to_owned();
    let tree = if let Some(tree) = tree {
        DiffTreeSpec::Explicit(tree.to_owned())
    } else if base.is_some() {
        DiffTreeSpec::Worktree
    } else if let Some(tree) = target.and_then(|t| t.tree.clone()) {
        DiffTreeSpec::FromTarget(tree)
    } else if since.is_some() {
        DiffTreeSpec::TrackedSnapshot
    } else {
        DiffTreeSpec::Worktree
    };
    Ok(DiffSpec { reference, tree })
}

pub fn render_diff(
    repo: &str,
    target: Option<&Target>,
    base: Option<&str>,
    since: Option<&str>,
    tree: Option<&str>,
    exclude: &[String],
    paths: &[String],
) -> Result<String> {
    let spec = resolve_diff_spec(target, base, since, tree)?;
    let resolve = |value: &str| -> Result<String> {
        Ok(git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{value}^{{tree}}"),
            ],
        )?
        .trim()
        .into())
    };
    let reference = if base.is_some() || since.is_some() {
        resolve(&spec.reference)?
    } else {
        spec.reference
    };
    let resolved_tree = match spec.tree {
        DiffTreeSpec::Explicit(t) => Some(resolve(&t)?),
        DiffTreeSpec::FromTarget(t) => Some(t),
        DiffTreeSpec::TrackedSnapshot => Some(tracked_tree(repo)?),
        DiffTreeSpec::Worktree => None,
    };
    selected_diff(repo, reference, resolved_tree, exclude, paths)
}

pub fn selected_diff(
    repo: &str,
    reference: String,
    tree: Option<String>,
    exclude: &[String],
    paths: &[String],
) -> Result<String> {
    let mut selected = paths.to_vec();
    if !selected.is_empty() {
        let mut selected_set: HashSet<String> = selected.iter().cloned().collect();
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--ignore-submodules=dirty",
            "--name-status",
            "-z",
            "-M",
            "--diff-filter=R",
            &reference,
        ];
        args.extend(tree.as_deref());
        args.push("--");
        let renames = GitCmd::new(repo)
            .no_optional_locks()
            .args(args)
            .fallback_error("Git comparison failed")
            .stdout()?;
        let fields: Vec<_> = renames.split_terminator('\0').collect();
        for rename in fields.as_chunks::<3>().0 {
            let from = rename[1];
            let to = rename[2];
            if selected_set.contains(from) || selected_set.contains(to) {
                for path in [from, to] {
                    if selected_set.insert(path.to_owned()) {
                        selected.push(path.to_owned());
                    }
                }
            }
        }
    }
    Ok(numbered(
        &tree_diff(repo, &reference, tree.as_deref(), &selected)?,
        exclude,
    ))
}

fn unquote_git_path(raw: &str) -> Cow<'_, str> {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Cow::Borrowed(raw);
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0b),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'0'..=b'3' if i + 2 < bytes.len() => {
                    if let (Some(d1), Some(d2), Some(d3)) = (
                        (bytes[i] as char).to_digit(8),
                        (bytes[i + 1] as char).to_digit(8),
                        (bytes[i + 2] as char).to_digit(8),
                    ) {
                        out.push(((d1 << 6) | (d2 << 3) | d3) as u8);
                        i += 2;
                    } else {
                        out.push(bytes[i]);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    Cow::Owned(decode_git_path(&out).into_owned())
}

fn split_quoted_diff_header(names: &str) -> Option<&str> {
    let bytes = names.as_bytes();
    if bytes.first() == Some(&b'"') {
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                i += 1;
                break;
            }
            i += 1;
        }
        if bytes.get(i) != Some(&b' ') {
            return None;
        }
        return Some(&names[i + 1..]);
    }
    if bytes.last() == Some(&b'"') {
        let mut idx = names.len();
        while let Some(pos) = names[..idx].rfind(" \"") {
            let candidate = &names[pos + 1..];
            if candidate.starts_with("\"b/") {
                return Some(candidate);
            }
            idx = pos;
        }
    }
    None
}

fn parse_diff_git_path(line: &str) -> Cow<'_, str> {
    let names = line.strip_prefix("diff --git ").unwrap_or(line);
    if let Some(second) = split_quoted_diff_header(names) {
        let unquoted = unquote_git_path(second);
        return match unquoted {
            Cow::Borrowed(s) => Cow::Borrowed(s.strip_prefix("b/").unwrap_or(s)),
            Cow::Owned(s) => Cow::Owned(s.strip_prefix("b/").unwrap_or(&s).to_owned()),
        };
    }
    let names = names.strip_prefix("a/").unwrap_or(names);
    let path = names
        .match_indices(" b/")
        .find_map(|(idx, _)| {
            let (from, to) = names.split_at(idx);
            (from == &to[3..]).then_some(from)
        })
        .or_else(|| names.rsplit_once(" b/").map(|(_, to)| to))
        .unwrap_or(names);
    Cow::Borrowed(path)
}

pub(crate) fn exclusions(exclude: &[String]) -> GlobSet {
    GlobSet::compile(exclude)
}

pub(crate) fn included(path: &str, exclude: &GlobSet) -> bool {
    !exclude.is_match(path)
}

pub fn paths(diff: &str, exclude: &[String]) -> Vec<String> {
    let exclude = exclusions(exclude);
    let mut out = Vec::new();
    let mut current_path: Option<Cow<'_, str>> = None;
    let mut in_hunk = false;
    for line in diff.split('\n') {
        if line.starts_with("diff --git ") {
            if let Some(path) = current_path.replace(parse_diff_git_path(line))
                && included(&path, &exclude)
            {
                out.push(path.into_owned());
            }
            in_hunk = false;
        } else if current_path.is_some() && !in_hunk {
            if line.starts_with("@@") {
                in_hunk = true;
            } else if let Some(path) = line.strip_prefix("rename to ") {
                current_path = Some(unquote_git_path(path));
            }
        }
    }
    if let Some(path) = current_path
        && included(&path, &exclude)
    {
        out.push(path.into_owned());
    }
    out
}

#[derive(serde::Serialize)]
pub struct FileStats<'a> {
    pub path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Cow<'a, str>>,
    pub code: &'static str,
    pub add: usize,
    pub del: usize,
}

pub fn files(diff: &str) -> Vec<FileStats<'_>> {
    let mut out = Vec::new();
    let mut cur: Option<FileStats<'_>> = None;
    let mut in_hunk = false;
    for line in diff.split('\n') {
        if line.starts_with("diff --git ") {
            if let Some(stats) = cur.take() {
                out.push(stats);
            }
            cur = Some(FileStats {
                path: parse_diff_git_path(line),
                from: None,
                code: "M",
                add: 0,
                del: 0,
            });
            in_hunk = false;
        } else if let Some(stats) = cur.as_mut() {
            if in_hunk || line.starts_with("@@") {
                in_hunk = true;
                match line.as_bytes().first() {
                    Some(b'+') => stats.add += 1,
                    Some(b'-') => stats.del += 1,
                    _ => {}
                }
            } else if let Some(from) = line.strip_prefix("rename from ") {
                stats.from = Some(unquote_git_path(from));
                stats.code = "R";
            } else if let Some(path) = line.strip_prefix("rename to ") {
                stats.path = unquote_git_path(path);
            } else if line.starts_with("new file") && stats.from.is_none() {
                stats.code = "A";
            } else if line.starts_with("deleted file") && stats.from.is_none() {
                stats.code = "D";
            }
        }
    }
    if let Some(stats) = cur {
        out.push(stats);
    }
    out
}

fn untab_into(text: &str, out: &mut String) {
    if !text.as_bytes().contains(&b'\t') {
        out.push_str(text);
        return;
    }
    let mut parts = text.split('\t').peekable();
    while let Some(part) = parts.next() {
        out.push_str(part);
        if parts.peek().is_some() {
            let spaces = 4 - part.encode_utf16().count() % 4;
            out.push_str(&"    "[..spaces]);
        }
    }
}

#[cfg(test)]
pub(crate) fn untab(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    untab_into(text, &mut result);
    result
}

fn parse_hunk_header(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("@@ -")?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let old = rest[..i].parse::<u64>().ok()?;
    if bytes.get(i) == Some(&b',') {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if !rest[i..].starts_with(" +") {
        return None;
    }
    i += 2;
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let next = rest[start..i].parse::<u64>().ok()?;
    Some((old, next))
}

pub fn numbered(diff: &str, exclude: &[String]) -> String {
    let exclude = exclusions(exclude);
    let mut out = String::with_capacity(diff.len() + diff.len() / 4);
    let mut header: Vec<&str> = Vec::new();
    let mut path = Cow::Borrowed("");
    let mut in_file = false;
    let mut in_hunk = false;
    let mut keep = false;
    let mut old = 0u64;
    let mut next = 0u64;

    let flush_header = |out: &mut String, header: &mut Vec<&str>| {
        for h in header.drain(..) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(h);
        }
    };

    for line in diff.split('\n') {
        if line.starts_with("diff --git ") {
            if in_file && !in_hunk && included(&path, &exclude) {
                flush_header(&mut out, &mut header);
            }
            header.clear();
            header.push(line);
            path = parse_diff_git_path(line);
            in_file = true;
            in_hunk = false;
            keep = false;
            old = 0;
            next = 0;
        } else if in_file {
            if !in_hunk {
                if line.starts_with("@@") {
                    in_hunk = true;
                    keep = included(&path, &exclude);
                    if keep {
                        flush_header(&mut out, &mut header);
                    } else {
                        header.clear();
                    }
                } else {
                    if let Some(renamed) = line.strip_prefix("rename to ") {
                        path = unquote_git_path(renamed);
                    }
                    header.push(line);
                    continue;
                }
            }
            if !keep || line.is_empty() {
                continue;
            }
            if let Some((o, n)) = parse_hunk_header(line) {
                old = o;
                next = n;
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(line);
                continue;
            }
            let first = line.as_bytes()[0];
            let number = match first {
                b'-' => &mut old,
                b'+' => &mut next,
                b' ' => {
                    old += 1;
                    &mut next
                }
                _ => {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(line);
                    continue;
                }
            };
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = write!(out, "{}{} | ", first as char, *number);
            let body = &line[1..];
            if body.is_empty() {
                out.push(' ');
            } else {
                untab_into(body, &mut out);
            }
            *number += 1;
        }
    }
    if in_file && !in_hunk && included(&path, &exclude) {
        flush_header(&mut out, &mut header);
    }
    out
}
