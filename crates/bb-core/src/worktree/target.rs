use super::{RepoContext, list, normalize_path, resolve_repo};
use crate::error::{CodedError, ErrorCode};
use crate::host;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Resolved worktree target along with its repository context and sibling list.
#[derive(Debug)]
pub struct ResolvedTarget {
    pub repo: RepoContext,
    pub worktrees: Vec<list::WorktreeInfo>,
    pub worktree: list::WorktreeInfo,
}

/// Expand leading `~` and resolve relative paths against `cwd`.
pub fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let expanded = host::expand_home(raw);
    let norm = normalize_path(&expanded);
    let pb = PathBuf::from(&norm);
    if pb.is_absolute() { pb } else { cwd.join(pb) }
}

pub fn match_by_path<'a>(
    worktrees: &'a [list::WorktreeInfo],
    target: &Path,
) -> Option<&'a list::WorktreeInfo> {
    let target_norm = normalize_path(&target.to_string_lossy());
    if let Some(wt) = worktrees.iter().find(|wt| wt.path == target_norm) {
        return Some(wt);
    }
    if let Ok(canon) = std::fs::canonicalize(target) {
        let canon_str = normalize_path(&canon.to_string_lossy());
        if let Some(wt) = worktrees.iter().find(|wt| wt.path == canon_str) {
            return Some(wt);
        }
    }
    None
}

pub(crate) fn match_unique_branch<'a>(
    worktrees: &'a [list::WorktreeInfo],
    branch: &str,
) -> Result<Option<&'a list::WorktreeInfo>> {
    let mut matches = worktrees
        .iter()
        .filter(|wt| wt.branch.as_deref() == Some(branch));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(CodedError::err(
            ErrorCode::AmbiguousWorktree,
            format!(
                "Branch '{branch}' is checked out in multiple worktrees. Specify a worktree path."
            ),
        ));
    }
    Ok(first)
}

/// Resolve a worktree target for mutating commands (`remove`, `merge`).
///
/// When `target` exists on disk, resolves the repository directly from `target`
/// so non-git directories fail even when invoked inside another repository.
pub fn resolve_strict(cwd: &Path, raw: Option<&str>) -> Result<ResolvedTarget> {
    let Some(raw) = raw else {
        let repo = resolve_repo(cwd)?;
        let worktrees = list::list_worktrees(&repo)?;
        let worktree = match_by_path(&worktrees, Path::new(&repo.current))
            .cloned()
            .ok_or_else(|| {
                CodedError::err(
                    ErrorCode::NotAWorktree,
                    format!("Not a worktree of {}: {}", repo.main, repo.current),
                )
            })?;
        return Ok(ResolvedTarget {
            repo,
            worktrees,
            worktree,
        });
    };

    let candidate = resolve_path(cwd, raw);
    let candidate_exists = candidate.exists();
    let repo = if candidate_exists {
        resolve_repo(&candidate)?
    } else {
        resolve_repo(cwd)?
    };

    let worktrees = list::list_worktrees(&repo)?;
    let matched = match match_by_path(&worktrees, &candidate) {
        Some(wt) => Some(wt),
        None if !candidate_exists => match_unique_branch(&worktrees, raw)?,
        None => None,
    };
    let worktree = matched.cloned().ok_or_else(|| {
        CodedError::err(
            ErrorCode::NotAWorktree,
            format!("Not a worktree of {}: {}", repo.main, candidate.display()),
        )
    })?;
    Ok(ResolvedTarget {
        repo,
        worktrees,
        worktree,
    })
}

/// Resolve a worktree target for `open`, trying the current repository's paths
/// and branches first, then allowing opening an external repository path.
pub fn resolve_for_open(cwd: &Path, raw: Option<&str>) -> Result<ResolvedTarget> {
    let Some(raw) = raw else {
        return resolve_strict(cwd, None);
    };

    let candidate = resolve_path(cwd, raw);
    let cwd_repo = resolve_repo(cwd).ok();
    if let Some(repo) = &cwd_repo {
        let worktrees = list::list_worktrees(repo)?;
        if let Some(wt) = match_by_path(&worktrees, &candidate) {
            return Ok(ResolvedTarget {
                repo: repo.clone(),
                worktree: wt.clone(),
                worktrees,
            });
        }
        if let Some(wt) = match_unique_branch(&worktrees, raw)? {
            return Ok(ResolvedTarget {
                repo: repo.clone(),
                worktree: wt.clone(),
                worktrees,
            });
        }
    }

    if candidate.exists() {
        let repo = resolve_repo(&candidate)?;
        let worktrees = list::list_worktrees(&repo)?;
        if let Some(wt) = match_by_path(&worktrees, Path::new(&repo.current)) {
            return Ok(ResolvedTarget {
                repo,
                worktree: wt.clone(),
                worktrees,
            });
        }
    }

    if let Some(repo) = cwd_repo {
        Err(CodedError::err(
            ErrorCode::NotAWorktree,
            format!("No worktree found for '{raw}' in {}", repo.main),
        ))
    } else {
        Err(resolve_repo(&candidate).unwrap_err())
    }
}

