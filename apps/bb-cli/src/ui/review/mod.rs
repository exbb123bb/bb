use super::*;
use notes::Draft;
mod fix;
mod input;
mod models;
mod notes;
use data::Snapshot;
use models::{Finding, Job};
mod view;

pub(super) use view::draw_panel;

#[derive(Default, PartialEq)]
enum Panel {
    #[default]
    List,
    Actions,

    Modes,

    Queues,
    Preview,
    Receipt,
    Coverage,
}

#[derive(Default)]
pub(super) struct Review {
    spinner: usize,
    reviewers: bool,
    collapsed: bool,
    cursor: usize,
    rows: Vec<Finding>,
    mode: usize,
    excluded: std::collections::HashSet<String>,
    index: usize,
    detail: bool,
    offset: usize,
    panel: Panel,
    pos: usize,
    choices: Vec<String>,
    queue_modes: Vec<Mode>,
    preview_mode: Option<Mode>,
    draft: Option<Draft>,
    preview: Value,
    profile: Agent,
    hosts: Vec<launch::Host>,
    host: usize,
    receipt: String,
    fallback: bool,
    pending: Option<mpsc::Receiver<(u64, String, String, String)>>,
    cached: Option<(String, String)>,
    excerpt: Option<(String, String)>,
}

const ACTIONS: &[(char, &str)] = &[
    ('p', "Previous worktree"),
    ('b', "Focus reviewers"),
    ('B', "Expand / collapse reviewers"),
    ('m', "Next comparison"),
    ('r', "Run selected"),
    ('w', "Coverage warnings"),
    ('f', "Toggle queue"),
    ('d', "Toggle dismissed"),
    ('c', "Clear decision"),
    ('D', "Delete finding"),
    ('a', "Queue all"),
    ('n', "Edit note"),
    ('e', "Toggle file diff"),
    ('v', "Fix queued…"),
    ('u', "Refresh"),
    ('q', "Quit"),
];

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

impl Ui {
    pub(super) fn animate_review(&mut self) -> bool {
        if self.tab != Tab::Review
            || !self.review.is_list()
            || !items(&self.snap()["reviewers"])
                .iter()
                .any(|r| r["running"] == true)
        {
            return false;
        }
        self.review.spinner = (self.review.spinner + 1) % SPINNER.len();
        true
    }
}

impl Review {
    pub(super) fn invalidate_diff(&mut self) {
        self.cached = None;
        self.excerpt = None;
    }

    pub(super) fn show_list(&mut self) {
        self.panel = Panel::List;
        self.pos = 0;
    }

    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn is_list(&self) -> bool {
        self.panel == Panel::List && !self.editing()
    }
}

impl Ui {
    pub(super) fn save_nav(&mut self) {
        let key = self.repo().to_owned();
        if key.is_empty() {
            return;
        }
        let finding = self.row().ok().map(|r| {
            let (sc, k) = r.identity();
            (sc.to_owned(), k.to_owned())
        });
        self.nav.insert(
            key,
            NavState {
                mode: self.review.mode,
                excluded: self.review.excluded.clone(),
                finding,
                offset: self.review.offset,
                detail: self.review.detail,
            },
        );
    }
    fn snap(&self) -> &Value {
        self.snapshot.comparison(MODES[self.review.mode])
    }
    fn row(&self) -> Result<&Finding> {
        self.review
            .rows
            .get(self.review.index)
            .context("No selected finding")
    }
    pub(super) fn accept(&mut self, data: Snapshot) -> bool {
        if let Some(nav) = self.pending_restore.take() {
            self.review.mode = nav.mode.min(MODES.len().saturating_sub(1));
            self.review.excluded = nav.excluded;
            self.review.offset = nav.offset;
            self.review.detail = nav.detail;
            self.review.index = 0;
            self.snapshot = data;
            self.rebuild();
            if let Some((sc, k)) = nav.finding
                && let Some(pos) = self
                    .review
                    .rows
                    .iter()
                    .position(|r| r.identity() == (sc.as_str(), k.as_str()))
            {
                self.review.index = pos;
            }
            return true;
        }
        if self.snapshot == data {
            return false;
        }
        if self.snapshot.branch != data.branch || self.snapshot.repo != data.repo {
            self.review.mode = if data.comparison(Mode::Branch)["scope"].is_null() {
                2
            } else {
                0
            };
            self.review.excluded.clear();
            self.review.cursor = 0;
            self.review.reviewers = false;
            self.review.index = 0;
            self.review.offset = 0;
            self.review.excerpt = None;
            if self.tab == Tab::Review {
                self.review.panel = Panel::List;
            }
        }
        self.snapshot = data;
        self.rebuild();
        true
    }
    fn rebuild(&mut self) {
        let data = &self.snapshot;
        let mut rows = vec![];
        for m in MODES {
            let snap = data.comparison(m);
            for r in items(&snap["findings"]) {
                rows.push(Finding::new(m, &snap["scope"], r.clone()));
            }
        }
        rows.sort_by_key(|r| match r.severity.as_str() {
            "critical" => 0,
            "major" => 1,
            "minor" => 2,
            _ => 3,
        });
        self.review.index = self
            .row()
            .ok()
            .and_then(|old| rows.iter().position(|r| old.identity() == r.identity()))
            .unwrap_or(self.review.index.min(rows.len().saturating_sub(1)));
        if self.review.excerpt.as_ref().is_some_and(|(key, _)| {
            rows.get(self.review.index)
                .is_none_or(|r| *key != excerpt_key(data.comparison(r.mode), &r.guard))
        }) {
            self.review.excerpt = None;
        }
        self.review.rows = rows;
        self.review.cursor = self.review.cursor.min(self.jobs().len().saturating_sub(1));

        self.review.pos = self.review.pos.min(self.review_count().saturating_sub(1));
    }
    fn queued_modes(&self) -> Vec<Mode> {
        MODES
            .into_iter()
            .filter(|mode| {
                items(&self.snapshot.comparison(*mode)["findings"])
                    .iter()
                    .any(|r| r["mark"] == "queued")
            })
            .collect()
    }

