use crate::git::GitCmd;
use anyhow::{Context, Result, ensure};
use nix::dir::{Dir, Type};
use nix::errno::Errno;
use nix::fcntl::{self, AtFlags, OFlag};
use nix::sys::stat::{Mode, SFlag, fstatat};
use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

#[derive(Default)]
pub(crate) struct Tree {
    children: HashMap<String, Vec<Node>>,
}

struct Node {
    path: String,
    name: String,
    dir: bool,
    ignored: bool,
    code: Option<char>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub dir: bool,
    pub ignored: bool,
    pub code: Option<char>,
    pub open: bool,
}

impl Tree {
    pub(crate) fn load(repo: &str, expanded: &HashSet<String>) -> Result<Self> {
        let (files_res, ignored_res, status_res) = std::thread::scope(|s| {
            let h_files = s.spawn(|| {
                git(
                    repo,
                    &[
                        "ls-files",
                        "-z",
                        "--cached",
                        "--others",
                        "--exclude-standard",
                    ],
                )
            });
            let h_ignored = s.spawn(|| {
                git(
                    repo,
                    &[
                        "ls-files",
                        "-z",
                        "--others",
                        "--ignored",
                        "--exclude-standard",
                        "--directory",
                    ],
                )
            });
            let h_status = s.spawn(|| {
                git(
                    repo,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--untracked-files=all",
                        "--renames",
                    ],
                )
            });
            (
                h_files.join().unwrap(),
                h_ignored.join().unwrap(),
                h_status.join().unwrap(),
            )
        });
        let files = files_res?;
        let ignored = ignored_res?;
        let status = status_res?;
        let status = parse_status(&status);
        let mut tree = Self::default();
        let mut seen = HashSet::new();
        for path in paths(&files).chain(
            status
                .iter()
                .filter_map(|(&path, &code)| (code == 'D').then_some(path)),
        ) {
            if seen.insert(path) {
                tree.insert(path, false, false, status.get(path).copied());
            }
        }
        for entry in paths(&ignored) {
            if Path::new(entry).starts_with(".bb") {
                continue;
            }
            if let Some(path) = entry.strip_suffix('/') {
                tree.insert(path, true, true, None);
            } else if seen.insert(entry) {
                tree.insert(entry, false, true, None);
            }
        }
        tree.sort_and_decorate("");
        let mut expanded: Vec<_> = expanded.iter().collect();
        expanded.sort_unstable_by_key(|path| path.len());
        for path in expanded {
            // A previously expanded directory may have been removed or replaced since the last refresh.
            let _ = tree.expand(repo, path);
        }
        Ok(tree)
    }

    fn insert(&mut self, path: &str, dir: bool, ignored: bool, code: Option<char>) {
        let (parent, name) = split_path(path);
        if !parent.is_empty() && !self.children.contains_key(parent) {
            self.insert(parent, true, false, None);
        }
        if dir {
            if self.children.contains_key(path) {
                return;
            }
            self.children.insert(path.to_owned(), Vec::new());
        }
        let node = Node {
            path: path.to_owned(),
            name: name.to_owned(),
            dir,
            ignored,
            code,
        };
        if let Some(list) = self.children.get_mut(parent) {
            list.push(node);
        } else {
            self.children.insert(parent.to_owned(), vec![node]);
        }
    }

    fn sort_and_decorate(&mut self, path: &str) -> Option<char> {
        let mut children = self.children.remove(path).unwrap_or_default();
        children.sort_by_cached_key(|node| {
            (
                !node.dir,
                node.name.to_lowercase(),
                std::cmp::Reverse(node.name.clone()),
            )
        });
        for node in &mut children {
            if node.dir {
                node.code = self.sort_and_decorate(&node.path);
            }
        }
        let code = children
            .iter()
            .filter_map(|node| node.code)
            .min_by_key(|code| "!DMAURC".find(*code).unwrap_or(usize::MAX));
        self.children.insert(path.to_owned(), children);
        code
    }

    pub(crate) fn expand(&mut self, repo: &str, path: &str) -> Result<()> {
        let (parent, _) = split_path(path);
        let Some(node) = self.children.get(parent).and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node.dir && node.ignored && node.path == path)
        }) else {
            return Ok(());
        };
        let path = node.path.clone();
        let mut directory = Dir::from_fd(open_directory(repo, Path::new(&path))?)
            .with_context(|| format!("Cannot expand {path}"))?;
        if self
            .children
            .get(&path)
            .is_some_and(|nodes| !nodes.is_empty())
        {
            return Ok(());
        }
        let listed = directory.iter().collect::<nix::Result<Vec<_>>>()?;
        let mut entries = Vec::new();
        for entry in listed {
            let filename = entry.file_name();
            let Ok(name) = filename.to_str() else {
                continue;
            };
            if matches!(name, "." | "..") {
                continue;
            }
            let dir = match entry.file_type() {
                Some(kind) => kind == Type::Directory,
                None => {
                    let stat = fstatat(&directory, filename, AtFlags::AT_SYMLINK_NOFOLLOW)?;
                    SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT == SFlag::S_IFDIR
                }
            };
            entries.push((name.to_owned(), dir));
        }
        for (name, dir) in entries {
            self.insert(&format!("{path}/{name}"), dir, true, None);
        }
        self.sort_and_decorate(&path);
        Ok(())
    }

    pub(crate) fn rows(&self, expanded: &HashSet<String>, filter: &str) -> Vec<Row> {
        let mut rows = Vec::new();
        self.visit("", 0, expanded, &filter.trim().to_lowercase(), &mut rows);
        rows
    }

    fn visit(
        &self,
        path: &str,
        depth: usize,
        expanded: &HashSet<String>,
        filter: &str,
        rows: &mut Vec<Row>,
    ) {
        let Some(children) = self.children.get(path) else {
            return;
        };
        let filter_ascii = filter.is_ascii();
        for node in children {
            let index = rows.len();
            let open = node.dir && (!filter.is_empty() || expanded.contains(&node.path));
            let matched = node.dir
                || filter.is_empty()
                || if filter_ascii && node.path.is_ascii() {
                    contains_ascii_lower(&node.path, filter)
                } else {
                    node.path.to_lowercase().contains(filter)
                };
            if matched {
                rows.push(Row {
                    path: node.path.clone(),
                    name: node.name.clone(),
                    depth,
                    dir: node.dir,
                    ignored: node.ignored,
                    code: node.code,
                    open,
                });
            }
            if open {
                self.visit(&node.path, depth + 1, expanded, filter, rows);
                if !filter.is_empty() && rows.len() == index + 1 {
                    rows.pop();
                }
            }
        }
    }
}

