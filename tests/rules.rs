//! What may be stored, who may change it, and attempts to get around that.

use serde_json::{json, Value};
use stationmaster::model::{Kind, Refusal};
use stationmaster::state::{Problem, Question, State};
use telegraph::identity::Name;

const OPS: &str = "stationmaster::account/ops";
const MIRA: &str = "stationmaster::user/mira";
const EVE: &str = "stationmaster::user/eve";
const CI: &str = "stationmaster:shop:account/ci";

fn name(text: &str) -> Name {
    text.parse().unwrap()
}

fn key(digit: char) -> String {
    digit.to_string().repeat(64)
}

struct Station {
    state: State,
    directory: tempfile::TempDir,
}

type Done = Result<Value, Problem>;

impl Station {
    /// With an operator, who made the tenants `shop` and `billing`, and the users mira and eve. Mira
    /// develops in `shop`.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let state = State::open(directory.path()).unwrap();
        state.add_operator("ops", &key('a'), None).unwrap();
        let station = Self { state, directory };
        for thing in ["tenant/shop", "tenant/billing", "user/mira", "user/eve"] {
            station.put(OPS, thing, json!({})).unwrap();
        }
        let developers = json!({"members": ["mira"], "policies": ["developer"]});
        station
            .put(OPS, "shop:group/developers", developers)
            .unwrap();
        station
    }

    fn reopened(self) -> Self {
        let Self { state, directory } = self;
        drop(state);
        let state = State::open(directory.path()).unwrap();
        Self { state, directory }
    }

    /// `what` is such as `shop:group/developers`, or `user/mira`.
    fn put(&self, caller: &str, what: &str, spec: Value) -> Done {
        let (tenant, kind, own) = split(what);
        let done = self.state.put(&name(caller), tenant, kind, own, spec);
        done.map(|(_, now)| now)
    }

    fn get(&self, caller: &str, what: &str) -> Done {
        let (tenant, kind, own) = split(what);
        self.state.get(&name(caller), tenant, kind, own)
    }

    fn delete(&self, caller: &str, what: &str) -> Result<(), Problem> {
        let (tenant, kind, own) = split(what);
        self.state.delete(&name(caller), tenant, kind, own)
    }

    fn delete_tenant(
        &self,
        caller: &str,
        tenant: &str,
        confirm: &str,
    ) -> Result<Option<Value>, Problem> {
        self.state.delete_tenant(&name(caller), tenant, confirm)
    }

    fn explain(&self, caller: &str, about: &str, action: &str, resource: &str) -> Done {
        let question = Question {
            caller: about.into(),
            action: action.into(),
            resource: name(resource),
            facts: Default::default(),
        };
        self.state.explain(&name(caller), &question)
    }

    fn may(&self, about: &str, action: &str, resource: &str) -> bool {
        self.state
            .put(&name(OPS), "", Kind::User, "nobody", json!({}))
            .unwrap();
        let by = if resource.starts_with("stationmaster::") {
            OPS
        } else {
            ADMIN
        };
        self.explain(by, about, action, resource).unwrap()["allowed"] == true
    }
}

/// The operator made the tenants, and so is in the admins of each.
const ADMIN: &str = OPS;

fn split(what: &str) -> (&str, Kind, &str) {
    let (tenant, rest) = what.split_once(':').unwrap_or(("", what));
    let (kind, own) = rest.split_once('/').unwrap();
    (tenant, Kind::parse(kind).unwrap(), own)
}

fn not_allowed<T: std::fmt::Debug>(done: Result<T, Problem>) {
    assert!(matches!(done, Err(Problem::NotAllowed(_))), "{done:?}");
}

/// That it is wrong, for a reason that contains this.
fn wrong<T: std::fmt::Debug>(done: Result<T, Problem>, reason: &str) {
    match done {
        Err(Problem::Refused(Refusal::Wrong(why))) if why.contains(reason) => {}
        other => panic!("{other:?} is not `{reason}`"),
    }
}

fn conflict<T: std::fmt::Debug>(done: Result<T, Problem>, reason: &str) {
    match done {
        Err(Problem::Refused(Refusal::Conflict(why))) if why.contains(reason) => {}
        other => panic!("{other:?} is not `{reason}`"),
    }
}

fn allow(action: &str, resource: &str) -> Value {
    json!({"statements": [{"effect": "allow", "actions": [action], "resources": [resource]}]})
}

fn deny(action: &str, resource: &str) -> Value {
    json!({"statements": [{"effect": "deny", "actions": [action], "resources": [resource]}]})
}

const RESIZE: &str = "roundhouse:shop:function/resize";
const IMAGES: &str = "goodshed:shop:repository/resize";
const CALL: &str = "roundhouse:CallFunction";
const ROUTE: &str = "gatehouse:shop:route/orders";

