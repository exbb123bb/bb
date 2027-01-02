use super::{RepoContext, close::WorktreeTab, current_dir, git_output, list, resolve_repo, target};
use crate::error::{CodedError, ErrorCode};
use anyhow::{Result, bail};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RemoveResult {
    pub path: String,
    pub branch: Option<String>,
    pub removed: bool,
    pub branch_deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_delete_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_close_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrunedWorktree {
    pub path: String,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PruneResult {
    pub repo: String,
    pub main: String,
    pub pruned: Vec<PrunedWorktree>,
}

fn classify_remove_error(stderr: &str, force: bool, wt_path: &str) -> anyhow::Error {
    let msg = stderr.trim();
    if !force
        && (msg.contains("modified or untracked")
            || msg.contains("use --force")
            || msg.contains("contains modified"))
    {
        return CodedError::err(
            ErrorCode::DirtyWorktree,
            "Worktree contains uncommitted changes",
        );
    }
    if msg.contains("locked") {
        return CodedError::err(
            ErrorCode::LockedWorktree,
            format!("Worktree is locked: {wt_path}"),
        );
    }
    anyhow::anyhow!(
        "{}",
        if msg.is_empty() {
            "git worktree remove failed"
        } else {
            msg
        }
    )
}

fn cleanup_empty_worktree_parent(wt_path: &Path, repo_name: &str, home: Option<&Path>) {
    if let Some(home) = home {
        let expected_parent = home.join(".worktrees").join(repo_name);
        if wt_path.parent() == Some(expected_parent.as_path()) {
            let _ = fs::remove_dir(&expected_parent);
        }
    }
}

pub fn remove(path: &str, force: bool, delete_branch: bool) -> Result<(RemoveResult, bool)> {
    let cwd = current_dir()?;
    remove_in(&cwd, path, force, delete_branch)
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum PatternRemoval {
    Removed(RemoveResult),
    Failed {
        path: String,
        branch: Option<String>,
        removed: bool,
        error: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<ErrorCode>,
    },
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum RemoveReport {
    Single(RemoveResult),
    Batch { results: Vec<PatternRemoval> },
}

pub fn remove_target(raw: &str, force: bool, delete_branch: bool) -> Result<(RemoveReport, bool)> {
    let cwd = current_dir()?;
    let exact_error = match target::resolve_strict(&cwd, Some(raw)) {
        Ok(resolved) => {
            let (result, ok) =
                remove_resolved(&resolved.repo, resolved.worktree, force, delete_branch)?;
            return Ok((RemoveReport::Single(result), ok));
        }
        Err(err) => err,
    };
    if !raw.contains(['*', '?'])
        || target::resolve_path(&cwd, raw).exists()
        || !exact_error
            .downcast_ref::<CodedError>()
            .is_some_and(|err| err.code == ErrorCode::NotAWorktree)
    {
        return Err(exact_error);
    }

    let pattern = crate::glob::CompiledGlob::compile(raw).map_err(anyhow::Error::msg)?;
    let repo = resolve_repo(&cwd)?;
    let mut results = Vec::new();
    let mut ok = true;

    for wt in list::list_worktrees(&repo)?.into_iter().filter(|wt| {
        !wt.main
            && wt
                .branch
                .as_deref()
                .is_some_and(|branch| pattern.is_match_normalized(branch))
    }) {
        let path = wt.path.clone();
        let branch = wt.branch.clone();
        match remove_resolved(&repo, wt, force, delete_branch) {
            Ok((result, success)) => {
                ok &= success;
                results.push(PatternRemoval::Removed(result));
            }
            Err(err) => {
                ok = false;
                results.push(PatternRemoval::Failed {
                    path,
                    branch,
                    removed: false,
                    error: err.to_string(),
                    code: err.downcast_ref::<CodedError>().map(|err| err.code),
                });
            }
        }
    }

    if results.is_empty() {
        return Err(CodedError::err(
            ErrorCode::NotAWorktree,
            format!("No linked worktree branches match '{raw}'"),
        ));
    }
    Ok((RemoveReport::Batch { results }, ok))
}

pub fn remove_in(
    cwd: &Path,
    path: &str,
    force: bool,
    delete_branch: bool,
) -> Result<(RemoveResult, bool)> {
    let resolved = target::resolve_strict(cwd, Some(path))?;
    remove_resolved(&resolved.repo, resolved.worktree, force, delete_branch)
}

pub(crate) fn remove_resolved(
    repo: &RepoContext,
    wt: list::WorktreeInfo,
    force: bool,
    delete_branch: bool,
) -> Result<(RemoveResult, bool)> {
    target::ensure_mutable_linked(&wt, "Refusing to remove the main checkout")?;

    let main_path = Path::new(&repo.main);
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&wt.path);

    // Resolve terminal folders while the checkout still exists.
    let tabs = WorktreeTab::find(repo, &wt);
    let out = git_output(main_path, &args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(classify_remove_error(&stderr, force, &wt.path));
    }

    // Best-effort removal of an empty ~/.worktrees/<repo> parent folder.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    cleanup_empty_worktree_parent(Path::new(&wt.path), &repo.repo, home.as_deref());

    let mut branch_deleted = false;
    let mut branch_delete_error: Option<String> = None;

    if delete_branch && let Some(branch) = wt.branch.as_deref() {
        match git_output(main_path, &["branch", "-d", branch]) {
            Ok(del) if del.status.success() => branch_deleted = true,
            Ok(del) => {
                let stderr = String::from_utf8_lossy(&del.stderr);
                let msg = stderr.trim();
                branch_delete_error = Some(if msg.is_empty() {
                    format!("Failed to delete branch '{branch}'")
                } else {
                    msg.to_owned()
                });
            }
            Err(err) => branch_delete_error = Some(err.to_string()),
        }
    }

    let success = branch_delete_error.is_none();

    let errors: Vec<String> = match tabs {
        Ok(tabs) => tabs
            .into_iter()
            .filter_map(|tab| tab.close().err().map(|err| err.to_string()))
            .collect(),
        Err(err) => vec![err.to_string()],
    };
    let tab_close_error = (!errors.is_empty()).then(|| errors.join(" · "));

    Ok((
        RemoveResult {
            path: wt.path,
            branch: wt.branch,
            removed: true,
            branch_deleted,
            branch_delete_error,
            tab_close_error,
        },
        success,
    ))
}

pub fn delete_branch_in(main_path: &Path, branch: &str, force: bool) -> Result<()> {
    let flag = if force { "-D" } else { "-d" };
    let out = git_output(main_path, &["branch", flag, "--", branch])?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let msg = stderr.trim();
    if !force && msg.contains("not fully merged") {
        return Err(CodedError::err(
            ErrorCode::UnmergedBranch,
            format!("Branch '{branch}' is not fully merged"),
        ));
    }
    bail!(
        "{}",
        if msg.is_empty() {
            format!("Failed to delete branch '{branch}'")
        } else {
            msg.to_owned()
        }
    )
}

pub fn prune() -> Result<PruneResult> {
    let cwd = current_dir()?;
    let repo = resolve_repo(&cwd)?;
    prune_in(&repo)
}

pub fn prune_in(repo: &RepoContext) -> Result<PruneResult> {
    let worktrees = list::list_worktrees(repo)?;
    let pruned: Vec<PrunedWorktree> = worktrees
        .iter()
        .filter(|wt| wt.prunable)
        .map(|wt| PrunedWorktree {
            path: wt.path.clone(),
            branch: wt.branch.clone(),
        })
        .collect();

    let out = git_output(Path::new(&repo.main), &["worktree", "prune"])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                "git worktree prune failed"
            } else {
                msg
            }
        );
    }

    Ok(PruneResult {
        repo: repo.repo.clone(),
        main: repo.main.clone(),
        pruned,
    })
}

