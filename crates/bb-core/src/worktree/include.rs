use super::{COPIED_LOG, INCLUDE_FILE, RepoContext, TOO_MANY_INCLUDES, git_cmd};
use crate::error::{CodedError, ErrorCode};
use crate::glob::CompiledGlob;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

#[derive(Debug, Clone, Serialize)]
pub struct IncludeReport {
    pub path: String,
    pub main: String,
    pub exists: bool,
    pub matched: usize,
    pub copied: Vec<String>,
    pub skipped: usize,
    pub requires_confirmation: bool,
    pub dry_run: bool,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IncludeSummary {
    pub matched: usize,
    pub copied: usize,
    pub skipped: usize,
    pub requires_confirmation: bool,
}

enum CopyOutcome {
    Copied,
    Skipped,
}

/// A parsed `.worktreeinclude` rule when the file uses standard glob syntax without
/// negation (`!`), backslash escapes (`\`), or bracket character classes (`[...]`).
struct IncludeRule {
    anchored: bool,
    dir_only: bool,
    matcher: CompiledGlob,
    /// Static leading path component for anchored rules (e.g. `".claude"` for `.claude/**`),
    /// enabling O(1) pruning of unrelated top-level ignored directories like `node_modules/`.
    first_component: Option<String>,
}

impl IncludeRule {
    fn matches_path(&self, rel: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        if self.anchored {
            self.matcher.is_match_normalized(rel)
        } else {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            self.matcher.is_match_normalized(name)
        }
    }

    fn could_match_inside(&self, dir_rel: &str) -> bool {
        if !self.anchored {
            return true;
        }
        if let Some(first) = &self.first_component {
            let dir_first = dir_rel.split('/').next().unwrap_or(dir_rel);
            if dir_first != first {
                return false;
            }
        }
        true
    }
}

fn parse_simple_include_rules(include_file: &Path) -> Option<Vec<IncludeRule>> {
    let text = fs::read_to_string(include_file).ok()?;
    let mut rules = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r').trim_end_matches(' ');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('!') || line.contains(['\\', '[']) {
            return None;
        }
        let dir_only = line.ends_with('/');
        let without_trailing = line.strip_suffix('/').unwrap_or(line);
        if without_trailing.is_empty() {
            return None;
        }
        let anchored = without_trailing.contains('/');
        let pattern = without_trailing
            .strip_prefix('/')
            .unwrap_or(without_trailing);
        if pattern.is_empty() || pattern.trim() != pattern {
            return None;
        }
        let matcher = CompiledGlob::compile(pattern).ok()?;
        let first_component = if anchored {
            let first = pattern.split('/').next().unwrap_or("");
            (!first.is_empty() && !first.contains(['*', '?'])).then(|| first.to_owned())
        } else {
            None
        };
        rules.push(IncludeRule {
            anchored,
            dir_only,
            matcher,
            first_component,
        });
    }
    Some(rules)
}

fn collect_all_files_under(root: &Path, rel_dir: &str, out: &mut Vec<String>) {
    let mut stack = vec![(root.join(rel_dir), rel_dir.to_owned())];
    while let Some((abs, rel)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&abs) else {
            continue;
        };
        let mut subdirs = Vec::new();
        let mut files = Vec::new();
        let mut is_nested_repo = false;
        for entry in entries.flatten() {
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name == ".git" {
                is_nested_repo = true;
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                subdirs.push((entry.path(), format!("{rel}/{name}")));
            } else {
                files.push(format!("{rel}/{name}"));
            }
        }
        if !is_nested_repo {
            out.extend(files);
            stack.extend(subdirs);
        }
    }
}