#[test]
fn everything_is_there_after_a_restart() {
    let station = Station::new();
    let before = station.get(OPS, "shop:group/developers").unwrap();
    let station = station.reopened();
    assert_eq!(station.get(OPS, "shop:group/developers").unwrap(), before);
    assert!(station.may(MIRA, CALL, RESIZE));
    assert!(!station.may(EVE, CALL, RESIZE));
}

#[test]
fn a_change_of_policy_counts_at_once() {
    let station = Station::new();
    assert!(station.may(MIRA, CALL, RESIZE));
    let refund = deny("roundhouse:*", RESIZE);
    station.put(OPS, "shop:policy/no-resize", refund).unwrap();
    assert!(station.may(MIRA, CALL, RESIZE));
    let both = json!({"members": ["mira"], "policies": ["developer", "no-resize"]});
    station.put(OPS, "shop:group/developers", both).unwrap();
    assert!(!station.may(MIRA, CALL, RESIZE));
    let answer = station.explain(OPS, "mira", CALL, RESIZE).unwrap();
    let expected = json!({"allowed": false, "policy": "stationmaster:shop:policy/no-resize",
        "statement": 1, "reason": "denied by stationmaster:shop:policy/no-resize, statement 1"});
    assert_eq!(answer, expected);
    station.delete(OPS, "shop:group/developers").unwrap();
    station
        .put(
            OPS,
            "shop:group/viewers",
            json!({"members": ["mira"], "policies": ["viewer"]}),
        )
        .unwrap();
    assert!(!station.may(MIRA, CALL, RESIZE));
    assert!(station.may(MIRA, "roundhouse:ReadFunction", RESIZE));
}

#[test]
fn the_ready_made_policies_give_what_they_say() {
    let station = Station::new();
    let accounts = [("admin", '1'), ("developer", '2'), ("viewer", '3')];
    for (policy, digit) in accounts {
        let account = json!({"key": key(digit), "policies": [policy]});
        station
            .put(OPS, &format!("shop:account/{policy}"), account)
            .unwrap();
    }
    for (action, resource, expected) in [
        ("roundhouse:ReadFunction", RESIZE, [true, true, true]),
        (
            "stationmaster:ReadChanges",
            "stationmaster:shop:changes",
            [true, true, true],
        ),
        ("stationmaster:Explain", RESIZE, [true, true, true]),
        (CALL, RESIZE, [true, true, false]),
        ("goodshed:PullImage", IMAGES, [true, true, true]),
        ("goodshed:PushImage", IMAGES, [true, true, false]),
        ("goodshed:DeleteImage", IMAGES, [true, true, false]),
        // Reading what a function logged. Not for a viewer, who may read everything else.
        ("logbook:SearchLines", RESIZE, [true, true, false]),
        (
            "goodshed:PullImage",
            "goodshed:billing:repository/resize",
            [false; 3],
        ),
        ("roundhouse:PutFunction", RESIZE, [true, true, false]),
        (
            "pointsman:PutSubscription",
            "pointsman:shop:subscription/s",
            [true, true, false],
        ),
        // Its second permission is that of an operator.
        (
            "pointsman:PutDestination",
            "pointsman:shop:destination/d",
            [true, true, false],
        ),
        ("signalbox:OpenOutside", "signalbox::outside", [false; 3]),
        ("signalbox:PutQuota", "signalbox::quota/shop", [false; 3]),
        ("signalbox:ReadUsage", "signalbox:shop:usage", [true; 3]),
        ("signalbox:ReadChanges", "signalbox:shop:changes", [true; 3]),
        ("gatehouse:CallRoute", ROUTE, [true, true, false]),
        ("gatehouse:PutRoute", ROUTE, [true, true, false]),
        ("gatehouse:DeleteRoute", ROUTE, [true, true, false]),
        ("gatehouse:ReadRoute", ROUTE, [true; 3]),
        ("gatehouse:SendToChannel", ROUTE, [true, true, false]),
        (
            "gatehouse:SendToChannel",
            "gatehouse:billing:route/orders",
            [false; 3],
        ),
        // Lets someone in who is not of this tenant.
        (
            "gatehouse:PutKey",
            "gatehouse:shop:key/acme",
            [true, false, false],
        ),
        (
            "gatehouse:DeleteKey",
            "gatehouse:shop:key/acme",
            [true, false, false],
        ),
        ("gatehouse:ReadKey", "gatehouse:shop:key/acme", [true; 3]),
        // Makes something public.
        ("gatehouse:OpenRoute", ROUTE, [true, false, false]),
        (
            "gatehouse:OpenRoute",
            "gatehouse:billing:route/orders",
            [false; 3],
        ),
        (
            "gatehouse:PutHost",
            "gatehouse::host/shop.example",
            [false; 3],
        ),
        (
            "pointsman:SendEvent",
            "pointsman:shop:events",
            [true, true, false],
        ),
        (
            "stationmaster:PassRole",
            "stationmaster:shop:role/r",
            [true, true, false],
        ),
        (
            "stationmaster:AssumeRole",
            "stationmaster:shop:role/r",
            [true, false, false],
        ),
        (
            "stationmaster:PutPolicy",
            "stationmaster:shop:policy/p",
            [true, false, false],
        ),
        (
            "stationmaster:PutGroup",
            "stationmaster:shop:group/admins",
            [true, false, false],
        ),
        (
            "stationmaster:PutAccount",
            "stationmaster:shop:account/ci",
            [true, false, false],
        ),
        // Nothing outside of the tenant.
        (CALL, "roundhouse:billing:function/f", [false; 3]),
        (
            "roundhouse:ReadFunction",
            "roundhouse:billing:function/f",
            [false; 3],
        ),
        (
            "stationmaster:PutLimit",
            "stationmaster::limit/shop",
            [false; 3],
        ),
        (
            "stationmaster:PutUser",
            "stationmaster::user/new",
            [false; 3],
        ),
    ] {
        let may = accounts.map(|(policy, _)| {
            station.may(
                &format!("stationmaster:shop:account/{policy}"),
                action,
                resource,
            )
        });
        assert_eq!(may, expected, "{action} {resource}");
    }
}

