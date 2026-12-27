use super::*;

fn active_reviewers(db: &Connection, expected: &[&str]) {
    let mut query = db.prepare("SELECT target_key FROM background_jobs WHERE kind='review' AND owns_slot=1 ORDER BY target_key").unwrap();
    wait_for("active reviewers", || {
        let active = query
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (active == expected).then_some(())
    });
}

fn job_id(db: &Connection, reviewer: &str) -> String {
    db.query_row(
        "SELECT id FROM background_jobs WHERE kind='review' AND target_key=? AND owns_slot=1",
        [reviewer],
        |r| r.get(0),
    )
    .unwrap()
}

fn cancelled(out: Output, errors: Value) {
    assert_failure(&out, "Cancelled or timed out");
    assert_eq!(data(out)["errors"], errors);
}

#[test]
fn partial_review_failure_duplicate_run_and_cancellation_preserve_results() {
    let mut f = Review::new();
    f.set("FAIL", "two");
    let failed = data(f.fail(&["review", "run"], "Two:"));
    assert_eq!(failed["errors"].as_array().unwrap().len(), 1);
    assert!(failed["errors"][0].as_str().unwrap().starts_with("Two:"));
    let preserved = f.findings();
    assert_eq!(preserved.as_array().unwrap().len(), 1);
    assert_eq!(preserved[0]["reviewer"], "one");
    f.set("WAIT", "3000");
    let worker = Pending::start(&mut f.json_cmd(&["review", "run", "one", "--force"]));
    active_reviewers(&f.db(), &["one"]);
    assert!(
        f.bb(&["review", "reviewers"])
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["running"] == true)
    );
    let duplicate = f.seed(&["one"]);
    let reviewer = duplicate["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "one")
        .unwrap();
    assert_eq!(reviewer["running"], true);
    assert_eq!(
        f.bb(&["review", "cancel", "one"]),
        json!({"cancelled":["one"]})
    );
    cancelled(worker.finish(), json!(["One: Cancelled or timed out"]));
    assert_eq!(f.findings().as_array().unwrap().len(), 1);
}

#[test]
fn cancel_all_releases_all_review_slots() {
    let mut f = Review::new();
    f.bb(&["config", "get"]);
    f.set("WAIT", "3000");
    let worker = Pending::start(&mut f.json_cmd(&["review", "run"]));
    active_reviewers(&f.db(), &["one", "two"]);
    let mut cancelled_reviewers = f.bb(&["review", "cancel", "--all"])["cancelled"]
        .as_array()
        .unwrap()
        .clone();
    cancelled_reviewers.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(cancelled_reviewers, ["one", "two"]);
    cancelled(worker.finish(), json!(["One, Two: Cancelled or timed out"]));
}

#[test]
fn expired_reviewer_job_cannot_block_or_overwrite_replacement() {
    let mut f = Review::new();
    f.bb(&["config", "get"]);
    f.set("WAIT", "3000");
    let worker = Pending::start(&mut f.json_cmd(&["review", "run", "one"]));
    let db = f.db();
    active_reviewers(&db, &["one"]);
    let id = job_id(&db, "one");
    assert_eq!(
        db.execute(
            "UPDATE background_jobs SET lease_expires_at=0 WHERE id=?",
            [id]
        )
        .unwrap(),
        1
    );
    let list = f.bb(&["review", "reviewers"]);
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "one")
            .unwrap()["running"],
        false
    );
    f.vars.remove("WAIT");
    f.set("TITLE", "Replacement review");
    assert_eq!(
        f.seed(&["one"])["findings"][0]["title"],
        "Replacement review"
    );
    assert_failure(&worker.finish(), "Cancelled or timed out");
    assert_eq!(f.findings()[0]["title"], "Replacement review");
}

#[test]
fn cancelled_worker_cannot_overwrite_replacement_and_confirms_cancellation() {
    let mut f = Review::new();
    f.bb(&["config", "get"]);
    let ready = f.repo.home.join("review-ready");
    let release = f.repo.home.join("review-release");
    f.set("READY_PATH", &ready);
    f.set("RELEASE_PATH", &release);
    f.set("TITLE", "Stale cancelled result");
    let old = Pending::start(&mut f.json_cmd(&["review", "run", "one"]));
    marker(&ready);
    let db = f.db();
    let first = job_id(&db, "one");
    assert_eq!(
        f.bb(&["review", "cancel", "one"]),
        json!({"cancelled":["one"]})
    );
    let after_request: (i64, Option<i64>) = db
        .query_row(
            "SELECT owns_slot,cancel_requested_at FROM background_jobs WHERE id=?",
            [&first],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(after_request.0, 0);
    assert!(after_request.1.is_some());

    f.vars.remove("READY_PATH");
    f.vars.remove("RELEASE_PATH");
    f.set("TITLE", "Replacement result");
    assert_eq!(
        f.seed(&["one"])["findings"][0]["title"],
        "Replacement result"
    );
    write(release, "go");
    assert_failure(&old.finish(), "Cancelled or timed out");
    assert_eq!(f.findings()[0]["title"], "Replacement result");
    let (state, slot, requested, confirmed, finished): (String,i64,i64,i64,i64) = db.query_row(
        "SELECT state,owns_slot,cancel_requested_at,cancel_confirmed_at,finished_at FROM background_jobs WHERE id=?",
        [&first],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
    ).unwrap();
    assert_eq!(state, "cancelled");
    assert_eq!(slot, 0);
    assert!(requested <= confirmed);
    assert_eq!(confirmed, finished);
    let jobs = db.prepare("SELECT id,state,owns_slot FROM background_jobs WHERE kind='review' AND target_key='one' ORDER BY queued_at,rowid").unwrap()
        .query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0], (first, "cancelled".into(), 0));
    assert_eq!(jobs[1].1, "succeeded");
    assert_eq!(jobs[1].2, 0);
    let events = |id: &str| {
        db.prepare("SELECT kind FROM background_job_events WHERE job_id=? ORDER BY seq")
            .unwrap()
            .query_map([id], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(
        events(&jobs[0].0),
        ["queued", "started", "cancel-requested", "cancel-confirmed"]
    );
    assert_eq!(events(&jobs[1].0), ["queued", "started", "succeeded"]);
}

#[test]
fn concurrent_claims_lease_a_finding_once_and_keep_sqlite_integrity() {
    let f = Review::new();
    let saved = f.seed(&["one"]);
    let key = key(&saved, "one");
    f.mark(key, "queued");
    let start = || Pending::start(&mut f.json_cmd(&["fix", "claim", key]));
    let one = start();
    let two = start();
    let [one, two] = [one.finish(), two.finish()];
    assert_ne!(one.status.success(), two.status.success());
    let (success, refused) = if one.status.success() {
        (one, two)
    } else {
        (two, one)
    };
    assert_failure(&refused, "already");
    let claim = data(success);
    assert_eq!(claim["items"][0]["key"], key);
    let db = f.db();
    assert_eq!(
        db.query_row("SELECT count(*) FROM fix_claims", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let versions: (i64, i64, i64) = db
        .query_row(
            "SELECT revision,content_version,decision_version FROM findings",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(versions.0 > 0);
    assert!(
        [versions.0, versions.1, versions.2]
            .iter()
            .all(|version| version.unsigned_abs() <= 9_007_199_254_740_991)
    );
    f.bb(&["fix", "finish", field(&claim, "id"), "--cancel"]);
    assert!(
        !db.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
}
