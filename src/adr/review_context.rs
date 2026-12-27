use super::model::AdrStatus;
use super::rules::evaluate_rules;
use super::store::{LoadedFile, has_adr_dir, load_files, resolve_dir};
use crate::glob::GlobSet;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

struct AcceptedAdrEntry {
    file_idx: usize,
    scope: GlobSet,
    repo_wide: bool,
}

/// Pre-loaded and pre-compiled ADR index for a repository, amortized across multiple
/// reviewers and comparisons within a single `bb status` / `bb review` / TUI refresh.
pub struct AdrCache {
    repo: PathBuf,
    adr_dir: PathBuf,
    has_dir: bool,
    files: Vec<LoadedFile>,
    accepted: Vec<AcceptedAdrEntry>,
}

impl AdrCache {
    pub fn load(repo: &str) -> Self {
        let repo_path = PathBuf::from(repo);
        let adr_dir = resolve_dir(&repo_path, None);
        if !has_adr_dir(&repo_path, None) {
            return Self {
                repo: repo_path,
                adr_dir,
                has_dir: false,
                files: Vec::new(),
                accepted: Vec::new(),
            };
        }
        let files = load_files(&repo_path, &adr_dir).unwrap_or_default();
        let mut accepted = Vec::new();
        for (idx, f) in files.iter().enumerate() {
            if f.is_symlink || !f.parsed.parse_errors.is_empty() || f.parsed.date.is_none() {
                continue;
            }
            if f.parsed.status != Some(AdrStatus::Accepted) {
                continue;
            }
            let repo_wide = f.parsed.scope.is_empty();
            let scope = if repo_wide {
                GlobSet::default()
            } else {
                GlobSet::compile(&f.parsed.scope)
            };
            accepted.push(AcceptedAdrEntry {
                file_idx: idx,
                scope,
                repo_wide,
            });
        }
        Self {
            repo: repo_path,
            adr_dir,
            has_dir: true,
            files,
            accepted,
        }
    }

    pub fn has_dir(&self) -> bool {
        self.has_dir
    }

    fn matching_files(&self, changed_paths: &[String]) -> Vec<&LoadedFile> {
        self.accepted
            .iter()
            .filter(|entry| {
                entry.repo_wide
                    || (!changed_paths.is_empty()
                        && changed_paths.iter().any(|p| entry.scope.is_match(p)))
            })
            .map(|entry| &self.files[entry.file_idx])
            .collect()
    }

    /// Lightweight fingerprint of accepted ADRs governing `changed_paths`.
    /// Avoids scanning repository file contents during status/staleness checks.
    pub fn fingerprint(&self, changed_paths: &[String]) -> String {
        if self.accepted.is_empty() {
            return String::new();
        }
        let matching = self.matching_files(changed_paths);
        if matching.is_empty() {
            return String::new();
        }
        let mut hasher = Sha256::new();
        for adr in &matching {
            hasher.update(adr.id.as_bytes());
            hasher.update(b"\0");
            hasher.update(adr.raw.as_bytes());
            hasher.update(b"\0");
        }
        crate::hex::encode(&hasher.finalize())
    }

    /// Prompt block summarizing matching accepted ADRs and deterministic rule
    /// violations on `changed_paths`.
    pub fn prompt_block(&self, changed_paths: &[String]) -> Option<String> {
        if self.accepted.is_empty() {
            return None;
        }
        let matching = self.matching_files(changed_paths);
        let (_, violations) = evaluate_rules(&self.repo, &self.adr_dir, &self.files, changed_paths);
        if matching.is_empty() && violations.is_empty() {
            return None;
        }

        let mut lines = Vec::new();
        if !matching.is_empty() {
            lines.push(
                "Applicable accepted ADRs (settled decisions — respect these, do not reopen them; read the file if full rationale matters):".to_owned(),
            );
            for adr in &matching {
                let summary = if adr.parsed.decision.is_empty() {
                    adr.parsed.title.as_str()
                } else {
                    adr.parsed.decision.as_str()
                };
                lines.push(format!("- {} ({}): {}", adr.id, adr.rel_path, summary));
            }
        }
        if !violations.is_empty() {
            lines.push("Deterministic ADR rule violations on changed files:".to_owned());
            for v in &violations {
                let loc = match v.line {
                    Some(line) => format!("{}:{line}", v.file),
                    None => v.file.clone(),
                };
                lines.push(format!("- {} at {loc}: {}", v.adr_id, v.message));
            }
        }

        Some(lines.join("\n"))
    }
}

#[cfg(test)]
pub fn review_fingerprint(repo: &str, changed_paths: &[String]) -> String {
    AdrCache::load(repo).fingerprint(changed_paths)
}

/// Prompt block summarizing matching accepted ADRs and deterministic rule
/// violations on `changed_paths`.
pub fn review_prompt_block(repo: &str, changed_paths: &[String]) -> Option<String> {
    AdrCache::load(repo).prompt_block(changed_paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn fingerprint_and_prompt_block_match_scoped_paths_and_ignore_unrelated_paths() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::write(
            adr_dir.join("20261222-api.md"),
            "---\nstatus: accepted\ndate: 2026-12-22\nscope: [src/api/**]\n---\n\n# API\n\n## Context\nC\n\n## Decision\nUse repos.\n\n## Rejected Alternatives\nNone.\n",
        )
        .unwrap();

        let repo = dir.path().to_str().unwrap();
        let matching_paths = vec!["src/api/users.rs".into()];
        let unrelated_paths = vec!["src/ui/app.rs".into()];

        let fp = review_fingerprint(repo, &matching_paths);
        assert!(!fp.is_empty());
        assert!(
            review_prompt_block(repo, &matching_paths)
                .unwrap()
                .contains("Use repos.")
        );

        assert!(review_fingerprint(repo, &unrelated_paths).is_empty());
        assert!(review_prompt_block(repo, &unrelated_paths).is_none());
    }
}
