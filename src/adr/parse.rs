use super::model::{AdrRule, AdrStatus, ParsedAdr};
use std::collections::BTreeMap;
use std::str::FromStr;

fn strip_comment(value: &str) -> &str {
    let bytes = value.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'"') => {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') if b == b'\'' => {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            None if b == b'"' || b == b'\'' => {
                quote = Some(b);
            }
            None if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return value[..i].trim_end();
            }
            _ => {}
        }
        i += 1;
    }
    value.trim_end()
}

pub fn unquote(raw: &str) -> String {
    let trimmed = strip_comment(raw.trim()).trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        let inner = &trimmed[1..trimmed.len() - 1];
        return inner.replace("''", "'");
    }
    trimmed.to_owned()
}

fn parse_inline_list(raw: &str) -> std::result::Result<Vec<String>, String> {
    let trimmed = strip_comment(raw.trim()).trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(format!("malformed inline list: {trimmed:?}"));
    };
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('"') => {
                current.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                current.push(ch);
                if ch == '\'' {
                    if chars.peek() == Some(&'\'') {
                        current.push(chars.next().unwrap());
                    } else {
                        quote = None;
                    }
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                ',' => {
                    let val = unquote(&current);
                    if !val.is_empty() {
                        items.push(val);
                    }
                    current.clear();
                }
                _ => current.push(ch),
            },
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(format!("unclosed quote in list: {trimmed:?}"));
    }
    let val = unquote(&current);
    if !val.is_empty() {
        items.push(val);
    }
    Ok(items)
}

pub(crate) fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            let fm = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Some((fm, body));
        }
        offset += line.len();
    }
    if rest.trim_end_matches(['\r', '\n']) == "---" {
        return Some(("", ""));
    }
    None
}

pub(crate) fn split_kv(line: &str) -> Option<(&str, &str)> {
    let idx = line.find(':')?;
    let key = line[..idx].trim();
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some((key, line[idx + 1..].trim()))
}

pub(crate) fn indent_of(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn parse_markdown_body(body: &str) -> (String, BTreeMap<String, String>) {
    let mut title = String::new();
    let mut sections: BTreeMap<String, String> = BTreeMap::new();
    let mut current_key: Option<String> = None;
    let mut current_buf = String::new();
    let mut fence: Option<char> = None;

    let flush =
        |sections: &mut BTreeMap<String, String>, key: &mut Option<String>, buf: &mut String| {
            if let Some(k) = key.take() {
                if let Some(existing) = sections.get_mut(&k) {
                    if !buf.is_empty() {
                        if !existing.is_empty() {
                            existing.push('\n');
                        }
                        existing.push_str(buf);
                    }
                } else {
                    sections.insert(k, std::mem::take(buf));
                }
                buf.clear();
            }
        };

    for line in body.lines() {
        let trimmed = line.trim_start();
        if let Some(f) = fence {
            let marker = if f == '`' { "```" } else { "~~~" };
            if trimmed.starts_with(marker) {
                fence = None;
            }
            if current_key.is_some() {
                if !current_buf.is_empty() {
                    current_buf.push('\n');
                }
                current_buf.push_str(line);
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some('`');
        } else if trimmed.starts_with("~~~") {
            fence = Some('~');
        } else if title.is_empty()
            && let Some(h1) = trimmed.strip_prefix("# ")
        {
            title = h1.trim().to_owned();
            continue;
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            flush(&mut sections, &mut current_key, &mut current_buf);
            let key = h2.trim().to_ascii_lowercase();
            sections.entry(key.clone()).or_default();
            current_key = Some(key);
            continue;
        }
        if current_key.is_some() {
            if !current_buf.is_empty() {
                current_buf.push('\n');
            }
            current_buf.push_str(line);
        }
    }
    flush(&mut sections, &mut current_key, &mut current_buf);

    for body in sections.values_mut() {
        let trimmed = body.trim();
        if trimmed.len() != body.len() {
            *body = trimmed.to_owned();
        }
    }
    (title, sections)
}

fn first_decision_line(section: Option<&String>) -> String {
    let Some(text) = section else {
        return String::new();
    };
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() {
                break;
            }
            continue;
        }
        let cleaned = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(cleaned);
        if out.len() >= 140 {
            break;
        }
    }
    out
}