#[cfg(test)]
mod tests {
    use super::super::git_stdout;
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn classify_remove_error_maps_dirty_locked_and_fallback() {
        for msg in [
            "fatal: '/tmp/wt' contains modified or untracked files",
            "fatal: use --force to delete it",
            "fatal: '/tmp/wt' contains modified files",
        ] {
            let err = classify_remove_error(msg, false, "/tmp/wt");
            let coded = err.downcast_ref::<CodedError>().expect("CodedError");
            assert_eq!(coded.code, ErrorCode::DirtyWorktree);

            let forced = classify_remove_error(msg, true, "/tmp/wt");
            assert!(forced.downcast_ref::<CodedError>().is_none());
        }

        let locked = classify_remove_error("fatal: '/tmp/wt' is locked", false, "/tmp/wt");
        let coded = locked.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::LockedWorktree);
        assert_eq!(coded.message, "Worktree is locked: /tmp/wt");

        let generic = classify_remove_error("fatal: something else\n", false, "/tmp/wt");
        assert_eq!(generic.to_string(), "fatal: something else");

        let empty = classify_remove_error("   ", false, "/tmp/wt");
        assert_eq!(empty.to_string(), "git worktree remove failed");
    }

    #[test]
    fn cleanup_empty_worktree_parent_removes_only_empty_default_parent() {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let parent = home.join(".worktrees/my-repo");
        fs::create_dir_all(&parent).unwrap();

        cleanup_empty_worktree_parent(&parent.join("feat"), "my-repo", Some(home));
        assert!(!parent.exists());

        fs::create_dir_all(parent.join("sibling")).unwrap();
        cleanup_empty_worktree_parent(&parent.join("feat"), "my-repo", Some(home));
        assert!(parent.exists());

        let custom_parent = tmp.path().join("custom");
        fs::create_dir_all(&custom_parent).unwrap();
        cleanup_empty_worktree_parent(&custom_parent.join("feat"), "my-repo", Some(home));
        assert!(custom_parent.exists());
    }

    #[test]
    fn remove_in_rejects_existing_non_git_dir_and_unknown_branch() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        let non_git = tmp.path().join("not-a-repo");
        fs::create_dir(&repo_dir).unwrap();
        fs::create_dir(&non_git).unwrap();
        init_git_repo(&repo_dir);

        let err = remove_in(&repo_dir, non_git.to_str().unwrap(), false, false).unwrap_err();
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::NotGitRepo);

        let err2 = remove_in(&repo_dir, "no-such-branch", false, false).unwrap_err();
        let coded2 = err2.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded2.code, ErrorCode::NotAWorktree);
    }

    #[test]
    fn remove_in_with_delete_branch_on_detached_worktree_succeeds() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let wt_dir = tmp.path().join("wt-detached");
        git_stdout(
            &repo_dir,
            &["worktree", "add", "--detach", wt_dir.to_str().unwrap()],
        )
        .unwrap();

        let (res, ok) = remove_in(&repo_dir, wt_dir.to_str().unwrap(), false, true).unwrap();
        assert!(ok);
        assert!(res.removed);
        assert!(!res.branch_deleted);
        assert!(!wt_dir.exists());
    }

    #[test]
    fn prune_in_returns_empty_pruned_when_clean() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let repo = resolve_repo(&repo_dir).unwrap();
        let res = prune_in(&repo).unwrap();
        assert!(res.pruned.is_empty());
    }

    #[test]
    fn delete_branch_in_handles_merged_and_unmerged_branches() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        git_stdout(&repo_dir, &["branch", "merged-branch"]).unwrap();
        delete_branch_in(&repo_dir, "merged-branch", false).unwrap();
        let branches = git_stdout(&repo_dir, &["branch", "--list", "merged-branch"]).unwrap();
        assert!(branches.trim().is_empty());

        git_stdout(&repo_dir, &["checkout", "-b", "unmerged-branch"]).unwrap();
        fs::write(repo_dir.join("extra.txt"), "data").unwrap();
        git_stdout(&repo_dir, &["add", "extra.txt"]).unwrap();
        git_stdout(&repo_dir, &["commit", "-m", "unmerged commit"]).unwrap();
        git_stdout(&repo_dir, &["checkout", "main"]).unwrap();

        let err = delete_branch_in(&repo_dir, "unmerged-branch", false).unwrap_err();
        let coded = err.downcast_ref::<CodedError>().unwrap();
        assert_eq!(coded.code, ErrorCode::UnmergedBranch);

        delete_branch_in(&repo_dir, "unmerged-branch", true).unwrap();
        let branches = git_stdout(&repo_dir, &["branch", "--list", "unmerged-branch"]).unwrap();
        assert!(branches.trim().is_empty());
    }
}
