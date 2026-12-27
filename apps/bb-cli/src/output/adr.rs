use super::text;
use crate::cli::AdrCommand;
use crate::findings::items;
use serde_json::Value;
use std::io::{self, Write};

fn format_scope(v: &Value) -> String {
    let scopes: Vec<&str> = items(&v["scope"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if scopes.is_empty() {
        "repo-wide".into()
    } else {
        scopes.join(", ")
    }
}

pub(super) fn print(
    cmd: &AdrCommand,
    v: &Value,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    match cmd {
        AdrCommand::Init => {
            let verb = if v["created"] == true {
                "Created"
            } else {
                "Using existing"
            };
            writeln!(out, "{verb} ADR directory {}", text(&v["dir"]))?;
            if let Some(snippet) = v["agentsSnippet"].as_str() {
                writeln!(out, "\nSuggested AGENTS.md snippet:\n\n{snippet}")?;
            }
        }
        AdrCommand::New { .. } => {
            writeln!(
                out,
                "Created {} ({}) at {}",
                text(&v["id"]),
                text(&v["status"]),
                text(&v["path"])
            )?;
        }
        AdrCommand::List { .. } => {
            let adrs = items(&v["adrs"]);
            if adrs.is_empty() {
                writeln!(out, "No matching ADRs in {}.", text(&v["dir"]))?;
            } else {
                for adr in adrs {
                    writeln!(
                        out,
                        "{}  [{}]  ({})  {}",
                        text(&adr["id"]),
                        text(&adr["status"]),
                        format_scope(adr),
                        text(&adr["title"])
                    )?;
                    if !text(&adr["decision"]).is_empty() {
                        writeln!(out, "  {}", text(&adr["decision"]))?;
                    }
                }
            }
        }
        AdrCommand::Show { .. } => {
            writeln!(out, "{}  [{}]", text(&v["id"]), text(&v["status"]))?;
            writeln!(out, "Path: {}", text(&v["path"]))?;
            writeln!(
                out,
                "Date: {}  Scope: {}",
                text(&v["date"]),
                format_scope(v)
            )?;
            let tags: Vec<&str> = items(&v["tags"]).iter().filter_map(Value::as_str).collect();
            if !tags.is_empty() {
                writeln!(out, "Tags: {}", tags.join(", "))?;
            }
            if !text(&v["author"]).is_empty() {
                writeln!(out, "Author: {}", text(&v["author"]))?;
            }
            let sup: Vec<&str> = items(&v["supersedes"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !sup.is_empty() {
                writeln!(out, "Supersedes: {}", sup.join(", "))?;
            }
            let by: Vec<&str> = items(&v["supersededBy"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !by.is_empty() {
                writeln!(out, "Superseded by: {}", by.join(", "))?;
            }
            let rules = items(&v["rules"]);
            if !rules.is_empty() {
                writeln!(out, "Rules: {}", rules.len())?;
            }
            if !text(&v["body"]).is_empty() {
                writeln!(out, "\n{}", text(&v["body"]).trim_end())?;
            }
        }
        AdrCommand::Match { full, .. } => {
            let adrs = items(&v["adrs"]);
            if adrs.is_empty() {
                writeln!(out, "No accepted ADRs match the target paths.")?;
            } else {
                for adr in adrs {
                    writeln!(
                        out,
                        "{}  ({})  {}",
                        text(&adr["id"]),
                        text(&adr["path"]),
                        text(&adr["title"])
                    )?;
                    if *full && !text(&adr["body"]).is_empty() {
                        writeln!(out, "\n{}\n", text(&adr["body"]).trim_end())?;
                    } else if !text(&adr["decision"]).is_empty() {
                        writeln!(out, "  {}", text(&adr["decision"]))?;
                    }
                }
            }
        }
        AdrCommand::Status { .. } => {
            writeln!(
                out,
                "Updated {} to {} ({})",
                text(&v["id"]),
                text(&v["status"]),
                text(&v["path"])
            )?;
            for old in items(&v["superseded"]) {
                writeln!(out, "  Marked {} as superseded", text(old))?;
            }
        }
        AdrCommand::Check { .. } => {
            let schema_errors = items(&v["schemaErrors"]);
            let violations = items(&v["ruleViolations"]);
            if v["ok"] == true {
                writeln!(
                    out,
                    "Checked {} ADR(s) across {} file(s): OK",
                    v["adrCount"].as_u64().unwrap_or(0),
                    v["checkedFiles"].as_u64().unwrap_or(0)
                )?;
            } else {
                for e in schema_errors {
                    writeln!(
                        err,
                        "schema  {} ({}): {}",
                        text(&e["id"]),
                        text(&e["path"]),
                        text(&e["message"])
                    )?;
                }
                for rv in violations {
                    let loc = match rv["line"].as_u64() {
                        Some(line) => format!("{}:{line}", text(&rv["file"])),
                        None => text(&rv["file"]).to_owned(),
                    };
                    writeln!(
                        err,
                        "rule  {}  {loc}  {} ({})",
                        text(&rv["adrId"]),
                        text(&rv["message"]),
                        text(&rv["kind"])
                    )?;
                }
            }
        }
    }
    Ok(())
}
