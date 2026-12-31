//! Everything that stationmaster can be asked for, by callers that are known already.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::{json, Value};
use telegraph::access::{Ask, Decision};
use telegraph::connection::{self, Claim, Feed, Times};
use telegraph::deletion;
use telegraph::guard::{component, item_id, refused, Entry, Refusals, Rules};
use telegraph::identity::{Caller, Identity, Key, Name, PublicKey, Refused};
use telegraph::{error, info};

use crate::catalog;
use crate::model::{self, entry, Account, Component, Group, Kind, Model, Refusal, Spec, ADMINS};
use crate::store::{Deletion, Edit, Store};

/// The components that keep something of a tenant, and are told when one is deleted.
const KEEPERS: [&str; 4] = ["goodshed", "logbook", "pointsman", "signalbox"];
/// The tenant that is always there.
const DEFAULT: &str = "default";

/// Why something is not done.
#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// By whom, what and to what. The reason is only in the log.
    NotAllowed(String),
    Refused(Refusal),
    /// It is our fault. The reason is for the log.
    Failed(String),
}

impl From<Refusal> for Problem {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

fn wrong(problem: String) -> Problem {
    Problem::Refused(Refusal::Wrong(problem))
}

/// A question about someone else's permission.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// `mira` is a user, and anyone else has a whole name.
    pub caller: String,
    pub action: String,
    pub resource: Name,
    /// What the request would state, such as `event.type`.
    #[serde(default)]
    pub facts: BTreeMap<String, String>,
}

pub struct State {
    /// Held for the whole of a request, so that nobody changes anything with a permission that was
    /// just taken away.
    all: Mutex<All>,
    /// Shared, so that finding out who is calling does not wait for a change.
    rules: Arc<Rules>,
    name: Name,
    /// Signs what is sent to components.
    key: Arc<Key>,
}

struct All {
    store: Store,
    /// Which database this is.
    identity: String,
    model: Model,
    rules: Arc<Rules>,
    refusals: Refusals,
    /// What each connected component should know.
    feeds: BTreeMap<Name, Fed>,
    /// The tenants that were deleted.
    deletions: BTreeMap<String, Deletion>,
    key: Arc<Key>,
}

struct Fed {
    /// Such as `roundhouse`.
    component: String,
    feed: Feed,
}

impl Fed {
    fn keeps(&self) -> bool {
        KEEPERS.contains(&self.component.as_str())
    }

    /// Whether this component has removed its part of a deleted tenant, or why not yet.
    fn has_removed(&self, tenant: &str, revision: u64) -> Result<(), String> {
        let id = deletion::item(tenant, revision)?.id;
        let seen = self.feed.seen();
        let why = |all: &[connection::Refusal]| {
            let found = all.iter().find(|refusal| refusal.id == id);
            found.map(|refusal| refusal.reason.clone())
        };
        if seen.mismatch.is_some() {
            return Err("it waits until this stationmaster is accepted".into());
        }
        if let Some(why) = why(&seen.refused).or_else(|| why(&seen.working)) {
            return Err(why);
        }
        // A report from before the deletion says nothing about it.
        if seen.revision.is_some_and(|last| last >= revision) {
            return Ok(());
        }
        Err(match seen.connected {
            true => "it has not answered yet".into(),
            false => "it is not connected".into(),
        })
    }

    /// Whether this component needs to know this. It learns of policies only if they have actions that
    /// it decides on.
    fn needs(&self, entry: &Entry) -> bool {
        let Some(policy) = &entry.policy else {
            return true;
        };
        let its_own = |action: &String| catalog::decides_on(&self.component, action);
        policy
            .statements
            .iter()
            .any(|s| s.actions.iter().any(its_own))
    }
}

impl All {
    fn change(&mut self, who: &str, edits: Vec<Edit>) -> Result<(), String> {
        self.save(who, edits, None)
    }