#[test]
fn an_operator_manages_the_installation_and_not_the_tenants() {
    let station = Station::new();
    station
        .state
        .add_operator("second", &key('b'), None)
        .unwrap();
    let second = "stationmaster::account/second";
    station.put(second, "user/new", json!({})).unwrap();
    station
        .put(second, "limit/shop", deny("*", RESIZE))
        .unwrap();
    for (action, installation, tenant) in [
        (
            "signalbox:OpenOutside",
            "signalbox::outside",
            "signalbox:shop:outside",
        ),
        (
            "signalbox:PutQuota",
            "signalbox::quota/shop",
            "signalbox:shop:quota/shop",
        ),
        (
            "signalbox:AcceptComponent",
            "signalbox::component/c",
            "signalbox:shop:component/c",
        ),
        (
            "gatehouse:PutHost",
            "gatehouse::host/h",
            "gatehouse:shop:host/h",
        ),
        ("gatehouse:OpenRoute", "gatehouse::route/r", ROUTE),
    ] {
        assert!(station.may(second, action, installation), "{action}");
        assert!(!station.may(second, action, tenant), "{action}");
    }
    not_allowed(station.get(second, "shop:policy/admin"));
    not_allowed(station.put(second, "shop:group/admins", json!({"members": [second]})));
    not_allowed(station.delete(second, "shop:group/developers"));
    // On the machine itself it can be given a tenant.
    station
        .state
        .add_operator("second", &key('b'), Some("shop"))
        .unwrap();
    station.get(second, "shop:policy/admin").unwrap();
    not_allowed(station.get(second, "billing:policy/admin"));
    // Those who were in the group still are.
    station.get(OPS, "shop:policy/admin").unwrap();
}

#[test]
fn a_locked_out_operator_can_return() {
    let station = Station::new();
    let nothing = json!({"members": [], "policies": []});
    station.put(OPS, "policy/no", deny("*", "*::*")).unwrap();
    station
        .put(OPS, "shop:policy/admin", deny("*", "*:shop:*"))
        .unwrap();
    let locked = json!({"key": key('a'), "policies": ["operator", "no"]});
    station.put(OPS, "account/ops", locked).unwrap();
    not_allowed(station.get(OPS, "user/mira"));
    not_allowed(station.put(OPS, "shop:group/admins", nothing));
    station
        .state
        .add_operator("ops", &key('c'), Some("shop"))
        .unwrap();
    station.get(OPS, "user/mira").unwrap();
    station.get(OPS, "shop:policy/admin").unwrap();
    let station = station.reopened();
    station.get(OPS, "user/mira").unwrap();
    // It changes nothing the second time.
    let revision = station.state.counts().1;
    station
        .state
        .add_operator("ops", &key('c'), Some("shop"))
        .unwrap();
    assert_eq!(station.state.counts().1, revision);
    let mistakes = [
        ("ops", "key", None),
        ("o/s", &key('d')[..], None),
        ("ops", &key('d'), Some("x")),
    ];
    for (own, key, tenant) in mistakes {
        assert!(
            station.state.add_operator(own, key, tenant).is_err(),
            "{own} {tenant:?}"
        );
    }
}

