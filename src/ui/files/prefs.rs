use crate::store::Db;
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Preferences {
    #[serde(default)]
    pub(super) plain_icons: bool,
    pub(super) width: usize,
    pub(super) expanded: HashMap<String, HashSet<String>>,
}

impl Preferences {
    fn path() -> PathBuf {
        let mut path = Db::path().into_os_string();
        path.push(".files.json");
        path.into()
    }

    pub(super) fn read() -> Self {
        fs::read(Self::path())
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
        let mut prefs = Self::read();
        prefs.width = width;
        prefs.plain_icons = plain_icons;
        prefs.expanded.insert(repo.to_owned(), expanded.clone());
        let path = Self::path();
        let file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer(&file, &prefs)?;
        file.persist(path)?;
        Ok(())
    }
}