    fn jobs(&self) -> Vec<Job<'_>> {
        let comparison = self.snap();
        if comparison["error"].is_string() {
            return vec![];
        }
        items(&comparison["reviewers"])
            .iter()
            .map(|row| Job::new(MODES[self.review.mode], row))
            .collect()
    }
    fn review_count(&self) -> usize {
        match self.review.panel {
            Panel::List => self.review.rows.len(),

            Panel::Actions => ACTIONS.len(),
            Panel::Modes => MODES.len(),
            Panel::Queues => self.review.choices.len(),
            Panel::Preview | Panel::Receipt | Panel::Coverage => usize::MAX,
        }
    }
    fn move_by(&mut self, delta: isize) {
        let n = self.review_count();
        if self.review.panel == Panel::List && self.review.reviewers {
            self.review.cursor = self
                .review
                .cursor
                .saturating_add_signed(delta)
                .min(self.jobs().len().saturating_sub(1));
        } else if self.review.panel == Panel::List && self.review.detail {
            self.review.offset = self.review.offset.saturating_add_signed(delta);
        } else if self.review.panel == Panel::List {
            self.select(
                self.review
                    .index
                    .saturating_add_signed(delta)
                    .min(n.saturating_sub(1)),
            );
        } else {
            self.review.pos = self
                .review
                .pos
                .saturating_add_signed(delta)
                .min(n.saturating_sub(1));
        }
    }
    fn select(&mut self, i: usize) {
        self.review.index = i;
        self.review.offset = 0;
        self.review.detail = false;
        self.review.excerpt = None;
    }
    fn apply_rows(&mut self, mode: Mode, updated: Value) {
        // Keep the status-only path and freshness flags until the next Git poll.
        let current = items(&self.snapshot.comparison(mode)["findings"]);
        let by_key: std::collections::HashMap<_, _> =
            items(&updated).iter().map(|r| (s(&r["key"]), r)).collect();
        let mut rows = current.to_vec();
        rows.retain(|r| by_key.contains_key(s(&r["key"])));
        for r in &mut rows {
            if let Some(new) = by_key.get(s(&r["key"]))
                && new["content"] == r["content"]
            {
                for k in ["mark", "note", "revision"] {
                    r[k] = new[k].clone();
                }
            }
        }
        self.snapshot.replace_findings(mode, rows);
        self.rebuild();
        self.refresh();
    }
    fn mark(&mut self, key: char) -> Result<()> {
        let row = self.row()?.clone();
        let mark = next_mark(&row.mark, key);
        let updated = data::update(
            self.repo(),
            self.snapshot.comparison(row.mode),
            std::slice::from_ref(&row.guard),
            Some(mark),
            None,
            false,
        )?;
        self.apply_rows(row.mode, updated);
        if !matches!(mark, Mark::Clear)
            && let Some(i) = next_eligible_index(&self.review.rows, self.review.index)
        {
            self.select(i);
        }
        self.message = "Saved".into();
        Ok(())
    }
    fn delete_finding(&mut self) -> Result<()> {
        let row = self.row()?.clone();
        let updated = data::delete(
            self.repo(),
            self.snapshot.comparison(row.mode),
            std::slice::from_ref(&row.guard),
        )?;
        self.review.offset = 0;
        self.apply_rows(row.mode, updated);
        self.message = "Deleted".into();
        Ok(())
    }
}
fn next_mark(current: &str, key: char) -> Mark {
    match key {
        'f' if !matches!(current, "queued" | "fixing" | "fixed") => Mark::Queued,
        'd' if current != "dismissed" => Mark::Dismissed,
        _ => Mark::Clear,
    }
}

