use super::model::{Adr, AdrStatus, ParsedAdr};
use super::parse::parse_raw;
use crate::error::{CodedError, ErrorCode};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub const DEFAULT_ADR_DIR: &str = "docs/adr";
pub const ADR_DIR_ENV: &str = "BB_ADR_DIR";

#[derive(Clone, Debug)]
pub struct LoadedFile {
    pub id: String,
    pub path: PathBuf,
    pub rel_path: String,
    pub is_symlink: bool,
    pub raw: String,
    pub parsed: ParsedAdr,
    pub superseded_by: Vec<String>,
}

impl LoadedFile {
    pub fn into_adr(self) -> Option<Adr> {
        let status = self.parsed.status?;
        let date = self.parsed.date?;
        if !self.parsed.parse_errors.is_empty() {
            return None;
        }
        Some(Adr {
            id: self.id,
            path: self.rel_path,
            title: self.parsed.title,
            status,
            date,
            scope: self.parsed.scope,
            tags: self.parsed.tags,
            author: self.parsed.author,
            supersedes: self.parsed.supersedes,
            superseded_by: self.superseded_by,
            rules: self.parsed.rules,
            decision: self.parsed.decision,
            sections: self.parsed.sections,
            body: self.parsed.body,
            raw: self.raw,
        })
    }
}

pub fn resolve_dir(repo: &Path, override_dir: Option<&str>) -> PathBuf {
    let raw = override_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var(ADR_DIR_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_ADR_DIR.to_owned());
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        repo.join(path)
    }
}

pub fn display_rel_path(repo: &Path, path: &Path) -> String {
    path.strip_prefix(repo)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn has_adr_dir(repo: &Path, override_dir: Option<&str>) -> bool {
    let dir = resolve_dir(repo, override_dir);
    fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_dir())
}

fn is_ignored_doc(name: &str) -> bool {
    name.eq_ignore_ascii_case("readme.md") || name.eq_ignore_ascii_case("index.md")
}

