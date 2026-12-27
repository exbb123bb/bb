use super::{probe_json, run_tool};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn worktree_tab_title(repo_name: &str, branch: &str) -> String {
    format!("⎇ {branch} - {repo_name}")
}

pub fn probe_whoami() -> Option<Value> {
    probe_json(
        "rex",
        &["whoami", "--autostart=false", "--timeout", "2s", "--json"],
    )
}

/// Parse `rex whoami --json`. Returns `Some(block_id)` when connected over a
/// local Unix socket, filtering out empty block IDs consistently.
pub fn parse_whoami(v: &Value) -> Option<Option<String>> {
    if !v["endpoint"]
        .as_str()
        .is_some_and(|p| p.starts_with("unix://"))
        || v["principal"]["transport"] != "unix"
    {
        return None;
    }
    let block = ["/block_id", "/block/id", "/location/block_id", "/block"]
        .iter()
        .find_map(|p| v.pointer(p)?.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(block)
}

pub fn current_block() -> Option<String> {
    probe_whoami().and_then(|v| parse_whoami(&v)).flatten()
}

pub fn is_inside_rex() -> bool {
    if env::var("REX_SESSION").is_ok_and(|v| !v.is_empty()) {
        return true;
    }
    let Some(identity) = probe_whoami() else {
        return false;
    };
    match parse_whoami(&identity) {
        Some(Some(_)) => true,
        // Palette actions can inherit a stale REX_BLOCK. Only trust a blockless
        // response from the local server explicitly named by the caller.
        Some(None) => env::var("REX_SERVER").is_ok_and(|server| identity["endpoint"] == server),
        None => false,
    }
}

pub fn rex_output_no_autostart(args: &[&str]) -> Result<Vec<u8>> {
    let mut command = vec!["--autostart=false", "--timeout", "2s"];
    command.extend_from_slice(args);
    run_tool("rex", &command)
}

pub fn select_app_client(clients: &Value, session_id: &str) -> Option<String> {
    let list = clients["clients"].as_array()?;
    let connected_apps = list.iter().filter(|c| {
        c["info"]["kind"].as_str() == Some("app")
            && c["connection_state"].as_str() == Some("connected")
    });
    connected_apps
        .clone()
        .find(|c| {
            c["session_ids"]
                .as_array()
                .is_some_and(|sids| sids.iter().any(|s| s.as_str() == Some(session_id)))
        })
        .or_else(|| connected_apps.into_iter().next())
        .and_then(|c| c["client_id"].as_str())
        .map(str::to_owned)
}

fn find_app_client(session_id: &str) -> Option<String> {
    let clients = probe_json(
        "rex",
        &["do", "-e", "return rex.call(\"client.list\")", "--json"],
    )?;
    select_app_client(&clients, session_id)
}

pub fn select_session(sessions: &Value, repo_name: &str) -> Option<String> {
    let list = sessions["sessions"].as_array()?;
    list.iter()
        .find(|s| s["label"].as_str() == Some(repo_name))
        .or_else(|| list.first())
        .and_then(|s| s["session_id"].as_str())
        .map(str::to_owned)
}

pub fn extract_open_ids<'a>(
    v: &'a Value,
    fallback_sid: Option<&'a str>,
) -> Option<(&'a str, &'a str)> {
    let sid = fallback_sid.or_else(|| {
        ["/session_id", "/session/session_id", "/session/id"]
            .iter()
            .find_map(|p| v.pointer(p)?.as_str())
    })?;
    let wid = ["/window_id", "/window/window_id", "/window/id"]
        .iter()
        .find_map(|p| v.pointer(p)?.as_str())?;
    Some((sid, wid))
}

