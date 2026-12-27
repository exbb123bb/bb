use super::{
    RepoContext, SKIP_HOOK_ENV, current_dir, git_cmd, git_output, git_stdout, hook, include, list,
    open::OpenResult, resolve_repo, target,
};
use crate::error::{CodedError, ErrorCode};
use crate::git;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AddResult {
    pub path: String,
    pub branch: String,
    pub created: bool,
    pub branch_created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub includes: Option<include::IncludeSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<OpenResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddPlan {
    pub git_args: Vec<String>,
    pub branch_created: bool,
}

fn resolve_branch_refs(main: &Path, branch: &str) -> Result<(bool, Vec<String>)> {
    let local_ref = format!("refs/heads/{branch}");
    let remote_glob = format!("refs/remotes/*/{branch}");
    let raw = git_stdout(
        main,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(symref)",
            &local_ref,
            &remote_glob,
        ],
    )?;
    let mut has_local = false;
    let mut remotes = Vec::new();
    for line in raw.lines() {
        let (full_ref, symref) = line.split_once('\0').unwrap_or((line, ""));
        if full_ref == local_ref {
            has_local = true;
        } else if symref.is_empty()
            && let Some(stripped) = full_ref.strip_prefix("refs/remotes/")
            && let Some((_remote, name)) = stripped.split_once('/')
            && name == branch
            && name != "HEAD"
        {
            remotes.push(stripped.to_owned());
        }
    }
    Ok((has_local, remotes))
}

#[cfg(test)]
fn parse_remote_refs(raw: &str, branch: &str) -> Vec<String> {
    let mut matches = Vec::new();
    for line in raw.lines() {
        let (full_ref, symref) = line.split_once('\0').unwrap_or((line, ""));
        if !symref.is_empty() {
            continue;
        }
        if let Some((_remote, name)) = full_ref.split_once('/')
            && name == branch
            && name != "HEAD"
        {
            matches.push(full_ref.to_owned());
        }
    }
    matches
}

fn resolve_created_worktree(repo: &RepoContext, dest: &Path) -> Option<RepoContext> {
    let canon_dest = fs::canonicalize(dest).ok()?;
    let dot_git = fs::read_to_string(canon_dest.join(".git")).ok()?;
    let raw = dot_git.lines().next()?.strip_prefix("gitdir:")?.trim();
    let git_dir_path = PathBuf::from(raw);
    let abs_git_dir = if git_dir_path.is_absolute() {
        git_dir_path
    } else {
        fs::canonicalize(canon_dest.join(git_dir_path)).ok()?
    };
    let current = canon_dest.to_string_lossy().into_owned();
    let is_main = current == repo.main;
    Some(RepoContext {
        repo: repo.repo.clone(),
        main: repo.main.clone(),
        current,
        git_dir: abs_git_dir.to_string_lossy().into_owned(),
        is_main,
    })
}

/// Pure branch-checkout planning given local ref existence and matching remotes.
pub(crate) fn plan_add(
    branch: &str,
    dest_str: &str,
    base: Option<&str>,
    remote: Option<&str>,
    has_local: bool,
    has_explicit_remote: bool,
    remote_matches: &[String],
) -> Result<AddPlan> {
    if has_local {
        return Ok(AddPlan {
            git_args: vec![
                "worktree".into(),
                "add".into(),
                dest_str.into(),
                branch.into(),
            ],
            branch_created: false,
        });
    }
    if let Some(rem) = remote {
        if !has_explicit_remote {
            return Err(CodedError::err(
                ErrorCode::RemoteBranchNotFound,
                format!("Remote branch '{rem}/{branch}' not found"),
            ));
        }
        return Ok(AddPlan {
            git_args: vec![
                "worktree".into(),
                "add".into(),
                "--track".into(),
                "-b".into(),
                branch.into(),
                dest_str.into(),
                format!("{rem}/{branch}"),
            ],
            branch_created: true,
        });
    }
    if remote_matches.len() > 1 {
        return Err(CodedError::err(
            ErrorCode::AmbiguousRemote,
            format!(
                "Branch '{branch}' exists on multiple remotes ({}); pass --remote <name>",
                remote_matches.join(", ")
            ),
        ));
    }
    if remote_matches.len() == 1 {
        return Ok(AddPlan {
            git_args: vec![
                "worktree".into(),
                "add".into(),
                "--track".into(),
                "-b".into(),
                branch.into(),
                dest_str.into(),
                remote_matches[0].clone(),
            ],
            branch_created: true,
        });
    }
    let mut args = vec![
        "worktree".into(),
        "add".into(),
        "-b".into(),
        branch.into(),
        dest_str.into(),
    ];
    if let Some(start) = base {
        args.push(start.to_owned());
    }
    Ok(AddPlan {
        git_args: args,
        branch_created: true,
    })
}