fn scan_dir_subtree(
    root: &Path,
    start_abs: PathBuf,
    start_rel: String,
    rules: &[IncludeRule],
) -> Vec<String> {
    let mut out = Vec::new();
    let has_anchored_file_rule = rules.iter().any(|r| !r.dir_only && r.anchored);
    let mut stack = vec![(start_abs, start_rel)];
    while let Some((abs, rel)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&abs) else {
            continue;
        };
        let mut subdirs = Vec::new();
        let mut matched_files = Vec::new();
        let mut matched_dirs = Vec::new();
        let mut is_nested_repo = false;
        for entry in entries.flatten() {
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name == ".git" {
                is_nested_repo = true;
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                let child_rel = format!("{rel}/{name}");
                if rules.iter().any(|r| r.matches_path(&child_rel, true)) {
                    matched_dirs.push(child_rel);
                } else {
                    subdirs.push((entry.path(), child_rel));
                }
            } else {
                let mut hit = false;
                for r in rules {
                    if !r.dir_only && !r.anchored && r.matcher.is_match_normalized(name) {
                        hit = true;
                        break;
                    }
                }
                if hit {
                    matched_files.push(format!("{rel}/{name}"));
                } else if has_anchored_file_rule {
                    let child_rel = format!("{rel}/{name}");
                    if rules
                        .iter()
                        .any(|r| r.anchored && r.matches_path(&child_rel, false))
                    {
                        matched_files.push(child_rel);
                    }
                }
            }
        }
        if !is_nested_repo {
            out.extend(matched_files);
            for dir_rel in matched_dirs {
                collect_all_files_under(root, &dir_rel, &mut out);
            }
            stack.extend(subdirs);
        }
    }
    out
}

