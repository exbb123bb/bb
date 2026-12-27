use crate::providers;
use serde_json::Value;
use std::{env, fs, path::PathBuf, process::Command};

pub(crate) const RUNNERS: [&str; 3] = ["claude", "codex", "agy"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelOption {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) efforts: Vec<String>,
}

pub(crate) fn claude_models() -> Vec<ModelOption> {
    ["Fable", "Opus", "Sonnet", "Haiku"]
        .into_iter()
        .map(|label| ModelOption {
            id: label.to_lowercase(),
            label: format!("{label} (latest)"),
            efforts: vec![],
        })
        .collect()
}

pub(crate) fn list_models(runner: &str) -> Vec<ModelOption> {
    match runner {
        "claude" => claude_models(),
        "agy" => Command::new("agy")
            .arg("models")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_agy_models(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default(),
        "codex" => {
            let text = Command::new("codex")
                .args(["debug", "models"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .or_else(|| {
                    let base = env::var_os("CODEX_HOME")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))?;
                    fs::read_to_string(base.join("models_cache.json")).ok()
                });
            text.map(|t| parse_codex_models(&t)).unwrap_or_default()
        }
        _ => vec![],
    }
}

pub(crate) fn parse_agy_models(output: &str) -> Vec<ModelOption> {
    output
        .lines()
        .filter_map(|line| {
            let (slug, label) = line.trim().split_once('\t')?;
            let label = label.trim();
            if slug.is_empty() || label.is_empty() || slug.chars().any(char::is_whitespace) {
                return None;
            }
            Some(ModelOption {
                id: slug.into(),
                label: label.into(),
                efforts: vec![],
            })
        })
        .collect()
}

pub(crate) fn parse_codex_models(output: &str) -> Vec<ModelOption> {
    let Ok(data) = serde_json::from_str::<Value>(output) else {
        return vec![];
    };
    let Some(models) = data["models"].as_array() else {
        return vec![];
    };
    models
        .iter()
        .filter_map(|m| {
            let slug = m["slug"].as_str().filter(|v| !v.is_empty())?;
            if m["visibility"] == "hide" {
                return None;
            }
            let label = m["display_name"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(slug);
            let efforts = m["supported_reasoning_levels"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l["effort"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Some(ModelOption {
                id: slug.into(),
                label: label.into(),
                efforts,
            })
        })
        .collect()
}

pub(crate) fn effort_choices(runner: &str, model: Option<&ModelOption>) -> Vec<String> {
    let supported = providers::efforts(runner);
    if runner == "codex"
        && let Some(m) = model
        && !m.efforts.is_empty()
    {
        let filtered: Vec<String> = m
            .efforts
            .iter()
            .filter(|e| supported.contains(&e.as_str()))
            .cloned()
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }
    supported.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_models_returns_expected_defaults() {
        let models = claude_models();
        let pairs: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("fable", "Fable (latest)"),
                ("opus", "Opus (latest)"),
                ("sonnet", "Sonnet (latest)"),
                ("haiku", "Haiku (latest)"),
            ]
        );
        assert!(models.iter().all(|m| m.efforts.is_empty()));
    }

    #[test]
    fn parse_agy_models_handles_tabs_crlf_and_skips_invalid_lines() {
        let output = "no-tab-line\r\n\tEmpty Slug\r\nslug-only\t   \r\nbad slug\tLabel\r\ngemini-2.5\tGemini 2.5\tExtra\r\n";
        assert_eq!(
            parse_agy_models(output),
            vec![ModelOption {
                id: "gemini-2.5".into(),
                label: "Gemini 2.5\tExtra".into(),
                efforts: vec![],
            }]
        );
    }

    #[test]
    fn parse_codex_models_filters_hidden_and_handles_fallbacks() {
        assert!(parse_codex_models("not json").is_empty());
        assert!(parse_codex_models("{}").is_empty());

        let input = r#"{
            "models": [
                {"slug": "", "display_name": "Empty"},
                {"slug": "hidden", "visibility": "hide", "display_name": "Hidden"},
                {"slug": "o3", "display_name": "O3", "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]},
                {"slug": "fallback-only"}
            ]
        }"#;
        assert_eq!(
            parse_codex_models(input),
            vec![
                ModelOption {
                    id: "o3".into(),
                    label: "O3".into(),
                    efforts: vec!["low".into(), "high".into()],
                },
                ModelOption {
                    id: "fallback-only".into(),
                    label: "fallback-only".into(),
                    efforts: vec![],
                },
            ]
        );
    }

    #[test]
    fn effort_choices_filters_codex_and_falls_back_when_empty_or_unknown() {
        let codex_model = ModelOption {
            id: "o3".into(),
            label: "O3".into(),
            efforts: vec!["low".into(), "bogus".into(), "xhigh".into()],
        };
        assert_eq!(
            effort_choices("codex", Some(&codex_model)),
            vec!["low", "xhigh"]
        );

        let all_unknown = ModelOption {
            id: "o3".into(),
            label: "O3".into(),
            efforts: vec!["bogus".into()],
        };
        assert_eq!(
            effort_choices("codex", Some(&all_unknown)),
            providers::efforts("codex")
        );

        let empty_efforts = ModelOption {
            id: "o3".into(),
            label: "O3".into(),
            efforts: vec![],
        };
        assert_eq!(
            effort_choices("codex", Some(&empty_efforts)),
            providers::efforts("codex")
        );

        // Non-codex ignores model.efforts
        assert_eq!(
            effort_choices("claude", Some(&codex_model)),
            providers::efforts("claude")
        );

        assert!(effort_choices("unknown", None).is_empty());
    }
}