fn assign_rule_field(
    rule: &mut AdrRule,
    key: &str,
    val: &str,
    errors: &mut Vec<String>,
) -> Option<&'static str> {
    let val_clean = strip_comment(val).trim();
    match key {
        "forbid" => {
            rule.forbid = Some(unquote(val_clean));
            None
        }
        "require" => {
            rule.require = Some(unquote(val_clean));
            None
        }
        "forbid-path" | "forbid_path" => {
            rule.forbid_path = Some(unquote(val_clean));
            None
        }
        "message" => {
            rule.message = Some(unquote(val_clean));
            None
        }
        "paths" => {
            if val_clean.is_empty() {
                Some("paths")
            } else if val_clean.starts_with('[') {
                match parse_inline_list(val_clean) {
                    Ok(list) => rule.paths = list,
                    Err(e) => errors.push(format!("rules.paths: {e}")),
                }
                None
            } else {
                rule.paths.push(unquote(val_clean));
                None
            }
        }
        "exclude" => {
            if val_clean.is_empty() {
                Some("exclude")
            } else if val_clean.starts_with('[') {
                match parse_inline_list(val_clean) {
                    Ok(list) => rule.exclude = list,
                    Err(e) => errors.push(format!("rules.exclude: {e}")),
                }
                None
            } else {
                rule.exclude.push(unquote(val_clean));
                None
            }
        }
        other => {
            errors.push(format!("unknown rule field {other:?}"));
            None
        }
    }
}

