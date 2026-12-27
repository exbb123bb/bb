use super::{Entry, Group};
use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug)]
pub enum Choice {
    Current,
    Incoming,
    Both,
}

#[derive(Clone, Copy, Debug)]
struct ConflictBlock {
    start: usize,
    base: Option<usize>,
    middle: Option<usize>,
}

pub fn resolve(
    repo: &str,
    entry: &Entry,
    text: &str,
    line: Option<usize>,
    choice: Choice,
) -> Result<()> {
    ensure!(
        entry.group == Group::Conflict,
        "This file is not conflicted"
    );
    let target = conflict_path(repo, &entry.path)?;
    let metadata = target.symlink_metadata()?;
    ensure!(metadata.is_file(), "Conflict path is not a regular file");
    ensure!(
        fs::read(&target)? == text.as_bytes(),
        "This conflict changed on disk"
    );
    let replacement = resolve_text(text, line, choice)?;
    let mut file = NamedTempFile::new_in(
        target
            .parent()
            .context("Missing conflict parent directory")?,
    )?;
    file.write_all(replacement.as_bytes())?;
    file.as_file().set_permissions(metadata.permissions())?;
    ensure!(
        fs::read(conflict_path(repo, &entry.path)?)? == text.as_bytes(),
        "This conflict changed on disk"
    );
    file.persist(&target)?;
    Ok(())
}

fn conflict_path(repo: &str, path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    let mut target = Path::new(repo).canonicalize()?;
    for component in path.components() {
        let Component::Normal(part) = component else {
            bail!("Invalid conflict path")
        };
        target.push(part);
        ensure!(
            !target.symlink_metadata()?.is_symlink(),
            "Conflict path contains a symlink"
        );
    }
    Ok(target)
}

