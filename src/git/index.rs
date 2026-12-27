use super::rev::direct_git_dirs;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const DIRC_MAGIC: &[u8; 4] = b"DIRC";
const ENTRY_FIXED_LEN: usize = 62;
const FLAG_EXTENDED: u16 = 0x4000;
const FLAG_NAME_LEN_MASK: u16 = 0x0FFF;
/// Stage (bits 12-13), assume-valid (bit 15), and extended marker (bit 14).
const FLAG_SEMANTIC_MASK: u16 = 0xF000;
const TRAILER_SHA1_LEN: usize = 20;

fn read_be_u16(bytes: &[u8], pos: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(pos..pos + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(slice))
}

fn read_be_u32(bytes: &[u8], pos: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(pos..pos + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

fn read_v4_varint(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let mut b = *bytes.get(*pos)?;
    *pos += 1;
    let mut val = usize::from(b & 0x7F);
    while (b & 0x80) != 0 {
        b = *bytes.get(*pos)?;
        *pos += 1;
        val = val.checked_add(1)?.checked_shl(7)? | usize::from(b & 0x7F);
    }
    Some(val)
}

fn has_unsupported_config(common_dir: &Path) -> bool {
    let Ok(cfg) = fs::read_to_string(common_dir.join("config")) else {
        return false;
    };
    for line in cfg.lines() {
        let trimmed = line.trim();
        if let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("objectformat")
            && !val.trim().eq_ignore_ascii_case("sha1")
        {
            return true;
        }
    }
    false
}

/// Validate the trailing extension blocks in a Git index and reject split/sparse indexes
/// whose entries are not fully self-contained in the main index file.
fn validate_extensions(bytes: &[u8], mut pos: usize) -> bool {
    if bytes.len() < TRAILER_SHA1_LEN || pos > bytes.len() - TRAILER_SHA1_LEN {
        return false;
    }
    let end = bytes.len() - TRAILER_SHA1_LEN;
    while pos < end {
        let Some(sig) = bytes.get(pos..pos + 4) else {
            return false;
        };
        let Some(ext_len) = read_be_u32(bytes, pos + 4) else {
            return false;
        };
        // Reject split index (`link`) and sparse directory index (`sdir`), where the
        // index file alone does not list every tracked path.
        if sig == b"link" || sig == b"sdir" {
            return false;
        }
        let Some(next) = pos
            .checked_add(8)
            .and_then(|p| p.checked_add(ext_len as usize))
        else {
            return false;
        };
        if next > end {
            return false;
        }
        pos = next;
    }
    pos == end
}

struct ParsedEntry<'a> {
    mode: u32,
    oid: &'a [u8],
    flags: u16,
    ext_flags: u16,
    path: &'a [u8],
}

/// Stream every entry of a DIRC v2/v3/v4 index in order, invoking `visit` on each.
/// Returns `None` if the file cannot be parsed or uses an unsupported extension.
fn visit_index_entries(bytes: &[u8], mut visit: impl FnMut(ParsedEntry<'_>)) -> Option<()> {
    if bytes.len() < 12 + TRAILER_SHA1_LEN || &bytes[..4] != DIRC_MAGIC {
        return None;
    }
    let version = read_be_u32(bytes, 4)?;
    if !matches!(version, 2..=4) {
        return None;
    }
    let count = read_be_u32(bytes, 8)? as usize;
    let payload_end = bytes.len() - TRAILER_SHA1_LEN;
    let mut pos = 12usize;
    let mut prev_path: Vec<u8> = Vec::new();

    for _ in 0..count {
        let entry_start = pos;
        if entry_start + ENTRY_FIXED_LEN > payload_end {
            return None;
        }
        let mode = read_be_u32(bytes, entry_start + 24)?;
        let oid = &bytes[entry_start + 40..entry_start + 60];
        let flags = read_be_u16(bytes, entry_start + 60)?;
        pos = entry_start + ENTRY_FIXED_LEN;
        let ext_flags = if (flags & FLAG_EXTENDED) != 0 {
            if version < 3 || pos + 2 > payload_end {
                return None;
            }
            let ef = read_be_u16(bytes, pos)?;
            pos += 2;
            ef
        } else {
            0
        };

        if version < 4 {
            let len_hint = usize::from(flags & FLAG_NAME_LEN_MASK);
            let nul_pos = if len_hint < usize::from(FLAG_NAME_LEN_MASK)
                && pos + len_hint < payload_end
                && bytes[pos + len_hint] == 0
            {
                pos + len_hint
            } else {
                let rel = bytes.get(pos..payload_end)?.iter().position(|&b| b == 0)?;
                pos + rel
            };
            let path = &bytes[pos..nul_pos];
            visit(ParsedEntry {
                mode,
                oid,
                flags,
                ext_flags,
                path,
            });
            let entry_len = (nul_pos - entry_start) + 1;
            pos = entry_start + ((entry_len + 7) & !7);
            if pos > payload_end {
                return None;
            }
        } else {
            let strip_len = read_v4_varint(bytes, &mut pos)?;
            if strip_len > prev_path.len() {
                return None;
            }
            let rel = bytes.get(pos..payload_end)?.iter().position(|&b| b == 0)?;
            let suffix = &bytes[pos..pos + rel];
            pos += rel + 1;
            let keep = prev_path.len() - strip_len;
            prev_path.truncate(keep);
            prev_path.extend_from_slice(suffix);
            visit(ParsedEntry {
                mode,
                oid,
                flags,
                ext_flags,
                path: &prev_path,
            });
        }
    }

    if !validate_extensions(bytes, pos) {
        return None;
    }
    Some(())
}

/// Fast direct check for which paths in `paths` are untracked (exist on disk as non-directories
/// and are not present in `.git/index`). Returns `None` when a fallback to `git ls-files` is needed.
pub(crate) fn untracked_direct(repo: &str, paths: &[String]) -> Option<HashSet<String>> {
    if std::env::var_os("GIT_INDEX_FILE").is_some() {
        return None;
    }
    if paths.is_empty() {
        return Some(HashSet::new());
    }
    let (git_dir, common_dir) = direct_git_dirs(repo)?;
    if has_unsupported_config(&common_dir) {
        return None;
    }

    // Collect candidate paths that exist on disk; fall back if any path is a directory
    // or non-canonical (absolute / contains `..`).
    let repo_path = Path::new(repo);
    let mut existing: HashSet<&[u8]> = HashSet::with_capacity(paths.len());
    for raw in paths {
        if raw.is_empty() || raw.starts_with('/') || raw.contains("..") {
            return None;
        }
        let full = repo_path.join(raw);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if meta.file_type().is_dir() {
            return None;
        }
        existing.insert(raw.as_bytes());
    }
    if existing.is_empty() {
        return Some(HashSet::new());
    }

    let index_path = git_dir.join("index");
    if !index_path.exists() {
        // An unborn repo with no index yet has no tracked paths.
        return Some(
            existing
                .into_iter()
                .filter_map(|b| std::str::from_utf8(b).ok().map(str::to_owned))
                .collect(),
        );
    }
    let bytes = fs::read(&index_path).ok()?;
    visit_index_entries(&bytes, |entry| {
        if !existing.is_empty() {
            existing.remove(entry.path);
        }
    })?;
    Some(
        existing
            .into_iter()
            .filter_map(|b| std::str::from_utf8(b).ok().map(str::to_owned))
            .collect(),
    )
}

/// Deterministic SHA-256 fingerprint of index stage entries (mode, OID, flags, extended flags,
/// and path), ignoring volatile stat-cache timestamps. Semantically equivalent to hashing
/// `git ls-files -v --stage -z` without spawning `git`.
pub(crate) fn stage_fingerprint_direct(git_dir: &Path) -> Option<[u8; 32]> {
    if std::env::var_os("GIT_INDEX_FILE").is_some() {
        return None;
    }
    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let p = Path::new(&raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            }
        })
        .unwrap_or_else(|| git_dir.to_path_buf());
    if has_unsupported_config(&common_dir) {
        return None;
    }

    let index_path = git_dir.join("index");
    let mut hasher = Sha256::new();
    hasher.update(b"bb-index-stage-v1\0");
    if !index_path.exists() {
        return Some(hasher.finalize().into());
    }
    let bytes = fs::read(&index_path).ok()?;
    visit_index_entries(&bytes, |entry| {
        hasher.update(entry.mode.to_le_bytes());
        hasher.update(entry.oid);
        hasher.update((entry.flags & FLAG_SEMANTIC_MASK).to_le_bytes());
        hasher.update(entry.ext_flags.to_le_bytes());
        hasher.update(entry.path.len().to_le_bytes());
        hasher.update(entry.path);
        hasher.update(b"\0");
    })?;
    Some(hasher.finalize().into())
}

