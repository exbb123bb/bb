use crate::domain::Choose;
use anyhow::{Result, anyhow, ensure};
use serde_json::Value;
use std::collections::HashSet;

pub(super) fn select(mut list: Vec<Value>, choice: &Choose) -> Result<Vec<Value>> {
    let sel = &choice.selection;
    list.retain(|i| {
        i["unavailable"] != true
            && choice.reviewer.as_ref().is_none_or(|r| i["reviewer"] == *r)
            && (i["mark"] == "queued" || (!sel.queued && i["mark"] == "clear"))
    });
    if sel.all || sel.queued {
        return Ok(list);
    }
    let mut seen = HashSet::new();
    sel.ids
        .iter()
        .map(|spec| {
            let (key, revision) = spec
                .split_once('@')
                .map_or((spec.as_str(), None), |(k, v)| (k, Some(v)));
            ensure!(seen.insert(key), "Duplicate finding: {key}");
            let item = list
                .iter()
                .find(|i| i["key"] == key)
                .ok_or_else(|| anyhow!("Unknown or unavailable finding: {key}"))?;
            ensure!(
                revision.is_none_or(|rev| item["revision"] == rev),
                "Feedback changed. Refresh and retry."
            );
            Ok(item.clone())
        })
        .collect()
}

pub fn queued(list: &[Value]) -> Vec<String> {
    list.iter()
        .filter(|i| i["mark"] == "queued" && i["unavailable"] != true)
        .map(|i| {
            format!(
                "{}@{}",
                i["key"].as_str().unwrap_or_default(),
                i["revision"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

pub(super) fn verify_queue(list: &[Value], expected: &[String]) -> Result<()> {
    ensure!(
        !expected.is_empty() && queued(list) == expected,
        "Queue changed. Refresh and retry."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Selection;
    use serde_json::json;

    fn item(key: &str, reviewer: &str, mark: &str, rev: &str, unavailable: bool) -> Value {
        json!({
            "key": key,
            "reviewer": reviewer,
            "mark": mark,
            "revision": rev,
            "unavailable": unavailable,
        })
    }

    fn choose(queued: bool, all: bool, ids: &[&str], reviewer: Option<&str>) -> Choose {
        Choose {
            selection: Selection {
                queued,
                all,
                ids: ids.iter().map(|s| (*s).to_owned()).collect(),
            },
            reviewer: reviewer.map(str::to_owned),
        }
    }

    #[test]
    fn select_filters_unavailable_reviewer_and_marks() {
        let list = vec![
            item("a/1", "a", "queued", "r1", false),
            item("a/2", "a", "clear", "r2", false),
            item("a/3", "a", "dismissed", "r3", false),
            item("a/4", "a", "fixed", "r4", false),
            item("a/5", "a", "fixing", "r5", false),
            item("a/6", "a", "queued", "r6", true),
            item("b/1", "b", "queued", "r7", false),
        ];

        let all = select(list.clone(), &choose(false, true, &[], None)).unwrap();
        let all_keys: Vec<_> = all.iter().map(|i| i["key"].as_str().unwrap()).collect();
        assert_eq!(all_keys, vec!["a/1", "a/2", "b/1"]);

        let queued_only = select(list.clone(), &choose(true, false, &[], None)).unwrap();
        let queued_keys: Vec<_> = queued_only
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        assert_eq!(queued_keys, vec!["a/1", "b/1"]);

        let by_reviewer = select(list, &choose(false, true, &[], Some("a"))).unwrap();
        let rev_keys: Vec<_> = by_reviewer
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        assert_eq!(rev_keys, vec!["a/1", "a/2"]);
    }

    #[test]
    fn select_ids_preserves_order_and_checks_revisions_and_duplicates() {
        let list = vec![
            item("a/1", "a", "queued", "r1", false),
            item("b/2", "b", "clear", "r2", false),
            item("c/3", "c", "queued", "r3", true),
        ];

        let picked = select(
            list.clone(),
            &choose(false, false, &["b/2@r2", "a/1"], None),
        )
        .unwrap();
        let keys: Vec<_> = picked.iter().map(|i| i["key"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["b/2", "a/1"]);

        let dup_err = select(
            list.clone(),
            &choose(false, false, &["a/1", "a/1@r1"], None),
        )
        .unwrap_err();
        assert_eq!(dup_err.to_string(), "Duplicate finding: a/1");

        let unknown_err =
            select(list.clone(), &choose(false, false, &["missing/1"], None)).unwrap_err();
        assert_eq!(
            unknown_err.to_string(),
            "Unknown or unavailable finding: missing/1"
        );

        let unavail_err = select(list.clone(), &choose(false, false, &["c/3"], None)).unwrap_err();
        assert_eq!(
            unavail_err.to_string(),
            "Unknown or unavailable finding: c/3"
        );

        let rev_err = select(list, &choose(false, false, &["a/1@stale"], None)).unwrap_err();
        assert_eq!(rev_err.to_string(), "Feedback changed. Refresh and retry.");
    }

    #[test]
    fn queued_and_verify_queue_exclude_unavailable_and_detect_drift() {
        let list = vec![
            item("a/1", "a", "queued", "r1", false),
            item("a/2", "a", "queued", "r2", true),
            item("b/1", "b", "clear", "r3", false),
            item("b/2", "b", "queued", "r4", false),
        ];
        assert_eq!(queued(&list), vec!["a/1@r1", "b/2@r4"]);
        assert!(verify_queue(&list, &["a/1@r1".into(), "b/2@r4".into()]).is_ok());

        assert_eq!(
            verify_queue(&[], &[]).unwrap_err().to_string(),
            "Queue changed. Refresh and retry."
        );
        assert_eq!(
            verify_queue(&list, &["b/2@r4".into(), "a/1@r1".into()])
                .unwrap_err()
                .to_string(),
            "Queue changed. Refresh and retry."
        );
        assert_eq!(
            verify_queue(&list, &["a/1@r1".into(), "b/2@other".into()])
                .unwrap_err()
                .to_string(),
            "Queue changed. Refresh and retry."
        );
    }
}
