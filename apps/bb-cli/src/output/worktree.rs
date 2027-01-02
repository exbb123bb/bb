use super::text;
use crate::cli::Worktree;
use crate::findings::items;
use serde_json::Value;
use std::fmt::Write as _;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

fn escape_terminal(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() {
            let _ = write!(out, "{}", ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn print(
    command: &Worktree,
    v: &Value,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    match command {
        Worktree::List { .. } => {
            let worktrees = items(&v["worktrees"]);
            writeln!(out, "{} · {}", text(&v["repo"]), text(&v["main"]))?;
            for wt in worktrees {
                let marker = if wt["current"] == true { "*" } else { " " };
                let name = wt["branch"].as_str().map(str::to_owned).unwrap_or_else(|| {
                    let head = wt["head"].as_str().unwrap_or("");
                    let short = &head[..head.len().min(7)];
                    format!("(detached {short})")
                });
                let mut tags = Vec::new();
                if wt["main"] == true {
                    tags.push("main");
                }
                if wt["locked"] == true {
                    tags.push("locked");
                }
                if wt["prunable"] == true {
                    tags.push("prunable");
                }
                let suffix = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", tags.join(", "))
                };
                writeln!(out, "{marker} {name:<24} {}{suffix}", text(&wt["path"]))?;
            }
            if let Some(branches) = v["branches"].as_array()
                && !branches.is_empty()
            {
                writeln!(out, "\nAvailable branches:")?;
                for b in branches {
                    let label = b["ref"].as_str().unwrap_or_else(|| text(&b["name"]));
                    writeln!(out, "  {label:<24} {}", text(&b["kind"]))?;
                }
            }
        }
        Worktree::Status => {
            let branch = v["branch"].as_str().unwrap_or("HEAD (detached)");
            writeln!(
                out,
                "{} · {} ({branch})",
                text(&v["repo"]),
                text(&v["current"])
            )?;
            let hook = &v["hook"];
            let update = if hook["needs_update"] == true {
                " (update available)"
            } else {
                ""
            };
            writeln!(out, "Hook: {}{update}", text(&hook["state"]))?;
            if let Some(note) = hook["note"].as_str() {
                writeln!(out, "  {note}")?;
            }
            let inc = &v["includes"];
            if inc["exists"] == true {
                let matched = inc["matched"].as_u64().unwrap_or(0);
                let copied = inc["copied"].as_array().map_or(0, Vec::len);
                writeln!(out, "Includes: {matched} matched, {copied} copied")?;
            } else {
                writeln!(out, "Includes: no .worktreeinclude")?;
            }
        }
        Worktree::Conflicts { .. } => {
            let worktrees = items(&v["worktrees"]);
            let pairs = items(&v["pairs"]);
            if worktrees.len() < 2 {
                if worktrees.is_empty() {
                    writeln!(out, "No worktrees to compare.")?;
                } else {
                    writeln!(out, "Only 1 worktree; nothing to compare.")?;
                    if let Some(error) = worktrees[0]["error"].as_str() {
                        writeln!(out, "  unknown: {}", escape_terminal(error))?;
                    }
                }
            } else if pairs.is_empty() {
                writeln!(
                    out,
                    "No overlapping tracked changes across {} worktrees.",
                    worktrees.len()
                )?;
            } else {
                for (idx, pair) in pairs.iter().enumerate() {
                    if idx > 0 {
                        writeln!(out)?;
                    }
                    let left_label = escape_terminal(text(&pair["left"]["label"]));
                    let right_label = escape_terminal(text(&pair["right"]["label"]));
                    let (left_disp, right_disp) = if left_label == right_label {
                        (
                            format!(
                                "{left_label} ({})",
                                escape_terminal(text(&pair["left"]["path"]))
                            ),
                            format!(
                                "{right_label} ({})",
                                escape_terminal(text(&pair["right"]["path"]))
                            ),
                        )
                    } else {
                        (left_label, right_label)
                    };
                    writeln!(out, "{left_disp} ↔ {right_disp}")?;

                    let paths = items(&pair["paths"]);
                    let escaped_paths: Vec<(String, &str)> = paths
                        .iter()
                        .map(|p| {
                            let escaped = escape_terminal(text(&p["path"]));
                            let label = match text(&p["status"]) {
                                "conflict" => "predicted conflict",
                                "clean" => "shared file, clean merge",
                                _ => "unknown",
                            };
                            (escaped, label)
                        })
                        .collect();
                    let width = escaped_paths
                        .iter()
                        .map(|(p, _)| UnicodeWidthStr::width(p.as_str()))
                        .max()
                        .unwrap_or(0)
                        .max(16)
                        + 4;
                    for (path, label) in escaped_paths {
                        let pad = width.saturating_sub(UnicodeWidthStr::width(path.as_str()));
                        writeln!(out, "  {path}{}{label}", " ".repeat(pad))?;
                    }
                    if let Some(reason) = pair["reason"].as_str() {
                        writeln!(out, "  unknown: {}", escape_terminal(reason))?;
                    }
                }
            }

            let with_untracked: Vec<&Value> = worktrees
                .iter()
                .filter(|wt| !items(&wt["excluded_untracked"]).is_empty())
                .collect();
            if !with_untracked.is_empty() {
                writeln!(out, "\nExcluded untracked files:")?;
                for wt in with_untracked {
                    let raw_label = text(&wt["label"]);
                    let label = escape_terminal(raw_label);
                    let duplicate = worktrees
                        .iter()
                        .filter(|w| text(&w["label"]) == raw_label)
                        .count()
                        > 1;
                    if duplicate {
                        writeln!(out, "  {label} ({})", escape_terminal(text(&wt["path"])))?;
                    } else {
                        writeln!(out, "  {label}")?;
                    }
                    for path in items(&wt["excluded_untracked"]) {
                        writeln!(out, "    {}", escape_terminal(text(path)))?;
                    }
                }
            }
        }
        Worktree::Hook(_) => {
            writeln!(
                out,
                "Hook {} (state: {})",
                text(&v["action"]),
                text(&v["state"])
            )?;
            if let Some(note) = v["note"].as_str() {
                writeln!(out, "{note}")?;
            }
        }
        Worktree::Include { .. } => {
            if v["requires_confirmation"] == true && v["dry_run"] != true {
                return writeln!(
                    out,
                    "{} .worktreeinclude files matched (exceeds 2000). Re-run with --allow-large to copy.",
                    v["matched"].as_u64().unwrap_or(0)
                );
            }
            if v["dry_run"] == true {
                return writeln!(
                    out,
                    "{} .worktreeinclude file(s) matched.",
                    v["matched"].as_u64().unwrap_or(0)
                );
            }
            for path in items(&v["copied"]) {
                writeln!(out, "{}", text(path))?;
            }
            for e in items(&v["errors"]) {
                writeln!(err, "{}", text(e))?;
            }
        }
        Worktree::Add { .. } => {
            let verb = if v["created"] == true {
                "Created"
            } else {
                "Existing"
            };
            writeln!(
                out,
                "{verb} worktree {} at {}",
                text(&v["branch"]),
                text(&v["path"])
            )?;
            if let Some(inc) = v["includes"].as_object() {
                if inc.get("requires_confirmation").and_then(Value::as_bool) == Some(true) {
                    let matched = inc.get("matched").and_then(Value::as_u64).unwrap_or(0);
                    writeln!(
                        out,
                        "Skipped copying {matched} .worktreeinclude files (exceeds 2000); run `bb worktree include {} --allow-large`.",
                        text(&v["path"])
                    )?;
                } else if let Some(copied) = inc.get("copied").and_then(Value::as_u64)
                    && copied > 0
                {
                    writeln!(out, "Copied {copied} .worktreeinclude file(s).")?;
                }
            }
            for e in items(&v["include_errors"]) {
                writeln!(err, "{}", text(e))?;
            }
            if let Some(message) = v["open"]["message"].as_str() {
                writeln!(out, "{message}")?;
            }
            if let Some(e) = v["open_error"].as_str() {
                writeln!(err, "Could not open worktree: {e}")?;
            }
        }
        Worktree::Open { .. } => {
            writeln!(out, "{}", text(&v["message"]))?;
        }
        Worktree::Merge { .. } => {
            let branch = text(&v["branch"]);
            let target = text(&v["target_branch"]);
            if let Some(number) = v["pr_number"].as_u64() {
                writeln!(out, "Merged GitHub PR #{number} into {target}")?;
            } else if v["already_up_to_date"] == true {
                writeln!(out, "Branch {branch} is already up to date with {target}")?;
            } else if v["fast_forward"] == true {
                writeln!(out, "Fast-forwarded {target} to {branch}")?;
            } else {
                writeln!(out, "Merged {branch} into {target}")?;
            }
            if v["removed"] == true {
                writeln!(out, "Removed worktree {}", text(&v["path"]))?;
            }
            if let Some(e) = v["remove_error"].as_str() {
                writeln!(err, "Could not remove worktree {}: {e}", text(&v["path"]))?;
            }
            if v["branch_deleted"] == true {
                writeln!(out, "Deleted branch {branch}")?;
            }
            if let Some(e) = v["branch_delete_error"].as_str() {
                writeln!(err, "Kept branch {branch}: {e}")?;
            }
            if let Some(e) = v["tab_close_error"].as_str() {
                writeln!(err, "Could not close the worktree tab: {e}")?;
            }
        }
        Worktree::Remove { .. } => {
            let results = v["results"]
                .as_array()
                .map_or_else(|| std::slice::from_ref(v), Vec::as_slice);
            for result in results {
                if let Some(error) = result["error"].as_str() {
                    writeln!(err, "Could not remove {}: {error}", text(&result["path"]))?;
                    continue;
                }
                writeln!(out, "Removed worktree {}", text(&result["path"]))?;
                if result["branch_deleted"] == true
                    && let Some(branch) = result["branch"].as_str()
                {
                    writeln!(out, "Deleted branch {branch}")?;
                }
                if let Some(e) = result["branch_delete_error"].as_str() {
                    writeln!(err, "Kept branch {}: {e}", text(&result["branch"]))?;
                }
                if let Some(e) = result["tab_close_error"].as_str() {
                    writeln!(err, "Could not close the worktree tab: {e}")?;
                }
            }
        }
        Worktree::Prune => {
            let pruned = items(&v["pruned"]);
            if pruned.is_empty() {
                writeln!(out, "No stale worktrees to prune.")?;
            } else {
                writeln!(out, "Pruned {} stale worktree(s):", pruned.len())?;
                for wt in pruned {
                    writeln!(out, "  {}", text(&wt["path"]))?;
                }
            }
        }
    }
    Ok(())
}