#[test]
fn nobody_gives_themselves_more() {
    let station = Station::new();
    // A developer, with everything that would make one an administrator.
    let all = allow("*", "*:shop:*");
    not_allowed(station.put(MIRA, "shop:policy/mine", all.clone()));
    not_allowed(station.put(MIRA, "shop:policy/developer", all));
    not_allowed(station.put(
        MIRA,
        "shop:group/admins",
        json!({"members": ["mira"], "policies": ["admin"]}),
    ));
    not_allowed(station.put(
        MIRA,
        "shop:group/new",
        json!({"members": ["mira"], "policies": ["admin"]}),
    ));
    not_allowed(station.put(
        MIRA,
        "shop:account/mine",
        json!({"key": key('9'), "policies": ["admin"]}),
    ));
    not_allowed(station.put(
        MIRA,
        "shop:role/r",
        json!({"policies": ["admin"], "used_by": []}),
    ));
    not_allowed(station.delete(MIRA, "shop:group/admins"));
    // An administrator of one tenant, elsewhere.
    let account = json!({"key": key('9'), "policies": ["admin"]});
    station.put(OPS, "shop:account/ci", account).unwrap();
    station
        .put(
            CI,
            "shop:policy/world",
            json!({"statements": [{"effect": "allow", "actions": ["*"],
        "resources": ["*::*", "*:billing:*", "*:shop:*"]}]}),
        )
        .unwrap();
    station
        .put(
            CI,
            "shop:account/ci",
            json!({"key": key('9'), "policies": ["admin", "world"]}),
        )
        .unwrap();
    not_allowed(station.put(CI, "billing:group/admins", json!({"members": [CI]})));
    not_allowed(station.get(CI, "billing:policy/admin"));
    not_allowed(station.put(CI, "limit/shop", deny("*", RESIZE)));
    not_allowed(station.delete(CI, "limit/shop"));
    not_allowed(station.put(CI, "policy/operator", allow("*", "*::*")));
    not_allowed(station.put(CI, "account/ops", json!({"key": key('9')})));
    not_allowed(station.put(CI, "tenant/mine", json!({})));
    not_allowed(station.delete(CI, "tenant/billing"));
    // Nor for others: the operator is in their group with a deny, which reaches only their tenant.
    station
        .put(CI, "shop:policy/no", deny("*", "*::*"))
        .unwrap();
    station
        .put(
            CI,
            "shop:group/trap",
            json!({"members": [OPS], "policies": ["no"]}),
        )
        .unwrap();
    station.put(OPS, "user/still-here", json!({})).unwrap();
}

#[test]
fn a_limit_holds_for_administrators() {
    let station = Station::new();
    assert!(station.may(OPS, CALL, RESIZE));
    station
        .put(OPS, "limit/shop", deny(CALL, "roundhouse:shop:*"))
        .unwrap();
    assert!(!station.may(OPS, CALL, RESIZE));
    assert!(!station.may(MIRA, CALL, RESIZE));
    assert!(station.may(MIRA, "roundhouse:ReadFunction", RESIZE));
    assert!(station.may(OPS, CALL, "roundhouse:billing:function/f"));
    // The tenant's own thing of a similar name changes nothing.
    wrong(
        station.put(OPS, "shop:limit/limit", deny(CALL, RESIZE)),
        "belongs to no tenant",
    );
    wrong(
        station.put(OPS, "limit/shop", allow(CALL, RESIZE)),
        "only deny",
    );
    wrong(
        station.put(OPS, "limit/nowhere", deny(CALL, RESIZE)),
        "no tenant nowhere",
    );
    let station = station.reopened();
    assert!(!station.may(OPS, CALL, RESIZE));
    station.delete(OPS, "limit/shop").unwrap();
    assert!(station.may(OPS, CALL, RESIZE));
}

#[test]
fn two_tenants_have_to_agree() {
    let station = Station::new();
    let account = json!({"key": key('9'), "policies": ["to-billing"]});
    let invoice = "roundhouse:billing:function/invoice";
    station
        .put(OPS, "shop:policy/to-billing", allow(CALL, invoice))
        .unwrap();
    station.put(OPS, "shop:account/ci", account).unwrap();
    assert!(!station.may(CI, CALL, invoice));
    let attached = json!({"attached_to": invoice, "statements": [
        {"effect": "allow", "actions": [CALL], "principals": ["stationmaster::tenant/shop"]}]});
    station
        .put(OPS, "billing:policy/shop-may", attached.clone())
        .unwrap();
    assert!(station.may(CI, CALL, invoice));
    station
        .put(OPS, "shop:account/ci", json!({"key": key('9')}))
        .unwrap();
    assert!(!station.may(CI, CALL, invoice));
    wrong(
        station.put(OPS, "shop:policy/theirs", attached),
        "another tenant",
    );
}

