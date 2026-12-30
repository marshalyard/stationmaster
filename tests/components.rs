//! Components that connect to the real program, with the guard that they all share.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use telegraph::access::Ask;
use telegraph::connection::Times;
use telegraph::guard::{component, Guard, Settings};
use telegraph::identity::{Identity, Key, Name, SHORT};
use telegraph::metrics::Text;
use tokio::task::JoinHandle;

use common::{failed, ok, Station};

const CALL: &str = "roundhouse:CallFunction";
const SEND: &str = "pointsman:SendEvent";
const RESIZE: &str = "roundhouse:shop:function/resize";
const EVENTS: &str = "pointsman:shop:events";
const TIMES: Times = Times {
    heartbeat: Duration::from_millis(100),
    silence: Duration::from_secs(45),
    retry: Duration::from_millis(200),
    reconnect: (Duration::from_millis(10), Duration::from_millis(100)),
};

/// It says nothing for so long that it would not notice by itself that it was cut off.
const QUIET: Times = Times {
    heartbeat: Duration::from_secs(600),
    silence: Duration::from_secs(900),
    ..TIMES
};

fn name(text: &str) -> Name {
    text.parse().unwrap()
}

struct Component {
    kind: &'static str,
    guard: Guard,
    run: JoinHandle<()>,
    storage: PathBuf,
}

impl Component {
    async fn new(station: &Station, kind: &'static str) -> Self {
        Self::with(station, kind, TIMES).await
    }

    async fn with(station: &Station, kind: &'static str, times: Times) -> Self {
        let storage = PathBuf::from(station.path(kind));
        std::fs::create_dir_all(&storage).unwrap();
        let settings = Settings {
            url: format!("http://{}", station.address).parse().unwrap(),
            public_key: station.public_key().parse().unwrap(),
            name: None,
            max_age: None,
        };
        let opened = Guard::open(kind, &settings, &storage, times).await;
        let (guard, run) = opened.unwrap();
        let run = tokio::spawn(run);
        Self {
            kind,
            guard,
            run,
            storage,
        }
    }

    /// As an operator adds it.
    fn document(&self) -> String {
        let key = self.guard.identity().key.public();
        let kind = self.kind;
        format!("kind: Component\nname: {kind}\ncomponent: {kind}\nkey: '{key}'\n---\n")
    }

    /// The status for a request of `who`.
    fn asked(&self, who: &Identity, action: &str, resource: &str) -> u16 {
        let mut headers = who.headers(&component(self.kind).unwrap());
        let caller = match self.guard.caller(&mut headers, false) {
            Ok(caller) => caller,
            Err(refusal) => return refusal.status().as_u16(),
        };
        let resource = name(resource);
        let ask = Ask {
            caller: &caller,
            action,
            resource: &resource,
            facts: &[("event.source", "/shop/web")],
        };
        let allowed = self.guard.allow(&ask, None);
        allowed.map_or_else(|refusal| refusal.status().as_u16(), |()| 200)
    }

    fn connected(&self) -> bool {
        let mut text = Text::default();
        self.guard.metrics("x", &mut text);
        text.finish().contains("x_stationmaster_connected 1")
    }

    fn copy(&self) -> String {
        std::fs::read_to_string(self.storage.join("stationmaster.json")).unwrap_or_default()
    }
}

