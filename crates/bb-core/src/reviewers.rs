use anyhow::Result;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

fn unquote(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        return &value[1..value.len() - 1];
    }
    value
}

fn sections(raw: &str) -> std::result::Result<Vec<&str>, String> {
    static NON_SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").unwrap());
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(vec!["Problem", "When", "Impact"]);
    }
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(trimmed);
    let mut seen = HashSet::new();
    let mut labels = Vec::new();
    for label in inner.split(',').map(|value| unquote(value).trim()) {
        if label.contains(['[', ']']) {
            return Err(format!("finding-sections has a stray bracket (\"{raw}\")"));
        }
        let lower = label.to_lowercase();
        let slug = NON_SLUG
            .replace_all(&lower, "_")
            .trim_matches('_')
            .to_owned();
        if slug.is_empty() {
            return Err(format!("finding-sections has an empty label (\"{raw}\")"));
        }
        if !seen.insert(slug) {
            return Err(format!("finding-sections names \"{label}\" twice"));
        }
        labels.push(label);
    }
    Ok(labels)
}

#[derive(Clone)]
pub struct Reviewer {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub ignore_paths: Vec<String>,
    pub prompt: String,
    pub sections: Option<Vec<String>>,
    pub sections_error: Option<String>,
}

fn parse(name: &str, text: &str) -> Option<Reviewer> {
    static FRONTMATTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)^---[ \t]*\r?\n(.*?)\r?\n---[ \t]*(?:\r?\n|$)(.*)$").unwrap()
    });
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_-]+):\s*(.*)$").unwrap());
    let captures = FRONTMATTER.captures(text)?;
    let mut fields = HashMap::new();
    for line in captures.get(1)?.as_str().lines() {
        if let Some(kv) = FIELD.captures(line) {
            fields
                .entry(kv.get(1)?.as_str())
                .or_insert_with(|| unquote(kv.get(2).unwrap().as_str()));
        }
    }
    let get = |key| fields.get(key).copied().unwrap_or("");
    let role = get("ai-review");
    if role != "reviewer" {
        return None;
    }
    let name = match get("name") {
        "" => name,
        name => name,
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || [
            "constructor",
            "__defineGetter__",
            "__defineSetter__",
            "hasOwnProperty",
            "__lookupGetter__",
            "__lookupSetter__",
            "isPrototypeOf",
            "propertyIsEnumerable",
            "toString",
            "valueOf",
            "__proto__",
            "toLocaleString",
        ]
        .contains(&name)
    {
        return None;
    }
    let display = match get("display-name") {
        "" => {
            let suffix = name
                .strip_prefix("oracle-")
                .or_else(|| name.strip_prefix("reviewer-"))
                .unwrap_or(name);
            let mut display = suffix.to_owned();
            if let Some(first) = display.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            display
        }
        display => display.to_owned(),
    };
    let ignore_paths = get("ignore-paths")
        .split(',')
        .map(unquote)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    let (sections, sections_error) = match sections(get("finding-sections")) {
        Ok(labels) => (Some(labels.into_iter().map(str::to_owned).collect()), None),
        Err(error) => (None, Some(error)),
    };
    Some(Reviewer {
        name: name.to_owned(),
        display_name: display,
        description: get("description").to_owned(),
        ignore_paths,
        prompt: captures.get(2)?.as_str().trim().to_owned(),
        sections,
        sections_error,
    })
}

pub fn list(repo: &str, runner: &str) -> Result<Vec<Reviewer>> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from);
    list_in(Path::new(repo), home.as_deref(), runner)
}