#[test]
fn only_what_exists_can_be_named() {
    let station = Station::new();
    let put = |what: &str, spec: Value| station.put(OPS, what, spec);
    wrong(
        put("shop:policy/p", allow("roundhouse:CalFunction", RESIZE)),
        "no action",
    );
    wrong(
        put("shop:policy/p", allow("roundhuose:*", RESIZE)),
        "no action",
    );
    wrong(
        put("shop:policy/p", allow(CALL, "roundhuose:shop:*")),
        "no component",
    );
    wrong(
        put("shop:policy/p", allow(CALL, "roundhouse:*:function/f")),
        "statement 1",
    );
    wrong(
        put("shop:policy/p", json!({"statements": []})),
        "no statements",
    );
    let mut odd = allow(CALL, RESIZE);
    odd["statements"][0]["conditions"] = json!({"event.typ": ["a"]});
    wrong(put("shop:policy/p", odd), "no condition `event.typ`");
    let mut odd = allow(CALL, RESIZE);
    odd["statement"] = json!([]);
    wrong(put("shop:policy/p", odd), "unknown field");
    wrong(
        put(
            "shop:policy/p",
            json!({"attached_to": "nothing:shop:x/y", "statements": [
        {"effect": "allow", "actions": [CALL], "principals": [CI]}]}),
        ),
        "no component",
    );
    wrong(
        put("shop:role/r", json!({"policies": ["none"]})),
        "there is no",
    );
    // Policies of the installation are not the tenant's.
    wrong(
        put("shop:role/r", json!({"policies": ["operator"]})),
        "there is no",
    );
    wrong(
        put(
            "shop:role/r",
            json!({"policies": [], "used_by": ["roundhouse:*:function/f"]}),
        ),
        "is not a caller",
    );
    put(
        "shop:role/r",
        json!({"policies": ["viewer"], "used_by": ["roundhouse:shop:function/*"]}),
    )
    .unwrap();
    wrong(
        put("shop:group/g", json!({"members": ["nobody"]})),
        "there is no",
    );
    wrong(
        put(
            "shop:group/g",
            json!({"members": ["stationmaster:shop:role/r"]}),
        ),
        "neither",
    );
    not_allowed(put("nowhere:group/g", json!({})));
    wrong(
        put("role/r", json!({"policies": []})),
        "belongs to a tenant",
    );
    wrong(put("shop:user/u", json!({})), "belongs to no tenant");
    for name in ["Shop", "a.b", "-shop", "shop-", "-", &"a".repeat(64)] {
        wrong(put(&format!("tenant/{name}"), json!({})), "lowercase");
    }
    wrong(put("user/a b", json!({})), "not a name");
    wrong(put("shop:account/a", json!({"key": "a"})), "64");
    wrong(
        put("shop:account/a", json!({"key": key('a')})),
        "another one",
    );
    put("billing:account/b", json!({"key": key('b')})).unwrap();
    wrong(
        put(
            "shop:group/g",
            json!({"members": ["stationmaster:billing:account/b"]}),
        ),
        "another tenant",
    );
    // Nothing of all this was stored.
    let changes = station.state.changes(&name(OPS), "shop", 0).unwrap();
    assert_eq!(changes.as_array().unwrap().len(), 6);
}

#[test]
fn what_is_named_cannot_go() {
    let station = Station::new();
    conflict(
        station.delete(OPS, "user/mira"),
        "group/developers still names",
    );
    conflict(
        station.delete(OPS, "shop:policy/developer"),
        "group/developers still names",
    );
    conflict(station.delete(OPS, "account/ops"), "still names");
    let attached = json!({"attached_to": RESIZE, "statements": [
        {"effect": "allow", "actions": [CALL], "principals": [MIRA]}]});
    conflict(
        station.put(OPS, "shop:policy/developer", attached.clone()),
        "still names",
    );
    station.put(OPS, "shop:policy/attached", attached).unwrap();
    wrong(
        station.put(OPS, "shop:role/r", json!({"policies": ["attached"]})),
        "policy of a resource",
    );
    wrong(station.delete(OPS, "tenant/shop"), "confirm");
    let missing = Err(Problem::Refused(Refusal::Missing));
    assert_eq!(station.delete(OPS, "shop:group/none"), missing);
}

