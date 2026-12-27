mod fix;
mod jobs;
mod providers;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use regex::Regex;

use serde_json::{Value, json};

use crate::common::{BB, Repo, output, parse, review_fixture, stdout, write};

struct Review {
    repo: Repo,
    vars: BTreeMap<&'static str, OsString>,
}

impl Review {
    fn new() -> Self {
        Self {
            repo: review_fixture(),
            vars: BTreeMap::from([("BB_RUNNER", "codex".into())]),
        }
    }

    fn set(&mut self, key: &'static str, value: impl Into<OsString>) {
        self.vars.insert(key, value.into());
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = self.repo.command(BB);
        cmd.envs(&self.vars).args(args);
        cmd
    }

    fn json_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = self.cmd(&["--json"]);
        cmd.args(args);
        cmd
    }

    fn bb(&self, args: &[&str]) -> Value {
        parse(&stdout(&mut self.json_cmd(args)))
    }

    fn text(&self, args: &[&str]) -> String {
        stdout(&mut self.cmd(args))
    }

    fn fail(&self, args: &[&str], message: &str) -> Output {
        let out = output(&mut self.json_cmd(args));
        assert_failure(&out, message);
        out
    }

    fn seed(&self, reviewers: &[&str]) -> Value {
        self.bb(&[&["review", "run"][..], reviewers].concat())
    }

    fn findings(&self) -> Value {
        self.bb(&["findings", "list"])["findings"].clone()
    }

    fn mark(&self, key: &str, mark: &str) {
        self.bb(&["findings", "update", key, "--mark", mark]);
    }

    fn run_dir(&self, name: &str) -> std::path::PathBuf {
        self.manifest()
            .unwrap()
            .parent()
            .unwrap()
            .join("runs")
            .join(field(&self.state()["latest"], name))
    }
    fn claim_path(&self) -> std::path::PathBuf {
        self.manifest().unwrap().with_file_name("claim.json")
    }
    fn manifest(&self) -> Option<std::path::PathBuf> {
        fs::read_dir(self.repo.path.join(".bb/reviews"))
            .ok()?
            .flatten()
            .map(|e| e.path().join("main/review.json"))
            .find(|p| p.exists())
    }
    fn state(&self) -> Value {
        self.manifest()
            .map(|p| serde_json::from_slice(&fs::read(p).unwrap()).unwrap())
            .unwrap_or_default()
    }
    fn change_state(&self, edit: impl FnOnce(&mut Value)) {
        let lock = fs::File::open(self.repo.path.join(".bb")).unwrap();
        lock.lock().unwrap();
        let mut state = self.state();
        edit(&mut state);
        fs::write(
            self.manifest().unwrap(),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
    }
}

fn assert_failure(out: &Output, message: &str) {
    assert!(!out.status.success(), "{out:?}");
    let rendered = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        rendered.contains(message),
        "expected {message:?} in {rendered}"
    );
}

fn data(out: Output) -> Value {
    parse(&String::from_utf8(out.stdout).unwrap())
}

fn key<'a>(result: &'a Value, reviewer: &str) -> &'a str {
    field(finding(&result["findings"], reviewer), "key")
}

fn finding<'a>(findings: &'a Value, reviewer: &str) -> &'a Value {
    findings
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["reviewer"] == reviewer)
        .unwrap()
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap()
}

fn reviewers(result: &Value) -> Vec<&str> {
    let mut names: Vec<_> = result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| field(f, "reviewer"))
        .collect();
    names.sort_unstable();
    names
}

fn assert_match(text: &str, pattern: &str) {
    assert!(
        Regex::new(pattern).unwrap().is_match(text),
        "expected {pattern:?} in {text}"
    );
}