fn list_includes_fast(main: &Path, rules: &[IncludeRule]) -> Result<Vec<String>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let ls_out = git_cmd(
        main,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )
    .output()
    .context("Failed to run git ls-files")?;
    if !ls_out.status.success() {
        let stderr = String::from_utf8_lossy(&ls_out.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                format!("Could not list {INCLUDE_FILE} files in {}", main.display())
            } else {
                msg.to_owned()
            }
        );
    }
    if ls_out.stdout.is_empty() {
        return Ok(Vec::new());
    }

    let mut matched = Vec::new();
    let mut work_items: Vec<(PathBuf, String)> = Vec::new();
    let has_anchored_file_rule = rules.iter().any(|r| !r.dir_only && r.anchored);

    for entry in String::from_utf8_lossy(&ls_out.stdout).split('\0') {
        if entry.is_empty() || Path::new(entry).starts_with(".bb") {
            continue;
        }
        if let Some(dir) = entry.strip_suffix('/') {
            if rules.iter().any(|r| r.matches_path(dir, true)) {
                collect_all_files_under(main, dir, &mut matched);
            } else if rules.iter().any(|r| r.could_match_inside(dir)) {
                // Expand one level so large ignored trees like `node_modules/` fan out across cores.
                let abs = main.join(dir);
                let Ok(entries) = fs::read_dir(&abs) else {
                    continue;
                };
                let mut level_files = Vec::new();
                let mut level_dirs = Vec::new();
                let mut is_nested_repo = false;
                for child in entries.flatten() {
                    let name_os = child.file_name();
                    let Some(name) = name_os.to_str() else {
                        continue;
                    };
                    if name == ".git" {
                        is_nested_repo = true;
                        break;
                    }
                    let Ok(ft) = child.file_type() else {
                        continue;
                    };
                    if ft.is_dir() {
                        let child_rel = format!("{dir}/{name}");
                        if rules.iter().any(|r| r.matches_path(&child_rel, true)) {
                            collect_all_files_under(main, &child_rel, &mut matched);
                        } else {
                            level_dirs.push((child.path(), child_rel));
                        }
                    } else {
                        let mut hit = false;
                        for r in rules {
                            if !r.dir_only && !r.anchored && r.matcher.is_match_normalized(name) {
                                hit = true;
                                break;
                            }
                        }
                        if hit {
                            level_files.push(format!("{dir}/{name}"));
                        } else if has_anchored_file_rule {
                            let child_rel = format!("{dir}/{name}");
                            if rules
                                .iter()
                                .any(|r| r.anchored && r.matches_path(&child_rel, false))
                            {
                                level_files.push(child_rel);
                            }
                        }
                    }
                }
                if !is_nested_repo {
                    matched.extend(level_files);
                    work_items.extend(level_dirs);
                }
            }
        } else if rules.iter().any(|r| r.matches_path(entry, false)) {
            matched.push(entry.to_owned());
        }
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    if work_items.len() <= 2 || threads <= 1 {
        for (abs, rel) in work_items {
            matched.extend(scan_dir_subtree(main, abs, rel, rules));
        }
    } else {
        let chunk_size = work_items.len().div_ceil(threads);
        let chunks: Vec<Vec<String>> = std::thread::scope(|s| {
            let handles: Vec<_> = work_items
                .chunks(chunk_size)
                .map(|chunk| {
                    s.spawn(move || {
                        let mut local = Vec::new();
                        for (abs, rel) in chunk {
                            local.extend(scan_dir_subtree(main, abs.clone(), rel.clone(), rules));
                        }
                        local
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for mut c in chunks {
            matched.append(&mut c);
        }
    }

    matched.sort_unstable();
    matched.dedup();
    Ok(matched)
}

pub fn list_includes(main: &Path) -> Result<Option<Vec<String>>> {
    let include_path = main.join(INCLUDE_FILE);
    if !include_path.is_file() {
        return Ok(None);
    }

    if let Some(rules) = parse_simple_include_rules(&include_path) {
        return Ok(Some(list_includes_fast(main, &rules)?));
    }

    let exclude_arg = format!("--exclude-from={INCLUDE_FILE}");
    let args = vec![
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        exclude_arg.as_str(),
    ];
    let ls_out = git_cmd(main, &args)
        .output()
        .context("Failed to run git ls-files")?;

    if !ls_out.status.success() {
        let stderr = String::from_utf8_lossy(&ls_out.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                format!("Could not list {INCLUDE_FILE} files in {}", main.display())
            } else {
                msg.to_owned()
            }
        );
    }

    if ls_out.stdout.is_empty() {
        return Ok(Some(Vec::new()));
    }

    let mut child = git_cmd(main, &["check-ignore", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run git check-ignore")?;

    let mut stdin = child.stdin.take().context("Missing stdin pipe")?;
    let input = ls_out.stdout;
    let output = std::thread::scope(|s| -> Result<std::process::Output> {
        let writer = s.spawn(move || -> io::Result<()> {
            let _ = stdin.write_all(&input);
            drop(stdin);
            Ok(())
        });
        let out = child.wait_with_output()?;
        let _ = writer.join();
        Ok(out)
    })?;

    // git check-ignore exits 0 when matches exist, 1 when none match, and >1 on error.
    if !matches!(output.status.code(), Some(0 | 1)) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                format!("git check-ignore failed in {}", main.display())
            } else {
                msg.to_owned()
            }
        );
    }

    let files = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty() && !Path::new(entry).starts_with(".bb"))
        .map(str::to_owned)
        .collect();
    Ok(Some(files))
}

pub fn read_copied_log(git_dir: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(git_dir.join(COPIED_LOG)) else {
        return Vec::new();
    };
    content
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn append_copied_log(git_dir: &Path, copied: &[String]) -> Result<()> {
    if copied.is_empty() {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(git_dir.join(COPIED_LOG))
        .context("Failed to update worktreeinclude-copied log")?;
    for path in copied {
        writeln!(file, "{path}")?;
    }
    Ok(())
}

fn copy_one_cached(
    main: &Path,
    dst_root_canon: &Path,
    dst_root: &Path,
    rel: &str,
    verified_dirs: &mut HashSet<PathBuf>,
) -> Result<CopyOutcome> {
    let rel_path = Path::new(rel);
    let mut components = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => components.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CodedError::err(
                    ErrorCode::SymlinkEscape,
                    format!("Refusing unsafe relative path '{rel}'"),
                ));
            }
        }
    }
    let Some((file_name, parents)) = components.split_last() else {
        return Ok(CopyOutcome::Skipped);
    };

    let src_path = main.join(rel_path);
    let src_meta = fs::symlink_metadata(&src_path)
        .with_context(|| format!("Failed to read source '{}'", src_path.display()))?;

    // Skip nested repositories or plain directories (symlinks to directories are still copied as symlinks).
    if src_meta.file_type().is_dir() {
        return Ok(CopyOutcome::Skipped);
    }

    let mut cur = PathBuf::from(dst_root);
    for dir in parents {
        cur.push(dir);
        if verified_dirs.contains(&cur) {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&cur).map_err(|_| {
                        CodedError::err(
                            ErrorCode::SymlinkEscape,
                            format!(
                                "Destination directory '{}' is a broken symlink",
                                cur.display()
                            ),
                        )
                    })?;
                    if !resolved.starts_with(dst_root_canon) {
                        return Err(CodedError::err(
                            ErrorCode::SymlinkEscape,
                            format!(
                                "Destination directory '{}' escapes worktree via symlink",
                                cur.display()
                            ),
                        ));
                    }
                } else if !meta.is_dir() {
                    bail!("Destination parent '{}' is not a directory", cur.display());
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir(&cur)
                    .with_context(|| format!("Failed to create directory '{}'", cur.display()))?;
            }
            Err(err) => return Err(err.into()),
        }
        verified_dirs.insert(cur.clone());
    }

    let dst_path = cur.join(file_name);
    match fs::symlink_metadata(&dst_path) {
        Ok(_) => return Ok(CopyOutcome::Skipped),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    if src_meta.file_type().is_symlink() {
        let target = fs::read_link(&src_path)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &dst_path)
            .with_context(|| format!("Failed to create symlink '{}'", dst_path.display()))?;
        #[cfg(not(unix))]
        bail!("Symlink copying is not supported on this platform");
        return Ok(CopyOutcome::Copied);
    }

    let mut src_file = fs::File::open(&src_path)
        .with_context(|| format!("Failed to open '{}'", src_path.display()))?;
    let mut dst_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dst_path)
        .with_context(|| format!("Failed to create '{}'", dst_path.display()))?;
    io::copy(&mut src_file, &mut dst_file)
        .with_context(|| format!("Failed to copy '{}'", src_path.display()))?;
    dst_file.set_permissions(src_meta.permissions())?;
    Ok(CopyOutcome::Copied)
}

