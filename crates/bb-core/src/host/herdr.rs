use super::{probe_json, run_tool};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn is_inside_herdr() -> bool {
    env::var_os("HC_TERMINAL_ID").is_some_and(|v| !v.is_empty())
}

pub fn parse_hc_status(v: &Value) -> bool {
    v["core"]["id"].is_string() && v["pid"].is_number()
}

/// Match local Herdr spaces for `target_path`, canonicalizing both sides when
/// possible and falling back to direct path comparison when paths don't exist
/// on disk (e.g. unit test fixtures).
pub fn match_space_ids(spaces: &Value, target_path: &Path) -> Result<Vec<String>> {
    let list = spaces["spaces"]
        .as_array()
        .context("App response is missing spaces")?;
    let target_canon = target_path.canonicalize().ok();
    Ok(list
        .iter()
        .filter(|space| space["machine"].is_null())
        .filter_map(|space| {
            let folder_str = space["folder"].as_str()?;
            let id = space["id"].as_str().filter(|id| !id.is_empty())?;
            let folder = Path::new(folder_str);
            let matched = match (&target_canon, folder.canonicalize().ok()) {
                (Some(t), Some(f)) => t == &f,
                _ => folder == target_path,
            };
            matched.then(|| id.to_owned())
        })
        .collect())
}

pub fn find_space(spaces: &Value, path: &str) -> Option<String> {
    match_space_ids(spaces, Path::new(path))
        .ok()?
        .into_iter()
        .next()
}

pub fn open_worktree(repo_name: &str, branch: &str, path: &str) -> Result<String> {
    let existing_space = probe_json("herdr-app", &["ls"]).and_then(|v| find_space(&v, path));
    let mut cmd = Command::new("herdr-app");
    if let Some(id) = existing_space {
        cmd.args(["do", "space.select", "--id", &id]);
    } else {
        cmd.args(["do", "space.new", "--folder", path, "--focus", "true"]);
    }
    let out = cmd.stdin(Stdio::null()).output()?;
    ensure!(
        out.status.success(),
        "Herdr open failed · {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(format!("Opened in Herdr · {repo_name} / {branch}"))
}

pub fn find_worktree_spaces(wt_path: &Path) -> Result<Vec<String>> {
    let spaces: Value = serde_json::from_slice(&run_tool("herdr-app", &["ls"])?)?;
    let path = wt_path.canonicalize()?;
    match_space_ids(&spaces, &path)
}

pub fn close_space(id: &str) -> Result<()> {
    run_tool(
        "herdr-app",
        &["do", "space.close", "--id", id, "--confirmed", "true"],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn parse_hc_status_checks_core_id_and_pid() {
        assert!(parse_hc_status(&json!({"core": {"id": "c1"}, "pid": 1234})));
        assert!(!parse_hc_status(&json!({"core": {}, "pid": 1234})));
    }

    #[test]
    fn match_space_ids_canonicalizes_symlinks_and_filters_remote_and_empty() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("wt");
        let other = tmp.path().join("other");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&other).unwrap();
        let link = tmp.path().join("wt-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let spaces = json!({
            "spaces": [
                { "id": "sp-1", "folder": target.to_str().unwrap(), "machine": null },
                { "id": "", "folder": target.to_str().unwrap(), "machine": null },
                { "id": "sp-remote", "folder": target.to_str().unwrap(), "machine": "box-1" },
                { "id": "sp-other", "folder": other.to_str().unwrap(), "machine": null }
            ]
        });

        assert_eq!(match_space_ids(&spaces, &target).unwrap(), vec!["sp-1"]);
        #[cfg(unix)]
        assert_eq!(
            find_space(&spaces, link.to_str().unwrap()).as_deref(),
            Some("sp-1")
        );

        let err = match_space_ids(&json!({}), &target).unwrap_err();
        assert_eq!(err.to_string(), "App response is missing spaces");
    }

    #[test]
    fn find_space_falls_back_to_string_match_for_virtual_paths() {
        let spaces = json!({
            "spaces": [
                { "id": "sp-remote", "folder": "/nonexistent/wt", "machine": "box" },
                { "id": "sp-local", "folder": "/nonexistent/wt", "machine": null }
            ]
        });
        assert_eq!(
            find_space(&spaces, "/nonexistent/wt").as_deref(),
            Some("sp-local")
        );
        assert_eq!(find_space(&spaces, "/nonexistent/other"), None);
    }
}
