use super::{Comparison, Store, records::Item};
use crate::domain::now;
use anyhow::{Result, anyhow, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Claim {
    id: String,
    pub until: u64,
    versions: BTreeMap<String, (i64, u64)>,
}
impl Claim {
    pub fn matches(&self, item: &Item) -> bool {
        self.versions.get(item.key()) == Some(&(item.version, item.decision))
    }
}
pub(crate) fn require_available(s: &Comparison) -> Result<()> {
    ensure!(s.claim.is_none(), "Feedback is already being sent or fixed");
    Ok(())
}
pub(crate) fn insert(s: &mut Comparison, id: &str, until: u64, items: &[Value]) -> Result<()> {
    require_available(s)?;
    let mut versions = BTreeMap::new();
    for row in items {
        let item = s
            .items
            .iter()
            .find(|i| row["key"] == i.key())
            .ok_or_else(|| anyhow!("Feedback changed. Refresh and retry."))?;
        versions.insert(item.key().to_owned(), (item.version, item.decision));
    }
    s.claim = Some(Claim {
        id: id.into(),
        until,
        versions,
    });
    Ok(())
}
pub(crate) fn renew(store: &Store, id: &str, lease: u64) -> Result<()> {
    store.write(|s| {
        let claim = s
            .claim
            .as_mut()
            .filter(|c| c.id == id)
            .ok_or_else(|| anyhow!("Fix claim expired"))?;
        claim.until = now() + lease;
        Ok(())
    })
}
pub(crate) fn complete(
    store: &Store,
    id: &str,
    mark: Option<&str>,
    done: &HashSet<String>,
) -> Result<()> {
    store.write(|s| {
        let claim = s
            .claim
            .take()
            .filter(|c| c.id == id)
            .ok_or_else(|| anyhow!("Fix claim expired"))?;
        for item in &mut s.items {
            if claim.matches(item) {
                let outcome = if done.contains(item.key()) {
                    Some("fixed")
                } else {
                    mark
                };
                if let Some(mark) = outcome.filter(|m| *m != item.finding.mark) {
                    item.decide(mark);
                }
            }
        }
        Ok(())
    })
}
