mod completion;
mod conflicts;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use serde_json::{Value, json};

use crate::common::{BB, Repo, output, parse, stdout, write};

fn fixture(name: &str) -> Repo {
    let repo = Repo::new(name);
    repo.write("README.md", "# demo\n");
    repo.git(["add", "README.md"]);
    repo.git(["commit", "-m", "initial"]);
    repo
}

fn git_at(repo: &Repo, cwd: &Path, args: &[&str]) -> String {
    stdout(repo.command("git").current_dir(cwd).args(args))
}

fn wt_at(repo: &Repo, cwd: &Path, args: &[&str]) -> Value {
    parse(&stdout(
        repo.command(BB)
            .current_dir(cwd)
            .args(["--json", "worktree"])
            .args(args),
    ))
}

fn path_str(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn exists(path: impl AsRef<Path>) -> bool {
    path.as_ref().symlink_metadata().is_ok()
}

#[test]
fn list_distinguishes_checked_out_branches_detached_and_prunable_worktrees() {
    let repo = fixture("app");
    let bare = repo.dir().join("origin.git");
    repo.git(["init", "--bare", "-b", "main", path_str(&bare)]);
    repo.git(["remote", "add", "origin", path_str(&bare)]);
    repo.git(["push", "-u", "origin", "main"]);
    repo.git(["branch", "local-only"]);
    repo.git(["checkout", "-b", "remote-only"]);
    repo.git(["push", "origin", "remote-only"]);
    repo.git(["checkout", "main"]);
    repo.git(["branch", "-D", "remote-only"]);

    let detached = repo.dir().join("wt-detached");
    repo.git(["worktree", "add", "--detach", path_str(&detached)]);
    repo.git(["worktree", "lock", path_str(&detached)]);
    let stale = repo.dir().join("wt-stale");
    repo.git(["worktree", "add", "-b", "stale-b", path_str(&stale)]);
    fs::remove_dir_all(&stale).unwrap();

    let nested = detached.join("sub/dir");
    fs::create_dir_all(&nested).unwrap();
    let plain = wt_at(&repo, &nested, &["list"]);
    assert!(plain.get("branches").is_none());
    assert_eq!(plain["worktrees"].as_array().unwrap().len(), 3);
    let list = wt_at(&repo, &nested, &["list", "--branches"]);
    assert_eq!(list["repo"], "app");
    assert_eq!(list["main"], path_str(&repo.path));
    assert_eq!(list["current"], path_str(&detached));
    let worktrees = list["worktrees"].as_array().unwrap();
    let at = |path: &Path| {
        worktrees
            .iter()
            .find(|tree| tree["path"] == path_str(path))
            .unwrap()
    };
    assert_eq!(at(&repo.path)["main"], true);
    assert_eq!(at(&repo.path)["branch"], "main");
    assert_eq!(at(&detached)["current"], true);
    assert_eq!(at(&detached)["branch"], Value::Null);
    assert_eq!(at(&detached)["locked"], true);
    assert_eq!(at(&stale)["prunable"], true);
    let branches: Vec<_> = list["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| json!([branch["name"], branch["kind"], branch["ref"]]))
        .collect();
    assert_eq!(
        json!(branches),
        json!([
            ["local-only", "local", null],
            ["remote-only", "remote", "origin/remote-only"]
        ])
    );
    assert!(!repo.settings.exists());
}

#[test]
fn add_uses_main_by_default_and_respects_base_path_and_print_path() {
    let repo = fixture("dotfiles");
    let first = repo.bb(["worktree", "add", "--no-open", "feat/auth"]);
    let path = repo.home.join(".worktrees/dotfiles/feat-auth");
    assert_eq!(first["path"], path_str(&path));
    assert_eq!(first["branch"], "feat/auth");
    assert_eq!(first["created"], true);
    assert_eq!(first["branch_created"], true);

    let main_head = repo.git(["rev-parse", "HEAD"]);
    write(path.join("auth.txt"), "auth\n");
    git_at(&repo, &path, &["add", "auth.txt"]);
    git_at(&repo, &path, &["commit", "-m", "auth commit"]);
    let other = wt_at(&repo, &path, &["add", "--no-open", "feat/other"]);
    assert_eq!(
        git_at(
            &repo,
            Path::new(other["path"].as_str().unwrap()),
            &["rev-parse", "HEAD"]
        ),
        main_head
    );
    let again = repo.bb(["worktree", "add", "--no-open", "feat/auth"]);
    assert_eq!(again["path"], path_str(&path));
    assert_eq!(again["created"], false);
    assert_eq!(again["branch_created"], false);

    repo.executable("herdr-app", "#!/bin/sh\necho called > \"$HOME/open.log\"\n");
    let printed = stdout(repo.command(BB).env("HC_TERMINAL_ID", "caller").args([
        "worktree",
        "add",
        "feat/printed",
        "--print-path",
    ]));
    assert_eq!(
        printed.trim_end(),
        path_str(&repo.home.join(".worktrees/dotfiles/feat-printed"))
    );
    assert!(!repo.home.join("open.log").exists());

    assert_eq!(
        repo.fail(["worktree", "add", "--no-open", "feat-auth"]).1["code"],
        "destination_exists"
    );
    let custom = repo.dir().join("custom-wt");
    let based = repo.bb([
        "worktree",
        "add",
        "--no-open",
        "feat/based",
        "--base",
        "feat/auth",
        "--path",
        path_str(&custom),
    ]);
    assert_eq!(based["path"], path_str(&custom));
    assert_eq!(
        git_at(&repo, &custom, &["rev-parse", "HEAD"]),
        git_at(&repo, &path, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        repo.fail(["worktree", "add", "--no-open", "bad..name"]).1["code"],
        "invalid_branch"
    );
}

#[test]
fn matching_remote_branches_require_an_explicit_remote_when_ambiguous() {
    let repo = fixture("multi");
    for remote in ["origin", "upstream"] {
        let bare = repo.dir().join(format!("{remote}.git"));
        repo.git(["init", "--bare", "-b", "main", path_str(&bare)]);
        repo.git(["remote", "add", remote, path_str(&bare)]);
        repo.git(["push", remote, "main"]);
    }
    repo.git(["checkout", "-b", "shared"]);
    repo.write("shared.txt", "v1\n");
    repo.git(["add", "shared.txt"]);
    repo.git(["commit", "-m", "shared"]);
    repo.git(["push", "origin", "shared"]);
    repo.git(["push", "upstream", "shared"]);
    repo.git(["checkout", "main"]);
    repo.git(["branch", "-D", "shared"]);
    assert_eq!(
        repo.fail(["worktree", "add", "--no-open", "shared"]).1["code"],
        "ambiguous_remote"
    );
    let resolved = repo.bb([
        "worktree",
        "add",
        "--no-open",
        "shared",
        "--remote",
        "upstream",
    ]);
    assert_eq!(resolved["created"], true);
    assert_eq!(
        git_at(
            &repo,
            Path::new(resolved["path"].as_str().unwrap()),
            &["rev-parse", "--abbrev-ref", "@{upstream}"]
        )
        .trim(),
        "upstream/shared"
    );
}

#[test]
fn remove_branch_glob_reports_successes_and_failures() {
    let repo = fixture("rm-glob");
    let clean = repo.bb(["wt", "add", "--no-open", "learn-one"]);
    let dirty = repo.bb(["wt", "add", "--no-open", "learn-two"]);
    let other = repo.bb(["wt", "add", "--no-open", "other"]);
    let clean_path = Path::new(clean["path"].as_str().unwrap());
    let dirty_path = Path::new(dirty["path"].as_str().unwrap());
    write(dirty_path.join("untracked.txt"), "dirty\n");

    let (_, report) = repo.fail(["wt", "remove", "learn*"]);
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .any(|r| r["branch"] == "learn-one" && r["removed"] == true)
    );
    assert!(
        results
            .iter()
            .any(|r| r["branch"] == "learn-two" && r["code"] == "dirty_worktree")
    );
    assert!(!clean_path.exists());
    assert!(dirty_path.exists());
    assert!(Path::new(other["path"].as_str().unwrap()).exists());
    assert!(repo.path.exists());
    assert_eq!(
        repo.git(["branch", "--list", "learn-one"]).trim(),
        "learn-one"
    );

    let report = repo.bb(["wt", "rm", "learn*", "--force", "--delete-branch"]);
    assert_eq!(report["results"][0]["branch_deleted"], true);
    assert!(!dirty_path.exists());
    assert_eq!(
        repo.fail(["wt", "remove", "learn*"]).1["code"],
        "not_a_worktree"
    );
}

#[test]
fn remove_guards_main_dirty_locked_unmerged_and_prunable_worktrees() {
    let repo = fixture("rm-app");
    assert_eq!(
        repo.fail(["worktree", "remove", path_str(&repo.path)]).1["code"],
        "main_worktree"
    );
    let added = repo.bb(["worktree", "add", "--no-open", "feat/dirty"]);
    let dirty = Path::new(added["path"].as_str().unwrap());
    write(dirty.join("untracked.txt"), "dirty\n");
    assert_eq!(
        repo.fail(["worktree", "remove", "feat/dirty"]).1["code"],
        "dirty_worktree"
    );
    assert!(dirty.exists());
    let forced = repo.bb([
        "worktree",
        "remove",
        "feat/dirty",
        "--force",
        "--delete-branch",
    ]);
    assert_eq!(forced["removed"], true);
    assert_eq!(forced["branch_deleted"], true);
    assert!(!dirty.exists());

    let locked = repo.bb(["worktree", "add", "--no-open", "feat/locked"]);
    let path = locked["path"].as_str().unwrap();
    repo.git(["worktree", "lock", path]);
    assert_eq!(
        repo.fail(["worktree", "remove", path, "--force"]).1["code"],
        "locked_worktree"
    );
    repo.git(["worktree", "unlock", path]);
    repo.bb(["worktree", "remove", path]);

    let added = repo.bb(["worktree", "add", "--no-open", "feat/unmerged"]);
    let unmerged = Path::new(added["path"].as_str().unwrap());
    write(unmerged.join("new.txt"), "unmerged\n");
    git_at(&repo, unmerged, &["add", "new.txt"]);
    git_at(&repo, unmerged, &["commit", "-m", "unmerged"]);
    let (_, partial) = repo.fail(["worktree", "remove", path_str(unmerged), "--delete-branch"]);
    assert_eq!(partial["removed"], true);
    assert_eq!(partial["branch_deleted"], false);
    assert!(partial["branch_delete_error"].is_string());
    assert!(!unmerged.exists());

    let stale = repo.dir().join("stale-wt");
    repo.git(["worktree", "add", "-b", "stale-only", path_str(&stale)]);
    fs::remove_dir_all(&stale).unwrap();
    assert_eq!(
        repo.fail(["worktree", "remove", path_str(&stale)]).1["code"],
        "prunable_worktree"
    );
    let pruned = repo.bb(["worktree", "prune"]);
    assert_eq!(pruned["pruned"].as_array().unwrap().len(), 1);
    assert_eq!(pruned["pruned"][0]["path"], path_str(&stale));
}

#[test]
fn include_preserves_existing_entries_and_retries_blocked_copies() {
    let repo = fixture("inc-app");
    repo.write(".gitignore", "*.local\n/.claude/\nspace dir/\n*.ignored\n");
    repo.write(
        ".worktreeinclude",
        "*.local\n/.claude/\nspace dir/\ntracked.txt\n!keep-out.local\n",
    );
    repo.write("tracked.txt", "COMMITTED\n");
    repo.git(["add", ".gitignore", ".worktreeinclude", "tracked.txt"]);
    repo.git(["commit", "-m", "add includes"]);
    repo.write("tracked.txt", "DIRTY_MAIN\n");
    repo.write(".env.local", "ENV=1\n");
    repo.write("keep-out.local", "NEGATED\n");
    repo.write("skip.ignored", "NO\n");
    repo.write(".claude/agents/a.md", "AGENT\n");
    symlink("agents", repo.path.join(".claude/agent-link")).unwrap();
    symlink("missing", repo.path.join(".claude/dangling")).unwrap();
    repo.write("space dir/my file.local", "SPACE\n");
    repo.git([
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        path_str(&repo.path.join(".claude/nested")),
        "-b",
        "nested-b",
    ]);

    let wt = repo.dir().join("wt-inc");
    repo.git([
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        path_str(&wt),
        "-b",
        "feat/inc",
    ]);
    write(wt.join(".env.local"), "EXISTING\n");
    write(wt.join(".claude"), "blocker");
    let outside = repo.dir().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, wt.join("space dir")).unwrap();

    let (_, first) = repo.fail(["worktree", "include", path_str(&wt)]);
    assert_eq!(
        fs::read_to_string(wt.join(".env.local")).unwrap(),
        "EXISTING\n"
    );
    assert!(!outside.join("my file.local").exists());
    for text in ["escapes worktree", ".claude"] {
        assert!(
            first["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error.as_str().unwrap().contains(text))
        );
    }
    fs::remove_file(wt.join(".claude")).unwrap();
    fs::remove_file(wt.join("space dir")).unwrap();
    wt_at(&repo, &wt, &["include"]);
    assert_eq!(
        fs::read_to_string(wt.join(".claude/agents/a.md")).unwrap(),
        "AGENT\n"
    );
    assert_eq!(
        fs::read_link(wt.join(".claude/agent-link")).unwrap(),
        Path::new("agents")
    );
    assert_eq!(
        fs::read_link(wt.join(".claude/dangling")).unwrap(),
        Path::new("missing")
    );
    assert!(!exists(wt.join(".claude/nested")));
    assert_eq!(
        fs::read_to_string(wt.join("space dir/my file.local")).unwrap(),
        "SPACE\n"
    );
    assert!(!exists(wt.join("keep-out.local")));
    assert_eq!(
        fs::read_to_string(wt.join("tracked.txt")).unwrap(),
        "COMMITTED\n"
    );
    let status = wt_at(&repo, &wt, &["status"]);
    assert_eq!(status["includes"]["exists"], true);
    assert!(
        status["includes"]["copied"]
            .as_array()
            .unwrap()
            .contains(&json!(".claude/agents/a.md"))
    );
}

#[test]
fn include_requires_confirmation_above_two_thousand_matches() {
    let repo = fixture("bulk-app");
    repo.write(".gitignore", "bulk/\n");
    repo.write(".worktreeinclude", "bulk/*\n");
    repo.git(["add", ".gitignore", ".worktreeinclude"]);
    repo.git(["commit", "-m", "bulk"]);
    fs::create_dir(repo.path.join("bulk")).unwrap();
    for i in 0..2001 {
        fs::File::create(repo.path.join(format!("bulk/f{i}"))).unwrap();
    }
    let wt = repo.dir().join("wt-bulk");
    repo.git(["worktree", "add", path_str(&wt), "-b", "feat/bulk"]);
    let dry = wt_at(&repo, &wt, &["include", "--dry-run"]);
    assert_eq!(dry["matched"], 2001);
    assert_eq!(dry["requires_confirmation"], true);
    let guarded = wt_at(&repo, &wt, &["include"]);
    assert_eq!(guarded["requires_confirmation"], true);
    assert_eq!(guarded["copied"], json!([]));
    assert!(!wt.join("bulk/f0").exists());
    let allowed = wt_at(&repo, &wt, &["include", "--allow-large"]);
    assert_eq!(allowed["requires_confirmation"], false);
    assert_eq!(allowed["copied"].as_array().unwrap().len(), 2001);
    assert!(wt.join("bulk/f0").exists());
}

#[test]
fn managed_hook_upgrades_disables_enables_and_preserves_third_party_hooks() {
    let repo = fixture("hook-app");
    repo.write(".gitignore", "*.local\n");
    repo.write(".worktreeinclude", "*.local\n");
    repo.git(["add", ".gitignore", ".worktreeinclude"]);
    repo.git(["commit", "-m", "init"]);
    repo.write(".env.local", "HOOK=1\n");
    let hook = repo.path.join(".git/hooks/post-checkout");
    write(&hook, "#!/bin/sh\n# herdr-worktreeinclude v2\nexit 0\n");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let before = repo.bb(["worktree", "status"]);
    assert_eq!(before["hook"]["state"], "on");
    assert_eq!(before["hook"]["needs_update"], true);
    let hook_cmd = |operation| repo.bb(["worktree", "hook", operation]);
    let upgraded = hook_cmd("install");
    assert_eq!(upgraded["action"], "updated");
    assert_eq!(upgraded["state"], "on");
    let direct = repo.dir().join("wt-direct");
    repo.git(["worktree", "add", path_str(&direct), "-b", "feat/direct"]);
    assert_eq!(
        fs::read_to_string(direct.join(".env.local")).unwrap(),
        "HOOK=1\n"
    );
    let no_include = repo.bb([
        "worktree",
        "add",
        "--no-open",
        "feat/no-inc",
        "--no-include",
    ]);
    assert!(
        !Path::new(no_include["path"].as_str().unwrap())
            .join(".env.local")
            .exists()
    );

    assert_eq!(hook_cmd("disable")["state"], "off");
    assert!(!hook.exists());
    assert_eq!(hook_cmd("install")["action"], "skipped");
    assert!(!hook.exists());
    let enabled = hook_cmd("enable");
    assert_eq!(enabled["action"], "installed");
    assert_eq!(enabled["state"], "on");
    assert!(hook.exists());
    let third_party = "#!/bin/sh\necho custom\n";
    write(&hook, third_party);
    let other = hook_cmd("install");
    assert_eq!(other["state"], "other");
    assert_eq!(other["action"], "skipped");
    assert_eq!(fs::read_to_string(&hook).unwrap(), third_party);
    fs::remove_file(&hook).unwrap();
    let managed = repo.dir().join("managed-hooks");
    fs::create_dir(&managed).unwrap();
    repo.git(["config", "core.hooksPath", path_str(&managed)]);
    let install = hook_cmd("install");
    assert_eq!(install["state"], "managed");
    assert_eq!(install["action"], "skipped");
    assert!(fs::read_dir(managed).unwrap().next().is_none());
}

#[test]
fn remove_reports_tab_close_error_without_failing_checkout_removal() {
    let repo = fixture("rm-extra");
    repo.executable(
        "herdr-app",
        r#"#!/bin/sh
while [ "$1" = "--autostart=false" ]; do shift; done
if [ "$1" = "ls" ]; then
  printf '{"spaces":[{"id":"sp-1","machine":null,"folder":"%s"}]}\n' "$FAKE_TARGET"
  exit 0
fi
echo "tab close boom" >&2
exit 1
"#,
    );
    let wt = repo.dir().join("wt-close-err");
    repo.git(["worktree", "add", "-b", "feat/close-err", path_str(&wt)]);
    let removed = parse(&stdout(
        repo.command(BB)
            .env("HC_TERMINAL_ID", "caller")
            .env("FAKE_TARGET", &wt)
            .args(["--json", "worktree", "remove", path_str(&wt)]),
    ));
    assert_eq!(removed["removed"], true);
    assert!(
        removed["tab_close_error"]
            .as_str()
            .unwrap()
            .contains("tab close boom")
    );
    assert!(!wt.exists());
    assert_eq!(
        repo.fail(["worktree", "remove", "does-not-exist"]).1["code"],
        "not_a_worktree"
    );

    let non_git = repo.dir().join("not-a-repo");
    fs::create_dir(&non_git).unwrap();
    let result = output(
        repo.command(BB)
            .current_dir(non_git)
            .args(["--json", "worktree", "remove", "anything"]),
    );
    assert!(!result.status.success());
    assert_eq!(
        parse(&String::from_utf8(result.stdout).unwrap())["code"],
        "not_git_repo"
    );
}

#[test]
fn include_skips_main_checkout_and_unignored_untracked_files() {
    let repo = fixture("inc-extra");
    repo.write(".gitignore", "*.ignored\n");
    repo.write(".worktreeinclude", "*.ignored\nuntracked.txt\n");
    repo.git(["add", ".gitignore", ".worktreeinclude"]);
    repo.git(["commit", "-m", "setup"]);
    repo.write("keep.ignored", "IGNORED\n");
    repo.write(".bb/state.ignored", "PRIVATE");
    repo.write("untracked.txt", "UNTRACKED\n");
    assert_eq!(repo.bb(["worktree", "include"])["copied"], json!([]));
    let wt = repo.dir().join("wt-inc-extra");
    repo.git([
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        path_str(&wt),
        "-b",
        "feat/inc-extra",
    ]);
    wt_at(&repo, &wt, &["include"]);
    assert_eq!(
        fs::read_to_string(wt.join("keep.ignored")).unwrap(),
        "IGNORED\n"
    );
    assert!(!wt.join("untracked.txt").exists());
    assert!(!wt.join(".bb/state.ignored").exists());
}

#[test]
fn managed_hook_ignores_branch_switches_and_disable_preserves_third_party_hooks() {
    let repo = fixture("hook-extra");
    repo.write(".gitignore", "*.local\n");
    repo.write(".worktreeinclude", "*.local\n");
    repo.git(["add", ".gitignore", ".worktreeinclude"]);
    repo.git(["commit", "-m", "init"]);
    repo.write(".env.local", "HOOK=1\n");
    repo.bb(["worktree", "hook", "install"]);
    repo.git(["checkout", "-b", "normal-switch"]);
    assert_eq!(
        fs::read_to_string(repo.path.join(".env.local")).unwrap(),
        "HOOK=1\n"
    );
    let hook = repo.path.join(".git/hooks/post-checkout");
    let third_party = "#!/bin/sh\necho third-party\n";
    write(&hook, third_party);
    repo.bb(["worktree", "hook", "disable"]);
    assert_eq!(fs::read_to_string(hook).unwrap(), third_party);
}

#[test]
fn open_uses_shell_in_target_checkout_when_terminal_launch_fails() {
    let repo = fixture("open-fallback");
    let wt = repo.dir().join("wt-fb");
    repo.git(["worktree", "add", "-b", "feat/fb", path_str(&wt)]);
    repo.executable(
        "tmux",
        "#!/bin/sh\necho 'tmux server not running' >&2\nexit 1\n",
    );
    repo.executable("fake-shell", "#!/bin/sh\nprintf '{\"tool\":\"shell\",\"cwd\":\"%s\"}\\n' \"$(pwd -P)\" >> \"$HOME/fallback.jsonl\"\n");
    let opened = parse(&stdout(
        repo.command(BB)
            .env("SHELL", repo.home.join("bin/fake-shell"))
            .env("TMUX", "/tmp/tmux-1000/default,1,0")
            .args(["--json", "worktree", "open", "feat/fb"]),
    ));
    assert_eq!(opened["app"], "shell");
    assert_eq!(
        parse(&fs::read_to_string(repo.home.join("fallback.jsonl")).unwrap()),
        json!({"tool":"shell","cwd":wt})
    );
}

#[test]
fn add_checks_out_existing_local_tracks_remote_and_reports_open_failure() {
    let repo = fixture("add-extra");
    repo.git(["branch", "existing-local"]);
    let local = repo.bb(["worktree", "add", "--no-open", "existing-local"]);
    assert_eq!(local["created"], true);
    assert_eq!(local["branch_created"], false);

    let bare = repo.dir().join("origin.git");
    repo.git(["init", "--bare", "-b", "main", path_str(&bare)]);
    repo.git(["remote", "add", "origin", path_str(&bare)]);
    repo.git(["push", "origin", "main"]);
    repo.git(["checkout", "-b", "remote-auto"]);
    repo.write("r.txt", "remote\n");
    repo.git(["add", "r.txt"]);
    repo.git(["commit", "-m", "remote commit"]);
    repo.git(["push", "origin", "remote-auto"]);
    repo.git(["checkout", "main"]);
    repo.git(["branch", "-D", "remote-auto"]);
    let tracked = repo.bb(["worktree", "add", "--no-open", "remote-auto"]);
    assert_eq!(tracked["created"], true);
    assert_eq!(
        git_at(
            &repo,
            Path::new(tracked["path"].as_str().unwrap()),
            &["rev-parse", "--abbrev-ref", "@{upstream}"]
        )
        .trim(),
        "origin/remote-auto"
    );
    assert_eq!(
        repo.fail([
            "worktree",
            "add",
            "--no-open",
            "no-such-remote",
            "--remote",
            "origin"
        ])
        .1["code"],
        "remote_branch_not_found"
    );

    repo.executable(
        "herdr-app",
        "#!/bin/sh\necho 'herdr unavailable' >&2\nexit 1\n",
    );
    let failed = output(repo.command(BB).env("HC_TERMINAL_ID", "caller").args([
        "--json",
        "worktree",
        "add",
        "feat/open-fail",
    ]));
    assert_eq!(failed.status.code(), Some(1));
    let data = parse(&String::from_utf8(failed.stdout).unwrap());
    assert_eq!(data["created"], true);
    assert!(Path::new(data["path"].as_str().unwrap()).exists());
    assert!(data["open_error"].is_string());
}

#[test]
fn github_merge_pins_the_pr_head_and_cleans_up_only_after_local_sync() {
    let repo = fixture("demo");
    let wt = repo.dir().join("wt");
    repo.git(["worktree", "add", "-b", "feat/pr", path_str(&wt)]);
    git_at(&repo, &wt, &["commit", "--allow-empty", "-m", "feature"]);
    let head = repo.git(["rev-parse", "feat/pr"]).trim().to_owned();
    let before = repo.git(["rev-parse", "main"]).trim().to_owned();
    let remote = repo.dir().join("remote");
    repo.git(["clone", "--bare", path_str(&repo.path), path_str(&remote)]);
    let merged = repo
        .git([
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            &before,
            "-p",
            &head,
            "-m",
            "GitHub merge",
        ])
        .trim()
        .to_owned();
    repo.git([
        "push",
        path_str(&remote),
        &format!("{merged}:refs/heads/main"),
    ]);
    let github = "git@github.com:org/demo.git";
    repo.git(["remote", "add", "origin", github]);
    let log = repo.dir().join("calls");
    repo.executable(
        "gh",
        r#"#!/bin/bash
echo "$*" >> "$LOG"
case "$*" in
  *" GET "*) echo "$PRS" ;;
  *" PUT "*)
    if [ "$SYNC" = yes ]; then git remote set-url origin "$REMOTE"; fi
    echo "$RESULT" ;;
  *) exit 1 ;;
esac
"#,
    );
    let pr = json!({"number":42, "head":{"ref":"feat/pr","sha":head,"repo":{"full_name":"org/demo"}}, "base":{"ref":"main"}});
    let merge = |prs: Value, merged: bool, sync| {
        output(
            repo.command(BB)
                .env("LOG", &log)
                .env("REMOTE", &remote)
                .env("PRS", prs.to_string())
                .env(
                    "RESULT",
                    json!({"merged":merged,"message":"blocked"}).to_string(),
                )
                .env("SYNC", if sync { "yes" } else { "no" })
                .args(["--json", "wt", "merge", "feat/pr"]),
        )
    };
    let mut stale = pr.clone();
    stale["head"]["sha"] = json!(before);
    let mut wrong_base = pr.clone();
    wrong_base["base"]["ref"] = json!("release");
    for prs in [
        Value::Null,
        json!([stale]),
        json!([wrong_base]),
        json!([pr, pr]),
        json!([pr]),
    ] {
        let failed = merge(prs, false, false);
        assert!(!failed.status.success(), "{failed:?}");
        assert_eq!(repo.git(["rev-parse", "main"]).trim(), before);
        assert!(wt.exists());
    }
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().filter(|line| line.contains(" PUT ")).count(),
        1
    );
    let first = calls.lines().next().unwrap();
    for token in [
        "repos/org/demo/pulls",
        " GET ",
        "state=open",
        "head=org:feat/pr",
    ] {
        assert!(first.contains(token), "{first}");
    }
    assert!(calls.lines().last().unwrap().contains(&format!(
        "repos/org/demo/pulls/42/merge -X PUT -f sha={head}"
    )));
    git_at(&repo, &remote, &["update-ref", "refs/heads/main", &before]);
    let partial = merge(json!([pr]), true, true);
    assert!(!partial.status.success(), "{partial:?}");
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&partial.stdout),
        String::from_utf8_lossy(&partial.stderr)
    );
    assert!(
        diagnostic.contains("GitHub merged PR #42, but local sync failed"),
        "{diagnostic}"
    );
    assert!(wt.exists());
    assert_eq!(repo.git(["rev-parse", "main"]).trim(), before);
    repo.git(["remote", "set-url", "origin", github]);
    git_at(&repo, &remote, &["update-ref", "refs/heads/main", &merged]);
    let result = merge(json!([pr]), true, true);
    assert!(result.status.success(), "{result:?}");
    let data = parse(&String::from_utf8(result.stdout).unwrap());
    assert_eq!(data["pr_number"], 42);
    assert_eq!(repo.git(["rev-parse", "main"]).trim(), merged);
    assert_eq!(data["branch_deleted"], true);
    assert!(!wt.exists());
}

