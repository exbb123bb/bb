use super::{Entry, Group};
use crate::git::GitCmd;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::io::Write;
use tempfile::NamedTempFile;

pub fn apply(
    repo: &str,
    entry: &Entry,
    patch: &str,
    selected: &BTreeSet<usize>,
    revert: bool,
) -> Result<()> {
    ensure!(
        matches!(entry.group, Group::Staged | Group::Unstaged)
            && entry.from.is_none()
            && matches!(entry.code, 'A' | 'M' | 'D')
            && (!revert || entry.group == Group::Unstaged),
        "This file does not support line actions"
    );
    let reverse = revert || entry.group == Group::Staged;
    let patch = selected_patch(patch, selected, reverse)?;
    let mut file = NamedTempFile::new()?;
    file.write_all(patch.as_bytes())?;
    let mut args = vec!["apply", "--whitespace=nowarn", "--unidiff-zero"];
    if !revert {
        args.push("--cached");
    }
    if reverse {
        args.push("--reverse");
    }
    let output = GitCmd::new(repo)
        .args(args)
        .args(["--"])
        .args([file.path()])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(())
}

fn selected_patch(patch: &str, selected: &BTreeSet<usize>, reverse: bool) -> Result<String> {
    // Split only on LF so a CR in the patch body stays part of the file's line.
    let lines: Vec<_> = patch.split_terminator('\n').collect();
    let first = lines
        .iter()
        .position(|line| line.starts_with("@@ "))
        .context("No text hunks to apply")?;
    let head = &lines[..first];
    ensure!(
        head.first()
            .is_some_and(|line| line.starts_with("diff --git "))
            && head[1..].iter().all(|line| {
                [
                    "index ",
                    "--- ",
                    "+++ ",
                    "new file mode ",
                    "deleted file mode ",
                    "old mode ",
                    "new mode ",
                ]
                .iter()
                .any(|prefix| line.starts_with(prefix))
                    && !line.ends_with(" 120000")
                    && !line.ends_with(" 160000")
            }),
        "This patch does not support line actions"
    );
    let is_change = |index: usize| {
        index > first
            && lines
                .get(index)
                .is_some_and(|line| line.starts_with(['+', '-']))
    };
    ensure!(
        !selected.is_empty() && selected.iter().copied().all(is_change),
        "Select changed lines first"
    );
    let whole = (first..lines.len())
        .filter(|&index| is_change(index))
        .all(|index| selected.contains(&index));
    let old_name = head
        .iter()
        .find_map(|line| line.strip_prefix("--- "))
        .context("Missing old patch path")?;
    let new_name = head
        .iter()
        .find_map(|line| line.strip_prefix("+++ "))
        .context("Missing new patch path")?;
    let keep_creation = if reverse {
        new_name == "/dev/null"
    } else {
        old_name == "/dev/null"
    };
    let keep_file_mode = whole || keep_creation;
    let mut out = String::new();
    for line in head {
        if line.starts_with("diff --git ")
            || (keep_file_mode
                && (line.starts_with("new file mode ") || line.starts_with("deleted file mode ")))
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    let old_name = if !keep_file_mode && old_name == "/dev/null" {
        opposite_prefix(new_name, 'b', 'a')?
    } else {
        old_name.to_owned()
    };
    let new_name = if !keep_file_mode && new_name == "/dev/null" {
        opposite_prefix(&old_name, 'a', 'b')?
    } else {
        new_name.to_owned()
    };
    out.push_str(&format!("--- {old_name}\n+++ {new_name}\n"));

    let mut delta = 0;
    let mut start = first;
    while start < lines.len() {
        let end = (start + 1..lines.len())
            .find(|&index| lines[index].starts_with("@@ "))
            .unwrap_or(lines.len());
        if selected.range(start + 1..end).next().is_none() {
            start = end;
            continue;
        }
        let header = lines[start]
            .strip_prefix("@@ -")
            .context("Invalid hunk header")?;
        let (ranges, suffix) = header.split_once(" @@").context("Invalid hunk header")?;
        let (old, new) = ranges.split_once(" +").context("Invalid hunk ranges")?;
        let old_pos = range_position(old)?;
        let new_pos = range_position(new)?;
        let mut body = String::new();
        let mut old_count = 0;
        let mut new_count = 0;
        let mut previous = None;
        let mut context_no_newline = false;
        for (index, line) in lines.iter().enumerate().take(end).skip(start + 1) {
            let (prefix, content) = line.split_at_checked(1).context("Invalid hunk line")?;
            if *line == "\\ No newline at end of file" {
                if let Some(prefix) = previous.take() {
                    body.push_str(line);
                    body.push('\n');
                    context_no_newline = prefix == " ";
                }
                continue;
            }
            ensure!(matches!(prefix, " " | "+" | "-"), "Invalid hunk line");
            let match_side = if reverse { "+" } else { "-" };
            let kept = if prefix == " " || selected.contains(&index) {
                Some(prefix)
            } else if prefix == match_side {
                Some(" ")
            } else {
                None
            };
            previous = kept;
            if let Some(prefix) = kept {
                ensure!(
                    !context_no_newline,
                    "Select the file's last line too: it has no newline at its end"
                );
                old_count += i64::from(prefix != "+");
                new_count += i64::from(prefix != "-");
                body.push_str(prefix);
                body.push_str(content);
                body.push('\n');
            }
        }
        let (old_pos, new_pos) = if reverse {
            (new_pos - delta, new_pos)
        } else {
            (old_pos, old_pos + delta)
        };
        let old_start = old_pos + i64::from(old_count != 0);
        let new_start = new_pos + i64::from(new_count != 0);
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@{suffix}\n"
        ));
        out.push_str(&body);
        delta += new_count - old_count;
        start = end;
    }
    Ok(out)
}