#[test]
fn every_change_is_recorded() {
    let station = Station::new();
    let last = station.state.counts().1;
    let one = json!({"members": [], "policies": []});
    station
        .put(MIRA, "shop:group/developers", one.clone())
        .unwrap_err();
    station
        .put(OPS, "shop:group/developers", one.clone())
        .unwrap();
    // The same again is no change.
    station
        .put(OPS, "shop:group/developers", one.clone())
        .unwrap();
    station.delete(OPS, "shop:group/developers").unwrap();
    let changes = station.state.changes(&name(OPS), "shop", last).unwrap();
    let changes = changes.as_array().unwrap();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0]["who"], OPS);
    assert_eq!(changes[0]["name"], "stationmaster:shop:group/developers");
    assert_eq!(changes[0]["before"]["members"], json!(["mira"]));
    assert_eq!(changes[0]["after"], one);
    assert_eq!(changes[1]["after"], Value::Null);
    assert_eq!(changes[1]["revision"], last + 2);
    assert!(changes[0]["at"].as_str().unwrap().ends_with('Z'));
    not_allowed(station.state.changes(&name(EVE), "shop", 0));
    not_allowed(station.state.changes(&name(MIRA), "", 0));
}

#[test]
fn the_name_of_a_deleted_tenant_is_not_used_again() {
    let station = Station::new();
    station.delete_tenant(OPS, "billing", "billing").unwrap();
    // What other components still keep under the name would go to whoever got it.
    conflict(
        station.put(OPS, "tenant/billing", json!({})),
        "was a tenant",
    );
    let station = station.reopened();
    conflict(
        station.put(OPS, "tenant/billing", json!({})),
        "was a tenant",
    );
    let missing = Err(Problem::Refused(Refusal::Missing));
    assert_eq!(station.get(OPS, "tenant/billing"), missing);
    // A name that begins the same is another one, and one that is there can be put again.
    station.put(OPS, "tenant/billing2", json!({})).unwrap();
    station.put(OPS, "tenant/bill", json!({})).unwrap();
    station.put(OPS, "tenant/shop", json!({})).unwrap();
}

#[test]
fn a_new_tenant_does_not_see_an_earlier_one() {
    let station = Station::new();
    station
        .put(OPS, "billing:policy/secret-plan", deny("*", "*:billing:*"))
        .unwrap();
    station.delete(OPS, "billing:policy/secret-plan").unwrap();
    station.delete_tenant(OPS, "billing", "billing").unwrap();
    // As in a database from before a name was used only once.
    let Station { state, directory } = station;
    drop(state);
    let db = rusqlite::Connection::open(directory.path().join("stationmaster.db")).unwrap();
    db.execute_batch("UPDATE changes SET name = name || '-' WHERE name LIKE '%tenant/billing';")
        .unwrap();
    drop(db);
    let state = State::open(directory.path()).unwrap();
    let station = Station { state, directory };
    station.put(OPS, "tenant/billing", json!({})).unwrap();
    let changes = station.state.changes(&name(OPS), "billing", 0).unwrap();
    assert_eq!(changes.as_array().unwrap().len(), 4);
    assert!(!changes.to_string().contains("secret-plan"));
}

#[test]
fn a_tenant_is_deleted_with_all_that_is_in_it() {
    let station = Station::new();
    let account = json!({"key": key('b'), "policies": ["developer"]});
    station
        .put(OPS, "shop:account/ci", account.clone())
        .unwrap();
    station
        .put(OPS, "shop:policy/own", allow(CALL, RESIZE))
        .unwrap();
    station
        .put(OPS, "shop:role/runs", json!({"policies": ["own"]}))
        .unwrap();
    station
        .put(OPS, "limit/shop", deny("*", "*:shop:*"))
        .unwrap();
    station.put(OPS, "tenant/shop2", json!({})).unwrap();
    station
        .put(OPS, "limit/shop2", deny("goodshed:*", "*:shop2:*"))
        .unwrap();
    let before = station.state.counts().1;

    let gone = station.delete_tenant(OPS, "shop", "shop").unwrap();
    // Nothing keeps anything of it, so it is gone at once.
    assert_eq!(gone, None);
    let missing = Err(Problem::Refused(Refusal::Missing));
    for thing in ["tenant/shop", "limit/shop"] {
        assert_eq!(station.get(OPS, thing), missing, "{thing}");
    }
    // Nobody may anything there any more, as the policies went with the rest.
    for thing in [
        "shop:account/ci",
        "shop:policy/own",
        "shop:role/runs",
        "shop:group/developers",
        "shop:policy/admin",
    ] {
        not_allowed(station.get(OPS, thing));
    }
    for thing in ["tenant/shop2", "limit/shop2", "user/mira"] {
        station.get(OPS, thing).unwrap();
    }
    station.get(OPS, "shop2:policy/admin").unwrap();
    // Its key can be given to another, and nothing can be made in it.
    station.put(OPS, "billing:account/ci", account).unwrap();
    not_allowed(station.put(OPS, "shop:account/ci", json!({"key": key('c')})));
    wrong(
        station.put(OPS, "limit/shop", deny("*", "*:shop:*")),
        "no tenant shop",
    );
    conflict(station.put(OPS, "tenant/shop", json!({})), "was a tenant");
    let changes = station.state.changes(&name(OPS), "", before).unwrap();
    let changes = changes.to_string();
    assert!(
        changes.contains("stationmaster::deletion/shop"),
        "{changes}"
    );

    let station = station.reopened();
    conflict(station.put(OPS, "tenant/shop", json!({})), "was a tenant");
    assert_eq!(station.get(OPS, "tenant/shop"), missing);
    assert_eq!(
        station.delete_tenant(OPS, "shop", "shop"),
        Err(Problem::Refused(Refusal::Missing))
    );
}

