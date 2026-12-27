use super::{RepoContext, git_stdout};
use anyhow::Result;
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorktreeInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub path: String,
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub main: bool,
    pub current: bool,
    pub locked: bool,
    pub prunable: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BranchKind {
    Local,
    Remote,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BranchCandidate {
    pub name: String,
    pub kind: BranchKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorktreeListResult {
    pub repo: String,
    pub main: String,
    pub current: String,
    pub worktrees: Vec<WorktreeInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branches: Option<Vec<BranchCandidate>>,
}

pub fn parse_porcelain_z(raw: &str, main: &str, current: &str) -> Vec<WorktreeInfo> {
    let mut result = Vec::new();
    let mut cur: Option<WorktreeInfo> = None;

    for token in raw.split('\0') {
        if token.is_empty() {
            if let Some(wt) = cur.take() {
                result.push(wt);
            }
            continue;
        }
        if let Some(path) = token.strip_prefix("worktree ") {
            if let Some(wt) = cur.take() {
                result.push(wt);
            }
            cur = Some(WorktreeInfo {
                id: None,
                main: path == main,
                current: path == current,
                path: path.to_owned(),
                branch: None,
                head: None,
                locked: false,
                prunable: false,
            });
        } else if let Some(wt) = cur.as_mut() {
            if let Some(head) = token.strip_prefix("HEAD ") {
                if !head.is_empty() {
                    wt.head = Some(head.to_owned());
                }
            } else if let Some(branch) = token.strip_prefix("branch ") {
                let name = branch.strip_prefix("refs/heads/").unwrap_or(branch);
                wt.branch = Some(name.to_owned());
            } else if token == "locked" || token.starts_with("locked ") {
                wt.locked = true;
            } else if token == "prunable" || token.starts_with("prunable ") {
                wt.prunable = true;
            }
        }
    }
    if let Some(wt) = cur.take() {
        result.push(wt);
    }
    result
}

fn list_worktrees_direct(repo: &RepoContext) -> Option<Vec<WorktreeInfo>> {
    if std::env::var_os("GIT_DIR").is_some()
        || std::env::var_os("GIT_COMMON_DIR").is_some()
        || std::env::var_os("GIT_WORK_TREE").is_some()
    {
        return None;
    }
    let common_dir = Path::new(&repo.main).join(".git");
    if !common_dir.is_dir() || common_dir.join("reftable").exists() {
        return None;
    }
    let zero_oid = "0".repeat(40);
    let mut packed = None;
    let (main_branch, main_oid) =
        crate::git::read_head_direct(&common_dir, &common_dir, &mut packed)?;
    let mut result = vec![WorktreeInfo {
        id: None,
        path: repo.main.clone(),
        branch: main_branch,
        head: Some(main_oid.unwrap_or_else(|| zero_oid.clone())),
        main: true,
        current: repo.main == repo.current,
        locked: false,
        prunable: false,
    }];

    let wt_root = common_dir.join("worktrees");
    if !wt_root.is_dir() {
        return Some(result);
    }
    let mut entries: Vec<_> = std::fs::read_dir(&wt_root)
        .ok()?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let meta = entry.file_type().ok()?;
        if !meta.is_dir() {
            continue;
        }
        let wt_gitdir = entry.path();
        let gitdir_raw = std::fs::read_to_string(wt_gitdir.join("gitdir")).ok()?;
        let gitdir_line = gitdir_raw.trim_end_matches(['\r', '\n']);
        if gitdir_line.is_empty() {
            return None;
        }
        let wt_dot_git = {
            let p = Path::new(gitdir_line);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                wt_gitdir.join(p)
            }
        };
        let wt_path_buf = if wt_dot_git.file_name() == Some(std::ffi::OsStr::new(".git")) {
            wt_dot_git.parent()?.to_path_buf()
        } else {
            return None;
        };
        let prunable = !wt_dot_git.exists();
        let locked = wt_gitdir.join("locked").exists();
        let (branch, oid) = crate::git::read_head_direct(&wt_gitdir, &common_dir, &mut packed)?;
        let path_str = if !prunable {
            std::fs::canonicalize(&wt_path_buf)
                .unwrap_or(wt_path_buf)
                .to_string_lossy()
                .into_owned()
        } else {
            wt_path_buf.to_string_lossy().into_owned()
        };
        let is_current = path_str == repo.current;
        result.push(WorktreeInfo {
            id: None,
            path: path_str,
            branch,
            head: Some(oid.unwrap_or_else(|| zero_oid.clone())),
            main: false,
            current: is_current,
            locked,
            prunable,
        });
    }
    Some(result)
}