#[cfg(test)]
fn copy_one(main: &Path, dst_root_canon: &Path, dst_root: &Path, rel: &str) -> Result<CopyOutcome> {
    copy_one_cached(main, dst_root_canon, dst_root, rel, &mut HashSet::new())
}

pub fn execute(
    repo: &RepoContext,
    dry_run: bool,
    allow_large: bool,
) -> Result<(IncludeReport, bool)> {
    execute_with_limit(repo, dry_run, allow_large, TOO_MANY_INCLUDES)
}

pub(crate) fn execute_with_limit(
    repo: &RepoContext,
    dry_run: bool,
    allow_large: bool,
    limit: usize,
) -> Result<(IncludeReport, bool)> {
    let main_path = Path::new(&repo.main);
    let exists = main_path.join(INCLUDE_FILE).is_file();

    if repo.is_main || !exists {
        return Ok((
            IncludeReport {
                path: repo.current.clone(),
                main: repo.main.clone(),
                exists,
                matched: 0,
                copied: Vec::new(),
                skipped: 0,
                requires_confirmation: false,
                dry_run,
                errors: Vec::new(),
            },
            true,
        ));
    }

    let files = list_includes(main_path)?.unwrap_or_default();
    let matched = files.len();
    let too_many = matched > limit;

    if dry_run || (too_many && !allow_large) {
        return Ok((
            IncludeReport {
                path: repo.current.clone(),
                main: repo.main.clone(),
                exists: true,
                matched,
                copied: Vec::new(),
                skipped: 0,
                requires_confirmation: too_many,
                dry_run,
                errors: Vec::new(),
            },
            true,
        ));
    }

    let dst_root = Path::new(&repo.current);
    let dst_root_canon = fs::canonicalize(dst_root)
        .with_context(|| format!("Failed to resolve destination '{}'", dst_root.display()))?;

    let mut copied = Vec::new();
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let mut verified_dirs = HashSet::new();

    for rel in &files {
        match copy_one_cached(
            main_path,
            &dst_root_canon,
            dst_root,
            rel,
            &mut verified_dirs,
        ) {
            Ok(CopyOutcome::Copied) => copied.push(rel.clone()),
            Ok(CopyOutcome::Skipped) => skipped += 1,
            Err(err) => errors.push(format!("{rel}: {err}")),
        }
    }

    if !copied.is_empty() {
        append_copied_log(Path::new(&repo.git_dir), &copied)?;
    }

    let success = errors.is_empty();
    Ok((
        IncludeReport {
            path: repo.current.clone(),
            main: repo.main.clone(),
            exists: true,
            matched,
            copied,
            skipped,
            requires_confirmation: false,
            dry_run: false,
            errors,
        },
        success,
    ))
}

