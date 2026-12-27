use super::list::{self, WorktreeInfo};
use super::{current_dir, resolve_repo, target};
use crate::error::{CodedError, ErrorCode};
use crate::git::{self, GitCmd};
use crate::host;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 2;
const MAX_CACHE_ENTRIES: usize = 512;
const SYNTHETIC_AUTHOR_NAME: &str = "bb";
const SYNTHETIC_AUTHOR_EMAIL: &str = "bb@localhost";
const SYNTHETIC_DATE: &str = "2026-01-01T00:00:00Z";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ConflictStatus {
    Conflict,
    Clean,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PathConflict {
    path: String,
    status: ConflictStatus,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct WorktreeSnapshotInfo {
    path: String,
    branch: Option<String>,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
    main: bool,
    current: bool,
    selected: bool,
    dirty: bool,
    excluded_untracked: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct WorktreeEndpoint {
    path: String,
    branch: Option<String>,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
    dirty: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ConflictPair {
    left: WorktreeEndpoint,
    right: WorktreeEndpoint,
    status: ConflictStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge_base: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    merge_bases: Vec<String>,
    paths: Vec<PathConflict>,
    cached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ConflictsSummary {
    worktrees: usize,
    pairs_compared: usize,
    overlapping_pairs: usize,
    conflict_pairs: usize,
    clean_overlap_pairs: usize,
    unknown_pairs: usize,
    excluded_untracked: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(super) struct WorktreeConflictsResult {
    repo: String,
    main: String,
    current: String,
    selected: String,
    worktrees: Vec<WorktreeSnapshotInfo>,
    pairs: Vec<ConflictPair>,
    summary: ConflictsSummary,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StatusSummary {
    has_tracked_changes: bool,
    has_unmerged: bool,
    excluded_untracked: Vec<Vec<u8>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ChangedPaths {
    paths: BTreeSet<Vec<u8>>,
    renamed_from_dirs: BTreeSet<Vec<u8>>,
    added_in_dirs: BTreeSet<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
enum MergeSimulationOutcome {
    Clean,
    Conflict(Vec<Vec<u8>>),
    Unknown(String),
}

#[derive(Debug, Clone)]
struct SnapshotState {
    head: String,
    tree: String,
    commit: String,
    dirty: bool,
}

#[derive(Debug)]
struct PreparedWorktree {
    info: WorktreeSnapshotInfo,
    snapshot: std::result::Result<SnapshotState, String>,
}

impl PreparedWorktree {
    fn endpoint(&self) -> WorktreeEndpoint {
        WorktreeEndpoint {
            path: self.info.path.clone(),
            branch: self.info.branch.clone(),
            label: self.info.label.clone(),
            head: self.info.head.clone(),
            tree: self.info.tree.clone(),
            dirty: self.info.dirty,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MergeConfigState {
    fingerprint: String,
    allow_cache: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CacheEntry {
    conflict: bool,
    conflicted_paths_hex: Vec<String>,
    last_used: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: BTreeMap<String, CacheEntry>,
}

impl Default for CacheFile {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

struct ConflictCache {
    path: Option<PathBuf>,
    data: CacheFile,
    pending: BTreeMap<String, CacheEntry>,
}

impl ConflictCache {
    fn load_for_repo(main_path: &str) -> Self {
        Self::load(cache_path(main_path))
    }

    fn read_file(path: &Path) -> CacheFile {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
            .filter(|file| file.version == CACHE_VERSION)
            .unwrap_or_default()
    }

    fn load(path: Option<PathBuf>) -> Self {
        let data = path
            .as_ref()
            .map(|p| Self::read_file(p))
            .unwrap_or_default();
        Self {
            path,
            data,
            pending: BTreeMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<(bool, Vec<Vec<u8>>)> {
        let entry = self.data.entries.get_mut(key)?;
        let paths: Option<Vec<Vec<u8>>> = entry
            .conflicted_paths_hex
            .iter()
            .map(|h| hex_decode(h))
            .collect();
        let paths = paths?;
        let now = now_unix_secs();
        if now > entry.last_used {
            entry.last_used = now;
            self.pending.insert(key.to_owned(), entry.clone());
        }
        Some((entry.conflict, paths))
    }

    fn insert(&mut self, key: String, conflict: bool, conflicted_paths: &[Vec<u8>]) {
        self.insert_at(key, conflict, conflicted_paths, now_unix_secs());
    }

    fn insert_at(
        &mut self,
        key: String,
        conflict: bool,
        conflicted_paths: &[Vec<u8>],
        last_used: u64,
    ) {
        let entry = CacheEntry {
            conflict,
            conflicted_paths_hex: conflicted_paths.iter().map(|p| hex_encode(p)).collect(),
            last_used,
        };
        self.data.entries.insert(key.clone(), entry.clone());
        self.pending.insert(key, entry);
        Self::prune_entries(&mut self.data.entries);
    }

    fn prune_entries(entries: &mut BTreeMap<String, CacheEntry>) {
        if entries.len() <= MAX_CACHE_ENTRIES {
            return;
        }
        let mut by_age: Vec<(u64, String)> = entries
            .iter()
            .map(|(k, v)| (v.last_used, k.clone()))
            .collect();
        by_age.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let drop_count = entries.len() - MAX_CACHE_ENTRIES;
        for (_, key) in by_age.into_iter().take(drop_count) {
            entries.remove(&key);
        }
    }

    fn save(&self) {
        if self.pending.is_empty() {
            return;
        }
        let Some(path) = &self.path else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if !parent.is_dir()
            && fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .is_err()
        {
            return;
        }
        let mut lock_os = path.as_os_str().to_os_string();
        lock_os.push(".lock");
        let lock_path = PathBuf::from(lock_os);
        let Ok(lock_file) = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        else {
            return;
        };
        let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
        if lock_file.lock().is_err() {
            return;
        }

        // Reload latest disk state under lock so concurrent checks merge cleanly.
        let mut merged = Self::read_file(path);
        for (key, entry) in &self.pending {
            match merged.entries.get(key) {
                Some(existing) if existing.last_used > entry.last_used => {}
                _ => {
                    merged.entries.insert(key.clone(), entry.clone());
                }
            }
        }
        Self::prune_entries(&mut merged.entries);

        let Ok(tmp) = tempfile::NamedTempFile::new_in(parent) else {
            return;
        };
        if serde_json::to_writer(&tmp, &merged).is_err() {
            return;
        }
        let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600));
        let _ = tmp.persist(path);
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn cache_path(main_path: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let canonical = fs::canonicalize(main_path)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| main_path.to_owned());
    let digest = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    Some(
        PathBuf::from(home)
            .join(".local/state/bb/worktree-conflicts")
            .join(format!("{digest}.json")),
    )
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for chunk in chunks {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Convert raw Git path bytes into a display/JSON string without collapsing distinct
/// non-UTF-8 byte sequences into U+FFFD. Valid UTF-8 paths are returned verbatim.
fn encode_path_bytes(bytes: &[u8]) -> String {
    if let Ok(valid) = std::str::from_utf8(bytes) {
        return valid.to_owned();
    }
    let mut out = String::with_capacity(bytes.len() + 8);
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                for ch in valid.chars() {
                    if ch == '\\' {
                        out.push_str("\\\\");
                    } else {
                        out.push(ch);
                    }
                }
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&rest[..valid_len]).unwrap();
                    for ch in valid.chars() {
                        if ch == '\\' {
                            out.push_str("\\\\");
                        } else {
                            out.push(ch);
                        }
                    }
                }
                let bad_len = err.error_len().unwrap_or(rest.len() - valid_len);
                for &b in &rest[valid_len..valid_len + bad_len] {
                    let _ = write!(out, "\\x{b:02x}");
                }
                rest = &rest[valid_len + bad_len..];
            }
        }
    }
    out
}

fn format_alternate_line(path: &Path) -> Vec<u8> {
    let raw = path.as_os_str().as_encoded_bytes();
    let needs_quote = raw.starts_with(b"\"")
        || raw.starts_with(b"#")
        || raw
            .iter()
            .any(|&b| matches!(b, b'\n' | b'\r' | b'\\' | b'"'));
    if !needs_quote {
        let mut line = Vec::with_capacity(raw.len() + 1);
        line.extend_from_slice(raw);
        line.push(b'\n');
        return line;
    }
    let mut line = Vec::with_capacity(raw.len() + 8);
    line.push(b'"');
    for &b in raw {
        match b {
            b'\\' => line.extend_from_slice(b"\\\\"),
            b'"' => line.extend_from_slice(b"\\\""),
            b'\n' => line.extend_from_slice(b"\\n"),
            b'\r' => line.extend_from_slice(b"\\r"),
            b'\t' => line.extend_from_slice(b"\\t"),
            _ => line.push(b),
        }
    }
    line.extend_from_slice(b"\"\n");
    line
}

struct ObjectSandbox {
    dir: tempfile::TempDir,
    temp_objects: PathBuf,
}

impl ObjectSandbox {
    fn new(main_path: &Path) -> Result<Self> {
        let real_objects = resolve_real_objects_dir(main_path)?;
        let dir = tempfile::Builder::new()
            .prefix("bb-conflicts-")
            .tempdir()
            .context("Failed to create temporary snapshot workspace")?;
        let temp_objects = dir.path().join("objects");
        let info_dir = temp_objects.join("info");
        fs::create_dir_all(&info_dir)?;
        // Reference the real object directory via info/alternates so repository paths
        // containing `:` work cleanly without hitting Unix PATH list separator limits.
        let mut alternates_file = fs::File::create(info_dir.join("alternates"))?;
        alternates_file.write_all(&format_alternate_line(&real_objects))?;

        Ok(Self { dir, temp_objects })
    }

    fn index_path(&self, slot: usize) -> PathBuf {
        self.dir.path().join(format!("index-{slot}"))
    }

    fn read_cmd(&self, cwd: impl AsRef<Path>) -> GitCmd {
        GitCmd::new(cwd)
            .no_optional_locks()
            .env("GIT_OBJECT_DIRECTORY", &self.temp_objects)
    }

    fn write_cmd(&self, cwd: impl AsRef<Path>) -> GitCmd {
        self.read_cmd(cwd).args(["-c", "gc.auto=0"])
    }
}

fn resolve_real_objects_dir(main_path: &Path) -> Result<PathBuf> {
    if let Some(explicit) = std::env::var_os("GIT_OBJECT_DIRECTORY").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        return Ok(if p.is_absolute() {
            p
        } else {
            main_path.join(p)
        });
    }
    if let Some(s) = main_path.to_str()
        && let Some((_, common_dir)) = git::direct_git_dirs(s)
    {
        let obj = common_dir.join("objects");
        if obj.is_dir() {
            return Ok(obj);
        }
    }
    git::git_path(main_path, "objects")
}

struct ParsedMergeConfig<'a> {
    relevant: Vec<(&'a [u8], &'a [u8])>,
    has_external_driver: bool,
    attributes_file: Option<String>,
}

fn parse_merge_config_z(bytes: &[u8]) -> ParsedMergeConfig<'_> {
    let mut relevant: Vec<(&[u8], &[u8])> = Vec::new();
    let mut has_external_driver = false;
    let mut attributes_file = None;

    for entry in bytes.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key, val) = match entry.iter().position(|&b| b == b'\n') {
            Some(pos) => (&entry[..pos], &entry[pos + 1..]),
            None => (entry, b"".as_slice()),
        };
        if key.starts_with(b"merge.") && key.ends_with(b".driver") && !val.is_empty() {
            has_external_driver = true;
        }
        if key == b"core.attributesfile" && !val.is_empty() {
            attributes_file = std::str::from_utf8(val).ok().map(str::to_owned);
        }
        let keep = key.starts_with(b"merge.")
            || matches!(
                key,
                b"diff.renames"
                    | b"diff.renamelimit"
                    | b"diff.algorithm"
                    | b"core.autocrlf"
                    | b"core.eol"
                    | b"core.safecrlf"
                    | b"core.attributesfile"
                    | b"core.ignorecase"
            );
        if keep {
            relevant.push((key, val));
        }
    }
    ParsedMergeConfig {
        relevant,
        has_external_driver,
        attributes_file,
    }
}

fn read_merge_config_state(main_path: &Path) -> MergeConfigState {
    let Ok(out) = GitCmd::new(main_path)
        .no_optional_locks()
        .args(["config", "--list", "-z"])
        .output()
    else {
        return MergeConfigState {
            fingerprint: String::new(),
            allow_cache: false,
        };
    };
    if !out.status.success() {
        return MergeConfigState {
            fingerprint: String::new(),
            allow_cache: false,
        };
    }

    let parsed = parse_merge_config_z(&out.stdout);
    let mut hasher = Sha256::new();
    hasher.update(b"bb-merge-cfg-v1\0");
    for (k, v) in parsed.relevant {
        hasher.update(k);
        hasher.update(b"=");
        hasher.update(v);
        hasher.update(b"\0");
    }
    if let Ok(info_attrs) = git::git_path(main_path, "info/attributes")
        && let Ok(bytes) = fs::read(info_attrs)
    {
        hasher.update(b"info/attributes\0");
        hasher.update(bytes);
        hasher.update(b"\0");
    }
    if let Some(raw_path) = parsed.attributes_file {
        let expanded = host::expand_home(&raw_path);
        let p = Path::new(&expanded);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            main_path.join(p)
        };
        if let Ok(bytes) = fs::read(resolved) {
            hasher.update(b"core.attributesfile\0");
            hasher.update(bytes);
            hasher.update(b"\0");
        }
    }
    let digest = format!("{:x}", hasher.finalize());
    MergeConfigState {
        fingerprint: digest[..16].to_owned(),
        allow_cache: !parsed.has_external_driver,
    }
}

fn is_born_oid(oid: Option<&str>) -> Option<&str> {
    let oid = oid?.trim();
    if git::is_hex_oid(oid) && !oid.bytes().all(|b| b == b'0') {
        Some(oid)
    } else {
        None
    }
}

fn worktree_label(branch: Option<&str>, born_head: Option<&str>) -> String {
    if let Some(branch) = branch.filter(|b| !b.is_empty()) {
        return branch.to_owned();
    }
    match born_head {
        Some(head) => format!("(detached {})", &head[..head.len().min(7)]),
        None => "(detached)".to_owned(),
    }
}

fn order_worktrees_selected_first(
    worktrees: Vec<WorktreeInfo>,
    selected_path: &str,
) -> Vec<WorktreeInfo> {
    let mut active: Vec<WorktreeInfo> = worktrees
        .into_iter()
        .filter(|wt| !wt.prunable && Path::new(&wt.path).exists())
        .collect();
    if let Some(pos) = active.iter().position(|wt| wt.path == selected_path)
        && pos != 0
    {
        let selected = active.remove(pos);
        active.insert(0, selected);
    }
    active
}

fn pair_indices_selected_first(len: usize) -> Vec<(usize, usize)> {
    let mut pairs = Vec::with_capacity(len.saturating_sub(1) * len / 2);
    for i in 0..len {
        for j in (i + 1)..len {
            pairs.push((i, j));
        }
    }
    pairs
}

fn parse_status_porcelain_z(bytes: &[u8]) -> StatusSummary {
    let mut summary = StatusSummary::default();
    let mut tokens = bytes.split(|&b| b == 0);
    while let Some(entry) = tokens.next() {
        if entry.len() < 3 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        if entry[2] != b' ' {
            continue;
        }
        let path_bytes = &entry[3..];
        if x == b'R' || x == b'C' {
            // Porcelain v1 -z emits the original path as the following NUL-terminated token.
            let _ = tokens.next();
        }
        if x == b'?' && y == b'?' {
            summary.excluded_untracked.push(path_bytes.to_vec());
        } else if x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D') {
            summary.has_unmerged = true;
        } else if x != b'!' || y != b'!' {
            summary.has_tracked_changes = true;
        }
    }
    summary.excluded_untracked.sort();
    summary.excluded_untracked.dedup();
    summary
}

fn parent_dir(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(pos) => &path[..pos],
        None => b"",
    }
}

fn insert_non_empty_ancestors(dir: &[u8], out: &mut BTreeSet<Vec<u8>>) {
    let mut cur = dir;
    while !cur.is_empty() {
        out.insert(cur.to_vec());
        cur = parent_dir(cur);
    }
}

fn parse_diff_tree_name_status_z(bytes: &[u8]) -> ChangedPaths {
    let mut changed = ChangedPaths::default();
    let mut tokens = bytes.split(|&b| b == 0);
    while let Some(status) = tokens.next() {
        if status.is_empty() {
            continue;
        }
        let kind = status[0];
        if kind == b'R' || kind == b'C' {
            let old_path = tokens.next().unwrap_or_default();
            let new_path = tokens.next().unwrap_or_default();
            if !old_path.is_empty() {
                changed.paths.insert(old_path.to_vec());
            }
            if !new_path.is_empty() {
                changed.paths.insert(new_path.to_vec());
                insert_non_empty_ancestors(parent_dir(new_path), &mut changed.added_in_dirs);
            }
            if kind == b'R' && !old_path.is_empty() && !new_path.is_empty() {
                let old_dir = parent_dir(old_path);
                let new_dir = parent_dir(new_path);
                if old_dir != new_dir {
                    insert_non_empty_ancestors(old_dir, &mut changed.renamed_from_dirs);
                }
            }
        } else if let Some(path) = tokens.next()
            && !path.is_empty()
        {
            changed.paths.insert(path.to_vec());
            if kind == b'A' {
                insert_non_empty_ancestors(parent_dir(path), &mut changed.added_in_dirs);
            }
        }
    }
    changed
}

fn has_prefix_collision(paths: &BTreeSet<Vec<u8>>, other: &BTreeSet<Vec<u8>>) -> bool {
    for path in paths {
        let mut dir = parent_dir(path);
        while !dir.is_empty() {
            if other.contains(dir) {
                return true;
            }
            dir = parent_dir(dir);
        }
    }
    false
}

fn analyze_overlap(left: &ChangedPaths, right: &ChangedPaths) -> (Vec<Vec<u8>>, bool) {
    let shared: Vec<Vec<u8>> = left.paths.intersection(&right.paths).cloned().collect();
    let needs_simulation = !shared.is_empty()
        || has_prefix_collision(&left.paths, &right.paths)
        || has_prefix_collision(&right.paths, &left.paths)
        || !left.renamed_from_dirs.is_disjoint(&right.added_in_dirs)
        || !right.renamed_from_dirs.is_disjoint(&left.added_in_dirs);
    (shared, needs_simulation)
}

fn parse_merge_tree_output(
    status_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> MergeSimulationOutcome {
    let stderr_text = String::from_utf8_lossy(stderr);
    let first_err_line = stderr_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");

    match status_code {
        Some(0) => {
            let first = stdout.split(|&b| b == 0).next().unwrap_or_default();
            let tree = std::str::from_utf8(first).unwrap_or("").trim();
            if git::is_hex_oid(tree) {
                MergeSimulationOutcome::Clean
            } else {
                MergeSimulationOutcome::Unknown(
                    "merge simulation returned unexpected output".to_owned(),
                )
            }
        }
        Some(1) => {
            let mut tokens = stdout.split(|&b| b == 0);
            let first = tokens.next().unwrap_or_default();
            let tree = std::str::from_utf8(first).unwrap_or("").trim();
            if !git::is_hex_oid(tree) {
                return MergeSimulationOutcome::Unknown(
                    "merge simulation returned unexpected output".to_owned(),
                );
            }
            let mut conflicts: BTreeSet<Vec<u8>> = BTreeSet::new();
            for token in tokens.by_ref() {
                if token.is_empty() {
                    break;
                }
                conflicts.insert(token.to_vec());
            }
            // Parse structured `-z --messages` records (`<n>\0<p1>\0..<pn>\0<type>\0<msg>\0`)
            // so structural conflicts (file/directory, directory renames) also include their
            // original paths alongside Git's relocated unmerged entry names.
            while let Some(count_tok) = tokens.next() {
                if count_tok.is_empty() {
                    break;
                }
                let Ok(count) = std::str::from_utf8(count_tok)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or(())
                else {
                    break;
                };
                if count == 0 {
                    break;
                }
                let mut record_paths = Vec::with_capacity(count);
                for _ in 0..count {
                    match tokens.next() {
                        Some(p) => record_paths.push(p),
                        None => break,
                    }
                }
                let Some(kind) = tokens.next() else {
                    break;
                };
                let _message = tokens.next();
                if kind.starts_with(b"CONFLICT") {
                    for p in record_paths {
                        if !p.is_empty() {
                            conflicts.insert(p.to_vec());
                        }
                    }
                }
            }
            if conflicts.is_empty() {
                MergeSimulationOutcome::Unknown(
                    "merge simulation reported conflicts without conflicted paths".to_owned(),
                )
            } else {
                MergeSimulationOutcome::Conflict(conflicts.into_iter().collect())
            }
        }
        Some(129) => MergeSimulationOutcome::Unknown(
            "unsupported merge simulation (requires git merge-tree --write-tree)".to_owned(),
        ),
        other => {
            let lower = stderr_text.to_ascii_lowercase();
            if lower.contains("unknown option") || lower.contains("usage: git merge-tree") {
                MergeSimulationOutcome::Unknown(
                    "unsupported merge simulation (requires git merge-tree --write-tree)"
                        .to_owned(),
                )
            } else if !first_err_line.is_empty() {
                MergeSimulationOutcome::Unknown(format!(
                    "merge simulation failed: {first_err_line}"
                ))
            } else if let Some(code) = other {
                MergeSimulationOutcome::Unknown(format!("merge simulation failed (exit {code})"))
            } else {
                MergeSimulationOutcome::Unknown("merge simulation terminated by signal".to_owned())
            }
        }
    }
}

fn build_path_conflicts(shared: &[Vec<u8>], conflicted: &[Vec<u8>]) -> Vec<PathConflict> {
    let conflicted_set: BTreeSet<&[u8]> = conflicted.iter().map(Vec::as_slice).collect();
    let mut all_paths: BTreeSet<&[u8]> = shared.iter().map(Vec::as_slice).collect();
    all_paths.extend(conflicted_set.iter().copied());

    let mut items: Vec<PathConflict> = all_paths
        .into_iter()
        .map(|path| PathConflict {
            path: encode_path_bytes(path),
            status: if conflicted_set.contains(path) {
                ConflictStatus::Conflict
            } else {
                ConflictStatus::Clean
            },
        })
        .collect();
    items.sort_by(|a, b| {
        let rank = |s| match s {
            ConflictStatus::Conflict => 0,
            ConflictStatus::Unknown => 1,
            ConflictStatus::Clean => 2,
        };
        rank(a.status)
            .cmp(&rank(b.status))
            .then_with(|| a.path.cmp(&b.path))
    });
    items
}

fn cache_key(
    merge_bases: &[String],
    left_head: &str,
    left_tree: &str,
    right_head: &str,
    right_tree: &str,
    config_fingerprint: &str,
) -> String {
    if merge_bases.len() == 1 {
        let (lo, hi) = if left_tree <= right_tree {
            (left_tree, right_tree)
        } else {
            (right_tree, left_tree)
        };
        format!("v2:{config_fingerprint}:{}:{lo}:{hi}", merge_bases[0])
    } else {
        let bases = merge_bases.join(",");
        let a = format!("{left_head}:{left_tree}");
        let b = format!("{right_head}:{right_tree}");
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        format!("v2:{config_fingerprint}:{bases}:{lo}:{hi}")
    }
}

fn read_worktree_status(wt_path: &Path) -> std::result::Result<StatusSummary, String> {
    let out = GitCmd::new(wt_path)
        .no_optional_locks()
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .map_err(|e| format!("failed to inspect worktree status: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            "git status failed".to_owned()
        } else {
            msg.to_owned()
        });
    }
    Ok(parse_status_porcelain_z(&out.stdout))
}

fn resolve_worktree_index_path(wt_path: &Path) -> std::result::Result<PathBuf, String> {
    if std::env::var_os("GIT_INDEX_FILE").is_none()
        && let Some(wt_str) = wt_path.to_str()
        && let Some((git_dir, _)) = git::direct_git_dirs(wt_str)
    {
        return Ok(git_dir.join("index"));
    }
    git::git_path(wt_path, "index").map_err(|e| format!("could not resolve index path: {e}"))
}

fn build_isolated_tracked_tree(
    wt_path: &Path,
    slot: usize,
    sandbox: &ObjectSandbox,
) -> std::result::Result<String, String> {
    let temp_index = sandbox.index_path(slot);
    let real_index = resolve_worktree_index_path(wt_path)?;
    git::tracked_tree_in(&real_index, &temp_index, || sandbox.write_cmd(wt_path))
        .map_err(|e| format!("{e:#}"))
}

fn create_synthetic_commit(
    wt_path: &Path,
    tree: &str,
    parent: &str,
    sandbox: &ObjectSandbox,
) -> std::result::Result<String, String> {
    let commit = sandbox
        .write_cmd(wt_path)
        .args([
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            tree,
            "-p",
            parent,
            "-m",
            "bb-worktree-snapshot",
        ])
        .env("GIT_AUTHOR_NAME", SYNTHETIC_AUTHOR_NAME)
        .env("GIT_AUTHOR_EMAIL", SYNTHETIC_AUTHOR_EMAIL)
        .env("GIT_AUTHOR_DATE", SYNTHETIC_DATE)
        .env("GIT_COMMITTER_NAME", SYNTHETIC_AUTHOR_NAME)
        .env("GIT_COMMITTER_EMAIL", SYNTHETIC_AUTHOR_EMAIL)
        .env("GIT_COMMITTER_DATE", SYNTHETIC_DATE)
        .trimmed()
        .map_err(|e| format!("failed to create synthetic snapshot commit: {e}"))?;
    if !git::is_hex_oid(&commit) {
        return Err("git commit-tree returned an invalid object ID".to_owned());
    }
    Ok(commit)
}

fn snapshot_worktree(
    wt: &WorktreeInfo,
    slot: usize,
    selected_path: &str,
    sandbox: &ObjectSandbox,
) -> PreparedWorktree {
    let wt_path = Path::new(&wt.path);
    let born_head = is_born_oid(wt.head.as_deref()).map(str::to_owned);
    let label = worktree_label(wt.branch.as_deref(), born_head.as_deref());
    let mut info = WorktreeSnapshotInfo {
        path: wt.path.clone(),
        branch: wt.branch.clone(),
        label: label.clone(),
        head: born_head.clone(),
        tree: None,
        main: wt.main,
        current: wt.current,
        selected: wt.path == selected_path,
        dirty: false,
        excluded_untracked: Vec::new(),
        error: None,
    };

    let status = match read_worktree_status(wt_path) {
        Ok(s) => s,
        Err(reason) => {
            info.error = Some(reason.clone());
            return PreparedWorktree {
                info,
                snapshot: Err(format!("could not inspect worktree '{label}': {reason}")),
            };
        }
    };
    info.excluded_untracked = status
        .excluded_untracked
        .iter()
        .map(|p| encode_path_bytes(p))
        .collect();

    let Some(head) = born_head else {
        let reason = format!("missing commit history for '{label}' (unborn HEAD)");
        info.error = Some(reason.clone());
        return PreparedWorktree {
            info,
            snapshot: Err(reason),
        };
    };

    if status.has_unmerged {
        let reason = format!("worktree '{label}' has unresolved index conflicts");
        info.error = Some(reason.clone());
        return PreparedWorktree {
            info,
            snapshot: Err(reason),
        };
    }

    let head_tree = match sandbox
        .read_cmd(wt_path)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{head}^{{tree}}"),
        ])
        .trimmed()
    {
        Ok(tree) if git::is_hex_oid(&tree) => tree,
        _ => {
            let reason = format!("missing commit tree for '{label}'");
            info.error = Some(reason.clone());
            return PreparedWorktree {
                info,
                snapshot: Err(reason),
            };
        }
    };

    let tree = if status.has_tracked_changes {
        match build_isolated_tracked_tree(wt_path, slot, sandbox) {
            Ok(t) => t,
            Err(reason) => {
                let msg = format!("could not snapshot worktree '{label}': {reason}");
                info.error = Some(msg.clone());
                return PreparedWorktree {
                    info,
                    snapshot: Err(msg),
                };
            }
        }
    } else {
        head_tree.clone()
    };
    info.tree = Some(tree.clone());

    if tree == head_tree {
        return PreparedWorktree {
            info,
            snapshot: Ok(SnapshotState {
                head: head.clone(),
                tree,
                commit: head,
                dirty: false,
            }),
        };
    }

    let commit = match create_synthetic_commit(wt_path, &tree, &head, sandbox) {
        Ok(c) => c,
        Err(reason) => {
            let msg = format!("could not snapshot worktree '{label}': {reason}");
            info.error = Some(msg.clone());
            return PreparedWorktree {
                info,
                snapshot: Err(msg),
            };
        }
    };

    info.dirty = true;
    PreparedWorktree {
        info,
        snapshot: Ok(SnapshotState {
            head,
            tree,
            commit,
            dirty: true,
        }),
    }
}

fn is_shallow_repo(main_path: &Path) -> bool {
    if let Some(s) = main_path.to_str()
        && let Some((_, common_dir)) = git::direct_git_dirs(s)
    {
        return common_dir.join("shallow").is_file();
    }
    git::git_path(main_path, "shallow").is_ok_and(|p| p.is_file())
}

fn parse_merge_base_output(
    status_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    shallow: bool,
) -> std::result::Result<Vec<String>, String> {
    let missing_base = || {
        if shallow {
            "missing merge base (shallow history)".to_owned()
        } else {
            "missing merge base (unrelated histories)".to_owned()
        }
    };
    let stderr_msg = String::from_utf8_lossy(stderr).trim().to_owned();
    match status_code {
        Some(0) => {
            let mut bases: Vec<String> = String::from_utf8_lossy(stdout)
                .lines()
                .map(str::trim)
                .filter(|line| git::is_hex_oid(line))
                .map(str::to_owned)
                .collect();
            bases.sort();
            bases.dedup();
            if bases.is_empty() {
                Err(missing_base())
            } else {
                Ok(bases)
            }
        }
        Some(1) if stderr_msg.is_empty() => Err(missing_base()),
        other => {
            if !stderr_msg.is_empty() {
                Err(format!("failed to resolve merge base: {stderr_msg}"))
            } else if let Some(code) = other {
                Err(format!("failed to resolve merge base (exit {code})"))
            } else {
                Err("failed to resolve merge base (terminated by signal)".to_owned())
            }
        }
    }
}

fn resolve_merge_bases(
    main_path: &Path,
    head_a: &str,
    head_b: &str,
    shallow: bool,
) -> std::result::Result<Vec<String>, String> {
    if head_a == head_b {
        return Ok(vec![head_a.to_owned()]);
    }
    let out = GitCmd::new(main_path)
        .no_optional_locks()
        .args(["merge-base", "--all", head_a, head_b])
        .output()
        .map_err(|e| format!("failed to resolve merge base: {e}"))?;
    parse_merge_base_output(out.status.code(), &out.stdout, &out.stderr, shallow)
}

fn changed_paths_since(
    main_path: &Path,
    base: &str,
    snap: &SnapshotState,
    sandbox: &ObjectSandbox,
    memo: &mut HashMap<(String, String), ChangedPaths>,
) -> std::result::Result<ChangedPaths, String> {
    if base == snap.head && !snap.dirty {
        return Ok(ChangedPaths::default());
    }
    let key = (base.to_owned(), snap.tree.clone());
    if let Some(cached) = memo.get(&key) {
        return Ok(cached.clone());
    }
    let out = sandbox
        .read_cmd(main_path)
        .args([
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-status",
            "-z",
            "-M",
            base,
            &snap.tree,
        ])
        .output()
        .map_err(|e| format!("failed to compare worktree paths: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            "missing history while computing changed paths".to_owned()
        } else {
            format!("missing history while computing changed paths: {msg}")
        });
    }
    let changed = parse_diff_tree_name_status_z(&out.stdout);
    memo.insert(key, changed.clone());
    Ok(changed)
}

fn simulate_merge(
    main_path: &Path,
    commit_a: &str,
    commit_b: &str,
    sandbox: &ObjectSandbox,
) -> MergeSimulationOutcome {
    let out = match sandbox
        .write_cmd(main_path)
        .args([
            "merge-tree",
            "--write-tree",
            "-z",
            "--name-only",
            "--messages",
            commit_a,
            commit_b,
        ])
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            return MergeSimulationOutcome::Unknown(format!("failed to run git merge-tree: {e}"));
        }
    };
    parse_merge_tree_output(out.status.code(), &out.stdout, &out.stderr)
}