fn next_eligible_index(rows: &[Finding], current: usize) -> Option<usize> {
    (current + 1..rows.len())
        .chain(0..current)
        .find(|i| rows[*i].eligible())
}

fn excerpt_key(snap: &Value, row: &Value) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        row["scope"], snap["hash"], row["key"], row["file"], row["line"]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_scoped_and_reviewer_choices_never_limit_the_fix_queue() {
        let mut ui = Ui::default();
        let mut state = json!({
            "branchName":"feature",
            "branch":{"scope":"a","findings":[
                {"reviewer":"one","key":"one/x","severity":"minor","mark":"queued","revision":"r1"},
                {"reviewer":"two","key":"two/y","severity":"critical","mark":"queued","revision":"r2"},
                {"reviewer":"two","key":"two/z","severity":"info","mark":"queued","unavailable":true}
            ]},
            "uncommitted":{"scope":"b","findings":[
                {"reviewer":"one","key":"one/x","severity":"major","mark":"queued","revision":"r3"}
            ]}
        });
        ui.accept(Snapshot::fixture(state.clone()));
        assert_eq!(ui.review.mode, 0);
        assert_eq!(ui.review.rows[0].severity, "critical");
        ui.select(1);
        state["branch"]["findings"][0]["severity"] = json!("critical");
        ui.review.excluded.insert("one".into());
        ui.accept(Snapshot::fixture(state));
        assert_eq!(ui.review.rows.len(), 4);
        assert_eq!(ui.row().unwrap().identity(), ("b", "one/x"));
        assert_eq!(ui.queued_modes(), [Mode::Branch, Mode::Uncommitted]);
        assert_eq!(
            crate::fix::queued(items(&ui.snap()["findings"])),
            ["one/x@r1", "two/y@r2"]
        );
    }
    #[test]
    fn nav_state_saves_and_restores_selected_finding_across_worktrees() {
        let mut ui = Ui {
            active_repo: "/wt/one".into(),
            ..Ui::default()
        };
        let state_one = json!({
            "repo": "/wt/one",
            "branchName": "one",
            "branch": {"scope": "s1", "findings": [
                {"reviewer": "a", "key": "a/1", "severity": "critical", "mark": "clear", "revision": "r1"},
                {"reviewer": "b", "key": "b/2", "severity": "minor", "mark": "clear", "revision": "r2"}
            ]}
        });
        ui.accept(Snapshot::fixture(state_one.clone()));
        ui.select(1);
        ui.review.offset = 7;
        ui.review.detail = true;
        ui.save_nav();

        // Simulate switching to another worktree and back.
        ui.active_repo = "/wt/two".into();
        ui.accept(Snapshot::fixture(json!({
            "repo": "/wt/two",
            "branchName": "two",
            "branch": {"scope": "s2", "findings": []}
        })));
        assert_eq!(ui.review.index, 0);
        assert_eq!(ui.review.offset, 0);

        ui.active_repo = "/wt/one".into();
        ui.pending_restore = ui.nav.get("/wt/one").cloned();
        ui.accept(Snapshot::fixture(state_one.clone()));
        assert_eq!(ui.row().unwrap().identity(), ("s1", "b/2"));
        assert_eq!(ui.review.offset, 7);
        assert!(ui.review.detail);
        assert!(!ui.accept(Snapshot::fixture(state_one)));
    }

    #[test]
    fn accept_branch_change_resets_mode_selection_offset_excerpt_and_panel_only_on_review_tab() {
        let mut ui = Ui {
            tab: Tab::Review,
            ..Ui::default()
        };
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "main",
            "branch": {"scope": "s1", "findings": []}
        })));
        ui.review.excluded.insert("alpha".into());
        ui.review.offset = 9;
        ui.review.excerpt = Some(("k".into(), "diff".into()));
        ui.review.panel = Panel::Actions;

        // Branch change with null Branch scope selects mode 2 and resets panel on Tab::Review.
        assert!(ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "detached",
            "branch": {"scope": null, "findings": []}
        }))));
        assert_eq!(ui.review.mode, 2);
        assert!(ui.review.excluded.is_empty());
        assert_eq!(ui.review.offset, 0);
        assert!(ui.review.excerpt.is_none());
        assert!(ui.review.panel == Panel::List);

        // When not on Tab::Review, branch change preserves review.panel.
        ui.tab = Tab::Changes;
        ui.review.panel = Panel::Actions;
        assert!(ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "branch": {"scope": "s2", "findings": []}
        }))));
        assert_eq!(ui.review.mode, 0);
        assert!(ui.review.panel == Panel::Actions);
    }

    #[test]
    fn jobs_excludes_errored_comparisons_and_keeps_stable_order() {
        let mut ui = Ui::default();
        ui.accept(Snapshot::fixture(json!({
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "reviewers": [
                    {"name": "idle", "running": false, "ran": false},
                    {"name": "done", "running": false, "ran": true},
                    {"name": "failed", "running": false, "ran": true, "failure": "boom"},
                    {"name": "active", "running": true, "ran": false}
                ]
            },
            "uncommitted": {
                "error": "git failed",
                "reviewers": [
                    {"name": "ignored", "running": true}
                ]
            }
        })));

        let names: Vec<_> = ui.jobs().into_iter().map(|j| j.name).collect();
        assert_eq!(names, ["idle", "done", "failed", "active"]);
    }

    #[test]
    fn apply_rows_drops_deleted_keys_and_updates_only_matching_content() {
        let mut ui = Ui::default();
        ui.accept(Snapshot::fixture(json!({
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "findings": [
                    {"reviewer": "a", "key": "k1", "content": "c1", "mark": "clear", "note": "", "revision": "r1"},
                    {"reviewer": "a", "key": "k2", "content": "c2", "mark": "clear", "note": "old", "revision": "r1"},
                    {"reviewer": "a", "key": "k3", "content": "c3", "mark": "clear", "note": "", "revision": "r1"}
                ]
            }
        })));

        ui.apply_rows(
            Mode::Branch,
            json!([
                {"key": "k1", "content": "c1", "mark": "queued", "note": "updated", "revision": "r2"},
                {"key": "k2", "content": "c2-changed", "mark": "dismissed", "note": "ignored", "revision": "r9"}
            ]),
        );

        let findings = items(&ui.snapshot.comparison(Mode::Branch)["findings"]);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0]["key"], "k1");
        assert_eq!(findings[0]["mark"], "queued");
        assert_eq!(findings[0]["note"], "updated");
        assert_eq!(findings[0]["revision"], "r2");
        assert_eq!(findings[1]["key"], "k2");
        assert_eq!(findings[1]["mark"], "clear");
        assert_eq!(findings[1]["note"], "old");
        assert_eq!(findings[1]["revision"], "r1");
    }

    #[test]
    fn next_mark_toggles_and_next_eligible_index_wraps_around() {
        assert_eq!(next_mark("clear", 'f'), Mark::Queued);
        assert_eq!(next_mark("dismissed", 'f'), Mark::Queued);
        assert_eq!(next_mark("queued", 'f'), Mark::Clear);
        assert_eq!(next_mark("fixing", 'f'), Mark::Clear);
        assert_eq!(next_mark("fixed", 'f'), Mark::Clear);
        assert_eq!(next_mark("clear", 'd'), Mark::Dismissed);
        assert_eq!(next_mark("dismissed", 'd'), Mark::Clear);
        assert_eq!(next_mark("queued", 'c'), Mark::Clear);

        let scope = json!("s1");
        let rows = vec![
            Finding::new(
                Mode::Branch,
                &scope,
                json!({"mark": "clear", "unavailable": false}),
            ),
            Finding::new(
                Mode::Branch,
                &scope,
                json!({"mark": "dismissed", "unavailable": false}),
            ),
            Finding::new(
                Mode::Branch,
                &scope,
                json!({"mark": "queued", "unavailable": false}),
            ),
        ];
        // From index 2, wraps around to index 0.
        assert_eq!(next_eligible_index(&rows, 2), Some(0));
        // From index 0, no other eligible row exists.
        assert_eq!(next_eligible_index(&rows, 0), None);
    }
}