/// Returns `true` when `index_path` uses Git's split-index extension (`link`) or cannot be
/// parsed directly as a self-contained v2-v4 index.
pub(crate) fn is_split_index(index_path: &Path) -> bool {
    let Ok(bytes) = fs::read(index_path) else {
        return false;
    };
    visit_index_entries(&bytes, |_| {}).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::exec::git;

    #[test]
    fn untracked_direct_matches_git_across_index_versions() -> anyhow::Result<()> {
        for version in ["2", "3", "4"] {
            let dir = tempfile::tempdir()?;
            let repo = dir.path().to_str().unwrap();
            git(repo, &["init", "-b", "main"])?;
            git(repo, &["update-index", "--index-version", version])?;

            fs::write(dir.path().join("tracked.txt"), "t\n")?;
            fs::create_dir_all(dir.path().join("nested/deep"))?;
            fs::write(dir.path().join("nested/deep/a.rs"), "a\n")?;
            fs::write(dir.path().join("nested/deep/b.rs"), "b\n")?;
            git(repo, &["add", "tracked.txt", "nested"])?;
            git(repo, &["commit", "-m", "init"])?;

            fs::write(dir.path().join("staged.txt"), "s\n")?;
            git(repo, &["add", "staged.txt"])?;
            fs::write(dir.path().join("untracked.txt"), "u\n")?;
            fs::write(dir.path().join("star*file"), "x\n")?;

            let paths = vec![
                "tracked.txt".into(),
                "nested/deep/a.rs".into(),
                "nested/deep/b.rs".into(),
                "staged.txt".into(),
                "untracked.txt".into(),
                "star*file".into(),
                "missing.txt".into(),
            ];
            let found = untracked_direct(repo, &paths)
                .unwrap_or_else(|| panic!("index v{version} should parse directly"));
            assert_eq!(
                found,
                HashSet::from(["untracked.txt".to_owned(), "star*file".to_owned()]),
                "index v{version}"
            );
        }
        Ok(())
    }

    #[test]
    fn stage_fingerprint_detects_blob_mode_and_assume_unchanged_changes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_str().unwrap();
        git(repo, &["init", "-b", "main"])?;
        let git_dir = dir.path().join(".git");

        let fp_empty = stage_fingerprint_direct(&git_dir).unwrap();
        fs::write(dir.path().join("a.txt"), "v1\n")?;
        git(repo, &["add", "a.txt"])?;
        let fp_v1 = stage_fingerprint_direct(&git_dir).unwrap();
        assert_ne!(fp_empty, fp_v1);

        fs::write(dir.path().join("a.txt"), "v2\n")?;
        git(repo, &["add", "a.txt"])?;
        let fp_v2 = stage_fingerprint_direct(&git_dir).unwrap();
        assert_ne!(fp_v1, fp_v2);

        git(repo, &["update-index", "--assume-unchanged", "a.txt"])?;
        let fp_assume = stage_fingerprint_direct(&git_dir).unwrap();
        assert_ne!(fp_v2, fp_assume);
        Ok(())
    }
}
