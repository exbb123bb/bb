pub mod diff;
pub mod exec;
pub(crate) mod index;
pub mod rev;

pub(crate) use diff::is_zero_oid;
pub use diff::{
    DiffSummary, FileStats, diff, diff_names, diff_summary, diff_with_summary, files, numbered,
    paths, render_diff, selected_diff,
};
pub use exec::GitCmd;
pub(crate) use index::stage_fingerprint_direct;
pub use rev::{
    branch, branch_and_head, git_path, head, local_main_branch, ref_exists, repo, repo_files,
    target, target_at_head, tracked_tree, untracked, untracked_files,
};
pub(crate) use rev::{
    direct_git_dirs, discover_repo_direct, is_hex_oid, read_head_direct, tracked_tree_in,
};

#[cfg(test)]
mod tests {
    use super::diff::{DiffSpec, DiffTreeSpec, exclusions, included, resolve_diff_spec, untab};
    use super::exec::{git, succeeds};
    use super::rev::main_branch;
    use super::*;
    use crate::domain::{Mode, Target};
    use anyhow::Result;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn snapshot_uses_tracked_worktree_content_without_changing_the_index() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        let file = directory.path().join("tracked");
        std::fs::write(&file, "old\n")?;
        git(repo, &["add", "tracked"])?;
        git(repo, &["commit", "-m", "root"])?;
        let last = target(repo, "main", Mode::LastCommit)?;
        assert_eq!(
            files(&diff(repo, &last.base, last.tree.as_deref())?)[0].code,
            "A"
        );

