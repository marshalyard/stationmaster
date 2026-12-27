//! What stationmaster knows: tenants, identities and policies, and which of them fit together.

use std::collections::BTreeMap;
use std::fmt::{self, Display};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use telegraph::access::{Access, AppliesTo, Policy, Statement};
use telegraph::identity::{Name, PublicKey, Signer, Signers, SHORT};

use crate::catalog;

/// The kinds of things, as their names have them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    // In the order in which they can be made, as later ones can name earlier ones.
    Tenant,
    User,
    Policy,
    Role,
    Account,
    Group,
    Limit,
}

/// Where a kind of thing can be.
#[derive(PartialEq, Eq)]
enum Place {
    Installation,
    Tenant,
    Both,
}

impl Kind {
    pub const ALL: [Self; 7] = [
        Self::Tenant,
        Self::User,
        Self::Policy,
        Self::Role,
        Self::Account,
        Self::Group,
        Self::Limit,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tenant => "tenant",
            Self::User => "user",
            Self::Policy => "policy",
            Self::Role => "role",
            Self::Account => "account",
            Self::Group => "group",
            Self::Limit => "limit",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// Such as `stationmaster:PutPolicy`, for `Put`.
    pub fn action(self, verb: &str) -> String {
        let kind = self.as_str();
        let (first, rest) = kind.split_at(1);
        format!("stationmaster:{verb}{}{rest}", first.to_uppercase())
    }

    fn place(self) -> Place {
        match self {
            // A limit is above the tenant that it limits, so that the tenant cannot change it.
            Self::Tenant | Self::User | Self::Limit => Place::Installation,
            Self::Role => Place::Tenant,
            Self::Policy | Self::Account | Self::Group => Place::Both,
        }
    }
}

/// The name of a thing here, such as `stationmaster:shop:group/developers`.
pub fn name(tenant: &str, kind: Kind, own: &str) -> Result<Name, String> {
    let kind = kind.as_str();
    format!("stationmaster:{tenant}:{kind}/{own}").parse()
}

/// The kind and the last part of a name. `None` if it is of nothing that is kept here.
pub fn parts(name: &Name) -> Option<(Kind, &str)> {
    if name.component() != "stationmaster" {
        return None;
    }
    let (_, own) = name.as_str().split_once('/')?;
    Some((Kind::parse(name.kind())?, own))
}

/// What is written about a thing.
#[derive(Clone, Debug, PartialEq)]
pub enum Spec {
    Tenant(Empty),
    User(Empty),
    Policy(PolicySpec),
    Role(Role),
    Account(Account),
    Group(Group),
    Limit(Limit),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicySpec {
    /// A resource whose own policy this is. Without it, groups, roles and accounts can have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<Name>,
    pub statements: Vec<Statement>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub policies: Vec<String>,
    /// Who may have it, such as `roundhouse:shop:function/orders-*`.
    #[serde(default)]
    pub used_by: Vec<String>,
}

/// A program outside the platform, or an operator, with its own key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The public one.
    pub key: String,
    #[serde(default)]
    pub policies: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// Users, such as `mira`, and accounts by their whole name.
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub policies: Vec<String>,
}

/// What nobody in a tenant may do, whatever its policies say.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub statements: Vec<Statement>,
}

impl Spec {
    pub fn read(kind: Kind, value: Value) -> Result<Self, String> {
        fn read<T: DeserializeOwned>(value: Value) -> Result<T, String> {
            serde_json::from_value(value).map_err(|problem| problem.to_string())
        }
        Ok(match kind {
            Kind::Tenant => Self::Tenant(read(value)?),
            Kind::User => Self::User(read(value)?),
            Kind::Policy => Self::Policy(read(value)?),
            Kind::Role => Self::Role(read(value)?),
            Kind::Account => Self::Account(read(value)?),
            Kind::Group => Self::Group(read(value)?),
            Kind::Limit => Self::Limit(read(value)?),
        })
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Tenant(spec) | Self::User(spec) => json!(spec),
            Self::Policy(spec) => json!(spec),
            Self::Role(spec) => json!(spec),
            Self::Account(spec) => json!(spec),
            Self::Group(spec) => json!(spec),
            Self::Limit(spec) => json!(spec),
        }
    }

    /// The policies that it gives, by their short names.
    pub fn policies(&self) -> &[String] {
        match self {
            Self::Role(Role { policies, .. })
            | Self::Account(Account { policies, .. })
            | Self::Group(Group { policies, .. }) => policies,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub spec: Spec,
    pub revision: i64,
}

/// Why a change cannot be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// There is something wrong with it.
    Wrong(String),
    /// It does not fit what is there.
    Conflict(String),
    Missing,
}

