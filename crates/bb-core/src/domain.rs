use crate::store::Store;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Runner {
    Claude,
    Codex,
    Agy,
}

impl Runner {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Agy];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "agy" => Some(Self::Agy),
            _ => None,
        }
    }
}

impl fmt::Display for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Runner {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        Self::parse(s).ok_or_else(|| anyhow::anyhow!("Unknown runner"))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Review,
    Fix,
}

impl Role {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Fix => "fix",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Branch,
    LastCommit,
    Uncommitted,
}

impl FromStr for Mode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "branch" => Ok(Self::Branch),
            "last-commit" => Ok(Self::LastCommit),
            "uncommitted" => Ok(Self::Uncommitted),
            _ => anyhow::bail!("Unknown comparison mode: {value}"),
        }
    }
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::LastCommit => "last-commit",
            Self::Uncommitted => "uncommitted",
        }
    }

    pub const fn includes_working_tree(self) -> bool {
        matches!(self, Self::Branch | Self::Uncommitted)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Clear,
    Queued,
    Fixing,
    Fixed,
    Dismissed,
}

impl Mark {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Queued => "queued",
            Self::Fixing => "fixing",
            Self::Fixed => "fixed",
            Self::Dismissed => "dismissed",
        }
    }
}

impl fmt::Display for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub repo: String,
    pub branch: String,
    pub mode: Mode,
    pub base: String,
    pub tree: Option<String>,
}

impl Target {
    pub fn scope(&self) -> String {
        use sha2::{Digest, Sha256};
        let identity = format!("{}\0{}\0{}", self.repo, self.branch, self.mode.as_str());
        crate::hex::encode(&Sha256::digest(identity))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Agent {
    pub runner: String,
    pub model: String,
    pub effort: String,
}

#[derive(Clone)]
pub struct Context {
    pub target: Target,
    pub agent: Agent,
    pub store: Store,
    pub diff: String,
    pub hash: String,
    pub file_count: usize,
    pub diff_paths: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn target_scope_is_deterministic_collision_resistant_and_ignores_base_and_tree() {
        let a = Target {
            repo: "/a".into(),
            branch: "b/c".into(),
            mode: Mode::Branch,
            base: "base1".into(),
            tree: None,
        };
        let b = Target {
            repo: "/a/b".into(),
            branch: "c".into(),
            mode: Mode::Branch,
            base: "base1".into(),
            tree: None,
        };
        let a_same = Target {
            repo: "/a".into(),
            branch: "b/c".into(),
            mode: Mode::Branch,
            base: "base2".into(),
            tree: Some("tree999".into()),
        };
        let a_mode = Target {
            mode: Mode::Uncommitted,
            ..a.clone()
        };
        assert_eq!(a.scope(), a_same.scope());
        assert_ne!(a.scope(), b.scope());
        assert_ne!(a.scope(), a_mode.scope());
    }

    #[test]
    fn mode_mark_runner_severity_and_agent_serde_roundtrip() {
        assert_eq!(json!(Mode::Branch), "branch");
        assert_eq!(json!(Mode::LastCommit), "last-commit");
        assert_eq!(json!(Mode::Uncommitted), "uncommitted");
        assert_eq!(Mode::LastCommit.as_str(), "last-commit");
        assert!(Mode::Branch.includes_working_tree());
        assert!(Mode::Uncommitted.includes_working_tree());
        assert!(!Mode::LastCommit.includes_working_tree());

        for runner in Runner::ALL {
            assert_eq!(Runner::parse(runner.as_str()), Some(runner));
            assert_eq!(json!(runner), runner.as_str());
        }
        assert_eq!(Runner::parse("bogus"), None);

        assert_eq!(json!(Mark::Clear), "clear");
        assert_eq!(json!(Mark::Queued), "queued");
        assert_eq!(json!(Mark::Fixing), "fixing");
        assert_eq!(json!(Mark::Fixed), "fixed");
        assert_eq!(json!(Mark::Dismissed), "dismissed");

        let partial: Agent = serde_json::from_value(json!({"runner": "codex"})).unwrap();
        assert_eq!(
            partial,
            Agent {
                runner: "codex".into(),
                model: String::new(),
                effort: String::new(),
            }
        );
        let roundtrip: Agent = serde_json::from_value(json!(partial)).unwrap();
        assert_eq!(roundtrip, partial);
    }
}

#[derive(Default)]
pub struct Overrides {
    pub runner: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Default)]
pub struct Filter {
    pub open: bool,
    pub reviewer: Option<String>,
}

pub struct Selection {
    pub queued: bool,
    pub all: bool,
    pub ids: Vec<String>,
}

pub struct Choose {
    pub selection: Selection,
    pub reviewer: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenApp {
    Rex,
    Herdr,
}