fn resolve_target(cwd: &Path, raw: Option<&str>) -> Result<target::ResolvedTarget> {
    let Some(raw) = raw else {
        return target::resolve_strict(cwd, None);
    };
    let candidate = target::resolve_path(cwd, raw);
    if let Ok(repo) = resolve_repo(cwd) {
        let worktrees = list::list_worktrees(&repo)?;
        if let Some(wt) = target::match_by_path(&worktrees, &candidate) {
            return Ok(target::ResolvedTarget {
                repo,
                worktree: wt.clone(),
                worktrees,
            });
        }
        // Check a unique branch name in the current repo even when an ordinary subdirectory
        // shares the same name (e.g. a `docs/` directory alongside branch `docs`).
        if let Some(wt) = target::match_unique_branch(&worktrees, raw)? {
            return Ok(target::ResolvedTarget {
                repo,
                worktree: wt.clone(),
                worktrees,
            });
        }
        if candidate.exists() {
            let ext_repo = resolve_repo(&candidate)?;
            let ext_worktrees = list::list_worktrees(&ext_repo)?;
            if let Some(wt) = target::match_by_path(&ext_worktrees, &candidate) {
                return Ok(target::ResolvedTarget {
                    repo: ext_repo,
                    worktree: wt.clone(),
                    worktrees: ext_worktrees,
                });
            }
        }
        return Err(CodedError::err(
            ErrorCode::NotAWorktree,
            format!("Not a worktree of {}: {}", repo.main, candidate.display()),
        ));
    }
    target::resolve_strict(cwd, Some(raw))
}

