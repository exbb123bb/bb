pub mod model;
pub mod parse;
pub mod render;
pub mod review_context;
pub mod rules;
pub mod schema;
pub mod store;

use crate::cli::{Adr as AdrCmd, AdrStatusArg};
use crate::domain::Mode;
use crate::error::{CodedError, ErrorCode};
use crate::git;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

pub use review_context::{AdrCache, review_prompt_block};

use model::{Adr, AdrRule, AdrStatus, NewAdrSpec, adr_id, slugify, validate_date};
use render::{render_new, rewrite_status};
use rules::{RuleViolation, evaluate_compiled_rules};
use schema::{CheckReport, validate_and_compile};
use store::{
    adr_matches_paths, display_rel_path, ensure_dir, has_adr_dir as dir_exists, load_adrs,
    load_files, resolve_dir, resolve_index, write_new_atomic, write_replace_atomic,
};

pub fn has_adr_dir(repo: &str) -> bool {
    dir_exists(Path::new(repo), None)
}

impl From<AdrStatusArg> for AdrStatus {
    fn from(value: AdrStatusArg) -> Self {
        match value {
            AdrStatusArg::Proposed => Self::Proposed,
            AdrStatusArg::Accepted => Self::Accepted,
            AdrStatusArg::Deprecated => Self::Deprecated,
            AdrStatusArg::Superseded => Self::Superseded,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdrSummary<'a> {
    id: &'a str,
    path: &'a str,
    title: &'a str,
    status: AdrStatus,
    date: &'a str,
    scope: &'a [String],
    tags: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<&'a str>,
    supersedes: &'a [String],
    superseded_by: &'a [String],
    decision: &'a str,
    rule_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rules: Option<&'a [AdrRule]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

impl<'a> AdrSummary<'a> {
    fn from_adr(adr: &'a Adr, full: bool) -> Self {
        Self {
            id: &adr.id,
            path: &adr.path,
            title: &adr.title,
            status: adr.status,
            date: &adr.date,
            scope: &adr.scope,
            tags: &adr.tags,
            author: adr.author.as_deref(),
            supersedes: &adr.supersedes,
            superseded_by: &adr.superseded_by,
            decision: &adr.decision,
            rule_count: adr.rules.len(),
            rules: full.then_some(adr.rules.as_slice()),
            body: full.then_some(adr.body.as_str()),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitResult {
    dir: String,
    created: bool,
    agents_snippet: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewResult<'a> {
    id: String,
    path: String,
    title: &'a str,
    status: AdrStatus,
    date: String,
    scope: &'a [String],
    tags: &'a [String],
    supersedes: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListResult<'a> {
    dir: String,
    adrs: Vec<AdrSummary<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MatchResult<'a> {
    dir: String,
    paths: Vec<String>,
    adrs: Vec<AdrSummary<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusResult {
    id: String,
    path: String,
    status: AdrStatus,
    superseded: Vec<String>,
}

fn today_utc() -> String {
    let now = DateTime::<Utc>::from(SystemTime::now());
    now.format("%Y-%m-%d").to_string()
}

fn diff_paths(repo: &str, mode: Option<Mode>) -> Result<Vec<String>> {
    let (branch, head) = git::branch_and_head(repo)?;
    let target = match mode {
        Some(m) => git::target_at_head(repo, &branch, m, head.as_deref())?,
        None => git::target_at_head(repo, &branch, Mode::Branch, head.as_deref())
            .or_else(|_| git::target_at_head(repo, &branch, Mode::Uncommitted, head.as_deref()))?,
    };
    git::diff_names(repo, &target.base, target.tree.as_deref())
}

pub fn dispatch(cmd: &AdrCmd, mode: Option<Mode>) -> Result<(Value, bool)> {
    let repo_str = git::repo()
        .map_err(|_| CodedError::err(ErrorCode::NotGitRepo, "Not in a Git repository"))?;
    let repo = Path::new(&repo_str);
    let adr_dir = resolve_dir(repo, cmd.dir.as_deref());
    let rel_dir = display_rel_path(repo, &adr_dir);

    match &cmd.command {
        crate::cli::AdrCommand::Init => {
            let created = ensure_dir(&adr_dir)?;
            let agents_snippet = format!(
                "## Architecture decisions\n\nActive decisions live in `{rel_dir}/`. Before planning or editing, run `bb adr match <paths> --json` (or `bb adr list --json`) to check settled constraints. For major architectural choices, draft a `proposed` ADR with `bb adr new` and run `bb adr check --diff` before finishing."
            );
            Ok((
                json!(InitResult {
                    dir: rel_dir,
                    created,
                    agents_snippet,
                }),
                true,
            ))
        }
        crate::cli::AdrCommand::New {
            title,
            status,
            date,
            scope,
            tags,
            author,
            supersedes,
            body_file,
        } => {
            let date_str = date.clone().unwrap_or_else(today_utc);
            validate_date(&date_str).map_err(|e| CodedError::err(ErrorCode::InvalidDate, e))?;
            let slug = slugify(title);
            let id = adr_id(&date_str, &slug)
                .map_err(|e| CodedError::err(ErrorCode::InvalidTitle, e))?;

            let existing = load_files(repo, &adr_dir)?;
            let mut resolved_supersedes = Vec::new();
            for s in supersedes {
                let idx = resolve_index(&existing, s)?;
                resolved_supersedes.push(existing[idx].id.clone());
            }

            let custom_body = match body_file.as_deref() {
                Some("-") => {
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    Some(buf)
                }
                Some(path) => Some(std::fs::read_to_string(path)?),
                None => None,
            };

            let target_status: AdrStatus = (*status).into();
            let content = render_new(&NewAdrSpec {
                title,
                status: target_status,
                date: &date_str,
                scope,
                tags,
                author: author.as_deref(),
                supersedes: &resolved_supersedes,
                body: custom_body.as_deref(),
            });

            let file_path = adr_dir.join(format!("{id}.md"));
            write_new_atomic(&file_path, &content)?;
            let rel_path = display_rel_path(repo, &file_path);

            Ok((
                json!(NewResult {
                    id,
                    path: rel_path,
                    title,
                    status: target_status,
                    date: date_str,
                    scope,
                    tags,
                    supersedes: resolved_supersedes,
                }),
                true,
            ))
        }
        crate::cli::AdrCommand::List {
            all,
            status,
            tag,
            query,
        } => {
            let adrs = load_adrs(repo, &adr_dir)?;
            let wanted: Vec<AdrStatus> = if !status.is_empty() {
                status.iter().copied().map(Into::into).collect()
            } else if *all {
                vec![
                    AdrStatus::Proposed,
                    AdrStatus::Accepted,
                    AdrStatus::Deprecated,
                    AdrStatus::Superseded,
                ]
            } else {
                vec![AdrStatus::Accepted]
            };
            let q = query.as_deref().map(str::to_ascii_lowercase);
            let t = tag.as_deref().map(str::to_ascii_lowercase);

            let items: Vec<AdrSummary<'_>> = adrs
                .iter()
                .filter(|adr| wanted.contains(&adr.status))
                .filter(|adr| {
                    t.as_ref().is_none_or(|needle| {
                        adr.tags
                            .iter()
                            .any(|tag| tag.to_ascii_lowercase() == *needle)
                    })
                })
                .filter(|adr| {
                    q.as_ref().is_none_or(|needle| {
                        adr.id.to_ascii_lowercase().contains(needle)
                            || adr.title.to_ascii_lowercase().contains(needle)
                            || adr.decision.to_ascii_lowercase().contains(needle)
                            || adr.body.to_ascii_lowercase().contains(needle)
                    })
                })
                .map(|adr| AdrSummary::from_adr(adr, false))
                .collect();

            Ok((
                json!(ListResult {
                    dir: rel_dir,
                    adrs: items,
                }),
                true,
            ))
        }
        crate::cli::AdrCommand::Show { id } => {
            let files = load_files(repo, &adr_dir)?;
            let idx = resolve_index(&files, id)?;
            let loaded = files.into_iter().nth(idx).unwrap();
            let Some(adr) = loaded.into_adr() else {
                return Err(CodedError::err(
                    ErrorCode::InvalidAdr,
                    format!("ADR {id:?} has frontmatter errors; run `bb adr check`"),
                ));
            };
            Ok((json!(AdrSummary::from_adr(&adr, true)), true))
        }
        crate::cli::AdrCommand::Match { paths, diff, full } => {
            let target_paths = if *diff {
                diff_paths(&repo_str, mode)?
            } else {
                paths.clone()
            };
            let adrs = load_adrs(repo, &adr_dir)?;
            let matched: Vec<AdrSummary<'_>> = adrs
                .iter()
                .filter(|adr| adr_matches_paths(adr, &target_paths))
                .map(|adr| AdrSummary::from_adr(adr, *full))
                .collect();
            Ok((
                json!(MatchResult {
                    dir: rel_dir,
                    paths: target_paths,
                    adrs: matched,
                }),
                true,
            ))
        }
        crate::cli::AdrCommand::Status {
            id,
            status,
            no_cascade,
        } => {
            let files = load_files(repo, &adr_dir)?;
            let idx = resolve_index(&files, id)?;
            let target = &files[idx];
            if target.is_symlink {
                return Err(CodedError::err(
                    ErrorCode::SymlinkAdrFile,
                    format!("Refusing to update symlinked ADR: {}", target.rel_path),
                ));
            }
            let new_status: AdrStatus = (*status).into();
            let updated_raw = rewrite_status(&target.raw, new_status)?;
            write_replace_atomic(&target.path, &updated_raw)?;

            let mut cascaded = Vec::new();
            if new_status == AdrStatus::Accepted && !*no_cascade {
                for old_id in &target.parsed.supersedes {
                    if let Some(old) = files.iter().find(|f| &f.id == old_id)
                        && !old.is_symlink
                        && old.parsed.status != Some(AdrStatus::Superseded)
                    {
                        let old_updated = rewrite_status(&old.raw, AdrStatus::Superseded)?;
                        write_replace_atomic(&old.path, &old_updated)?;
                        cascaded.push(old.id.clone());
                    }
                }
            }

            Ok((
                json!(StatusResult {
                    id: target.id.clone(),
                    path: target.rel_path.clone(),
                    status: new_status,
                    superseded: cascaded,
                }),
                true,
            ))
        }
        crate::cli::AdrCommand::Check {
            paths,
            diff,
            schema_only,
        } => {
            // Overlap ADR parsing & compilation with Git file/diff enumeration.
            let (files_res, target_paths_res) = if !*schema_only && paths.is_empty() {
                std::thread::scope(|s| {
                    let h_paths = s.spawn(|| {
                        if *diff {
                            diff_paths(&repo_str, mode)
                        } else {
                            git::repo_files(repo)
                        }
                    });
                    let files_res = load_files(repo, &adr_dir);
                    (files_res, Some(h_paths.join().unwrap()))
                })
            } else {
                (load_files(repo, &adr_dir), None)
            };
            let files = files_res?;
            let (schema_errors, compiled_rules) = validate_and_compile(&files);
            let (checked_files, rule_violations): (usize, Vec<RuleViolation>) =
                if *schema_only || compiled_rules.is_empty() {
                    (0, Vec::new())
                } else {
                    let target_paths = match target_paths_res {
                        Some(res) => res?,
                        None => paths.clone(),
                    };
                    evaluate_compiled_rules(repo, &adr_dir, &compiled_rules, &target_paths)
                };
            let ok = schema_errors.is_empty() && rule_violations.is_empty();
            let report = CheckReport {
                ok,
                adr_dir: rel_dir,
                adr_count: files.len(),
                checked_files,
                schema_errors,
                rule_violations,
            };
            Ok((serde_json::to_value(report)?, ok))
        }
    }
}