impl Drop for Component {
    fn drop(&mut self) {
        self.run.abort();
    }
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let start = Instant::now();
    while !holds() {
        assert!(start.elapsed() < Duration::from_secs(30), "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn account(station: &Station, own: &str) -> (Identity, String) {
    let file = format!("{own}.key");
    let key = ok(&station.command(&["key", &station.path(&file)]));
    let identity = Identity {
        name: name(&format!("stationmaster:shop:account/{own}")),
        key: Arc::new(Key::open(&PathBuf::from(station.path(&file))).unwrap()),
    };
    let key = key.trim();
    let start = format!("kind: Account\nname: {own}\ntenant: shop\nkey: '{key}'\n");
    (identity, start)
}

const POLICIES: &str = "kind: Tenant
name: shop
---
kind: Policy
name: call
tenant: shop
statements: [{ effect: allow, actions: ['roundhouse:CallFunction'], resources: ['roundhouse:shop:*'] }]
---
kind: Policy
name: send
tenant: shop
statements: [{ effect: allow, actions: ['pointsman:SendEvent'], resources: ['pointsman:shop:events'] }]
---
";

#[tokio::test(flavor = "multi_thread")]
async fn components_learn_of_changes_and_go_on_alone() {
    let mut station = Station::new();
    let roundhouse = Component::new(&station, "roundhouse").await;
    let pointsman = Component::new(&station, "pointsman").await;
    let (ci, start) = account(&station, "ci");
    let both = format!("{start}policies: [call, send]\n---\n");
    // Nobody has added them yet.
    assert_eq!(roundhouse.asked(&ci, CALL, RESIZE), 503);
    let documents = format!(
        "{POLICIES}{both}{}{}",
        roundhouse.document(),
        pointsman.document()
    );
    ok(&station.apply(&documents));
    until("a call", || roundhouse.asked(&ci, CALL, RESIZE) == 200).await;
    until("an event", || pointsman.asked(&ci, SEND, EVENTS) == 200).await;

    // pointsman signs for its destinations, and roundhouse knows its key.
    let destination = Identity {
        name: name("pointsman:shop:destination/resize"),
        ..pointsman.guard.identity().clone()
    };
    let token = pointsman.guard.identity().token(
        &destination.name,
        &[&component("roundhouse").unwrap()],
        SHORT,
    );
    // It hears of that key at about the time at which pointsman connects.
    until("pointsman is known", || {
        let token = token.parse().unwrap();
        let mut headers = http::HeaderMap::from_iter([(telegraph::identity::HEADER, token)]);
        roundhouse.guard.caller(&mut headers, false).ok() == Some(destination.name.clone())
    })
    .await;

    // Each has only the policies that concern it.
    until("both copies", || {
        roundhouse.copy().contains("policy/call") && pointsman.copy().contains("policy/send")
    })
    .await;
    let has = |c: &Component, policy: &str| {
        c.copy()
            .contains(&format!("\"name\":\"stationmaster:shop:policy/{policy}\""))
    };
    assert!(has(&roundhouse, "call") && !has(&roundhouse, "send"));
    assert!(has(&pointsman, "send") && !has(&pointsman, "call"));

    // A policy that no longer concerns one is taken back there.
    ok(&station.apply("kind: Policy\nname: call\ntenant: shop\nstatements: [{ effect: allow, actions: ['pointsman:*'], resources: ['pointsman:shop:*'] }]\n"));
    until("the call is refused", || {
        roundhouse.asked(&ci, CALL, RESIZE) == 403
    })
    .await;
    until("it is gone", || {
        !has(&roundhouse, "call") && has(&pointsman, "call")
    })
    .await;

    // With stationmaster stopped.
    station.stop();
    assert_eq!(pointsman.asked(&ci, SEND, EVENTS), 200);
    let address = station.address.clone();
    station.start_at(&address);
    ok(&station.apply(&format!("{}policies: []\n", account(&station, "ci").1)));
    until("the change after a restart", || {
        pointsman.asked(&ci, SEND, EVENTS) == 403
    })
    .await;
    until("the report", || {
        let shown = station
            .send("GET", "/v1/component/pointsman", &station.ops(), "")
            .1;
        shown.contains("\"connected\":true") && shown.contains("\"refused\":[]")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_whose_key_was_replaced_is_cut_off() {
    let station = Station::new();
    let roundhouse = Component::with(&station, "roundhouse", QUIET).await;
    let (ci, start) = account(&station, "ci");
    let documents = format!(
        "{POLICIES}{start}policies: [call]\n---\n{}",
        roundhouse.document()
    );
    ok(&station.apply(&documents));
    until("a call", || roundhouse.asked(&ci, CALL, RESIZE) == 200).await;
    let other = "c".repeat(64);
    ok(&station.apply(&format!(
        "kind: Component\nname: roundhouse\ncomponent: roundhouse\nkey: '{other}'\n"
    )));
    ok(&station.apply(&format!("{start}policies: []\n")));
    until("it is cut off", || !roundhouse.connected()).await;
    // It hears nothing more: this would arrive within milliseconds.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(roundhouse.asked(&ci, CALL, RESIZE), 200);
    // An account cannot take its place.
    for path in [
        "/v1/connect?nonce=0123456789abcdef0123456789abcdef",
        "/v1/report",
    ] {
        assert_eq!(station.send("GET", path, &station.ops(), "").0, 403);
        assert_eq!(station.send("GET", path, "", "").0, 401);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_backup_is_restored_an_operator_decides() {
    let mut station = Station::new();
    let roundhouse = Component::new(&station, "roundhouse").await;
    let (ci, start) = account(&station, "ci");
    ok(&station.apply(&format!(
        "{POLICIES}{start}policies: []\n---\n{}",
        roundhouse.document()
    )));
    until("no call", || roundhouse.asked(&ci, CALL, RESIZE) == 403).await;
    let address = station.address.clone();
    station.stop();
    let (data, backup) = (station.path("data"), station.path("backup"));
    let copy = |from: &str, to: &str| {
        let _ = std::fs::remove_dir_all(to);
        let copied = std::process::Command::new("cp")
            .args(["-R", from, to])
            .status();
        assert!(copied.unwrap().success());
    };
    copy(&data, &backup);
    station.start_at(&address);
    ok(&station.apply(&format!("{start}policies: [call]\n")));
    until("a call", || roundhouse.asked(&ci, CALL, RESIZE) == 200).await;
    station.stop();

    copy(&backup, &data);
    let config = station.path("config.yaml");
    ok(&station.command(&["restored", &config]));
    // It changes so much that its numbers are higher than before, which alone would look right.
    station.start();
    for i in 0..3 {
        ok(&station.apply(&format!("kind: Tenant\nname: t{i}\n")));
    }
    station.stop();
    station.start_at(&address);
    let waits = |station: &Station| {
        let shown = station
            .send("GET", "/v1/component/roundhouse", &station.ops(), "")
            .1;
        shown.contains("\"waits_for_accept\":true")
    };
    until("it waits", || waits(&station)).await;
    assert_eq!(roundhouse.asked(&ci, CALL, RESIZE), 200);
    ok(&station.command(&["accept", "roundhouse"]));
    until("what the backup says", || {
        roundhouse.asked(&ci, CALL, RESIZE) == 403
    })
    .await;
    assert!(failed(&station.command(&["accept", "roundhouse"])).contains("409"));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_does_not_wait_for_components() {
    let mut station = Station::new();
    let roundhouse = Component::with(&station, "roundhouse", QUIET).await;
    ok(&station.apply(&roundhouse.document()));
    // After its first report, which would fail and make it leave.
    until("the report", || {
        let shown = station.send("GET", "/v1/component/roundhouse", &station.ops(), "");
        shown.1.contains("\"connected\":true") && !shown.1.contains("\"revision\":null")
    })
    .await;
    let start = Instant::now();
    station.stop();
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
}

/// As `docker login` does with the password that it is given.
#[tokio::test(flavor = "multi_thread")]
async fn a_printed_token_signs_in_to_goodshed() {
    let station = Station::new();
    let shed = Component::new(&station, "goodshed").await;
    let house = Component::new(&station, "roundhouse").await;
    let (ci, start) = account(&station, "ci");
    let tenant = "kind: Tenant\nname: shop\n---\n";
    let account = format!("{start}policies: [viewer]\n");
    let yaml = format!("{}{}{tenant}{account}", shed.document(), house.document());
    ok(&station.apply(&yaml));

    let print = |component| {
        let args = ["token", "--for", component];
        let printed = ok(&station.command_as(&ci.name.to_string(), "ci.key", &args));
        printed.strip_suffix('\n').unwrap().to_string()
    };
    let token = print("goodshed");
    let as_house = || {
        let mut headers = http::HeaderMap::new();
        headers.insert("marshalyard-token", print("roundhouse").parse().unwrap());
        house.guard.caller(&mut headers, false)
    };
    // Both have to know the account, which comes a little after they are connected.
    until("goodshed knows ci", || {
        shed.guard.signed_in(Some(&token)).is_ok()
    })
    .await;
    until("roundhouse knows ci", || as_house().is_ok()).await;
    let caller = shed.guard.signed_in(Some(&token)).unwrap();
    assert_eq!(caller, ci.name);
    let may = |action, resource: &str| {
        let resource = name(resource);
        let ask = Ask {
            caller: &caller,
            action,
            resource: &resource,
            facts: &[],
        };
        shed.guard.allow(&ask, None).is_ok()
    };
    assert!(may("goodshed:PullImage", "goodshed:shop:repository/resize"));
    assert!(!may(
        "goodshed:PushImage",
        "goodshed:shop:repository/resize"
    ));
    assert!(!may(
        "goodshed:PullImage",
        "goodshed:billing:repository/resize"
    ));
    // It lasts for longer than the minute that is the limit elsewhere.
    let mut headers = http::HeaderMap::new();
    headers.insert("marshalyard-token", token.parse().unwrap());
    let refusal = shed.guard.caller(&mut headers, false).unwrap_err();
    assert_eq!(refusal.status(), 401);
    // And it is for goodshed alone.
    let refusal = house.guard.signed_in(Some(&token)).unwrap_err();
    assert_eq!(refusal.status(), 401);
    assert_eq!(as_house().unwrap(), ci.name);
}

/// One tenant with an account, and policies that each hold one action.
fn with_policies(start: &str, actions: &[(&str, &str)]) -> String {
    let mut all = String::from("kind: Tenant\nname: shop\n---\n");
    let mut names = Vec::new();
    for (name, action) in actions {
        all += &format!("kind: Policy\nname: {name}\ntenant: shop\nstatements: [{{ effect: allow, actions: ['{action}'], resources: ['*:shop:*'] }}]\n---\n");
        names.push(*name);
    }
    all + &format!("{start}policies: [{}]\n---\n", names.join(", "))
}

#[tokio::test(flavor = "multi_thread")]
async fn logbook_learns_who_may_read_lines() {
    let station = Station::new();
    let logbook = Component::new(&station, "logbook").await;
    let (ci, start) = account(&station, "ci");
    let tenant = "kind: Tenant\nname: shop\n---\n";
    let developer = format!("{start}policies: [developer]\n");
    let yaml = format!("{}{tenant}{developer}", logbook.document());
    ok(&station.apply(&yaml));
    let asked = || logbook.asked(&ci, "logbook:SearchLines", RESIZE);
    until("logbook knows that ci may read", || asked() == 200).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signalbox_knows_who_may_change_what_others_run() {
    let station = Station::new();
    let signalbox = Component::new(&station, "signalbox").await;
    let goodshed = Component::new(&station, "goodshed").await;
    let (ci, start) = account(&station, "ci");
    let policies = [
        ("deploy", "roundhouse:PutFunction"),
        ("subscribe", "pointsman:*Subscription"),
        ("open", "gatehouse:OpenRoute"),
        ("usage", "signalbox:ReadUsage"),
        ("pass", "stationmaster:PassRole"),
        ("read", "*:Read*"),
        ("group", "stationmaster:PutGroup"),
        // Nothing that signalbox decides on, and applied last.
        ("push", "goodshed:PushImage"),
    ];
    let documents = with_policies(&start, &policies);
    ok(&station.apply(&format!(
        "{documents}{}{}",
        signalbox.document(),
        goodshed.document()
    )));
    let asked = |action, resource| signalbox.asked(&ci, action, resource);
    until("the policies", || {
        asked("roundhouse:PutFunction", RESIZE) == 200
    })
    .await;
    for (action, resource) in [
        (
            "pointsman:DeleteSubscription",
            "pointsman:shop:subscription/s",
        ),
        ("gatehouse:OpenRoute", "gatehouse:shop:route/r"),
        ("signalbox:ReadUsage", "signalbox:shop:usage"),
        ("stationmaster:PassRole", "stationmaster:shop:role/r"),
    ] {
        assert_eq!(asked(action, resource), 200, "{action}");
    }
    assert_eq!(asked("roundhouse:DeleteFunction", RESIZE), 403);
    assert_eq!(
        asked("roundhouse:PutFunction", "roundhouse:billing:function/f"),
        403
    );
    let push = ("goodshed:PushImage", "goodshed:shop:repository/r");
    until("a push", || goodshed.asked(&ci, push.0, push.1) == 200).await;
    // What counts already is written a moment later.
    until("both copies", || {
        signalbox.copy().contains("policy/read") && goodshed.copy().contains("policy/push")
    })
    .await;
    for (policy, _) in policies {
        let named = format!("\"name\":\"stationmaster:shop:policy/{policy}\"");
        let needed = !["push", "group"].contains(&policy);
        assert_eq!(signalbox.copy().contains(&named), needed, "{policy}");
        // It has an action for every component, for all that anyone can tell.
        let needed = ["push", "read"].contains(&policy);
        assert_eq!(goodshed.copy().contains(&named), needed, "{policy}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gatehouse_signs_for_its_routes() {
    let station = Station::new();
    let gatehouse = Component::new(&station, "gatehouse").await;
    let roundhouse = Component::new(&station, "roundhouse").await;
    let (ci, start) = account(&station, "ci");
    let documents = with_policies(&start, &[("route", "gatehouse:CallRoute")]);
    ok(&station.apply(&format!(
        "{documents}{}{}",
        gatehouse.document(),
        roundhouse.document()
    )));
    let route = "gatehouse:shop:route/orders";
    until("a call from outside", || {
        gatehouse.asked(&ci, "gatehouse:CallRoute", route) == 200
    })
    .await;
    let call = |own: &str, function: &str| {
        let me = gatehouse.guard.identity();
        let to = component("roundhouse").unwrap();
        let token = me.token(&name(own), &[&to], SHORT);
        let mut headers =
            http::HeaderMap::from_iter([(telegraph::identity::HEADER, token.parse().unwrap())]);
        let caller = match roundhouse.guard.caller(&mut headers, false) {
            Ok(caller) => caller,
            Err(refusal) => return refusal.status().as_u16(),
        };
        let resource = name(function);
        let ask = Ask {
            caller: &caller,
            action: CALL,
            resource: &resource,
            facts: &[],
        };
        let allowed = roundhouse.guard.allow(&ask, None);
        allowed.map_or_else(|refusal| refusal.status().as_u16(), |()| 200)
    };
    // No policy is needed for a function of the route's own tenant.
    until("a call", || call(route, RESIZE) == 200).await;
    assert_eq!(call(route, "roundhouse:billing:function/f"), 403);
    assert_eq!(call("pointsman:shop:destination/d", RESIZE), 401);
}