fn list_in(repo: &Path, home: Option<&Path>, runner: &str) -> Result<Vec<Reviewer>> {
    let harnesses = ["claude", "codex", "agy"];
    let mut agents: Vec<Reviewer> = Vec::new();
    let mut roots: Vec<(&Path, bool)> = Vec::new();
    if let Some(home) = home {
        roots.push((home, false));
    }
    roots.push((repo, true));
    for (root, local) in roots {
        for harness in harnesses
            .into_iter()
            .filter(|harness| *harness != runner)
            .chain(harnesses.into_iter().filter(|harness| *harness == runner))
        {
            let directory = match (harness, local) {
                ("claude", _) => ".claude/agents",
                ("codex", _) => ".codex/agents",
                ("agy", true) => ".agents/agents",
                _ => ".gemini/config/agents",
            };
            let Ok(entries) = fs::read_dir(root.join(directory)) else {
                continue;
            };
            let mut paths: Vec<_> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".md"))
                })
                .collect();
            paths.sort_unstable();
            for path in paths {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                if let Ok(text) = fs::read_to_string(&path)
                    && let Some(reviewer) =
                        parse(name.strip_suffix(".md").unwrap_or_default(), &text)
                {
                    if let Some(existing) = agents.iter_mut().find(|r| r.name == reviewer.name) {
                        *existing = reviewer;
                    } else {
                        agents.push(reviewer);
                    }
                }
            }
        }
    }
    Ok(agents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_metadata_preserves_section_errors() {
        let agent = parse("reviewer-test", "---\nai-review: reviewer\nfinding-sections: [One two, One-two]\nignore-paths: '*.md', docs/**\n---\nReview.\n").unwrap();
        assert_eq!(agent.display_name, "Test");
        assert_eq!(agent.ignore_paths, ["*.md", "docs/**"]);
        assert_eq!(agent.sections, None);
        assert_eq!(
            agent.sections_error.as_deref(),
            Some("finding-sections names \"One-two\" twice")
        );
    }

    #[test]
    fn sections_handles_defaults_brackets_and_errors() {
        assert_eq!(sections(""), Ok(vec!["Problem", "When", "Impact"]));
        assert_eq!(sections("  "), Ok(vec!["Problem", "When", "Impact"]));
        assert_eq!(sections("A, B"), Ok(vec!["A", "B"]));
        assert_eq!(sections("['A', \"B\"]"), Ok(vec!["A", "B"]));
        assert_eq!(
            sections("[A"),
            Err("finding-sections has a stray bracket (\"[A\")".into())
        );
        assert_eq!(
            sections("A]"),
            Err("finding-sections has a stray bracket (\"A]\")".into())
        );
        assert_eq!(
            sections("A, , B"),
            Err("finding-sections has an empty label (\"A, , B\")".into())
        );
        assert_eq!(
            sections("A, ---"),
            Err("finding-sections has an empty label (\"A, ---\")".into())
        );
    }

    #[test]
    fn parse_validates_frontmatter_role_names_display_and_body() {
        assert!(parse("a", "no frontmatter").is_none());
        assert!(parse("a", "---\nai-review: reviewer\nno closing").is_none());
        assert!(parse("a", "---\nai-review: other\n---\nbody").is_none());

        // Invalid chars and prototype-pollution blocklist
        for bad in [
            "bad name",
            "bad/name",
            "__proto__",
            "constructor",
            "toString",
        ] {
            assert!(
                parse(bad, "---\nai-review: reviewer\n---\nbody").is_none(),
                "expected {bad} to be rejected"
            );
        }

        // CRLF, first-key-wins, unquote, body containing ---, ignore-paths
        let doc = "---\r\nai-review: \"reviewer\"\r\nname: 'oracle-sec'\r\nname: ignored\r\ndescription: First\r\ndescription: Second\r\nignore-paths: \"*.md\", , 'docs/**'\r\n---\r\nLine 1\r\n---\r\nLine 2\r\n";
        let r = parse("fallback", doc).unwrap();
        assert_eq!(r.name, "oracle-sec");
        assert_eq!(r.display_name, "Sec");
        assert_eq!(r.description, "First");
        assert_eq!(r.ignore_paths, vec!["*.md", "docs/**"]);
        assert_eq!(r.prompt, "Line 1\r\n---\r\nLine 2");
        assert_eq!(
            r.sections,
            Some(vec!["Problem".into(), "When".into(), "Impact".into()])
        );

        // Plain name and explicit display-name
        let plain = parse("bugs", "---\nai-review: reviewer\n---\nbody").unwrap();
        assert_eq!(plain.display_name, "Bugs");

        let explicit = parse(
            "reviewer-bugs",
            "---\nai-review: reviewer\ndisplay-name: Custom Name\n---\nbody",
        )
        .unwrap();
        assert_eq!(explicit.display_name, "Custom Name");
    }

    #[test]
    fn list_in_applies_repo_and_active_runner_precedence_and_ignores_non_md() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");

        let write = |base: &Path, rel: &str, body: &str| {
            let path = base.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        };

        // Global claude vs global agy (.gemini/config/agents)
        write(
            &home,
            ".claude/agents/bugs.md",
            "---\nai-review: reviewer\ndescription: global-claude\n---\nbody",
        );
        write(
            &home,
            ".gemini/config/agents/bugs.md",
            "---\nai-review: reviewer\ndescription: global-agy\n---\nbody",
        );
        // Non-.md ignored
        write(
            &home,
            ".claude/agents/ignored.txt",
            "---\nai-review: reviewer\ndescription: txt\n---\nbody",
        );

        // Active runner = agy -> global agy wins over global claude
        let agents = list_in(&repo, Some(&home), "agy").unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].description, "global-agy");

        // Active runner = claude -> global claude wins over global agy
        let agents = list_in(&repo, Some(&home), "claude").unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].description, "global-claude");

        // Repo agy (.agents/agents) overrides global
        write(
            &repo,
            ".agents/agents/bugs.md",
            "---\nai-review: reviewer\ndescription: repo-agy\n---\nbody",
        );
        let agents = list_in(&repo, Some(&home), "claude").unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].description, "repo-agy");
    }
}
