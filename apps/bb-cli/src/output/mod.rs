mod adr;
mod review;
mod worktree;

use crate::cli::{Command, Findings, Fix, Review};
use crate::findings::items;
use serde_json::Value;
use std::io::{self, Write};

pub(super) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub fn print(command: &Command, v: &Value, json: bool) {
    let _ = write_output(
        command,
        v,
        json,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    );
}

pub(crate) fn write_output(
    command: &Command,
    v: &Value,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    if v.is_null() {
        return Ok(());
    }
    if json {
        return writeln!(out, "{v}");
    }
    match command {
        Command::Init => writeln!(out, "{} · {}", text(&v["path"]), text(&v["id"])),
        Command::Worktree(w) => worktree::print(w, v, out, err),
        Command::Adr(a) => adr::print(&a.command, v, out, err),
        Command::Status { .. } => review::print_status(v, out),
        Command::Review(Review::Run { .. }) | Command::Findings(Findings::List(_)) => {
            review::print_findings(v, out, err)
        }
        Command::Review(Review::Reviewers) => {
            items(v).iter().try_for_each(|r| review::reviewer(r, out))
        }
        Command::Review(Review::Usage) => items(v).iter().try_for_each(|u| review::usage(u, out)),
        Command::Fix(Fix::Run { .. }) => review::print_outcomes(v, out),
        Command::Findings(Findings::Delete { .. }) => {
            for key in items(&v["deleted"]) {
                writeln!(out, "Deleted {}", text(key))?;
            }
            Ok(())
        }
        Command::Findings(Findings::Update { ids, .. }) => {
            if ids.len() == 1 {
                review::finding(v, out)
            } else {
                items(v).iter().try_for_each(|i| review::finding(i, out))
            }
        }
        _ => writeln!(out, "{v:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{AdrCommand, Choose, Filter, Overrides, Selection, Worktree, WorktreeHook};
    use serde_json::json;

    fn render(cmd: &Command, v: &Value, json_mode: bool) -> (String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        write_output(cmd, v, json_mode, &mut out, &mut err).unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn print_status_formats_errors_counts_usage_and_running_reviewers() {
        let v = json!({
            "branch": "main",
            "repo": "/r",
            "comparisons": {
                "branch": {"error": "No merge base"},
                "uncommitted": {
                    "fileCount": 3,
                    "findings": [
                        {"mark": "clear"},
                        {"mark": "queued"},
                        {"mark": "fixed"},
                        {"mark": "dismissed"}
                    ],
                    "reviewers": [
                        {"name": "a", "ran": true, "stale": false, "running": false, "description": "A"},
                        {"name": "b", "ran": false, "stale": false, "running": true, "phase": "Reviewing", "description": "B"}
                    ],
                    "usage": [
                        {"input": 100, "cached": 20, "output": 10},
                        {"input": 50, "output": 5}
                    ]
                }
            }
        });
        let (out, err) = render(&Command::Status { files: false }, &v, false);
        assert!(err.is_empty());
        assert!(out.contains("main · /r\n"));
        assert!(out.contains("branch         No merge base\n"));
        assert!(out.contains("uncommitted    3 files   1/2 current   2 open   1 queued\n"));
        assert!(out.contains("  Latest batch · 150 input · 20 cached · 15 output\n"));
        assert!(out.contains("b  Reviewing  B\n"));
    }

    #[test]
    fn print_status_and_findings_render_distinct_untracked_and_glob_exclusion_warnings() {
        let compact = json!({
            "branch": "feat",
            "repo": "/r",
            "comparisons": {
                "last-commit": {
                    "fileCount": 1,
                    "findings": [],
                    "reviewers": [],
                    "usage": [],
                    "coverage": {
                        "trackedCount": 1,
                        "reviewedCount": 1,
                        "untrackedCount": 0,
                        "excludedCount": 0,
                        "reviewerExclusions": [
                            {"reviewer": "reviewer-docs", "count": 1}
                        ]
                    }
                },
                "uncommitted": {
                    "fileCount": 3,
                    "findings": [],
                    "reviewers": [],
                    "usage": [],
                    "coverage": {
                        "trackedCount": 3,
                        "reviewedCount": 1,
                        "untrackedCount": 1,
                        "excludedCount": 1,
                        "reviewerExclusions": [
                            {"reviewer": "reviewer-bugs", "count": 2},
                            {"reviewer": "reviewer-docs", "count": 1}
                        ]
                    }
                }
            }
        });
        let (out, err) = render(&Command::Status { files: false }, &compact, false);
        assert!(err.is_empty());
        assert!(out.contains(
            "  Warning: 1 untracked file outside this review (absent from tracked snapshot; run `bb status --files` to list, stage with `git add <path>` to include)\n"
        ));
        assert!(out.contains(
            "  Excluded: 1 tracked file excluded by all reviewer globs (run `bb status --files` to list; adjust `ignore-paths` to include)\n"
        ));
        // Compact additional reviewer exclusion alongside shared exclusion (reviewer-docs has 0 additional)
        assert!(out.contains(
            "  Excluded by reviewer-bugs globs: 1 additional tracked file (run `bb status --files` to list; adjust `ignore-paths` to include)\n"
        ));
        // Compact partial exclusion when excludedCount == 0
        assert!(out.contains(
            "  Excluded by reviewer-docs globs: 1 tracked file (run `bb status --files` to list; adjust `ignore-paths` to include)\n"
        ));
        // last-commit has no untracked warnings
        assert_eq!(out.matches("Warning:").count(), 1);

        let detailed = json!({
            "mode": "uncommitted",
            "findings": [],
            "errors": [],
            "coverage": {
                "trackedCount": 3,
                "reviewedCount": 1,
                "untrackedCount": 2,
                "untrackedFiles": ["a.rs", "evil\x1b]52;c;abc\x07.rs"],
                "excludedCount": 1,
                "excludedFiles": ["docs/shared\x1b[31m.md"],
                "reviewerExclusions": [
                    {"reviewer": "reviewer-bugs", "count": 2, "files": ["docs/shared\x1b[31m.md", "README\t\n.md"]},
                    {"reviewer": "reviewer-docs", "count": 1, "files": ["docs/shared\x1b[31m.md"]}
                ]
            }
        });
        let (out, _) = render(
            &Command::Findings(Findings::List(Filter::default())),
            &detailed,
            false,
        );
        assert!(out.contains(
            "Warning: 2 untracked files outside this review (absent from tracked snapshot; stage with `git add <path>` to include):\n  a.rs\n  evil\\u{1b}]52;c;abc\\u{7}.rs\n"
        ));
        assert!(!out.contains('\x1b'));
        assert!(!out.contains('\t'));
        assert!(out.contains(
            "Excluded: 1 tracked file excluded by all reviewer globs (adjust `ignore-paths` to include):\n  docs/shared\\u{1b}[31m.md\n"
        ));
        assert!(out.contains(
            "Excluded by reviewer-bugs globs: 1 additional tracked file (adjust `ignore-paths` to include):\n  README\\t\\n.md\n"
        ));
        assert!(!out.contains("Excluded by reviewer-docs globs:"));

        // JSON mode preserves original unescaped filenames across untracked and excluded lists.
        let (json_out, _) = render(
            &Command::Findings(Findings::List(Filter::default())),
            &detailed,
            true,
        );
        let parsed: Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(
            parsed["coverage"]["untrackedFiles"][1],
            "evil\x1b]52;c;abc\x07.rs"
        );
        assert_eq!(
            parsed["coverage"]["excludedFiles"][0],
            "docs/shared\x1b[31m.md"
        );
        assert_eq!(
            parsed["coverage"]["reviewerExclusions"][0]["files"][1],
            "README\t\n.md"
        );
    }

    #[test]
    fn print_findings_formats_locations_alerts_notes_and_stderr_errors() {
        let v = json!({
            "mode": "branch",
            "findings": [
                {"key": "a/1", "mark": "clear", "severity": "major", "file": "a.rs", "line": 12, "title": "T1", "unavailable": true, "stale": true, "note": "check"},
                {"key": "a/2", "mark": "queued", "severity": "minor", "file": "b.rs", "title": "T2", "stale": true},
                {"key": "a/3", "mark": "fixed", "severity": "info", "title": "T3"}
            ],
            "errors": ["warn 1"]
        });
        let (out, err) = render(
            &Command::Findings(Findings::List(Filter::default())),
            &v,
            false,
        );
        assert_eq!(
            out,
            concat!(
                "branch · 3 findings\n",
                "a/1  clear  major  a.rs:12  T1 [unavailable]\n",
                "  Note: check\n",
                "a/2  queued  minor  b.rs  T2 [stale]\n",
                "a/3  fixed  info  T3\n",
            )
        );
        assert_eq!(err, "warn 1\n");
    }

    #[test]
    fn print_reviewers_and_usage_cover_all_states_and_missing_tokens() {
        let rev = json!([
            {"name": "r1", "running": true, "phase": "Thinking", "description": "D1"},
            {"name": "r2", "running": false, "stale": true, "ran": true, "description": "D2"},
            {"name": "r3", "running": false, "stale": false, "ran": true, "description": "D3"},
            {"name": "r4", "running": false, "stale": false, "ran": false, "description": "D4"}
        ]);
        let (out, _) = render(&Command::Review(Review::Reviewers), &rev, false);
        assert_eq!(
            out,
            "r1  Thinking  D1\nr2  stale  D2\nr3  current  D3\nr4  pending  D4\n"
        );

        let usg = json!([
            {"name": "r1", "runner": "claude", "attempt": "full", "input": 10, "cached": 2, "output": 3},
            {"name": "r2", "runner": "codex", "attempt": "full"}
        ]);
        let (out, _) = render(&Command::Review(Review::Usage), &usg, false);
        assert_eq!(
            out,
            "r1  claude  full  10 input  2 cached  3 output\n\
             r2  codex  full  - input  - cached  - output\n"
        );
    }

    #[test]
    fn print_outcomes_handles_empty_and_mixed_results() {
        let cmd = Command::Fix(Fix::Run {
            choose: Choose {
                selection: Selection {
                    queued: true,
                    all: false,
                    ids: vec![],
                },
                reviewer: None,
            },
            profile: Overrides::default(),
            headless: true,
            timeout: None,
        });
        let (empty_out, _) = render(&cmd, &json!({"outcomes": []}), false);
        assert_eq!(empty_out, "No matching feedback.\n");

        let (out, _) = render(
            &cmd,
            &json!({
                "outcomes": [
                    {"id": "a/1", "resolved": true, "explanation": "fixed"},
                    {"id": "a/2", "resolved": false, "explanation": "skipped"}
                ],
                "tests": "passed"
            }),
            false,
        );
        assert_eq!(
            out,
            "a/1 resolved fixed\na/2 unresolved skipped\nTests: passed\n"
        );
    }

    #[test]
    fn print_worktree_covers_all_subcommands() {
        let (out, _) = render(
            &Command::Worktree(Worktree::List { branches: true }),
            &json!({
                "repo": "r", "main": "/m",
                "worktrees": [
                    {"current": true, "branch": "main", "main": true, "locked": true, "prunable": true, "path": "/m"},
                    {"current": false, "head": "1234567890", "path": "/d"}
                ],
                "branches": [{"ref": "origin/feat", "kind": "remote"}]
            }),
            false,
        );
        assert!(out.contains("* main                     /m [main, locked, prunable]\n"));
        assert!(out.contains("  (detached 1234567)       /d\n"));
        assert!(out.contains("Available branches:\n  origin/feat              remote\n"));

        let (out, _) = render(
            &Command::Worktree(Worktree::Status),
            &json!({
                "repo": "r", "current": "/w",
                "hook": {"state": "installed", "needs_update": true, "note": "n"},
                "includes": {"exists": true, "matched": 2, "copied": ["a"]}
            }),
            false,
        );
        assert!(out.contains("r · /w (HEAD (detached))\nHook: installed (update available)\n  n\nIncludes: 2 matched, 1 copied\n"));

        let (out, _) = render(
            &Command::Worktree(Worktree::Hook(WorktreeHook::Install)),
            &json!({"action": "installed", "state": "enabled", "note": "ok"}),
            false,
        );
        assert_eq!(out, "Hook installed (state: enabled)\nok\n");

        let (out, err) = render(
            &Command::Worktree(Worktree::Include {
                path: None,
                dry_run: false,
                allow_large: false,
            }),
            &json!({"copied": ["a"], "errors": ["e1"]}),
            false,
        );
        assert_eq!(out, "a\n");
        assert_eq!(err, "e1\n");

        let (out, err) = render(
            &Command::Worktree(Worktree::Add {
                branch: "f".into(),
                base: None,
                path: None,
                remote: None,
                no_include: false,
                no_open: false,
                print_path: false,
            }),
            &json!({
                "created": true, "branch": "f", "path": "/f",
                "includes": {"copied": 2},
                "include_errors": ["ie"],
                "open": {"message": "Opened"},
                "open_error": "oe"
            }),
            false,
        );
        assert_eq!(
            out,
            "Created worktree f at /f\nCopied 2 .worktreeinclude file(s).\nOpened\n"
        );
        assert_eq!(err, "ie\nCould not open worktree: oe\n");

        let (out, _) = render(
            &Command::Worktree(Worktree::Open {
                target: None,
                app: None,
            }),
            &json!({"message": "Opened in Rex"}),
            false,
        );
        assert_eq!(out, "Opened in Rex\n");

        let (out, err) = render(
            &Command::Worktree(Worktree::Merge {
                path: Some("/f".into()),
                keep_branch: false,
            }),
            &json!({
                "path": "/f",
                "branch": "f",
                "target_branch": "main",
                "fast_forward": true,
                "already_up_to_date": false,
                "removed": true,
                "branch_deleted": true,
                "tab_close_error": "tc"
            }),
            false,
        );
        assert_eq!(
            out,
            "Fast-forwarded main to f\nRemoved worktree /f\nDeleted branch f\n"
        );
        assert_eq!(err, "Could not close the worktree tab: tc\n");

        let (out, err) = render(
            &Command::Worktree(Worktree::Remove {
                path: "/f".into(),
                force: false,
                delete_branch: true,
            }),
            &json!({"path": "/f", "branch": "f", "branch_deleted": true, "tab_close_error": "tc"}),
            false,
        );
        assert_eq!(out, "Removed worktree /f\nDeleted branch f\n");
        assert_eq!(err, "Could not close the worktree tab: tc\n");

        let (out, _) = render(
            &Command::Worktree(Worktree::Prune),
            &json!({"pruned": [{"path": "/stale"}]}),
            false,
        );
        assert_eq!(out, "Pruned 1 stale worktree(s):\n  /stale\n");

        let (out, _) = render(
            &Command::Worktree(Worktree::Conflicts { target: None }),
            &json!({
                "worktrees": [
                    {"label": "feat/auth", "path": "/a", "excluded_untracked": ["src/tmp.ts"]},
                    {"label": "refactor/api", "path": "/b", "excluded_untracked": []},
                    {"label": "orphan/exp", "path": "/c", "excluded_untracked": []}
                ],
                "pairs": [
                    {
                        "left": {"label": "feat/auth", "path": "/a"},
                        "right": {"label": "refactor/api", "path": "/b"},
                        "status": "conflict",
                        "paths": [
                            {"path": "src/api/client.ts", "status": "conflict"},
                            {"path": "src/types/user.ts", "status": "clean"}
                        ]
                    },
                    {
                        "left": {"label": "feat/auth", "path": "/a"},
                        "right": {"label": "orphan/exp", "path": "/c"},
                        "status": "unknown",
                        "paths": [],
                        "reason": "missing merge base (unrelated histories)"
                    }
                ]
            }),
            false,
        );
        assert!(out.contains("feat/auth ↔ refactor/api\n"));
        assert!(out.contains("  src/api/client.ts    predicted conflict\n"));
        assert!(out.contains("  src/types/user.ts    shared file, clean merge\n"));
        assert!(out.contains(
            "feat/auth ↔ orphan/exp\n  unknown: missing merge base (unrelated histories)\n"
        ));
        assert!(out.contains("Excluded untracked files:\n  feat/auth\n    src/tmp.ts\n"));

        // Single worktree with snapshot error, empty pairs, duplicate labels, and control escaping.
        let (lone_out, _) = render(
            &Command::Worktree(Worktree::Conflicts { target: None }),
            &json!({
                "worktrees": [
                    {"label": "main", "path": "/m", "error": "missing commit history for 'main' (unborn HEAD)", "excluded_untracked": []}
                ],
                "pairs": []
            }),
            false,
        );
        assert_eq!(
            lone_out,
            "Only 1 worktree; nothing to compare.\n  unknown: missing commit history for 'main' (unborn HEAD)\n"
        );

        let (empty_pairs_out, _) = render(
            &Command::Worktree(Worktree::Conflicts { target: None }),
            &json!({
                "worktrees": [
                    {"label": "main", "path": "/m", "excluded_untracked": []},
                    {"label": "feat", "path": "/f", "excluded_untracked": []}
                ],
                "pairs": []
            }),
            false,
        );
        assert_eq!(
            empty_pairs_out,
            "No overlapping tracked changes across 2 worktrees.\n"
        );

        let (dup_esc_out, _) = render(
            &Command::Worktree(Worktree::Conflicts { target: None }),
            &json!({
                "worktrees": [
                    {"label": "(detached 1234567)", "path": "/wt1", "excluded_untracked": ["bad\x1b]52;c;YQ==\x07.txt"]},
                    {"label": "(detached 1234567)", "path": "/wt2", "excluded_untracked": []}
                ],
                "pairs": [
                    {
                        "left": {"label": "(detached 1234567)", "path": "/wt1"},
                        "right": {"label": "(detached 1234567)", "path": "/wt2"},
                        "status": "conflict",
                        "paths": [
                            {"path": "esc\x1b[31m.txt", "status": "conflict"}
                        ]
                    }
                ]
            }),
            false,
        );
        assert!(dup_esc_out.contains("(detached 1234567) (/wt1) ↔ (detached 1234567) (/wt2)\n"));
        assert!(dup_esc_out.contains("Excluded untracked files:\n  (detached 1234567) (/wt1)\n"));
        assert!(!dup_esc_out.contains('\x1b'));
        assert!(!dup_esc_out.contains('\x07'));
        assert!(dup_esc_out.contains("esc\\u{1b}[31m.txt"));
        assert!(dup_esc_out.contains("bad\\u{1b}]52;c;YQ==\\u{7}.txt"));
    }

    #[test]
    fn print_adr_formats_check_and_status_outputs() {
        use crate::cli::{Adr as AdrCli, AdrStatusArg};

        let (out, err) = render(
            &Command::Adr(AdrCli {
                dir: None,
                command: AdrCommand::Status {
                    id: "20261222-new".into(),
                    status: AdrStatusArg::Accepted,
                    no_cascade: false,
                },
            }),
            &json!({
                "id": "20261222-new",
                "path": "docs/adr/20261222-new.md",
                "status": "accepted",
                "superseded": ["20260101-old"]
            }),
            false,
        );
        assert!(err.is_empty());
        assert!(out.contains("Updated 20261222-new to accepted"));
        assert!(out.contains("Marked 20260101-old as superseded"));

        let (out, err) = render(
            &Command::Adr(AdrCli {
                dir: None,
                command: AdrCommand::Check {
                    paths: vec![],
                    diff: false,
                    schema_only: false,
                },
            }),
            &json!({
                "ok": false,
                "adrCount": 1,
                "checkedFiles": 2,
                "schemaErrors": [{"id": "a", "path": "docs/adr/a.md", "message": "missing date"}],
                "ruleViolations": [{"adrId": "a", "file": "src/x.ts", "line": 4, "kind": "forbid", "message": "No direct ORM"}]
            }),
            false,
        );
        assert!(out.is_empty());
        assert!(err.contains("schema  a (docs/adr/a.md): missing date"));
        assert!(err.contains("rule  a  src/x.ts:4  No direct ORM (forbid)"));
    }
}
