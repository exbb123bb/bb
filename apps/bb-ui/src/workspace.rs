use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path};
use std::process::{Command, Output};

const PREVIEW_LIMIT: usize = 64 * 1024;

fn bb_command(path: &str) -> Command {
    let mut command = Command::new("bb");
    command.current_dir(path);
    command
}

fn run(command: &mut Command, name: &str) -> Result<Output, String> {
    let output = command
        .output()
        .map_err(|error| format!("{name}: {error}"))?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        let details = serde_json::from_slice::<Value>(&output.stdout).unwrap_or_default();
        let message = details["error"].as_str().unwrap_or_default();
        if !message.is_empty() {
            return Err(message.to_owned());
        }
        return Err(format!("{name} exited with {}", output.status));
    }
    Err(stderr.trim().to_owned())
}

fn bb_json(path: &str, args: &[&str]) -> Result<Value, String> {
    let output = run(bb_command(path).arg("--json").args(args), "bb")?;
    serde_json::from_slice(&output.stdout).map_err(|error| format!("Invalid bb response: {error}"))
}

fn git(path: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    run(
        Command::new("git")
            .current_dir(path)
            .args([
                "--no-optional-locks",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args),
        "git",
    )
    .map(|output| output.stdout)
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn status(path: &str) -> Result<Vec<u8>, String> {
    git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
    )
}

pub fn trees(repo: &str) -> Result<Vec<Value>, String> {
    let result = bb_json(repo, &["wt", "list"])?;
    let worktrees = result["worktrees"]
        .as_array()
        .ok_or("Missing bb worktree list")?;
    Ok(worktrees
        .iter()
        .filter_map(|tree| {
            let path = tree["path"].as_str()?;
            if tree["prunable"] == true || !Path::new(path).is_dir() {
                return None;
            }
            Some(json!({
                "path": path,
                "branch": tree["branch"].as_str().unwrap_or("Detached HEAD"),
                "main": tree["main"] == true,
                "dirty": status(path).is_ok_and(|changes| !changes.is_empty()),
            }))
        })
        .collect())
}

pub fn create(repo: &str, branch: &str) -> Result<String, String> {
    if branch.trim().is_empty() {
        return Err("Enter a branch name".into());
    }
    let output = run(
        bb_command(repo).args(["wt", "add", "--print-path", "--", branch]),
        "bb wt add",
    )?;
    let path = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let path = path.strip_suffix('\n').unwrap_or(&path);
    if !Path::new(path).is_absolute() || !Path::new(path).is_dir() {
        return Err("bb did not return a worktree directory".into());
    }
    Ok(path.to_owned())
}

fn selected_comparison(worktree: &Value) -> Result<&Value, String> {
    let mode = worktree["defaultMode"]
        .as_str()
        .ok_or("Missing bb comparison mode")?;
    let comparison = &worktree["comparisons"][mode];
    if let Some(error) = comparison["error"].as_str() {
        return Err(error.into());
    }
    if comparison["scope"].as_str().is_none() {
        return Err("Missing bb comparison scope".into());
    }
    Ok(comparison)
}

fn diff_base(comparison: &Value) -> Option<&str> {
    comparison["base"].as_str().filter(|base| {
        matches!(base.len(), 40 | 64) && base.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn status_entries(output: &[u8]) -> impl Iterator<Item = (&str, &str)> {
    output.split(|&byte| byte == 0).filter_map(|entry| {
        let entry = std::str::from_utf8(entry).ok()?;
        let code = entry.get(..2)?;
        let file = entry.get(3..)?;
        Some((file, code))
    })
}

fn changed_files<'a>(comparison: &'a [u8], status: &'a [u8]) -> BTreeMap<&'a str, &'a str> {
    let fields = comparison.split(|&byte| byte == 0).collect::<Vec<_>>();
    let mut files = fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|entry| {
            let code = std::str::from_utf8(entry[0]).ok()?;
            let path = std::str::from_utf8(entry[1]).ok()?;
            Some((path, code))
        })
        .collect::<BTreeMap<_, _>>();
    for (path, code) in status_entries(status) {
        let code = match code {
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => "U",
            "??" => "?",
            _ => code.trim().get(..1).unwrap_or("M"),
        };
        if matches!(code, "U" | "?") {
            files.insert(path, code);
        } else {
            files.entry(path).or_insert(code);
        }
    }
    files
}

fn finding_view(finding: &Value) -> Value {
    let mut body = Vec::new();
    if let Some(sections) = finding["sections"].as_object() {
        for (section, value) in sections {
            if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
                body.push(format!("{section}\n{text}"));
            }
        }
    }
    if let Some(suggestion) = finding["suggestion"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        body.push(format!("Suggestion\n{suggestion}"));
    }
    json!({
        "id": finding["key"],
        "title": finding["title"],
        "body": body.join("\n\n"),
        "file": finding["file"],
        "line": finding["line"],
        "mark": finding["mark"],
    })
}

pub fn inspect(path: &str) -> Result<Value, String> {
    let local = status(path)?;
    let worktree = bb_json(path, &["status"]);
    let comparison = worktree
        .as_ref()
        .map_err(Clone::clone)
        .and_then(selected_comparison);
    let mut errors = Vec::new();
    let mut tracked = Vec::new();
    let mut findings = Vec::new();
    let mut scope = "";
    match comparison {
        Ok(comparison) => {
            scope = comparison["scope"].as_str().unwrap_or_default();
            findings = items(&comparison["findings"])
                .iter()
                .map(finding_view)
                .collect();
            if let Some(base) = diff_base(comparison) {
                match git(
                    path,
                    &["diff", "--name-status", "--no-renames", "-z", base, "--"],
                ) {
                    Ok(result) => tracked = result,
                    Err(error) => errors.push(error),
                }
            }
        }
        Err(error) => errors.push(error),
    }
    let files = changed_files(&tracked, &local);
    let mut adr_args = vec!["adr", "match", "--"];
    adr_args.extend(files.keys().copied());
    let decisions = match bb_json(path, &adr_args) {
        Ok(records) => items(&records["adrs"])
            .iter()
            .map(|adr| json!({"title": adr["title"], "status": adr["status"]}))
            .collect::<Vec<_>>(),
        Err(error) => {
            if !errors.contains(&error) {
                errors.push(error);
            }
            Vec::new()
        }
    };
    let files = files
        .into_iter()
        .map(|(path, status)| json!({"path": path, "status": status}))
        .collect::<Vec<_>>();
    let mut result =
        json!({"files": files, "findings": findings, "scope": scope, "decisions": decisions});
    if !errors.is_empty() {
        result["error"] = json!(errors.join("\n"));
    }
    Ok(result)
}

fn safe_relative(file: &str) -> bool {
    !file.is_empty()
        && Path::new(file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn untracked_preview(path: &str, file: &str) -> Result<String, String> {
    let root = fs::canonicalize(path).map_err(|error| error.to_string())?;
    let target = root.join(file);
    let real = fs::canonicalize(&target).map_err(|error| error.to_string())?;
    if real != target || !fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file()) {
        return Ok("Preview available for regular files only.".into());
    }
    let mut bytes = Vec::new();
    File::open(target)
        .map_err(|error| error.to_string())?
        .take((PREVIEW_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let limited = bytes.len() > PREVIEW_LIMIT;
    bytes.truncate(PREVIEW_LIMIT);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if limited && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return Ok("Binary file preview unavailable.".into()),
    };
    if text.contains('\0') {
        return Ok("Binary file preview unavailable.".into());
    }
    if limited {
        return Ok(format!("{text}\n\nPreview truncated after 64 KiB."));
    }
    Ok(text.to_owned())
}

pub fn diff(path: &str, file: &str) -> Result<String, String> {
    if !safe_relative(file) {
        return Err("Select a file inside the worktree".into());
    }
    let local = git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            file,
        ],
    )?;
    if status_entries(&local).any(|(name, code)| name == file && code == "??") {
        return untracked_preview(path, file);
    }
    let worktree = bb_json(path, &["status"])?;
    let comparison = selected_comparison(&worktree).ok();
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
    if let Some(base) = comparison.and_then(diff_base) {
        args.push(base);
    }
    args.extend(["--", file]);
    let mut patch = git(path, &args)?;
    if patch.is_empty() && !local.is_empty() {
        // An unstaged edit can cancel a staged edit in the combined comparison.
        for flag in [Some("--cached"), None] {
            let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
            args.extend(flag);
            args.extend(["--", file]);
            patch.extend(git(path, &args)?);
        }
    }
    Ok(String::from_utf8_lossy(&patch).into_owned())
}

pub fn mark(path: &str, id: &str, scope: &str, mark: &str) -> Result<(), String> {
    let mark = match mark {
        "queue" | "queued" => "queued",
        "dismiss" | "dismissed" => "dismissed",
        "clear" => "clear",
        _ => return Err("Choose queue, dismiss or clear".into()),
    };
    let worktree = bb_json(path, &["status"])?;
    let comparison = selected_comparison(&worktree)?;
    if comparison["scope"].as_str() != Some(scope) {
        return Err("Worktree comparison changed. Refresh the findings and try again.".into());
    }
    let mode = comparison["mode"]
        .as_str()
        .ok_or("Missing bb comparison mode")?;
    bb_json(
        path,
        &[
            "findings", "update", "--mode", mode, "--scope", scope, "--mark", mark, "--", id,
        ],
    )?;
    Ok(())
}

pub fn open(path: &str) -> Result<(), String> {
    bb_json(path, &["wt", "open", "--app", "rex"])?;
    Ok(())
}

pub fn pending(path: &str) -> Result<usize, String> {
    let status = bb_json(path, &["status"])?;
    let comparison = selected_comparison(&status)?;
    Ok(items(&comparison["findings"])
        .iter()
        .filter(|finding| matches!(finding["mark"].as_str(), Some("clear" | "queued")))
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_and_local_changes_preserve_names_and_conflicts() {
        let comparison = b"M\0a\nname\0D\0old [file]\0M\0conflict\0";
        let local = b"?? -new * file\0UU conflict\0A  staged\0 M a\nname\0";
        assert_eq!(
            changed_files(comparison, local),
            BTreeMap::from([
                ("-new * file", "?"),
                ("a\nname", "M"),
                ("conflict", "U"),
                ("old [file]", "D"),
                ("staged", "A"),
            ])
        );
    }

    #[test]
    fn finding_view_uses_qualified_id_and_keeps_body() {
        assert_eq!(
            finding_view(&json!({
                "id": "f1", "key": "reviewer/f1", "title": "Finding", "file": "src/main.rs", "line": 9,
                "mark": "clear", "sections": {"Problem": "Details"}, "suggestion": "Change it",
            })),
            json!({
                "id": "reviewer/f1", "title": "Finding", "file": "src/main.rs", "line": 9,
                "mark": "clear", "body": "Problem\nDetails\n\nSuggestion\nChange it",
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn untracked_preview_is_bounded_and_skips_symlinks() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("bbui-preview-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let directory = root.to_str().unwrap();
        fs::write(root.join("large"), "é".repeat(PREVIEW_LIMIT)).unwrap();
        fs::write(root.join("binary"), b"a\0b").unwrap();
        std::os::unix::fs::symlink(root.join("large"), root.join("link")).unwrap();

        let large = untracked_preview(directory, "large");
        let binary = untracked_preview(directory, "binary");
        let link = untracked_preview(directory, "link");
        fs::remove_dir_all(root).unwrap();

        let large = large.unwrap();
        assert_eq!(large.lines().next().unwrap().len(), PREVIEW_LIMIT);
        assert!(large.ends_with("Preview truncated after 64 KiB."));
        assert_eq!(binary.unwrap(), "Binary file preview unavailable.");
        assert_eq!(link.unwrap(), "Preview available for regular files only.");
    }

    #[test]
    fn file_selection_rejects_escape_and_keeps_literal_names() {
        for path in [
            "",
            "..",
            "../secret",
            "dir/../secret",
            "/secret",
            "./secret",
        ] {
            assert!(!safe_relative(path), "{path:?}");
        }
        assert!(safe_relative("sub/:(glob) literal*.txt"));
    }
}
