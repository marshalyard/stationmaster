//! The SQLite file: what there is now, and a record of every change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::json;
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

/// The tenants that were deleted. A row stays for good, as components are told of it for good.
const DELETIONS: &str = "
    CREATE TABLE deletions (
        tenant TEXT PRIMARY KEY,
        -- Of the change that components are told of.
        revision INTEGER NOT NULL,
        -- Every component has removed its part.
        gone INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    -- Which components have said so, while the others are waited for.
    CREATE TABLE removed (
        tenant TEXT NOT NULL,
        component TEXT NOT NULL,
        PRIMARY KEY (tenant, component)
    ) STRICT, WITHOUT ROWID;
";

/// A tenant that was deleted.
#[derive(Clone, Debug, Default)]
pub struct Deletion {
    /// Of the change that components are told of.
    pub revision: u64,
    pub gone: bool,
    /// The components that have removed their part.
    pub removed: BTreeSet<String>,
}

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
        let versions: &[&[&str]] = &[&[TABLES, CHANGES], &[IDENTITY], &[DELETIONS]];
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

    /// Makes all of these changes or none, and gives `model` as it is then. With `deletes`, that
    /// tenant is also noted as deleted, under a change of its own.
    pub fn save(
        &mut self,
        model: &Model,
        who: &str,
        edits: Vec<Edit>,
        deletes: Option<(&str, &Name)>,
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
        if let Some((tenant, name)) = deletes {
            let what = json!({ "deletion": tenant });
            let revision = store::record(&change, who, name, None, Some(&what)).map_err(text)?;
            let put = "INSERT INTO deletions VALUES (?1, ?2, 0)";
            change
                .execute(put, params![tenant, revision])
                .map_err(text)?;
        }
        check(&new)?;
        change.commit().map_err(text)?;
        Ok(new)
    }

    pub fn deletions(&self) -> Result<BTreeMap<String, Deletion>, String> {
        let mut all = BTreeMap::new();
        let deleted = "SELECT tenant, revision, gone FROM deletions";
        let mut deleted = self.0.prepare(deleted).map_err(text)?;
        let rows = deleted.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)));
        for row in rows.map_err(text)? {
            let (tenant, revision, gone): (String, u64, bool) = row.map_err(text)?;
            let deletion = Deletion {
                revision,
                gone,
                ..Deletion::default()
            };
            all.insert(tenant, deletion);
        }
        let removed = "SELECT tenant, component FROM removed";
        let mut removed = self.0.prepare(removed).map_err(text)?;
        let rows = removed.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
        for row in rows.map_err(text)? {
            let (tenant, component): (String, String) = row.map_err(text)?;
            if let Some(deletion) = all.get_mut(&tenant) {
                deletion.removed.insert(component);
            }
        }
        Ok(all)
    }

    /// Notes that a component has removed its part of a deleted tenant.
    pub fn removed(&self, tenant: &str, component: &str) -> Result<(), String> {
        let put = "INSERT OR IGNORE INTO removed VALUES (?1, ?2)";
        let put = self.0.execute(put, [tenant, component]);
        put.map(|_| ()).map_err(text)
    }

    /// Notes that nothing of a deleted tenant is left.
    pub fn gone(&self, tenant: &str) -> Result<(), String> {
        let update = "UPDATE deletions SET gone = 1 WHERE tenant = ?1";
        let update = self.0.execute(update, [tenant]);
        update.map(|_| ()).map_err(text)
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