pub fn load_files(repo: &Path, adr_dir: &Path) -> Result<Vec<LoadedFile>> {
    if !adr_dir.exists() {
        return Ok(Vec::new());
    }
    let meta = fs::symlink_metadata(adr_dir)
        .with_context(|| format!("Failed to inspect {}", adr_dir.display()))?;
    if meta.file_type().is_symlink() {
        return Err(CodedError::err(
            ErrorCode::SymlinkAdrDir,
            format!(
                "Refusing to use symlinked ADR directory: {}",
                adr_dir.display()
            ),
        ));
    }
    if !meta.file_type().is_dir() {
        return Err(CodedError::err(
            ErrorCode::InvalidAdrDir,
            format!("ADR path is not a directory: {}", adr_dir.display()),
        ));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(adr_dir)? {
        let entry = entry?;
        let file_name_os = entry.file_name();
        let Some(file_name) = file_name_os.to_str() else {
            continue;
        };
        if !file_name.ends_with(".md") || is_ignored_doc(file_name) {
            continue;
        }
        let ftype = entry.file_type()?;
        let is_symlink = ftype.is_symlink();
        if !is_symlink && !ftype.is_file() {
            continue;
        }
        let path = entry.path();
        let id = file_name
            .strip_suffix(".md")
            .unwrap_or(file_name)
            .to_owned();
        let rel_path = display_rel_path(repo, &path);
        let raw = if is_symlink {
            String::new()
        } else {
            fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {}", path.display()))?
        };
        let parsed = if is_symlink {
            ParsedAdr {
                title: String::new(),
                status: None,
                status_raw: None,
                date: None,
                scope: Vec::new(),
                tags: Vec::new(),
                author: None,
                supersedes: Vec::new(),
                rules: Vec::new(),
                decision: String::new(),
                sections: Default::default(),
                body: String::new(),
                parse_errors: vec!["ADR file is a symlink".into()],
            }
        } else {
            parse_raw(&raw)
        };
        entries.push(LoadedFile {
            id,
            path,
            rel_path,
            is_symlink,
            raw,
            parsed,
            superseded_by: Vec::new(),
        });
    }

    entries.sort_by(|a, b| a.id.cmp(&b.id));

    let mut incoming: HashMap<String, Vec<String>> = HashMap::new();
    for entry in &entries {
        for target in &entry.parsed.supersedes {
            incoming
                .entry(target.clone())
                .or_default()
                .push(entry.id.clone());
        }
    }
    for entry in &mut entries {
        if let Some(mut refs) = incoming.remove(&entry.id) {
            refs.sort();
            refs.dedup();
            entry.superseded_by = refs;
        }
    }

    Ok(entries)
}

pub fn load_adrs(repo: &Path, adr_dir: &Path) -> Result<Vec<Adr>> {
    let files = load_files(repo, adr_dir)?;
    Ok(files.into_iter().filter_map(LoadedFile::into_adr).collect())
}

fn pick_unique_match(adrs: &[LoadedFile], matches: &[usize], query: &str) -> Result<Option<usize>> {
    match matches {
        [] => Ok(None),
        [idx] => Ok(Some(*idx)),
        many => {
            let names = many
                .iter()
                .map(|&i| adrs[i].id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(CodedError::err(
                ErrorCode::AmbiguousAdrId,
                format!("Ambiguous ADR ID {query:?}; matches: {names}"),
            ))
        }
    }
}

pub fn resolve_index(adrs: &[LoadedFile], query: &str) -> Result<usize> {
    let normalized = Path::new(query.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(query.trim());
    let needle = normalized.strip_suffix(".md").unwrap_or(normalized);
    if needle.is_empty() {
        return Err(CodedError::err(
            ErrorCode::AdrNotFound,
            "ADR ID cannot be empty",
        ));
    }

    if let Some(idx) = adrs.iter().position(|a| a.id == needle) {
        return Ok(idx);
    }

    let lower = needle.to_ascii_lowercase();
    let prefix: Vec<usize> = adrs
        .iter()
        .enumerate()
        .filter(|(_, a)| a.id.to_ascii_lowercase().starts_with(&lower))
        .map(|(i, _)| i)
        .collect();
    if let Some(idx) = pick_unique_match(adrs, &prefix, query)? {
        return Ok(idx);
    }

    let contains: Vec<usize> = adrs
        .iter()
        .enumerate()
        .filter(|(_, a)| a.id.to_ascii_lowercase().contains(&lower))
        .map(|(i, _)| i)
        .collect();
    if let Some(idx) = pick_unique_match(adrs, &contains, query)? {
        return Ok(idx);
    }

    Err(CodedError::err(
        ErrorCode::AdrNotFound,
        format!("No ADR matching {query:?}"),
    ))
}

fn ensure_not_symlink(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(CodedError::err(
            ErrorCode::SymlinkAdrFile,
            format!("Refusing to write through symlink: {}", path.display()),
        ));
    }
    Ok(())
}

pub fn ensure_dir(dir: &Path) -> Result<bool> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(CodedError::err(
                ErrorCode::SymlinkAdrDir,
                format!("Refusing to use symlinked ADR directory: {}", dir.display()),
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(CodedError::err(
                ErrorCode::InvalidAdrDir,
                format!("ADR path is not a directory: {}", dir.display()),
            ));
        }
        return Ok(false);
    }
    fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create ADR directory {}", dir.display()))?;
    Ok(true)
}

pub fn write_new_atomic(path: &Path, content: &str) -> Result<()> {
    ensure_not_symlink(path)?;
    if path.exists() {
        return Err(CodedError::err(
            ErrorCode::AdrExists,
            format!("ADR already exists: {}", path.display()),
        ));
    }
    let parent = path.parent().context("ADR path has no parent directory")?;
    ensure_dir(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.flush()?;
    tmp.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            CodedError::err(
                ErrorCode::AdrExists,
                format!("ADR already exists: {}", path.display()),
            )
        } else {
            anyhow::Error::from(e.error)
        }
    })?;
    Ok(())
}

pub fn write_replace_atomic(path: &Path, content: &str) -> Result<()> {
    ensure_not_symlink(path)?;
    let parent = path.parent().context("ADR path has no parent directory")?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.flush()?;
    tmp.persist(path)
        .map_err(|e| anyhow::Error::from(e.error))?;
    Ok(())
}

pub fn adr_matches_paths(adr: &Adr, paths: &[String]) -> bool {
    if adr.status != AdrStatus::Accepted {
        return false;
    }
    if adr.scope.is_empty() {
        return true;
    }
    if paths.is_empty() {
        return false;
    }
    let compiled = crate::glob::GlobSet::compile(&adr.scope);
    paths.iter().any(|p| compiled.is_match(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adr::model::NewAdrSpec;
    use crate::adr::render::render_new;
    use tempfile::TempDir;

    #[test]
    fn resolves_exact_prefix_substring_and_detects_ambiguity() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        for (name, title) in [
            ("20261220-use-sqlite.md", "Use SQLite"),
            ("20261221-use-redis.md", "Use Redis"),
        ] {
            let content = render_new(&NewAdrSpec {
                title,
                status: AdrStatus::Accepted,
                date: "2026-12-20",
                scope: &[],
                tags: &[],
                author: None,
                supersedes: &[],
                body: None,
            });
            fs::write(adr_dir.join(name), content).unwrap();
        }
        let loaded = load_files(dir.path(), &adr_dir).unwrap();
        assert_eq!(resolve_index(&loaded, "20261220-use-sqlite").unwrap(), 0);
        assert_eq!(resolve_index(&loaded, "20261220").unwrap(), 0);
        assert_eq!(resolve_index(&loaded, "redis").unwrap(), 1);
        assert!(resolve_index(&loaded, "2026122").is_err());
        assert!(resolve_index(&loaded, "missing").is_err());
    }
}
