use super::*;

fn report(resolved: &[&str], unresolved: &[&str]) -> String {
    let outcomes: Vec<_> = resolved
        .iter()
        .map(|id| (id, true))
        .chain(unresolved.iter().map(|id| (id, false)))
        .map(|(id, resolved)| json!({"id":id,"resolved":resolved,"explanation":"checked"}))
        .collect();
    json!({"tests":"cargo test","outcomes":outcomes}).to_string()
}

const FIX_ALL: &[&str] = &["fix", "run", "--all", "--headless"];

#[test]
fn headless_fix_deadline_cancels_the_provider_and_releases_feedback() {
    let mut f = Review::new();
    let result = f.seed(&["one"]);
    let key = key(&result, "one");
    let pid_path = f.repo.home.join("runner-pid");
    f.repo.executable("codex", "#!/bin/sh\nprintf '%s' \"$$\" > \"$HOME/runner-pid\"\nexec sleep 5 </dev/null >/dev/null 2>&1\n");
    f.fail(
        &[
            "fix",
            "run",
            "--all",
            "--headless",
            "--runner",
            "codex",
            "--timeout",
            "1",
        ],
        "codex timed out",
    );
    let pid = Pid::from_raw(fs::read_to_string(pid_path).unwrap().parse().unwrap());
    assert_eq!(kill(pid, None), Err(nix::errno::Errno::ESRCH));
    assert_eq!(f.findings()[0]["mark"], "queued");
    f.set("REPORT", report(&[key], &[]));
    f.bb(&["fix", "run", "--queued", "--headless", "--runner", "agy"]);
    assert_eq!(f.findings()[0]["mark"], "fixed");
}

#[test]
fn interactive_fix_requires_explicit_selection_and_passes_notes_to_one_session() {
    let mut f = Review::new();
    for args in [
        &[][..],
        &["run", "--all", "--queued"],
        &["run", "--queued", "one/a1b2c3d4"],
        &["run", "--headless"],
        &["claim"],
        &["finish", "id"],
        &["finish", "id", "--sent", "--cancel"],
    ] {
        assert_failure(&output(f.cmd(&["fix"]).args(args)), "Usage: bb fix");
    }
    assert!(!f.repo.settings.exists());
    let saved = f.seed(&[]);
    let one = key(&saved, "one");
    let two = key(&saved, "two");
    f.bb(&[
        "findings",
        "update",
        one,
        "--mark",
        "queued",
        "--note",
        "preserve me",
    ]);
    f.bb(&[
        "config", "set", "fix", "--runner", "agy", "--model", "example", "--effort", "low",
    ]);
    let log = f.repo.home.join("args");
    f.set("ARGV_PATH", &log);
    f.set("FAIL", "exit");
    assert_failure(&output(&mut f.cmd(&["fix", "run", "--queued"])), "exit 1");
    assert_eq!(finding(&f.findings(), "one")["mark"], "queued");
    f.vars.remove("FAIL");
    f.text(&["fix", "run", one]);
    let args = parse(&fs::read_to_string(log).unwrap());
    let args = args.as_array().unwrap();
    let prompt = args.last().unwrap().as_str().unwrap();
    assert_eq!(
        &args[..args.len() - 1],
        ["--model", "example", "--effort", "low", "-i"]
    );
    assert!(
        prompt.contains("preserve me") && !prompt.contains(two),
        "{prompt}"
    );
    assert_eq!(finding(&f.findings(), "one")["mark"], "queued");
    let claim = f.bb(&["fix", "claim", one]);
    assert!(field(&claim, "prompt").contains("preserve me"));
    f.bb(&["fix", "finish", field(&claim, "id"), "--sent"]);
    assert_eq!(finding(&f.findings(), "one")["mark"], "fixing");
    assert_failure(&output(&mut f.cmd(&["fix", "run", one])), "unavailable");
    assert!(f.text(&["fix", "run", "--queued"]).contains("No matching"));
}

