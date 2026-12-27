pub(crate) mod github;
use super::{RepoContext, current_dir, git_cmd, git_output, git_trimmed, list, remove, target};
use crate::error::{CodedError, ErrorCode};
use crate::git;
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MergeResult {
    pub path: String,
    pub branch: String,
    pub target_branch: String,
    pub target_path: String,
    pub merged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    pub already_up_to_date: bool,
    pub fast_forward: bool,
    pub head: String,
    pub removed: bool,
    pub branch_deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_delete_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_close_error: Option<String>,
}

fn git_ref_active(cwd: &Path, name: &str) -> bool {
    if let Some((git_dir, _)) = git::direct_git_dirs(&cwd.to_string_lossy()) {
        return git_dir.join(name).is_file();
    }
    git_output(cwd, &["rev-parse", "--verify", "--quiet", name])
        .is_ok_and(|out| out.status.success())
}

pub fn resolve_main_branch(main_path: &Path) -> Result<String> {
    git::local_main_branch(main_path).ok_or_else(|| {
        CodedError::err(
            ErrorCode::NoMainBranch,
            "No local main branch found (origin/HEAD, main or master)",
        )
    })
}

pub(crate) fn check_main_checkout(
    repo: &RepoContext,
    worktrees: &[list::WorktreeInfo],
) -> Result<String> {
    let main_path = Path::new(&repo.main);
    let main_branch = resolve_main_branch(main_path)?;
    let main_wt = worktrees.iter().find(|wt| wt.main);
    let current_branch = main_wt.and_then(|wt| wt.branch.as_deref());
    if current_branch != Some(main_branch.as_str()) {
        let actual = current_branch
            .map(|b| format!("'{b}'"))
            .unwrap_or_else(|| "a detached HEAD".to_owned());
        return Err(CodedError::err(
            ErrorCode::MainNotCheckedOut,
            format!(
                "Main checkout is on {actual}, expected '{main_branch}' ({})",
                repo.main
            ),
        ));
    }
    for op_ref in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        if git_ref_active(main_path, op_ref) {
            return Err(CodedError::err(
                ErrorCode::MergeInProgress,
                format!(
                    "A Git operation is already in progress in the main checkout ({})",
                    repo.main
                ),
            ));
        }
    }
    let status = git_output(
        main_path,
        &["status", "--porcelain", "--untracked-files=no"],
    )?;
    if !status.status.success() || !String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Err(CodedError::err(
            ErrorCode::DirtyMainWorktree,
            format!("Main checkout has uncommitted changes ({})", repo.main),
        ));
    }
    Ok(main_branch)
}

fn is_worktree_dirty(wt_path: &Path) -> Result<bool> {
    let out = git_output(wt_path, &["status", "--porcelain"])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        anyhow::bail!(
            "{}",
            if msg.is_empty() {
                "git status failed"
            } else {
                msg
            }
        );
    }
    Ok(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
}

pub fn merge(path: Option<&str>, keep_branch: bool) -> Result<(MergeResult, bool)> {
    let cwd = current_dir()?;
    merge_in(&cwd, path, keep_branch)
}

pub fn merge_in(cwd: &Path, path: Option<&str>, keep_branch: bool) -> Result<(MergeResult, bool)> {
    merge_confirmed(cwd, path, keep_branch, None)
}

