use super::text;
use crate::findings::items;
use serde_json::Value;
use std::io::{self, Write};

pub(super) fn finding(v: &Value, out: &mut impl Write) -> io::Result<()> {
    let location = match (v["file"].as_str(), v["line"].as_u64()) {
        (Some(file), Some(line)) => format!("{file}:{line}  "),
        (Some(file), None) => format!("{file}  "),
        _ => String::new(),
    };
    let alert = if v["unavailable"] == true {
        " [unavailable]"
    } else if v["stale"] == true {
        " [stale]"
    } else {
        ""
    };
    writeln!(
        out,
        "{}  {}  {}  {location}{}{alert}",
        text(&v["key"]),
        text(&v["mark"]),
        text(&v["severity"]),
        text(&v["title"])
    )?;
    if !text(&v["note"]).is_empty() {
        writeln!(out, "  Note: {}", text(&v["note"]))?;
    }
    Ok(())
}

pub(super) fn usage(v: &Value, out: &mut impl Write) -> io::Result<()> {
    let tokens = |key: &str| {
        v[key]
            .as_u64()
            .map_or_else(|| "-".into(), |n| n.to_string())
    };
    writeln!(
        out,
        "{}  {}  {}  {} input  {} cached  {} output",
        text(&v["name"]),
        text(&v["runner"]),
        text(&v["attempt"]),
        tokens("input"),
        tokens("cached"),
        tokens("output")
    )
}

pub(super) fn reviewer(v: &Value, out: &mut impl Write) -> io::Result<()> {
    let phase = if v["running"] == true {
        text(&v["phase"])
    } else if v["stale"] == true {
        "stale"
    } else if v["ran"] == true {
        "current"
    } else {
        "pending"
    };
    writeln!(
        out,
        "{}  {phase}  {}",
        text(&v["name"]),
        text(&v["description"])
    )
}

fn file_noun(count: u64) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

pub(crate) fn sanitize_terminal_path(path: &str) -> std::borrow::Cow<'_, str> {
    if !path.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(path);
    }
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_control() {
            for escaped in ch.escape_default() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    std::borrow::Cow::Owned(out)
}

