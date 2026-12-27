//! The SQLite file: what there is now, and a record of every change.

use std::path::Path;

use rusqlite::{params, Connection, ErrorCode, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::Value;
use telegraph::identity::Name;

use crate::model::{parts, Model, Spec, Stored};

/// The version of the tables below.
const VERSION: i64 = 2;
const TABLES: &str = "
    CREATE TABLE things (
        name TEXT PRIMARY KEY,
        spec TEXT NOT NULL,
        revision INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    -- Only ever added to.
    CREATE TABLE changes (
        revision INTEGER PRIMARY KEY,
        at TEXT NOT NULL,
        who TEXT NOT NULL,
        name TEXT NOT NULL,
        tenant TEXT NOT NULL,
        before TEXT,
        after TEXT
    ) STRICT;
    CREATE INDEX changes_of_tenant ON changes (tenant, revision);
";
/// Since version 2.
const META: &str = "
    CREATE TABLE meta (
        -- Tells this database from any other, so that components notice another one.
        identity TEXT NOT NULL
    ) STRICT;
    INSERT INTO meta VALUES (lower(hex(randomblob(16))));
";
/// The most changes that are given at once.
const PAGE: u32 = 100;

pub struct Store(Connection);

/// One line of the record.
#[derive(Debug, Serialize)]
pub struct Change {
    pub revision: u64,
    pub at: String,
    pub who: String,
    pub name: String,
    /// Absent if it was made.
    pub before: Option<Value>,
    /// Absent if it was deleted.
    pub after: Option<Value>,
}

/// Something that becomes this, or is deleted.
pub type Edit = (Name, Option<Spec>);

impl Store {
    /// Opens the file in `directory`, and makes it if there is none. No other process can use it
    /// until this one ends, as each keeps in memory what is in it.
    pub fn open(directory: &Path) -> Result<Self, String> {
        let path = directory.join("stationmaster.db");
        Self::prepare(&path).map_err(|problem| match problem.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy) => {
                format!("{}: another stationmaster is using it", path.display())
            }
            _ => format!("{}: {problem}", path.display()),
        })
    }

    fn prepare(path: &Path) -> rusqlite::Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // A change that was answered survives a power cut.
        db.pragma_update(None, "synchronous", "FULL")?;
        // Writing takes the lock, which is then kept.
        let start = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = start.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > VERSION {
            let problem = "it was written by a newer version".into();
            return Err(rusqlite::Error::ToSqlConversionFailure(problem));
        }
        if version < 1 {
            start.execute_batch(TABLES)?;
        }
        if version < 2 {
            start.execute_batch(META)?;
        }
        start.pragma_update(None, "user_version", VERSION)?;
        start.commit()?;
        Ok(Self(db))
    }

    pub fn load(&self) -> Result<Model, String> {
        let mut model = Model::default();
        let all = "SELECT name, spec, revision FROM things";
        let mut all = self.0.prepare(all).map_err(text)?;
        let rows = all.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
            ))
        });
        for row in rows.map_err(text)? {
            let (name, spec, revision) = row.map_err(text)?;
            let wrong = |problem: String| format!("the stored {name} is wrong: {problem}");
            let parsed: Name = name.parse().map_err(wrong)?;
            let (kind, _) = parts(&parsed).ok_or_else(|| wrong("unknown kind".into()))?;
            let spec = serde_json::from_str(&spec).map_err(|p| wrong(p.to_string()))?;
            let spec = Spec::read(kind, spec).map_err(wrong)?;
            model.0.insert(parsed, Stored { spec, revision });
        }
        Ok(model)
    }

    /// Makes all of these changes or none, and gives `model` as it is then.
    pub fn save(
        &mut self,
        model: &Model,
        who: &str,
        edits: Vec<Edit>,
        check: impl FnOnce(&Model) -> Result<(), String>,
    ) -> Result<Model, String> {
        let mut new = model.clone();
        let change = self.0.transaction().map_err(text)?;
        for (name, spec) in edits {
            let before = new.0.get(&name).map(|stored| stored.spec.json());
            let after = spec.as_ref().map(Spec::json);
            let columns = params![who, name.as_str(), name.tenant(), before, after];
            change
                .execute(
                    "INSERT INTO changes (at, who, name, tenant, before, after)
                     VALUES (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?1, ?2, ?3, ?4, ?5)",
                    columns,
                )
                .map_err(text)?;
            // One more than the highest: no change is ever deleted.
            let revision = change.last_insert_rowid().unsigned_abs();
            match spec {
                Some(spec) => {
                    let columns = params![name.as_str(), after, revision];
                    let put = "INSERT OR REPLACE INTO things VALUES (?1, ?2, ?3)";
                    change.execute(put, columns).map_err(text)?;
                    new.0.insert(name, Stored { spec, revision });
                }
                None => {
                    let delete = "DELETE FROM things WHERE name = ?1";
                    change.execute(delete, [name.as_str()]).map_err(text)?;
                    new.0.remove(&name);
                }
            }
        }
        check(&new)?;
        change.commit().map_err(text)?;
        Ok(new)
    }

    /// The changes in a tenant after a revision, oldest first.
    pub fn changes(&self, tenant: &str, after: u64) -> Result<Vec<Change>, String> {
        let some = "SELECT revision, at, who, name, before, after FROM changes
                    WHERE tenant = ?1 AND revision > ?2 ORDER BY revision LIMIT ?3";
        let mut some = self.0.prepare_cached(some).map_err(text)?;
        let rows = some.query_map(params![tenant, after, PAGE], |row| {
            Ok(Change {
                revision: row.get(0)?,
                at: row.get(1)?,
                who: row.get(2)?,
                name: row.get(3)?,
                before: row.get(4)?,
                after: row.get(5)?,
            })
        });
        let all: Result<_, _> = rows.map_err(text)?.collect();
        all.map_err(text)
    }

    pub fn identity(&self) -> Result<String, String> {
        let identity = "SELECT identity FROM meta";
        self.0
            .query_row(identity, [], |row| row.get(0))
            .map_err(text)
    }

    /// Makes this another database, as after restoring a backup: it will use the same numbers again
    /// for other changes.
    pub fn renew(&self) -> Result<(), String> {
        let renew = "UPDATE meta SET identity = lower(hex(randomblob(16)))";
        self.0.execute(renew, []).map(|_| ()).map_err(text)
    }

    /// The number of the last change.
    pub fn revision(&self) -> Result<u64, String> {
        let last = "SELECT revision FROM changes ORDER BY revision DESC LIMIT 1";
        let last = self.0.query_row(last, [], |row| row.get(0)).optional();
        Ok(last.map_err(text)?.unwrap_or(0))
    }
}

fn text(problem: rusqlite::Error) -> String {
    format!("the database: {problem}")
}