impl IncludeReport {
    pub fn summary(&self) -> IncludeSummary {
        IncludeSummary {
            matched: self.matched,
            copied: self.copied.len(),
            skipped: self.skipped,
            requires_confirmation: self.requires_confirmation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_helpers::init_git_repo;
    use super::super::{git_stdout, resolve_repo};
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn copy_one_rejects_path_traversal_and_absolute_paths() {
        let tmp = tempdir().unwrap();
        let main = tmp.path().join("main");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let dst_canon = fs::canonicalize(&dst).unwrap();

        for bad in ["../escape", "/abs/path"] {
            let err = copy_one(&main, &dst_canon, &dst, bad).err().expect("error");
            let coded = err.downcast_ref::<CodedError>().expect("CodedError");
            assert_eq!(coded.code, ErrorCode::SymlinkEscape);
        }
    }

    #[test]
    fn copy_one_handles_symlink_parents_and_file_blocker() {
        let tmp = tempdir().unwrap();
        let main = tmp.path().join("main");
        let dst = tmp.path().join("dst");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(main.join("broken")).unwrap();
        fs::create_dir_all(main.join("escape")).unwrap();
        fs::create_dir_all(main.join("intree")).unwrap();
        fs::create_dir_all(main.join("blocked")).unwrap();
        fs::create_dir_all(dst.join("real_sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(main.join("broken/a.txt"), "x").unwrap();
        fs::write(main.join("escape/a.txt"), "x").unwrap();
        fs::write(main.join("intree/a.txt"), "hello").unwrap();
        fs::write(main.join("blocked/a.txt"), "x").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("no-such-dir"), dst.join("broken")).unwrap();
            std::os::unix::fs::symlink(&outside, dst.join("escape")).unwrap();
            std::os::unix::fs::symlink(dst.join("real_sub"), dst.join("intree")).unwrap();
        }
        fs::write(dst.join("blocked"), "not a dir").unwrap();

        let dst_canon = fs::canonicalize(&dst).unwrap();

        #[cfg(unix)]
        {
            let err = copy_one(&main, &dst_canon, &dst, "broken/a.txt")
                .err()
                .expect("broken symlink");
            assert_eq!(
                err.downcast_ref::<CodedError>().unwrap().code,
                ErrorCode::SymlinkEscape
            );

            let err = copy_one(&main, &dst_canon, &dst, "escape/a.txt")
                .err()
                .expect("escaping symlink");
            assert_eq!(
                err.downcast_ref::<CodedError>().unwrap().code,
                ErrorCode::SymlinkEscape
            );

            assert!(matches!(
                copy_one(&main, &dst_canon, &dst, "intree/a.txt").unwrap(),
                CopyOutcome::Copied
            ));
            assert_eq!(
                fs::read_to_string(dst.join("real_sub/a.txt")).unwrap(),
                "hello"
            );
        }

        let err = copy_one(&main, &dst_canon, &dst, "blocked/a.txt")
            .err()
            .expect("file blocker");
        assert!(err.to_string().contains("is not a directory"));
    }

    #[test]
    fn copy_one_skips_existing_files_and_dangling_symlinks_and_preserves_exec_mode() {
        let tmp = tempdir().unwrap();
        let main = tmp.path().join("main");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let dst_canon = fs::canonicalize(&dst).unwrap();

        fs::write(main.join("keep.txt"), "new").unwrap();
        fs::write(dst.join("keep.txt"), "old").unwrap();
        assert!(matches!(
            copy_one(&main, &dst_canon, &dst, "keep.txt").unwrap(),
            CopyOutcome::Skipped
        ));
        assert_eq!(fs::read_to_string(dst.join("keep.txt")).unwrap(), "old");

        #[cfg(unix)]
        {
            fs::write(main.join("dangling.txt"), "new").unwrap();
            std::os::unix::fs::symlink(tmp.path().join("missing"), dst.join("dangling.txt"))
                .unwrap();
            assert!(matches!(
                copy_one(&main, &dst_canon, &dst, "dangling.txt").unwrap(),
                CopyOutcome::Skipped
            ));

            use std::os::unix::fs::PermissionsExt;
            fs::write(main.join("run.sh"), "#!/bin/sh\n").unwrap();
            fs::set_permissions(main.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(
                copy_one(&main, &dst_canon, &dst, "run.sh").unwrap(),
                CopyOutcome::Copied
            ));
            let mode = fs::metadata(dst.join("run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o755);
        }
    }

    #[test]
    fn copied_log_appends_without_clobbering() {
        let tmp = tempdir().unwrap();
        assert_eq!(read_copied_log(tmp.path()), Vec::<String>::new());

        append_copied_log(tmp.path(), &["a.env".into()]).unwrap();
        append_copied_log(tmp.path(), &["b.env".into(), "dir/c.env".into()]).unwrap();
        assert_eq!(
            read_copied_log(tmp.path()),
            vec!["a.env", "b.env", "dir/c.env"]
        );
    }

    #[test]
    fn execute_with_limit_enforces_threshold_dry_run_gitignore_and_non_ascii() {
        let tmp = tempdir().unwrap();
        let main_dir = tmp.path().join("repo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);

        let main_repo = resolve_repo(&main_dir).unwrap();
        let (rep, ok) = execute_with_limit(&main_repo, false, false, 2).unwrap();
        assert!(ok);
        assert!(!rep.exists);
        assert_eq!(rep.matched, 0);

        fs::write(main_dir.join(".gitignore"), "*.secret\n").unwrap();
        fs::write(main_dir.join(INCLUDE_FILE), "*.secret\nuntracked.txt\n").unwrap();
        git_stdout(&main_dir, &["add", ".gitignore", INCLUDE_FILE]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "add include"]).unwrap();

        fs::write(main_dir.join("a.secret"), "1").unwrap();
        fs::write(main_dir.join("café.secret"), "2").unwrap();
        fs::write(main_dir.join("untracked.txt"), "no").unwrap();

        let (rep_main, ok_main) = execute_with_limit(&main_repo, false, false, 2).unwrap();
        assert!(ok_main);
        assert!(rep_main.exists);
        assert_eq!(rep_main.matched, 0);

        let wt_dir = tmp.path().join("wt-1");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "wt1", wt_dir.to_str().unwrap()],
        )
        .unwrap();
        let wt_repo = resolve_repo(&wt_dir).unwrap();

        let (dry, ok_dry) = execute_with_limit(&wt_repo, true, false, 2).unwrap();
        assert!(ok_dry);
        assert_eq!(dry.matched, 2);
        assert!(dry.copied.is_empty());
        assert!(!dry.requires_confirmation);
        assert!(read_copied_log(Path::new(&wt_repo.git_dir)).is_empty());

        let (at_limit, ok_at) = execute_with_limit(&wt_repo, false, false, 2).unwrap();
        assert!(ok_at);
        assert_eq!(at_limit.matched, 2);
        assert_eq!(at_limit.copied.len(), 2);
        assert!(wt_dir.join("café.secret").exists());
        assert!(!wt_dir.join("untracked.txt").exists());

        fs::write(main_dir.join("c.secret"), "3").unwrap();
        let wt2_dir = tmp.path().join("wt-2");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "wt2", wt2_dir.to_str().unwrap()],
        )
        .unwrap();
        let wt2_repo = resolve_repo(&wt2_dir).unwrap();

        let (over, ok_over) = execute_with_limit(&wt2_repo, false, false, 2).unwrap();
        assert!(ok_over);
        assert_eq!(over.matched, 3);
        assert!(over.requires_confirmation);
        assert!(over.copied.is_empty());

        let (forced, ok_forced) = execute_with_limit(&wt2_repo, false, true, 2).unwrap();
        assert!(ok_forced);
        assert_eq!(forced.copied.len(), 3);
        assert!(!forced.requires_confirmation);
    }