pub(super) fn print_coverage(
    coverage: &Value,
    indent: &str,
    out: &mut impl Write,
) -> io::Result<()> {
    if !coverage.is_object() {
        return Ok(());
    }
    let untracked_count = coverage["untrackedCount"].as_u64().unwrap_or(0);
    if untracked_count > 0 {
        let noun = file_noun(untracked_count);
        if let Some(paths) = coverage["untrackedFiles"].as_array() {
            writeln!(
                out,
                "{indent}Warning: {untracked_count} untracked {noun} outside this review (absent from tracked snapshot; stage with `git add <path>` to include):"
            )?;
            for path in paths {
                writeln!(out, "{indent}  {}", sanitize_terminal_path(text(path)))?;
            }
        } else {
            writeln!(
                out,
                "{indent}Warning: {untracked_count} untracked {noun} outside this review (absent from tracked snapshot; run `bb status --files` to list, stage with `git add <path>` to include)"
            )?;
        }
    }

    let excluded_count = coverage["excludedCount"].as_u64().unwrap_or(0);
    let shared_excluded: std::collections::HashSet<&str> = coverage["excludedFiles"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if excluded_count > 0 {
        let noun = file_noun(excluded_count);
        if let Some(paths) = coverage["excludedFiles"].as_array() {
            writeln!(
                out,
                "{indent}Excluded: {excluded_count} tracked {noun} excluded by all reviewer globs (adjust `ignore-paths` to include):"
            )?;
            for path in paths {
                writeln!(out, "{indent}  {}", sanitize_terminal_path(text(path)))?;
            }
        } else {
            writeln!(
                out,
                "{indent}Excluded: {excluded_count} tracked {noun} excluded by all reviewer globs (run `bb status --files` to list; adjust `ignore-paths` to include)"
            )?;
        }
    }

    for entry in items(&coverage["reviewerExclusions"]) {
        let count = entry["count"].as_u64().unwrap_or(0);
        if count == 0 {
            continue;
        }
        let reviewer = text(&entry["reviewer"]);
        if let Some(paths) = entry["files"].as_array() {
            let unique_paths: Vec<&str> = paths
                .iter()
                .filter_map(Value::as_str)
                .filter(|p| !shared_excluded.contains(p))
                .collect();
            if unique_paths.is_empty() {
                continue;
            }
            let shown = unique_paths.len() as u64;
            let noun = file_noun(shown);
            let qualifier = if excluded_count > 0 {
                "additional tracked"
            } else {
                "tracked"
            };
            writeln!(
                out,
                "{indent}Excluded by {reviewer} globs: {shown} {qualifier} {noun} (adjust `ignore-paths` to include):"
            )?;
            for path in unique_paths {
                writeln!(out, "{indent}  {}", sanitize_terminal_path(path))?;
            }
        } else {
            let extra = count.saturating_sub(excluded_count);
            if extra == 0 {
                continue;
            }
            let noun = file_noun(extra);
            let qualifier = if excluded_count > 0 {
                "additional tracked"
            } else {
                "tracked"
            };
            writeln!(
                out,
                "{indent}Excluded by {reviewer} globs: {extra} {qualifier} {noun} (run `bb status --files` to list; adjust `ignore-paths` to include)"
            )?;
        }
    }
    Ok(())
}

pub(super) fn print_status(v: &Value, out: &mut impl Write) -> io::Result<()> {
    if let Some(modes) = v["comparisons"].as_object() {
        writeln!(out, "{} · {}", text(&v["branch"]), text(&v["repo"]))?;
        for (mode, data) in modes {
            if let Some(err) = data["error"].as_str() {
                writeln!(out, "{mode:<14} {err}")?;
                continue;
            }
            let findings = items(&data["findings"]);
            let open = findings
                .iter()
                .filter(|i| !matches!(i["mark"].as_str(), Some("fixed" | "dismissed")))
                .count();
            let queued = findings.iter().filter(|i| i["mark"] == "queued").count();
            let reviewers = items(&data["reviewers"]);
            let current = reviewers
                .iter()
                .filter(|r| r["ran"] == true && r["stale"] != true)
                .count();
            writeln!(
                out,
                "{mode:<14} {} files   {current}/{} current   {open} open   {queued} queued",
                data["fileCount"]
                    .as_u64()
                    .unwrap_or_else(|| items(&data["files"]).len() as u64),
                reviewers.len()
            )?;
            print_coverage(&data["coverage"], "  ", out)?;
            let usage_rows = items(&data["usage"]);
            if !usage_rows.is_empty() {
                let total = |field: &str| {
                    usage_rows
                        .iter()
                        .filter_map(|row| row[field].as_u64())
                        .sum::<u64>()
                };
                writeln!(
                    out,
                    "  Latest batch · {} input · {} cached · {} output",
                    total("input"),
                    total("cached"),
                    total("output")
                )?;
            }
            for r in reviewers.iter().filter(|r| r["running"] == true) {
                reviewer(r, out)?;
            }
        }
    }
    Ok(())
}

pub(super) fn print_findings(
    v: &Value,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    writeln!(
        out,
        "{} · {} findings",
        text(&v["mode"]),
        items(&v["findings"]).len()
    )?;
    print_coverage(&v["coverage"], "", out)?;
    for i in items(&v["findings"]) {
        finding(i, out)?;
    }
    for e in items(&v["errors"]) {
        writeln!(err, "{}", text(e))?;
    }
    Ok(())
}

pub(super) fn print_outcomes(v: &Value, out: &mut impl Write) -> io::Result<()> {
    let rows = items(&v["outcomes"]);
    if rows.is_empty() {
        return writeln!(out, "No matching feedback.");
    }
    for i in rows {
        writeln!(
            out,
            "{} {} {}",
            text(&i["id"]),
            if i["resolved"] == true {
                "resolved"
            } else {
                "unresolved"
            },
            text(&i["explanation"])
        )?;
    }
    writeln!(out, "Tests: {}", text(&v["tests"]))
}
