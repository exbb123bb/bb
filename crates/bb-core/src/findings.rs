use crate::{domain::Mark, git, store::Store};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashSet;

pub fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn untracked(store: &Store, repo: &str) -> Result<HashSet<String>> {
    let paths = store.finding_paths()?;
    git::untracked(repo, &paths)
}

pub fn update(
    store: &Store,
    ids: &[String],
    mark: Option<Mark>,
    note: Option<&str>,
    if_clear: bool,
) -> Result<Value> {
    guarded_update(store, ids, mark, note, if_clear, &[])
}

pub fn guarded_update(
    store: &Store,
    ids: &[String],
    mark: Option<Mark>,
    note: Option<&str>,
    if_clear: bool,
    expected: &[Value],
) -> Result<Value> {
    store.update_findings(ids, mark, note, if_clear, expected)
}

pub fn delete(store: &Store, ids: &[String]) -> Result<Value> {
    guarded_delete(store, ids, &[])
}

pub fn guarded_delete(store: &Store, ids: &[String], expected: &[Value]) -> Result<Value> {
    store.delete_findings(ids, expected)
}