impl Display for Refusal {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wrong(problem) | Self::Conflict(problem) => to.write_str(problem),
            Self::Missing => to.write_str("there is no such thing"),
        }
    }
}

/// What every tenant starts with, besides the group that holds `admin`.
const READY_MADE: [&str; 3] = ["admin", "developer", "viewer"];
pub const ADMINS: &str = "admins";

/// All things, by name.
#[derive(Clone, Default)]
pub struct Model(pub BTreeMap<Name, Stored>);

impl Model {
    /// Whether this can be saved.
    pub fn check_put(&self, name: &Name, spec: &Spec) -> Result<(), Refusal> {
        use Refusal::Wrong;
        let tenant = name.tenant();
        let Some((kind, own)) = parts(name) else {
            return Err(Wrong(format!("{name} is not kept here")));
        };
        match kind.place() {
            Place::Installation if !tenant.is_empty() => {
                return Err(Wrong(format!("a {} belongs to no tenant", kind.as_str())));
            }
            Place::Tenant if tenant.is_empty() => {
                return Err(Wrong(format!("a {} belongs to a tenant", kind.as_str())));
            }
            _ => {}
        }
        if !tenant.is_empty() {
            self.has_tenant(tenant)?;
        }
        for policy in spec.policies() {
            let policy = self::name(tenant, Kind::Policy, policy).map_err(Wrong)?;
            match self.0.get(&policy).map(|stored| &stored.spec) {
                Some(Spec::Policy(PolicySpec {
                    attached_to: None, ..
                })) => {}
                Some(_) => return Err(Wrong(format!("{policy} is the policy of a resource"))),
                None => return Err(Wrong(format!("there is no {policy}"))),
            }
        }
        match spec {
            Spec::Tenant(_) => {
                // It becomes a part of names, which is stricter than their end.
                let part = format!("stationmaster:{own}:policy/x").parse::<Name>();
                if part.is_err() || own.len() > 63 {
                    let rule = "has lower-case letters, digits and `-`, 63 at most";
                    return Err(Wrong(format!("the name of a tenant {rule}")));
                }
            }
            Spec::User(_) => {}
            Spec::Policy(policy) => {
                check_policy(name, spec).map_err(Wrong)?;
                if policy.attached_to.is_some() {
                    self.unused(name)?;
                }
            }
            Spec::Limit(_) => {
                self.has_tenant(own)?;
                check_policy(name, spec).map_err(Wrong)?;
            }
            Spec::Role(role) => {
                for user in &role.used_by {
                    check_user_pattern(user).map_err(Wrong)?;
                }
            }
            Spec::Account(account) => {
                let key: PublicKey = account.key.parse().map_err(Wrong)?;
                let same = |(other, stored): (&Name, &Stored)| {
                    let Spec::Account(account) = &stored.spec else {
                        return false;
                    };
                    other != name && account.key.parse().as_ref() == Ok(&key)
                };
                // A token names its key only, so a key has to belong to one.
                if self.0.iter().any(same) {
                    return Err(Wrong("another account has this key".into()));
                }
            }
            Spec::Group(group) => {
                for member in &group.members {
                    let member = member_name(member).map_err(Wrong)?;
                    if !self.0.contains_key(&member) {
                        return Err(Wrong(format!("there is no {member}")));
                    }
                    let own_tenant = member.tenant().is_empty() || member.tenant() == tenant;
                    if !own_tenant {
                        return Err(Wrong(format!("{member} belongs to another tenant")));
                    }
                }
            }
        }
        Ok(())
    }

    fn has_tenant(&self, tenant: &str) -> Result<(), Refusal> {
        let exists = name("", Kind::Tenant, tenant).is_ok_and(|name| self.0.contains_key(&name));
        if exists {
            Ok(())
        } else {
            Err(Refusal::Wrong(format!("there is no tenant {tenant}")))
        }
    }