pub(crate) fn resolve_destination_with(
    cwd: &Path,
    repo_name: &str,
    branch: &str,
    custom_path: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = custom_path {
        return Ok(target::resolve_path(cwd, path));
    }
    let home = home.context("HOME environment variable is not set")?;
    let sanitized = branch.replace('/', "-");
    Ok(home.join(".worktrees").join(repo_name).join(sanitized))
}

pub fn resolve_destination(
    cwd: &Path,
    repo_name: &str,
    branch: &str,
    custom_path: Option<&str>,
) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_destination_with(cwd, repo_name, branch, custom_path, home.as_deref())
}

pub fn run(
    branch: &str,
    base: Option<&str>,
    custom_path: Option<&str>,
    remote: Option<&str>,
    no_include: bool,
) -> Result<(AddResult, bool)> {
    let cwd = current_dir()?;
    let repo = resolve_repo(&cwd)?;
    run_in(&repo, &cwd, branch, base, custom_path, remote, no_include)
}

pub fn run_in(
    repo: &RepoContext,
    cwd: &Path,
    branch: &str,
    base: Option<&str>,
    custom_path: Option<&str>,
    remote: Option<&str>,
    no_include: bool,
) -> Result<(AddResult, bool)> {
    let main_path = Path::new(&repo.main);

    let (check, worktrees, legacy_hook) = std::thread::scope(|s| {
        let h_check = s.spawn(|| git_output(main_path, &["check-ref-format", "--branch", branch]));
        let h_wt = s.spawn(|| list::list_worktrees(repo));
        let h_hook = s.spawn(|| hook::inspect(main_path).is_ok_and(|insp| insp.is_legacy));
        (
            h_check.join().unwrap(),
            h_wt.join().unwrap(),
            h_hook.join().unwrap(),
        )
    });
    if !check?.status.success() {
        return Err(CodedError::err(
            ErrorCode::InvalidBranch,
            format!("'{branch}' is not a valid branch name"),
        ));
    }

    let worktrees = worktrees?;
    if let Some(existing) = worktrees
        .iter()
        .find(|wt| wt.branch.as_deref() == Some(branch) && !wt.prunable)
    {
        return Ok((
            AddResult {
                path: existing.path.clone(),
                branch: branch.to_owned(),
                created: false,
                branch_created: false,
                includes: None,
                include_errors: Vec::new(),
                open: None,
                open_error: None,
            },
            true,
        ));
    }

    let dest = resolve_destination(cwd, &repo.repo, branch, custom_path)?;
    let dest_str = dest.to_string_lossy().into_owned();

    if fs::symlink_metadata(&dest).is_ok() || worktrees.iter().any(|wt| wt.path == dest_str) {
        return Err(CodedError::err(
            ErrorCode::DestinationExists,
            format!("Destination already exists: {dest_str}"),
        ));
    }

    let (has_local, has_explicit_remote, remote_matches) = if let Some(rem) = remote {
        let has_local = git::ref_exists(main_path, &format!("refs/heads/{branch}"));
        let has_explicit =
            !has_local && git::ref_exists(main_path, &format!("refs/remotes/{rem}/{branch}"));
        (has_local, has_explicit, Vec::new())
    } else {
        let (has_local, remote_matches) = resolve_branch_refs(main_path, branch)?;
        (has_local, false, remote_matches)
    };

    let plan = plan_add(
        branch,
        &dest_str,
        base,
        remote,
        has_local,
        has_explicit_remote,
        &remote_matches,
    )?;

    let suppress_legacy_hook = legacy_hook;
    let mut full_args: Vec<&str> = Vec::new();
    if suppress_legacy_hook {
        full_args.extend(["-c", "core.hooksPath=/dev/null"]);
    }
    full_args.extend(plan.git_args.iter().map(String::as_str));

    let out = git_cmd(main_path, &full_args)
        .env(SKIP_HOOK_ENV, "1")
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                "git worktree add failed"
            } else {
                msg
            }
        );
    }

    let new_repo = resolve_created_worktree(repo, &dest).unwrap_or_else(|| {
        resolve_repo(&dest).unwrap_or_else(|_| RepoContext {
            repo: repo.repo.clone(),
            main: repo.main.clone(),
            current: dest_str.clone(),
            git_dir: String::new(),
            is_main: false,
        })
    });
    // A checkout remains usable if local state cannot be initialized yet.
    let _ = crate::store::initialize_worktree(&new_repo.current);
    let mut result = AddResult {
        path: new_repo.current.clone(),
        branch: branch.to_owned(),
        created: true,
        branch_created: plan.branch_created,
        includes: None,
        include_errors: Vec::new(),
        open: None,
        open_error: None,
    };

    if !no_include {
        let (report, inc_ok) = include::execute(&new_repo, false, false)?;
        result.includes = Some(report.summary());
        result.include_errors = report.errors;
        return Ok((result, inc_ok));
    }

    Ok((result, true))
}