fn resolve_text(text: &str, cursor: Option<usize>, choice: Choice) -> Result<String> {
    ensure!(
        !text.contains('\0'),
        "Binary conflict cannot be resolved by block"
    );
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut open: Option<ConflictBlock> = None;
    let mut out = String::new();
    let mut copied = 0;
    for (index, line) in lines.iter().enumerate() {
        let marker = line
            .trim_end_matches(['\r', '\n'])
            .split(' ')
            .next()
            .unwrap_or("");
        match (marker, open) {
            ("<<<<<<<", _) => {
                open = Some(ConflictBlock {
                    start: index,
                    base: None,
                    middle: None,
                });
            }
            (
                "|||||||",
                Some(ConflictBlock {
                    start,
                    base: None,
                    middle: None,
                }),
            ) => {
                open = Some(ConflictBlock {
                    start,
                    base: Some(index),
                    middle: None,
                });
            }
            (
                "=======",
                Some(ConflictBlock {
                    start,
                    base,
                    middle: None,
                }),
            ) => {
                open = Some(ConflictBlock {
                    start,
                    base,
                    middle: Some(index),
                });
            }
            (
                ">>>>>>>",
                Some(ConflictBlock {
                    start,
                    base,
                    middle: Some(middle),
                }),
            ) => {
                if cursor.is_none_or(|cursor| (start..=index).contains(&cursor)) {
                    out.extend(lines[copied..start].iter().copied());
                    if matches!(choice, Choice::Current | Choice::Both) {
                        out.extend(lines[start + 1..base.unwrap_or(middle)].iter().copied());
                    }
                    if matches!(choice, Choice::Incoming | Choice::Both) {
                        out.extend(lines[middle + 1..index].iter().copied());
                    }
                    if index + 1 == lines.len() && !line.ends_with('\n') && out.ends_with('\n') {
                        out.pop();
                        if out.ends_with('\r') {
                            out.pop();
                        }
                    }
                    copied = index + 1;
                }
                open = None;
            }
            _ => {}
        }
    }
    ensure!(copied != 0, "No conflict block selected");
    out.extend(lines[copied..].iter().copied());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_one_diff3_block_with_mixed_line_endings() {
        let input = "top\n<<<<<<< HEAD\r\ncurrent\r\n||||||| parent\r\nbase\r\n=======\r\nincoming\r\n>>>>>>> topic\r\n<<<<<<< HEAD\nsecond\n=======\nother\n>>>>>>> topic\n";
        assert_eq!(
            resolve_text(input, Some(4), Choice::Both).unwrap(),
            "top\ncurrent\r\nincoming\r\n<<<<<<< HEAD\nsecond\n=======\nother\n>>>>>>> topic\n"
        );
        assert_eq!(
            resolve_text(input, None, Choice::Incoming).unwrap(),
            "top\nincoming\r\nother\n"
        );
        assert_eq!(
            resolve_text(input, None, Choice::Current).unwrap(),
            "top\ncurrent\r\nsecond\n"
        );
        assert_eq!(
            resolve_text(input, Some(0), Choice::Both)
                .unwrap_err()
                .to_string(),
            "No conflict block selected"
        );
    }

    #[test]
    fn resolve_text_rejects_binary_and_handles_eof_without_trailing_newline() {
        assert_eq!(
            resolve_text("a\0b", None, Choice::Current)
                .unwrap_err()
                .to_string(),
            "Binary conflict cannot be resolved by block"
        );

        let lf_eof = "<<<<<<< HEAD\ncurrent\n=======\nincoming\n>>>>>>> topic";
        assert_eq!(
            resolve_text(lf_eof, None, Choice::Current).unwrap(),
            "current"
        );
        assert_eq!(
            resolve_text(lf_eof, None, Choice::Incoming).unwrap(),
            "incoming"
        );

        let crlf_eof = "<<<<<<< HEAD\r\ncurrent\r\n=======\r\nincoming\r\n>>>>>>> topic";
        assert_eq!(
            resolve_text(crlf_eof, None, Choice::Current).unwrap(),
            "current"
        );
    }

    #[test]
    fn resolve_text_cursor_boundaries_and_malformed_markers() {
        let two_blocks = "\
<<<<<<< HEAD
c1
||||||| base
b1
=======
i1
>>>>>>> t1
between
<<<<<<< HEAD
c2
=======
i2
>>>>>>> t2
";
        for cursor in [0, 2, 4, 6] {
            assert_eq!(
                resolve_text(two_blocks, Some(cursor), Choice::Current).unwrap(),
                "c1\nbetween\n<<<<<<< HEAD\nc2\n=======\ni2\n>>>>>>> t2\n"
            );
        }
        assert_eq!(
            resolve_text(two_blocks, Some(7), Choice::Current)
                .unwrap_err()
                .to_string(),
            "No conflict block selected"
        );
        assert_eq!(
            resolve_text(two_blocks, Some(10), Choice::Incoming).unwrap(),
            "<<<<<<< HEAD\nc1\n||||||| base\nb1\n=======\ni1\n>>>>>>> t1\nbetween\ni2\n"
        );

        let empty_sides = "<<<<<<< HEAD\n=======\n>>>>>>> topic\n";
        assert_eq!(
            resolve_text(empty_sides, None, Choice::Current).unwrap(),
            ""
        );
        assert_eq!(
            resolve_text(empty_sides, None, Choice::Incoming).unwrap(),
            ""
        );

        for bad in [
            "<<<<<<< HEAD\ncurrent\n=======\nincoming\n",
            "=======\n>>>>>>> topic\n",
            "<<<<<<<HEAD\ncurrent\n=======\nincoming\n>>>>>>> topic\n",
        ] {
            assert_eq!(
                resolve_text(bad, None, Choice::Current)
                    .unwrap_err()
                    .to_string(),
                "No conflict block selected"
            );
        }

        let nested = "<<<<<<< outer\n<<<<<<< inner\nc\n=======\ni\n>>>>>>> end\n";
        assert_eq!(
            resolve_text(nested, None, Choice::Current).unwrap(),
            "<<<<<<< outer\nc\n"
        );

        let late_base = "<<<<<<< HEAD\nc\n=======\n||||||| not-base\ni\n>>>>>>> end\n";
        assert_eq!(
            resolve_text(late_base, None, Choice::Incoming).unwrap(),
            "||||||| not-base\ni\n"
        );
    }

    #[test]
    fn resolve_preserves_permissions_and_enforces_path_and_staleness_guards() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        let conflict_text = "<<<<<<< HEAD\ncurs\n=======\ninc\n>>>>>>> topic\n";
        let target = dir.path().join("script.sh");
        fs::write(&target, conflict_text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let non_conflict = Entry {
            group: Group::Unstaged,
            path: "script.sh".into(),
            from: None,
            code: 'M',
        };
        assert_eq!(
            resolve(repo, &non_conflict, conflict_text, None, Choice::Current)
                .unwrap_err()
                .to_string(),
            "This file is not conflicted"
        );

        for bad_path in ["../escape", "/etc/passwd", "."] {
            let entry = Entry {
                group: Group::Conflict,
                path: bad_path.into(),
                from: None,
                code: '!',
            };
            assert_eq!(
                resolve(repo, &entry, conflict_text, None, Choice::Current)
                    .unwrap_err()
                    .to_string(),
                "Invalid conflict path"
            );
        }

        fs::create_dir(dir.path().join("subdir")).unwrap();
        let dir_entry = Entry {
            group: Group::Conflict,
            path: "subdir".into(),
            from: None,
            code: '!',
        };
        assert_eq!(
            resolve(repo, &dir_entry, conflict_text, None, Choice::Current)
                .unwrap_err()
                .to_string(),
            "Conflict path is not a regular file"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&target, dir.path().join("leaf_link")).unwrap();
            let leaf_entry = Entry {
                group: Group::Conflict,
                path: "leaf_link".into(),
                from: None,
                code: '!',
            };
            assert_eq!(
                resolve(repo, &leaf_entry, conflict_text, None, Choice::Current)
                    .unwrap_err()
                    .to_string(),
                "Conflict path contains a symlink"
            );

            symlink(dir.path().join("subdir"), dir.path().join("dir_link")).unwrap();
            fs::write(dir.path().join("subdir/nested"), conflict_text).unwrap();
            let anc_entry = Entry {
                group: Group::Conflict,
                path: "dir_link/nested".into(),
                from: None,
                code: '!',
            };
            assert_eq!(
                resolve(repo, &anc_entry, conflict_text, None, Choice::Current)
                    .unwrap_err()
                    .to_string(),
                "Conflict path contains a symlink"
            );
        }

        let entry = Entry {
            group: Group::Conflict,
            path: "script.sh".into(),
            from: None,
            code: '!',
        };
        assert_eq!(
            resolve(repo, &entry, "stale content", None, Choice::Current)
                .unwrap_err()
                .to_string(),
            "This conflict changed on disk"
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), conflict_text);

        resolve(repo, &entry, conflict_text, None, Choice::Current).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "curs\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }
}
