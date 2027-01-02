use crate::cli::{Worktree, WorktreeHook};
use anyhow::Result;
use bb_core::worktree::{
    add, conflicts, current_dir, hook, include, list, merge, open, remove, resolve_repo, status,
    target,
};
use serde_json::{Value, json};
use std::path::Path;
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
            json!(open::run(
                target.as_deref(),
                app.map(Into::into),
                json_output
            )?),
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
            let (res, ok) = remove::remove_target(path, *force, *delete_branch)?;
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
