use super::*;
use serde_json::Map;

#[derive(Clone)]
pub(super) struct Finding {
    pub(super) mode: Mode,
    pub(super) title: String,
    pub(super) reviewer: String,
    pub(super) severity: String,
    pub(super) mark: String,
    pub(super) unavailable: bool,
    pub(super) guard: Value,
}

impl Finding {
    pub(super) fn new(mode: Mode, scope: &Value, mut guard: Value) -> Self {
        guard["scope"] = scope.clone();
        guard["mode"] = json!(mode);
        Self {
            mode,
            title: s(&guard["title"]).into(),
            reviewer: s(&guard["reviewer"]).into(),
            severity: s(&guard["severity"]).into(),
            mark: s(&guard["mark"]).into(),
            unavailable: guard["unavailable"] == true,
            guard,
        }
    }

    pub(super) fn note(&self) -> &str {
        s(&self.guard["note"])
    }

    pub(super) fn set_note(&mut self, note: &str) {
        self.guard["note"] = json!(note);
    }

    pub(super) fn identity(&self) -> (&str, &str) {
        (s(&self.guard["scope"]), s(&self.guard["key"]))
    }

    pub(super) fn eligible(&self) -> bool {
        self.mark == "clear" && !self.unavailable
    }

    pub(super) fn sections(&self) -> Option<&Map<String, Value>> {
        self.guard["sections"].as_object()
    }

    pub(super) fn suggestion(&self) -> Option<&str> {
        self.guard["suggestion"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
    }
}

pub(super) struct Job<'a> {
    pub(super) mode: Mode,
    pub(super) name: &'a str,
    pub(super) id: Option<&'a str>,
    pub(super) phase: &'a str,
    pub(super) failure: Option<&'a str>,
    pub(super) running: bool,
    pub(super) ran: bool,
    pub(super) stale: bool,
}

impl<'a> Job<'a> {
    pub(super) fn new(mode: Mode, row: &'a Value) -> Self {
        Self {
            mode,
            name: s(&row["name"]),
            id: row["job"].as_str(),
            phase: s(&row["phase"]),
            failure: row["failure"].as_str(),
            running: row["running"] == true,
            ran: row["ran"] == true,
            stale: row["stale"] == true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finding_eligible_requires_clear_mark_and_available() {
        let scope = json!("scope-1");
        let clear = Finding::new(
            Mode::Branch,
            &scope,
            json!({"mark": "clear", "unavailable": false}),
        );
        assert!(clear.eligible());

        let unavailable = Finding::new(
            Mode::Branch,
            &scope,
            json!({"mark": "clear", "unavailable": true}),
        );
        assert!(!unavailable.eligible());

        for mark in ["queued", "fixing", "fixed", "dismissed"] {
            let f = Finding::new(
                Mode::Branch,
                &scope,
                json!({"mark": mark, "unavailable": false}),
            );
            assert!(!f.eligible(), "mark {mark:?} should not be eligible");
        }
    }

    #[test]
    fn finding_suggestion_returns_none_for_missing_or_whitespace_only() {
        let scope = json!("scope-1");
        let none = Finding::new(Mode::Branch, &scope, json!({}));
        assert_eq!(none.suggestion(), None);

        let blank = Finding::new(Mode::Branch, &scope, json!({"suggestion": "  \n\t "}));
        assert_eq!(blank.suggestion(), None);

        let present = Finding::new(Mode::Branch, &scope, json!({"suggestion": "Use a map"}));
        assert_eq!(present.suggestion(), Some("Use a map"));
    }
}
