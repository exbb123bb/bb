use super::*;

fn wrap_merge_tree(repo: &Repo) -> String {
    let real_git = stdout(repo.command("which").arg("git")).trim().to_owned();
    repo.executable(
        "git",
        r#"#!/bin/bash
for arg in "$@"; do
  if [ "$arg" = "merge-tree" ]; then
    echo merge-tree >> "$HOME/merge.log"
    if [ -f "$HOME/fail-first-merge" ]; then
      rm "$HOME/fail-first-merge"
      echo 'fatal: simulated single-pair failure' >&2
      exit 128
    fi
    if [ "$OLD_GIT" = 1 ]; then
      echo "error: unknown option 'write-tree'" >&2
      exit 129
    fi
    break
  fi
done
exec "$REAL_GIT" "$@"
"#,
    );
    real_git
}

fn wrapped_conflicts(repo: &Repo, cwd: &Path, real_git: &str) -> Value {
    parse(&stdout(
        repo.command(BB)
            .env("REAL_GIT", real_git)
            .current_dir(cwd)
            .args(["--json", "wt", "conflicts"]),
    ))
}

fn merge_count(repo: &Repo) -> usize {
    fs::read_to_string(repo.home.join("merge.log")).map_or(0, |text| text.lines().count())
}

#[test]
fn conflicts_caches_tracked_snapshots_and_preserves_indexes() {
    let repo = fixture("conflicts-demo");
    let client = "src/api/client.ts";
    let user = "src/types/user.ts";
    let client_base = "export const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const d = 4;\nexport const e = 5;\n";
    let user_base = "export type Id = string;\nexport type Name = string;\nexport type Role = string;\nexport type Active = boolean;\n";
    repo.write(client, client_base);
    repo.write(user, user_base);
    repo.git(["add", "src"]);
    repo.git(["commit", "-m", "add api files"]);
    let auth = add(&repo, "feat/auth");
    let api = add(&repo, "refactor/api");
    write(
        auth.join(user),
        &user_base.replace("Id = string", "Id = number"),
    );
    git_at(&repo, &auth, &["add", user]);
    write(auth.join(client), &client_base.replace("a = 1", "a = 10"));
    write(
        api.join(user),
        &user_base.replace("Active = boolean", "Active = number"),
    );
    write(api.join(client), &client_base.replace("e = 5", "e = 50"));
    write(auth.join("scratch.txt"), "auth untracked\n");
    write(api.join("scratch.txt"), "api untracked\n");
    let index = |cwd| {
        git_at(
            &repo,
            cwd,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .trim()
        .to_owned()
    };
    let indexes = [index(&auth), index(&api)];
    let read_indexes = || indexes.each_ref().map(|path| fs::read(path).unwrap());
    let before = read_indexes();
    let real_git = wrap_merge_tree(&repo);
    let conflicts = || wrapped_conflicts(&repo, &auth, &real_git);

    let clean = conflicts();
    assert_eq!(clean["selected"], path_str(&auth));
    assert_eq!(clean["summary"]["conflict_pairs"], 0);
    assert_eq!(clean["summary"]["clean_overlap_pairs"], 1);
    assert_eq!(clean["summary"]["excluded_untracked"], 2);
    assert_eq!(clean["pairs"].as_array().unwrap().len(), 1);
    let pair = &clean["pairs"][0];
    assert_eq!(pair["left"]["branch"], "feat/auth");
    assert_eq!(pair["right"]["branch"], "refactor/api");
    assert_eq!(pair["status"], "clean");
    assert_eq!(pair["cached"], false);
    assert_eq!(
        pair["paths"],
        json!([{"path":client,"status":"clean"},{"path":user,"status":"clean"}])
    );
    assert_eq!(merge_count(&repo), 1);
    assert_eq!(read_indexes(), before);
    let cached = conflicts();
    assert_eq!(cached["pairs"][0]["status"], "clean");
    assert_eq!(cached["pairs"][0]["cached"], true);
    assert_eq!(merge_count(&repo), 1);

    write(api.join(client), &client_base.replace("a = 1", "a = 999"));
    let conflict = conflicts();
    assert_eq!(conflict["summary"]["conflict_pairs"], 1);
    assert_eq!(conflict["pairs"].as_array().unwrap().len(), 1);
    let pair = &conflict["pairs"][0];
    assert_eq!(pair["status"], "conflict");
    assert_eq!(pair["cached"], false);
    assert_eq!(
        pair["paths"],
        json!([{"path":client,"status":"conflict"},{"path":user,"status":"clean"}])
    );
    assert_eq!(merge_count(&repo), 2);
    assert_eq!(read_indexes(), before);
    let text = stdout(
        repo.command(BB)
            .env("REAL_GIT", &real_git)
            .current_dir(&auth)
            .args(["wt", "conflicts"]),
    );
    for expected in [
        "feat/auth ↔ refactor/api",
        "Excluded untracked files:",
        "scratch.txt",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    for (path, status) in [
        (client, "predicted conflict"),
        (user, "shared file, clean merge"),
    ] {
        assert!(
            text.lines().any(|line| line
                .trim_start()
                .strip_prefix(path)
                .is_some_and(|tail| tail.trim_start().starts_with(status))),
            "{text}"
        );
    }
    assert_eq!(merge_count(&repo), 2);
    let cached = conflicts();
    assert_eq!(cached["pairs"][0]["cached"], true);
    assert_eq!(cached["pairs"][0]["paths"], pair["paths"]);
    assert_eq!(merge_count(&repo), 2);

    for (wt, body) in [
        (&auth, "auth staged content\n"),
        (&api, "api staged content\n"),
    ] {
        write(wt.join("staged_new.txt"), body);
        stdout(
            repo.command(&real_git)
                .current_dir(wt)
                .args(["add", "staged_new.txt"]),
        );
    }
    let staged = read_indexes();
    let result = conflicts();
    assert_eq!(result["pairs"][0]["status"], "conflict");
    assert_eq!(
        result["pairs"][0]["paths"],
        json!([{"path":client,"status":"conflict"},{"path":"staged_new.txt","status":"conflict"},{"path":user,"status":"clean"}])
    );
    assert_eq!(read_indexes(), staged);
    assert!(!repo.settings.exists());
}

#[test]
fn conflicts_invalidates_on_base_and_driver_changes_and_keeps_healthy_pairs() {
    let repo = fixture("conflicts-cache-edge");
    commit_file(&repo, &repo.path, "shared.txt", "base-v1\n", "base-v1");
    let base1 = repo.git(["rev-parse", "HEAD"]).trim().to_owned();
    let a = add(&repo, "feat/a");
    let b = add(&repo, "feat/b");
    write(a.join("shared.txt"), "side-a\n");
    write(b.join("shared.txt"), "side-b\n");
    let real_git = wrap_merge_tree(&repo);
    let conflicts = |cwd: &Path| wrapped_conflicts(&repo, cwd, &real_git);
    let git =
        |cwd: &Path, args: &[&str]| stdout(repo.command(&real_git).current_dir(cwd).args(args));
    let first = conflicts(&a);
    assert_eq!(first["pairs"][0]["merge_base"], base1);
    assert_eq!(first["pairs"][0]["cached"], false);
    assert_eq!(merge_count(&repo), 1);
    git(
        &repo.path,
        &["commit", "--amend", "-m", "base-v1-rewritten"],
    );
    let base2 = git(&repo.path, &["rev-parse", "HEAD"]).trim().to_owned();
    assert_ne!(base1, base2);
    for wt in [&a, &b] {
        git(wt, &["reset", "--soft", &base2]);
    }
    let second = conflicts(&a);
    assert_eq!(second["pairs"][0]["merge_base"], base2);
    assert_eq!(second["pairs"][0]["cached"], false);
    assert_eq!(merge_count(&repo), 2);

    let driver = repo.home.join("bin/driver.sh");
    repo.executable("driver.sh", "#!/bin/bash\nexit 0\n");
    repo.write(".git/info/attributes", "shared.txt merge=custom\n");
    git(
        &repo.path,
        &[
            "config",
            "merge.custom.driver",
            &format!("{} %O %A %B", driver.display()),
        ],
    );
    let clean = conflicts(&a);
    assert_eq!(clean["pairs"][0]["status"], "clean");
    assert_eq!(clean["pairs"][0]["cached"], false);
    repo.executable("driver.sh", "#!/bin/bash\nexit 1\n");
    let dirty = conflicts(&a);
    assert_eq!(dirty["pairs"][0]["status"], "conflict");
    assert_eq!(dirty["pairs"][0]["cached"], false);
    git(&repo.path, &["config", "--unset", "merge.custom.driver"]);
    fs::remove_file(repo.path.join(".git/info/attributes")).unwrap();

    // All Git calls after installing the wrapper must supply REAL_GIT.
    let add_wrapped = |branch| {
        let data = parse(&stdout(repo.command(BB).env("REAL_GIT", &real_git).args([
            "--json",
            "wt",
            "add",
            "--no-open",
            branch,
        ])));
        std::path::PathBuf::from(data["path"].as_str().unwrap())
    };
    let c = add_wrapped("feat/c");
    write(c.join("shared.txt"), "side-c\n");
    write(repo.home.join("fail-first-merge"), "1");
    let partial = conflicts(&c);
    let pairs = partial["pairs"].as_array().unwrap();
    assert!(pairs.iter().any(|p| {
        p["status"] == "unknown"
            && p["reason"]
                .as_str()
                .unwrap()
                .contains("simulated single-pair failure")
    }));
    assert!(pairs.iter().any(|p| p["status"] == "conflict"));
    let stale = add_wrapped("feat/stale");
    fs::remove_dir_all(stale).unwrap();
    let stale_result = output(repo.command(BB).env("REAL_GIT", &real_git).args([
        "--json",
        "wt",
        "conflicts",
        "feat/stale",
    ]));
    assert!(!stale_result.status.success());
    assert_eq!(
        parse(&String::from_utf8(stale_result.stdout).unwrap())["code"],
        "prunable_worktree"
    );
    assert!(!repo.settings.exists());
}

#[test]
fn conflicts_respects_alternate_index() {
    let repo = fixture("alt-idx-repo");
    let wt = add(&repo, "alt-branch");
    commit_file(&repo, &wt, "alt_added.txt", "from-wt\n", "commit alt_added");
    let alternate = repo.dir().join("custom.index");
    fs::copy(repo.path.join(".git/index"), &alternate).unwrap();
    repo.write("alt_added.txt", "from-main-alt-index\n");
    stdout(
        repo.command("git")
            .env("GIT_INDEX_FILE", &alternate)
            .args(["add", "alt_added.txt"]),
    );
    let result = parse(&stdout(
        repo.command(BB)
            .env("GIT_INDEX_FILE", &alternate)
            .args(["--json", "wt", "conflicts"]),
    ));
    assert_eq!(result["pairs"].as_array().unwrap().len(), 1);
    assert_eq!(result["pairs"][0]["status"], "conflict");
    assert_eq!(
        result["pairs"][0]["paths"],
        json!([{"path":"alt_added.txt","status":"conflict"}])
    );
    assert!(!repo.settings.exists());
}

#[test]
fn conflicts_prioritizes_selected_worktree_and_reports_unknown_pairs() {
    let repo = fixture("conflicts-edge");
    commit_file(&repo, &repo.path, "shared.txt", "one\ntwo\nthree\n", "c1");
    let a = add(&repo, "feat/a");
    let b = add(&repo, "feat/b");
    let orphan = repo.dir().join("wt-orphan");
    repo.git([
        "worktree",
        "add",
        "--orphan",
        "-b",
        "orphan/x",
        path_str(&orphan),
    ]);
    commit_file(&repo, &orphan, "only.txt", "orphan\n", "orphan commit");
    write(a.join("shared.txt"), "A\ntwo\nthree\n");
    write(b.join("shared.txt"), "B\ntwo\nthree\n");
    let real_git = wrap_merge_tree(&repo);
    let conflicts = |old_git| {
        parse(&stdout(
            repo.command(BB)
                .env("REAL_GIT", &real_git)
                .env("OLD_GIT", old_git)
                .args(["--json", "wt", "conflicts", "feat/b"]),
        ))
    };
    let find_pair = |data: &Value, right: &str| {
        data["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pair| pair["left"]["branch"] == "feat/b" && pair["right"]["branch"] == right)
            .unwrap()
            .clone()
    };
    let unsupported = conflicts("1");
    assert_eq!(unsupported["worktrees"][0]["branch"], "feat/b");
    assert_eq!(unsupported["pairs"][0]["left"]["branch"], "feat/b");
    let pair = find_pair(&unsupported, "feat/a");
    assert_eq!(pair["status"], "unknown");
    assert!(
        pair["reason"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("unsupported merge simulation")
    );
    assert_eq!(
        pair["paths"],
        json!([{"path":"shared.txt","status":"unknown"}])
    );
    let normal = conflicts("0");
    let pair = find_pair(&normal, "feat/a");
    assert_eq!(pair["status"], "conflict");
    assert_eq!(pair["cached"], false);
    let orphan_pair = find_pair(&normal, "orphan/x");
    assert_eq!(orphan_pair["status"], "unknown");
    assert!(
        orphan_pair["reason"]
            .as_str()
            .unwrap()
            .contains("missing merge base")
    );

    fs::remove_file(repo.home.join("bin/git")).unwrap();
    let unmerged = add(&repo, "feat/idx-conflict");
    commit_file(
        &repo,
        &unmerged,
        "shared.txt",
        "branch-merge-1\ntwo\nthree\n",
        "branch edit",
    );
    commit_file(
        &repo,
        &repo.path,
        "shared.txt",
        "main-merge-1\ntwo\nthree\n",
        "main edit",
    );
    let failed = output(
        repo.command("git")
            .current_dir(&unmerged)
            .args(["merge", "main"]),
    );
    assert!(!failed.status.success());
    let unresolved = wt_at(&repo, &unmerged, &["conflicts"]);
    assert_eq!(unresolved["pairs"][0]["status"], "unknown");
    assert!(
        unresolved["pairs"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("unresolved index conflicts")
    );
    assert!(!repo.settings.exists());
}

#[test]
fn conflicts_reports_unknown_when_a_shallow_clone_lacks_the_common_ancestor() {
    let repo = fixture("shallow-origin");
    commit_file(&repo, &repo.path, "f.txt", "v0\n", "root");
    repo.git(["checkout", "-b", "side"]);
    for version in ["side-1", "side-2"] {
        commit_file(&repo, &repo.path, "f.txt", version, version);
    }
    repo.git(["checkout", "main"]);
    for version in ["main-1", "main-2"] {
        commit_file(&repo, &repo.path, "f.txt", version, version);
    }
    let shallow = repo.dir().join("shallow-clone");
    repo.git([
        "clone",
        "--depth=1",
        &format!("file://{}", repo.path.display()),
        path_str(&shallow),
    ]);
    git_at(
        &repo,
        &shallow,
        &["fetch", "--depth=1", "origin", "side:refs/heads/side"],
    );
    git_at(
        &repo,
        &shallow,
        &[
            "worktree",
            "add",
            path_str(&repo.dir().join("shallow-side")),
            "side",
        ],
    );
    let result = wt_at(&repo, &shallow, &["conflicts"]);
    assert_eq!(result["pairs"].as_array().unwrap().len(), 1);
    assert_eq!(result["pairs"][0]["status"], "unknown");
    assert!(
        result["pairs"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("shallow history")
    );
    assert!(!repo.settings.exists());
}