pub fn parse_raw(raw: &str) -> ParsedAdr {
    let mut parsed = ParsedAdr {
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
        sections: BTreeMap::new(),
        body: String::new(),
        parse_errors: Vec::new(),
    };

    let Some((fm, body)) = split_frontmatter(raw) else {
        parsed
            .parse_errors
            .push("missing or unclosed YAML frontmatter (expected --- delimiters)".into());
        let (title, sections) = parse_markdown_body(raw);
        parsed.decision = first_decision_line(sections.get("decision"));
        parsed.title = title;
        parsed.sections = sections;
        parsed.body = raw.to_owned();
        return parsed;
    };

    let (title, sections) = parse_markdown_body(body);
    parsed.title = title;
    parsed.decision = first_decision_line(sections.get("decision"));
    parsed.sections = sections;
    parsed.body = body.trim_start_matches(['\r', '\n']).to_owned();

    enum BlockState {
        Top,
        List(String),
        Rules {
            sublist: Option<&'static str>,
            sublist_indent: usize,
        },
    }

    let mut state = BlockState::Top;

    for (line_idx, raw_line) in fm.lines().enumerate() {
        let line_no = line_idx + 2;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = indent_of(raw_line);
        if indent == 0 {
            state = BlockState::Top;
        }

        match &mut state {
            BlockState::Top => {
                let Some((key, val)) = split_kv(trimmed) else {
                    parsed
                        .parse_errors
                        .push(format!("frontmatter line {line_no}: expected key: value"));
                    continue;
                };
                let val_clean = strip_comment(val).trim();
                match key {
                    "status" => {
                        let s = unquote(val_clean);
                        parsed.status_raw = Some(s.clone());
                        match AdrStatus::from_str(&s) {
                            Ok(st) => parsed.status = Some(st),
                            Err(e) => parsed.parse_errors.push(e),
                        }
                    }
                    "date" => {
                        let d = unquote(val_clean);
                        if !d.is_empty() {
                            parsed.date = Some(d);
                        }
                    }
                    "author" => {
                        let a = unquote(val_clean);
                        if !a.is_empty() && a != "null" && a != "~" {
                            parsed.author = Some(a);
                        }
                    }
                    "scope" | "tags" | "supersedes" => {
                        let target = match key {
                            "scope" => &mut parsed.scope,
                            "tags" => &mut parsed.tags,
                            _ => &mut parsed.supersedes,
                        };
                        if val_clean.is_empty() {
                            state = BlockState::List(key.to_owned());
                        } else if val_clean == "null" || val_clean == "~" {
                            // empty list
                        } else if val_clean.starts_with('[') {
                            match parse_inline_list(val_clean) {
                                Ok(list) => *target = list,
                                Err(e) => parsed.parse_errors.push(format!("{key}: {e}")),
                            }
                        } else {
                            target.push(unquote(val_clean));
                        }
                    }
                    "rules" => {
                        if val_clean.is_empty() {
                            state = BlockState::Rules {
                                sublist: None,
                                sublist_indent: 0,
                            };
                        } else if val_clean == "[]" || val_clean == "null" || val_clean == "~" {
                            // empty rules
                        } else {
                            parsed.parse_errors.push(format!(
                                "frontmatter line {line_no}: rules must be a YAML list"
                            ));
                        }
                    }
                    _ => {
                        // Ignore unknown top-level metadata keys for forward compatibility.
                    }
                }
            }
            BlockState::List(key) => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    let val = unquote(item);
                    if !val.is_empty() {
                        match key.as_str() {
                            "scope" => parsed.scope.push(val),
                            "tags" => parsed.tags.push(val),
                            "supersedes" => parsed.supersedes.push(val),
                            _ => {}
                        }
                    }
                } else {
                    parsed.parse_errors.push(format!(
                        "frontmatter line {line_no}: expected '- item' under {key}"
                    ));
                }
            }
            BlockState::Rules {
                sublist,
                sublist_indent,
            } => {
                if let Some(field) = *sublist
                    && indent > *sublist_indent
                    && let Some(item) = trimmed.strip_prefix("- ")
                {
                    let val = unquote(item);
                    if !val.is_empty()
                        && let Some(rule) = parsed.rules.last_mut()
                    {
                        match field {
                            "paths" => rule.paths.push(val),
                            "exclude" => rule.exclude.push(val),
                            _ => {}
                        }
                    }
                    continue;
                }
                *sublist = None;
                if let Some(rest) = trimmed.strip_prefix("- ") {
                    let mut rule = AdrRule::default();
                    let rest = rest.trim();
                    if !rest.is_empty() {
                        if let Some((k, v)) = split_kv(rest) {
                            *sublist = assign_rule_field(&mut rule, k, v, &mut parsed.parse_errors);
                            *sublist_indent = indent;
                        } else {
                            parsed.parse_errors.push(format!(
                                "frontmatter line {line_no}: expected 'key: value' in rule item"
                            ));
                        }
                    }
                    parsed.rules.push(rule);
                } else if let Some((k, v)) = split_kv(trimmed) {
                    if let Some(rule) = parsed.rules.last_mut() {
                        *sublist = assign_rule_field(rule, k, v, &mut parsed.parse_errors);
                        *sublist_indent = indent;
                    } else {
                        parsed.parse_errors.push(format!(
                            "frontmatter line {line_no}: rule field before first '- ' item"
                        ));
                    }
                } else {
                    parsed.parse_errors.push(format!(
                        "frontmatter line {line_no}: unexpected line inside rules"
                    ));
                }
            }
        }
    }

    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_frontmatter_rules_and_sections() {
        let raw = r#"---
status: accepted # settled
date: 2026-12-22
scope:
  - src/api/**
  - "src/components/**"
tags: [database, "arch, core"]
author: agent:claude-code
supersedes: [20260101-old-db]
rules:
  - forbid: "from ['\"]@prisma/client['\"]"
    paths: [src/api/**, src/components/**]
    exclude:
      - src/repositories/**
      - "**/*.test.*"
    message: "Use repositories instead of @prisma/client"
  - forbid-path: "src/legacy/**"
    message: "No new files in legacy"
---

# Use Repository Pattern

## Context
Direct ORM access scattered tenant checks.

## Decision
All DB queries go through `src/repositories/*`.

```md
## Not a section
```

## Rejected Alternatives
- **Direct ORM:** Too coupled.
"#;
        let parsed = parse_raw(raw);
        assert!(parsed.parse_errors.is_empty(), "{:?}", parsed.parse_errors);
        assert_eq!(parsed.title, "Use Repository Pattern");
        assert_eq!(parsed.status, Some(AdrStatus::Accepted));
        assert_eq!(parsed.date.as_deref(), Some("2026-12-22"));
        assert_eq!(parsed.scope, vec!["src/api/**", "src/components/**"]);
        assert_eq!(parsed.tags, vec!["database", "arch, core"]);
        assert_eq!(parsed.author.as_deref(), Some("agent:claude-code"));
        assert_eq!(parsed.supersedes, vec!["20260101-old-db"]);
        assert_eq!(parsed.rules.len(), 2);
        assert_eq!(
            parsed.rules[0].forbid.as_deref(),
            Some("from ['\"]@prisma/client['\"]")
        );
        assert_eq!(
            parsed.rules[0].paths,
            vec!["src/api/**", "src/components/**"]
        );
        assert_eq!(
            parsed.rules[0].exclude,
            vec!["src/repositories/**", "**/*.test.*"]
        );
        assert_eq!(
            parsed.rules[1].forbid_path.as_deref(),
            Some("src/legacy/**")
        );
        assert_eq!(
            parsed.decision,
            "All DB queries go through `src/repositories/*`."
        );
        assert!(parsed.sections.contains_key("context"));
        assert!(parsed.sections.contains_key("rejected alternatives"));
        assert!(!parsed.sections.contains_key("not a section"));
    }

    #[test]
    fn parses_single_quotes_and_reports_invalid_status() {
        let parsed = parse_raw(
            "---\nstatus: bogus\ntags: ['it''s', \"a, b\"]\nauthor: '' # empty\n---\n\n# T\n",
        );
        assert_eq!(parsed.status, None);
        assert_eq!(parsed.tags, vec!["it's", "a, b"]);
        assert_eq!(parsed.author, None);
        assert!(
            parsed
                .parse_errors
                .iter()
                .any(|e| e.contains("invalid status"))
        );
    }
}
