use super::{DiffStats, Entry, Group, run_utf8};
use anyhow::{Context, Result};

pub(crate) fn path_entry(group: Group, code: char, path: &str, from: Option<&str>) -> Entry {
    Entry {
        group,
        code,
        path: path.into(),
        from: from.map(str::to_owned),
    }
}

pub(crate) fn local_entries(status: &str) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut records = status.split_terminator('\0');
    while let Some(record) = records.next() {
        let xy = record.get(..2).context("Invalid Git status record")?;
        let path = record.get(3..).context("Missing Git status path")?;
        let bytes = xy.as_bytes();
        let (x, y) = (char::from(bytes[0]), char::from(bytes[1]));
        let from = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            Some(records.next().context("Missing Git rename source")?)
        } else {
            None
        };
        match xy {
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => {
                entries.push(path_entry(Group::Conflict, '!', path, None));
            }
            "??" => entries.push(path_entry(Group::Unstaged, 'U', path, None)),
            _ => {
                for (group, code) in [(Group::Staged, x), (Group::Unstaged, y)] {
                    if code != ' ' {
                        let source = if matches!(code, 'R' | 'C') {
                            from
                        } else {
                            None
                        };
                        entries.push(path_entry(group, code, path, source));
                    }
                }
            }
        }
    }
    Ok(entries)
}

pub(crate) fn parse_comparison_entries(status: &str) -> Result<Vec<Entry>> {
    let mut records = status.split_terminator('\0');
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        let code = record.chars().next().context("Missing Git change code")?;
        let first = records.next().context("Missing Git change path")?;
        let (path, from) = if matches!(code, 'R' | 'C') {
            (
                records.next().context("Missing Git rename destination")?,
                Some(first),
            )
        } else {
            (first, None)
        };
        entries.push(path_entry(Group::Unstaged, code, path, from));
    }
    Ok(entries)
}

pub(crate) fn comparison_entries(repo: &str, range: &[String]) -> Result<Vec<Entry>> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "--name-status",
        "-z",
        "-M",
    ];
    args.extend(range.iter().map(String::as_str));
    args.push("--");
    let status = run_utf8(repo, &args)?;
    parse_comparison_entries(&status)
}

pub(crate) fn parse_numstat(output: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut records = output.split_terminator('\0');
    while let Some(record) = records.next() {
        let mut parts = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let Ok(n) = added.parse::<usize>() {
            stats.additions += n;
        }
        if let Ok(n) = removed.parse::<usize>() {
            stats.removals += n;
        }
        if path.is_empty() {
            // Rename/copy records are followed by two NUL-terminated paths.
            let _ = records.next();
            let _ = records.next();
        }
    }
    stats
}

#[cfg(test)]
pub(crate) fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|&&b| b == b'\n').count() + usize::from(!bytes.ends_with(b"\n"))
}

pub(crate) fn numstat(repo: &str, cached: bool) -> DiffStats {
    let args: &[&str] = if cached {
        &[
            "diff",
            "--cached",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--ignore-submodules=none",
        ]
    } else {
        &[
            "diff",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--ignore-submodules=none",
        ]
    };
    run_utf8(repo, args)
        .map(|out| parse_numstat(&out))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_entries_parses_all_status_codes_and_error_paths() -> Result<()> {
        for code in ["DD", "AU", "UD", "UA", "DU", "AA", "UU"] {
            let entries = local_entries(&format!("{code} conflict.txt\0"))?;
            assert_eq!(
                entries,
                vec![path_entry(Group::Conflict, '!', "conflict.txt", None)],
                "conflict code {code}"
            );
        }

        assert_eq!(
            local_entries("?? new.txt\0")?,
            vec![path_entry(Group::Unstaged, 'U', "new.txt", None)]
        );

        let status = concat!(
            "A  added.txt\0",
            "M  mod_staged.txt\0",
            "D  del_staged.txt\0",
            "T  type_staged.txt\0",
            " M mod_work.txt\0",
            " D del_work.txt\0",
            " T type_work.txt\0",
            "MM both_mod.txt\0",
            "AM add_mod.txt\0",
            "AD add_del.txt\0",
            "RM ren_dst.txt\0ren_src.txt\0",
            "CM copy_dst.txt\0copy_src.txt\0",
            " R unstaged_ren.txt\0orig_ren.txt\0",
            " C unstaged_copy.txt\0orig_copy.txt\0",
        );
        let entries = local_entries(status)?;
        assert_eq!(
            entries,
            vec![
                path_entry(Group::Staged, 'A', "added.txt", None),
                path_entry(Group::Staged, 'M', "mod_staged.txt", None),
                path_entry(Group::Staged, 'D', "del_staged.txt", None),
                path_entry(Group::Staged, 'T', "type_staged.txt", None),
                path_entry(Group::Unstaged, 'M', "mod_work.txt", None),
                path_entry(Group::Unstaged, 'D', "del_work.txt", None),
                path_entry(Group::Unstaged, 'T', "type_work.txt", None),
                path_entry(Group::Staged, 'M', "both_mod.txt", None),
                path_entry(Group::Unstaged, 'M', "both_mod.txt", None),
                path_entry(Group::Staged, 'A', "add_mod.txt", None),
                path_entry(Group::Unstaged, 'M', "add_mod.txt", None),
                path_entry(Group::Staged, 'A', "add_del.txt", None),
                path_entry(Group::Unstaged, 'D', "add_del.txt", None),
                path_entry(Group::Staged, 'R', "ren_dst.txt", Some("ren_src.txt")),
                path_entry(Group::Unstaged, 'M', "ren_dst.txt", None),
                path_entry(Group::Staged, 'C', "copy_dst.txt", Some("copy_src.txt")),
                path_entry(Group::Unstaged, 'M', "copy_dst.txt", None),
                path_entry(
                    Group::Unstaged,
                    'R',
                    "unstaged_ren.txt",
                    Some("orig_ren.txt")
                ),
                path_entry(
                    Group::Unstaged,
                    'C',
                    "unstaged_copy.txt",
                    Some("orig_copy.txt")
                ),
            ]
        );

        assert_eq!(
            local_entries("M\0").unwrap_err().to_string(),
            "Invalid Git status record"
        );
        assert_eq!(
            local_entries("M \0").unwrap_err().to_string(),
            "Missing Git status path"
        );
        assert_eq!(
            local_entries("R  dst.txt\0").unwrap_err().to_string(),
            "Missing Git rename source"
        );
        Ok(())
    }

    #[test]
    fn parse_comparison_entries_handles_renames_copies_and_malformed_records() -> Result<()> {
        let raw = concat!(
            "A\0added.rs\0",
            "M\0changed.rs\0",
            "R100\0old.rs\0new.rs\0",
            "C090\0src.rs\0dst.rs\0",
        );
        assert_eq!(
            parse_comparison_entries(raw)?,
            vec![
                path_entry(Group::Unstaged, 'A', "added.rs", None),
                path_entry(Group::Unstaged, 'M', "changed.rs", None),
                path_entry(Group::Unstaged, 'R', "new.rs", Some("old.rs")),
                path_entry(Group::Unstaged, 'C', "dst.rs", Some("src.rs")),
            ]
        );
        assert_eq!(
            parse_comparison_entries("M\0").unwrap_err().to_string(),
            "Missing Git change path"
        );
        assert_eq!(
            parse_comparison_entries("R100\0old.rs\0")
                .unwrap_err()
                .to_string(),
            "Missing Git rename destination"
        );
        Ok(())
    }
}