    /// What goes when this is deleted: itself, and for a tenant what it started with.
    pub fn check_delete(&self, name: &Name) -> Result<Vec<Name>, Refusal> {
        if !self.0.contains_key(name) {
            return Err(Refusal::Missing);
        }
        let Some((kind, own)) = parts(name) else {
            return Err(Refusal::Missing);
        };
        let mut all = Vec::new();
        if kind == Kind::Tenant {
            for inside in self.0.keys().filter(|other| other.tenant() == own) {
                let ready_made = match parts(inside) {
                    Some((Kind::Policy, policy)) => READY_MADE.contains(&policy),
                    Some((Kind::Group, group)) => group == ADMINS,
                    _ => false,
                };
                if !ready_made {
                    let problem = format!("{own} still has {inside}");
                    return Err(Refusal::Conflict(problem));
                }
                all.push(inside.clone());
            }
            let limit = self::name("", Kind::Limit, own).map_err(Refusal::Wrong)?;
            all.extend(self.0.contains_key(&limit).then_some(limit));
        } else {
            self.unused(name)?;
        }
        all.push(name.clone());
        Ok(all)
    }

    /// Whether nothing names this policy, user or account.
    fn unused(&self, name: &Name) -> Result<(), Refusal> {
        let Some((kind, own)) = parts(name) else {
            return Ok(());
        };
        let names_it = |(other, stored): &(&Name, &Stored)| match (kind, &stored.spec) {
            (Kind::Policy, spec) => {
                other.tenant() == name.tenant() && spec.policies().iter().any(|p| p == own)
            }
            (Kind::User | Kind::Account, Spec::Group(group)) => {
                let is_it = |member: &String| member_name(member).as_ref() == Ok(name);
                group.members.iter().any(is_it)
            }
            _ => false,
        };
        match self.0.iter().find(names_it) {
            Some((user, _)) => Err(Refusal::Conflict(format!("{user} still names {name}"))),
            None => Ok(()),
        }
    }

    /// The things that a new tenant starts with. Whoever makes it can manage it.
    pub fn new_tenant(tenant: &str, maker: &Name) -> Result<Vec<(Name, Spec)>, String> {
        let all = format!("*:{tenant}:*");
        let statements = [
            json!([{"effect": "allow", "actions": ["*"], "resources": [all]}]),
            json!([{"effect": "allow", "resources": [all],
                "actions": ["pointsman:*", "roundhouse:*", "stationmaster:Read*",
                            "stationmaster:Explain", "stationmaster:PassRole"]}]),
            json!([{"effect": "allow", "resources": [all],
                "actions": ["*:Read*", "stationmaster:Explain"]}]),
        ];
        let mut made = Vec::new();
        for (policy, statements) in READY_MADE.into_iter().zip(statements) {
            let spec = Spec::read(Kind::Policy, json!({"statements": statements}))?;
            made.push((name(tenant, Kind::Policy, policy)?, spec));
        }
        let maker = maker.tenant().is_empty().then(|| maker.to_string());
        let admins = Spec::Group(Group {
            members: maker.into_iter().collect(),
            policies: vec!["admin".into()],
        });
        made.push((name(tenant, Kind::Group, ADMINS)?, admins));
        Ok(made)
    }

    /// The policy that lets an operator manage the installation. It gives nothing in a tenant.
    pub fn operator() -> Result<(Name, Spec), String> {
        let statements = json!([{"effect": "allow", "actions": ["*"], "resources": ["*::*"]}]);
        let spec = Spec::read(Kind::Policy, json!({"statements": statements}))?;
        Ok((name("", Kind::Policy, "operator")?, spec))
    }

    /// Those whose tokens are accepted.
    pub fn signers(&self) -> Signers {
        Signers::new(self.0.iter().filter_map(|(name, stored)| {
            let Spec::Account(account) = &stored.spec else {
                return None;
            };
            Some(Signer {
                name: name.clone(),
                key: account.key.parse().ok()?,
                speaks_for: Vec::new(),
                longest: SHORT,
            })
        }))
    }