    /// Makes changes, and with `deletes` notes that tenant as deleted and tells of it.
    fn save(&mut self, who: &str, edits: Vec<Edit>, deletes: Option<&str>) -> Result<(), String> {
        let noted = match deletes {
            Some(tenant) => Some((tenant, deletion::item(tenant, 0)?.id.name.parse::<Name>()?)),
            None => None,
        };
        let names: Vec<Name> = edits.iter().map(|(name, _)| name.clone()).collect();
        let (rules, old) = (&self.rules, &self.model);
        let mut tried = None;
        let noted = noted.as_ref().map(|(tenant, name)| (*tenant, name));
        let saved = self.store.save(old, who, edits, noted, |new| {
            tried = Some(new.clone());
            // Before it is saved, as a policy that cannot be used must not be there.
            names
                .iter()
                .try_for_each(|name| show(rules, name, old, new))
        });
        let new = match (saved, tried) {
            (Ok(new), _) => new,
            (Err(problem), tried) => {
                // Those that had changed already go back.
                for name in tried.iter().flat_map(|_| &names) {
                    show(rules, name, tried.as_ref().unwrap_or(old), old)?;
                }
                return Err(problem);
            }
        };
        let old = std::mem::replace(&mut self.model, new);
        // Each has its own number, and the last one has the highest. That of a deletion follows them.
        let newest = self.store.revision()?;
        let last = newest - u64::from(deletes.is_some());
        let first = last + 1 - u64::try_from(names.len()).unwrap_or(last);
        for (name, revision) in names.iter().zip(first..) {
            self.send(name, revision, &old)?;
        }
        if let Some(tenant) = deletes {
            let deleted = Deletion {
                revision: newest,
                ..Deletion::default()
            };
            self.deletions.insert(tenant.into(), deleted);
            for fed in self.feeds.values().filter(|fed| fed.keeps()) {
                fed.feed.set(deletion::item(tenant, newest)?)?;
            }
        }
        Ok(())
    }

    /// Notes which components have removed their part, and which tenants are gone with that.
    fn settle(&mut self) -> Result<(), String> {
        for (tenant, deleted) in self.deletions.iter_mut().filter(|(_, d)| !d.gone) {
            let mut is_left = false;
            for (name, fed) in self.feeds.iter().filter(|(_, fed)| fed.keeps()) {
                if deleted.removed.contains(name.as_str()) {
                    continue;
                }
                if fed.has_removed(tenant, deleted.revision).is_ok() {
                    self.store.removed(tenant, name.as_str())?;
                    deleted.removed.insert(name.as_str().into());
                } else {
                    is_left = true;
                }
            }
            if !is_left {
                self.store.gone(tenant)?;
                deleted.gone = true;
            }
        }
        Ok(())
    }

    /// A deleted tenant of which something is still left, and what it waits for.
    fn deleting(&self, tenant: &str) -> Option<Value> {
        let deleted = self.deletions.get(tenant).filter(|deleted| !deleted.gone)?;
        let feeds = self
            .feeds
            .iter()
            .filter(|(name, fed)| fed.keeps() && !deleted.removed.contains(name.as_str()));
        let waiting: Vec<Value> = feeds
            .filter_map(|(name, fed)| {
                let why = fed.has_removed(tenant, deleted.revision).err()?;
                Some(json!({"component": name, "reason": why}))
            })
            .collect();
        let name = model::name("", Kind::Tenant, tenant).ok()?;
        Some(
            json!({"name": name, "revision": deleted.revision, "spec": {},
            "status": {"state": "deleting", "waiting": waiting}}),
        )
    }

    /// Tells the components of a change that was saved.
    fn send(&mut self, name: &Name, revision: u64, old: &Model) -> Result<(), String> {
        let entry_in = |model: &Model| match model.0.get(name) {
            Some(stored) => entry(name, &stored.spec),
            None => Ok(None),
        };
        let (before, now) = (entry_in(old)?, entry_in(&self.model)?);
        if name.kind() == Kind::Component.as_str() {
            // Also when it only has another key: whoever has the old one must not stay connected.
            if let Some(old) = self.feeds.remove(name) {
                old.feed.close();
            }
        }
        for fed in self.feeds.values() {
            match (&before, &now) {
                (_, Some((known_as, entry))) if fed.needs(entry) => {
                    fed.feed.set(entry.item(known_as, revision)?)?;
                }
                (Some((known_as, entry)), _) if fed.needs(entry) => {
                    fed.feed.remove(&item_id(known_as), revision)?;
                }
                _ => {}
            }
        }
        if let Some(Spec::Component(new)) = self.model.0.get(name).map(|stored| &stored.spec) {
            let fed = self.feed(name, new)?;
            self.feeds.insert(name.clone(), fed);
        }
        Ok(())
    }

