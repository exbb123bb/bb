pub mod herdr;
pub mod rex;
pub mod terminal;

use crate::domain::OpenApp;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::env;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Rex(Option<String>),
    Herdr,
}

impl Host {
    /// Prepare a command that runs the appended program in the selected checkout.
    pub fn launch_command(&self, repo: &str) -> Command {
        let mut cmd = match self {
            Host::Rex(block) => {
                let mut c = Command::new("rex");
                if let Some(id) = block {
                    c.args(["run", "--block", id, "--split", "right"]);
                } else {
                    c.arg("new");
                }
                c.args(["--autostart=false", "--shell=none"]);
                c
            }
            Host::Herdr => {
                let mut c = Command::new("hc");
                c.args(["run", "--bg", "--outlive-parent", "--no-notify"]);
                c
            }
        };
        cmd.current_dir(repo)
            .args(["--cwd", repo, "--json", "--"])
            .stdin(Stdio::null());
        cmd
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Rex(Some(_)) => "Rex split right",
            Self::Rex(None) => "Rex new session",
            Self::Herdr => "Herdr",
        }
    }
}

pub fn probe_json(tool: &str, args: &[&str]) -> Option<Value> {
    let out = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
}

pub fn run_tool(tool: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    ensure!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

pub fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

pub fn expand_home_with(path: &str, home: Option<&str>) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home
        && !home.is_empty()
    {
        return format!("{home}/{rest}");
    }
    if path == "~"
        && let Some(home) = home
        && !home.is_empty()
    {
        return home.to_owned();
    }
    path.to_owned()
}

pub fn expand_home(path: &str) -> String {
    let home = env::var("HOME").ok();
    expand_home_with(path, home.as_deref())
}

pub fn shorten_home(path: &str) -> String {
    let home = env::var("HOME").ok();
    shorten_home_with(path, home.as_deref())
}

pub fn shorten_home_with(path: &str, home: Option<&str>) -> String {
    if let Some(home) = home
        && !home.is_empty()
    {
        if path == home {
            return "~".to_owned();
        }
        if let Some(rest) = path.strip_prefix(home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    path.to_owned()
}

pub fn current_host_app() -> Option<OpenApp> {
    if herdr::is_inside_herdr() {
        Some(OpenApp::Herdr)
    } else if rex::is_inside_rex() {
        Some(OpenApp::Rex)
    } else {
        None
    }
}

pub fn resolve_hosts(rex_v: Option<&Value>, hc_v: Option<&Value>, in_herdr: bool) -> Vec<Host> {
    let mut hosts = Vec::new();
    if let Some(block) = rex_v.and_then(rex::parse_whoami) {
        hosts.push(Host::Rex(block));
    }
    if hc_v.is_some_and(herdr::parse_hc_status) {
        hosts.push(Host::Herdr);
        if in_herdr {
            hosts.reverse();
        }
    }
    hosts
}

pub fn hosts() -> Vec<Host> {
    let rex_v = rex::probe_whoami();
    let hc_v = probe_json("hc", &["server", "status", "--json"]);
    resolve_hosts(rex_v.as_ref(), hc_v.as_ref(), herdr::is_inside_herdr())
}

pub fn parse_launch_receipt(v: &Value) -> Result<&str> {
    [
        "/address",
        "/session_id",
        "/session/id",
        "/terminal/address",
        "/block_id",
        "/id",
        "",
    ]
    .iter()
    .find_map(|p| v.pointer(p)?.as_str())
    .filter(|v| !v.is_empty())
    .context("Uncertain receipt · check host and claim before retrying")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
    }

    #[test]
    fn expand_and_shorten_home_handle_tilde_and_edge_cases() {
        assert_eq!(expand_home_with("~", Some("/Users/a")), "/Users/a");
        assert_eq!(
            expand_home_with("~/repo", Some("/Users/a")),
            "/Users/a/repo"
        );
        assert_eq!(expand_home_with("~/repo", Some("")), "~/repo");
        assert_eq!(expand_home_with("~/repo", None), "~/repo");
        assert_eq!(
            expand_home_with("~other/repo", Some("/Users/a")),
            "~other/repo"
        );

        assert_eq!(shorten_home_with("/Users/a", Some("/Users/a")), "~");
        assert_eq!(
            shorten_home_with("/Users/a/repo", Some("/Users/a")),
            "~/repo"
        );
        assert_eq!(
            shorten_home_with("/Users/ab/repo", Some("/Users/a")),
            "/Users/ab/repo"
        );
    }

    #[test]
    fn resolve_hosts_puts_herdr_first_only_when_in_herdr() {
        let rex = json!({
            "endpoint": "unix:///tmp/rex.sock",
            "principal": {"transport": "unix"}
        });
        let hc = json!({"core": {"id": "c1"}, "pid": 1234});

        assert_eq!(
            resolve_hosts(Some(&rex), Some(&hc), false),
            vec![Host::Rex(None), Host::Herdr]
        );
        assert_eq!(
            resolve_hosts(Some(&rex), Some(&hc), true),
            vec![Host::Herdr, Host::Rex(None)]
        );
    }

    #[test]
    fn parse_launch_receipt_follows_pointer_fallback_chain_and_rejects_empty() {
        let cases = [
            (json!({"address": "a1"}), "a1"),
            (json!({"session_id": "s1"}), "s1"),
            (json!({"session": {"id": "s2"}}), "s2"),
            (json!({"terminal": {"address": "t1"}}), "t1"),
            (json!({"block_id": "b1"}), "b1"),
            (json!({"id": "i1"}), "i1"),
            (json!("raw-id"), "raw-id"),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_launch_receipt(&input).unwrap(), expected);
        }

        let err = parse_launch_receipt(&json!({"address": ""})).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Uncertain receipt · check host and claim before retrying"
        );
    }
}
