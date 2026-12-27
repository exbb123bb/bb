pub mod add;
mod close;
mod conflicts;
pub mod hook;
pub mod include;
pub mod list;
pub mod merge;
pub mod open;
pub mod remove;
pub mod status;
pub mod target;

use crate::cli::{Worktree, WorktreeHook};
use crate::error::{CodedError, ErrorCode};
use crate::git::GitCmd;
use anyhow::Result;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub const INCLUDE_FILE: &str = ".worktreeinclude";
pub const COPIED_LOG: &str = "worktreeinclude-copied";
pub const TOO_MANY_INCLUDES: usize = 2000;
pub const SKIP_HOOK_ENV: &str = "BB_WORKTREE_SKIP_HOOK";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub repo: String,
    pub main: String,
    pub current: String,
    pub git_dir: String,
    pub is_main: bool,
}

pub(crate) fn git_cmd(cwd: &Path, args: &[&str]) -> Command {
    GitCmd::new(cwd).allow_hooks().args(args).into_command()
}

pub(crate) fn git_output(cwd: &Path, args: &[&str]) -> Result<Output> {
    GitCmd::new(cwd).allow_hooks().args(args).output()
}

pub(crate) fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
    GitCmd::new(cwd).allow_hooks().args(args).stdout()
}

pub(crate) fn git_trimmed(cwd: &Path, args: &[&str]) -> Result<String> {
    GitCmd::new(cwd).allow_hooks().args(args).trimmed()
}

pub fn resolve_repo(dir: &Path) -> Result<RepoContext> {
    let not_repo = || {
        CodedError::err(
            ErrorCode::NotGitRepo,
            format!("Not in a Git repository: {}", dir.display()),
        )
    };
    if !dir.exists() {
        return Err(not_repo());
    }
    if let Some((toplevel, git_dir_path, common_path)) = crate::git::discover_repo_direct(dir)
        && common_path.file_name() == Some(OsStr::new(".git"))
        && let Some(main_path) = common_path.parent()
        && let Some(repo_name) = main_path.file_name()
    {
        let current = toplevel.to_string_lossy().into_owned();
        let main = main_path.to_string_lossy().into_owned();
        let is_main = current == main;
        return Ok(RepoContext {
            repo: repo_name.to_string_lossy().into_owned(),
            main,
            current,
            git_dir: git_dir_path.to_string_lossy().into_owned(),
            is_main,
        });
    }
    let raw = git_stdout(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--absolute-git-dir",
        ],
    )
    .map_err(|_| not_repo())?;
    let mut lines = raw.lines();
    let current = lines.next().ok_or_else(not_repo)?.trim().to_owned();
    let common = lines.next().ok_or_else(not_repo)?.trim().to_owned();
    let git_dir = lines.next().ok_or_else(not_repo)?.trim().to_owned();

    let common_path = Path::new(&common);
    if common_path.file_name() != Some(OsStr::new(".git")) {
        return Err(not_repo());
    }
    let main_path = common_path.parent().ok_or_else(not_repo)?;
    let main = main_path.to_string_lossy().into_owned();
    let repo = main_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(not_repo)?;
    let is_main = current == main;

    Ok(RepoContext {
        repo,
        main,
        current,
        git_dir,
        is_main,
    })
}

pub(crate) fn current_dir() -> Result<PathBuf> {
    Ok(std::env::current_dir()?)
}

pub(crate) fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn dispatch(cmd: &Worktree, json_output: bool) -> Result<(Value, bool)> {
    match cmd {
        Worktree::List { branches } => {
            let cwd = current_dir()?;
            let repo = resolve_repo(&cwd)?;
            Ok((json!(list::run(&repo, *branches)?), true))
        }
        Worktree::Add {
            branch,
            base,
            path,
            remote,
            no_include,
            no_open,
            print_path,
        } => {
            let (mut result, mut ok) = add::run(
                branch,
                base.as_deref(),
                path.as_deref(),
                remote.as_deref(),
                *no_include,
            )?;
            if *print_path && !json_output {
                println!("{}", result.path);
                return Ok((Value::Null, ok));
            }
            if ok && !no_open && result.created {
                match open::run(Some(&result.path), None, json_output) {
                    Ok(opened) => result.open = Some(opened),
                    Err(err) => {
                        result.open_error = Some(err.to_string());
                        ok = false;
                    }
                }
            }
            Ok((json!(result), ok))
        }
        Worktree::Open { target, app } => Ok((
            json!(open::run(target.as_deref(), *app, json_output)?),
            true,
        )),
        Worktree::Merge { path, keep_branch } => {
            let (res, ok) = merge::merge(path.as_deref(), *keep_branch)?;
            Ok((json!(res), ok))
        }
        Worktree::Remove {
            path,
            force,
            delete_branch,
        } => {
            let (res, ok) = remove::remove(path, *force, *delete_branch)?;
            Ok((json!(res), ok))
        }
        Worktree::Prune => Ok((json!(remove::prune()?), true)),
        Worktree::Status => Ok((json!(status::run()?), true)),
        Worktree::Conflicts { target } => Ok((json!(conflicts::run(target.as_deref())?), true)),
        Worktree::Include {
            path,
            dry_run,
            allow_large,
        } => {
            let target_dir = match path {
                Some(p) => target::resolve_path(&current_dir()?, p),
                None => current_dir()?,
            };
            let repo = resolve_repo(&target_dir)?;
            let (report, ok) = include::execute(&repo, *dry_run, *allow_large)?;
            Ok((json!(report), ok))
        }
        Worktree::Hook(hook_cmd) => {
            let cwd = current_dir()?;
            let repo = resolve_repo(&cwd)?;
            let main_path = Path::new(&repo.main);
            let result = match hook_cmd {
                WorktreeHook::Install => hook::install(main_path)?,
                WorktreeHook::Enable => hook::enable(main_path)?,
                WorktreeHook::Disable => hook::disable(main_path)?,
            };
            Ok((json!(result), true))
        }
    }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::git_stdout;
    use std::fs;
    use std::path::Path;

    pub(crate) fn init_empty_git_repo(dir: &Path) {
        git_stdout(dir, &["init", "-b", "main"]).expect("git init");
    }

    pub(crate) fn init_git_repo(dir: &Path) {
        init_empty_git_repo(dir);
        fs::write(dir.join("README.md"), "hello\n").expect("write README");
        git_stdout(dir, &["add", "README.md"]).expect("git add");
        git_stdout(dir, &["commit", "-m", "initial"]).expect("git commit");
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::init_git_repo;
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn normalize_path_handles_slashes_and_empty() {
        assert_eq!(normalize_path("/a/b///"), "/a/b");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("///"), "/");
        assert_eq!(normalize_path("a/b/"), "a/b");
        assert_eq!(normalize_path(""), "");
    }

    #[test]
    fn resolve_repo_rejects_nonexistent_non_git_and_bare_dirs() {
        let tmp = tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let err = resolve_repo(&missing).unwrap_err();
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::NotGitRepo);
        assert!(coded.message.contains("Not in a Git repository:"));

        let err = resolve_repo(tmp.path()).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::NotGitRepo
        );

        let bare = tmp.path().join("bare.git");
        std::fs::create_dir(&bare).unwrap();
        git_stdout(&bare, &["init", "--bare"]).unwrap();
        let err = resolve_repo(&bare).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::NotGitRepo
        );

        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_git_repo(&repo);
        let ctx = resolve_repo(&repo).unwrap();
        assert!(ctx.is_main);
        assert_eq!(ctx.repo, "repo");
    }
}