    /// All that a component should know now.
    fn feed(&self, name: &Name, component: &Component) -> Result<Fed, String> {
        let now = Claim {
            identity: self.identity.clone(),
            revision: self.store.revision()?,
        };
        let times = Times::default();
        let (to, key) = (name.clone(), self.key.clone());
        let mut fed = Fed {
            component: component.component.clone(),
            feed: Feed::new(to.clone(), key.clone(), now.clone(), Vec::new(), times),
        };
        let mut items = Vec::new();
        for (name, stored) in &self.model.0 {
            if let Some((known_as, entry)) = entry(name, &stored.spec)? {
                if fed.needs(&entry) {
                    items.push(entry.item(&known_as, stored.revision)?);
                }
            }
        }
        if fed.keeps() {
            for (tenant, deleted) in &self.deletions {
                items.push(deletion::item(tenant, deleted.revision)?);
            }
        }
        fed.feed = Feed::new(to, key, now, items, times);
        Ok(fed)
    }

    fn allowed(&self, caller: &Name, action: &str, resource: &Name) -> Result<(), Problem> {
        let ask = Ask {
            caller,
            action,
            resource,
            facts: &[],
        };
        let decision = self.rules.decide(&ask);
        if decision.allowed() {
            return Ok(());
        }
        if let Some(line) = self.refusals.line(&ask, &decision, None) {
            info!("{line}");
        }
        Err(Problem::NotAllowed(refused(&ask)))
    }

    fn show(&self, name: &Name) -> Option<Value> {
        let stored = self.model.0.get(name)?;
        let (revision, spec) = (stored.revision, stored.spec.json());
        let mut shown = json!({"name": name, "revision": revision, "spec": spec});
        if let Some(Fed { feed, .. }) = self.feeds.get(name) {
            let seen = feed.seen();
            // It changes nothing until an operator accepts that this is another database.
            let waits = seen.mismatch.is_some();
            shown["status"] = json!({"connected": seen.connected, "revision": seen.revision,
                "refused": seen.refused, "waits_for_accept": waits});
        }
        Some(shown)
    }
}

impl State {
    /// Opens what is kept in `directory`.
    pub fn open(directory: &Path) -> Result<Self, String> {
        let store = Store::open(directory)?;
        let model = store.load()?;
        let path = directory.join("stationmaster.key");
        let key = Key::open(&path).map_err(|problem| format!("{}: {problem}", path.display()))?;
        let key = Arc::new(key);
        let rules = Arc::<Rules>::default();
        for name in model.0.keys() {
            show(&rules, name, &Model::default(), &model)?;
        }
        let mut all = All {
            identity: store.identity()?,
            store,
            model,
            rules: rules.clone(),
            refusals: Refusals::default(),
            feeds: BTreeMap::new(),
            deletions: BTreeMap::new(),
            key: key.clone(),
        };
        all.deletions = all.store.deletions()?;
        for (name, stored) in &all.model.0 {
            if let Spec::Component(component) = &stored.spec {
                all.feeds.insert(name.clone(), all.feed(name, component)?);
            }
        }
        Ok(Self {
            all: Mutex::new(all),
            rules,
            name: component("stationmaster")?,
            key,
        })
    }

    /// Who stationmaster is, for what it signs.
    pub fn identity(&self) -> Identity {
        Identity {
            name: self.name.clone(),
            key: self.key.clone(),
        }
    }