pub fn list_worktrees(repo: &RepoContext) -> Result<Vec<WorktreeInfo>> {
    let mut worktrees = if let Some(worktrees) = list_worktrees_direct(repo) {
        worktrees
    } else {
        let raw = git_stdout(
            Path::new(&repo.main),
            &["worktree", "list", "--porcelain", "-z"],
        )?;
        parse_porcelain_z(&raw, &repo.main, &repo.current)
    };
    for wt in &mut worktrees {
        if !wt.prunable {
            wt.id = crate::store::worktree_id(&wt.path);
        }
    }
    Ok(worktrees)
}

#[cfg(test)]
pub(crate) fn parse_branch_candidates(
    local_raw: &str,
    remote_raw: &str,
    worktrees: &[WorktreeInfo],
) -> Vec<BranchCandidate> {
    let checked_out: HashSet<&str> = worktrees
        .iter()
        .filter_map(|wt| wt.branch.as_deref())
        .collect();

    let mut locals = HashSet::new();
    let mut candidates = Vec::new();

    for line in local_raw.lines() {
        let name = line.strip_prefix("refs/heads/").unwrap_or(line).trim();
        if name.is_empty() {
            continue;
        }
        locals.insert(name.to_owned());
        if !checked_out.contains(name) {
            candidates.push(BranchCandidate {
                name: name.to_owned(),
                kind: BranchKind::Local,
                r#ref: None,
            });
        }
    }

    let mut seen_remotes = HashSet::new();
    for line in remote_raw.lines() {
        let (full_ref, symref) = line.split_once('\0').unwrap_or((line, ""));
        if !symref.is_empty() {
            continue;
        }
        let Some((_remote, name)) = full_ref.split_once('/') else {
            continue;
        };
        if name.is_empty() || name == "HEAD" || locals.contains(name) || seen_remotes.contains(name)
        {
            continue;
        }
        seen_remotes.insert(name.to_owned());
        candidates.push(BranchCandidate {
            name: name.to_owned(),
            kind: BranchKind::Remote,
            r#ref: Some(full_ref.to_owned()),
        });
    }

    candidates
}

fn parse_combined_branch_candidates(
    combined_raw: &str,
    worktrees: &[WorktreeInfo],
) -> Vec<BranchCandidate> {
    let checked_out: HashSet<&str> = worktrees
        .iter()
        .filter_map(|wt| wt.branch.as_deref())
        .collect();

    let mut locals = HashSet::new();
    let mut local_candidates = Vec::new();
    let mut remote_lines: Vec<(&str, &str)> = Vec::new();

    for line in combined_raw.lines() {
        let (full_ref, symref) = line.split_once('\0').unwrap_or((line, ""));
        if let Some(name) = full_ref.strip_prefix("refs/heads/") {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            locals.insert(name);
            if !checked_out.contains(name) {
                local_candidates.push(BranchCandidate {
                    name: name.to_owned(),
                    kind: BranchKind::Local,
                    r#ref: None,
                });
            }
        } else if let Some(remote_ref) = full_ref.strip_prefix("refs/remotes/") {
            remote_lines.push((remote_ref, symref));
        }
    }

    let mut seen_remotes = HashSet::new();
    for (remote_ref, symref) in remote_lines {
        if !symref.is_empty() {
            continue;
        }
        let Some((_remote, name)) = remote_ref.split_once('/') else {
            continue;
        };
        if name.is_empty() || name == "HEAD" || locals.contains(name) || !seen_remotes.insert(name)
        {
            continue;
        }
        local_candidates.push(BranchCandidate {
            name: name.to_owned(),
            kind: BranchKind::Remote,
            r#ref: Some(remote_ref.to_owned()),
        });
    }

    local_candidates
}

fn fetch_all_refs_raw(main: &Path) -> Result<String> {
    git_stdout(
        main,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(symref)",
            "refs/heads",
            "refs/remotes",
        ],
    )
}

pub fn list_worktrees_and_branches(
    repo: &RepoContext,
) -> Result<(Vec<WorktreeInfo>, Vec<BranchCandidate>)> {
    let main = Path::new(&repo.main);
    let (wt_res, refs_res) = std::thread::scope(|s| {
        let h_wt = s.spawn(|| list_worktrees(repo));
        let h_refs = s.spawn(|| fetch_all_refs_raw(main));
        (h_wt.join().unwrap(), h_refs.join().unwrap())
    });
    let worktrees = wt_res?;
    let branches = parse_combined_branch_candidates(&refs_res?, &worktrees);
    Ok((worktrees, branches))
}