#[test]
fn headless_fix_applies_verified_outcomes_and_requeues_unresolved_work() {
    let mut f = Review::new();
    let log = f.repo.home.join("argv");
    f.set("ARGV_PATH", &log);
    let args = || {
        parse(&fs::read_to_string(&log).unwrap())
            .as_array()
            .unwrap()
            .clone()
    };
    let sandbox = || {
        let args = args();
        let i = args.iter().position(|arg| arg == "--sandbox").unwrap();
        args[i..i + 2].to_vec()
    };
    let saved = f.seed(&[]);
    let one = key(&saved, "one");
    let two = key(&saved, "two");
    assert_eq!(sandbox(), ["--sandbox", "read-only"]);
    f.bb(&[
        "findings",
        "update",
        one,
        two,
        "--mark",
        "queued",
        "--if-clear",
    ]);
    f.set("PROMPT_PATH", f.repo.home.join("prompt"));
    f.set("REPORT", report(&[one], &[two]));
    let partial =
        output(&mut f.json_cmd(&["fix", "run", "--queued", "--headless", "--runner", "codex"]));
    assert_eq!(partial.status.code(), Some(1));
    assert_eq!(data(partial)["outcomes"].as_array().unwrap().len(), 2);
    assert_eq!(sandbox(), ["--sandbox", "workspace-write"]);
    let list = f.findings();
    assert_eq!(finding(&list, "one")["mark"], "fixed");
    assert_eq!(finding(&list, "two")["mark"], "queued");
    f.set("REPORT", report(&[two], &[]));
    f.bb(&[
        "fix",
        "run",
        "--all",
        "--reviewer",
        "two",
        "--headless",
        "--runner",
        "claude",
    ]);
    let claude = args();
    let i = claude
        .iter()
        .position(|arg| arg == "--permission-mode")
        .unwrap();
    assert_eq!(claude[i + 1], "acceptEdits");
    for flag in ["--safe-mode", "--tools", "--allowedTools"] {
        assert!(!claude.contains(&json!(flag)), "{claude:?}");
    }
    assert!(
        f.findings()
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["mark"] == "fixed")
    );
}

#[test]
fn incomplete_fix_reports_do_not_apply_partial_outcomes() {
    let mut f = Review::new();
    let saved = f.seed(&[]);
    let one = key(&saved, "one");
    let two = key(&saved, "two");
    f.bb(&[
        "findings",
        "update",
        one,
        two,
        "--mark",
        "queued",
        "--if-clear",
    ]);
    f.set("REPORT", report(&[one], &[]));
    f.fail(
        &["fix", "run", "--queued", "--headless"],
        "Missing fix outcomes",
    );
    let list = f.findings();
    for (reviewer, key) in [("one", one), ("two", two)] {
        let item = finding(&list, reviewer);
        assert_eq!(item["key"], key);
        assert_eq!(item["mark"], "queued");
    }
}

fn start_fix(f: &mut Review, key: &str) -> (Pending, std::path::PathBuf) {
    let ready = f.repo.home.join("started");
    let release = f.repo.home.join("release");
    f.set("PROMPT_PATH", &ready);
    f.set("RELEASE_PATH", &release);
    f.set("REPORT", report(&[key], &[]));
    let pending = Pending::start(&mut f.json_cmd(FIX_ALL));
    marker(&ready);
    (pending, release)
}

fn finish_fix(pending: Pending, release: &Path) {
    write(release, "go");
    let result = pending.finish();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn failed_fix_requeues_and_concurrent_decisions_survive() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.set("REPORT", report(&["wrong"], &[]));
    f.fail(FIX_ALL, "Invalid fix outcome");
    assert_eq!(f.findings()[0]["mark"], "queued");
    f.set("FAIL", "exit");
    f.fail(FIX_ALL, "exit 1");
    f.vars.remove("FAIL");
    let (pending, release) = start_fix(&mut f, key);
    f.vars.remove("RELEASE_PATH");
    f.fail(FIX_ALL, "already");
    f.mark(key, "dismissed");
    finish_fix(pending, &release);
    assert_eq!(f.findings()[0]["mark"], "dismissed");
}