    /// Brings what decides from `before` to this. Only what differs is touched, as making a policy
    /// ready takes a while.
    pub fn show(&self, access: &Access, before: &Self) -> Result<(), String> {
        for name in before.0.keys().filter(|name| !self.0.contains_key(name)) {
            if is_policy(name) {
                access.remove_policy(&inside(name)?);
            }
        }
        for (name, stored) in &self.0 {
            let is_new = before.0.get(name).map(|old| old.revision) != Some(stored.revision);
            if is_new && is_policy(name) {
                access.set_policy(&inside(name)?, &access_policy(name, &stored.spec)?)?;
            }
        }
        let (old, new) = (before.holds()?, self.holds()?);
        for name in old.keys().filter(|name| !new.contains_key(name)) {
            access.set_holds(name, []);
        }
        for (name, held) in new {
            if old.get(&name) != Some(&held) {
                access.set_holds(&name, held);
            }
        }
        Ok(())
    }

    /// The policies that each thing gives, and the groups that it is in.
    fn holds(&self) -> Result<BTreeMap<Name, Vec<Name>>, String> {
        let mut holds: BTreeMap<Name, Vec<Name>> = BTreeMap::new();
        for (name, Stored { spec, .. }) in &self.0 {
            for policy in spec.policies() {
                let policy = self::name(name.tenant(), Kind::Policy, policy)?;
                holds.entry(name.clone()).or_default().push(policy);
            }
            if let Spec::Group(group) = spec {
                for member in &group.members {
                    let groups = holds.entry(member_name(member)?).or_default();
                    groups.push(name.clone());
                }
            }
        }
        Ok(holds)
    }
}

fn is_policy(name: &Name) -> bool {
    matches!(parts(name), Some((Kind::Policy | Kind::Limit, _)))
}

/// What decides knows a limit as a policy inside the tenant, though the tenant does not own it.
fn inside(name: &Name) -> Result<Name, String> {
    match parts(name) {
        Some((Kind::Limit, tenant)) => self::name(tenant, Kind::Limit, "limit"),
        _ => Ok(name.clone()),
    }
}

/// `mira` is a user, and an account has its whole name.
pub fn member_name(member: &str) -> Result<Name, String> {
    if !member.contains(':') {
        return name("", Kind::User, member);
    }
    let name: Name = member.parse()?;
    match parts(&name) {
        Some((Kind::User | Kind::Account, _)) => Ok(name),
        _ => Err(format!("{member} is neither a user nor an account")),
    }
}

fn access_policy(name: &Name, spec: &Spec) -> Result<Policy, String> {
    let (applies_to, statements) = match spec {
        Spec::Policy(PolicySpec {
            attached_to: Some(resource),
            statements,
        }) => (AppliesTo::Resource(resource.clone()), statements),
        Spec::Policy(PolicySpec { statements, .. }) => (AppliesTo::Holders, statements),
        Spec::Limit(Limit { statements }) => (AppliesTo::Tenant, statements),
        _ => return Err(format!("{name} is not a policy")),
    };
    let statements = statements.clone();
    Ok(Policy {
        applies_to,
        statements,
    })
}

/// Whether a policy or a limit can be used, and names nothing that does not exist.
fn check_policy(name: &Name, spec: &Spec) -> Result<(), String> {
    let policy = access_policy(name, spec)?;
    if let AppliesTo::Resource(resource) = &policy.applies_to {
        catalog::check_resource(resource.as_str())?;
    }
    for (statement, number) in policy.statements.iter().zip(1..) {
        let known = catalog::check(statement);
        known.map_err(|problem| format!("statement {number}: {problem}"))?;
    }
    // What decides knows best what it can use.
    Access::default().set_policy(name, &policy)
}

/// A name in which the last part can have a `*`.
fn check_user_pattern(pattern: &str) -> Result<(), String> {
    let whole: Result<Name, _> = pattern.replace('*', "x").parse();
    let last = pattern
        .rsplit_once('/')
        .is_some_and(|(start, _)| !start.contains('*'));
    if whole.is_ok() && last {
        Ok(())
    } else {
        let example = "roundhouse:shop:function/orders-*";
        Err(format!("`{pattern}` is not a caller like {example}"))
    }
}
