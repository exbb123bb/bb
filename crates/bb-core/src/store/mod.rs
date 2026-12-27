pub(crate) mod claims;
mod jobs;
pub mod launches;
mod records;
mod reviews;
mod summary;
mod usage;

use crate::domain::{Target, now};
use anyhow::{Context, Result, ensure};
pub use records::Finding;
pub(crate) use records::findings;
pub use reviews::ComparisonRecords;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
pub use summary::{ReviewSummary, ReviewedRecord};

#[derive(Clone)]
pub struct Db {
    main: Option<PathBuf>,
    #[cfg(test)]
    temp: Option<std::sync::Arc<tempfile::TempDir>>,
}

#[derive(Clone)]
pub struct Store {
    pub(crate) db: Db,
    target: Target,
}

#[derive(Default, Serialize, Deserialize)]
struct Settings {
    profiles: BTreeMap<String, Value>,
    launches: BTreeMap<String, launches::Ticket>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Comparison {
    branch: String,
    mode: String,
    reviews: BTreeMap<String, Value>,
    failures: BTreeMap<String, String>,
    jobs: BTreeMap<String, jobs::Job>,
    claim: Option<claims::Claim>,
    latest_batch: String,
    usage: Vec<Value>,
    documents: Vec<String>,
    #[serde(skip)]
    items: Vec<records::Item>,
}

fn read_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        meta => {
            ensure!(meta?.is_file(), "Expected regular file: {}", path.display());
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(path)?;
            Ok(Some(std::io::read_to_string(file)?.into_bytes()))
        }
    }
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

fn directory(path: &Path, create: bool) -> Result<Option<fs::File>> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    match path.symlink_metadata() {
        Err(e) if !create && e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => ensure!(meta?.is_dir(), "Expected directory: {}", path.display()),
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(path)?;
    if create {
        file.lock()?
    } else {
        file.lock_shared()?
    }
    Ok(Some(file))
}

pub fn worktree_id(repo: &str) -> Option<String> {
    let root = Path::new(repo).join(".bb");
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let id = read_file(&root.join("worktree-id")).ok()??;
    Some(uuid::Uuid::try_parse_ascii(&id).ok()?.to_string())
}

fn initialize(root: &Path) -> Result<()> {
    let ignore = root.join(".gitignore");
    match read_file(&ignore)? {
        None => {
            ensure!(
                fs::read_dir(root)?.next().is_none(),
                "Refusing to hide existing files in {}",
                root.display()
            );
            publish(&ignore, b"*\n")?;
        }
        Some(bytes) => ensure!(bytes == b"*\n", "Unexpected .bb/.gitignore"),
    }
    let id = root.join("worktree-id");
    if let Some(bytes) = read_file(&id)? {
        uuid::Uuid::try_parse_ascii(&bytes).context("Invalid .bb/worktree-id")?;
    } else {
        publish(&id, uuid::Uuid::new_v4().to_string().as_bytes())?;
    }
    Ok(())
}

pub fn initialize_worktree(repo: &str) -> Result<()> {
    let root = Path::new(repo).join(".bb");
    let _lock = directory(&root, true)?;
    initialize(&root)
}

