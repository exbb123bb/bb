use super::model::{AdrStatus, validate_date};
use super::rules::{CompiledRules, RuleViolation, compile_rule};
use super::store::LoadedFile;
use crate::glob;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

const REQUIRED_SECTIONS: &[(&str, &str)] = &[
    ("context", "Context"),
    ("decision", "Decision"),
    ("rejected alternatives", "Rejected Alternatives"),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaError {
    pub id: String,
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    pub ok: bool,
    pub adr_dir: String,
    pub adr_count: usize,
    pub checked_files: usize,
    pub schema_errors: Vec<SchemaError>,
    pub rule_violations: Vec<RuleViolation>,
}

pub(crate) fn validate_and_compile(files: &[LoadedFile]) -> (Vec<SchemaError>, CompiledRules) {
    let mut errors = Vec::new();
    let mut compiled = Vec::new();
    let by_id: HashMap<&str, &LoadedFile> = files.iter().map(|f| (f.id.as_str(), f)).collect();

    for file in files {
        let push = |errors: &mut Vec<SchemaError>, message: String| {
            errors.push(SchemaError {
                id: file.id.clone(),
                path: file.rel_path.clone(),
                message,
            });
        };

        for err in &file.parsed.parse_errors {
            push(&mut errors, err.clone());
        }
        if file.is_symlink {
            continue;
        }
        if file.parsed.status.is_none() && file.parsed.status_raw.is_none() {
            push(
                &mut errors,
                "missing required frontmatter field 'status'".into(),
            );
        }
        match file.parsed.date.as_deref() {
            None => push(
                &mut errors,
                "missing required frontmatter field 'date'".into(),
            ),
            Some(date) => {
                if let Err(e) = validate_date(date) {
                    push(&mut errors, e);
                }
            }
        }
        if file.parsed.title.trim().is_empty() {
            push(&mut errors, "missing '# Title' heading".into());
        }
        for &(key, label) in REQUIRED_SECTIONS {
            if file
                .parsed
                .sections
                .get(key)
                .is_none_or(|body| body.trim().is_empty())
            {
                push(
                    &mut errors,
                    format!("missing or empty '## {label}' section"),
                );
            }
        }
        let mut scope_globs = Vec::with_capacity(file.parsed.scope.len());
        for g in &file.parsed.scope {
            match glob::compile(g) {
                Ok(compiled_glob) => scope_globs.push(compiled_glob),
                Err(e) => push(&mut errors, format!("scope: {e}")),
            }
        }
        let is_accepted = file.parsed.status == Some(AdrStatus::Accepted);
        for (idx, rule) in file.parsed.rules.iter().enumerate() {
            match compile_rule(file, &scope_globs, rule, idx, is_accepted) {
                Ok(Some(c)) => compiled.push(c),
                Ok(None) => {}
                Err(e) => push(&mut errors, e),
            }
        }
        for target in &file.parsed.supersedes {
            if target == &file.id {
                push(&mut errors, "ADR cannot supersede itself".into());
            } else if !by_id.contains_key(target.as_str()) {
                push(
                    &mut errors,
                    format!("supersedes references unknown ADR {target:?}"),
                );
            } else if is_accepted
                && let Some(old) = by_id.get(target.as_str())
                && old.parsed.status == Some(AdrStatus::Accepted)
            {
                push(
                    &mut errors,
                    format!(
                        "accepted ADR supersedes {target:?}, which is still 'accepted' (run `bb adr status {target} superseded`)"
                    ),
                );
            }
        }
    }

    detect_supersession_cycles(files, &by_id, &mut errors);
    (errors, CompiledRules::build(compiled))
}

#[cfg(test)]
pub fn validate_schema(files: &[LoadedFile]) -> Vec<SchemaError> {
    validate_and_compile(files).0
}

fn detect_supersession_cycles(
    files: &[LoadedFile],
    by_id: &HashMap<&str, &LoadedFile>,
    errors: &mut Vec<SchemaError>,
) {
    let mut state: HashMap<&str, u8> = HashMap::new(); // 1 = visiting, 2 = done
    for file in files {
        if state.get(file.id.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(file.id.as_str(), 0)];
        let mut path_set: HashSet<&str> = HashSet::new();
        state.insert(file.id.as_str(), 1);
        path_set.insert(file.id.as_str());
        while let Some((node, next_idx)) = stack.last_mut() {
            let edges = by_id
                .get(*node)
                .map(|f| f.parsed.supersedes.as_slice())
                .unwrap_or(&[]);
            if *next_idx >= edges.len() {
                let done = *node;
                stack.pop();
                path_set.remove(done);
                state.insert(done, 2);
                continue;
            }
            let target = edges[*next_idx].as_str();
            *next_idx += 1;
            if target == *node || !by_id.contains_key(target) {
                continue;
            }
            if path_set.contains(target) {
                if let Some(f) = by_id.get(*node) {
                    errors.push(SchemaError {
                        id: f.id.clone(),
                        path: f.rel_path.clone(),
                        message: format!("supersession cycle involving {target:?}"),
                    });
                }
            } else if state.get(target).copied().unwrap_or(0) == 0 {
                state.insert(target, 1);
                path_set.insert(target);
                stack.push((target, 0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adr::rules::evaluate_rules;
    use crate::adr::store::load_files;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn schema_catches_missing_sections_and_stale_superseded_adr() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::write(
            adr_dir.join("20260101-old.md"),
            "---\nstatus: accepted\ndate: 2026-01-01\n---\n\n# Old\n\n## Context\nA\n\n## Decision\nB\n\n## Rejected Alternatives\nC\n",
        )
        .unwrap();
        fs::write(
            adr_dir.join("20260201-new.md"),
            "---\nstatus: accepted\ndate: 2026-02-01\nsupersedes: [20260101-old]\n---\n\n# New\n\n## Context\nA\n\n## Decision\nB\n",
        )
        .unwrap();
        let files = load_files(dir.path(), &adr_dir).unwrap();
        let errs = validate_schema(&files);
        assert!(
            errs.iter()
                .any(|e| e.id == "20260201-new" && e.message.contains("Rejected Alternatives"))
        );
        assert!(
            errs.iter()
                .any(|e| e.id == "20260201-new" && e.message.contains("still 'accepted'"))
        );
    }

    #[test]
    fn schema_detects_cycles_invalid_rules_and_skips_proposed_rules() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();

        fs::write(
            adr_dir.join("20260101-a.md"),
            "---\nstatus: proposed\ndate: 2026-01-01\nsupersedes: [20260102-b]\nrules:\n  - forbid: \"eval\\\\(\"\n    require: \"strict\"\n---\n\n# A\n\n## Context\nA\n\n## Decision\nB\n\n## Rejected Alternatives\nC\n",
        )
        .unwrap();
        fs::write(
            adr_dir.join("20260102-b.md"),
            "---\nstatus: proposed\ndate: 2026-01-02\nsupersedes: [20260101-a]\nrules:\n  - forbid: \"[unclosed\"\n---\n\n# B\n\n## Context\nA\n\n## Decision\nB\n\n## Rejected Alternatives\nC\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/a.js"), "eval('x');\n").unwrap();

        let files = load_files(dir.path(), &adr_dir).unwrap();
        let errs = validate_schema(&files);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("only one of forbid"))
        );
        assert!(errs.iter().any(|e| e.message.contains("invalid regex")));
        assert!(
            errs.iter()
                .any(|e| e.message.contains("supersession cycle"))
        );

        let (checked, violations) =
            evaluate_rules(dir.path(), &adr_dir, &files, &["src/a.js".into()]);
        assert_eq!(checked, 0);
        assert!(violations.is_empty());
    }
}