pub fn ensure_not_prunable(wt: &list::WorktreeInfo) -> Result<()> {
    if wt.prunable {
        return Err(CodedError::err(
            ErrorCode::PrunableWorktree,
            format!(
                "Worktree directory is missing: {}. Run `bb worktree prune` to clean up stale worktrees.",
                wt.path
            ),
        ));
    }
    Ok(())
}

pub fn ensure_mutable_linked(wt: &list::WorktreeInfo, main_error_message: &str) -> Result<()> {
    if wt.main {
        return Err(CodedError::err(ErrorCode::MainWorktree, main_error_message));
    }
    if wt.locked {
        return Err(CodedError::err(
            ErrorCode::LockedWorktree,
            format!("Worktree is locked: {}", wt.path),
        ));
    }
    ensure_not_prunable(wt)
}

#[cfg(test)]
mod tests {
    use super::super::git_stdout;
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn match_by_path_handles_trailing_slashes_and_symlinks() {
        let tmp = tempdir().unwrap();
        let real_dir = tmp.path().join("wt-real");
        fs::create_dir(&real_dir).unwrap();
        let canon = fs::canonicalize(&real_dir).unwrap();
        let canon_str = canon.to_string_lossy().into_owned();

        let link_dir = tmp.path().join("wt-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let worktrees = vec![list::WorktreeInfo {
            id: None,
            path: canon_str.clone(),
            branch: Some("feat".into()),
            head: Some("1111111".into()),
            main: false,
            current: false,
            locked: false,
            prunable: false,
        }];

        let with_slash = PathBuf::from(format!("{canon_str}///"));
        assert_eq!(
            match_by_path(&worktrees, &with_slash).map(|w| w.path.as_str()),
            Some(canon_str.as_str())
        );

        #[cfg(unix)]
        assert_eq!(
            match_by_path(&worktrees, &link_dir).map(|w| w.path.as_str()),
            Some(canon_str.as_str())
        );

        assert!(match_by_path(&worktrees, &tmp.path().join("other")).is_none());
    }

    #[test]
    fn resolve_for_open_handles_current_branch_external_and_missing() {
        let tmp = tempdir().unwrap();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        fs::create_dir(&repo_a).unwrap();
        fs::create_dir(&repo_b).unwrap();
        init_git_repo(&repo_a);
        init_git_repo(&repo_b);

        let wt_a = tmp.path().join("wt-a-feat");
        git_stdout(
            &repo_a,
            &["worktree", "add", "-b", "feat", wt_a.to_str().unwrap()],
        )
        .unwrap();

        // None -> current checkout
        let cur = resolve_for_open(&repo_a, None).unwrap();
        assert!(cur.worktree.main);

        // Branch name in current repo
        let by_branch = resolve_for_open(&repo_a, Some("feat")).unwrap();
        assert_eq!(by_branch.worktree.branch.as_deref(), Some("feat"));

        // External repo path from inside repo_a
        let ext = resolve_for_open(&repo_a, Some(repo_b.to_str().unwrap())).unwrap();
        assert_eq!(ext.repo.repo, "repo-b");

        // Unknown branch in repo_a -> NotAWorktree
        let err = resolve_for_open(&repo_a, Some("no-such-branch")).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::NotAWorktree
        );

        // Non-git cwd + nonexistent path -> NotGitRepo
        let plain = tmp.path().join("plain");
        fs::create_dir(&plain).unwrap();
        let err = resolve_for_open(&plain, Some("missing")).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::NotGitRepo
        );
    }

    #[test]
    fn ensure_mutable_linked_checks_main_locked_and_prunable() {
        let base = list::WorktreeInfo {
            id: None,
            path: "/tmp/wt".into(),
            branch: Some("feat".into()),
            head: Some("111".into()),
            main: false,
            current: false,
            locked: false,
            prunable: false,
        };
        assert!(ensure_mutable_linked(&base, "no main").is_ok());

        let main_wt = list::WorktreeInfo {
            id: None,
            main: true,
            ..base.clone()
        };
        assert_eq!(
            ensure_mutable_linked(&main_wt, "no main")
                .unwrap_err()
                .downcast_ref::<CodedError>()
                .unwrap()
                .code,
            ErrorCode::MainWorktree
        );

        let locked_wt = list::WorktreeInfo {
            id: None,
            locked: true,
            ..base.clone()
        };
        assert_eq!(
            ensure_mutable_linked(&locked_wt, "no main")
                .unwrap_err()
                .downcast_ref::<CodedError>()
                .unwrap()
                .code,
            ErrorCode::LockedWorktree
        );

        let prunable_wt = list::WorktreeInfo {
            id: None,
            prunable: true,
            ..base
        };
        assert_eq!(
            ensure_mutable_linked(&prunable_wt, "no main")
                .unwrap_err()
                .downcast_ref::<CodedError>()
                .unwrap()
                .code,
            ErrorCode::PrunableWorktree
        );
    }
}
