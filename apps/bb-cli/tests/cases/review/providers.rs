use super::*;

fn calls(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(parse)
        .collect()
}

fn compatible_reviewers_fork_from_one_warmup(runner: &str) {
    let mut f = Review::new();
    let log = f.repo.home.join("runs");
    f.set("RUN_LOG", &log);
    let result = f.bb(&["review", "run", "--runner", runner]);
    assert_eq!(reviewers(&result), ["one", "two"]);
    let calls = calls(&log);
    assert_eq!(calls.len(), 3);
    let (warm, fork) = if runner == "agy" {
        ("session/new", "session/fork")
    } else {
        ("warm", "fork")
    };
    assert_eq!(calls[0]["method"], warm);
    assert!(
        calls[1..]
            .iter()
            .all(|call| call["method"] == fork && call["parent"] == calls[0]["sessionId"])
    );
    let sessions: std::collections::BTreeSet<_> =
        calls.iter().map(|call| field(call, "sessionId")).collect();
    assert_eq!(sessions.len(), 3);
    let usage = f.bb(&["review", "usage"]);
    let rows = usage.as_array().unwrap();
    let batches: std::collections::BTreeSet<_> =
        rows.iter().map(|row| field(row, "batch")).collect();
    assert_eq!(batches.len(), 1);
    let mut names: Vec<_> = rows.iter().map(|row| field(row, "name")).collect();
    names.sort_unstable();
    assert_eq!(names, ["one", "two", "warm-up"]);
    assert!(
        rows.iter()
            .all(|row| row["input"] == 20 && row["cached"] == 5 && row["uncached"] == 15)
    );
}

#[test]
fn claude_forks_from_one_warmup_and_records_usage() {
    compatible_reviewers_fork_from_one_warmup("claude");
}

#[test]
fn codex_forks_from_one_warmup_and_records_usage() {
    compatible_reviewers_fork_from_one_warmup("codex");
}

#[test]
fn agy_forks_from_one_warmup_and_records_usage() {
    compatible_reviewers_fork_from_one_warmup("agy");
}

#[test]
fn codex_retries_failed_fork_then_resumes_successful_reviewer_for_delta() {
    let mut f = Review::new();
    let log = f.repo.home.join("runs");
    f.set("RUN_LOG", &log);
    f.set("FAIL", "fork");
    f.seed(&[]);
    f.repo.write("example.js", "const x=2\n");
    f.seed(&["one"]);
    let calls = calls(&log);
    for (method, count) in [("warm", 1), ("fork", 2), ("cold", 1)] {
        assert_eq!(
            calls
                .iter()
                .filter(|entry| entry["method"] == method)
                .count(),
            count
        );
    }
    let last = calls.last().unwrap();
    assert_eq!(last["method"], "resume");
    assert!(field(last, "parent").starts_with("one-"));
    let db = f.db();
    let retry: String = db
        .query_row(
            "SELECT id FROM background_jobs WHERE kind='review' AND target_key='two'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let events = db
        .prepare("SELECT kind,message FROM background_job_events WHERE job_id=? ORDER BY seq")
        .unwrap()
        .query_map([retry], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let retry_idx = events
        .iter()
        .position(|(kind, message)| {
            kind == "progress" && message.as_deref() == Some("Retrying fresh session")
        })
        .unwrap();
    let succeeded = events
        .iter()
        .position(|(kind, _)| kind == "succeeded")
        .unwrap();
    assert!(retry_idx < succeeded);
}

#[test]
fn warmup_failure_falls_back_to_independent_cold_reviews() {
    let mut f = Review::new();
    let log = f.repo.home.join("runs");
    f.set("RUN_LOG", &log);
    f.set("FAIL", "warm");
    assert_eq!(reviewers(&f.seed(&[])), ["one", "two"]);
    let calls = calls(&log);
    for (method, count) in [("warm", 1), ("fork", 0), ("cold", 2)] {
        assert_eq!(
            calls
                .iter()
                .filter(|entry| entry["method"] == method)
                .count(),
            count
        );
    }
}