#[test]
fn merge_uses_git_when_github_has_no_open_pull_request() {
    let repo = fixture("demo");
    let wt = repo.dir().join("wt");
    repo.git(["worktree", "add", "-b", "feature", path_str(&wt)]);
    repo.git(["remote", "add", "origin", "https://github.com/org/demo"]);
    repo.executable(
        "gh",
        "#!/bin/sh\necho '[]' > \"$HOME/lookup\"\ncat \"$HOME/lookup\"\n",
    );
    let merge = repo.bb(["wt", "merge", "feature"]);
    assert!(repo.home.join("lookup").exists());
    assert!(merge.get("pr_number").is_none());
    assert_eq!(merge["removed"], true);
}

fn invocations(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(parse)
        .collect()
}

#[test]
fn remove_closes_only_the_verified_local_checkout_after_git_succeeds() {
    let repo = fixture("close-app");
    let receipt = repo.dir().join("close.jsonl");
    for app in ["herdr-app", "rex"] {
        repo.executable(app, include_str!("../../fixtures/close-host.sh"));
    }
    let remove = |target: &Path, args: &[&str], vars: &[(&str, &str)]| {
        output(
            repo.command(BB)
                .envs(vars.iter().copied())
                .env("FAKE_TARGET", target)
                .env("FAKE_OTHER", &repo.path)
                .env("FAKE_RECEIPT", &receipt)
                .args(["--json", "worktree", "remove", path_str(target)])
                .args(args),
        )
    };

    let herdr_tree = repo.dir().join("herdr-checkout");
    repo.git([
        "worktree",
        "add",
        "-b",
        "herdr-branch",
        path_str(&herdr_tree),
    ]);
    write(herdr_tree.join("dirty"), "keep this until confirmed");
    let herdr_env = [("HC_TERMINAL_ID", "caller"), ("REX_SESSION", "also-set")];
    let refused = remove(&herdr_tree, &[], &herdr_env);
    assert!(!refused.status.success());
    assert_eq!(
        parse(&String::from_utf8(refused.stdout).unwrap())["code"],
        "dirty_worktree"
    );
    assert!(!receipt.exists());
    let removed = remove(&herdr_tree, &["--force"], &herdr_env);
    assert!(removed.status.success(), "{removed:?}");
    assert_eq!(
        invocations(&receipt),
        [
            json!({"tool":"herdr-app","args":["do","space.close","--id","local","--confirmed","true"],"checkoutExists":false})
        ]
    );
    fs::remove_file(&receipt).unwrap();

    for (server, should_close) in [
        ("", false),
        ("unix:///other", false),
        ("unix:///rex.sock", true),
    ] {
        let target = repo.dir().join("palette-checkout");
        repo.git(["worktree", "add", "-b", "rex-branch", path_str(&target)]);
        let result = remove(
            &target,
            &["--delete-branch"],
            &[
                ("REX_SESSION", ""),
                ("REX_BLOCK", "stale"),
                ("REX_SERVER", server),
                ("FAKE_ENDPOINT", "unix:///rex.sock"),
            ],
        );
        assert!(result.status.success(), "{result:?}");
        if should_close {
            assert_eq!(
                invocations(&receipt),
                [
                    json!({"tool":"rex","args":["window","close","-s","repo-session","matched"],"checkoutExists":false})
                ]
            );
            fs::remove_file(&receipt).unwrap();
        } else {
            assert!(!receipt.exists());
        }
    }

    let rex_tree = repo.dir().join("rex-checkout");
    repo.git(["worktree", "add", "-b", "rex-branch", path_str(&rex_tree)]);
    write(rex_tree.join("commit.txt"), "unmerged");
    git_at(&repo, &rex_tree, &["add", "."]);
    git_at(&repo, &rex_tree, &["commit", "-m", "unmerged"]);
    let partial = remove(
        &rex_tree,
        &["--delete-branch"],
        &[("REX_SESSION", "caller-session"), ("FAKE_CLOSE_FAIL", "1")],
    );
    assert_eq!(partial.status.code(), Some(1));
    let data = parse(&String::from_utf8(partial.stdout).unwrap());
    assert_eq!(data["removed"], true);
    assert!(data["branch_delete_error"].is_string());
    assert!(
        data["tab_close_error"]
            .as_str()
            .unwrap()
            .contains("could not close")
    );
    assert_eq!(
        invocations(&receipt),
        [
            json!({"tool":"rex","args":["window","close","-s","repo-session","matched"],"checkoutExists":false})
        ]
    );
}