pub(crate) fn merge_confirmed(
    cwd: &Path,
    path: Option<&str>,
    keep_branch: bool,
    expected: Option<&Option<github::PullRequest>>,
) -> Result<(MergeResult, bool)> {
    let resolved = target::resolve_strict(cwd, path)?;
    let repo = resolved.repo;
    let worktrees = resolved.worktrees;
    let wt = resolved.worktree;

    target::ensure_mutable_linked(&wt, "Refusing to merge the main checkout into itself")?;
    let branch = wt.branch.as_deref().ok_or_else(|| {
        CodedError::err(
            ErrorCode::DetachedWorktree,
            format!(
                "Cannot merge a detached worktree without a branch: {}",
                wt.path
            ),
        )
    })?;

    if is_worktree_dirty(Path::new(&wt.path))? {
        return Err(CodedError::err(
            ErrorCode::DirtyWorktree,
            "Worktree contains uncommitted changes",
        ));
    }

    let main_branch = check_main_checkout(&repo, &worktrees)?;
    if branch == main_branch {
        return Err(CodedError::err(
            ErrorCode::SameBranch,
            format!("Worktree is already on '{main_branch}'"),
        ));
    }

    let main_path = Path::new(&repo.main);
    let before_head = match worktrees
        .iter()
        .find(|w| w.main)
        .and_then(|w| w.head.clone())
    {
        Some(head) => head,
        None => git_trimmed(main_path, &["rev-parse", "HEAD"])?,
    };
    let branch_head = match wt.head.clone() {
        Some(head) => head,
        None => git_trimmed(main_path, &["rev-parse", &format!("refs/heads/{branch}")])?,
    };

    let failed = |err: anyhow::Error| CodedError::err(ErrorCode::MergeFailed, format!("{err:#}"));
    let pr = github::lookup(main_path, branch, &branch_head, &main_branch).map_err(failed)?;
    if expected.is_some_and(|shown| shown != &pr) {
        anyhow::bail!("GitHub PR changed. Reopen the merge dialog");
    }
    // A GitHub lookup can take long enough for either checkout to change.
    recheck_merge(main_path, &wt, &main_branch)?;
    if let Some(pr) = &pr {
        pr.merge(main_path).map_err(failed)?;
        if let Err(err) = pr.sync(main_path, &wt) {
            return Err(CodedError::err(
                ErrorCode::MergeFailed,
                format!(
                    "GitHub merged PR #{}, but local sync failed. Worktree kept: {err:#}",
                    pr.number
                ),
            ));
        }
    } else {
        merge_local(main_path, branch, &main_branch)?;
    }

    let after_head = git::head(&repo.main)
        .map(Ok)
        .unwrap_or_else(|| git_trimmed(main_path, &["rev-parse", "HEAD"]))?;
    let already_up_to_date = before_head == after_head;
    let fast_forward = !already_up_to_date && after_head == branch_head;
    let delete_branch = !keep_branch;

    let mut result = MergeResult {
        path: wt.path.clone(),
        branch: branch.to_owned(),
        target_branch: main_branch,
        target_path: repo.main.clone(),
        merged: true,
        pr_number: pr.map(|p| p.number),
        already_up_to_date,
        fast_forward,
        head: after_head,
        removed: false,
        branch_deleted: false,
        remove_error: None,
        branch_delete_error: None,
        tab_close_error: None,
    };

    match remove::remove_resolved(&repo, wt, false, delete_branch) {
        Ok((rm, rm_ok)) => {
            result.removed = rm.removed;
            result.branch_deleted = rm.branch_deleted;
            result.branch_delete_error = rm.branch_delete_error;
            result.tab_close_error = rm.tab_close_error;
            Ok((result, rm_ok))
        }
        Err(err) => {
            result.remove_error = Some(err.to_string());
            Ok((result, false))
        }
    }
}

fn recheck_merge(path: &Path, wt: &list::WorktreeInfo, base: &str) -> Result<()> {
    let fresh = target::resolve_strict(path, Some(&wt.path))?;
    target::ensure_mutable_linked(&fresh.worktree, "Cannot merge the main checkout")?;
    anyhow::ensure!(
        fresh.worktree.branch == wt.branch
            && fresh.worktree.head == wt.head
            && !is_worktree_dirty(Path::new(&wt.path))?,
        "Worktree changed during merge"
    );
    anyhow::ensure!(
        check_main_checkout(&fresh.repo, &fresh.worktrees)? == base,
        "Main branch changed during merge"
    );
    Ok(())
}

