use super::*;
use std::collections::BTreeMap;

pub(super) struct CoverageSummary {
    pub(super) has_working_tree: bool,
    pub(super) untracked_files: Vec<String>,
    pub(super) excluded_all: BTreeMap<String, Vec<Mode>>,
    pub(super) reviewer_exclusions: BTreeMap<String, BTreeMap<String, Vec<Mode>>>,
}

fn noun(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

fn string_list(v: &Value) -> Vec<String> {
    items(v)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn format_modes(modes: &[Mode]) -> String {
    modes
        .iter()
        .map(|m| m.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn summarize(ui: &Ui) -> CoverageSummary {
    let mut has_working_tree = false;
    let mut untracked_files = Vec::new();
    for mode in [Mode::Branch, Mode::Uncommitted] {
        let snap = ui.snapshot.comparison(mode);
        if snap["error"].is_string() || !snap["coverage"].is_object() {
            continue;
        }
        has_working_tree = true;
        untracked_files = string_list(&snap["coverage"]["untrackedFiles"]);
        break;
    }

    let mut excluded_all: BTreeMap<String, Vec<Mode>> = BTreeMap::new();
    let mut reviewer_exclusions: BTreeMap<String, BTreeMap<String, Vec<Mode>>> = BTreeMap::new();

    for mode in MODES {
        let snap = ui.snapshot.comparison(mode);
        if snap["error"].is_string() || !snap["coverage"].is_object() {
            continue;
        }
        let cov = &snap["coverage"];
        for path in string_list(&cov["excludedFiles"]) {
            excluded_all.entry(path).or_default().push(mode);
        }
        for entry in items(&cov["reviewerExclusions"]) {
            let name = s(&entry["reviewer"]);
            if name.is_empty() {
                continue;
            }
            let files = string_list(&entry["files"]);
            if files.is_empty() {
                continue;
            }
            let by_path = reviewer_exclusions.entry(name.to_owned()).or_default();
            for path in files {
                by_path.entry(path).or_default().push(mode);
            }
        }
    }

    CoverageSummary {
        has_working_tree,
        untracked_files,
        excluded_all,
        reviewer_exclusions,
    }
}

pub(super) fn banner(ui: &Ui) -> Option<String> {
    let summary = summarize(ui);
    let untracked = summary.untracked_files.len();
    let excluded = if ui.review.filter.is_empty() {
        summary.excluded_all.len()
    } else {
        summary
            .reviewer_exclusions
            .get(&ui.review.filter)
            .map_or(0, BTreeMap::len)
    };
    match (untracked, excluded) {
        (0, 0) => None,
        (u, 0) => Some(format!("{u} untracked {} outside this review", noun(u))),
        (0, e) if ui.review.filter.is_empty() => Some(format!(
            "{e} tracked {} excluded by reviewer globs",
            noun(e)
        )),
        (0, e) => Some(format!(
            "{e} tracked {} excluded by {} globs",
            noun(e),
            ui.review.filter
        )),
        (u, e) => Some(format!(
            "{u} untracked outside review · {e} excluded by globs"
        )),
    }
}

pub(super) fn draw(f: &mut Frame, ui: &mut Ui) -> &'static str {
    f.dialog_title("Review coverage", BLUE);
    let summary = summarize(ui);
    let x = 2;
    let width = f.w.saturating_sub(4).max(1);
    let top = 2;
    let footer = f.h.saturating_sub(2);
    let visible = footer.saturating_sub(top);

    let mut rows: Vec<(String, crossterm::style::Color, bool)> = Vec::new();
    let push_wrapped = |rows: &mut Vec<_>, text: &str, color, bold| {
        for line in wrap(text, width) {
            rows.push((line, color, bold));
        }
    };

    push_wrapped(&mut rows, "Comparisons", BLUE, true);
    let mut any_mode = false;
    for mode in MODES {
        let snap = ui.snapshot.comparison(mode);
        if snap["error"].is_string() || !snap["coverage"].is_object() {
            continue;
        }
        any_mode = true;
        let cov = &snap["coverage"];
        let tracked = cov["trackedCount"].as_u64().unwrap_or(0) as usize;
        let reviewed = cov["reviewedCount"].as_u64().unwrap_or(0) as usize;
        let untracked = cov["untrackedCount"].as_u64().unwrap_or(0) as usize;
        let excluded = cov["excludedCount"].as_u64().unwrap_or(0) as usize;
        let mut parts = vec![format!(
            "{} · {tracked} tracked {} ({reviewed} reviewed)",
            mode.as_str(),
            noun(tracked)
        )];
        if !mode.includes_working_tree() {
            parts.push("commit only".into());
        } else if untracked > 0 {
            parts.push(format!("{untracked} untracked"));
        }
        if excluded > 0 {
            parts.push(format!("{excluded} excluded by globs"));
        }
        push_wrapped(
            &mut rows,
            &format!("  {}", parts.join(" · ")),
            if untracked > 0 || excluded > 0 {
                AMBER
            } else {
                MUTED
            },
            false,
        );
    }
    if !any_mode {
        push_wrapped(&mut rows, "  No active comparisons.", MUTED, false);
    }

    let untracked_count = summary.untracked_files.len();
    push_wrapped(&mut rows, "", TEXT, false);
    if !summary.has_working_tree {
        push_wrapped(
            &mut rows,
            "Untracked files outside this review",
            MUTED,
            true,
        );
        push_wrapped(
            &mut rows,
            "Working-tree coverage unavailable.",
            MUTED,
            false,
        );
    } else {
        push_wrapped(
            &mut rows,
            &format!("Untracked files outside this review ({untracked_count})"),
            if untracked_count > 0 { AMBER } else { SUCCESS },
            true,
        );
        if untracked_count > 0 {
            push_wrapped(
                &mut rows,
                "Absent from the tracked Git snapshot. Stage with `git add <path>` (or press C for Changes, then s to stage) and press u to refresh.",
                TEXT,
                false,
            );
            for path in &summary.untracked_files {
                let safe = crate::terminal::sanitize_terminal_path(path);
                push_wrapped(&mut rows, &format!("  • {safe}"), TEXT, false);
            }
        }
    }

    push_wrapped(&mut rows, "", TEXT, false);
    push_wrapped(
        &mut rows,
        "Excluded by reviewer globs (ignore-paths)",
        if summary.excluded_all.is_empty() {
            BLUE
        } else {
            AMBER
        },
        true,
    );
    if !summary.excluded_all.is_empty() || !summary.reviewer_exclusions.is_empty() {
        push_wrapped(
            &mut rows,
            "Tracked files in the snapshot skipped by reviewer ignore-paths globs. Adjust ignore-paths in reviewer frontmatter to include them.",
            MUTED,
            false,
        );
        if !summary.excluded_all.is_empty() {
            push_wrapped(
                &mut rows,
                &format!(
                    "Excluded by all reviewers ({}):",
                    summary.excluded_all.len()
                ),
                AMBER,
                true,
            );
            for (path, modes) in &summary.excluded_all {
                let safe = crate::terminal::sanitize_terminal_path(path);
                push_wrapped(
                    &mut rows,
                    &format!("  • {safe} ({})", format_modes(modes)),
                    TEXT,
                    false,
                );
            }
        }
        for (reviewer, by_path) in &summary.reviewer_exclusions {
            push_wrapped(
                &mut rows,
                &format!("{reviewer} ({}):", by_path.len()),
                BLUE,
                true,
            );
            for (path, modes) in by_path {
                let safe = crate::terminal::sanitize_terminal_path(path);
                push_wrapped(
                    &mut rows,
                    &format!("  • {safe} ({})", format_modes(modes)),
                    MUTED,
                    false,
                );
            }
        }
    } else {
        push_wrapped(
            &mut rows,
            "None · no tracked files excluded by reviewer globs.",
            MUTED,
            false,
        );
    }

    ui.review.pos = ui.review.pos.min(rows.len().saturating_sub(visible));
    for (i, (line, color, bold)) in rows.iter().skip(ui.review.pos).take(visible).enumerate() {
        if !line.is_empty() {
            f.bold(*bold);
            f.line(x, top + i, width, line, *color, None);
            f.bold(false);
        }
    }
    if rows.len() > visible {
        f.scrollbar(
            f.w.saturating_sub(1),
            top,
            visible,
            rows.len(),
            ui.review.pos,
        );
    }

    "j/k scroll · C Changes · u refresh"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::MouseEvent;

    fn left_click(x: usize, y: usize) -> Event {
        Event::Mouse(MouseEvent {
            kind: Mouse::Down(event::MouseButton::Left),
            column: x as u16,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn banner_panel_click_targets_and_stale_clean_review_guard() {
        let mut ui = Ui {
            tab: Tab::Review,
            ..Ui::default()
        };
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "fileCount": 2,
                "reviewers": [{"name": "reviewer-bugs", "ran": true, "stale": false}],
                "findings": [],
                "coverage": {
                    "trackedCount": 2,
                    "reviewedCount": 1,
                    "untrackedCount": 1,
                    "untrackedFiles": ["src/new_mod.rs"],
                    "excludedCount": 1,
                    "excludedFiles": ["README.md"],
                    "reviewerExclusions": [
                        {"reviewer": "reviewer-bugs", "count": 1, "files": ["README.md"]}
                    ]
                }
            },
            "last-commit": {
                "scope": "s2",
                "fileCount": 1,
                "reviewers": [],
                "findings": [],
                "coverage": {
                    "trackedCount": 1,
                    "reviewedCount": 0,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 0,
                    "excludedFiles": []
                }
            }
        })));

        assert_eq!(
            banner(&ui).as_deref(),
            Some("1 untracked outside review · 1 excluded by globs")
        );

        let frame = crate::ui::view::render(&mut ui, 100, 24);
        let text = frame.render_text();
        assert!(text.contains("1 untracked outside review · 1 excluded by globs"));
        assert!(text.contains("Show paths"));
        assert!(text.contains("Clean review · branch · 1 tracked file reviewed"));

        // Clicking the top banner row (row 1 relative to panel top = screen row 3) opens Panel::Coverage.
        assert_eq!(frame.hit(6, 3), Some(Hit::Key('w')));
        ui.review_input(left_click(6, 3), &frame).unwrap();
        assert!(ui.review.panel == Panel::Coverage);

        let panel_frame = crate::ui::view::render(&mut ui, 100, 28);
        let panel_text = panel_frame.render_text();
        assert!(panel_text.contains("Review coverage"));
        assert!(panel_text.contains("src/new_mod.rs"));
        assert!(panel_text.contains("README.md (branch)"));
        assert!(panel_text.contains("git add <path>"));
        assert!(panel_text.contains("ignore-paths"));
        assert!(panel_text.contains("commit only"));

        // Clicking the empty-state warning link in the detail pane also opens Panel::Coverage.
        ui.review.panel = Panel::List;
        let list_frame = crate::ui::view::render(&mut ui, 100, 24);
        let detail_hit = (40..100)
            .flat_map(|x| (5..22).map(move |y| (x, y)))
            .find(|&(x, y)| list_frame.hit(x, y) == Some(Hit::Key('w')))
            .expect("empty detail warning row should have Hit::Key('w')");
        ui.review_input(left_click(detail_hit.0, detail_hit.1), &list_frame)
            .unwrap();
        assert!(ui.review.panel == Panel::Coverage);

        // A stale review must NOT claim tracked files are reviewed or show "Clean review".
        ui.review.panel = Panel::List;
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "fileCount": 3,
                "reviewers": [{"name": "reviewer-bugs", "ran": true, "stale": true}],
                "findings": [],
                "coverage": {
                    "trackedCount": 3,
                    "reviewedCount": 0,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 0,
                    "excludedFiles": []
                }
            }
        })));
        let stale_text = crate::ui::view::render(&mut ui, 100, 24).render_text();
        assert!(stale_text.contains("Review out of date"));
        assert!(!stale_text.contains("Clean review"));
        assert!(!stale_text.contains("tracked files reviewed"));

        // A skipped-only reviewer (ran=true, stale=false, tracked>0, reviewed=0) must NOT show Clean review.
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "fileCount": 1,
                "reviewers": [{"name": "reviewer-bugs", "ran": true, "stale": false}],
                "findings": [],
                "coverage": {
                    "trackedCount": 1,
                    "reviewedCount": 0,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 1,
                    "excludedFiles": ["README.md"],
                    "reviewerExclusions": [
                        {"reviewer": "reviewer-bugs", "count": 1, "files": ["README.md"]}
                    ]
                }
            }
        })));
        let skipped_text = crate::ui::view::render(&mut ui, 100, 24).render_text();
        assert!(skipped_text.contains("No files reviewed · branch"));
        assert!(!skipped_text.contains("Clean review"));
    }

    #[test]
    fn coverage_panel_scrolls_overflowing_paths_and_escapes_control_whitespace() {
        use crossterm::event::KeyEvent;

        let mut untracked: Vec<String> = (1..=25).map(|i| format!("src/mod_{i:02}.rs")).collect();
        untracked[0] = "src/tab\tline\n.rs".into();
        let mut ui = Ui {
            tab: Tab::Review,
            ..Ui::default()
        };
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "uncommitted": {
                "scope": "s1",
                "fileCount": 0,
                "reviewers": [],
                "findings": [],
                "coverage": {
                    "trackedCount": 0,
                    "reviewedCount": 0,
                    "untrackedCount": untracked.len(),
                    "untrackedFiles": untracked,
                    "excludedCount": 0,
                    "excludedFiles": []
                }
            }
        })));
        ui.review.panel = Panel::Coverage;

        let initial = crate::ui::view::render(&mut ui, 80, 18);
        let initial_text = initial.render_text();
        assert!(initial_text.contains("src/tab\\tline\\n.rs"));
        assert!(!initial_text.contains("src/mod_25.rs"));

        let key = |code: K| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        for _ in 0..4 {
            ui.review_input(key(K::PageDown), &initial).unwrap();
        }
        let scrolled_text = crate::ui::view::render(&mut ui, 80, 18).render_text();
        assert!(scrolled_text.contains("src/mod_25.rs"));
        assert!(!scrolled_text.contains("src/tab\\tline\\n.rs"));

        for _ in 0..4 {
            ui.review_input(key(K::PageUp), &initial).unwrap();
        }
        let restored_text = crate::ui::view::render(&mut ui, 80, 18).render_text();
        assert!(restored_text.contains("src/tab\\tline\\n.rs"));
    }

    #[test]
    fn unions_exclusions_across_modes_with_scope_labels_and_handles_unavailable_working_tree() {
        let mut ui = Ui {
            tab: Tab::Review,
            ..Ui::default()
        };
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "branch": {
                "scope": "s1",
                "fileCount": 3,
                "reviewers": [{"name": "a"}, {"name": "b"}],
                "findings": [],
                "coverage": {
                    "trackedCount": 3,
                    "reviewedCount": 0,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 2,
                    "excludedFiles": ["shared.md", "branch_only.md"],
                    "reviewerExclusions": [
                        {"reviewer": "a", "count": 2, "files": ["shared.md", "branch_only.md"]}
                    ]
                }
            },
            "uncommitted": {
                "scope": "s2",
                "fileCount": 2,
                "reviewers": [{"name": "a"}, {"name": "b"}],
                "findings": [],
                "coverage": {
                    "trackedCount": 2,
                    "reviewedCount": 0,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 2,
                    "excludedFiles": ["shared.md", "local_only.md"],
                    "reviewerExclusions": [
                        {"reviewer": "a", "count": 2, "files": ["shared.md", "local_only.md"]},
                        {"reviewer": "b", "count": 1, "files": ["local_only.md"]}
                    ]
                }
            }
        })));

        // Deduplicated union of 3 global paths across branch + uncommitted.
        assert_eq!(
            banner(&ui).as_deref(),
            Some("3 tracked files excluded by reviewer globs")
        );
        ui.review.filter = "a".into();
        assert_eq!(
            banner(&ui).as_deref(),
            Some("3 tracked files excluded by a globs")
        );
        ui.review.filter = "b".into();
        assert_eq!(
            banner(&ui).as_deref(),
            Some("1 tracked file excluded by b globs")
        );

        ui.review.filter.clear();
        ui.review.panel = Panel::Coverage;
        let text = crate::ui::view::render(&mut ui, 100, 32).render_text();
        assert!(text.contains("shared.md (branch, uncommitted)"));
        assert!(text.contains("branch_only.md (branch)"));
        assert!(text.contains("local_only.md (uncommitted)"));

        // Unavailable working-tree comparisons (e.g. unborn repo) report unavailable rather than "all tracked".
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "main",
            "branch": {"error": "On main"},
            "last-commit": {"error": "No commits yet."},
            "uncommitted": {"error": "No commits yet."}
        })));
        ui.review.panel = Panel::Coverage;
        let unborn_text = crate::ui::view::render(&mut ui, 100, 24).render_text();
        assert!(unborn_text.contains("Working-tree coverage unavailable."));
        assert!(!unborn_text.contains("all non-ignored working-tree files are tracked"));
    }

    #[test]
    fn banner_is_silent_when_all_files_are_tracked_and_covered_by_at_least_one_reviewer() {
        let mut ui = Ui {
            tab: Tab::Review,
            ..Ui::default()
        };
        ui.accept(Snapshot::fixture(json!({
            "repo": "/r",
            "branchName": "feat",
            "uncommitted": {
                "scope": "s1",
                "fileCount": 2,
                "reviewers": [{"name": "a"}, {"name": "b"}],
                "findings": [],
                "coverage": {
                    "trackedCount": 2,
                    "reviewedCount": 2,
                    "untrackedCount": 0,
                    "untrackedFiles": [],
                    "excludedCount": 0,
                    "excludedFiles": [],
                    "reviewerExclusions": [
                        {"reviewer": "a", "count": 1, "files": ["README.md"]}
                    ]
                }
            }
        })));

        assert_eq!(banner(&ui), None);
        ui.review.filter = "a".into();
        assert_eq!(
            banner(&ui).as_deref(),
            Some("1 tracked file excluded by a globs")
        );
    }
}
