use super::{current_dir, git_trimmed, hook, include, resolve_repo};
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IncludeStatus {
    pub exists: bool,
    pub matched: usize,
    pub copied: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorktreeStatus {
    pub repo: String,
    pub main: String,
    pub current: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub is_main: bool,
    pub hook: hook::HookStatus,
    pub includes: IncludeStatus,
}

pub fn status_in(dir: &Path) -> Result<WorktreeStatus> {
    let repo = resolve_repo(dir)?;
    let main_path = Path::new(&repo.main);

    let (branch_head, hook_insp, listed) = std::thread::scope(|s| {
        let h_hook = s.spawn(|| hook::inspect(main_path));
        let h_inc = s.spawn(|| include::list_includes(main_path));
        let bh = crate::git::branch_and_head(&repo.current).ok();
        (bh, h_hook.join().unwrap(), h_inc.join().unwrap())
    });

    let (branch, head) = match branch_head {
        Some((b, h)) => ((b != "HEAD").then_some(b), h),
        None => {
            let cur_path = Path::new(&repo.current);
            let branch = git_trimmed(cur_path, &["branch", "--show-current"])
                .ok()
                .filter(|b| !b.is_empty());
            let head = git_trimmed(cur_path, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
            (branch, head)
        }
    };

    let hook_insp = hook_insp?;
    let (exists, matched) = match listed? {
        Some(files) => (true, files.len()),
        None => (false, 0),
    };
    let copied = include::read_copied_log(Path::new(&repo.git_dir));

    Ok(WorktreeStatus {
        repo: repo.repo,
        main: repo.main,
        current: repo.current,
        branch,
        head,
        is_main: repo.is_main,
        hook: hook_insp.status,
        includes: IncludeStatus {
            exists,
            matched,
            copied,
        },
    })
}

pub fn run() -> Result<WorktreeStatus> {
    let cwd = current_dir()?;
    status_in(&cwd)
}

#[cfg(test)]
mod tests {
    use super::super::git_stdout;
    use super::super::test_helpers::{init_empty_git_repo, init_git_repo};
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn status_in_reports_main_and_linked_worktree() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("my-repo");
        std::fs::create_dir(&repo_dir).unwrap();
        init_git_repo(&repo_dir);

        let st = status_in(&repo_dir).unwrap();
        assert_eq!(st.repo, "my-repo");
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert!(st.head.as_deref().is_some_and(|h| h.len() == 40));
        assert!(st.is_main);
        assert!(!st.includes.exists);
        assert_eq!(st.includes.matched, 0);
        assert!(st.includes.copied.is_empty());

        let wt_dir = tmp.path().join("wt-feat");
        git_stdout(
            &repo_dir,
            &["worktree", "add", "-b", "feat", wt_dir.to_str().unwrap()],
        )
        .unwrap();

        let wt_st = status_in(&wt_dir).unwrap();
        assert_eq!(wt_st.branch.as_deref(), Some("feat"));
        assert!(!wt_st.is_main);
    }

    #[test]
    fn status_in_reports_detached_and_unborn_head() {
        let tmp = tempdir().unwrap();
        let det = tmp.path().join("det");
        std::fs::create_dir(&det).unwrap();
        init_git_repo(&det);
        git_stdout(&det, &["checkout", "--detach", "HEAD"]).unwrap();

        let st = status_in(&det).unwrap();
        assert_eq!(st.branch, None);
        assert!(st.head.as_deref().is_some_and(|h| h.len() == 40));

        let unborn = tmp.path().join("unborn");
        std::fs::create_dir(&unborn).unwrap();
        init_empty_git_repo(&unborn);

        let st = status_in(&unborn).unwrap();
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(st.head, None);
        assert!(!st.includes.exists);
    }
}