    /// What components need, to know that something is from here.
    pub fn public_key(&self) -> &PublicKey {
        self.key.public()
    }

    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who sent this token.
    pub fn caller(&self, token: &str) -> Result<Caller, Refused> {
        self.rules.caller(token, &self.name)
    }

    /// What this caller should know, if it is a component.
    pub fn feed(&self, caller: &Name) -> Option<Feed> {
        self.all().feeds.get(caller).map(|fed| fed.feed.clone())
    }

    /// Lets a component take what is here, although it came from another state of this database, such
    /// as before a backup was restored.
    pub fn accept(&self, caller: &Name, own: &str) -> Result<Value, Problem> {
        let name = model::name("", Kind::Component, own).map_err(wrong)?;
        let all = self.all();
        all.allowed(caller, "stationmaster:AcceptComponent", &name)?;
        let fed = all.feeds.get(&name).ok_or(Refusal::Missing)?;
        if !fed.feed.accept() {
            let problem = "the component does not wait for this".into();
            return Err(Refusal::Conflict(problem).into());
        }
        Ok(all.show(&name).unwrap_or_default())
    }

    /// Ends all connections. Needed before the server can stop.
    pub fn close(&self) {
        for fed in self.all().feeds.values() {
            fed.feed.close();
        }
    }

    /// For after a backup was restored: components then wait until an operator accepts it.
    pub fn restored(&self) -> Result<(), String> {
        self.all().store.renew()
    }

    /// Makes or replaces something. Says whether it is new, and what is there now.
    pub fn put(
        &self,
        caller: &Name,
        tenant: &str,
        kind: Kind,
        own: &str,
        spec: Value,
    ) -> Result<(bool, Value), Problem> {
        let name = model::name(tenant, kind, own).map_err(wrong)?;
        let mut all = self.all();
        all.allowed(caller, &kind.action("Put"), &name)?;
        let spec = Spec::read(kind, spec).map_err(wrong)?;
        all.model.check_put(&name, &spec)?;
        let before = all.model.0.get(&name).map(|stored| &stored.spec);
        let is_new = before.is_none();
        // What the components keep for a tenant is under its name, and would go to the next.
        if is_new && kind == Kind::Tenant && all.store.was_there(&name).map_err(Problem::Failed)? {
            let problem = format!("there was a tenant {own} before, and a name is used only once");
            return Err(Refusal::Conflict(problem).into());
        }
        if before != Some(&spec) {
            let mut edits = vec![(name.clone(), Some(spec))];
            if is_new && kind == Kind::Tenant {
                let more = Model::new_tenant(own, caller).map_err(Problem::Failed)?;
                edits.extend(more.into_iter().map(|(name, spec)| (name, Some(spec))));
            }
            all.change(caller.as_str(), edits)
                .map_err(Problem::Failed)?;
        }
        let now = all.show(&name).unwrap_or_default();
        Ok((is_new, now))
    }

    pub fn get(
        &self,
        caller: &Name,
        tenant: &str,
        kind: Kind,
        own: &str,
    ) -> Result<Value, Problem> {
        let name = model::name(tenant, kind, own).map_err(wrong)?;
        let mut all = self.all();
        all.allowed(caller, &kind.action("Read"), &name)?;
        if kind == Kind::Tenant && tenant.is_empty() {
            all.settle().map_err(Problem::Failed)?;
            if let Some(deleting) = all.deleting(own) {
                return Ok(deleting);
            }
        }
        Ok(all.show(&name).ok_or(Refusal::Missing)?)
    }

    pub fn list(&self, caller: &Name, tenant: &str, kind: Kind) -> Result<Value, Problem> {
        let whole = format!("stationmaster:{tenant}:{}", kind.as_str());
        let whole: Name = whole.parse().map_err(wrong)?;
        let mut all = self.all();
        all.allowed(caller, &kind.action("Read"), &whole)?;
        let are = |name: &&Name| name.tenant() == tenant && name.kind() == kind.as_str();
        let names = all.model.0.keys().filter(are);
        let mut shown: Vec<Value> = names.filter_map(|name| all.show(name)).collect();
        if kind == Kind::Tenant && tenant.is_empty() {
            all.settle().map_err(Problem::Failed)?;
            let deleted = all.deletions.keys();
            shown.extend(deleted.filter_map(|tenant| all.deleting(tenant)));
        }
        Ok(shown.into())
    }