#[test]
fn a_tenant_is_only_deleted_when_it_is_named_again_by_one_who_may() {
    let station = Station::new();
    let account = json!({"key": key('b'), "policies": ["admin"]});
    station.put(OPS, "shop:account/ci", account).unwrap();
    station.put(OPS, "tenant/default", json!({})).unwrap();
    let before = station.state.counts().1;
    for confirm in ["", "Shop", "shop2", "billing", "shop "] {
        wrong(station.delete_tenant(OPS, "shop", confirm), "confirm");
    }
    // Also its own administrators may not.
    for caller in [CI, MIRA, EVE] {
        not_allowed(station.delete_tenant(caller, "shop", "shop"));
    }
    conflict(
        station.delete_tenant(OPS, "default", "default"),
        "cannot be deleted",
    );
    assert_eq!(
        station.delete_tenant(OPS, "none", "none"),
        Err(Problem::Refused(Refusal::Missing))
    );
    assert_eq!(station.state.counts().1, before);
    station.get(OPS, "shop:account/ci").unwrap();
}

#[test]
fn explaining_needs_a_permission_too() {
    let station = Station::new();
    station.explain(MIRA, EVE, CALL, RESIZE).unwrap();
    not_allowed(station.explain(EVE, EVE, CALL, RESIZE));
    let there = "roundhouse:billing:function/f";
    not_allowed(station.explain(MIRA, MIRA, CALL, there));
    // It would tell of the policies of the caller's tenant.
    station
        .put(OPS, "billing:account/b", json!({"key": key('b')}))
        .unwrap();
    not_allowed(station.explain(MIRA, "stationmaster:billing:account/b", CALL, RESIZE));
    wrong(
        station.explain(OPS, MIRA, "roundhouse:*", RESIZE),
        "without `*`",
    );
    wrong(
        station.explain(OPS, MIRA, "roundhouse:Cal", RESIZE),
        "no action",
    );
}

#[test]
fn a_list_holds_only_what_was_asked_for() {
    let station = Station::new();
    let list = |caller: &str, tenant, kind| station.state.list(&name(caller), tenant, kind);
    let groups = list(MIRA, "shop", Kind::Group).unwrap();
    let names: Vec<_> = groups
        .as_array()
        .unwrap()
        .iter()
        .map(|g| &g["name"])
        .collect();
    let shop = "stationmaster:shop:group";
    assert_eq!(
        names,
        [&format!("{shop}/admins"), &format!("{shop}/developers")]
    );
    not_allowed(list(EVE, "shop", Kind::Group));
    not_allowed(list(MIRA, "billing", Kind::Group));
    not_allowed(list(MIRA, "", Kind::User));
    not_allowed(list(MIRA, "", Kind::Limit));
}

#[test]
fn only_an_operator_adds_components() {
    let station = Station::new();
    let new = |digit| json!({"component": "roundhouse", "key": key(digit)});
    station.put(OPS, "component/roundhouse", new('e')).unwrap();
    not_allowed(station.put(MIRA, "component/mine", new('f')));
    // An administrator of a tenant is no operator.
    let account = json!({"key": key('9'), "policies": ["admin"]});
    station.put(OPS, "shop:account/ci", account).unwrap();
    not_allowed(station.put(CI, "component/roundhouse", new('f')));
    not_allowed(station.state.accept(&name(CI), "roundhouse"));
    conflict(
        station.state.accept(&name(OPS), "roundhouse"),
        "does not wait",
    );
    wrong(
        station.put(OPS, "component/stationmaster", new('f')),
        "itself",
    );
    wrong(station.put(OPS, "shop:component/c", new('f')), "no tenant");
    wrong(station.put(OPS, "component/c", new('9')), "has this key");
    let odd = json!({"component": "depot", "key": key('f')});
    wrong(station.put(OPS, "component/c", odd), "not a component");
    // Only a component has a feed.
    assert!(station
        .state
        .feed(&name("stationmaster::component/roundhouse"))
        .is_some());
    assert!(station.state.feed(&name(OPS)).is_none());
}

