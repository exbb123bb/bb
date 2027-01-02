use super::*;

fn complete(repo: &Repo, words: &[&str]) -> Vec<String> {
    stdout(
        repo.command(BB)
            .env("BB_COMPLETE", "bash")
            .env("_CLAP_COMPLETE_INDEX", words.len().to_string())
            .args(["--", "bb"])
            .args(words),
    )
    .lines()
    .map(String::from)
    .collect()
}

#[test]
fn completes_worktree_commands_aliases_and_options() {
    let repo = Repo::new("app");
    for (words, expected) in [
        (&["wt", "op"][..], "open"),
        (&["worktree", "rm"], "rm"),
        (&["wt", "hook", "en"], "enable"),
        (&["wt", "rm", "--del"], "--delete-branch"),
        (&["wt", "open", "--app", "he"], "herdr"),
    ] {
        assert_eq!(complete(&repo, words), [expected], "{words:?}");
    }
}

#[test]
fn completes_only_applicable_worktree_targets_without_initializing_them() {
    let repo = fixture("app");
    let linked = repo.dir().join("linked checkout");
    repo.git(["worktree", "add", "-b", "feat/live", path_str(&linked)]);
    repo.git(["branch", "feat/idle"]);
    for command in ["open", "conflicts", "merge", "remove", "rm"] {
        assert_eq!(complete(&repo, &["wt", command, "feat/"]), ["feat/live"]);
    }
    assert_eq!(complete(&repo, &["wt", "open", "ma"]), ["main"]);
    assert!(complete(&repo, &["wt", "rm", "ma"]).is_empty());
    assert_eq!(
        complete(&repo, &["wt", "rm", "--force", path_str(repo.dir())]),
        [path_str(&linked)]
    );
    assert!(!linked.join(".bb").exists());
    assert!(!repo.path.join(".bb").exists());
}

#[test]
fn add_completes_available_branches_and_option_values() {
    let repo = fixture("app");
    repo.git(["branch", "feat/local"]);
    repo.git(["remote", "add", "origin", "."]);
    repo.git(["update-ref", "refs/remotes/origin/feat/remote", "HEAD"]);
    let mut branches = complete(&repo, &["wt", "add", "feat/"]);
    branches.sort();
    assert_eq!(branches, ["feat/local", "feat/remote"]);
    assert_eq!(
        complete(&repo, &["wt", "add", "new", "--base", "ori"]),
        ["origin/feat/remote"]
    );
    assert_eq!(
        complete(&repo, &["wt", "add", "--remote", "ori"]),
        ["origin"]
    );
    fs::create_dir(repo.path.join("dest")).unwrap();
    assert_eq!(
        complete(&repo, &["wt", "add", "new", "--path", "de"]),
        ["dest/"]
    );
    assert_eq!(complete(&repo, &["wt", "include", "de"]), ["dest/"]);
}
