use super::*;
use crate::domain::{Mode, now};

fn scope(db: &Db, branch: &str, mode: Mode) -> Store {
    db.scoped(&Target {
        repo: "repo".into(),
        branch: branch.into(),
        mode,
        base: "base".into(),
        tree: None,
    })
}
fn reserve(store: &Store, id: &str, name: &str, ttl: u64) -> Result<crate::jobs::JobLease> {
    Ok(store
        .reserve_reviews(
            &[(name.into(), "cfg".into())],
            "hash",
            true,
            id,
            ttl,
            RunInfo::default(),
        )?
        .remove(0)
        .1)
}
fn seed(store: &Store, id: &str) -> Result<()> {
    let lease = reserve(store, id, "bugs", 60000)?;
    let text = "first\n\n## Subheading\n\\## Escaped\n\n## Notes\nend";
    store.save_review(&lease,"bugs",&json!({"hash":"hash","config":"cfg","base":"base","tree":"tree"}),|_|{
 ["clear","queued","queued","fixed"].iter().enumerate().map(|(i,mark)| json!({"reviewer":"bugs","id":i.to_string(),"key":format!("bugs/{i}"),"severity":if i==0{"critical"}else{"major"},"kind":"bug","title":text,"sections":{"cause":text},"suggestion":text,"mark":mark,"note":text})).collect()
 })
}

#[test]
fn branch_folders_are_distinct_and_bounded() {
    for (branch, expected) in [
        ("Main", "%4Dain"),
        (".dot", "%2Edot"),
        ("a.b", "a.b"),
        ("", "detached~"),
        ("a/b", "a%2Fb"),
    ] {
        assert_eq!(branch_folder(branch), expected);
    }
    let long = "a".repeat(249);
    let folders = ["a", "b"].map(|suffix| branch_folder(&format!("{long}{suffix}")));
    assert_ne!(folders[0], folders[1]);
    assert!(folders.iter().all(|f| f.len() <= 240 && f.contains('~')));
}

#[test]
fn initialization_and_ownership_guards() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().to_str().unwrap();
    let root = dir.path().join(".bb");
    fs::create_dir(&root)?;
    fs::write(root.join("existing.txt"), "keep")?;
    let rejects = |message: &str| {
        assert!(
            initialize_worktree(repo)
                .unwrap_err()
                .to_string()
                .contains(message)
        )
    };
    rejects("Refusing to hide existing files");
    assert!(!root.join(".gitignore").exists());
    fs::write(root.join(".gitignore"), "other")?;
    rejects("Unexpected .bb/.gitignore");
    fs::write(root.join(".gitignore"), "*\n")?;
    fs::write(root.join("worktree-id"), "invalid")?;
    rejects("Invalid .bb/worktree-id");
    let db = Db::temporary()?;
    let store = scope(&db, "main", Mode::Branch);
    seed(&store, "first")?;
    let path = db.root("repo").join("reviews/branch/main/review.json");
    let original: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for key in ["branch", "worktree_id"] {
        let mut state = original.clone();
        state[key] = json!("other");
        fs::write(&path, state.to_string())?;
        for error in [
            store.read(|_| Ok(())).unwrap_err(),
            db.review_summary("repo", Some("main")).unwrap_err(),
        ] {
            assert!(
                error
                    .to_string()
                    .contains("Review belongs to another checkout or branch")
            );
        }
    }
    Ok(())
}