    pub fn delete(
        &self,
        caller: &Name,
        tenant: &str,
        kind: Kind,
        own: &str,
    ) -> Result<(), Problem> {
        let name = model::name(tenant, kind, own).map_err(wrong)?;
        let mut all = self.all();
        all.allowed(caller, &kind.action("Delete"), &name)?;
        if kind == Kind::Tenant {
            let problem = "deleting a tenant removes all it has: confirm it with `?confirm=` and \
                           its name";
            return Err(wrong(problem.into()));
        }
        let gone = all.model.check_delete(&name)?;
        let edits = gone.into_iter().map(|name| (name, None)).collect();
        all.change(caller.as_str(), edits).map_err(Problem::Failed)
    }

    /// Deletes a tenant with all that is in it, and has the components remove what they keep of it.
    /// `confirm` has to be its name. Gives it as it is while that goes on, or `None` once it is gone.
    pub fn delete_tenant(
        &self,
        caller: &Name,
        own: &str,
        confirm: &str,
    ) -> Result<Option<Value>, Problem> {
        let name = model::name("", Kind::Tenant, own).map_err(wrong)?;
        let mut all = self.all();
        all.allowed(caller, &Kind::Tenant.action("Delete"), &name)?;
        if confirm != own {
            let problem = format!("to delete the tenant {own}, confirm it with its name");
            return Err(wrong(problem));
        }
        if own == DEFAULT {
            let problem = "the tenant default cannot be deleted".into();
            return Err(Refusal::Conflict(problem).into());
        }
        if all.model.0.contains_key(&name) {
            let gone = all.model.check_delete(&name)?;
            let edits = gone.into_iter().map(|name| (name, None)).collect();
            all.save(caller.as_str(), edits, Some(own))
                .map_err(Problem::Failed)?;
        } else if !all.deletions.get(own).is_some_and(|d| !d.gone) {
            return Err(Refusal::Missing.into());
        }
        all.settle().map_err(Problem::Failed)?;
        Ok(all.deleting(own))
    }

    /// Looks at what the components say of the deletions that go on.
    pub fn settle(&self) {
        if let Err(problem) = self.all().settle() {
            error!("{problem}");
        }
    }

    /// The record of changes in a tenant, or of the installation.
    pub fn changes(&self, caller: &Name, tenant: &str, after: u64) -> Result<Value, Problem> {
        let record = format!("stationmaster:{tenant}:changes");
        let record: Name = record.parse().map_err(wrong)?;
        let all = self.all();
        all.allowed(caller, "stationmaster:ReadChanges", &record)?;
        // An earlier tenant of the same name may have been someone else's.
        let since = match tenant {
            "" => 0,
            _ => {
                let name = model::name("", Kind::Tenant, tenant).map_err(wrong)?;
                all.model.0.get(&name).ok_or(Refusal::Missing)?.revision
            }
        };
        let changes = all.store.changes(tenant, after.max(since));
        Ok(json!(changes.map_err(Problem::Failed)?))
    }

