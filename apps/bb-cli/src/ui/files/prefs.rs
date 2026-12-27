use anyhow::Result;
use std::{collections::HashSet, fs, path::Path};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Preferences {
    pub(super) plain_icons: bool,
    pub(super) width: usize,
    pub(super) expanded: HashSet<String>,
}
impl Preferences {
    pub(super) fn read(repo: &str) -> Self {
        let dir = Path::new(repo).join(".bb");
        let path = dir.join("files.json");
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            || !path.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Self::default();
        }
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub(super) fn save(
        repo: &str,
        width: usize,
        plain_icons: bool,
        expanded: &HashSet<String>,
    ) -> Result<()> {
        crate::store::initialize_worktree(repo)?;
        let dir = Path::new(repo).join(".bb");
        let file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(
            &file,
            &Self {
                width,
                plain_icons,
                expanded: expanded.clone(),
            },
        )?;
        file.persist(dir.join("files.json"))?;
        Ok(())
    }
}
