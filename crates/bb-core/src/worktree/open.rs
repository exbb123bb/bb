use super::{current_dir, target};
use crate::domain::OpenApp;
use crate::host::{self, herdr, rex, terminal};
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OpenResult {
    pub repo: String,
    pub path: String,
    pub branch: Option<String>,
    pub app: String,
    pub opened: bool,
    pub message: String,
}

pub fn current_host_app() -> Option<OpenApp> {
    host::current_host_app()
}

pub fn run_shell(path: &Path) -> Result<()> {
    terminal::run_shell(path)
}

pub fn open_in_with<F>(
    cwd: &Path,
    raw_target: Option<&str>,
    app: Option<OpenApp>,
    run_shell_fn: F,
) -> Result<OpenResult>
where
    F: FnOnce(&Path) -> Result<()>,
{
    let resolved = target::resolve_for_open(cwd, raw_target)?;
    let repo = resolved.repo;
    let wt = resolved.worktree;
    target::ensure_not_prunable(&wt)?;

    let branch_label = wt.branch.as_deref().unwrap_or("(detached)");
    match app {
        Some(OpenApp::Rex) => {
            let message = rex::open_worktree(&repo.repo, branch_label, &wt.path)?;
            return Ok(OpenResult {
                repo: repo.repo,
                path: wt.path,
                branch: wt.branch,
                app: "rex".into(),
                opened: true,
                message,
            });
        }
        Some(OpenApp::Herdr) => {
            let message = herdr::open_worktree(&repo.repo, branch_label, &wt.path)?;
            return Ok(OpenResult {
                repo: repo.repo,
                path: wt.path,
                branch: wt.branch,
                app: "herdr".into(),
                opened: true,
                message,
            });
        }
        None => {}
    }

    if herdr::is_inside_herdr() {
        let message = herdr::open_worktree(&repo.repo, branch_label, &wt.path)?;
        return Ok(OpenResult {
            repo: repo.repo,
            path: wt.path,
            branch: wt.branch,
            app: "herdr".into(),
            opened: true,
            message,
        });
    }

    if rex::is_inside_rex() {
        let message = rex::open_worktree(&repo.repo, branch_label, &wt.path)?;
        return Ok(OpenResult {
            repo: repo.repo,
            path: wt.path,
            branch: wt.branch,
            app: "rex".into(),
            opened: true,
            message,
        });
    }

    if let Some(term) = terminal::detect_terminal_app()
        && terminal::try_open_in_terminal(term, &wt.path)
    {
        let message = format!("Opened in {} · {}", term.display_name(), branch_label);
        return Ok(OpenResult {
            repo: repo.repo,
            path: wt.path,
            branch: wt.branch,
            app: term.as_str().into(),
            opened: true,
            message,
        });
    }

    run_shell_fn(Path::new(&wt.path))?;
    let message = format!("Opened shell · {branch_label}");
    Ok(OpenResult {
        repo: repo.repo,
        path: wt.path,
        branch: wt.branch,
        app: "shell".into(),
        opened: true,
        message,
    })
}

pub fn run(target: Option<&str>, app: Option<OpenApp>, json_output: bool) -> Result<OpenResult> {
    let cwd = current_dir()?;
    open_in_with(&cwd, target, app, |path| {
        terminal::run_shell_with_output(path, json_output)
    })
}