    #[test]
    fn include_rules_handle_utf8_paths_with_doublestar_and_question_mark() {
        let tmp = tempdir().unwrap();
        let include_file = tmp.path().join(INCLUDE_FILE);
        fs::write(&include_file, "*/*/**/foo\n**/a/**/b\ncaf?.txt\n").unwrap();
        let rules = parse_simple_include_rules(&include_file).unwrap();
        assert_eq!(rules.len(), 3);

        // Multi-byte UTF-8 paths must never panic on char boundaries and `?` must match one char.
        assert!(rules[0].matches_path("café/bar/foo", false));
        assert!(rules[0].matches_path("café/日本語/deep/foo", false));
        assert!(!rules[0].matches_path("café/foo", false));
        assert!(!rules[0].matches_path("café/bar/baz", false));

        assert!(rules[1].matches_path("a/b", false));
        assert!(rules[1].matches_path("café/a/é/b", false));
        assert!(rules[1].matches_path("日本語/a/中/文/b", false));
        assert!(!rules[1].matches_path("café/a/é/c", false));

        assert!(rules[2].matches_path("café.txt", false));
        assert!(rules[2].matches_path("sub/café.txt", false));
        assert!(rules[2].matches_path("caf中.txt", false));
        assert!(!rules[2].matches_path("cafee.txt", false));
        assert!(!rules[2].matches_path("caf/.txt", false));

        // End-to-end worktree include with non-ASCII nested paths and `*/*/**/foo` + `?`.
        let main_dir = tmp.path().join("repo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);
        fs::write(main_dir.join(".gitignore"), "café/\n*.txt\n").unwrap();
        fs::write(
            main_dir.join(INCLUDE_FILE),
            "*/*/**/foo\n**/a/**/b\ncaf?.txt\n",
        )
        .unwrap();
        git_stdout(&main_dir, &["add", ".gitignore", INCLUDE_FILE]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "utf8 include rules"]).unwrap();

        fs::create_dir_all(main_dir.join("café/bar/deep")).unwrap();
        fs::write(main_dir.join("café/bar/deep/foo"), "matched1").unwrap();
        fs::create_dir_all(main_dir.join("café/a/é")).unwrap();
        fs::write(main_dir.join("café/a/é/b"), "matched2").unwrap();
        fs::write(main_dir.join("café.txt"), "matched3").unwrap();

        let wt_dir = tmp.path().join("wt-utf8");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "wt-utf8", wt_dir.to_str().unwrap()],
        )
        .unwrap();
        let wt_repo = resolve_repo(&wt_dir).unwrap();
        let (rep, ok) = execute_with_limit(&wt_repo, false, false, 10).unwrap();
        assert!(ok);
        assert_eq!(rep.matched, 3);
        assert!(wt_dir.join("café/bar/deep/foo").exists());
        assert!(wt_dir.join("café/a/é/b").exists());
        assert!(wt_dir.join("café.txt").exists());
    }
}