#[test]
fn open_selects_rex_and_herdr_destinations_by_branch_path_or_current_checkout() {
    let repo = fixture("open-app");
    let wt = repo.dir().join("wt-feat");
    let path = path_str(&wt);
    let branch = "feat/open-me";
    repo.git(["worktree", "add", "-b", branch, path]);
    repo.executable("rex", include_str!("../../fixtures/rex.sh"));
    repo.executable("herdr-app", include_str!("../../fixtures/herdr-app.sh"));
    let log_file = repo.home.join("invocations.jsonl");
    let calls = || invocations(&log_file);
    let worktree = |cwd: &Path, args: &[&str], vars: &[(&str, &str)]| {
        parse(&stdout(
            repo.command(BB)
                .current_dir(cwd)
                .envs(vars.iter().copied())
                .args(["--json", "worktree"])
                .args(args),
        ))
    };

    let rex = worktree(&repo.path, &["open", branch, "--app", "rex"], &[]);
    assert_eq!(rex["app"], "rex");
    assert_eq!(rex["path"], path);
    assert_eq!(rex["branch"], branch);
    assert_eq!(rex["opened"], true);
    let rex_calls = [
        json!({"tool":"rex","args":["do","-s","sess-1","worktree_open",format!("path={path}"),"--json"]}),
        json!({"tool":"rex","args":["-C","app-1","do","session.select","session_id=sess-1","window_id=win-42"]}),
    ];
    assert!(calls().ends_with(&rex_calls));
    let failed = output(
        repo.command(BB)
            .env("FAKE_REX_SELECT_FAIL", "1")
            .args(["--json", "worktree", "open", branch, "--app", "rex"]),
    );
    assert_eq!(failed.status.code(), Some(1));
    let error = String::from_utf8_lossy(&failed.stdout);
    assert!(
        error.contains("tab selection failed") && error.contains("remote control is disabled"),
        "{error}"
    );

    let herdr_call = |path| json!({"tool":"herdr-app","args":["do","space.new","--folder",path,"--focus","true"]});
    assert_eq!(
        worktree(&repo.path, &["open", path, "--app", "herdr"], &[])["app"],
        "herdr"
    );
    assert_eq!(calls().last(), Some(&herdr_call(path)));
    let existing = worktree(
        &wt,
        &["open", "--app", "herdr"],
        &[("FAKE_HERDR_EXISTING", path)],
    );
    assert_eq!(existing["path"], path);
    assert_eq!(
        calls().last(),
        Some(&json!({"tool":"herdr-app","args":["do","space.select","--id","sp-9"]}))
    );

    let herdr_env = [("HC_TERMINAL_ID", "term-1")];
    assert_eq!(
        worktree(&repo.path, &["open", branch], &herdr_env)["app"],
        "herdr"
    );
    assert_eq!(calls().last(), Some(&herdr_call(path)));
    let added = worktree(&repo.path, &["add", "feat/auto-open"], &herdr_env);
    assert_eq!(added["open"]["app"], "herdr");
    assert_eq!(
        calls().last(),
        Some(&herdr_call(added["path"].as_str().unwrap()))
    );
    let count = calls().len();
    assert_eq!(
        worktree(
            &repo.path,
            &["add", "feat/skip-open", "--no-open"],
            &herdr_env
        )["created"],
        true
    );
    assert_eq!(calls().len(), count);

    assert_eq!(
        worktree(
            &repo.path,
            &["open", branch],
            &[("REX_SESSION", "sess-env")]
        )["app"],
        "rex"
    );
    assert!(calls().ends_with(&rex_calls));
    assert_eq!(
        worktree(
            &repo.path,
            &["open", branch, "--app", "rex"],
            &[("FAKE_REX_NO_SESSION", "1")]
        )["app"],
        "rex"
    );
    let last = calls().pop().unwrap();
    assert_eq!(last["tool"], "rex");
    assert_eq!(last["args"][0], "new");
    assert!(!repo.settings.exists());
}