pub fn run(repo: &RepoContext, include_branches: bool) -> Result<WorktreeListResult> {
    let (worktrees, branches) = if include_branches {
        let (worktrees, branches) = list_worktrees_and_branches(repo)?;
        (worktrees, Some(branches))
    } else {
        (list_worktrees(repo)?, None)
    };
    Ok(WorktreeListResult {
        repo: repo.repo.clone(),
        main: repo.main.clone(),
        current: repo.current.clone(),
        worktrees,
        branches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_z_worktrees() {
        let raw = concat!(
            "worktree /tmp/repo\0HEAD 1111111\0branch refs/heads/main\0\0",
            "worktree /tmp/wt-detached\0HEAD 2222222\0detached\0locked reason\0\0",
            "worktree /tmp/wt-stale\0HEAD 3333333\0branch refs/heads/stale\0prunable gitdir file points to non-existent location\0\0",
        );
        let list = parse_porcelain_z(raw, "/tmp/repo", "/tmp/wt-detached");
        assert_eq!(list.len(), 3);
        assert!(list[0].main);
        assert!(!list[0].current);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert!(!list[0].locked);
        assert!(!list[0].prunable);

        assert!(!list[1].main);
        assert!(list[1].current);
        assert_eq!(list[1].branch, None);
        assert_eq!(list[1].head.as_deref(), Some("2222222"));
        assert!(list[1].locked);
        assert!(!list[1].prunable);

        assert_eq!(list[2].branch.as_deref(), Some("stale"));
        assert!(list[2].prunable);
    }

    #[test]
    fn parse_porcelain_z_handles_bare_flags_spaces_slashes_and_edge_cases() {
        assert_eq!(parse_porcelain_z("", "/tmp/repo", "/tmp/repo"), vec![]);

        let raw = concat!(
            "worktree /tmp/my repo/bare\0bare\0\0",
            "worktree /tmp/my repo/wt 1\0HEAD \0branch refs/heads/feat/sub/branch\0locked\0prunable",
        );
        let list = parse_porcelain_z(raw, "/tmp/my repo/bare", "/tmp/my repo/wt 1");
        assert_eq!(
            list,
            vec![
                WorktreeInfo {
                    id: None,
                    path: "/tmp/my repo/bare".into(),
                    branch: None,
                    head: None,
                    main: true,
                    current: false,
                    locked: false,
                    prunable: false,
                },
                WorktreeInfo {
                    id: None,
                    path: "/tmp/my repo/wt 1".into(),
                    branch: Some("feat/sub/branch".into()),
                    head: None,
                    main: false,
                    current: true,
                    locked: true,
                    prunable: true,
                },
            ]
        );
    }

    #[test]
    fn parse_branch_candidates_filters_shadows_deduplicates_and_preserves_order() {
        let worktrees = vec![WorktreeInfo {
            id: None,
            path: "/tmp/repo".into(),
            branch: Some("main".into()),
            head: Some("1111111".into()),
            main: true,
            current: true,
            locked: false,
            prunable: false,
        }];
        let local_raw = "refs/heads/main\nrefs/heads/local-only\nrefs/heads/shared\n";
        let remote_raw = concat!(
            "origin/HEAD\0refs/remotes/origin/main\n",
            "upstream/HEAD\0\n",
            "malformed-no-slash\0\n",
            "origin/main\0\n",
            "origin/shared\0\n",
            "origin/feat/x\0\n",
            "upstream/feat/x\0\n",
            "upstream/only-up\0\n",
        );

        let candidates = parse_branch_candidates(local_raw, remote_raw, &worktrees);
        assert_eq!(
            candidates,
            vec![
                BranchCandidate {
                    name: "local-only".into(),
                    kind: BranchKind::Local,
                    r#ref: None,
                },
                BranchCandidate {
                    name: "shared".into(),
                    kind: BranchKind::Local,
                    r#ref: None,
                },
                BranchCandidate {
                    name: "feat/x".into(),
                    kind: BranchKind::Remote,
                    r#ref: Some("origin/feat/x".into()),
                },
                BranchCandidate {
                    name: "only-up".into(),
                    kind: BranchKind::Remote,
                    r#ref: Some("upstream/only-up".into()),
                },
            ]
        );
    }
}