#[cfg(test)]
mod tests {
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn plan_add_covers_local_remote_ambiguous_and_new_branch_cases() {
        let local = plan_add("feat", "/wt", None, None, true, false, &[]).unwrap();
        assert!(!local.branch_created);
        assert_eq!(local.git_args, ["worktree", "add", "/wt", "feat"]);

        let explicit = plan_add("feat", "/wt", None, Some("origin"), false, true, &[]).unwrap();
        assert!(explicit.branch_created);
        assert_eq!(
            explicit.git_args,
            [
                "worktree",
                "add",
                "--track",
                "-b",
                "feat",
                "/wt",
                "origin/feat"
            ]
        );

        let missing = plan_add("feat", "/wt", None, Some("origin"), false, false, &[]).unwrap_err();
        assert_eq!(
            missing.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::RemoteBranchNotFound
        );

        let amb = plan_add(
            "feat",
            "/wt",
            None,
            None,
            false,
            false,
            &["origin/feat".into(), "upstream/feat".into()],
        )
        .unwrap_err();
        assert_eq!(
            amb.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::AmbiguousRemote
        );

        let single = plan_add(
            "feat",
            "/wt",
            None,
            None,
            false,
            false,
            &["origin/feat".into()],
        )
        .unwrap();
        assert!(single.branch_created);
        assert_eq!(
            single.git_args,
            [
                "worktree",
                "add",
                "--track",
                "-b",
                "feat",
                "/wt",
                "origin/feat"
            ]
        );

        let fresh = plan_add("feat", "/wt", Some("origin/main"), None, false, false, &[]).unwrap();
        assert!(fresh.branch_created);
        assert_eq!(
            fresh.git_args,
            ["worktree", "add", "-b", "feat", "/wt", "origin/main"]
        );
    }

    #[test]
    fn resolve_destination_with_handles_default_sanitization_custom_paths_and_missing_home() {
        let cwd = Path::new("/work/repo");
        let home = Path::new("/Users/tester");

        assert_eq!(
            resolve_destination_with(cwd, "my-repo", "a/b/c", None, Some(home)).unwrap(),
            PathBuf::from("/Users/tester/.worktrees/my-repo/a-b-c")
        );
        assert_eq!(
            resolve_destination_with(cwd, "my-repo", "feat", Some("../wt-rel/"), Some(home))
                .unwrap(),
            PathBuf::from("/work/repo/../wt-rel")
        );
        assert_eq!(
            resolve_destination_with(cwd, "my-repo", "feat", Some("/abs/wt///"), None).unwrap(),
            PathBuf::from("/abs/wt")
        );

        let err = resolve_destination_with(cwd, "my-repo", "feat", None, None).unwrap_err();
        assert_eq!(err.to_string(), "HOME environment variable is not set");
    }

    #[test]
    fn parse_remote_refs_skips_symrefs_head_and_malformed_and_matches_slashes() {
        let raw = concat!(
            "origin/HEAD\0refs/remotes/origin/main\n",
            "upstream/HEAD\0\n",
            "malformed\0\n",
            "origin/feat/a\0\n",
            "upstream/feat/a\0\n",
            "origin/feat/ab\0\n",
        );

        assert_eq!(
            parse_remote_refs(raw, "feat/a"),
            vec!["origin/feat/a", "upstream/feat/a"]
        );
        assert_eq!(parse_remote_refs(raw, "HEAD"), Vec::<String>::new());
        assert_eq!(parse_remote_refs(raw, "missing"), Vec::<String>::new());
    }