fn range_position(range: &str) -> Result<i64> {
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    let start: i64 = start.parse()?;
    let count: i64 = count.parse()?;
    ensure!(
        start >= i64::from(count != 0) && count >= 0,
        "Invalid hunk range"
    );
    Ok(start - i64::from(count != 0))
}

fn opposite_prefix(name: &str, from: char, to: char) -> Result<String> {
    let (quote, name) = name
        .strip_prefix('"')
        .map_or(("", name), |name| ("\"", name));
    let rest = name
        .strip_prefix(from)
        .filter(|rest| rest.starts_with('/'))
        .context("Unexpected patch path prefix")?;
    Ok(format!("{quote}{to}{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn git(repo: &Path, args: &[&str]) -> String {
        GitCmd::new(repo).args(args).stdout().unwrap()
    }

    #[test]
    fn applies_selected_lines_to_real_index_in_both_directions() {
        let repo = tempfile::tempdir().unwrap();
        let path = repo.path();
        git(path, &["init", "-q"]);
        fs::write(path.join("a file"), "one\r\ntwo\r\nseparator\r\nthree\r\n").unwrap();
        git(path, &["add", "--", "a file"]);
        git(path, &["commit", "-qm", "base"]);
        fs::write(path.join("a file"), "one\r\nTWO\r\nseparator\r\nTHREE\r\n").unwrap();
        let raw = git(
            path,
            &[
                "-c",
                "core.autocrlf=false",
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--",
            ],
        );
        let forward: BTreeSet<_> = raw
            .lines()
            .enumerate()
            .filter_map(|(index, line)| matches!(line, "-two" | "+TWO").then_some(index))
            .collect();
        let entry = Entry {
            group: Group::Unstaged,
            path: "a file".into(),
            from: None,
            code: 'M',
        };
        apply(path.to_str().unwrap(), &entry, &raw, &forward, false).unwrap();
        assert_eq!(
            git(path, &["show", ":a file"]),
            "one\r\nTWO\r\nseparator\r\nthree\r\n"
        );

        let reverse: BTreeSet<_> = raw
            .lines()
            .enumerate()
            .filter_map(|(index, line)| matches!(line, "-three" | "+THREE").then_some(index))
            .collect();
        apply(path.to_str().unwrap(), &entry, &raw, &reverse, true).unwrap();
        assert_eq!(
            fs::read_to_string(path.join("a file")).unwrap(),
            "one\r\nTWO\r\nseparator\r\nthree\r\n"
        );

        let staged = git(
            path,
            &["diff", "--cached", "--no-color", "--no-ext-diff", "--"],
        );
        let selected = staged
            .lines()
            .enumerate()
            .filter_map(|(index, line)| (line == "+TWO").then_some(index))
            .collect();
        let entry = Entry {
            group: Group::Staged,
            ..entry
        };
        apply(path.to_str().unwrap(), &entry, &staged, &selected, false).unwrap();
        assert_eq!(
            git(path, &["show", ":a file"]),
            "one\r\nseparator\r\nthree\r\n"
        );
    }

    #[test]
    fn selected_patch_handles_new_file_forward_and_reverse() {
        let patch = "\
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+first
+second
";
        let forward_partial = selected_patch(patch, &BTreeSet::from([6]), false).unwrap();
        assert_eq!(
            forward_partial,
            "\
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,1 @@
+first
"
        );

        let reverse_partial = selected_patch(patch, &BTreeSet::from([6]), true).unwrap();
        assert_eq!(
            reverse_partial,
            "\
diff --git a/new.txt b/new.txt
--- a/new.txt
+++ b/new.txt
@@ -1,1 +1,2 @@
+first
 second
"
        );

        let reverse_whole = selected_patch(patch, &BTreeSet::from([6, 7]), true).unwrap();
        assert_eq!(
            reverse_whole,
            "\
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+first
+second
"
        );
    }

    #[test]
    fn selected_patch_handles_deleted_file_forward_and_reverse() {
        let patch = "\
diff --git a/old.txt b/old.txt
deleted file mode 100644
index 1111111..0000000
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-first
-second
";
        let forward_partial = selected_patch(patch, &BTreeSet::from([6]), false).unwrap();
        assert_eq!(
            forward_partial,
            "\
diff --git a/old.txt b/old.txt
--- a/old.txt
+++ b/old.txt
@@ -1,2 +1,1 @@
-first
 second
"
        );

        let forward_whole = selected_patch(patch, &BTreeSet::from([6, 7]), false).unwrap();
        assert_eq!(
            forward_whole,
            "\
diff --git a/old.txt b/old.txt
deleted file mode 100644
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-first
-second
"
        );

        let reverse_partial = selected_patch(patch, &BTreeSet::from([6]), true).unwrap();
        assert_eq!(
            reverse_partial,
            "\
diff --git a/old.txt b/old.txt
deleted file mode 100644
--- a/old.txt
+++ /dev/null
@@ -1,1 +0,0 @@
-first
"
        );
    }

    #[test]
    fn opposite_prefix_handles_quoted_paths_and_rejects_invalid_prefix() {
        assert_eq!(
            opposite_prefix("\"a/foo \\\"bar\\\"\"", 'a', 'b').unwrap(),
            "\"b/foo \\\"bar\\\"\""
        );
        assert_eq!(
            opposite_prefix("b/plain.rs", 'b', 'a').unwrap(),
            "a/plain.rs"
        );
        assert_eq!(
            opposite_prefix("c/wrong.rs", 'a', 'b')
                .unwrap_err()
                .to_string(),
            "Unexpected patch path prefix"
        );
        assert_eq!(
            opposite_prefix("a_no_slash", 'a', 'b')
                .unwrap_err()
                .to_string(),
            "Unexpected patch path prefix"
        );
    }

    #[test]
    fn selected_patch_tracks_multi_hunk_delta_skips_unselected_and_preserves_suffix() {
        let patch = "\
diff --git a/f.rs b/f.rs
index 111..222 100644
--- a/f.rs
+++ b/f.rs
@@ -2,2 +2,3 @@ fn first()
 ctx
+added1
+added2
-removed1
@@ -10,2 +11,1 @@ fn skipped()
-drop
 keep
@@ -20 +20 @@ fn third()
-old3
+new3
";
        let forward = selected_patch(patch, &BTreeSet::from([6, 7, 13]), false).unwrap();
        assert_eq!(
            forward,
            "\
diff --git a/f.rs b/f.rs
--- a/f.rs
+++ b/f.rs
@@ -2,2 +2,4 @@ fn first()
 ctx
+added1
+added2
 removed1
@@ -20,1 +21,0 @@ fn third()
-old3
"
        );

        let reverse = selected_patch(patch, &BTreeSet::from([6, 14]), true).unwrap();
        assert_eq!(
            reverse,
            "\
diff --git a/f.rs b/f.rs
--- a/f.rs
+++ b/f.rs
@@ -2,2 +2,3 @@ fn first()
 ctx
+added1
 added2
@@ -18,0 +20,1 @@ fn third()
+new3
"
        );
    }

    #[test]
    fn range_position_rejects_invalid_ranges() {
        assert_eq!(range_position("0,0").unwrap(), 0);
        assert_eq!(range_position("1").unwrap(), 0);
        assert_eq!(range_position("5,3").unwrap(), 4);
        assert_eq!(
            range_position("0,1").unwrap_err().to_string(),
            "Invalid hunk range"
        );
        assert_eq!(
            range_position("1,-1").unwrap_err().to_string(),
            "Invalid hunk range"
        );
    }

    #[test]
    fn selected_patch_handles_no_newline_at_eof_markers() {
        let patch = "\
diff --git a/eof.txt b/eof.txt
index 111..222 100644
--- a/eof.txt
+++ b/eof.txt
@@ -1 +1 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
";
        assert_eq!(
            selected_patch(patch, &BTreeSet::from([7]), false)
                .unwrap_err()
                .to_string(),
            "Select the file's last line too: it has no newline at its end"
        );

        let reverse_patch = "\
diff --git a/eof.txt b/eof.txt
index 111..222 100644
--- a/eof.txt
+++ b/eof.txt
@@ -1 +1 @@
+new
\\ No newline at end of file
-old
\\ No newline at end of file
";
        assert_eq!(
            selected_patch(reverse_patch, &BTreeSet::from([7]), true)
                .unwrap_err()
                .to_string(),
            "Select the file's last line too: it has no newline at its end"
        );

        let both = selected_patch(patch, &BTreeSet::from([5, 7]), false).unwrap();
        assert_eq!(
            both,
            "\
diff --git a/eof.txt b/eof.txt
--- a/eof.txt
+++ b/eof.txt
@@ -1,1 +1,1 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
"
        );

        let only_del = selected_patch(patch, &BTreeSet::from([5]), false).unwrap();
        assert_eq!(
            only_del,
            "\
diff --git a/eof.txt b/eof.txt
--- a/eof.txt
+++ b/eof.txt
@@ -1,1 +0,0 @@
-old
\\ No newline at end of file
"
        );
    }

    #[test]
    fn selected_patch_enforces_header_and_selection_guards_and_preserves_crlf() {
        for mode in ["120000", "160000"] {
            let patch = format!(
                "diff --git a/x b/x\nnew file mode {mode}\n--- /dev/null\n+++ b/x\n@@ -0,0 +1 @@\n+target\n"
            );
            assert_eq!(
                selected_patch(&patch, &BTreeSet::from([5]), false)
                    .unwrap_err()
                    .to_string(),
                "This patch does not support line actions"
            );
        }

        let mode_patch = "\
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
index 111..222
--- a/run.sh
+++ b/run.sh
@@ -1 +1 @@
-a\r
+b\r
";
        let out = selected_patch(mode_patch, &BTreeSet::from([7, 8]), false).unwrap();
        assert_eq!(
            out,
            "diff --git a/run.sh b/run.sh\n--- a/run.sh\n+++ b/run.sh\n@@ -1,1 +1,1 @@\n-a\r\n+b\r\n"
        );

        assert_eq!(
            selected_patch(
                "diff --git a/x b/x\n--- a/x\n+++ b/x\n",
                &BTreeSet::from([1]),
                false
            )
            .unwrap_err()
            .to_string(),
            "No text hunks to apply"
        );

        for bad in [
            "not a diff\n@@ -1 +1 @@\n+a\n",
            "diff --git a/a b/b\nrename from a\nrename to b\n--- a/a\n+++ b/b\n@@ -1 +1 @@\n+a\n",
            "diff --git a/a b/a\nBinary files a/a and b/a differ\n@@ -1 +1 @@\n+a\n",
        ] {
            assert_eq!(
                selected_patch(bad, &BTreeSet::from([2]), false)
                    .unwrap_err()
                    .to_string(),
                "This patch does not support line actions"
            );
        }

        let normal = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n ctx\n-old\n+new\n";
        for bad_sel in [
            BTreeSet::new(),
            BTreeSet::from([0]),
            BTreeSet::from([3]),
            BTreeSet::from([4]),
            BTreeSet::from([99]),
        ] {
            assert_eq!(
                selected_patch(normal, &bad_sel, false)
                    .unwrap_err()
                    .to_string(),
                "Select changed lines first"
            );
        }
    }

    #[test]
    fn apply_enforces_entry_guards_and_handles_partial_added_deleted_and_multi_hunk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let repo = path.to_str().unwrap();
        git(path, &["init", "-q", "-b", "main"]);

        for (entry, revert) in [
            (
                Entry {
                    group: Group::Conflict,
                    path: "a".into(),
                    from: None,
                    code: '!',
                },
                false,
            ),
            (
                Entry {
                    group: Group::Staged,
                    path: "b".into(),
                    from: Some("a".into()),
                    code: 'R',
                },
                false,
            ),
            (
                Entry {
                    group: Group::Unstaged,
                    path: "a".into(),
                    from: None,
                    code: 'U',
                },
                false,
            ),
            (
                Entry {
                    group: Group::Staged,
                    path: "a".into(),
                    from: None,
                    code: 'M',
                },
                true,
            ),
        ] {
            assert_eq!(
                apply(repo, &entry, "", &BTreeSet::from([1]), revert)
                    .unwrap_err()
                    .to_string(),
                "This file does not support line actions"
            );
        }

        fs::write(path.join("added.txt"), "line1\nline2\n").unwrap();
        git(path, &["add", "added.txt"]);
        let added_patch = git(
            path,
            &[
                "diff",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "--",
                "added.txt",
            ],
        );
        let first_add = added_patch
            .lines()
            .position(|line| line == "+line1")
            .unwrap();
        let added_entry = Entry {
            group: Group::Staged,
            path: "added.txt".into(),
            from: None,
            code: 'A',
        };
        apply(
            repo,
            &added_entry,
            &added_patch,
            &BTreeSet::from([first_add]),
            false,
        )
        .unwrap();
        assert_eq!(git(path, &["show", ":added.txt"]), "line2\n");

        git(path, &["add", "added.txt"]);
        fs::write(path.join("del.txt"), "d1\nd2\n").unwrap();
        fs::write(path.join("multi.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
        git(path, &["add", "del.txt", "multi.txt"]);
        git(path, &["commit", "-qm", "base"]);

        fs::remove_file(path.join("del.txt")).unwrap();
        let del_patch = git(
            path,
            &["diff", "--no-color", "--no-ext-diff", "--", "del.txt"],
        );
        let first_del = del_patch.lines().position(|line| line == "-d1").unwrap();
        let del_entry = Entry {
            group: Group::Unstaged,
            path: "del.txt".into(),
            from: None,
            code: 'D',
        };
        apply(
            repo,
            &del_entry,
            &del_patch,
            &BTreeSet::from([first_del]),
            false,
        )
        .unwrap();
        assert_eq!(git(path, &["show", ":del.txt"]), "d2\n");

        fs::write(path.join("multi.txt"), "ONE\n2\n3\n4\n5\n6\n7\n8\n9\nTEN\n").unwrap();
        let multi_patch = git(
            path,
            &["diff", "--no-color", "--no-ext-diff", "--", "multi.txt"],
        );
        let sel: BTreeSet<_> = multi_patch
            .lines()
            .enumerate()
            .filter_map(|(i, l)| matches!(l, "-1" | "+ONE" | "-10" | "+TEN").then_some(i))
            .collect();
        let multi_entry = Entry {
            group: Group::Unstaged,
            path: "multi.txt".into(),
            from: None,
            code: 'M',
        };
        apply(repo, &multi_entry, &multi_patch, &sel, false).unwrap();
        assert_eq!(
            git(path, &["show", ":multi.txt"]),
            "ONE\n2\n3\n4\n5\n6\n7\n8\n9\nTEN\n"
        );
    }
}