#[test]
fn open_auto_detects_tmux_wezterm_and_shell_and_rejects_stale_destinations() {
    let repo = fixture("open-terms");
    let wt = repo.dir().join("wt-feat");
    let path = path_str(&wt);
    repo.git(["worktree", "add", "-b", "feat/open-me", path]);
    for name in ["tmux", "wezterm"] {
        repo.executable(name, include_str!("../../fixtures/terminal-open.sh"));
    }
    repo.executable("fake-shell", "#!/bin/sh\nprintf '{\"tool\":\"shell\",\"cwd\":\"%s\"}\\n' \"$(pwd -P)\" >> \"$HOME/invocations.jsonl\"\n");
    for (app, vars, expected) in [
        (
            "tmux",
            &[("TMUX", "/tmp/tmux-1000/default,1,0")][..],
            json!({"tool":"tmux","args":["new-window","-c",path]}),
        ),
        (
            "wezterm",
            &[("TERM_PROGRAM", "WezTerm")][..],
            json!({"tool":"wezterm","args":["cli","spawn","--cwd",path]}),
        ),
        ("shell", &[][..], json!({"tool":"shell","cwd":path})),
    ] {
        let data = parse(&stdout(
            repo.command(BB)
                .envs(vars.iter().copied())
                .env("SHELL", repo.home.join("bin/fake-shell"))
                .args(["--json", "worktree", "open", "feat/open-me"]),
        ));
        assert_eq!(data["app"], app);
        assert_eq!(
            invocations(&repo.home.join("invocations.jsonl")).last(),
            Some(&expected)
        );
    }
    assert_eq!(
        repo.fail(["worktree", "open", "no-such-branch"]).1["code"],
        "not_a_worktree"
    );
    let stale = repo.dir().join("wt-stale");
    repo.git(["worktree", "add", "-b", "stale-open", path_str(&stale)]);
    fs::remove_dir_all(stale).unwrap();
    assert_eq!(
        repo.fail(["worktree", "open", "stale-open"]).1["code"],
        "prunable_worktree"
    );
    assert!(!repo.settings.exists());
}

