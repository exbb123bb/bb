pub(crate) mod claims;
mod jobs;
pub(crate) mod launches;
mod migrations;
mod records;
mod reviews;
mod summary;
mod usage;

use crate::domain::Target;
use anyhow::{Result, anyhow};
pub use records::{Finding, findings};
use records::{replace_findings, result};
pub(crate) use reviews::ComparisonRecords;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
pub use summary::{ReviewSummary, ReviewedRecord};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Clone)]
pub struct Store {
    db: Db,
    target: Target,
}

pub(super) fn truncate_message(message: &str) -> String {
    message.chars().take(500).collect()
}

pub(super) fn save_profile(db: &Connection, role: &str, p: &Value) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO profiles(role,runner,model,effort) VALUES(?,?,?,?)",
        params![
            role,
            p["runner"].as_str(),
            p["model"].as_str(),
            p["effort"].as_str()
        ],
    )?;
    Ok(())
}

impl Db {
    pub fn path() -> PathBuf {
        env::var_os("BB_DB")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var_os("HOME").unwrap_or_default())
                    .join(".local/state/bb/reviews.sqlite")
            })
    }

    pub fn open() -> Result<Self> {
        Self::open_at(&Self::path())
    }

    pub(crate) fn open_at(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent()
            && !dir.is_dir()
        {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let mut db = Connection::open(path)?;
        if path.as_os_str() != ":memory:" {
            let needs_chmod = fs::metadata(path)
                .map(|m| (m.permissions().mode() & 0o777) != 0o600)
                .unwrap_or(true);
            if needs_chmod {
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            }
        }
        db.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )?;
        migrations::initialize(&mut db, path)?;
        let journal: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !journal.eq_ignore_ascii_case("wal") {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    #[cfg(test)]
    pub(crate) fn in_memory() -> Result<Self> {
        let mut db = Connection::open_in_memory()?;
        db.pragma_update(None, "foreign_keys", true)?;
        migrations::initialize(&mut db, Path::new(":memory:"))?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    pub(crate) fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.0.lock().map_err(|_| anyhow!("Database lock poisoned"))
    }

    pub fn scoped(&self, target: &Target) -> Store {
        Store {
            db: self.clone(),
            target: target.clone(),
        }
    }

    pub fn profiles(&self) -> Result<Value> {
        let db = self.conn()?;
        Self::read_profiles(&db)
    }

    fn read_profiles(db: &Connection) -> Result<Value> {
        let mut data = json!({});
        let mut stmt = db.prepare_cached(
            "SELECT role,coalesce(runner,''),coalesce(model,''),coalesce(effort,'') FROM profiles",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            data[row.get::<_, String>(0)?] = json!({
                "runner": row.get::<_, String>(1)?,
                "model": row.get::<_, String>(2)?,
                "effort": row.get::<_, String>(3)?
            });
        }
        Ok(data)
    }

    pub fn update_profile(
        &self,
        role: &str,
        edit: impl FnOnce(&Value) -> Result<Value>,
    ) -> Result<Value> {
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = edit(&Self::read_profiles(&tx)?)?;
        save_profile(&tx, role, &result)?;
        tx.commit()?;
        Ok(result)
    }
}

impl Store {
    fn transaction<T>(
        &self,
        write: bool,
        f: impl FnOnce(&Connection, i64) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.db.conn()?;
        let tx = db.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let t = &self.target;
        let key = [t.repo.as_str(), t.branch.as_str(), t.mode.as_str()];
        if write {
            tx.execute(
                "INSERT INTO comparisons(repo,branch,mode) VALUES(?,?,?) ON CONFLICT DO NOTHING",
                key,
            )?;
        }
        let cid = tx
            .query_row(
                "SELECT id FROM comparisons WHERE repo=? AND branch=? AND mode=?",
                key,
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let result = f(&tx, cid)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection, i64) -> Result<T>) -> Result<T> {
        self.transaction(false, f)
    }

    pub fn write<T>(&self, f: impl FnOnce(&Connection, i64) -> Result<T>) -> Result<T> {
        self.transaction(true, f)
    }
}

// SQLite INTEGER is signed. Preserve checked conversion for unsigned domain values.
fn get_unsigned<T: TryFrom<i64>>(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<T> {
    let value = row.get(index)?;
    T::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn get_optional_unsigned<T: TryFrom<i64>>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    let value: Option<i64> = row.get(index)?;
    value
        .map(|value| {
            T::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Mode;

    fn sample_target() -> Target {
        Target {
            repo: "/repo/a".into(),
            branch: "main".into(),
            mode: Mode::Branch,
            base: "abc123".into(),
            tree: None,
        }
    }

    #[test]
    fn open_at_creates_dir_0700_and_db_0600() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let nested = dir.path().join("sub/state");
        let path = nested.join("reviews.sqlite");
        let _db = Db::open_at(&path)?;
        let dir_mode = fs::metadata(&nested)?.permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        Ok(())
    }

    #[test]
    fn store_read_does_not_insert_comparison_for_unseen_target() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&sample_target());
        let cid = store.read(|_, cid| Ok(cid))?;
        assert_eq!(cid, 0);
        let count: i64 = db
            .conn()?
            .query_row("SELECT COUNT(*) FROM comparisons", [], |r| r.get(0))?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn update_profile_rolls_back_on_closure_error() -> Result<()> {
        let db = Db::in_memory()?;
        db.update_profile("review", |_| {
            Ok(json!({"runner": "claude", "model": "sonnet", "effort": "high"}))
        })?;
        let err = db
            .update_profile("review", |_| Err(anyhow!("boom")))
            .expect_err("closure error should propagate");
        assert_eq!(err.to_string(), "boom");
        assert_eq!(
            db.profiles()?["review"],
            json!({"runner": "claude", "model": "sonnet", "effort": "high"})
        );
        Ok(())
    }
}
