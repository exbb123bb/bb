use super::model::{AdrRule, AdrStatus, RuleKind};
use super::store::{LoadedFile, display_rel_path};
use crate::glob::{self, CompiledGlob, GlobSet};
use nix::fcntl::{AtFlags, OFlag, open, openat};
use nix::sys::stat::{Mode, SFlag, fstat, fstatat};
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use std::fs::File;
use std::io::Read as _;
use std::os::fd::{AsFd as _, BorrowedFd};
use std::path::Path;

const MAX_RULE_SCAN_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleViolation {
    pub adr_id: String,
    pub adr_path: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub kind: RuleKind,
    pub pattern: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

fn is_plain_literal(pattern: &str) -> bool {
    !pattern.bytes().any(|b| {
        matches!(
            b,
            b'\\'
                | b'.'
                | b'+'
                | b'*'
                | b'?'
                | b'('
                | b')'
                | b'|'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'^'
                | b'$'
        )
    })
}

enum CompiledMatcher {
    ForbidLiteral { needle: String },
    ForbidRegex { re: Regex, pattern: String },
    RequireLiteral { needle: String },
    RequireRegex { re: Regex, pattern: String },
    ForbidPath(CompiledGlob, String),
}

pub(crate) struct CompiledRule {
    adr_id: String,
    adr_path: String,
    paths: GlobSet,
    exclude: GlobSet,
    matcher: CompiledMatcher,
    message: String,
}

pub(crate) struct CompiledRules {
    rules: Vec<CompiledRule>,
}

impl CompiledRules {
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub(crate) fn build(rules: Vec<CompiledRule>) -> Self {
        Self { rules }
    }
}

/// Validate and compile a single ADR rule in one pass so schema validation and
/// rule execution never drift.
pub(crate) fn compile_rule(
    file: &LoadedFile,
    scope_globs: &[CompiledGlob],
    rule: &AdrRule,
    idx: usize,
    want_compiled: bool,
) -> std::result::Result<Option<CompiledRule>, String> {
    let count = usize::from(rule.forbid.is_some())
        + usize::from(rule.require.is_some())
        + usize::from(rule.forbid_path.is_some());
    if count == 0 {
        return Err(format!(
            "rules[{idx}] must set one of forbid, require, or forbid-path"
        ));
    }
    if count > 1 {
        return Err(format!(
            "rules[{idx}] must set only one of forbid, require, or forbid-path"
        ));
    }

    let mut rule_path_globs = Vec::with_capacity(rule.paths.len());
    for g in &rule.paths {
        let compiled = glob::compile(g).map_err(|e| format!("rules[{idx}].paths {e}"))?;
        rule_path_globs.push(compiled);
    }

    let mut exclude_globs = Vec::with_capacity(rule.exclude.len());
    for g in &rule.exclude {
        let compiled = glob::compile(g).map_err(|e| format!("rules[{idx}].exclude {e}"))?;
        exclude_globs.push(compiled);
    }

    let matcher_and_msg = if let Some(pat) = &rule.forbid {
        if pat.is_empty() {
            return Err(format!("rules[{idx}].forbid cannot be empty"));
        }
        if is_plain_literal(pat) {
            want_compiled.then(|| {
                (
                    CompiledMatcher::ForbidLiteral {
                        needle: pat.clone(),
                    },
                    format!("Forbidden pattern {pat:?} matched (ADR {})", file.id),
                )
            })
        } else {
            let re = RegexBuilder::new(pat)
                .multi_line(true)
                .crlf(true)
                .build()
                .map_err(|e| format!("rules[{idx}].forbid invalid regex: {e}"))?;
            want_compiled.then(|| {
                (
                    CompiledMatcher::ForbidRegex {
                        re,
                        pattern: pat.clone(),
                    },
                    format!("Forbidden pattern {pat:?} matched (ADR {})", file.id),
                )
            })
        }
    } else if let Some(pat) = &rule.require {
        if pat.is_empty() {
            return Err(format!("rules[{idx}].require cannot be empty"));
        }
        if is_plain_literal(pat) {
            want_compiled.then(|| {
                (
                    CompiledMatcher::RequireLiteral {
                        needle: pat.clone(),
                    },
                    format!("Required pattern {pat:?} missing (ADR {})", file.id),
                )
            })
        } else {
            let re = RegexBuilder::new(pat)
                .multi_line(true)
                .crlf(true)
                .build()
                .map_err(|e| format!("rules[{idx}].require invalid regex: {e}"))?;
            want_compiled.then(|| {
                (
                    CompiledMatcher::RequireRegex {
                        re,
                        pattern: pat.clone(),
                    },
                    format!("Required pattern {pat:?} missing (ADR {})", file.id),
                )
            })
        }
    } else if let Some(pat) = &rule.forbid_path {
        let compiled = glob::compile(pat).map_err(|e| format!("rules[{idx}].forbid-path {e}"))?;
        want_compiled.then(|| {
            (
                CompiledMatcher::ForbidPath(compiled, pat.clone()),
                format!("Forbidden path {pat:?} matched (ADR {})", file.id),
            )
        })
    } else {
        unreachable!()
    };

    let Some((matcher, default_msg)) = matcher_and_msg else {
        return Ok(None);
    };

    let paths = if !rule_path_globs.is_empty() {
        GlobSet::from_compiled(rule_path_globs)
    } else if !scope_globs.is_empty() {
        GlobSet::from_compiled(scope_globs.to_vec())
    } else {
        GlobSet::from_compiled(vec![glob::compile("**").unwrap()])
    };

    let exclude = GlobSet::from_compiled(exclude_globs);
    let message = rule
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .unwrap_or(default_msg);

    Ok(Some(CompiledRule {
        adr_id: file.id.clone(),
        adr_path: file.rel_path.clone(),
        paths,
        exclude,
        matcher,
        message,
    }))
}

fn is_under_dir(rel_file: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    rel_file
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

struct LineTracker<'a> {
    text: &'a str,
    rel: &'a str,
    rule: &'a CompiledRule,
    pattern: &'a str,
    prev_pos: usize,
    line_no: usize,
    last_line: Option<usize>,
}

impl<'a> LineTracker<'a> {
    fn new(text: &'a str, rel: &'a str, rule: &'a CompiledRule, pattern: &'a str) -> Self {
        Self {
            text,
            rel,
            rule,
            pattern,
            prev_pos: 0,
            line_no: 1,
            last_line: None,
        }
    }

    fn push_violation(&mut self, start: usize, end: usize, violations: &mut Vec<RuleViolation>) {
        let text = self.text;
        if start == end && start == text.len() && (text.is_empty() || text.ends_with('\n')) {
            return;
        }
        let matched = &text[start..end];
        let offset = matched.find(|c| c != '\n' && c != '\r').unwrap_or(0);
        let pos = start + offset;
        self.line_no += text[self.prev_pos..pos]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        self.prev_pos = pos;
        if self.last_line == Some(self.line_no) {
            return;
        }
        self.last_line = Some(self.line_no);
        let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
        let line = text[line_start..line_end]
            .strip_suffix('\r')
            .unwrap_or(&text[line_start..line_end]);
        violations.push(RuleViolation {
            adr_id: self.rule.adr_id.clone(),
            adr_path: self.rule.adr_path.clone(),
            file: self.rel.to_owned(),
            line: Some(self.line_no),
            kind: RuleKind::Forbid,
            pattern: self.pattern.to_owned(),
            message: self.rule.message.clone(),
            excerpt: Some(line.trim().to_owned()),
        });
    }
}

fn evaluate_file(
    repo_fd: BorrowedFd<'_>,
    rel: &str,
    compiled: &CompiledRules,
    applicable_indices: &[usize],
    buf: &mut Vec<u8>,
    violations: &mut Vec<RuleViolation>,
) -> bool {
    let needs_content = applicable_indices
        .iter()
        .any(|&i| !matches!(compiled.rules[i].matcher, CompiledMatcher::ForbidPath(_, _)));

    let text: Option<&str> = if needs_content {
        let Ok(fd) = openat(
            repo_fd,
            rel,
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
            Mode::empty(),
        ) else {
            return false;
        };
        let Ok(stat) = fstat(&fd) else {
            return false;
        };
        if SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT != SFlag::S_IFREG {
            return false;
        }
        let len = stat.st_size.max(0) as u64;
        if len <= MAX_RULE_SCAN_BYTES {
            let expected = len as usize;
            buf.clear();
            let mut file = File::from(fd);
            let read_ok = if expected == 0 {
                true
            } else {
                buf.resize(expected, 0);
                let mut filled = 0usize;
                loop {
                    match file.read(&mut buf[filled..]) {
                        Ok(0) => {
                            buf.truncate(filled);
                            break true;
                        }
                        Ok(n) => {
                            filled += n;
                            if filled == expected {
                                break true;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break false,
                    }
                }
            };
            if read_ok {
                let sample = &buf[..buf.len().min(8192)];
                if sample.contains(&0) {
                    None
                } else {
                    std::str::from_utf8(buf).ok()
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        let Ok(stat) = fstatat(repo_fd, rel, AtFlags::AT_SYMLINK_NOFOLLOW) else {
            return false;
        };
        if SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT != SFlag::S_IFREG {
            return false;
        }
        None
    };

    for &rule_idx in applicable_indices {
        let rule = &compiled.rules[rule_idx];
        match &rule.matcher {
            CompiledMatcher::ForbidPath(glob, pat) => {
                if glob.is_match_normalized(rel) {
                    violations.push(RuleViolation {
                        adr_id: rule.adr_id.clone(),
                        adr_path: rule.adr_path.clone(),
                        file: rel.to_owned(),
                        line: None,
                        kind: RuleKind::ForbidPath,
                        pattern: pat.clone(),
                        message: rule.message.clone(),
                        excerpt: None,
                    });
                }
            }
            CompiledMatcher::ForbidLiteral { needle } => {
                let Some(text) = text else {
                    continue;
                };
                if !text.contains(needle.as_str()) {
                    continue;
                }
                let mut tracker = LineTracker::new(text, rel, rule, needle);
                for (start, matched) in text.match_indices(needle.as_str()) {
                    tracker.push_violation(start, start + matched.len(), violations);
                }
            }
            CompiledMatcher::ForbidRegex { re, pattern } => {
                let Some(text) = text else {
                    continue;
                };
                let mut tracker = LineTracker::new(text, rel, rule, pattern);
                for m in re.find_iter(text) {
                    tracker.push_violation(m.start(), m.end(), violations);
                }
            }
            CompiledMatcher::RequireLiteral { needle } => {
                let Some(text) = text else {
                    continue;
                };
                if !text.contains(needle.as_str()) {
                    violations.push(RuleViolation {
                        adr_id: rule.adr_id.clone(),
                        adr_path: rule.adr_path.clone(),
                        file: rel.to_owned(),
                        line: None,
                        kind: RuleKind::Require,
                        pattern: needle.clone(),
                        message: rule.message.clone(),
                        excerpt: None,
                    });
                }
            }
            CompiledMatcher::RequireRegex { re, pattern } => {
                let Some(text) = text else {
                    continue;
                };
                if !re.is_match(text) {
                    violations.push(RuleViolation {
                        adr_id: rule.adr_id.clone(),
                        adr_path: rule.adr_path.clone(),
                        file: rel.to_owned(),
                        line: None,
                        kind: RuleKind::Require,
                        pattern: pattern.clone(),
                        message: rule.message.clone(),
                        excerpt: None,
                    });
                }
            }
        }
    }

    true
}

pub(crate) fn evaluate_compiled_rules(
    repo: &Path,
    adr_dir: &Path,
    compiled: &CompiledRules,
    target_paths: &[String],
) -> (usize, Vec<RuleViolation>) {
    if compiled.rules.is_empty() || target_paths.is_empty() {
        return (0, Vec::new());
    }

    let rel_adr_dir = display_rel_path(repo, adr_dir);
    let prefix = rel_adr_dir.trim_matches('/');

    // Filter paths against compiled globs in a flat arena BEFORE touching the filesystem.
    let mut matched: Vec<(&str, usize, usize)> = Vec::new();
    let mut rule_arena: Vec<usize> = Vec::new();

    for raw_path in target_paths {
        let rel = raw_path.trim_start_matches("./").trim_start_matches('/');
        if rel.is_empty() || is_under_dir(rel, prefix) {
            continue;
        }
        let start = rule_arena.len();
        for (rule_idx, rule) in compiled.rules.iter().enumerate() {
            if rule.paths.is_match_normalized(rel) && !rule.exclude.is_match_normalized(rel) {
                rule_arena.push(rule_idx);
            }
        }
        if rule_arena.len() > start {
            matched.push((rel, start, rule_arena.len()));
        }
    }

    if matched.is_empty() {
        return (0, Vec::new());
    }

    let Ok(repo_dir_fd) = open(
        repo,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
        Mode::empty(),
    ) else {
        return (0, Vec::new());
    };
    let repo_fd = repo_dir_fd.as_fd();

    // Parallelize file I/O + rule evaluation when enough files match; preserve deterministic order.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    if matched.len() < 32 || threads <= 1 {
        let mut checked_files = 0;
        let mut violations = Vec::new();
        let mut buf = Vec::with_capacity(8192);
        for &(rel, start, end) in &matched {
            if evaluate_file(
                repo_fd,
                rel,
                compiled,
                &rule_arena[start..end],
                &mut buf,
                &mut violations,
            ) {
                checked_files += 1;
            }
        }
        return (checked_files, violations);
    }

    let chunk_size = matched.len().div_ceil(threads);
    let arena_slice = rule_arena.as_slice();
    let chunk_results: Vec<(usize, Vec<RuleViolation>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = matched
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut checked_files = 0;
                    let mut violations = Vec::new();
                    let mut buf = Vec::with_capacity(8192);
                    for &(rel, start, end) in chunk {
                        if evaluate_file(
                            repo_fd,
                            rel,
                            compiled,
                            &arena_slice[start..end],
                            &mut buf,
                            &mut violations,
                        ) {
                            checked_files += 1;
                        }
                    }
                    (checked_files, violations)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });

    let mut checked_files = 0;
    let mut violations = Vec::new();
    for (c, mut v) in chunk_results {
        checked_files += c;
        violations.append(&mut v);
    }
    (checked_files, violations)
}

pub fn evaluate_rules(
    repo: &Path,
    adr_dir: &Path,
    files: &[LoadedFile],
    target_paths: &[String],
) -> (usize, Vec<RuleViolation>) {
    let mut compiled = Vec::new();
    for f in files
        .iter()
        .filter(|f| !f.is_symlink && f.parsed.status == Some(AdrStatus::Accepted))
    {
        if f.parsed.rules.is_empty() {
            continue;
        }
        let scope_globs: Vec<CompiledGlob> = f
            .parsed
            .scope
            .iter()
            .filter_map(|g| glob::compile(g).ok())
            .collect();
        for (idx, r) in f.parsed.rules.iter().enumerate() {
            if let Ok(Some(c)) = compile_rule(f, &scope_globs, r, idx, true) {
                compiled.push(c);
            }
        }
    }
    let rules = CompiledRules::build(compiled);
    evaluate_compiled_rules(repo, adr_dir, &rules, target_paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adr::schema::validate_schema;
    use crate::adr::store::load_files;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn evaluates_forbid_require_and_forbid_path_rules() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src/api")).unwrap();
        fs::create_dir_all(dir.path().join("src/repositories")).unwrap();
        fs::create_dir_all(dir.path().join("src/legacy")).unwrap();

        fs::write(
            adr_dir.join("20261222-repo-pattern.md"),
            r#"---
status: accepted
date: 2026-12-22
scope: [src/**]
rules:
  - forbid: "from ['\"]@prisma/client['\"]"
    paths: [src/api/**]
    exclude: [src/repositories/**]
    message: "Use src/repositories/"
  - require: "^// @strict$"
    paths: [src/api/**]
    message: "Missing strict header"
  - forbid-path: "src/legacy/**"
    message: "No legacy files"
---

# Repo Pattern

## Context
Ctx

## Decision
Dec

## Rejected Alternatives
Alt
"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("src/api/users.ts"),
            "import { PrismaClient } from '@prisma/client';\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/repositories/users.ts"),
            "import { PrismaClient } from '@prisma/client';\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/legacy/old.ts"),
            "export const x = 1;\n",
        )
        .unwrap();

        let files = load_files(dir.path(), &adr_dir).unwrap();
        assert!(validate_schema(&files).is_empty());

        let targets = vec![
            "src/api/users.ts".into(),
            "src/repositories/users.ts".into(),
            "src/legacy/old.ts".into(),
            "docs/adr/20261222-repo-pattern.md".into(),
        ];
        let (checked, violations) = evaluate_rules(dir.path(), &adr_dir, &files, &targets);
        assert_eq!(checked, 3);
        assert_eq!(violations.len(), 3);
        assert!(violations.iter().any(|v| {
            v.kind == RuleKind::Forbid && v.file == "src/api/users.ts" && v.line == Some(1)
        }));
        assert!(
            violations
                .iter()
                .any(|v| v.kind == RuleKind::Require && v.file == "src/api/users.ts")
        );
        assert!(
            violations
                .iter()
                .any(|v| v.kind == RuleKind::ForbidPath && v.file == "src/legacy/old.ts")
        );
    }

    #[test]
    fn evaluates_unicode_property_regex_rules() {
        let dir = tempfile::tempdir().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();

        fs::write(
            adr_dir.join("20261225-unicode-rules.md"),
            r#"---
status: accepted
date: 2026-12-25
scope: [src/**]
rules:
  - forbid: '\p{Script=Cyrillic}'
    message: "No Cyrillic homoglyphs"
  - require: '^\p{L}+='
    message: "Must start with a Unicode letter assignment"
---

# Unicode Rules

## Context
Ctx

## Decision
Dec

## Rejected Alternatives
Alt
"#,
        )
        .unwrap();
        fs::write(dir.path().join("src/good.txt"), "café=1\n").unwrap();
        fs::write(dir.path().join("src/bad.txt"), "123=абв\n").unwrap();

        let files = load_files(dir.path(), &adr_dir).unwrap();
        assert!(validate_schema(&files).is_empty());

        let targets = vec!["src/good.txt".into(), "src/bad.txt".into()];
        let (checked, violations) = evaluate_rules(dir.path(), &adr_dir, &files, &targets);
        assert_eq!(checked, 2);
        assert_eq!(violations.len(), 2);
        assert!(violations.iter().any(|v| {
            v.kind == RuleKind::Forbid && v.file == "src/bad.txt" && v.line == Some(1)
        }));
        assert!(
            violations
                .iter()
                .any(|v| v.kind == RuleKind::Require && v.file == "src/bad.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn evaluate_rules_skips_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();

        fs::write(
            adr_dir.join("20261225-fifo-safety.md"),
            r#"---
status: accepted
date: 2026-12-25
scope: [src/**]
rules:
  - forbid: "forbidden"
    message: "No forbidden text"
---

# FIFO Safety

## Context
Ctx

## Decision
Dec

## Rejected Alternatives
Alt
"#,
        )
        .unwrap();

        let fifo = dir.path().join("src/pipe.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        let files = load_files(dir.path(), &adr_dir).unwrap();
        let targets = vec!["src/pipe.fifo".into()];
        let (checked, violations) = evaluate_rules(dir.path(), &adr_dir, &files, &targets);
        assert_eq!(checked, 0);
        assert!(violations.is_empty());
    }

    #[test]
    fn evaluates_multiline_forbid_and_crlf_require_rules() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();

        fs::write(
            adr_dir.join("20261225-multiline-rules.md"),
            r#"---
status: accepted
date: 2026-12-25
scope: [src/**]
rules:
  - forbid: "import\\s+\\{[^}]*\\}\\s+from\\s+['\"]@prisma/client['\"]"
    message: "No direct Prisma imports"
  - forbid: "BEGIN_BAD\nEND_BAD"
    message: "No bad block"
  - require: "^// @strict$"
    message: "Missing strict header"
---

# Multiline Rules

## Context
Ctx

## Decision
Dec

## Rejected Alternatives
Alt
"#,
        )
        .unwrap();

        fs::write(
            dir.path().join("src/multiline.ts"),
            concat!(
                "// @strict\n",
                "import { Single } from '@prisma/client';\n",
                "const ok = true;\n",
                "import {\n",
                "  Multi,\n",
                "} from '@prisma/client';\n",
                "BEGIN_BAD\n",
                "END_BAD\n",
            ),
        )
        .unwrap();
        fs::write(
            dir.path().join("src/crlf.ts"),
            "// @strict\r\nexport const x = 1;\r\n",
        )
        .unwrap();

        let files = load_files(dir.path(), &adr_dir).unwrap();
        assert!(validate_schema(&files).is_empty());

        let targets = vec!["src/multiline.ts".into(), "src/crlf.ts".into()];
        let (checked, violations) = evaluate_rules(dir.path(), &adr_dir, &files, &targets);
        assert_eq!(checked, 2);

        let multiline_forbids: Vec<_> = violations
            .iter()
            .filter(|v| v.file == "src/multiline.ts" && v.kind == RuleKind::Forbid)
            .collect();
        assert_eq!(multiline_forbids.len(), 3, "violations: {violations:#?}");
        assert!(
            multiline_forbids
                .iter()
                .any(|v| v.line == Some(2) && v.message == "No direct Prisma imports")
        );
        assert!(
            multiline_forbids
                .iter()
                .any(|v| v.line == Some(4) && v.message == "No direct Prisma imports")
        );
        assert!(
            multiline_forbids
                .iter()
                .any(|v| v.line == Some(7) && v.message == "No bad block")
        );

        assert!(
            !violations.iter().any(|v| v.file == "src/crlf.ts"),
            "CRLF file with matching require header should have no violations: {violations:#?}"
        );
    }

    #[test]
    fn forbid_deduplicates_same_line_and_skips_phantom_eof_line() {
        let dir = TempDir::new().unwrap();
        let adr_dir = dir.path().join("docs/adr");
        fs::create_dir_all(&adr_dir).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();

        fs::write(
            adr_dir.join("20261225-line-edges.md"),
            r#"---
status: accepted
date: 2026-12-25
scope: [src/**]
rules:
  - forbid: "eval\\("
    message: "No eval"
  - forbid: "^$"
    message: "No blank lines"
---

# Line Edges

## Context
Ctx

## Decision
Dec

## Rejected Alternatives
Alt
"#,
        )
        .unwrap();

        fs::write(dir.path().join("src/clean.ts"), "const x = 1;\n").unwrap();
        fs::write(
            dir.path().join("src/edges.ts"),
            "eval(a); eval(b);\n\nconst ok = 1;\n",
        )
        .unwrap();

        let files = load_files(dir.path(), &adr_dir).unwrap();
        let targets = vec!["src/clean.ts".into(), "src/edges.ts".into()];
        let (checked, violations) = evaluate_rules(dir.path(), &adr_dir, &files, &targets);
        assert_eq!(checked, 2);
        assert!(
            !violations.iter().any(|v| v.file == "src/clean.ts"),
            "trailing newline must not trigger ^$: {violations:#?}"
        );
        let edge_violations: Vec<_> = violations
            .iter()
            .filter(|v| v.file == "src/edges.ts")
            .collect();
        assert_eq!(edge_violations.len(), 2, "violations: {violations:#?}");
        assert!(
            edge_violations
                .iter()
                .any(|v| v.line == Some(1) && v.message == "No eval")
        );
        assert!(
            edge_violations
                .iter()
                .any(|v| v.line == Some(2) && v.message == "No blank lines")
        );
    }
}