fn merge_local(main_path: &Path, branch: &str, main_branch: &str) -> Result<()> {
    let merge_out = git_cmd(main_path, &["merge", "--no-edit", branch])
        .env("GIT_EDITOR", "true")
        .output()?;
    if !merge_out.status.success() {
        let stderr = String::from_utf8_lossy(&merge_out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&merge_out.stdout).trim().to_owned();
        if git_ref_active(main_path, "MERGE_HEAD") {
            let conflicts = git_trimmed(main_path, &["diff", "--name-only", "--diff-filter=U"])
                .unwrap_or_default();
            let _ = git_output(main_path, &["merge", "--abort"]);
            let files: Vec<&str> = conflicts.lines().filter(|l| !l.is_empty()).collect();
            let message = if files.is_empty() {
                format!("Merge conflict merging '{branch}' into '{main_branch}' (merge aborted)")
            } else {
                format!(
                    "Merge conflict merging '{branch}' into '{main_branch}' in {} (merge aborted)",
                    files.join(", ")
                )
            };
            return Err(CodedError::err(ErrorCode::MergeConflict, message));
        }
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("Failed to merge '{branch}' into '{main_branch}'")
        };
        return Err(CodedError::err(ErrorCode::MergeFailed, detail));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::git_stdout;
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn resolve_main_branch_prefers_origin_head_then_main_then_master() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        git_stdout(&repo_dir, &["init", "-b", "topic"]).unwrap();
        fs::write(repo_dir.join("README.md"), "hi\n").unwrap();
        git_stdout(&repo_dir, &["add", "README.md"]).unwrap();
        git_stdout(&repo_dir, &["commit", "-m", "init"]).unwrap();
        let sha = git_trimmed(&repo_dir, &["rev-parse", "HEAD"]).unwrap();

        let err = resolve_main_branch(&repo_dir).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::NoMainBranch
        );

        git_stdout(&repo_dir, &["update-ref", "refs/heads/master", &sha]).unwrap();
        assert_eq!(resolve_main_branch(&repo_dir).unwrap(), "master");

        git_stdout(&repo_dir, &["update-ref", "refs/heads/main", &sha]).unwrap();
        assert_eq!(resolve_main_branch(&repo_dir).unwrap(), "main");

        git_stdout(
            &repo_dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/missing",
            ],
        )
        .unwrap();
        assert_eq!(resolve_main_branch(&repo_dir).unwrap(), "main");

        git_stdout(&repo_dir, &["update-ref", "refs/heads/trunk", &sha]).unwrap();
        git_stdout(
            &repo_dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        )
        .unwrap();
        assert_eq!(resolve_main_branch(&repo_dir).unwrap(), "trunk");
    }

    #[test]
    fn merge_in_fast_forwards_and_creates_merge_commit_and_removes_worktree() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let wt_ff = tmp.path().join("wt-ff");
        git_stdout(
            &repo_dir,
            &["worktree", "add", "-b", "feat/ff", wt_ff.to_str().unwrap()],
        )
        .unwrap();
        fs::write(wt_ff.join("ff.txt"), "fast-forward\n").unwrap();
        git_stdout(&wt_ff, &["add", "ff.txt"]).unwrap();
        git_stdout(&wt_ff, &["commit", "-m", "add ff"]).unwrap();

        let (res, ok) = merge_in(&repo_dir, Some("feat/ff"), false).unwrap();
        assert!(ok);
        assert!(res.merged);
        assert!(res.fast_forward);
        assert!(!res.already_up_to_date);
        assert_eq!(res.target_branch, "main");
        assert!(res.removed);
        assert!(res.branch_deleted);
        assert!(!wt_ff.exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("ff.txt")).unwrap(),
            "fast-forward\n"
        );
        assert!(!git::ref_exists(&repo_dir, "refs/heads/feat/ff"));

        let wt_div = tmp.path().join("wt-div");
        git_stdout(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/div",
                wt_div.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::write(wt_div.join("div.txt"), "feature\n").unwrap();
        git_stdout(&wt_div, &["add", "div.txt"]).unwrap();
        git_stdout(&wt_div, &["commit", "-m", "add div"]).unwrap();

        fs::write(repo_dir.join("main-only.txt"), "main\n").unwrap();
        git_stdout(&repo_dir, &["add", "main-only.txt"]).unwrap();
        git_stdout(&repo_dir, &["commit", "-m", "main diverge"]).unwrap();

        let (res2, ok2) = merge_in(&wt_div, None, true).unwrap();
        assert!(ok2);
        assert!(res2.merged);
        assert!(!res2.fast_forward);
        assert!(!res2.already_up_to_date);
        assert!(res2.removed);
        assert!(!res2.branch_deleted);
        assert!(!wt_div.exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("div.txt")).unwrap(),
            "feature\n"
        );
        assert!(git::ref_exists(&repo_dir, "refs/heads/feat/div"));
    }

    #[test]
    fn merge_in_aborts_cleanly_on_conflict_without_removing_worktree() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let wt = tmp.path().join("wt-conflict");
        git_stdout(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/conflict",
                wt.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::write(wt.join("README.md"), "from feature\n").unwrap();
        git_stdout(&wt, &["add", "README.md"]).unwrap();
        git_stdout(&wt, &["commit", "-m", "feature edit"]).unwrap();

        fs::write(repo_dir.join("README.md"), "from main\n").unwrap();
        git_stdout(&repo_dir, &["add", "README.md"]).unwrap();
        git_stdout(&repo_dir, &["commit", "-m", "main edit"]).unwrap();

        let err = merge_in(&repo_dir, Some("feat/conflict"), false).unwrap_err();
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::MergeConflict);
        assert!(coded.message.contains("README.md"));
        assert!(wt.exists());
        assert!(!git_ref_active(&repo_dir, "MERGE_HEAD"));
        assert_eq!(
            fs::read_to_string(repo_dir.join("README.md")).unwrap(),
            "from main\n"
        );
    }

    #[test]
    fn merge_in_rejects_main_dirty_locked_detached_wrong_main_branch_and_dirty_main() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let err = merge_in(&repo_dir, None, false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::MainWorktree
        );

        let wt_det = tmp.path().join("wt-det");
        git_stdout(
            &repo_dir,
            &["worktree", "add", "--detach", wt_det.to_str().unwrap()],
        )
        .unwrap();
        let err = merge_in(&repo_dir, Some(wt_det.to_str().unwrap()), false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::DetachedWorktree
        );

        let wt = tmp.path().join("wt-feat");
        git_stdout(
            &repo_dir,
            &["worktree", "add", "-b", "feat/x", wt.to_str().unwrap()],
        )
        .unwrap();
        fs::write(wt.join("dirty.txt"), "uncommitted\n").unwrap();
        let err = merge_in(&repo_dir, Some("feat/x"), false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::DirtyWorktree
        );
        fs::remove_file(wt.join("dirty.txt")).unwrap();

        git_stdout(&repo_dir, &["worktree", "lock", wt.to_str().unwrap()]).unwrap();
        let err = merge_in(&repo_dir, Some("feat/x"), false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::LockedWorktree
        );
        git_stdout(&repo_dir, &["worktree", "unlock", wt.to_str().unwrap()]).unwrap();

        fs::write(repo_dir.join("README.md"), "dirty main\n").unwrap();
        let err = merge_in(&repo_dir, Some("feat/x"), false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::DirtyMainWorktree
        );
        git_stdout(&repo_dir, &["checkout", "--", "README.md"]).unwrap();

        git_stdout(&repo_dir, &["checkout", "-b", "other"]).unwrap();
        let err = merge_in(&repo_dir, Some("feat/x"), false).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::MainNotCheckedOut
        );
    }
}