#[test]
fn verified_fix_preserves_concurrent_note_edit() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    let (pending, release) = start_fix(&mut f, key);
    f.bb(&["findings", "update", key, "--note", "edited during fix"]);
    finish_fix(pending, &release);
    let list = f.findings();
    assert_eq!(list[0]["mark"], "fixed");
    assert_eq!(list[0]["note"], "edited during fix");
}

#[test]
fn verified_fix_preserves_concurrent_clear_decision() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    let (pending, release) = start_fix(&mut f, key);
    assert_eq!(f.findings()[0]["mark"], "fixing");
    f.mark(key, "clear");
    assert_eq!(f.findings()[0]["mark"], "clear");
    finish_fix(pending, &release);
    assert_eq!(f.findings()[0]["mark"], "clear");
}

#[test]
fn interrupting_interactive_fix_releases_feedback_and_stops_runner() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.mark(key, "queued");
    let pid_path = f.repo.home.join("interactive-pid");
    f.set("INTERACTIVE_PID_PATH", &pid_path);
    let pending = Pending::start(&mut f.cmd(&["fix", "run", "--queued"]));
    let pid = Pid::from_raw(marker(&pid_path).parse().unwrap());
    pending.signal(Signal::SIGINT);
    let result = pending.finish();
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(f.findings()[0]["mark"], "queued");
    assert_eq!(kill(pid, None), Err(nix::errno::Errno::ESRCH));
}

#[test]
fn abandoned_claims_and_cancelled_headless_fixes_release_feedback() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.mark(key, "queued");
    let claim = f.bb(&["fix", "claim", key]);
    assert_eq!(f.findings()[0]["mark"], "fixing");
    let mut s: Value = serde_json::from_slice(&fs::read(f.claim_path()).unwrap()).unwrap();
    assert_eq!(s["id"], claim["id"]);
    s["until"] = json!(0);
    fs::write(f.claim_path(), s.to_string()).unwrap();
    assert_eq!(f.findings()[0]["mark"], "queued");
    let ready = f.repo.home.join("started");
    f.set("PROMPT_PATH", &ready);
    f.set("REPORT", report(&[key], &[]));
    f.set("WAIT", "15000");
    let pending = Pending::start(&mut f.cmd(&["fix", "run", "--queued", "--headless"]));
    marker(&ready);
    pending.signal(Signal::SIGTERM);
    assert_failure(&pending.finish(), "Fix cancelled");
    assert_eq!(f.findings()[0]["mark"], "queued");
}

#[test]
fn interactive_exit_keeps_explicit_fixes_and_requeues_unfinished_feedback() {
    let mut f = Review::new();
    let saved = f.seed(&[]);
    f.set("DECIDE_CLI", BB);
    f.set("DECIDE_KEY", key(&saved, "two"));
    f.text(&["fix", "run", "--all"]);
    let found = f.findings();
    assert_eq!(finding(&found, "two")["mark"], "fixed");
    assert_eq!(finding(&found, "one")["mark"], "queued");
}

#[test]
fn cancelled_claim_can_be_retried_and_empty_claim_has_null_id() {
    let f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    assert_eq!(
        f.bb(&["fix", "claim", "--queued"]),
        json!({"id":null,"items":[]})
    );
    f.mark(key, "queued");
    let first = f.bb(&["fix", "claim", key]);
    f.bb(&["fix", "finish", field(&first, "id"), "--cancel"]);
    assert_eq!(f.findings()[0]["mark"], "queued");
    let second = f.bb(&["fix", "claim", key]);
    f.bb(&["fix", "finish", field(&second, "id"), "--sent"]);
    assert_eq!(f.findings()[0]["mark"], "fixing");
}