        std::fs::write(&file, "new\n")?;
        std::fs::write(directory.path().join("untracked"), "new\n")?;
        let snapshot = tracked_tree(repo)?;
        assert_eq!(
            git(repo, &["show", &format!("{snapshot}:tracked")])?,
            "new\n"
        );
        assert_eq!(git(repo, &["show", ":tracked"])?, "old\n");
        assert!(!succeeds(
            repo,
            &["cat-file", "-e", &format!("{snapshot}:untracked")]
        ));
        Ok(())
    }

    #[test]
    fn ignore_globs_match_sdk_wildcards_and_literal_punctuation() {
        for (glob, path, excluded) in [
            (" **/*.md ", "README.md", true),
            ("**/*.md", "/docs/deep/README.md", true),
            ("*.md", "docs/README.md", false),
            ("src/**", "src/deep/module.rs", true),
            ("src/?", "src/a", true),
            ("src/?", "src/a/b", false),
            ("a**/b", "ab", true),
            ("a**/b", "a/deep/b", true),
            ("{src,test}/*.rs", "src/module.rs", false),
            ("{src,test}/*.rs", "{src,test}/module.rs", true),
            ("file[12].rs", "file1.rs", false),
            ("file[12].rs", "file[12].rs", true),
            (" ", "README.md", false),
        ] {
            assert_eq!(
                !included(path, &exclusions(&[glob.to_owned()])),
                excluded,
                "{glob:?} matching {path:?}",
            );
        }
    }

    #[test]
    fn resolve_diff_spec_covers_flag_precedence_and_conflicts() {
        let target = Target {
            repo: "/r".into(),
            branch: "feat".into(),
            mode: Mode::LastCommit,
            base: "target-base".into(),
            tree: Some("target-tree".into()),
        };

        assert_eq!(
            resolve_diff_spec(None, Some("a"), Some("b"), None)
                .unwrap_err()
                .to_string(),
            "Use either --base or --since"
        );
        assert_eq!(
            resolve_diff_spec(None, None, None, None)
                .unwrap_err()
                .to_string(),
            "Missing comparison base"
        );
        assert_eq!(
            resolve_diff_spec(Some(&target), Some("b1"), None, None).unwrap(),
            DiffSpec {
                reference: "b1".into(),
                tree: DiffTreeSpec::Worktree,
            }
        );
        assert_eq!(
            resolve_diff_spec(None, None, Some("s1"), None).unwrap(),
            DiffSpec {
                reference: "s1".into(),
                tree: DiffTreeSpec::TrackedSnapshot,
            }
        );
        assert_eq!(
            resolve_diff_spec(Some(&target), None, None, None).unwrap(),
            DiffSpec {
                reference: "target-base".into(),
                tree: DiffTreeSpec::FromTarget("target-tree".into()),
            }
        );
        assert_eq!(
            resolve_diff_spec(Some(&target), Some("b1"), None, Some("t1")).unwrap(),
            DiffSpec {
                reference: "b1".into(),
                tree: DiffTreeSpec::Explicit("t1".into()),
            }
        );
    }

    #[test]
    fn comparisons_resolve_against_the_supplied_head() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        git(repo, &["commit", "--allow-empty", "-m", "root"])?;
        let root = head(repo).unwrap();
        git(repo, &["switch", "-c", "feature"])?;
        git(repo, &["commit", "--allow-empty", "-m", "feature-1"])?;
        let pinned = head(repo).unwrap();
        git(repo, &["commit", "--allow-empty", "-m", "feature-2"])?;
        git(repo, &["switch", "main"])?;
        git(repo, &["commit", "--allow-empty", "-m", "main-diverged"])?;
        git(repo, &["switch", "feature"])?;

        let branch_cmp = target_at_head(repo, "feature", Mode::Branch, Some(&pinned))?;
        assert_eq!(branch_cmp.base, root);
        assert_eq!(branch_cmp.tree, None);

        let uncommitted = target_at_head(repo, "feature", Mode::Uncommitted, Some(&pinned))?;
        assert_eq!(uncommitted.base, pinned);
        assert_eq!(uncommitted.tree, None);

        let last = target_at_head(repo, "feature", Mode::LastCommit, Some(&pinned))?;
        assert_eq!(last.base, root);
        assert_eq!(
            last.tree.as_deref(),
            Some(git(repo, &["rev-parse", &format!("{pinned}^{{tree}}")])?.trim())
        );
        assert_eq!(target(repo, "feature", Mode::LastCommit)?.base, pinned);
        Ok(())
    }

    #[test]
    fn numbers_rows_and_keeps_rename_metadata() {
        let patch = "diff --git a/old b/new\nrename from old\nrename to new\n@@ -3,2 +5,2 @@\n keep\n-old\n+\tnew\n";
        assert!(numbered(patch, &[]).ends_with(" 5 | keep\n-4 | old\n+6 |     new"));
        assert_eq!(
            serde_json::to_value(files(patch)).unwrap(),
            json!([{"path": "new", "from": "old", "code": "R", "add": 1, "del": 1}])
        );
        assert!(numbered(patch, &["**/new".into()]).is_empty());
    }

    #[test]
    fn parse_and_files_cover_all_statuses_b_slash_names_and_zero_count_diffs() {
        assert_eq!(serde_json::to_value(files("")).unwrap(), json!([]));

        let diff = "\
diff --git a/dir b/file.txt b/dir b/file.txt
index 111..222 100644
--- a/dir b/file.txt
+++ b/dir b/file.txt
@@ -1 +1 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
diff --git a/added.rs b/added.rs
new file mode 100644
--- /dev/null
+++ b/added.rs
@@ -0,0 +1,2 @@
+a
+b
diff --git a/deleted.rs b/deleted.rs
deleted file mode 100644
--- a/deleted.rs
+++ /dev/null
@@ -1 +0,0 @@
-gone
diff --git a/bin.dat b/bin.dat
Binary files a/bin.dat and b/bin.dat differ
diff --git a/mode.sh b/mode.sh
old mode 100644
new mode 100755
diff --git a/empty.txt b/empty.txt
new file mode 100644
diff --git a/old_name.rs b/new_name.rs
similarity index 100%
rename from old_name.rs
rename to new_name.rs
";
        assert_eq!(
            serde_json::to_value(files(diff)).unwrap(),
            json!([
                {"path": "dir b/file.txt", "code": "M", "add": 1, "del": 1},
                {"path": "added.rs", "code": "A", "add": 2, "del": 0},
                {"path": "deleted.rs", "code": "D", "add": 0, "del": 1},
                {"path": "bin.dat", "code": "M", "add": 0, "del": 0},
                {"path": "mode.sh", "code": "M", "add": 0, "del": 0},
                {"path": "empty.txt", "code": "A", "add": 0, "del": 0},
                {"path": "new_name.rs", "from": "old_name.rs", "code": "R", "add": 0, "del": 0},
            ])
        );
    }

    #[test]
    fn untab_and_numbered_handle_tab_stops_unicode_empty_lines_and_multi_hunks() {
        assert_eq!(untab("\tx"), "    x");
        assert_eq!(untab("a\tx"), "a   x");
        assert_eq!(untab("ab\tx"), "ab  x");
        assert_eq!(untab("abc\tx"), "abc x");
        assert_eq!(untab("abcd\tx"), "abcd    x");
        assert_eq!(untab("a\tb\tc"), "a   b   c");
        assert_eq!(untab("中\tx"), "中   x");
        assert_eq!(untab("😀\tx"), "😀  x");

        let patch = "\
diff --git a/f.rs b/f.rs
@@ -1 +1 @@
-a
\\ No newline at end of file
+b
@@ -10,3 +20,3 @@
-
+
 ctx
";
        assert_eq!(
            numbered(patch, &[]),
            "\
diff --git a/f.rs b/f.rs
@@ -1 +1 @@
-1 | a
\\ No newline at end of file
+1 | b
@@ -10,3 +20,3 @@
-10 |  
+20 |  
 21 | ctx"
        );
    }

    #[test]
    fn paths_and_exclusions_escape_regex_metacharacters_and_match_rename_to() {
        let diff = "\
diff --git a/foo.rs b/foo.rs
diff --git a/fooXrs b/fooXrs
diff --git a/a+b(c)^$|\\d.rs b/a+b(c)^$|\\d.rs
diff --git a/old.rs b/new.rs
rename from old.rs
rename to new.rs
";
        assert_eq!(
            paths(diff, &["foo.rs".into(), "new.rs".into()]),
            vec!["fooXrs", "a+b(c)^$|\\d.rs"]
        );
        assert_eq!(
            paths(diff, &["a+b(c)^$|\\d.rs".into()]),
            vec!["foo.rs", "fooXrs", "new.rs"]
        );
    }

    #[test]
    fn main_branch_respects_precedence_and_dangling_origin_head_fallback() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "topic"])?;
        git(repo, &["commit", "--allow-empty", "-m", "root"])?;
        let sha = head(repo).unwrap();

        assert_eq!(main_branch(repo), None);

        git(repo, &["update-ref", "refs/heads/master", &sha])?;
        assert_eq!(main_branch(repo).as_deref(), Some("master"));

        git(repo, &["update-ref", "refs/heads/main", &sha])?;
        assert_eq!(main_branch(repo).as_deref(), Some("main"));

        git(repo, &["update-ref", "refs/remotes/origin/master", &sha])?;
        assert_eq!(main_branch(repo).as_deref(), Some("origin/master"));

        git(repo, &["update-ref", "refs/remotes/origin/main", &sha])?;
        assert_eq!(main_branch(repo).as_deref(), Some("origin/main"));

        // Dangling origin/HEAD falls back to origin/main
        git(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/missing",
            ],
        )?;
        assert_eq!(main_branch(repo).as_deref(), Some("origin/main"));

        // Valid origin/HEAD wins over origin/main
        git(repo, &["update-ref", "refs/remotes/origin/trunk", &sha])?;
        git(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        )?;
        assert_eq!(main_branch(repo).as_deref(), Some("origin/trunk"));
        Ok(())
    }

    #[test]
    fn target_at_head_handles_unborn_detached_merge_body_parent_and_shallow() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;

        // Unborn repo
        assert_eq!(
            target_at_head(repo, "main", Mode::Uncommitted, None)
                .unwrap_err()
                .to_string(),
            "No commits yet."
        );

        // Root commit with "parent " in commit message body must NOT trigger shallow error
        git(
            repo,
            &[
                "commit",
                "--allow-empty",
                "-m",
                "root\n\nparent 0000000000000000000000000000000000000000",
            ],
        )?;
        let root = head(repo).unwrap();
        let last_root = target_at_head(repo, "main", Mode::LastCommit, Some(&root))?;
        assert_eq!(
            last_root.base,
            git(repo, &["hash-object", "-t", "tree", "/dev/null"])?.trim()
        );

        // Merge commit: LastCommit uses first parent (^1)
        git(repo, &["switch", "-c", "side"])?;
        git(repo, &["commit", "--allow-empty", "-m", "side"])?;
        git(repo, &["switch", "main"])?;
        git(repo, &["commit", "--allow-empty", "-m", "main-2"])?;
        let first_parent = head(repo).unwrap();
        git(repo, &["merge", "--no-ff", "side", "-m", "merge"])?;
        let merge_head = head(repo).unwrap();
        let merge_target = target_at_head(repo, "main", Mode::LastCommit, Some(&merge_head))?;
        assert_eq!(merge_target.base, first_parent);

        // Shallow clone missing ^1 (clone while HEAD is on merge_head with parents)
        let shallow_dir = tempfile::tempdir()?;
        let shallow = shallow_dir.path().to_str().unwrap();
        let url = format!("file://{repo}");
        git(shallow, &["clone", "--depth=1", &url, "."])?;
        let shallow_head = head(shallow).unwrap();
        assert_eq!(
            target_at_head(shallow, "main", Mode::LastCommit, Some(&shallow_head))
                .unwrap_err()
                .to_string(),
            "Fetch the last commit’s first parent to review it."
        );

        // Detached HEAD
        git(repo, &["checkout", "--detach", &root])?;
        assert_eq!(branch(repo)?, "HEAD");
        Ok(())
    }

    #[test]
    fn tracked_tree_untracked_selected_diff_and_render_diff() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;

        // tracked_tree in unborn repo with a staged file modified in working tree
        std::fs::write(dir.path().join("staged_unborn.txt"), "v1\n")?;
        git(repo, &["add", "staged_unborn.txt"])?;
        std::fs::write(dir.path().join("staged_unborn.txt"), "v2\n")?;
        let unborn_tree = tracked_tree(repo)?;
        assert_eq!(
            git(repo, &["show", &format!("{unborn_tree}:staged_unborn.txt")])?,
            "v2\n"
        );
        assert_eq!(git(repo, &["show", ":staged_unborn.txt"])?, "v1\n");
        git(repo, &["rm", "--cached", "-f", "staged_unborn.txt"])?;
        std::fs::remove_file(dir.path().join("staged_unborn.txt"))?;

        // render_diff --base + --since conflict
        assert_eq!(
            render_diff(repo, None, Some("HEAD"), Some("HEAD"), None, &[], &[])
                .unwrap_err()
                .to_string(),
            "Use either --base or --since"
        );

        // untracked with tracked, staged, untracked, and literal * / [a] pathspecs
        std::fs::write(dir.path().join("tracked.txt"), "t\n")?;
        git(repo, &["add", "tracked.txt"])?;
        git(repo, &["commit", "-m", "root"])?;
        std::fs::write(dir.path().join("staged.txt"), "s\n")?;
        git(repo, &["add", "staged.txt"])?;
        std::fs::write(dir.path().join("untracked.txt"), "u\n")?;
        std::fs::write(dir.path().join("star*file"), "x\n")?;
        std::fs::write(dir.path().join("[a]"), "y\n")?;
        let found = untracked(
            repo,
            &[
                "tracked.txt".into(),
                "staged.txt".into(),
                "untracked.txt".into(),
                "star*file".into(),
                "[a]".into(),
            ],
        )?;
        assert_eq!(
            found,
            HashSet::from([
                "untracked.txt".to_owned(),
                "star*file".to_owned(),
                "[a]".to_owned(),
            ])
        );

        // selected_diff selecting a rename by its `from` path
        git(repo, &["mv", "tracked.txt", "renamed.txt"])?;
        let base = head(repo).unwrap();
        let diff_out = selected_diff(repo, base, None, &[], &["tracked.txt".into()])?;
        assert!(diff_out.contains("rename from tracked.txt"));
        assert!(diff_out.contains("rename to renamed.txt"));

        // tracked_tree in linked worktree
        git(repo, &["reset", "--hard", "HEAD"])?;
        let wt_dir = tempfile::tempdir()?;
        let wt = wt_dir.path().join("wt");
        git(
            repo,
            &["worktree", "add", "-b", "wt-branch", wt.to_str().unwrap()],
        )?;
        std::fs::write(wt.join("tracked.txt"), "wt-edit\n")?;
        let wt_tree = tracked_tree(wt.to_str().unwrap())?;
        assert_eq!(
            git(
                wt.to_str().unwrap(),
                &["show", &format!("{wt_tree}:tracked.txt")]
            )?,
            "wt-edit\n"
        );
        Ok(())
    }

    #[test]
    fn diff_summary_matches_diff_with_summary_and_pinned_tracked_tree() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        std::fs::write(dir.path().join("keep.rs"), "fn a() {}\n")?;
        std::fs::write(dir.path().join("old.rs"), "fn rename_me() { 1 }\n")?;
        std::fs::write(dir.path().join("gone.rs"), "fn del() {}\n")?;
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-m", "root"])?;
        let base = head(repo).unwrap();

        // Mix unstaged edit, staged rename, deletion, and binary file.
        std::fs::write(dir.path().join("keep.rs"), "fn a() { 2 }\n")?;
        git(repo, &["mv", "old.rs", "new.rs"])?;
        std::fs::remove_file(dir.path().join("gone.rs"))?;
        std::fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02")?;
        git(repo, &["add", "bin.dat"])?;

        let raw_only = diff_summary(repo, &base, None)?;
        let (full_diff, with_patch) = diff_with_summary(repo, &base, None)?;
        let pinned_tree = tracked_tree(repo)?;
        let pinned_summary = diff_summary(repo, &base, Some(&pinned_tree))?;

        assert_eq!(raw_only, with_patch);
        assert_eq!(raw_only, pinned_summary);
        assert_eq!(raw_only.file_count, 4);
        assert_eq!(files(&full_diff).len(), 4);
        assert!(raw_only.paths.contains(&"new.rs".to_owned()));
        assert!(raw_only.paths.contains(&"keep.rs".to_owned()));
        Ok(())
    }

    #[test]
    fn diff_summary_matches_pinned_tree_under_autocrlf_and_gitattributes() -> Result<()> {
        // Case 1: core.autocrlf=true with unstaged CRLF file
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        git(repo, &["config", "core.autocrlf", "true"])?;
        std::fs::write(dir.path().join("notes.txt"), b"line1\r\nline2\r\n")?;
        git(repo, &["add", "notes.txt"])?;
        git(repo, &["commit", "-m", "root"])?;
        let base = head(repo).unwrap();

        std::fs::write(dir.path().join("notes.txt"), b"line1\r\nchanged\r\n")?;
        let unpinned = diff_summary(repo, &base, None)?;
        let (_, with_patch) = diff_with_summary(repo, &base, None)?;
        let pinned_tree = tracked_tree(repo)?;
        let pinned = diff_summary(repo, &base, Some(&pinned_tree))?;
        assert_eq!(unpinned, with_patch);
        assert_eq!(unpinned, pinned);

        // Case 2: nested .gitattributes with text eol=lf and custom clean filter
        let attr_dir = tempfile::tempdir()?;
        let attr_repo = attr_dir.path().to_str().unwrap();
        git(attr_repo, &["init", "-b", "main"])?;
        git(attr_repo, &["config", "filter.upper.clean", "tr a-z A-Z"])?;
        std::fs::create_dir_all(attr_dir.path().join("sub"))?;
        std::fs::write(
            attr_dir.path().join("sub/.gitattributes"),
            "*.txt text eol=lf\n*.filt filter=upper\n",
        )?;
        std::fs::write(attr_dir.path().join("sub/doc.txt"), b"a\r\nb\r\n")?;
        std::fs::write(attr_dir.path().join("sub/data.filt"), b"hello\n")?;
        git(attr_repo, &["add", "."])?;
        git(attr_repo, &["commit", "-m", "root"])?;
        let attr_base = head(attr_repo).unwrap();

        std::fs::write(attr_dir.path().join("sub/doc.txt"), b"a\r\nc\r\n")?;
        std::fs::write(attr_dir.path().join("sub/data.filt"), b"world\n")?;
        let attr_unpinned = diff_summary(attr_repo, &attr_base, None)?;
        let (_, attr_with_patch) = diff_with_summary(attr_repo, &attr_base, None)?;
        let attr_pinned_tree = tracked_tree(attr_repo)?;
        let attr_pinned = diff_summary(attr_repo, &attr_base, Some(&attr_pinned_tree))?;
        assert_eq!(attr_unpinned, attr_with_patch);
        assert_eq!(attr_unpinned, attr_pinned);
        Ok(())
    }

    #[test]
    fn untracked_files_lists_only_non_ignored_untracked_paths_and_clears_when_staged() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        std::fs::write(dir.path().join(".gitignore"), ".env\nignored/\n")?;
        std::fs::write(dir.path().join("tracked.rs"), "fn main() {}\n")?;
        git(repo, &["add", ".gitignore", "tracked.rs"])?;
        git(repo, &["commit", "-m", "root"])?;

        // Tracked edit, untracked source files, and ignored secrets.
        std::fs::write(dir.path().join("tracked.rs"), "fn main() { 1 }\n")?;
        std::fs::create_dir_all(dir.path().join("src/new_mod"))?;
        std::fs::write(dir.path().join("src/new_mod/lib.rs"), "pub fn f() {}\n")?;
        std::fs::write(dir.path().join("helper.rs"), "pub fn h() {}\n")?;
        std::fs::write(dir.path().join(".env"), "SECRET=1\n")?;
        std::fs::create_dir_all(dir.path().join("ignored"))?;
        std::fs::write(dir.path().join("ignored/token.txt"), "secret\n")?;

        assert_eq!(
            untracked_files(repo)?,
            vec!["helper.rs".to_owned(), "src/new_mod/lib.rs".to_owned()]
        );

        // Staging helper.rs removes it from untracked_files while keeping src/new_mod/lib.rs.
        git(repo, &["add", "helper.rs"])?;
        assert_eq!(
            untracked_files(repo)?,
            vec!["src/new_mod/lib.rs".to_owned()]
        );

        // Staging the remaining file clears untracked_files completely.
        git(repo, &["add", "src/new_mod/lib.rs"])?;
        assert!(untracked_files(repo)?.is_empty());

        // Paths with trailing spaces and embedded newlines survive intact.
        let weird_name = "trailing \nline.rs";
        std::fs::write(dir.path().join(weird_name), "pub fn w() {}\n")?;
        assert_eq!(untracked_files(repo)?, vec![weird_name.to_owned()]);
        std::fs::remove_file(dir.path().join(weird_name))?;

        // Non-UTF-8 Unix filenames stay distinct instead of collapsing via lossy decoding.
        // APFS on macOS rejects non-UTF-8 filenames at the VFS layer (EILSEQ).
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let fe = OsStr::from_bytes(b"new-\xfe.rs");
            let ff = OsStr::from_bytes(b"new-\xff.rs");
            std::fs::write(dir.path().join(fe), "a\n")?;
            std::fs::write(dir.path().join(ff), "b\n")?;
            let found = untracked_files(repo)?;
            assert_eq!(found, vec!["new-\\xfe.rs", "new-\\xff.rs"]);
        }
        Ok(())
    }

    #[test]
    fn git_quoted_paths_match_globs_consistently_across_summary_paths_files_and_numbered()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        let quoted_name = "say\"hi.rs";
        let plain_name = "plain.rs";
        let renamed_src = "from\"tab\t.rs";
        let non_ascii = "café.rs";
        std::fs::write(dir.path().join(quoted_name), "fn a() {}\n")?;
        std::fs::write(dir.path().join(plain_name), "fn p() {}\n")?;
        std::fs::write(dir.path().join(renamed_src), "fn r() {}\n")?;
        std::fs::write(dir.path().join(non_ascii), "fn c() {}\n")?;
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-m", "root"])?;
        let base = head(repo).unwrap();

        // Edit quoted file, edit non-ASCII file, and test mixed-quoting renames in both directions.
        std::fs::write(dir.path().join(quoted_name), "fn a() { 1 }\n")?;
        std::fs::write(dir.path().join(non_ascii), "fn c() { 2 }\n")?;
        let quoted_dst = "to\"dst.rs";
        let plain_dst = "unquoted.rs";
        git(repo, &["mv", plain_name, quoted_dst])?;
        git(repo, &["mv", renamed_src, plain_dst])?;

        let (patch, summary) = diff_with_summary(repo, &base, None)?;
        let mut expected = vec![
            non_ascii.to_owned(),
            quoted_name.to_owned(),
            quoted_dst.to_owned(),
            plain_dst.to_owned(),
        ];
        expected.sort();
        let mut got_summary = summary.paths.clone();
        got_summary.sort();
        let mut got_paths = paths(&patch, &[]);
        got_paths.sort();
        assert_eq!(got_summary, expected);
        assert_eq!(got_paths, expected);
        assert!(paths(&patch, &["*.rs".into()]).is_empty());
        assert!(numbered(&patch, &["*.rs".into()]).is_empty());

        // Verify quoted rename metadata decoding in file stats and exact destination glob exclusion.
        let stats = files(&patch);
        let to_quoted = stats.iter().find(|f| f.path == quoted_dst).unwrap();
        assert_eq!(to_quoted.from.as_deref(), Some(plain_name));
        let to_plain = stats.iter().find(|f| f.path == plain_dst).unwrap();
        assert_eq!(to_plain.from.as_deref(), Some(renamed_src));
        assert!(!paths(&patch, &[quoted_dst.into()]).contains(&quoted_dst.to_owned()));
        assert!(!numbered(&patch, &[quoted_dst.into()]).contains("to\\\"dst.rs"));

        // With core.quotePath=true, Git emits octal escapes for non-ASCII names and mixed quoting.
        let quoted_patch = GitCmd::new(repo)
            .args(["-c", "core.quotePath=true", "diff", "-M", &base, "--"])
            .stdout()?;
        assert!(
            quoted_patch.contains("\\303\\251"),
            "expected octal escape in {quoted_patch}"
        );
        let mut decoded_octal = paths(&quoted_patch, &[]);
        decoded_octal.sort();
        assert_eq!(decoded_octal, expected);
        assert!(paths(&quoted_patch, &[non_ascii.into()]).len() == 3);
        assert!(numbered(&quoted_patch, &["*.rs".into()]).is_empty());

        // Distinct non-UTF-8 tracked filenames stay distinct in diff_summary.
        // APFS on macOS rejects non-UTF-8 filenames at the VFS layer (EILSEQ).
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let fe = OsStr::from_bytes(b"trk-\xfe.rs");
            let ff = OsStr::from_bytes(b"trk-\xff.rs");
            std::fs::write(dir.path().join(fe), "1\n")?;
            std::fs::write(dir.path().join(ff), "2\n")?;
            git(repo, &["add", "."])?;
            let sum = diff_summary(repo, &base, None)?;
            assert!(sum.paths.contains(&"trk-\\xfe.rs".to_owned()));
            assert!(sum.paths.contains(&"trk-\\xff.rs".to_owned()));
        }
        Ok(())
    }
}