fn contains_ascii_lower(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len())
        .any(|w| w.iter().zip(n).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

pub(super) fn open_directory(repo: &str, relative: &Path) -> nix::Result<OwnedFd> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let mut directory = fcntl::open(repo, flags, Mode::empty())?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(Errno::EINVAL);
        };
        directory = fcntl::openat(&directory, name, flags | OFlag::O_NOFOLLOW, Mode::empty())?;
    }
    Ok(directory)
}

fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn git(repo: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = GitCmd::new(repo)
        .no_optional_locks()
        .args(args)
        .output()
        .context("Failed to run Git")?;
    ensure!(
        output.status.success(),
        "Git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn paths(bytes: &[u8]) -> impl Iterator<Item = &str> {
    bytes.split(|&byte| byte == 0).filter_map(|record| {
        // A lossy filename could address a different file on disk.
        std::str::from_utf8(record)
            .ok()
            .filter(|path| !path.is_empty())
    })
}

fn parse_status(bytes: &[u8]) -> HashMap<&str, char> {
    let mut records = bytes.split(|&byte| byte == 0);
    let mut status = HashMap::new();
    while let Some(record) = records.next() {
        let [index, worktree, b' ', name @ ..] = record else {
            continue;
        };
        if matches!(index, b'R' | b'C') || matches!(worktree, b'R' | b'C') {
            records.next();
        }
        let code = match (index, worktree) {
            (b'?', b'?') => 'U',
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => '!',
            (_, b'T') | (b'T', b' ') => 'M',
            (&index, b' ') => char::from(index),
            (_, &worktree) => char::from(worktree),
        };
        if let Ok(path) = std::str::from_utf8(name) {
            status.insert(path, code);
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn test_git(repo: &str, args: &[&str]) -> Result<Vec<u8>> {
        let output = Command::new("git")
            .current_dir(repo)
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .context("Failed to run Git")?;
        ensure!(
            output.status.success(),
            "Git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }

    #[test]
    fn status_keeps_literal_names_and_skips_rename_sources() {
        let status = parse_status(
            b"R  area/new\0M  old\0 M area/literal\n[*]\0DU area/conflict\0D  gone\0?? untracked\0",
        );
        assert_eq!(status.get("area/new"), Some(&'R'));
        assert!(!status.contains_key("old"));
        assert_eq!(status.get("area/literal\n[*]"), Some(&'M'));
        assert_eq!(status.get("area/conflict"), Some(&'!'));
        assert_eq!(status.get("gone"), Some(&'D'));
        assert_eq!(status.get("untracked"), Some(&'U'));
    }

    #[test]
    fn parse_status_handles_copies_typechanges_conflicts_and_malformed_records() {
        let status = parse_status(
            b"C  copied\0orig\0T  type_idx\0 T type_wt\0MM both_mod\0AA both_add\0DD both_del\0bad\0M \xffinvalid\0",
        );
        assert_eq!(status.get("copied"), Some(&'C'));
        assert!(!status.contains_key("orig"));
        assert_eq!(status.get("type_idx"), Some(&'M'));
        assert_eq!(status.get("type_wt"), Some(&'M'));
        assert_eq!(status.get("both_mod"), Some(&'M'));
        assert_eq!(status.get("both_add"), Some(&'!'));
        assert_eq!(status.get("both_del"), Some(&'!'));
        assert_eq!(status.len(), 6);
    }

    #[test]
    fn sort_and_decorate_bubbles_highest_priority_status_and_orders_dirs_first() {
        let mut tree = Tree::default();
        tree.insert("z_file", false, false, None);
        tree.insert("a_dir/c.rs", false, false, Some('C'));
        tree.insert("a_dir/r.rs", false, false, Some('R'));
        tree.insert("b_dir/u.rs", false, false, Some('U'));
        tree.insert("b_dir/a.rs", false, false, Some('A'));
        tree.insert("b_dir/m.rs", false, false, Some('M'));
        tree.insert("c_dir/d.rs", false, false, Some('D'));
        tree.insert("c_dir/conflict.rs", false, false, Some('!'));
        tree.insert("Alpha", false, false, None);
        tree.insert("alpha", false, false, None);

        assert_eq!(tree.sort_and_decorate(""), Some('!'));

        let rows = tree.rows(&HashSet::new(), "");
        let summary: Vec<(&str, Option<char>)> =
            rows.iter().map(|r| (r.name.as_str(), r.code)).collect();
        assert_eq!(
            summary,
            vec![
                ("a_dir", Some('R')),
                ("b_dir", Some('M')),
                ("c_dir", Some('!')),
                ("alpha", None),
                ("Alpha", None),
                ("z_file", None),
            ]
        );
    }

    #[test]
    fn open_directory_rejects_parent_traversal_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        assert_eq!(
            open_directory(repo, Path::new("../outside")).unwrap_err(),
            Errno::EINVAL
        );
        assert_eq!(
            open_directory(repo, Path::new("/tmp")).unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn loads_git_paths_and_expands_ignored_directories_one_level_at_a_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let repo = root.to_str().unwrap();
        test_git(repo, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "private/\n")?;
        fs::create_dir_all(root.join("private/deep"))?;
        fs::create_dir(root.join(".bb"))?;
        fs::write(root.join(".bb/.gitignore"), "*\n")?;
        fs::write(root.join(".bb/worktree-id"), "local")?;
        fs::write(root.join("private/deep/secret"), "")?;
        fs::create_dir(root.join("tracked"))?;
        fs::write(root.join("tracked/file"), "")?;
        test_git(repo, &["add", "--", "tracked/file"])?;
        test_git(repo, &["commit", "-qm", "Initial"])?;
        test_git(repo, &["rm", "--", "tracked/file"])?;
        fs::write(root.join("literal\n[*]"), "")?;

        let mut expanded = HashSet::new();
        let mut tree = Tree::load(repo, &expanded)?;
        let rows = tree.rows(&expanded, "");
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["private", "tracked", ".gitignore", "literal\n[*]"]
        );
        assert!(rows[0].ignored);
        assert_eq!(rows[1].code, Some('D'));

        let filtered = tree.rows(&expanded, " TrAcKeD/FILE ");
        assert_eq!(filtered.len(), 2);
        assert!(filtered[0].open);
        assert_eq!(filtered[1].code, Some('D'));
        assert_eq!(filtered[1].depth, 1);
        assert_eq!(filtered[1].path, "tracked/file");

        tree.expand(repo, "private")?;
        expanded.insert("private".to_owned());
        assert!(tree.rows(&expanded, "deep").is_empty());
        tree.expand(repo, "private/deep")?;
        expanded.insert("private/deep".to_owned());
        assert_eq!(tree.rows(&expanded, "secret")[2].depth, 2);
        assert_eq!(
            Tree::load(repo, &expanded)?.rows(&expanded, "secret")[2].name,
            "secret"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ignored_directory_replaced_by_symlink_cannot_be_expanded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let root = dir.path();
        let repo = root.to_str().unwrap();
        test_git(repo, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "private/\n")?;
        fs::create_dir(root.join("private"))?;
        fs::write(root.join("private/local"), "")?;
        fs::write(outside.path().join("external"), "")?;
        let mut tree = Tree::load(repo, &HashSet::new())?;
        fs::remove_dir_all(root.join("private"))?;
        std::os::unix::fs::symlink(outside.path(), root.join("private"))?;
        assert!(tree.expand(repo, "private").is_err());
        assert!(tree.rows(&HashSet::new(), "external").is_empty());
        Ok(())
    }
}