fn add(repo: &Repo, branch: &str) -> std::path::PathBuf {
    repo.bb(["wt", "add", "--no-open", branch])["path"]
        .as_str()
        .unwrap()
        .into()
}

fn commit_file(repo: &Repo, cwd: &Path, file: &str, content: &str, message: &str) {
    write(cwd.join(file), content);
    git_at(repo, cwd, &["add", file]);
    git_at(repo, cwd, &["commit", "-m", message]);
}

#[test]
fn local_merge_handles_fast_forward_divergence_conflicts_and_dirty_checkouts() {
    let repo = fixture("merge-app");
    let receipt = repo.dir().join("merge-close.jsonl");
    repo.executable("rex", include_str!("../../fixtures/merge-close.sh"));
    let merge = |cwd: &Path, wt: &Path, branch: &str, args: &[&str]| {
        output(
            repo.command(BB)
                .current_dir(cwd)
                .env("REX_SESSION", "caller-session")
                .env("FAKE_BRANCH", branch)
                .env("FAKE_TARGET", wt)
                .env("FAKE_RECEIPT", &receipt)
                .args(["--json", "wt", "merge"])
                .args(args),
        )
    };
    let checkout_closed = [
        json!({"tool":"rex","args":["window","close","-s","repo-session","win-merge"],"checkoutExists":false}),
    ];

    let ff = add(&repo, "feat/ff");
    commit_file(&repo, &ff, "ff.txt", "hello ff\n", "add ff");
    let result = merge(&repo.path, &ff, "feat/ff", &["feat/ff"]);
    assert!(result.status.success(), "{result:?}");
    let merged = parse(&String::from_utf8(result.stdout).unwrap());
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["fast_forward"], true);
    assert_eq!(merged["already_up_to_date"], false);
    assert_eq!(merged["target_branch"], "main");
    assert_eq!(merged["removed"], true);
    assert_eq!(merged["branch_deleted"], true);
    assert!(!ff.exists());
    assert_eq!(
        fs::read_to_string(repo.path.join("ff.txt")).unwrap(),
        "hello ff\n"
    );
    assert_eq!(invocations(&receipt), checkout_closed);
    fs::remove_file(&receipt).unwrap();

    let diverged = add(&repo, "feat/div");
    commit_file(&repo, &diverged, "div.txt", "from div\n", "add div");
    commit_file(
        &repo,
        &repo.path,
        "main-change.txt",
        "from main\n",
        "main change",
    );
    let result = merge(&diverged, &diverged, "feat/div", &["--keep-branch"]);
    assert!(result.status.success(), "{result:?}");
    let merged = parse(&String::from_utf8(result.stdout).unwrap());
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["fast_forward"], false);
    assert_eq!(merged["removed"], true);
    assert_eq!(merged["branch_deleted"], false);
    assert!(!diverged.exists());
    assert_eq!(
        fs::read_to_string(repo.path.join("div.txt")).unwrap(),
        "from div\n"
    );
    assert!(
        !repo
            .git(["rev-parse", "--verify", "--quiet", "refs/heads/feat/div"])
            .trim()
            .is_empty()
    );
    assert_eq!(invocations(&receipt), checkout_closed);
    fs::remove_file(&receipt).unwrap();

    let conflict = add(&repo, "feat/conflict");
    commit_file(
        &repo,
        &conflict,
        "README.md",
        "branch version\n",
        "branch edit",
    );
    commit_file(
        &repo,
        &repo.path,
        "README.md",
        "main version\n",
        "main edit",
    );
    let result = merge(&repo.path, &conflict, "feat/conflict", &["feat/conflict"]);
    assert!(!result.status.success());
    assert_eq!(
        parse(&String::from_utf8(result.stdout).unwrap())["code"],
        "merge_conflict"
    );
    assert!(conflict.exists());
    assert_eq!(
        fs::read_to_string(repo.path.join("README.md")).unwrap(),
        "main version\n"
    );
    assert!(!receipt.exists());
    let refused = || repo.fail(["worktree", "merge", "feat/conflict"]).1;
    write(conflict.join("untracked.txt"), "dirty\n");
    assert_eq!(refused()["code"], "dirty_worktree");
    fs::remove_file(conflict.join("untracked.txt")).unwrap();
    assert_eq!(repo.fail(["worktree", "merge"]).1["code"], "main_worktree");
    repo.write("README.md", "dirty main\n");
    assert_eq!(refused()["code"], "dirty_main_worktree");
    repo.git(["checkout", "--", "README.md"]);
    repo.git(["checkout", "-b", "other"]);
    assert_eq!(refused()["code"], "main_not_checked_out");
    repo.git(["checkout", "main"]);
    assert!(!repo.settings.exists());
}