    #[test]
    fn run_in_checks_out_existing_local_branch_without_creating_branch() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        git_stdout(&repo_dir, &["branch", "existing"]).unwrap();

        let repo = resolve_repo(&repo_dir).unwrap();
        let dest = tmp.path().join("wt-existing");
        let (res, ok) = run_in(
            &repo,
            &repo_dir,
            "existing",
            None,
            Some(dest.to_str().unwrap()),
            None,
            true,
        )
        .unwrap();

        assert!(ok);
        assert!(res.created);
        assert!(!res.branch_created);
        assert_eq!(res.branch, "existing");
    }

    #[test]
    fn run_in_auto_tracks_single_remote_branch() {
        let tmp = tempdir().unwrap();
        let remote_dir = tmp.path().join("remote.git");
        fs::create_dir(&remote_dir).unwrap();
        git_stdout(&remote_dir, &["init", "--bare", "-b", "main"]).unwrap();

        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        git_stdout(
            &repo_dir,
            &["remote", "add", "origin", remote_dir.to_str().unwrap()],
        )
        .unwrap();
        git_stdout(
            &repo_dir,
            &["push", "origin", "main:refs/heads/remote-only"],
        )
        .unwrap();
        git_stdout(&repo_dir, &["fetch", "origin"]).unwrap();

        let repo = resolve_repo(&repo_dir).unwrap();
        let dest = tmp.path().join("wt-remote");
        let (res, ok) = run_in(
            &repo,
            &repo_dir,
            "remote-only",
            None,
            Some(dest.to_str().unwrap()),
            None,
            true,
        )
        .unwrap();

        assert!(ok);
        assert!(res.created);
        assert!(res.branch_created);
        let upstream = git_stdout(
            &dest,
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
        )
        .unwrap();
        assert_eq!(upstream.trim(), "origin/remote-only");
    }

    #[test]
    fn run_in_rejects_missing_remote_branch_and_prefers_local_branch() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        git_stdout(&repo_dir, &["branch", "local-wins"]).unwrap();

        let repo = resolve_repo(&repo_dir).unwrap();
        let missing_dest = tmp.path().join("wt-missing");
        let err = run_in(
            &repo,
            &repo_dir,
            "no-such-branch",
            None,
            Some(missing_dest.to_str().unwrap()),
            Some("origin"),
            true,
        )
        .unwrap_err();
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::RemoteBranchNotFound);
        assert_eq!(
            coded.message,
            "Remote branch 'origin/no-such-branch' not found"
        );

        let local_dest = tmp.path().join("wt-local-wins");
        let (res, ok) = run_in(
            &repo,
            &repo_dir,
            "local-wins",
            None,
            Some(local_dest.to_str().unwrap()),
            Some("origin"),
            true,
        )
        .unwrap();
        assert!(ok);
        assert!(res.created);
        assert!(!res.branch_created);
    }

    #[test]
    fn run_in_rejects_dangling_symlink_at_destination() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let dest = tmp.path().join("wt-dangling");
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path().join("nonexistent-target"), &dest).unwrap();

        let repo = resolve_repo(&repo_dir).unwrap();
        let err = run_in(
            &repo,
            &repo_dir,
            "feat",
            None,
            Some(dest.to_str().unwrap()),
            None,
            true,
        )
        .unwrap_err();
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::DestinationExists);
    }

    #[test]
    fn run_in_suppresses_legacy_herdr_hook() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let marker = tmp.path().join("legacy-ran");
        let hook_path = repo_dir.join(".git/hooks/post-checkout");
        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\n# herdr-worktreeinclude\ntouch '{}'\n",
            marker.display()
        );
        fs::write(&hook_path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let repo = resolve_repo(&repo_dir).unwrap();
        let dest = tmp.path().join("wt-legacy");
        let (res, ok) = run_in(
            &repo,
            &repo_dir,
            "feat-legacy",
            None,
            Some(dest.to_str().unwrap()),
            None,
            true,
        )
        .unwrap();

        assert!(ok);
        assert!(res.created);
        assert!(
            !marker.exists(),
            "legacy herdr-worktreeinclude hook must be suppressed during worktree add"
        );
    }
}
