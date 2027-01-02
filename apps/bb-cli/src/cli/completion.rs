use bb_core::worktree::{current_dir, list, resolve_repo};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};

pub fn targets(eligible: fn(&list::WorktreeInfo) -> bool) -> ArgValueCandidates {
    ArgValueCandidates::new(move || {
        let worktrees = current_dir()
            .and_then(|cwd| resolve_repo(&cwd))
            .and_then(|repo| list::list_worktrees(&repo))
            .unwrap_or_default();
        worktrees
            .into_iter()
            .filter(|wt| !wt.prunable && eligible(wt))
            .flat_map(|wt| wt.branch.into_iter().chain([wt.path]))
            .filter(|value| !value.contains(char::is_control))
            .map(CompletionCandidate::new)
            .collect()
    })
}

pub fn branches() -> ArgValueCandidates {
    ArgValueCandidates::new(|| {
        let (worktrees, available) = current_dir()
            .and_then(|cwd| resolve_repo(&cwd))
            .and_then(|repo| list::list_worktrees_and_branches(&repo))
            .unwrap_or_default();
        // `add` also finds existing checkouts by branch.
        worktrees
            .into_iter()
            .filter(|wt| !wt.prunable)
            .filter_map(|wt| wt.branch)
            .chain(available.into_iter().map(|branch| branch.name))
            .map(CompletionCandidate::new)
            .collect()
    })
}

pub fn base_refs() -> ArgValueCandidates {
    git_values(&[
        "for-each-ref",
        "--format=%(refname:short)",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ])
}

pub fn remotes() -> ArgValueCandidates {
    git_values(&["remote"])
}

fn git_values(args: &'static [&'static str]) -> ArgValueCandidates {
    ArgValueCandidates::new(move || {
        bb_core::git::GitCmd::new(".")
            .args(args)
            .stdout()
            .unwrap_or_default()
            .lines()
            .map(CompletionCandidate::new)
            .collect()
    })
}
