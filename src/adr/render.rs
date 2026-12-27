use super::model::{AdrStatus, NewAdrSpec};
use super::parse::{indent_of, split_frontmatter, split_kv};
use anyhow::{Result, bail};

fn yaml_scalar(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value.starts_with([
            ' ', '-', '?', ':', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`', '[', '{',
        ])
        || value.ends_with(' ')
        || value.contains(": ")
        || value.contains(" #")
        || value.contains(['\n', '\r', '\t', ',']);
    if !needs_quotes {
        return value.to_owned();
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

pub fn render_new(spec: &NewAdrSpec<'_>) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("status: {}\n", spec.status.as_str()));
    out.push_str(&format!("date: {}\n", spec.date));
    if spec.scope.is_empty() {
        out.push_str("scope: []\n");
    } else {
        out.push_str("scope:\n");
        for glob in spec.scope {
            out.push_str(&format!("  - {}\n", yaml_scalar(glob)));
        }
    }
    if spec.tags.is_empty() {
        out.push_str("tags: []\n");
    } else {
        let joined = spec
            .tags
            .iter()
            .map(|t| yaml_scalar(t))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("tags: [{joined}]\n"));
    }
    if let Some(author) = spec.author.filter(|a| !a.trim().is_empty()) {
        out.push_str(&format!("author: {}\n", yaml_scalar(author.trim())));
    }
    if spec.supersedes.is_empty() {
        out.push_str("supersedes: []\n");
    } else {
        let joined = spec
            .supersedes
            .iter()
            .map(|s| yaml_scalar(s))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("supersedes: [{joined}]\n"));
    }
    out.push_str("---\n\n");

    if let Some(body) = spec.body {
        let trimmed = body.trim();
        if !trimmed.starts_with("# ") {
            out.push_str(&format!("# {}\n\n", spec.title));
        }
        out.push_str(trimmed);
        out.push('\n');
    } else {
        out.push_str(&format!(
            "# {}\n\n## Context\nDescribe the problem, forces, and constraints.\n\n## Decision\nState the concrete rule or architectural choice.\n\n## Rejected Alternatives\n- **Alternative:** Reason it was ruled out.\n\n## Consequences\n- **Positive:** What improves.\n- **Negative:** Trade-offs accepted.\n",
            spec.title
        ));
    }
    out
}

pub fn rewrite_status(raw: &str, new_status: AdrStatus) -> Result<String> {
    let Some((fm, body)) = split_frontmatter(raw) else {
        bail!("ADR is missing YAML frontmatter");
    };
    let line_ending = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut updated = false;
    let mut lines = Vec::new();
    for line in fm.lines() {
        if indent_of(line) == 0
            && let Some((key, _)) = split_kv(line.trim())
            && key == "status"
        {
            lines.push(format!("status: {}", new_status.as_str()));
            updated = true;
            continue;
        }
        lines.push(line.to_owned());
    }
    if !updated {
        lines.insert(0, format!("status: {}", new_status.as_str()));
    }
    let mut out = String::new();
    out.push_str("---");
    out.push_str(line_ending);
    for line in lines {
        out.push_str(&line);
        out.push_str(line_ending);
    }
    out.push_str("---");
    out.push_str(line_ending);
    out.push_str(body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_status_preserves_rest_of_file_and_inserts_when_missing() {
        let raw = "---\nstatus: proposed\ndate: 2026-12-22\nrules:\n  - forbid: \"eval\\\\(\"\n---\n\n# Title\nBody\n";
        let updated = rewrite_status(raw, AdrStatus::Accepted).unwrap();
        assert_eq!(
            updated,
            "---\nstatus: accepted\ndate: 2026-12-22\nrules:\n  - forbid: \"eval\\\\(\"\n---\n\n# Title\nBody\n"
        );

        let no_status = "---\r\ndate: 2026-12-22\r\n---\r\n\r\n# T\r\n";
        let inserted = rewrite_status(no_status, AdrStatus::Superseded).unwrap();
        assert_eq!(
            inserted,
            "---\r\nstatus: superseded\r\ndate: 2026-12-22\r\n---\r\n\r\n# T\r\n"
        );
    }
}