    /// Says whether someone may do something, and why.
    pub fn explain(&self, caller: &Name, question: &Question) -> Result<Value, Problem> {
        let Question {
            caller: other,
            action,
            resource,
            facts,
        } = question;
        let other = match other.contains(':') {
            true => other.parse(),
            false => model::name("", Kind::User, other),
        };
        let other: Name = other.map_err(wrong)?;
        let all = self.all();
        // The answer tells of the policies on both sides.
        all.allowed(caller, "stationmaster:Explain", resource)?;
        if !other.tenant().is_empty() && other.tenant() != resource.tenant() {
            all.allowed(caller, "stationmaster:Explain", &other)?;
        }
        if action.contains('*') {
            return Err(wrong("ask about one action, without `*`".into()));
        }
        catalog::check_action(action).map_err(wrong)?;
        catalog::check_resource(resource.as_str()).map_err(wrong)?;
        for fact in facts.keys() {
            catalog::check_fact(fact).map_err(wrong)?;
        }
        let facts: Vec<_> = facts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let decision = all.rules.decide(&Ask {
            caller: &other,
            action,
            resource,
            facts: &facts,
        });
        let mut answer = json!({"allowed": decision.allowed(), "reason": decision.to_string()});
        if let Decision::Allowed(rule) | Decision::Denied(rule) = &decision {
            answer["policy"] = json!(rule.policy);
            answer["statement"] = json!(rule.statement);
        }
        Ok(answer)
    }

    /// Lets the holder of a key manage the installation, and a tenant if one is named. This is for
    /// whoever has the machine: it asks nobody, and helps when nobody is left who may.
    pub fn add_operator(&self, own: &str, key: &str, tenant: Option<&str>) -> Result<Name, String> {
        key.parse::<PublicKey>()?;
        let name = model::name("", Kind::Account, own)?;
        let mut all = self.all();
        let (policy, spec) = Model::operator()?;
        let mut edits = vec![(policy, spec)];
        edits.push((
            name.clone(),
            Spec::Account(Account {
                key: key.into(),
                policies: vec!["operator".into()],
            }),
        ));
        if let Some(tenant) = tenant {
            let is_there = model::name("", Kind::Tenant, tenant)?;
            if !all.model.0.contains_key(&is_there) {
                return Err(format!("there is no tenant {tenant}"));
            }
            let first = Model::new_tenant(tenant, &name)?;
            for (thing, spec) in first {
                let before = all.model.0.get(&thing).map(|stored| &stored.spec);
                match (spec, before) {
                    (Spec::Group(mut group), Some(Spec::Group(Group { members, .. }))) => {
                        // Those who are in it stay.
                        let others = members.iter().filter(|member| **member != name.as_str());
                        group.members.extend(others.cloned());
                        edits.push((thing, Spec::Group(group)));
                    }
                    (spec, _) if thing.as_str().ends_with("/admin") => edits.push((thing, spec)),
                    (spec, None) if thing.as_str().ends_with(ADMINS) => edits.push((thing, spec)),
                    _ => {}
                }
            }
        }
        // One by one, as each has to fit what is there after the last.
        let mut new = all.model.clone();
        let mut changed: Vec<Edit> = Vec::new();
        for (name, spec) in edits {
            new.check_put(&name, &spec).map_err(|p| p.to_string())?;
            let before = new.0.get(&name).map(|stored| stored.spec == spec);
            if before != Some(true) {
                let stored = model::Stored {
                    spec: spec.clone(),
                    revision: 0,
                };
                new.0.insert(name.clone(), stored);
                changed.push((name, Some(spec)));
            }
        }
        if !changed.is_empty() {
            all.change("the machine itself", changed)?;
        }
        Ok(name)
    }

    /// How many there are of each kind, and the number of the last change.
    pub fn counts(&self) -> (Vec<(Kind, usize)>, u64) {
        let all = self.all();
        let of = |kind: Kind| {
            let names = all.model.0.keys();
            names.filter(|name| name.kind() == kind.as_str()).count()
        };
        let counts = Kind::ALL.map(|kind| (kind, of(kind))).to_vec();
        (counts, all.store.revision().unwrap_or(0))
    }
}

/// Brings the rules up to date with one thing.
fn show(rules: &Rules, name: &Name, old: &Model, new: &Model) -> Result<(), String> {
    let entry_in = |model: &Model| match model.0.get(name) {
        Some(stored) => entry(name, &stored.spec),
        None => Ok(None),
    };
    match (entry_in(old)?, entry_in(new)?) {
        (_, Some((known_as, entry))) => rules.set(&known_as, entry),
        (Some((known_as, _)), None) => {
            rules.remove(&known_as);
            Ok(())
        }
        (None, None) => Ok(()),
    }
}