impl Db {
    pub fn open() -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let main = crate::worktree::resolve_repo(&cwd)
            .ok()
            .map(|repo| PathBuf::from(repo.main));
        Ok(Self {
            main,
            #[cfg(test)]
            temp: None,
        })
    }
    pub fn open_at(main: &Path) -> Result<Self> {
        Ok(Self {
            main: Some(std::path::absolute(main)?),
            #[cfg(test)]
            temp: None,
        })
    }
    #[cfg(test)]
    pub(crate) fn temporary() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        Ok(Self {
            main: Some(dir.path().into()),
            temp: Some(dir.into()),
        })
    }
    fn root(&self, repo: &str) -> PathBuf {
        #[cfg(test)]
        if let Some(dir) = &self.temp {
            return dir.path().join(".bb");
        }
        Path::new(repo).join(".bb")
    }
    fn settings<T>(&self, write: bool, f: impl FnOnce(&mut Settings) -> Result<T>) -> Result<T> {
        let Some(main) = &self.main else {
            ensure!(!write, "Configuration requires a Git repository");
            return f(&mut Settings::default());
        };
        let root = main.join(".bb");
        if !root.try_exists()? && !write {
            return f(&mut Settings::default());
        }
        if write && !root.join("worktree-id").try_exists()? {
            let _lock = directory(&root, true)?;
            initialize(&root)?;
        }
        ensure!(
            root.symlink_metadata()?.is_dir(),
            "Expected a .bb directory"
        );
        let dir = root.join("shared");
        let Some(_lock) = directory(&dir, write)? else {
            return f(&mut Settings::default());
        };
        let path = dir.join("settings.json");
        let mut data: Settings = read_file(&path)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        let result = f(&mut data)?;
        if write {
            publish(&path, &serde_json::to_vec_pretty(&data)?)?;
        }
        Ok(result)
    }
    pub fn profiles(&self) -> Result<Value> {
        self.settings(false, |s| Ok(json!(s.profiles)))
    }
    pub fn update_profile(
        &self,
        role: &str,
        edit: impl FnOnce(&Value) -> Result<Value>,
    ) -> Result<Value> {
        self.settings(true, |s| {
            let value = edit(&json!(s.profiles))?;
            s.profiles.insert(role.into(), value.clone());
            Ok(value)
        })
    }
    pub fn scoped(&self, target: &Target) -> Store {
        Store {
            db: self.clone(),
            target: target.clone(),
        }
    }
}

impl Comparison {
    fn manifest(dir: &Path) -> Result<Self> {
        let mut state: Self = read_file(&dir.join("state.json"))?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        let time = now();
        state.jobs.retain(|_, j| j.lease.lease_expires_at >= time);
        if state.claim.as_ref().is_some_and(|c| c.until <= time) {
            state.claim = None;
        }
        Ok(state)
    }
    fn load(dir: &Path) -> Result<Self> {
        let mut state = Self::manifest(dir)?;
        for name in &state.documents {
            state.items.push(records::Item::read(dir, name)?);
        }
        Ok(state)
    }
    fn save(&mut self, dir: &Path) -> Result<()> {
        // Publish immutable documents before switching the manifest. Readers hold the
        // directory lock until they finish loading the referenced generation.
        let old = std::mem::take(&mut self.documents);
        for item in &self.items {
            let (name, body) = item.document()?;
            if !old.contains(&name) {
                publish(&dir.join(&name), body.as_bytes())?;
            }
            self.documents.push(name);
        }
        publish(&dir.join("state.json"), &serde_json::to_vec_pretty(self)?)?;
        for name in old {
            if !self.documents.contains(&name) {
                let _ = fs::remove_file(dir.join(name));
            }
        }
        Ok(())
    }
}

impl Store {
    fn read_state<T>(
        &self,
        load: fn(&Path) -> Result<Comparison>,
        f: impl FnOnce(&Comparison) -> Result<T>,
    ) -> Result<T> {
        let root = self.db.root(&self.target.repo);
        let Some(_lock) = directory(&root, false)? else {
            return f(&Comparison::default());
        };
        let dir = root.join(self.target.scope());
        let Some(_scope) = directory(&dir, false)? else {
            return f(&Comparison::default());
        };
        let state = load(&dir).with_context(|| format!("Reading {}", dir.display()))?;
        f(&state)
    }
    fn read<T>(&self, f: impl FnOnce(&Comparison) -> Result<T>) -> Result<T> {
        self.read_state(Comparison::load, f)
    }
    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut Comparison) -> Result<T>) -> Result<T> {
        let root = self.db.root(&self.target.repo);
        let _lock = directory(&root, true)?.context("Missing .bb directory")?;
        initialize(&root)?;
        let dir = root.join(self.target.scope());
        let _scope = directory(&dir, true)?.context("Missing comparison directory")?;
        let mut state =
            Comparison::load(&dir).with_context(|| format!("Reading {}", dir.display()))?;
        state.branch = self.target.branch.clone();
        state.mode = self.target.mode.as_str().into();
        let result = f(&mut state)?;
        state.save(&dir)?;
        Ok(result)
    }
}
