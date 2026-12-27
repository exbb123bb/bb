use super::{RepoContext, list::WorktreeInfo};
use crate::host::{herdr, rex};
use anyhow::Result;
use std::path::Path;

pub(super) enum WorktreeTab {
    Herdr(String),
    Rex { session: String, window: String },
}

impl WorktreeTab {
    pub(super) fn find(repo: &RepoContext, wt: &WorktreeInfo) -> Result<Vec<Self>> {
        // Never issue live IPC calls to the developer's active Rex/Herdr session
        // when running Rust unit tests.
        if cfg!(test) {
            return Ok(Vec::new());
        }
        if herdr::is_inside_herdr() {
            return Ok(herdr::find_worktree_spaces(Path::new(&wt.path))?
                .into_iter()
                .map(Self::Herdr)
                .collect());
        }
        if !rex::is_inside_rex() {
            return Ok(Vec::new());
        }
        Ok(rex::find_worktree_tabs(
            &repo.repo,
            wt.branch.as_deref(),
            wt.head.as_deref(),
            Path::new(&wt.path),
        )?
        .into_iter()
        .map(|(session, window)| Self::Rex { session, window })
        .collect())
    }

    pub(super) fn close(self) -> Result<()> {
        match self {
            Self::Herdr(id) => herdr::close_space(&id),
            Self::Rex { session, window } => rex::close_window(&session, &window),
        }
    }
}
