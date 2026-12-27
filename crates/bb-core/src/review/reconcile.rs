use super::plan::Job;
use crate::domain::Context;
use crate::findings::items;
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

pub(super) fn reconcile(
    name: &str,
    current: &[Value],
    previous: &[Value],
    comments: Vec<Value>,
) -> Vec<Value> {
    let mut used: HashSet<String> = current
        .iter()
        .chain(previous)
        .filter_map(|item| item["id"].as_str())
        .map(str::to_owned)
        .collect();
    comments
        .into_iter()
        .map(|mut comment| {
            let existing = current.iter().find(|item| {
                comment["id"].is_string()
                    && item["id"] == comment["id"]
                    && item["file"] == comment["file"]
            });
            let id = existing
                .and_then(|item| item["id"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    loop {
                        let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
                        if used.insert(id.clone()) {
                            break id;
                        }
                    }
                });
            let mark = existing
                .and_then(|item| item["mark"].as_str())
                .unwrap_or("clear");
            let mark = if mark == "fixed"
                && previous
                    .iter()
                    .any(|item| item["id"] == id && item["mark"] == "fixed")
            {
                "clear"
            } else {
                mark
            };
            comment["id"] = json!(id);
            comment["key"] = json!(format!("{name}/{id}"));
            comment["reviewer"] = json!(name);
            comment["mark"] = json!(mark);
            comment["note"] = json!(
                existing
                    .and_then(|item| item["note"].as_str())
                    .unwrap_or_default()
            );
            comment
        })
        .collect()
}

pub(super) fn save(
    ctx: &Context,
    job: &Job,
    comments: Vec<Value>,
    session: Option<String>,
) -> Result<()> {
    let name = job.name();
    let review = json!({
        "hash": ctx.hash,
        "base": ctx.target.base,
        "tree": ctx.target.tree,
        "config": job.config,
        "sessionId": session
    });
    ctx.store.save_review(&job.lease, name, &review, |current| {
        reconcile(
            name,
            items(&current["items"]),
            items(&job.previous["items"]),
            comments,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_preserves_live_decisions_only_for_matching_ids_and_paths() {
        let previous = vec![
            json!({"id":"a","file":"a.rs","mark":"fixed"}),
            json!({"id":"b","file":"b.rs","mark":"queued"}),
        ];
        let current = vec![
            json!({"id":"a","file":"a.rs","mark":"fixed","note":"Still relevant"}),
            json!({"id":"b","file":"b.rs","mark":"fixed","note":"Fixed during review"}),
            json!({"id":"c","file":"c.rs","mark":"dismissed","note":"Different file"}),
        ];
        let items = reconcile(
            "bugs",
            &current,
            &previous,
            vec![
                json!({"id":"a","file":"a.rs"}),
                json!({"id":"b","file":"b.rs"}),
                json!({"id":"c","file":"d.rs"}),
                json!({"id":null,"file":null}),
            ],
        );
        assert_eq!(items[0]["key"], "bugs/a");
        assert_eq!(items[0]["mark"], "clear");
        assert_eq!(items[0]["note"], "Still relevant");
        assert_eq!(items[1]["mark"], "fixed");
        assert_eq!(items[1]["note"], "Fixed during review");
        assert_eq!(items[2]["mark"], "clear");
        assert_eq!(items[2]["note"], "");
        assert_ne!(items[2]["id"], "c");
        assert_ne!(items[2]["id"], items[3]["id"]);
        assert_eq!(items[3]["id"].as_str().unwrap().len(), 8);
    }

    #[test]
    fn reconcile_preserves_dismissed_queued_reviewer_null_file_and_avoids_previous_ids() {
        let previous = vec![json!({"id": "prev1234", "file": "x.rs", "mark": "clear"})];
        let current = vec![
            json!({"id": "d1111111", "file": null, "mark": "dismissed", "note": "wontfix"}),
            json!({"id": "q2222222", "file": "a.rs", "mark": "queued", "note": "fix soon"}),
        ];
        let items = reconcile(
            "sec",
            &current,
            &previous,
            vec![
                json!({"id": "d1111111", "file": null}),
                json!({"id": "q2222222", "file": "a.rs"}),
                json!({"id": "prev1234", "file": "x.rs"}),
            ],
        );
        assert_eq!(items[0]["reviewer"], "sec");
        assert_eq!(items[0]["mark"], "dismissed");
        assert_eq!(items[0]["note"], "wontfix");
        assert_eq!(items[1]["mark"], "queued");
        assert_eq!(items[1]["note"], "fix soon");
        assert_ne!(items[2]["id"], "prev1234");
        assert_eq!(items[2]["mark"], "clear");
    }
}
