use super::{Entry, Group, run_bytes};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

fn field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update(bytes.len().to_le_bytes());
    digest.update(bytes);
}

pub(crate) fn worktree_path(repo: &str, path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    let root = Path::new(repo);
    for ancestor in path
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        if root
            .join(ancestor)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink())
        {
            return None;
        }
    }
    Some(root.join(path))
}

fn worktree_digest(
    repo: &str,
    status: &str,
    ls_files_stage: &[u8],
    entries: &[Entry],
    count_untracked_lines: bool,
) -> Result<([u8; 32], usize)> {
    let mut digest = Sha256::new();
    field(&mut digest, status.as_bytes());
    field(&mut digest, ls_files_stage);
    let mut untracked_set = HashSet::new();
    if count_untracked_lines {
        for entry in entries {
            if entry.group == Group::Unstaged && entry.code == 'U' {
                untracked_set.insert(entry.path.as_str());
            }
        }
    }
    let paths: BTreeSet<_> = entries
        .iter()
        .filter(|entry| entry.group != Group::Staged)
        .flat_map(|entry| entry.from.iter().chain(std::iter::once(&entry.path)))
        .collect();
    let mut untracked_additions = 0usize;
    let mut buf = [0u8; 64 * 1024];
    for path in paths {
        field(&mut digest, path.as_bytes());
        let is_untracked = count_untracked_lines && untracked_set.contains(path.as_str());
        let Some(file) = worktree_path(repo, path.trim_end_matches('/')) else {
            digest.update(b"symlink ancestor");
            continue;
        };
        let meta = match file.symlink_metadata() {
            Ok(meta) => meta,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                digest.update(b"missing");
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Inspecting {}", file.display()));
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            digest.update(meta.permissions().mode().to_le_bytes());
        }
        if meta.is_symlink() {
            field(
                &mut digest,
                file.read_link()?.as_os_str().as_encoded_bytes(),
            );
            if is_untracked {
                untracked_additions += 1;
            }
        } else if meta.is_file() {
            let mut f = File::open(&file)?;
            let mut content = Sha256::new();
            let mut has_nul = false;
            let mut newlines = 0usize;
            let mut total_bytes = 0usize;
            let mut last_byte = 0u8;
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let chunk = &buf[..n];
                content.update(chunk);
                if is_untracked && !has_nul {
                    if chunk.contains(&0) {
                        has_nul = true;
                    } else {
                        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
                        last_byte = chunk[n - 1];
                        total_bytes += n;
                    }
                }
            }
            digest.update(content.finalize());
            if is_untracked && !has_nul && total_bytes > 0 {
                untracked_additions += newlines + usize::from(last_byte != b'\n');
            }
        } else if meta.is_dir() {
            // A gitlink's diff depends on its checked-out commit and dirty status.
            let diff = run_bytes(
                repo,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--ignore-submodules=none",
                    "--",
                    path,
                ],
            )?;
            field(&mut digest, &diff);
        }
    }
    Ok((digest.finalize().into(), untracked_additions))
}

/// Compute the deterministic working-tree + index + merge-state fingerprint,
/// extract any active merge commit message, and optionally count untracked line additions
/// in the same single pass over untracked files.
pub(crate) fn local_fingerprint_and_merge_message(
    repo: &str,
    git_dir: &str,
    status: &str,
    ls_files_stage: &[u8],
    entries: &[Entry],
    count_untracked_lines: bool,
) -> Result<([u8; 32], String, usize)> {
    let (base_fp, untracked_additions) =
        worktree_digest(repo, status, ls_files_stage, entries, count_untracked_lines)?;
    let mut digest = Sha256::new();
    digest.update(base_fp);
    let mut merge_message = String::new();
    let merge_head = Path::new(git_dir).join("MERGE_HEAD");
    if merge_head.try_exists()? {
        field(&mut digest, &fs::read(&merge_head)?);
        let msg = fs::read_to_string(Path::new(git_dir).join("MERGE_MSG")).unwrap_or_default();
        field(&mut digest, msg.as_bytes());
        merge_message = msg
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .into();
    }
    Ok((digest.finalize().into(), merge_message, untracked_additions))
}