pub fn open_worktree(repo_name: &str, branch: &str, path: &str) -> Result<String> {
    let sessions = probe_json(
        "rex",
        &["do", "-e", "return rex.call(\"session.list\")", "--json"],
    );
    let session_id = sessions
        .as_ref()
        .and_then(|v| select_session(v, repo_name))
        .or_else(|| env::var("REX_SESSION").ok().filter(|v| !v.is_empty()));

    let mut cmd = Command::new("rex");
    if let Some(sid) = &session_id {
        cmd.args([
            "do",
            "-s",
            sid,
            "worktree_open",
            &format!("path={path}"),
            "--json",
        ]);
    } else {
        let win = worktree_tab_title(repo_name, branch);
        cmd.args(["new", repo_name, "--cwd", path, "--window", &win, "--json"]);
    }
    let out = cmd.stdin(Stdio::null()).output()?;
    ensure!(
        out.status.success(),
        "Rex open failed · {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout)
        && let Some((sid, wid)) = extract_open_ids(&v, session_id.as_deref())
        && let Some(client_id) = find_app_client(sid)
    {
        let selected = Command::new("rex")
            .args([
                "-C",
                &client_id,
                "do",
                "session.select",
                &format!("session_id={sid}"),
                &format!("window_id={wid}"),
            ])
            .stdin(Stdio::null())
            .output()
            .context("Worktree opened in Rex, but tab selection could not run")?;
        ensure!(
            selected.status.success(),
            "Worktree opened in Rex, but tab selection failed · {}",
            String::from_utf8_lossy(&selected.stderr).trim()
        );
    }
    Ok(format!(
        "Opened in Rex · {}",
        worktree_tab_title(repo_name, branch)
    ))
}

pub fn window_matches_worktree(
    label: &str,
    repo: &str,
    branch: Option<&str>,
    head: Option<&str>,
) -> bool {
    let matches = |target: &str| {
        label == worktree_tab_title(repo, target) || label == format!("⎇ {repo} - {target}")
    };
    match branch {
        Some(branch) => matches(branch),
        None => {
            matches("(detached)")
                || head.is_some_and(|h| {
                    matches(&format!(
                        "detached {}",
                        h.chars().take(7).collect::<String>()
                    ))
                })
        }
    }
}

pub fn terminal_block_ids(window: &Value) -> Result<Vec<&str>> {
    let layers = window["layers"]
        .as_array()
        .context("App response is missing layers")?;
    Ok(layers
        .iter()
        .filter_map(|layer| layer["blocks"].as_array())
        .flatten()
        .filter(|block| block["creator_name"] == "com.superlogical.terminal")
        .filter_map(|block| block["block_id"].as_str())
        .collect())
}

pub fn process_cwds_in_worktree(process: &Value, target: &Path) -> bool {
    ["/foreground/cwd", "/child/cwd"]
        .iter()
        .filter_map(|key| process.pointer(key)?.as_str())
        .filter_map(|cwd| Path::new(cwd).canonicalize().ok())
        .any(|cwd| cwd.starts_with(target))
}

fn terminal_in_worktree(session: &str, block: &str, path: &Path) -> bool {
    let Ok(output) =
        rex_output_no_autostart(&["block", "call", "-s", session, "-b", block, "process"])
    else {
        return false;
    };
    let Ok(process) = serde_json::from_slice::<Value>(&output) else {
        return false;
    };
    process_cwds_in_worktree(&process, path)
}

pub fn find_worktree_tabs(
    repo: &str,
    branch: Option<&str>,
    head: Option<&str>,
    wt_path: &Path,
) -> Result<Vec<(String, String)>> {
    let path = wt_path.canonicalize()?;
    let sessions: Value =
        serde_json::from_slice(&rex_output_no_autostart(&["session", "ls", "--json"])?)?;
    let session_list = sessions["sessions"]
        .as_array()
        .context("App response is missing sessions")?;
    let session_ids: Vec<&str> = session_list
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    let views: Vec<Result<(&str, Value)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = session_ids
            .into_iter()
            .map(|session_id| {
                scope.spawn(move || {
                    let view: Value = serde_json::from_slice(&rex_output_no_autostart(&[
                        "window", "ls", "-s", session_id, "--json",
                    ])?)?;
                    Ok((session_id, view))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut tabs = Vec::new();
    for res in views {
        let (session_id, view) = res?;
        let windows = view["windows"]
            .as_array()
            .context("App response is missing windows")?;
        for window in windows {
            let Some(label) = window["label"].as_str() else {
                continue;
            };
            if !window_matches_worktree(label, repo, branch, head) {
                continue;
            }
            let Some(window_id) = window["window_id"].as_str() else {
                continue;
            };
            let matches_path = terminal_block_ids(window)?
                .into_iter()
                .any(|block| terminal_in_worktree(session_id, block, &path));
            if matches_path {
                tabs.push((session_id.to_owned(), window_id.to_owned()));
            }
        }
    }
    Ok(tabs)
}

pub fn close_window(session: &str, window: &str) -> Result<()> {
    rex_output_no_autostart(&["window", "close", "-s", session, window])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn parse_whoami_requires_unix_endpoint_and_filters_empty_block_ids() {
        let valid = json!({
            "endpoint": "unix:///tmp/rex.sock",
            "principal": { "transport": "unix" },
            "location": { "block_id": "blk-1" }
        });
        assert_eq!(parse_whoami(&valid), Some(Some("blk-1".into())));

        let no_block = json!({
            "endpoint": "unix:///tmp/rex.sock",
            "principal": { "transport": "unix" }
        });
        assert_eq!(parse_whoami(&no_block), Some(None));

        let empty_id = json!({
            "endpoint": "unix:///tmp/rex.sock",
            "principal": { "transport": "unix" },
            "block_id": ""
        });
        assert_eq!(parse_whoami(&empty_id), Some(None));

        let tcp = json!({
            "endpoint": "tcp://127.0.0.1:9999",
            "principal": { "transport": "unix" },
            "block_id": "blk-1"
        });
        assert_eq!(parse_whoami(&tcp), None);

        let wrong_transport = json!({
            "endpoint": "unix:///tmp/rex.sock",
            "principal": { "transport": "tcp" }
        });
        assert_eq!(parse_whoami(&wrong_transport), None);
    }

    #[test]
    fn select_session_and_app_client_and_extract_ids() {
        let sessions = json!({
            "sessions": [
                { "session_id": "s1", "label": "other" },
                { "session_id": "s2", "label": "my-repo" }
            ]
        });
        assert_eq!(select_session(&sessions, "my-repo").as_deref(), Some("s2"));
        assert_eq!(select_session(&sessions, "missing").as_deref(), Some("s1"));
        assert_eq!(select_session(&json!({ "sessions": [] }), "x"), None);

        let clients = json!({
            "clients": [
                { "client_id": "cli-1", "info": { "kind": "cli" }, "connection_state": "connected", "session_ids": ["s2"] },
                { "client_id": "app-off", "info": { "kind": "app" }, "connection_state": "disconnected", "session_ids": ["s2"] },
                { "client_id": "app-1", "info": { "kind": "app" }, "connection_state": "connected", "session_ids": ["s1"] },
                { "client_id": "app-2", "info": { "kind": "app" }, "connection_state": "connected", "session_ids": ["s2"] }
            ]
        });
        assert_eq!(select_app_client(&clients, "s2").as_deref(), Some("app-2"));
        assert_eq!(select_app_client(&clients, "s9").as_deref(), Some("app-1"));

        let nested = json!({
            "session": { "id": "s-nested" },
            "window": { "window_id": "w-nested" }
        });
        assert_eq!(
            extract_open_ids(&nested, None),
            Some(("s-nested", "w-nested"))
        );
        assert_eq!(
            extract_open_ids(&nested, Some("s-fallback")),
            Some(("s-fallback", "w-nested"))
        );
        assert_eq!(extract_open_ids(&json!({ "session_id": "s1" }), None), None);
    }

    #[test]
    fn window_matches_worktree_checks_branch_prefix_and_detached_labels() {
        assert!(window_matches_worktree(
            "⎇ feat - myrepo",
            "myrepo",
            Some("feat"),
            Some("abcdef1234567")
        ));
        assert!(!window_matches_worktree(
            "⎇ myrepo - feat-2",
            "myrepo",
            Some("feat"),
            Some("abcdef1234567")
        ));
        assert!(!window_matches_worktree(
            "⎇ other - feat",
            "myrepo",
            Some("feat"),
            Some("abcdef1234567")
        ));
        assert!(window_matches_worktree(
            "⎇ myrepo - (detached)",
            "myrepo",
            None,
            Some("abcdef1234567")
        ));
        assert!(window_matches_worktree(
            "⎇ detached abcdef1 - myrepo",
            "myrepo",
            None,
            Some("abcdef1234567")
        ));
        assert!(!window_matches_worktree(
            "⎇ myrepo - detached 9999999",
            "myrepo",
            None,
            Some("abcdef1234567")
        ));
    }

    #[test]
    fn terminal_block_ids_and_process_cwds_match_correctly() {
        let window = json!({
            "layers": [
                {
                    "blocks": [
                        { "block_id": "b1", "creator_name": "com.superlogical.terminal" },
                        { "block_id": "b2", "creator_name": "com.superlogical.editor" }
                    ]
                },
                {
                    "blocks": [
                        { "block_id": "b3", "creator_name": "com.superlogical.terminal" }
                    ]
                }
            ]
        });
        assert_eq!(terminal_block_ids(&window).unwrap(), vec!["b1", "b3"]);

        let tmp = tempdir().unwrap();
        let wt = tmp.path().join("wt");
        let sub = wt.join("src");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let wt_canon = wt.canonicalize().unwrap();

        let fg = json!({ "foreground": { "cwd": sub.to_str().unwrap() } });
        assert!(process_cwds_in_worktree(&fg, &wt_canon));

        let child = json!({
            "foreground": { "cwd": outside.to_str().unwrap() },
            "child": { "cwd": sub.to_str().unwrap() }
        });
        assert!(process_cwds_in_worktree(&child, &wt_canon));

        let miss = json!({ "foreground": { "cwd": outside.to_str().unwrap() } });
        assert!(!process_cwds_in_worktree(&miss, &wt_canon));
    }
}