#[test]
fn providers_share_inbox_preserve_notes_and_use_stable_finding_ids() {
    let f = Review::new();
    let saved = f.seed(&[]);
    assert_eq!(reviewers(&saved), ["one", "two"]);
    for item in saved["findings"].as_array().unwrap() {
        assert_match(field(item, "id"), r"^[0-9a-f]{8}$");
        assert_eq!(
            item["key"],
            format!("{}/{}", field(item, "reviewer"), field(item, "id"))
        );
        assert_match(field(item, "revision"), r"^[0-9a-f]{12}$");
    }
    let one = key(&saved, "one");
    f.bb(&[
        "findings",
        "update",
        one,
        "--mark",
        "dismissed",
        "--note",
        "intentional",
    ]);
    for runner in ["agy", "claude"] {
        let result = f.bb(&["review", "run", "one", "--runner", runner]);
        let item = finding(&result["findings"], "one");
        assert_eq!(item["key"], one);
        assert_eq!(item["note"], "intentional");
        assert_eq!(
            f.bb(&["findings", "list", "--open"])["findings"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    f.repo.write("example.js", "changed");
    assert!(
        f.findings()
            .as_array()
            .unwrap()
            .iter()
            .all(|finding| finding["stale"] == true)
    );
    f.repo.git(["switch", "-c", "feature"]);
    let branch = f.bb(&["findings", "list"]);
    assert_eq!(branch["mode"], "branch");
    assert_eq!(branch["findings"], json!([]));
    assert!(!f.repo.home.join(".local/state/bb/reviews.sqlite").exists());
}

#[test]
fn last_commit_diff_excludes_staged_and_unstaged_changes() {
    let f = Review::new();
    f.repo.git(["commit", "--amend", "--no-edit"]);
    f.repo.write("example.js", "const x=2\n");
    f.repo.git(["add", "example.js"]);
    f.repo.write("example.js", "const x=3\n");
    let diff = || f.text(&["diff", "--mode", "last-commit"]);
    let root = diff();
    assert!(root.contains("+1 | const x=1"), "{root}");
    assert!(
        !root.contains("const x=2") && !root.contains("const x=3"),
        "{root}"
    );
    f.repo.git(["commit", "-m", "second"]);
    let second = diff();
    assert!(
        second.contains("-1 | const x=1") && second.contains("+1 | const x=2"),
        "{second}"
    );
    assert!(!second.contains("const x=3"), "{second}");
}

#[test]
fn last_commit_requires_first_parent_at_shallow_boundary() {
    let f = Review::new();
    f.repo.git(["commit", "-m", "second"]);
    let shallow = f.repo.home.join("shallow");
    f.repo.git([
        "clone",
        "--depth=1",
        &format!("file://{}", f.repo.path.display()),
        shallow.to_str().unwrap(),
    ]);
    let out = output(
        f.cmd(&["diff", "--mode", "last-commit"])
            .current_dir(shallow),
    );
    assert_failure(&out, "Fetch the last commit’s first parent");
}

#[test]
fn finding_decisions_and_freshness_are_independent_across_modes() {
    let f = Review::new();
    f.repo.git(["switch", "-c", "feature"]);
    f.repo.git(["commit", "-m", "first change"]);
    f.repo.write("example.js", "const x=2\n");
    thread::scope(|s| {
        for mode in ["uncommitted", "last-commit", "branch"] {
            s.spawn(|| f.bb(&["review", "run", "one", "--mode", mode]));
        }
    });
    let mode_item = |mode| f.bb(&["findings", "list", "--mode", mode])["findings"][0].clone();
    let initial = mode_item("last-commit");
    let key = field(&initial, "key");
    f.bb(&[
        "findings",
        "update",
        key,
        "--mode",
        "last-commit",
        "--mark",
        "queued",
        "--note",
        "Review the commit",
    ]);
    f.repo.write("example.js", "const x=3\n");
    let last = mode_item("last-commit");
    assert_eq!(last["key"], key);
    assert_eq!(last["mark"], "queued");
    assert_eq!(last["note"], "Review the commit");
    assert_eq!(last["stale"], false);
    let revision = format!("{key}@{}", field(&last, "revision"));
    let claim = f.bb(&["fix", "claim", &revision, "--mode", "last-commit"]);
    assert!(field(&claim, "prompt").contains("Review the commit"));
    assert_eq!(claim.as_object().unwrap().len(), 3);
    assert!(claim["items"].is_array());
    f.bb(&[
        "fix",
        "finish",
        field(&claim, "id"),
        "--cancel",
        "--mode",
        "last-commit",
    ]);
    for mode in ["uncommitted", "branch"] {
        let other = mode_item(mode);
        assert_eq!(other["reviewer"], "one");
        assert_eq!(other["mark"], "clear");
        assert_eq!(other["stale"], true);
    }
    f.repo.git(["add", "example.js"]);
    f.repo.git(["commit", "-m", "second change"]);
    let after = mode_item("last-commit");
    assert_eq!(after["stale"], true);
    assert_eq!(after["note"], "Review the commit");
}

#[test]
fn status_projects_each_comparison_and_its_individual_errors() {
    let f = Review::new();
    let initial = f.bb(&["status", "--files"]);
    let compact = f.bb(&["status"]);
    let initial_modes = &initial["comparisons"];
    assert_eq!(
        compact["comparisons"]["uncommitted"]["fileCount"],
        initial_modes["uncommitted"]["files"]
            .as_array()
            .unwrap()
            .len()
    );
    assert!(compact["comparisons"]["uncommitted"].get("files").is_none());
    let config = f.bb(&["config", "get", "--options"]);
    assert!(
        config["efforts"]["codex"]
            .as_array()
            .unwrap()
            .contains(&json!("ultra"))
    );
    assert!(
        !config["efforts"]["claude"]
            .as_array()
            .unwrap()
            .contains(&json!("ultra"))
    );
    assert_eq!(
        initial["repo"],
        f.repo.git(["rev-parse", "--show-toplevel"]).trim()
    );
    assert_eq!(initial["branch"], "main");
    assert_eq!(initial["defaultMode"], "uncommitted");
    assert!(
        field(&initial_modes["branch"], "error").contains("On main: branch review is unavailable")
    );
    for mode in ["uncommitted", "last-commit"] {
        assert_eq!(
            initial_modes[mode],
            f.bb(&["findings", "list", "--mode", mode])
        );
    }

    f.repo.git(["switch", "-c", "feature"]);
    f.repo.git(["commit", "-m", "first change"]);
    f.repo.write("example.js", "const x=2\n");
    let reviewed = f.bb(&["review", "run", "one", "--mode", "last-commit"]);
    let reviewer = reviewed["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "one")
        .unwrap();
    assert_eq!(
        *reviewer,
        json!({"name":"one","displayName":"One","description":"","running":false,"ran":true,"stale":false})
    );
    let item = &reviewed["findings"][0];
    assert_eq!(
        *item,
        json!({
            "reviewer":"one","id":item["id"],"key":format!("one/{}",field(item,"id")),
            "file":"example.js","line":1,"severity":"major","kind":"bug","title":"one",
            "sections":{"cause":"a","effect":"b"},"suggestion":null,"mark":"clear",
            "note":"","revision":item["revision"],"stale":false,
        })
    );
    let status = f.bb(&["status", "--files"]);
    assert_eq!(status["branch"], "feature");
    assert_eq!(status["defaultMode"], "branch");
    let comparisons = &status["comparisons"];
    assert_eq!(comparisons.as_object().unwrap().len(), 3);
    for mode in ["branch", "last-commit", "uncommitted"] {
        assert_eq!(comparisons[mode]["mode"], mode);
        assert_eq!(
            comparisons[mode],
            f.bb(&["findings", "list", "--mode", mode])
        );
    }
    assert_eq!(comparisons["last-commit"]["findings"], reviewed["findings"]);
    assert_eq!(comparisons["last-commit"]["usage"], reviewed["usage"]);
    assert_eq!(comparisons["uncommitted"]["findings"], json!([]));
    assert_match(
        &f.text(&["review", "reviewers", "--mode", "last-commit"]),
        r"(?m)^one {2}current {2}",
    );
    let text = f.text(&["findings", "list", "--mode", "last-commit"]);
    assert_match(&text, r"(?m)^last-commit · 1 findings$");
    assert!(text.contains(&format!(
        "{}  clear  major  example.js:1  one",
        field(item, "key")
    )));
}

#[test]
fn fix_claim_rejects_stale_revision_even_when_rereview_retains_key() {
    let mut f = Review::new();
    let initial = f.seed(&["one"]);
    let key = key(&initial, "one");
    f.mark(key, "queued");
    let displayed = &f.findings()[0];
    let versioned = |item: &Value| format!("{}@{}", field(item, "key"), field(item, "revision"));
    f.set("TITLE", "updated issue title");
    f.bb(&["review", "run", "one", "--force"]);
    f.fail(&["fix", "claim", &versioned(displayed)], "Feedback changed");
    let refreshed = &f.findings()[0];
    assert_eq!(refreshed["key"], displayed["key"]);
    assert_eq!(refreshed["title"], "updated issue title");
    assert_ne!(refreshed["revision"], displayed["revision"]);
    let claimed = f.bb(&["fix", "claim", &versioned(refreshed)]);
    assert_eq!(claimed["items"][0]["title"], "updated issue title");
    f.bb(&["fix", "finish", field(&claimed, "id"), "--cancel"]);
}

#[test]
fn shared_claude_failures_list_reviewers_once() {
    let mut f = Review::new();
    f.set("FAIL", "auth");
    let failed = f.fail(&["review", "run", "--runner", "claude"], "Login expired");
    assert_eq!(
        data(failed)["errors"],
        json!(["One, Two: claude exit 1: Login expired"])
    );
}

#[test]
fn findings_include_comparison_and_claim_finish_enforces_scope() {
    let f = Review::new();
    let initial = f.bb(&["findings", "list"]);
    assert!(initial["base"].is_string());
    assert_eq!(initial["tree"], Value::Null);
    assert!(initial.get("comments").is_none() && initial.get("fixAgent").is_none());
    let entries: Vec<_> = initial["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!([item["path"], item["add"]]))
        .collect();
    assert_eq!(json!(entries), json!([["example.js", 1]]));
    let reviewed = f.seed(&["one"]);
    let key = key(&reviewed, "one");
    let scope = field(&initial, "scope");
    f.mark(key, "queued");
    let claim = f.bb(&["fix", "claim", "--queued", "--scope", scope]);
    assert_eq!(claim["items"].as_array().unwrap().len(), 1);
    assert_eq!(claim["items"][0]["key"], key);
    assert_eq!(f.findings()[0]["mark"], "fixing");
    let id = field(&claim, "id");
    assert_eq!(
        f.bb(&["fix", "finish", id, "--sent", "--scope", scope]),
        json!({"id":id,"status":"sent"})
    );
    assert_eq!(f.findings()[0]["mark"], "fixing");
    f.fail(
        &[
            "findings", "update", key, "--mark", "clear", "--scope", "other",
        ],
        "Branch changed",
    );
    assert_eq!(f.findings()[0]["mark"], "fixing");
}

#[test]
fn reviewer_role_labels_keep_stable_selection_ids() {
    let f = Review::new();
    let roles = [
        ("adr", "Decisions"),
        ("bugs", "Bugs"),
        ("ponytail", "Simplicity"),
        ("product", "Product & Docs"),
        ("security", "Security"),
        ("tests", "Tests"),
    ];
    for (role, label) in roles {
        write(
            f.repo
                .home
                .join(format!(".codex/agents/reviewer-{role}.md")),
            &format!(
                "---\nai-review: reviewer\nname: reviewer-{role}\ndisplay-name: {label}\ndescription: Check {role}\n---\nReview {role}.\n"
            ),
        );
    }
    let list = f.bb(&["review", "reviewers"]);
    let labels: BTreeMap<_, _> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            Some((
                field(r, "name").strip_prefix("reviewer-")?,
                field(r, "displayName"),
            ))
        })
        .collect();
    assert_eq!(labels, BTreeMap::from(roles));
}

#[test]
fn bulk_update_only_marks_clear_findings_when_requested() {
    let f = Review::new();
    let reviewed = f.seed(&[]);
    let one = key(&reviewed, "one");
    let two = key(&reviewed, "two");
    f.bb(&["findings", "update", one, "--note", "test"]);
    f.bb(&["findings", "update", one, "--mark", "queued", "--if-clear"]);
    let first = f.findings();
    assert_eq!(finding(&first, "one")["mark"], "queued");
    assert_eq!(finding(&first, "one")["note"], "test");
    assert_eq!(finding(&first, "two")["mark"], "clear");
    f.mark(one, "dismissed");
    assert!(
        f.bb(&[
            "findings",
            "update",
            one,
            two,
            "--mark",
            "queued",
            "--if-clear"
        ])
        .is_array()
    );
    let after = f.findings();
    assert_eq!(finding(&after, "one")["mark"], "dismissed");
    assert_eq!(finding(&after, "two")["mark"], "queued");
    f.fail(
        &["findings", "update", one, "--note", "x", "--if-clear"],
        "--mark",
    );
}

#[test]
fn missing_finding_rolls_back_bulk_update() {
    let f = Review::new();
    let reviewed = f.seed(&[]);
    f.fail(
        &[
            "findings",
            "update",
            key(&reviewed, "one"),
            "missing/deadbeef",
            "--mark",
            "queued",
            "--note",
            "no commit",
        ],
        "Unknown finding",
    );
    assert_eq!(f.findings(), reviewed["findings"]);
}

#[test]
fn delete_is_atomic_and_has_text_and_json_receipts() {
    let f = Review::new();
    let reviewed = f.seed(&[]);
    let one = key(&reviewed, "one");
    let two = key(&reviewed, "two");
    f.fail(
        &["findings", "delete", one, "missing/deadbeef"],
        "Unknown finding",
    );
    assert_eq!(f.findings(), reviewed["findings"]);
    assert!(
        f.text(&["findings", "delete", one])
            .contains(&format!("Deleted {one}"))
    );
    let remaining = f.findings();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["key"], two);
    assert_eq!(f.bb(&["findings", "delete", two]), json!({"deleted":[two]}));
    assert_eq!(f.findings(), json!([]));
}

#[test]
fn reviewer_errors_keep_labels_and_exit_signal() {
    let mut f = Review::new();
    f.set("FAIL", "distinct");
    let result = data(f.fail(&["review", "run"], "one failed"));
    let mut errors: Vec<_> = result["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect();
    errors.sort_unstable();
    assert_eq!(
        errors,
        [
            "One: codex exit 3: one failed",
            "Two: codex exit 3: two failed"
        ]
    );
    f.set("FAIL", "signal");
    assert_eq!(
        data(f.fail(&["review", "run", "one"], "SIGTERM"))["errors"],
        json!(["One: codex SIGTERM"])
    );
}

#[test]
fn review_uses_tracked_changes_and_can_read_pinned_numbered_patch() {
    let f = Review::new();
    f.repo.write("untracked.js", "excluded");
    let before = f.repo.git(["status", "--porcelain"]);
    let first = f.seed(&[]);
    let tree = field(&first, "tree");
    assert_eq!(f.repo.git(["status", "--porcelain"]), before);
    assert_eq!(f.bb(&["review", "usage"]).as_array().unwrap().len(), 2);
    assert_eq!(f.seed(&[])["findings"], first["findings"]);
    assert_eq!(f.bb(&["review", "usage"]).as_array().unwrap().len(), 2);
    let list = f.bb(&["findings", "list"]);
    assert_eq!(list["files"].as_array().unwrap().len(), 1);
    assert_eq!(list["files"][0]["path"], "example.js");
    f.repo.write("example.js", "changed");
    let diff = f.text(&["diff", "--tree", tree, "--", "example.js"]);
    assert!(diff.contains("+1 | const x=1"), "{diff}");
    assert!(
        !diff.contains("untracked") && !diff.contains("changed"),
        "{diff}"
    );
}

#[test]
fn numbered_diff_keeps_rename_headers_and_honors_exclusion() {
    let f = Review::new();
    f.repo.git(["commit", "-m", "tracked file"]);
    f.repo.git(["mv", "example.js", "renamed file.js"]);
    let diff = f.text(&["diff", "--", "renamed file.js"]);
    assert!(
        diff.contains("rename from example.js") && diff.contains("rename to renamed file.js"),
        "{diff}"
    );
    assert!(!diff.contains("new file mode"), "{diff}");
    assert_eq!(
        f.text(&["diff", "--exclude", "**/*.js", "--", "renamed file.js"]),
        ""
    );
}

#[test]
fn review_effort_maps_to_provider_flags_and_defaults_to_no_override() {
    let mut f = Review::new();
    let path = f.repo.home.join("args");
    f.set("ARGV_PATH", &path);
    let argv = || parse(&fs::read_to_string(&path).unwrap());
    for runner in ["claude", "agy", "codex"] {
        f.bb(&[
            "review", "run", "one", "--runner", runner, "--model", "example", "--effort", "high",
        ]);
        let args = argv();
        let args = args.as_array().unwrap();
        let i = args.iter().position(|arg| arg == "--model").unwrap();
        let effort = if runner == "codex" {
            ["-c", r#"model_reasoning_effort="high""#]
        } else {
            ["--effort", "high"]
        };
        assert_eq!(
            &args[i..i + 4],
            ["--model", "example", effort[0], effort[1]]
        );
    }
    f.seed(&["one"]);
    assert!(!argv().as_array().unwrap().contains(&json!("-c")));
}

#[test]
fn usage_limit_reports_one_actionable_error_without_private_diff() {
    let mut f = Review::new();
    f.set("FAIL", "usage");
    let line = "ERROR: You've hit your usage limit. Upgrade to Pro or try again at 1:31 PM.";
    f.set(
        "PROVIDER_ERROR",
        ["+ private code", line, line, "tokens used", "24,231"].join("\n"),
    );
    let result = data(f.fail(&["review", "run", "one"], "Usage limit reached"));
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    let error = errors[0].as_str().unwrap();
    assert_eq!(
        error
            .matches("Usage limit reached. Try again at 1:31 PM.")
            .count(),
        1
    );
    assert!(
        !["private code", "tokens used", "24,231"]
            .iter()
            .any(|text| error.contains(text)),
        "{error}"
    );
}

#[test]
fn stored_decisions_and_cancellation_dont_require_a_runner() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.set("BB_RUNNER", "unknown");
    assert_eq!(
        f.bb(&["findings", "update", key, "--note", "check"])["note"],
        "check"
    );
    assert_eq!(
        f.bb(&["findings", "update", key, "--mark", "queued", "--if-clear"])["mark"],
        "queued"
    );
    assert_eq!(f.bb(&["review", "cancel", "one"]), json!({"cancelled":[]}));
    f.fail(&["unknown-command"], "unrecognized subcommand");
}

#[test]
fn profiles_work_outside_git_and_resolve_runner_overrides() {
    let mut f = Review::new();
    let initial = parse(&stdout(f.cmd(&["config", "get"]).current_dir(&f.repo.home)));
    let default = json!({"runner":"claude","model":"","effort":""});
    assert_eq!(initial, json!({"review":default,"fix":default}));
    assert!(!f.repo.settings.exists());
    f.bb(&[
        "config",
        "set",
        "review",
        "--runner",
        "codex",
        "--model",
        "review-model",
        "--effort",
        "high",
    ]);
    f.bb(&[
        "config",
        "set",
        "fix",
        "--runner",
        "agy",
        "--model",
        "fix-model",
        "--effort",
        "low",
    ]);
    let saved = f.bb(&["config", "get"]);
    assert_eq!(
        saved["review"],
        json!({"runner":"codex","model":"review-model","effort":"high"})
    );
    assert_eq!(
        saved["fix"],
        json!({"runner":"agy","model":"fix-model","effort":"low"})
    );
    f.vars.remove("BB_RUNNER");
    let log = f.repo.home.join("args");
    f.set("ARGV_PATH", &log);
    let args = || {
        parse(&fs::read_to_string(&log).unwrap())
            .as_array()
            .unwrap()
            .clone()
    };
    f.seed(&["one"]);
    assert!(args().contains(&json!("review-model")));
    assert!(args().contains(&json!(r#"model_reasoning_effort="high""#)));
    f.set("BB_RUNNER", "claude");
    f.seed(&["one"]);
    assert!(!args().contains(&json!("--model")));
    f.bb(&[
        "review", "run", "one", "--runner", "codex", "--model", "another",
    ]);
    assert!(
        !args()
            .iter()
            .any(|arg| arg.as_str().unwrap().starts_with("model_reasoning_effort="))
    );
    assert_eq!(f.bb(&["config", "get", "fix", "--resolved"]), saved["fix"]);
    f.set("BB_FIX_RUNNER", "claude");
    assert_eq!(f.bb(&["config", "get", "fix", "--resolved"]), default);
    assert_eq!(
        f.bb(&["config", "set", "fix", "--model", "new"])["effort"],
        ""
    );
    assert_eq!(
        f.bb(&["config", "set", "fix", "--model", "default"])["model"],
        ""
    );
    assert_eq!(
        f.bb(&["config", "set", "review", "--runner", "agy"]),
        json!({"runner":"agy","model":"","effort":""})
    );
    f.fail(
        &["config", "set", "review", "--effort", "invalid"],
        "Invalid effort",
    );
    f.fail(
        &[
            "config",
            "set",
            "review",
            "--runner",
            "claude",
            "--resolved",
        ],
        "unexpected argument",
    );
    assert_eq!(f.bb(&["config", "get", "review"])["effort"], "");
    let outside = parse(&stdout(
        f.cmd(&["config", "get", "review"])
            .current_dir(&f.repo.home),
    ));
    assert_eq!(outside["runner"], "claude");
}

#[test]
fn failed_review_preserves_findings_and_retry_clears_failure() {
    let mut f = Review::new();
    let saved = f.seed(&["one"]);
    assert_eq!(f.findings(), saved["findings"]);
    f.set("FAIL", "distinct");
    let failed = data(f.fail(&["review", "run", "one", "--force"], "one failed"));
    assert_eq!(failed["errors"], json!(["One: codex exit 3: one failed"]));
    assert!(f.state()["failures"]["one"].is_string());
    assert_eq!(f.findings(), saved["findings"]);
    f.vars.remove("FAIL");
    f.bb(&["review", "run", "one", "--force"]);
    assert_eq!(f.state()["failures"], json!({}));
}

#[test]
fn dispatch_rejects_invalid_flags_unknown_reviewers_and_missing_reviewers() {
    let f = Review::new();
    f.fail(&["fix", "run", "--all"], "--json requires --headless");
    f.fail(&["ui"], "bb ui takes no options");
    assert_failure(
        &output(&mut f.cmd(&["ui", "--mode", "uncommitted"])),
        "bb ui takes no options",
    );
    f.fail(&["review", "run", "nonexistent"], "Unknown reviewer");
    fs::remove_dir_all(f.repo.home.join(".codex/agents")).unwrap();
    fs::create_dir(f.repo.home.join(".codex/agents")).unwrap();
    f.fail(&["review", "run"], "No reviewers installed");
}

#[test]
fn explicit_diff_base_works_in_detached_checkout() {
    let f = Review::new();
    let base = f.repo.git(["rev-parse", "HEAD"]);
    f.repo.git(["commit", "-m", "add example"]);
    f.repo.git(["checkout", "--detach", "HEAD"]);
    assert!(
        f.text(&["diff", "--base", base.trim(), "--", "example.js"])
            .contains("+1 | const x=1")
    );
}

#[test]
fn untracked_findings_are_unavailable_and_cannot_be_claimed_or_fixed() {
    let f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.mark(key, "queued");
    f.repo.git(["rm", "--cached", "example.js"]);
    let list = f.findings();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["unavailable"], true);
    assert_eq!(
        f.bb(&["fix", "claim", "--queued"]),
        json!({"id":null,"items":[]})
    );
    f.fail(&["fix", "claim", key], "unavailable");
    assert_failure(&output(&mut f.cmd(&["fix", "run", key])), "unavailable");
}

#[test]
fn invalid_reviewer_metadata_does_not_block_sibling_reviewers() {
    let f = Review::new();
    write(
        f.repo.home.join(".codex/agents/bad.md"),
        "---\nname: bad\nai-review: reviewer\nfinding-sections: Cause, cause\n---\nbad\n",
    );
    let failed = data(f.fail(&["review", "run"], "Bad:"));
    assert_eq!(failed["errors"].as_array().unwrap().len(), 1);
    assert!(failed["errors"][0].as_str().unwrap().starts_with("Bad:"));
    assert_eq!(reviewers(&f.bb(&["findings", "list"])), ["one", "two"]);
}

#[test]
fn agy_falls_back_to_cli_when_acp_fails() {
    let mut f = Review::new();
    f.set("FAIL", "acp");
    assert_eq!(
        reviewers(&f.bb(&["review", "run", "one", "--runner", "agy"])),
        ["one"]
    );
}

#[test]
fn failed_untracked_listing_blocks_working_tree_requests_only() {
    let mut f = Review::new();
    let real_git = stdout(f.repo.command("which").arg("git")).trim().to_owned();
    f.set("REAL_GIT", real_git);
    f.repo.executable(
        "git",
        r#"#!/bin/sh
case " $* " in
  *" ls-files -z --others --exclude-standard "*)
    echo "simulated ls-files failure" >&2
    exit 128
    ;;
esac
exec "$REAL_GIT" "$@"
"#,
    );
    f.fail(&["status"], "simulated ls-files failure");
    f.fail(
        &["findings", "list", "--mode", "uncommitted"],
        "simulated ls-files failure",
    );
    assert_eq!(
        f.bb(&["status", "--mode", "last-commit"])["comparisons"]["last-commit"]["coverage"]["untrackedCount"],
        0
    );
    assert_eq!(
        f.bb(&["findings", "list", "--mode", "last-commit"])["coverage"]["untrackedCount"],
        0
    );
}

struct Pending(Option<std::process::Child>);

impl Pending {
    fn start(cmd: &mut Command) -> Self {
        Self(Some(
            cmd.stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    fn signal(&self, signal: Signal) {
        let pid = i32::try_from(self.0.as_ref().unwrap().id()).unwrap();
        kill(Pid::from_raw(pid), signal).unwrap();
    }

    fn finish(mut self) -> Output {
        let child = self.0.as_mut().unwrap();
        wait_for("CLI subprocess to exit", || child.try_wait().unwrap());
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for<T>(description: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn marker(path: &Path) -> String {
    wait_for("provider marker", || {
        fs::read_to_string(path)
            .ok()
            .filter(|value| !value.is_empty())
    })
}

#[test]
fn review_coverage_excludes_untracked_and_ignored_content_and_changes_after_stage() {
    let mut f = Review::new();
    f.repo.write(".gitignore", ".env\n");
    f.repo.git(["add", ".gitignore"]);
    f.repo
        .git(["commit", "-m", "initial commit with example and gitignore"]);
    f.repo.git(["switch", "-c", "feature"]);
    fs::remove_file(f.repo.home.join(".codex/agents/excluded.md")).unwrap();
    for (name, ignore) in [("one", "'*.md', docs/**"), ("two", "'*.md'")] {
        write(
            f.repo.home.join(format!(".codex/agents/{name}.md")),
            &format!(
                "---\nname: {name}\nai-review: reviewer\nignore-paths: {ignore}\nfinding-sections: Cause, Effect\n---\n{name}\n"
            ),
        );
    }
    f.repo.write("example.js", "const x=2\n");
    f.repo.write("README.md", "# docs\n");
    f.repo.git(["add", "README.md"]);
    f.repo
        .write("new_module.js", "export const UNTRACKED_SENTINEL = 42;\n");
    f.repo.write(".env", "SECRET_TOKEN=top-secret\n");

    let compact = f.bb(&["status"]);
    let comparisons = &compact["comparisons"];
    let coverage = &comparisons["uncommitted"]["coverage"];
    for (field, expected) in [
        ("trackedCount", 2),
        ("reviewedCount", 0),
        ("untrackedCount", 1),
        ("excludedCount", 1),
    ] {
        assert_eq!(coverage[field], expected);
    }
    assert_match(field(coverage, "fingerprint"), r"^[0-9a-f]{16}$");
    assert_eq!(
        coverage["reviewerExclusions"],
        json!([{"reviewer":"one","count":1},{"reviewer":"two","count":1}])
    );
    assert!(coverage.get("untrackedFiles").is_none());
    assert!(coverage.get("excludedFiles").is_none());
    assert_eq!(comparisons["branch"]["coverage"]["untrackedCount"], 1);
    assert_eq!(comparisons["last-commit"]["coverage"]["untrackedCount"], 0);

    let detailed = f.bb(&["status", "--files"]);
    let comparisons = &detailed["comparisons"];
    assert_eq!(
        comparisons["uncommitted"]["coverage"]["untrackedFiles"],
        json!(["new_module.js"])
    );
    assert_eq!(
        comparisons["uncommitted"]["coverage"]["excludedFiles"],
        json!(["README.md"])
    );
    assert_eq!(
        comparisons["last-commit"]["coverage"]["untrackedFiles"],
        json!([])
    );
    let listed = f.bb(&["findings", "list", "--mode", "uncommitted"]);
    assert_eq!(
        listed["coverage"]["untrackedFiles"],
        json!(["new_module.js"])
    );
    assert_eq!(listed["coverage"]["excludedFiles"], json!(["README.md"]));

    let findings = f.text(&["findings", "list", "--mode", "uncommitted"]);
    assert_match(
        &findings,
        r"Warning: 1 untracked file outside this review .*git add.*\n {2}new_module\.js",
    );
    assert_match(
        &findings,
        r"Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths.*\n {2}README\.md",
    );
    let status = f.text(&["status"]);
    assert_match(
        &status,
        r"Warning: 1 untracked file outside this review .*bb status --files.*git add",
    );
    assert_match(
        &status,
        r"Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths",
    );
    let files = f.text(&["status", "--files"]);
    assert_match(
        &files,
        r"Warning: 1 untracked file outside this review .*git add.*\n {4}new_module\.js",
    );
    assert_match(
        &files,
        r"Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths.*\n {4}README\.md",
    );
    assert!(!files.contains(".env"), "{files}");

    let before = f.repo.git(["status", "--porcelain"]);
    let prompt = f.repo.home.join("prompt.txt");
    f.set("PROMPT_PATH", &prompt);
    let reviewed = f.bb(&["review", "run", "one", "--mode", "uncommitted"]);
    let coverage = &reviewed["coverage"];
    assert_eq!(coverage["trackedCount"], 2);
    assert_eq!(coverage["reviewedCount"], 1);
    assert_eq!(coverage["untrackedCount"], 1);
    assert_eq!(coverage["untrackedFiles"], json!(["new_module.js"]));
    assert_eq!(coverage["excludedFiles"], json!(["README.md"]));
    assert_eq!(f.repo.git(["status", "--porcelain"]), before);
    let prompt = fs::read_to_string(prompt).unwrap();
    assert!(prompt.contains("example.js"));
    for omitted in [
        "new_module.js",
        "UNTRACKED_SENTINEL",
        ".env",
        "SECRET_TOKEN",
    ] {
        assert!(!prompt.contains(omitted), "{prompt}");
    }
    f.repo.git(["add", "new_module.js"]);
    let staged = f.bb(&["status", "--files"]);
    let coverage = &staged["comparisons"]["uncommitted"]["coverage"];
    assert_eq!(coverage["untrackedCount"], 0);
    assert_eq!(coverage["untrackedFiles"], json!([]));
    assert_eq!(coverage["trackedCount"], 3);
    assert_eq!(coverage["reviewedCount"], 0);
}

#[test]
fn worktree_state_is_ignored_and_recreating_the_checkout_discards_findings() {
    let f = Review::new();
    let repo = &f.repo;
    repo.git(["commit", "-m", "example"]);
    assert!(!repo.path.join(".bb").exists());
    assert!(f.bb(&["wt", "list"])["worktrees"][0].get("id").is_none());
    assert!(!repo.path.join(".bb").exists());
    f.bb(&["config", "set", "review", "--runner", "codex"]);
    let path = repo.dir().join("linked");
    let path = path.to_str().unwrap();
    let add = || f.bb(&["wt", "add", "topic", "--path", path, "--no-open"]);
    let run = |args: &[&str]| parse(&stdout(f.json_cmd(args).current_dir(path)));
    add();
    let id = run(&["wt", "list", "--branches"])["worktrees"][1]["id"].clone();
    assert!(id.is_string());
    assert_eq!(run(&["config", "get", "review"])["runner"], "codex");
    let review = run(&["review", "run", "one", "--mode", "last-commit"]);
    assert_eq!(review["findings"].as_array().unwrap().len(), 1);
    let dir = Path::new(path).join(".bb/reviews/last-commit/topic");
    let state: Value = serde_json::from_slice(&fs::read(dir.join("review.json")).unwrap()).unwrap();
    let doc = dir
        .join("runs")
        .join(field(&state["latest"], "one"))
        .join(format!("{}.md", key(&review, "one")));
    assert_eq!(doc.extension().unwrap(), "md");
    assert!(fs::read_to_string(doc).unwrap().contains("\n## cause\n"));
    assert!(
        repo.git(["-C", path, "status", "--porcelain", "--untracked-files=all"])
            .is_empty()
    );
    assert_eq!(
        f.bb(&["findings", "list", "--mode", "last-commit"])["findings"],
        json!([])
    );
    repo.git(["worktree", "remove", path]);
    assert!(!dir.exists());
    add();
    assert_ne!(run(&["wt", "list"])["worktrees"][1]["id"], id);
    assert_eq!(
        run(&["findings", "list", "--mode", "last-commit"])["findings"],
        json!([])
    );
    assert!(!repo.home.join(".local/state/bb").exists());
    let other = repo.dir().join("other");
    repo.git(["init", other.to_str().unwrap()]);
    let independent = parse(&stdout(
        f.json_cmd(&["config", "get", "review"]).current_dir(other),
    ));
    assert_eq!(independent["runner"], "claude");
}

#[test]
fn refuses_symlinked_state_and_detects_modified_documents() {
    let f = Review::new();
    let root = f.repo.path.join(".bb");
    std::os::unix::fs::symlink(&f.repo.home, &root).unwrap();
    f.fail(&["review", "run", "one"], "Expected a .bb directory");
    assert!(!f.repo.home.join("worktree-id").exists());
    fs::remove_file(root).unwrap();
    let saved = f.seed(&["one"]);
    let doc = f.run_dir("one").join(format!("{}.md", key(&saved, "one")));
    fs::write(&doc, "changed").unwrap();
    f.fail(&["findings", "list"], "Invalid finding");
    assert_eq!(fs::read_to_string(doc).unwrap(), "changed");
}

#[test]
fn init_is_idempotent_from_a_subdirectory_and_preserves_existing_reviews() {
    let f = Review::new();
    let nested = f.repo.path.join("nested");
    fs::create_dir(&nested).unwrap();
    let state = parse(&stdout(f.json_cmd(&["init"]).current_dir(&nested)));
    let root = f.repo.path.join(".bb");
    assert_eq!(state["path"], root.to_str().unwrap());
    assert_eq!(
        state["id"],
        fs::read_to_string(root.join("worktree-id")).unwrap()
    );
    for name in [
        "cache",
        "reviews/branch",
        "reviews/last-commit",
        "reviews/uncommitted",
    ] {
        assert!(root.join(name).is_dir());
    }
    assert_eq!(f.bb(&["wt", "list"])["worktrees"][0]["id"], state["id"]);
    let saved = f.seed(&["one"]);
    assert_eq!(f.bb(&["init"]), state);
    assert_eq!(f.findings(), saved["findings"]);
    assert!(!f.repo.git(["status", "--porcelain"]).contains(".bb"));
}

#[test]
fn editable_markdown_is_the_source_for_prose_and_invalidates_old_claims() {
    let f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    let original = &saved["findings"][0];
    let path = f.run_dir("one").join(format!("{key}.md"));
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("\"title\""));
    let edited = text
        .replace("# one\n", "# Edited title\n")
        .replace("\"clear\"", "\"queued\"");
    fs::write(&path, format!("{edited}An external note\n\n## More\n")).unwrap();
    let row = &f.findings()[0];
    assert_eq!(row["title"], "Edited title");
    assert_eq!(row["mark"], "queued");
    assert_eq!(row["note"], "An external note\n\n## More");
    assert_ne!(row["revision"], original["revision"]);
    assert_eq!(row["revision"], f.findings()[0]["revision"]);
    f.fail(
        &[
            "fix",
            "claim",
            &format!("{key}@{}", field(original, "revision")),
        ],
        "Feedback changed",
    );
    let claim = f.bb(&["fix", "claim", key]);
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("Edited title", "Changed during claim");
    fs::write(&path, edited).unwrap();
    f.bb(&["fix", "finish", field(&claim, "id"), "--sent"]);
    assert_eq!(f.findings()[0]["mark"], "queued");
    f.mark(key, "dismissed");
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("# Changed during claim")
    );
}

#[test]
fn switching_branches_separates_readable_review_directories() {
    let f = Review::new();
    let original = f.seed(&["one"]);
    f.repo.git(["switch", "-c", "feat/topic"]);
    assert_eq!(f.findings(), json!([]));
    let second = f.seed(&["one"]);
    let mode = field(&second, "mode");
    assert!(
        f.repo
            .path
            .join(format!(".bb/reviews/{mode}/feat%2Ftopic/review.json"))
            .exists()
    );
    f.repo.git(["switch", "main"]);
    assert_eq!(f.findings(), original["findings"]);
}

#[test]
fn partial_rerun_retains_fixed_history_and_other_reviewers() {
    let f = Review::new();
    let result = f.seed(&["one", "two"]);
    let first = f.run_dir("one");
    assert_eq!(first, f.run_dir("two"));
    let state = f.state();
    for field in ["reviews", "documents", "usage", "claim"] {
        assert!(state.get(field).is_none());
    }
    assert!(first.join("usage.json").is_file());
    f.seed(&["one"]);
    assert_eq!(fs::read_dir(first.parent().unwrap()).unwrap().count(), 1);
    let one = key(&result, "one");
    let two = key(&result, "two");
    f.bb(&[
        "findings", "update", one, "--note", "history", "--mark", "fixed",
    ]);
    let old = first.join(format!("{one}.md"));
    let fixed = fs::read_to_string(&old).unwrap();
    assert!(fixed.contains("history") && fixed.contains("\"fixed\""));
    f.bb(&["review", "run", "one", "--force"]);
    assert_ne!(first, f.run_dir("one"));
    assert_eq!(first, f.run_dir("two"));
    assert_eq!(fs::read_to_string(&old).unwrap(), fixed);
    fs::write(&old, "historical document").unwrap();
    f.bb(&["findings", "update", one, two, "--mark", "queued"]);
    assert_eq!(f.findings().as_array().unwrap().len(), 2);
    assert!(
        f.findings()
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["mark"] == "queued")
    );
    assert_eq!(fs::read_to_string(old).unwrap(), "historical document");
}