#[test]
fn a_database_of_the_first_version_is_brought_up_to_date() {
    let station = Station::new();
    let Station { state, directory } = station;
    drop(state);
    let db = rusqlite::Connection::open(directory.path().join("stationmaster.db")).unwrap();
    db.execute_batch(
        "DROP TABLE meta; DROP TABLE deletions; DROP TABLE removed; PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(db);
    let state = State::open(directory.path()).unwrap();
    let station = Station { state, directory };
    station.get(OPS, "shop:group/developers").unwrap();
    let Station { state, directory } = station;
    drop(state);
    let db = rusqlite::Connection::open(directory.path().join("stationmaster.db")).unwrap();
    db.execute_batch("PRAGMA user_version = 4;").unwrap();
    drop(db);
    let newer = State::open(directory.path()).err().unwrap();
    assert!(newer.contains("newer version"), "{newer}");
}

#[test]
fn a_tenant_from_before_a_rule_for_names_goes_on() {
    let Station { state, directory } = Station::new();
    drop(state);
    // As an earlier version made it.
    let db = rusqlite::Connection::open(directory.path().join("stationmaster.db")).unwrap();
    db.execute_batch(
        "INSERT INTO things SELECT replace(name, 'shop', 'shop-'),
             replace(spec, ':shop:', ':shop-:'), revision FROM things WHERE name LIKE '%shop%';",
    )
    .unwrap();
    drop(db);
    let state = State::open(directory.path()).unwrap();
    let station = Station { state, directory };
    // The file that it was made with can be applied again, and what is in it can change.
    station.put(OPS, "tenant/shop-", json!({})).unwrap();
    let account = json!({"key": key('c'), "policies": ["developer"]});
    station.put(OPS, "shop-:account/ci", account).unwrap();
    let ci = "stationmaster:shop-:account/ci";
    let station = station.reopened();
    assert!(station.may(ci, CALL, "roundhouse:shop-:function/f"));
    assert!(!station.may(ci, CALL, RESIZE));
    for thing in ["account/ci", "group/developers"] {
        station.delete(OPS, &format!("shop-:{thing}")).unwrap();
    }
    station.delete_tenant(OPS, "shop-", "shop-").unwrap();
    // Gone is gone.
    wrong(station.put(OPS, "tenant/shop-", json!({})), "lowercase");
}

#[test]
fn one_file_has_one_stationmaster() {
    let station = Station::new();
    let second = State::open(station.directory.path()).err().unwrap();
    assert!(
        second.contains("another stationmaster is using it"),
        "{second}"
    );
}

#[test]
fn many_changes_end_as_a_fresh_start_does() {
    let station = Station::new();
    let mut seed = 7_u64;
    let mut any = |below: u64| {
        // A xorshift generator: the same numbers each time.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    for _ in 0..600 {
        let (which, target) = (any(4), format!("roundhouse:shop:function/f{}", any(3)));
        let what = match any(3) {
            0 => {
                let make = if any(3) == 0 { deny } else { allow };
                (format!("shop:policy/p{which}"), make(CALL, &target))
            }
            1 if any(4) == 0 => (String::from("limit/shop"), deny(CALL, &target)),
            _ => {
                let members: &[&str] =
                    [&["mira"][..], &["eve"], &["eve", "mira"], &[]][any(4) as usize];
                let policies = [format!("p{}", any(4))];
                let group = json!({"members": members, "policies": policies});
                (format!("shop:group/g{which}"), group)
            }
        };
        // Some are refused, such as a policy that is still named.
        let _ = match any(3) {
            0 => station.delete(OPS, &what.0),
            _ => station.put(OPS, &what.0, what.1).map(|_| ()),
        };
    }
    let all = |station: &Station| -> Vec<Value> {
        let who = [MIRA, EVE, OPS].into_iter();
        let each = who
            .flat_map(|who| (0..3).map(move |f| (who, format!("roundhouse:shop:function/f{f}"))));
        each.map(|(who, f)| station.explain(OPS, who, CALL, &f).unwrap())
            .collect()
    };
    let before = all(&station);
    let (yes, no) = before
        .iter()
        .partition::<Vec<_>, _>(|answer| answer["allowed"] == true);
    assert!(!yes.is_empty() && !no.is_empty(), "{before:?}");
    assert_eq!(all(&station.reopened()), before);
}

#[test]
#[ignore = "prints how long a change takes"]
fn measure() {
    let station = Station::new();
    for count in [10, 100, 1000] {
        for i in 0..count {
            station
                .put(OPS, &format!("shop:policy/p{i}"), allow(CALL, RESIZE))
                .unwrap();
        }
        let start = std::time::Instant::now();
        for i in 0..20 {
            let spec = if i % 2 == 0 {
                deny(CALL, RESIZE)
            } else {
                allow(CALL, RESIZE)
            };
            station.put(OPS, "shop:policy/p0", spec).unwrap();
        }
        println!("{count} policies: {:?} a change", start.elapsed() / 20);
    }
}