fn unknown_pair(
    left: &PreparedWorktree,
    right: &PreparedWorktree,
    merge_bases: Vec<String>,
    shared: &[Vec<u8>],
    reason: String,
) -> ConflictPair {
    let merge_base = (merge_bases.len() == 1).then(|| merge_bases[0].clone());
    let paths = shared
        .iter()
        .map(|p| PathConflict {
            path: encode_path_bytes(p),
            status: ConflictStatus::Unknown,
        })
        .collect();
    ConflictPair {
        left: left.endpoint(),
        right: right.endpoint(),
        status: ConflictStatus::Unknown,
        merge_base,
        merge_bases,
        paths,
        cached: false,
        reason: Some(reason),
    }
}

pub(super) fn run(target_arg: Option<&str>) -> Result<WorktreeConflictsResult> {
    let cwd = current_dir()?;
    run_in_with_cache(&cwd, target_arg, None)
}

fn run_in_with_cache(
    cwd: &Path,
    target_arg: Option<&str>,
    cache_override: Option<PathBuf>,
) -> Result<WorktreeConflictsResult> {
    let resolved = resolve_target(cwd, target_arg)?;
    target::ensure_not_prunable(&resolved.worktree)?;

    let repo = resolved.repo;
    let selected_path = resolved.worktree.path.clone();
    let ordered = order_worktrees_selected_first(resolved.worktrees, &selected_path);
    let main_path = Path::new(&repo.main);
    let sandbox = ObjectSandbox::new(main_path)?;
    let shallow = is_shallow_repo(main_path);
    let merge_cfg = read_merge_config_state(main_path);

    let prepared: Vec<PreparedWorktree> = std::thread::scope(|scope| {
        let handles: Vec<_> = ordered
            .iter()
            .enumerate()
            .map(|(slot, wt)| {
                let selected = selected_path.as_str();
                let sb = &sandbox;
                scope.spawn(move || snapshot_worktree(wt, slot, selected, sb))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("worktree snapshot thread panicked"))
            .collect()
    });

    let mut cache = match cache_override {
        Some(path) => ConflictCache::load(Some(path)),
        None => ConflictCache::load_for_repo(&repo.main),
    };
    let mut diff_memo: HashMap<(String, String), ChangedPaths> = HashMap::new();
    let pair_indices = pair_indices_selected_first(prepared.len());
    let mut pairs = Vec::new();

    for (i, j) in &pair_indices {
        let left = &prepared[*i];
        let right = &prepared[*j];

        let (snap_l, snap_r) = match (&left.snapshot, &right.snapshot) {
            (Ok(l), Ok(r)) => (l, r),
            (Err(reason), _) | (_, Err(reason)) => {
                pairs.push(unknown_pair(left, right, vec![], &[], reason.clone()));
                continue;
            }
        };

        let merge_bases = match resolve_merge_bases(main_path, &snap_l.head, &snap_r.head, shallow)
        {
            Ok(bases) => bases,
            Err(reason) => {
                pairs.push(unknown_pair(left, right, vec![], &[], reason));
                continue;
            }
        };

        let mut left_changed = ChangedPaths::default();
        let mut right_changed = ChangedPaths::default();
        let mut diff_err: Option<String> = None;
        for base in &merge_bases {
            match changed_paths_since(main_path, base, snap_l, &sandbox, &mut diff_memo) {
                Ok(c) => {
                    left_changed.paths.extend(c.paths);
                    left_changed.renamed_from_dirs.extend(c.renamed_from_dirs);
                    left_changed.added_in_dirs.extend(c.added_in_dirs);
                }
                Err(e) => {
                    diff_err = Some(e);
                    break;
                }
            }
            match changed_paths_since(main_path, base, snap_r, &sandbox, &mut diff_memo) {
                Ok(c) => {
                    right_changed.paths.extend(c.paths);
                    right_changed.renamed_from_dirs.extend(c.renamed_from_dirs);
                    right_changed.added_in_dirs.extend(c.added_in_dirs);
                }
                Err(e) => {
                    diff_err = Some(e);
                    break;
                }
            }
        }
        if let Some(reason) = diff_err {
            pairs.push(unknown_pair(left, right, merge_bases, &[], reason));
            continue;
        }

        let (shared, needs_simulation) = analyze_overlap(&left_changed, &right_changed);
        if !needs_simulation {
            continue;
        }

        let key = cache_key(
            &merge_bases,
            &snap_l.head,
            &snap_l.tree,
            &snap_r.head,
            &snap_r.tree,
            &merge_cfg.fingerprint,
        );
        let merge_base = (merge_bases.len() == 1).then(|| merge_bases[0].clone());

        let outcome = if merge_cfg.allow_cache
            && let Some((has_conflict, conflicted_paths)) = cache.get(&key)
        {
            let status = if has_conflict {
                ConflictStatus::Conflict
            } else {
                ConflictStatus::Clean
            };
            Ok((status, conflicted_paths, true))
        } else {
            match simulate_merge(main_path, &snap_l.commit, &snap_r.commit, &sandbox) {
                MergeSimulationOutcome::Clean => {
                    if merge_cfg.allow_cache {
                        cache.insert(key, false, &[]);
                    }
                    Ok((ConflictStatus::Clean, vec![], false))
                }
                MergeSimulationOutcome::Conflict(conflicted_paths) => {
                    if merge_cfg.allow_cache {
                        cache.insert(key, true, &conflicted_paths);
                    }
                    Ok((ConflictStatus::Conflict, conflicted_paths, false))
                }
                MergeSimulationOutcome::Unknown(reason) => Err(reason),
            }
        };

        match outcome {
            Ok((ConflictStatus::Clean, _, _)) if shared.is_empty() => {}
            Ok((status, conflicted_paths, cached)) => {
                pairs.push(ConflictPair {
                    left: left.endpoint(),
                    right: right.endpoint(),
                    status,
                    merge_base,
                    merge_bases,
                    paths: build_path_conflicts(&shared, &conflicted_paths),
                    cached,
                    reason: None,
                });
            }
            Err(reason) => {
                pairs.push(unknown_pair(left, right, merge_bases, &shared, reason));
            }
        }
    }

    if merge_cfg.allow_cache {
        cache.save();
    }

    let conflict_pairs = pairs
        .iter()
        .filter(|p| p.status == ConflictStatus::Conflict)
        .count();
    let clean_overlap_pairs = pairs
        .iter()
        .filter(|p| p.status == ConflictStatus::Clean)
        .count();
    let unknown_pairs = pairs
        .iter()
        .filter(|p| p.status == ConflictStatus::Unknown)
        .count();

    let worktrees: Vec<WorktreeSnapshotInfo> = prepared.into_iter().map(|p| p.info).collect();
    let excluded_untracked = worktrees.iter().map(|w| w.excluded_untracked.len()).sum();
    let summary = ConflictsSummary {
        worktrees: worktrees.len(),
        pairs_compared: pair_indices.len(),
        overlapping_pairs: conflict_pairs + clean_overlap_pairs,
        conflict_pairs,
        clean_overlap_pairs,
        unknown_pairs,
        excluded_untracked,
    };

    Ok(WorktreeConflictsResult {
        repo: repo.repo,
        main: repo.main,
        current: repo.current,
        selected: selected_path,
        worktrees,
        pairs,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::super::git_stdout;
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parse_status_porcelain_z_extracts_untracked_tracked_renames_and_unmerged() {
        let raw = concat!(
            " M tracked.rs\0",
            "R  new name.rs\0old name.rs\0",
            "?? untracked a.txt\0",
            "?? dir/untracked b.txt\0",
            "!! ignored.log\0",
        );
        let st = parse_status_porcelain_z(raw.as_bytes());
        assert!(st.has_tracked_changes);
        assert!(!st.has_unmerged);
        assert_eq!(
            st.excluded_untracked,
            vec![b"dir/untracked b.txt".to_vec(), b"untracked a.txt".to_vec()]
        );

        // Rename whose old path begins with `?? ` must be consumed as the rename origin,
        // not misparsed as an untracked file.
        let rename_old_q = b"R  new.rs\0?? old.rs\0";
        let st_ren = parse_status_porcelain_z(rename_old_q);
        assert!(st_ren.has_tracked_changes);
        assert!(!st_ren.has_unmerged);
        assert!(st_ren.excluded_untracked.is_empty());

        let clean_with_untracked = b"?? only_new.txt\0";
        let st2 = parse_status_porcelain_z(clean_with_untracked);
        assert!(!st2.has_tracked_changes);
        assert!(!st2.has_unmerged);
        assert_eq!(st2.excluded_untracked, vec![b"only_new.txt".to_vec()]);

        let unmerged = b"UU conflict.rs\0";
        let st3 = parse_status_porcelain_z(unmerged);
        assert!(st3.has_unmerged);
    }

    #[test]
    fn parse_diff_tree_name_status_z_tracks_renames_directory_moves_and_non_utf8_bytes() {
        let raw = b"M\0src/a.rs\0R100\0old/file.rs\0new/file.rs\0A\0old/added.rs\0D\0src/c.rs\0";
        let changed = parse_diff_tree_name_status_z(raw);
        assert_eq!(
            changed.paths,
            BTreeSet::from([
                b"new/file.rs".to_vec(),
                b"old/added.rs".to_vec(),
                b"old/file.rs".to_vec(),
                b"src/a.rs".to_vec(),
                b"src/c.rs".to_vec(),
            ])
        );
        assert!(changed.renamed_from_dirs.contains(b"old".as_slice()));
        assert!(changed.added_in_dirs.contains(b"old".as_slice()));
        assert!(changed.added_in_dirs.contains(b"new".as_slice()));

        // Distinct non-UTF-8 paths must NOT collide as overlapping paths.
        let left = parse_diff_tree_name_status_z(b"M\0file\x80.txt\0");
        let right = parse_diff_tree_name_status_z(b"M\0file\x81.txt\0");
        let (shared, needs_sim) = analyze_overlap(&left, &right);
        assert!(shared.is_empty());
        assert!(!needs_sim);
        assert_ne!(
            encode_path_bytes(b"file\x80.txt"),
            encode_path_bytes(b"file\x81.txt")
        );
    }

    #[test]
    fn analyze_overlap_detects_exact_file_directory_and_directory_rename_candidates() {
        let left = parse_diff_tree_name_status_z(b"A\0pkg\0");
        let right = parse_diff_tree_name_status_z(b"A\0pkg/mod.rs\0");
        let (shared, needs_sim) = analyze_overlap(&left, &right);
        assert!(shared.is_empty());
        assert!(needs_sim);

        let dr_left = parse_diff_tree_name_status_z(b"R100\0old/a.txt\0new/a.txt\0");
        let dr_right = parse_diff_tree_name_status_z(b"A\0old/b.txt\0");
        let (dr_shared, dr_needs_sim) = analyze_overlap(&dr_left, &dr_right);
        assert!(dr_shared.is_empty());
        assert!(dr_needs_sim);

        let disjoint_left = parse_diff_tree_name_status_z(b"M\0a.txt\0");
        let disjoint_right = parse_diff_tree_name_status_z(b"M\0b.txt\0");
        let (d_shared, d_needs_sim) = analyze_overlap(&disjoint_left, &disjoint_right);
        assert!(d_shared.is_empty());
        assert!(!d_needs_sim);
    }

    #[test]
    fn parse_merge_tree_output_handles_clean_conflict_messages_and_unsupported() {
        let oid = "1111111111111111111111111111111111111111";
        assert_eq!(
            parse_merge_tree_output(Some(0), format!("{oid}\0").as_bytes(), b""),
            MergeSimulationOutcome::Clean
        );

        let conflict_out = format!(
            "{oid}\0pkg~abc\0\01\0ok.rs\0Auto-merging\0Auto-merging ok.rs\n\02\0pkg~abc\0pkg\0CONFLICT (file/directory)\0CONFLICT (file/directory): directory in the way\n\0"
        );
        assert_eq!(
            parse_merge_tree_output(Some(1), conflict_out.as_bytes(), b""),
            MergeSimulationOutcome::Conflict(vec![b"pkg".to_vec(), b"pkg~abc".to_vec()])
        );

        assert!(matches!(
            parse_merge_tree_output(
                Some(129),
                b"",
                b"error: unknown option `write-tree'\nusage: git merge-tree\n"
            ),
            MergeSimulationOutcome::Unknown(msg) if msg.contains("unsupported merge simulation")
        ));

        assert!(matches!(
            parse_merge_tree_output(Some(128), b"", b"fatal: missing object\n"),
            MergeSimulationOutcome::Unknown(msg) if msg.contains("missing object")
        ));

        assert!(matches!(
            parse_merge_tree_output(Some(1), format!("{oid}\0").as_bytes(), b""),
            MergeSimulationOutcome::Unknown(msg) if msg.contains("without conflicted paths")
        ));
    }

    #[test]
    fn parse_merge_base_output_distinguishes_missing_base_from_git_errors() {
        assert_eq!(
            parse_merge_base_output(Some(1), b"", b"", false).unwrap_err(),
            "missing merge base (unrelated histories)"
        );
        assert_eq!(
            parse_merge_base_output(Some(1), b"", b"", true).unwrap_err(),
            "missing merge base (shallow history)"
        );
        let err =
            parse_merge_base_output(Some(128), b"", b"fatal: bad object abc\n", false).unwrap_err();
        assert!(err.contains("fatal: bad object abc"), "got {err}");
        assert!(!err.contains("unrelated"));
    }

    #[test]
    fn build_path_conflicts_sorts_conflicts_before_lexically_earlier_clean_paths() {
        let paths = build_path_conflicts(
            &[b"a_clean.ts".to_vec(), b"z_conflict.ts".to_vec()],
            &[b"z_conflict.ts".to_vec()],
        );
        assert_eq!(
            paths,
            vec![
                PathConflict {
                    path: "z_conflict.ts".into(),
                    status: ConflictStatus::Conflict,
                },
                PathConflict {
                    path: "a_clean.ts".into(),
                    status: ConflictStatus::Clean,
                },
            ]
        );
    }

    #[test]
    fn order_worktrees_separates_prunable_and_missing_filters_and_prioritizes_selected() {
        let mk = |path: &str, branch: &str, prunable: bool| WorktreeInfo {
            path: path.to_owned(),
            branch: Some(branch.to_owned()),
            head: Some("1".repeat(40)),
            main: branch == "main",
            current: false,
            locked: false,
            prunable,
        };
        let tmp = tempdir().unwrap();
        let p_main = tmp.path().join("main");
        let p_a = tmp.path().join("a");
        let p_b = tmp.path().join("b");
        let p_existing_prunable = tmp.path().join("existing-prunable");
        let p_missing_nonprunable = tmp.path().join("missing-nonprunable");
        fs::create_dir(&p_main).unwrap();
        fs::create_dir(&p_a).unwrap();
        fs::create_dir(&p_b).unwrap();
        fs::create_dir(&p_existing_prunable).unwrap();

        let ordered = order_worktrees_selected_first(
            vec![
                mk(p_main.to_str().unwrap(), "main", false),
                mk(p_a.to_str().unwrap(), "a", false),
                mk(p_b.to_str().unwrap(), "b", false),
                mk(p_existing_prunable.to_str().unwrap(), "prunable-dir", true),
                mk(
                    p_missing_nonprunable.to_str().unwrap(),
                    "missing-dir",
                    false,
                ),
            ],
            p_b.to_str().unwrap(),
        );
        let branches: Vec<_> = ordered
            .iter()
            .map(|w| w.branch.as_deref().unwrap())
            .collect();
        assert_eq!(branches, vec!["b", "main", "a"]);
        assert_eq!(pair_indices_selected_first(3), vec![(0, 1), (0, 2), (1, 2)]);
    }

    #[test]
    fn cache_prunes_oldest_validates_version_merges_concurrent_writes_and_persists_hit_recency() {
        let k1 = cache_key(&["base".into()], "ha", "ta", "hb", "tb", "cfg1");
        let k2 = cache_key(&["base".into()], "hb", "tb", "ha", "ta", "cfg1");
        assert_eq!(k1, k2);
        assert_ne!(
            k1,
            cache_key(&["other".into()], "ha", "ta", "hb", "tb", "cfg1")
        );
        assert_ne!(
            k1,
            cache_key(&["base".into()], "ha", "ta", "hb", "tb", "cfg2")
        );

        let dir = tempdir().unwrap();
        let file = dir.path().join("cache.json");

        // Incompatible version is ignored as a cache miss.
        fs::write(
            &file,
            format!(
                r#"{{"version":999,"entries":{{"{k1}":{{"conflict":true,"conflicted_paths_hex":[],"last_used":1}}}}}}"#
            ),
        )
        .unwrap();
        let mut stale_ver = ConflictCache::load(Some(file.clone()));
        assert!(stale_ver.get(&k1).is_none());

        // Pruning at MAX_CACHE_ENTRIES + 1 evicts the oldest entry, while a hit renews recency.
        let mut cache = ConflictCache::load(Some(file.clone()));
        for i in 0..MAX_CACHE_ENTRIES {
            cache.insert_at(format!("k-{i}"), false, &[], 100 + i as u64);
        }
        cache.save();

        // Hit k-0 (oldest at ts=100) so its recency advances to now and persists on save.
        let mut reader = ConflictCache::load(Some(file.clone()));
        assert_eq!(reader.get("k-0"), Some((false, vec![])));
        reader.save();

        // Now add entry 513: k-1 (ts=101) should be evicted, while k-0 survives.
        let mut writer = ConflictCache::load(Some(file.clone()));
        writer.insert_at("k-new".into(), true, &[b"a.rs".to_vec()], now_unix_secs());
        writer.save();

        let mut check = ConflictCache::load(Some(file.clone()));
        assert!(check.get("k-0").is_some(), "recently hit k-0 must survive");
        assert!(
            check.get("k-1").is_none(),
            "oldest unhit k-1 must be evicted"
        );
        assert_eq!(check.get("k-new"), Some((true, vec![b"a.rs".to_vec()])));

        // Concurrent writers merging disjoint keys preserve both entries.
        let concurrent_file = dir.path().join("concurrent.json");
        let mut c_a = ConflictCache::load(Some(concurrent_file.clone()));
        let mut c_b = ConflictCache::load(Some(concurrent_file.clone()));
        c_a.insert("only-a".into(), false, &[]);
        c_b.insert("only-b".into(), true, &[b"x.txt".to_vec()]);
        c_a.save();
        c_b.save();
        let mut merged = ConflictCache::load(Some(concurrent_file));
        assert_eq!(merged.get("only-a"), Some((false, vec![])));
        assert_eq!(merged.get("only-b"), Some((true, vec![b"x.txt".to_vec()])));
    }

    #[test]
    fn acceptance_scenario_clean_then_conflict_preserves_indexes_and_real_object_store() {
        let tmp = tempdir().unwrap();
        let main_dir = tmp.path().join("client:demo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);
        fs::write(
            main_dir.join("shared.txt"),
            "line 1\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();
        git_stdout(&main_dir, &["add", "shared.txt"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "add shared.txt"]).unwrap();

        let wt_a = tmp.path().join("wt-a");
        let wt_b = tmp.path().join("wt-b");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        )
        .unwrap();
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        )
        .unwrap();

        // Enable split-index in wt_a to verify snapshots leave no new sharedindex.* files.
        git_stdout(&wt_a, &["config", "core.splitIndex", "true"]).unwrap();
        git_stdout(&wt_a, &["update-index", "--split-index"]).unwrap();
        let wt_a_git_dir = git::git_path(&wt_a, ".").unwrap();
        let wt_a_git_entries_before: BTreeSet<_> = fs::read_dir(&wt_a_git_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();

        let idx_a_path = resolve_worktree_index_path(&wt_a).unwrap();
        let idx_b_path = resolve_worktree_index_path(&wt_b).unwrap();
        let idx_a_before = fs::read(&idx_a_path).unwrap();
        let idx_b_before = fs::read(&idx_b_path).unwrap();
        let objects_before = git_stdout(
            &main_dir,
            &["cat-file", "--batch-all-objects", "--batch-check"],
        )
        .unwrap();

        let cache_file = tmp.path().join("conflicts-cache.json");

        // Step 1: edit different lines in wt_a and wt_b (uncommitted tracked edits)
        fs::write(
            wt_a.join("shared.txt"),
            "LINE 1 A unique-blob-1\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();
        fs::write(
            wt_b.join("shared.txt"),
            "line 1\nline 2\nline 3\nline 4\nLINE 5 B unique-blob-2\n",
        )
        .unwrap();

        let clean_res = run_in_with_cache(&wt_a, None, Some(cache_file.clone())).unwrap();
        assert_eq!(clean_res.summary.conflict_pairs, 0);
        assert_eq!(clean_res.summary.clean_overlap_pairs, 1);
        assert_eq!(clean_res.pairs.len(), 1);
        assert_eq!(clean_res.pairs[0].status, ConflictStatus::Clean);
        assert!(!clean_res.pairs[0].cached);
        assert_eq!(
            clean_res.pairs[0].paths,
            vec![PathConflict {
                path: "shared.txt".into(),
                status: ConflictStatus::Clean,
            }]
        );
        assert_eq!(fs::read(&idx_a_path).unwrap(), idx_a_before);
        assert_eq!(fs::read(&idx_b_path).unwrap(), idx_b_before);
        assert_eq!(
            git_stdout(
                &main_dir,
                &["cat-file", "--batch-all-objects", "--batch-check"]
            )
            .unwrap(),
            objects_before
        );

        // Repeat with unchanged snapshots -> served from cache
        let cached_clean = run_in_with_cache(&wt_a, None, Some(cache_file.clone())).unwrap();
        assert_eq!(cached_clean.pairs[0].status, ConflictStatus::Clean);
        assert!(cached_clean.pairs[0].cached);

        // Step 2: edit the same line differently -> snapshot changes -> cache miss -> conflict
        fs::write(
            wt_b.join("shared.txt"),
            "LINE 1 B unique-blob-3\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();

        let conflict_res = run_in_with_cache(&wt_a, None, Some(cache_file.clone())).unwrap();
        assert_eq!(conflict_res.summary.conflict_pairs, 1);
        assert_eq!(conflict_res.pairs.len(), 1);
        assert_eq!(conflict_res.pairs[0].status, ConflictStatus::Conflict);
        assert!(!conflict_res.pairs[0].cached);
        assert_eq!(
            conflict_res.pairs[0].paths,
            vec![PathConflict {
                path: "shared.txt".into(),
                status: ConflictStatus::Conflict,
            }]
        );
        assert_eq!(fs::read(&idx_a_path).unwrap(), idx_a_before);
        assert_eq!(fs::read(&idx_b_path).unwrap(), idx_b_before);
        assert_eq!(
            git_stdout(
                &main_dir,
                &["cat-file", "--batch-all-objects", "--batch-check"]
            )
            .unwrap(),
            objects_before
        );
        let wt_a_git_entries_after: BTreeSet<_> = fs::read_dir(&wt_a_git_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert_eq!(wt_a_git_entries_after, wt_a_git_entries_before);

        // Repeat conflict run -> cached with identical paths
        let cached_conflict = run_in_with_cache(&wt_a, None, Some(cache_file)).unwrap();
        assert_eq!(cached_conflict.pairs[0].status, ConflictStatus::Conflict);
        assert!(cached_conflict.pairs[0].cached);
        assert_eq!(cached_conflict.pairs[0].paths, conflict_res.pairs[0].paths);
    }

    #[test]
    fn detects_clean_branch_conflicts_file_dir_conflicts_and_directory_rename_conflicts() {
        let tmp = tempdir().unwrap();
        let main_dir = tmp.path().join("repo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);
        fs::create_dir(main_dir.join("old")).unwrap();
        fs::write(main_dir.join("old/a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(main_dir.join("shared.txt"), "orig\n").unwrap();
        git_stdout(&main_dir, &["add", "."]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "base"]).unwrap();
        let base_oid = git_stdout(&main_dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();

        // 1. Clean divergent committed branches + file/directory conflict + directory rename.
        let wt_a = tmp.path().join("wt-a");
        let wt_b = tmp.path().join("wt-b");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        )
        .unwrap();
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        )
        .unwrap();

        // Clean committed edits on both branches (not dirty!)
        fs::write(wt_a.join("shared.txt"), "from-a\n").unwrap();
        fs::write(wt_a.join("pkg"), "file pkg\n").unwrap();
        git_stdout(&wt_a, &["add", "shared.txt", "pkg"]).unwrap();
        git_stdout(&wt_a, &["commit", "-m", "a commits"]).unwrap();
        let head_a = git_stdout(&wt_a, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();

        fs::write(wt_b.join("shared.txt"), "from-b\n").unwrap();
        fs::create_dir(wt_b.join("pkg")).unwrap();
        fs::write(wt_b.join("pkg/mod.rs"), "pub fn x() {}\n").unwrap();
        git_stdout(&wt_b, &["add", "shared.txt", "pkg/mod.rs"]).unwrap();
        git_stdout(&wt_b, &["commit", "-m", "b commits"]).unwrap();
        let head_b = git_stdout(&wt_b, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();

        let cache_file = tmp.path().join("cache.json");
        let res = run_in_with_cache(&wt_a, None, Some(cache_file)).unwrap();
        let ab = res
            .pairs
            .iter()
            .find(|p| {
                p.left.branch.as_deref() == Some("feat/a")
                    && p.right.branch.as_deref() == Some("feat/b")
            })
            .unwrap();
        assert!(!ab.left.dirty);
        assert!(!ab.right.dirty);
        assert_eq!(ab.left.head.as_deref(), Some(head_a.as_str()));
        assert_eq!(ab.right.head.as_deref(), Some(head_b.as_str()));
        assert_eq!(ab.merge_base.as_deref(), Some(base_oid.as_str()));
        assert_eq!(ab.status, ConflictStatus::Conflict);
        // Must report shared.txt, original `pkg`, AND Git's relocated `pkg~...` as conflict
        assert!(
            ab.paths
                .iter()
                .any(|p| p.path == "shared.txt" && p.status == ConflictStatus::Conflict)
        );
        assert!(
            ab.paths
                .iter()
                .any(|p| p.path == "pkg" && p.status == ConflictStatus::Conflict)
        );
        assert!(
            ab.paths
                .iter()
                .any(|p| p.path.starts_with("pkg~") && p.status == ConflictStatus::Conflict)
        );

        // 2. Disjoint directory rename conflict (`old/a.txt -> new/a.txt` vs add `old/b.txt`)
        let dr_root = tmp.path().join("dr-repo");
        fs::create_dir(&dr_root).unwrap();
        init_git_repo(&dr_root);
        fs::create_dir(dr_root.join("old")).unwrap();
        fs::write(dr_root.join("old/a.txt"), "line 1\nline 2\nline 3\n").unwrap();
        git_stdout(&dr_root, &["add", "."]).unwrap();
        git_stdout(&dr_root, &["commit", "-m", "base"]).unwrap();

        let dr_a = tmp.path().join("dr-a");
        let dr_b = tmp.path().join("dr-b");
        git_stdout(
            &dr_root,
            &[
                "worktree",
                "add",
                "-b",
                "rename-dir",
                dr_a.to_str().unwrap(),
            ],
        )
        .unwrap();
        git_stdout(
            &dr_root,
            &["worktree", "add", "-b", "add-old", dr_b.to_str().unwrap()],
        )
        .unwrap();
        fs::create_dir(dr_a.join("new")).unwrap();
        git_stdout(&dr_a, &["mv", "old/a.txt", "new/a.txt"]).unwrap();
        git_stdout(&dr_a, &["commit", "-m", "rename dir"]).unwrap();
        fs::write(dr_b.join("old/b.txt"), "added in old\n").unwrap();
        git_stdout(&dr_b, &["add", "old/b.txt"]).unwrap();
        git_stdout(&dr_b, &["commit", "-m", "add in old"]).unwrap();

        let dr_res =
            run_in_with_cache(&dr_a, None, Some(tmp.path().join("dr-cache.json"))).unwrap();
        let dr_pair = dr_res
            .pairs
            .iter()
            .find(|p| {
                p.left.branch.as_deref() == Some("rename-dir")
                    && p.right.branch.as_deref() == Some("add-old")
            })
            .expect("directory-rename conflict must be reported even with disjoint changed paths");
        assert_eq!(dr_pair.status, ConflictStatus::Conflict);
        assert!(
            dr_pair
                .paths
                .iter()
                .any(|p| p.path == "new/b.txt" && p.status == ConflictStatus::Conflict)
        );
        assert!(
            dr_pair
                .paths
                .iter()
                .any(|p| p.path == "old/b.txt" && p.status == ConflictStatus::Conflict)
        );
    }

    #[test]
    fn handles_criss_cross_multiple_merge_bases_and_unborn_orphan_and_full_summary() {
        let tmp = tempdir().unwrap();
        let main_dir = tmp.path().join("repo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);
        fs::write(main_dir.join("x.txt"), "base\n").unwrap();
        fs::write(main_dir.join("y.txt"), "base\n").unwrap();
        git_stdout(&main_dir, &["add", "."]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "root"]).unwrap();

        // Build criss-cross merge history with two best common ancestors (b1, b2):
        //   root -> b1 (edits x.txt)
        //   root -> b2 (edits y.txt)
        //   side_a = merge(b1, b2) + edits z.txt
        //   side_b = merge(b2, b1) + edits z.txt differently
        git_stdout(&main_dir, &["checkout", "-b", "side-a"]).unwrap();
        fs::write(main_dir.join("x.txt"), "from-b1\n").unwrap();
        git_stdout(&main_dir, &["add", "x.txt"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "b1"]).unwrap();
        let b1 = git_stdout(&main_dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();

        git_stdout(&main_dir, &["checkout", "main"]).unwrap();
        git_stdout(&main_dir, &["checkout", "-b", "side-b"]).unwrap();
        fs::write(main_dir.join("y.txt"), "from-b2\n").unwrap();
        git_stdout(&main_dir, &["add", "y.txt"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "b2"]).unwrap();
        let b2 = git_stdout(&main_dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();

        git_stdout(&main_dir, &["checkout", "side-a"]).unwrap();
        git_stdout(&main_dir, &["merge", "--no-ff", &b2, "-m", "merge b2"]).unwrap();
        fs::write(main_dir.join("z.txt"), "conflict-a\n").unwrap();
        git_stdout(&main_dir, &["add", "z.txt"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "a tip"]).unwrap();

        git_stdout(&main_dir, &["checkout", "side-b"]).unwrap();
        git_stdout(&main_dir, &["merge", "--no-ff", &b1, "-m", "merge b1"]).unwrap();
        fs::write(main_dir.join("z.txt"), "conflict-b\n").unwrap();
        git_stdout(&main_dir, &["add", "z.txt"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "b tip"]).unwrap();

        git_stdout(&main_dir, &["checkout", "main"]).unwrap();

        let wt_a = tmp.path().join("wt-a");
        let wt_b = tmp.path().join("wt-b");
        let wt_unborn = tmp.path().join("wt-unborn");
        let wt_disjoint = tmp.path().join("wt-disjoint");
        git_stdout(
            &main_dir,
            &["worktree", "add", wt_a.to_str().unwrap(), "side-a"],
        )
        .unwrap();
        git_stdout(
            &main_dir,
            &["worktree", "add", wt_b.to_str().unwrap(), "side-b"],
        )
        .unwrap();
        git_stdout(
            &main_dir,
            &[
                "worktree",
                "add",
                "--orphan",
                "-b",
                "unborn/branch",
                wt_unborn.to_str().unwrap(),
            ],
        )
        .unwrap();
        git_stdout(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "disjoint",
                wt_disjoint.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::write(wt_disjoint.join("unrelated.txt"), "ok\n").unwrap();
        git_stdout(&wt_disjoint, &["add", "unrelated.txt"]).unwrap();
        git_stdout(&wt_disjoint, &["commit", "-m", "disjoint"]).unwrap();

        let res = run_in_with_cache(&wt_a, None, Some(tmp.path().join("cc-cache.json"))).unwrap();

        // Verify criss-cross pair lists both merge bases and omits singular merge_base.
        let cc_pair = res
            .pairs
            .iter()
            .find(|p| {
                p.left.branch.as_deref() == Some("side-a")
                    && p.right.branch.as_deref() == Some("side-b")
            })
            .unwrap();
        let mut expected_bases = vec![b1, b2];
        expected_bases.sort();
        assert_eq!(cc_pair.merge_bases, expected_bases);
        assert_eq!(cc_pair.merge_base, None);
        assert_eq!(cc_pair.status, ConflictStatus::Conflict);
        // Includes z.txt (conflict) AND x.txt / y.txt overlap contributed across both bases.
        assert!(
            cc_pair
                .paths
                .iter()
                .any(|p| p.path == "z.txt" && p.status == ConflictStatus::Conflict)
        );
        assert!(cc_pair.paths.iter().any(|p| p.path == "x.txt"));
        assert!(cc_pair.paths.iter().any(|p| p.path == "y.txt"));

        // Verify unborn worktree has head=None and explicit unborn HEAD error.
        let unborn_info = res
            .worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some("unborn/branch"))
            .unwrap();
        assert_eq!(unborn_info.head, None);
        assert!(
            unborn_info
                .error
                .as_deref()
                .is_some_and(|e| e.contains("unborn HEAD"))
        );

        // Verify complete summary across 5 worktrees (10 total pairs: 1 conflict, 4 unborn unknowns,
        // and 5 omitted disjoint/clean-ancestor pairs).
        assert_eq!(
            res.summary,
            ConflictsSummary {
                worktrees: 5,
                pairs_compared: 10,
                overlapping_pairs: 1,
                conflict_pairs: 1,
                clean_overlap_pairs: 0,
                unknown_pairs: 4,
                excluded_untracked: 0,
            }
        );
    }

    #[test]
    fn ordinary_directory_does_not_mask_branch_target_and_prunable_target_errors() {
        let tmp = tempdir().unwrap();
        let main_dir = tmp.path().join("repo");
        fs::create_dir(&main_dir).unwrap();
        init_git_repo(&main_dir);
        fs::create_dir(main_dir.join("docs")).unwrap();
        fs::write(main_dir.join("docs/guide.md"), "hi\n").unwrap();
        git_stdout(&main_dir, &["add", "docs"]).unwrap();
        git_stdout(&main_dir, &["commit", "-m", "add docs dir"]).unwrap();

        let wt_docs = tmp.path().join("wt-docs");
        git_stdout(
            &main_dir,
            &["worktree", "add", "-b", "docs", wt_docs.to_str().unwrap()],
        )
        .unwrap();

        // Invoking from main_dir (which contains a `docs/` directory) with target `docs`
        // must still resolve the `docs` branch worktree.
        let res = run_in_with_cache(
            &main_dir,
            Some("docs"),
            Some(tmp.path().join("docs-cache.json")),
        )
        .unwrap();
        assert_eq!(
            res.selected,
            fs::canonicalize(&wt_docs).unwrap().to_string_lossy()
        );
        assert_eq!(res.worktrees[0].branch.as_deref(), Some("docs"));

        // Explicitly selecting a prunable worktree fails with PrunableWorktree.
        let wt_stale = tmp.path().join("wt-stale");
        git_stdout(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "stale-b",
                wt_stale.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::remove_dir_all(&wt_stale).unwrap();

        let err = run_in_with_cache(
            &main_dir,
            Some("stale-b"),
            Some(tmp.path().join("stale-cache.json")),
        )
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().unwrap().code,
            ErrorCode::PrunableWorktree
        );
    }
}