#[test]
fn summary_combines_modes_and_filters_branches() -> Result<()> {
    let db = Db::temporary()?;
    let main = scope(&db, "main", Mode::Branch);
    let other = scope(&db, "main", Mode::Uncommitted);
    seed(&main, "one")?;
    let reviewed = main.read(|s| Ok(s.reviews["bugs"]["reviewedAt"].as_u64()))?;
    let first = reserve(&main, "two", "a", 60000)?;
    main.review_phase(&[&first], "first")?;
    main.write(|s| claims::insert(s, "claim", now() + 60000, &[json!({"key":"bugs/1"})]))?;
    let failed = reserve(&other, "bad", "failed", 60000)?;
    other.fail_review(&failed, "error")?;
    reserve(&other, "old", "expired", 60000)?;
    other.write(|s| {
        s.jobs.get_mut("expired").unwrap().lease.lease_expires_at = 0;
        Ok(())
    })?;
    let last = reserve(&other, "three", "b", 120000)?;
    other.review_phase(&[&last], "last")?;
    for (store, id, time, runner) in [(&main, "two", 10, "a"), (&other, "three", 20, "b")] {
        store.record_review_usage(&json!({"batch":id,"batchStartedAt":time,"runner":runner}))?;
    }
    for branch in ["topic", "HEAD"] {
        reserve(&scope(&db, branch, Mode::Branch), "active", "test", 60000)?;
    }
    let summary = db.review_summary("repo", Some("main"))?;
    assert!(summary.has_active_work());
    assert_eq!(
        summary,
        ReviewSummary {
            open_findings: 3,
            critical_findings: 1,
            queued_findings: 1,
            fixing_findings: 1,
            active_fixes: 1,
            completed_reviews: 1,
            running_jobs: 2,
            failed_jobs: 1,
            latest_activity_at: reviewed,
            latest_runner: Some("b".into()),
            active_phase: Some("last".into()),
            reviewed_records: vec![ReviewedRecord {
                mode: Mode::Branch,
                reviewer: "bugs".into(),
                hash: "hash".into(),
                config_hash: "cfg".into(),
                base: "base".into(),
                tree: Some("tree".into())
            }]
        }
    );
    for filter in [None, Some("")] {
        assert_eq!(
            db.review_summary("repo", filter)?,
            ReviewSummary {
                running_jobs: 4,
                ..summary.clone()
            }
        );
    }
    assert_eq!(
        db.review_summary("repo", Some("HEAD"))?,
        ReviewSummary {
            running_jobs: 1,
            active_phase: Some("Queued".into()),
            ..Default::default()
        }
    );
    Ok(())
}

#[test]
fn markdown_roundtrip_and_concurrent_edit() -> Result<()> {
    let db = Db::temporary()?;
    let store = scope(&db, "main", Mode::Branch);
    seed(&store, "one")?;
    let path = db
        .root("repo")
        .join("reviews/branch/main/runs/one/bugs/0.md");
    let extra = path.with_file_name("extra.md");
    fs::write(&extra, "keep")?;
    let error = store
        .write(|s| {
            let row = serde_json::to_value(&s.items[0].finding)?;
            for value in [
                &row["title"],
                &row["sections"]["cause"],
                &row["suggestion"],
                &row["note"],
            ] {
                assert_eq!(
                    value,
                    "first\n\n## Subheading\n\\## Escaped\n\n## Notes\nend"
                );
            }
            s.items[0].decide("fixed");
            fs::write(&path, "editor")?;
            Ok(())
        })
        .unwrap_err();
    assert!(error.to_string().contains("modified finding"));
    assert_eq!(fs::read_to_string(path)?, "editor");
    assert_eq!(fs::read_to_string(extra)?, "keep");
    Ok(())
}

#[test]
fn flat_snapshot_is_imported_once_with_original_usage_batches() -> Result<()> {
    let db = Db::temporary()?;
    let store = scope(&db, "main", Mode::Branch);
    let dir = store.write(|s| Ok(s.dir.clone()))?;
    let path = dir.join("review.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    state.as_object_mut().unwrap().remove("latest");
    state["reviews"] = json!({"bugs":{"hash":"old","reviewedAt":100}});
    state["latest_batch"] = json!("second");
    state["usage"] = json!([{"batch":"first","time":1},{"batch":"second","time":2}]);
    let item = records::Item::new(serde_json::from_value(
        json!({"reviewer":"bugs","id":"a","key":"bugs/a","severity":"major","kind":"bug","title":"original","mark":"fixed","sections":{},"note":"keep"}),
    )?);
    state["documents"] = json!([item.document()?]);
    fs::create_dir(dir.join("bugs"))?;
    fs::write(dir.join("bugs/a.md"), item.markdown()?)?;
    fs::write(&path, state.to_string())?;
    assert_eq!(store.comparison_records(false)?.usage.len(), 1);
    assert!(!dir.join("runs").exists());
    store.write(|_| Ok(()))?;
    assert_eq!(
        fs::read_to_string(dir.join("runs/imported/bugs/a.md"))?,
        item.markdown()?
    );
    assert!(!dir.join("bugs/a.md").exists());
    assert_eq!(
        store.usage(false)?,
        state["usage"].as_array().unwrap().clone()
    );
    assert_eq!(store.usage(true)?, vec![state["usage"][1].clone()]);
    let lease = reserve(&store, "new", "bugs", 60000)?;
    store.cancel_reviewers(&[], true)?;
    assert!(
        store
            .save_review(&lease, "bugs", &json!({}), |_| vec![])
            .is_err()
    );
    let run: Value = serde_json::from_slice(&fs::read(dir.join("runs/new/run.json"))?)?;
    assert_eq!(run["reviewers"]["bugs"]["status"], "cancelled");
    assert!(run["finishedAt"].is_number());
    assert_eq!(store.comparison_records(false)?.findings[0].mark, "fixed");
    Ok(())
}
