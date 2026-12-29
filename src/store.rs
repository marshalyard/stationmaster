//! The SQLite file: what there is now, and a record of every change.

use std::path::Path;

use rusqlite::{params, Connection};
use telegraph::identity::Name;
pub use telegraph::store::Change;
use telegraph::store::{self, CHANGES, IDENTITY};

use crate::model::{parts, Model, Spec, Stored};

const TABLES: &str = "
    CREATE TABLE things (
        name TEXT PRIMARY KEY,
        spec TEXT NOT NULL,
        revision INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
";

/// The most changes that are given at once.
const PAGE: usize = 100;

pub struct Store(Connection);

/// Something that becomes this, or is deleted.
pub type Edit = (Name, Option<Spec>);

impl Store {
    /// Opens the file in `directory`, and makes it if there is none. No other process can use it
    /// until this one ends, as each keeps in memory what is in it.
    pub fn open(directory: &Path) -> Result<Self, String> {
        let path = directory.join("stationmaster.db");
        let versions: &[&[&str]] = &[&[TABLES, CHANGES], &[IDENTITY]];
        store::open(&path, "stationmaster", versions).map(Self)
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
            let (old, new_one) = (before.as_ref(), after.as_ref());
            let revision = store::record(&change, who, &name, old, new_one).map_err(text)?;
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
        store::changes(&self.0, tenant, after, PAGE).map_err(text)
    }

    /// Whether anything was ever kept under this name.
    pub fn was_there(&self, name: &Name) -> Result<bool, String> {
        let ever = "SELECT EXISTS (SELECT 1 FROM changes WHERE name = ?1)";
        let ever = self.0.query_row(ever, [name.as_str()], |row| row.get(0));
        ever.map_err(text)
    }

    pub fn identity(&self) -> Result<String, String> {
        store::identity(&self.0).map_err(text)
    }

    /// Makes this another database, as after restoring a backup: it will use the same numbers again
    /// for other changes.
    pub fn renew(&self) -> Result<(), String> {
        store::renew(&self.0).map_err(text)
    }

    /// The number of the last change.
    pub fn revision(&self) -> Result<u64, String> {
        store::revision(&self.0).map_err(text)
    }
}

fn text(problem: rusqlite::Error) -> String {
    format!("the database: {problem}")
}
