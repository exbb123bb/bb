use chrono::NaiveDate;
use serde::Serialize;
use std::collections::BTreeMap;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AdrStatus {
    Proposed,
    Accepted,
    Deprecated,
    Superseded,
}

impl AdrStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Deprecated => "deprecated",
            Self::Superseded => "superseded",
        }
    }
}

impl FromStr for AdrStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "proposed" => Ok(Self::Proposed),
            "accepted" => Ok(Self::Accepted),
            "deprecated" => Ok(Self::Deprecated),
            "superseded" => Ok(Self::Superseded),
            other => Err(format!(
                "invalid status {other:?} (expected proposed, accepted, deprecated or superseded)"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleKind {
    Forbid,
    Require,
    ForbidPath,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdrRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forbid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forbid_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Adr {
    pub id: String,
    pub path: String,
    pub title: String,
    pub status: AdrStatus,
    pub date: String,
    pub scope: Vec<String>,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub supersedes: Vec<String>,
    pub superseded_by: Vec<String>,
    pub rules: Vec<AdrRule>,
    pub decision: String,
    #[serde(skip_serializing)]
    pub sections: BTreeMap<String, String>,
    #[serde(skip_serializing)]
    pub body: String,
    #[serde(skip_serializing)]
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAdr {
    pub title: String,
    pub status: Option<AdrStatus>,
    pub status_raw: Option<String>,
    pub date: Option<String>,
    pub scope: Vec<String>,
    pub tags: Vec<String>,
    pub author: Option<String>,
    pub supersedes: Vec<String>,
    pub rules: Vec<AdrRule>,
    pub decision: String,
    pub sections: BTreeMap<String, String>,
    pub body: String,
    pub parse_errors: Vec<String>,
}

pub struct NewAdrSpec<'a> {
    pub title: &'a str,
    pub status: AdrStatus,
    pub date: &'a str,
    pub scope: &'a [String],
    pub tags: &'a [String],
    pub author: Option<&'a str>,
    pub supersedes: &'a [String],
    pub body: Option<&'a str>,
}

pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.len() <= 60 {
        return slug.to_owned();
    }
    let cut = &slug[..60];
    cut.rfind('-')
        .filter(|&idx| idx >= 20)
        .map_or(cut, |idx| &cut[..idx])
        .trim_end_matches('-')
        .to_owned()
}

pub fn validate_date(date: &str) -> std::result::Result<NaiveDate, String> {
    NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .map_err(|_| format!("invalid date {date:?} (expected YYYY-MM-DD)"))
}

pub fn adr_id(date: &str, slug: &str) -> std::result::Result<String, String> {
    let parsed = validate_date(date)?;
    if slug.is_empty() {
        return Err("title must contain at least one ASCII letter or digit".into());
    }
    Ok(format!("{}-{slug}", parsed.format("%Y%m%d")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_normalizes_and_truncates() {
        assert_eq!(
            slugify("Use SQLite / FTS5 for Cache!"),
            "use-sqlite-fts5-for-cache"
        );
        let long = slugify(
            "This is a very long architectural decision record title that should truncate cleanly on a word boundary",
        );
        assert!(long.len() <= 60);
        assert!(!long.ends_with('-'));
    }

    #[test]
    fn rule_kind_serializes_kebab_case() {
        assert_eq!(serde_json::to_value(RuleKind::Forbid).unwrap(), "forbid");
        assert_eq!(serde_json::to_value(RuleKind::Require).unwrap(), "require");
        assert_eq!(
            serde_json::to_value(RuleKind::ForbidPath).unwrap(),
            "forbid-path"
        );
    }
}
