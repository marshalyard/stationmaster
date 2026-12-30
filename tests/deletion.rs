//! Deleting a tenant of which components keep something.

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use telegraph::connection::Times;
use telegraph::deletion::Deletions;
use telegraph::guard::{Guard, Settings};
use tokio::task::JoinHandle;

use common::{ok, Station, PROGRAM};

const TIMES: Times = Times {
    heartbeat: Duration::from_millis(100),
    silence: Duration::from_secs(45),
    retry: Duration::from_millis(200),
    reconnect: (Duration::from_millis(10), Duration::from_millis(100)),
};
const SHOP: &str = "/v1/tenant/shop";
const CONFIRMED: &str = "/v1/tenant/shop?confirm=shop";

struct Component {
    deletions: Deletions,
    run: JoinHandle<()>,
    _guard: Guard,
}

impl Drop for Component {
    fn drop(&mut self) {
        self.run.abort();
    }
}

/// A component as it connects, that an operator has added. Without `removes`, it is of a version from
/// before there were deletions.
async fn component(station: &Station, kind: &str, removes: bool) -> Component {
    let storage = PathBuf::from(station.path(kind));
    std::fs::create_dir_all(&storage).unwrap();
    let settings = Settings {
        url: format!("http://{}", station.address).parse().unwrap(),
        public_key: station.public_key().parse().unwrap(),
        name: None,
        max_age: None,
    };
    let deletions = Deletions::default();
    let (guard, run) = if removes {
        let opened = Guard::open_removing(kind, &settings, &storage, TIMES, &deletions);
        let (guard, run) = opened.await.unwrap();
        (guard, tokio::spawn(run))
    } else {
        let opened = Guard::open(kind, &settings, &storage, TIMES);
        let (guard, run) = opened.await.unwrap();
        (guard, tokio::spawn(run))
    };
    let key = guard.identity().key.public();
    ok(&station.apply(&format!(
        "kind: Component\nname: {kind}\ncomponent: {kind}\nkey: '{key}'\n"
    )));
    Component {
        deletions,
        run,
        _guard: guard,
    }
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let start = Instant::now();
    while !holds() {
        assert!(start.elapsed() < Duration::from_secs(30), "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn shown(station: &Station) -> (u16, String) {
    station.send("GET", SHOP, &station.ops(), "")
}

fn waits_for(station: &Station, component: &str) -> bool {
    let name = format!("stationmaster::component/{component}");
    shown(station).1.contains(&name)
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_gone_when_every_component_that_keeps_something_is_done() {
    let mut station = Station::new();
    ok(&station.apply("kind: Tenant\nname: shop\n"));
    let signalbox = component(&station, "signalbox", true).await;
    let pointsman = component(&station, "pointsman", true).await;
    // It keeps nothing of a tenant.
    let _roundhouse = component(&station, "roundhouse", false).await;

    let (status, answer) = station.send("DELETE", SHOP, &station.ops(), "");
    assert_eq!(status, 400, "{answer}");
    let (status, answer) = station.send("DELETE", CONFIRMED, &station.ops(), "");
    assert_eq!(status, 202, "{answer}");
    assert!(answer.contains("\"deleting\""), "{answer}");
    until("both are asked", || {
        signalbox.deletions.wanted() == ["shop"] && pointsman.deletions.wanted() == ["shop"]
    })
    .await;
    assert!(waits_for(&station, "signalbox") && waits_for(&station, "pointsman"));
    assert!(!waits_for(&station, "roundhouse"));
    let (_, list) = station.send("GET", "/v1/tenant", &station.ops(), "");
    assert!(list.contains("stationmaster::tenant/shop"), "{list}");

    signalbox.deletions.done("shop");
    until("signalbox is done", || !waits_for(&station, "signalbox")).await;
    pointsman.deletions.failed("shop", "a file is in the way");
    until("the reason is told", || {
        shown(&station).1.contains("a file is in the way")
    })
    .await;
    // Also after a restart, and it is not asked again of the one that is done.
    let address = station.address.clone();
    station.stop();
    station.start_at(&address);
    assert!(waits_for(&station, "pointsman") && !waits_for(&station, "signalbox"));
    // To ask again changes nothing.
    assert_eq!(station.send("DELETE", CONFIRMED, &station.ops(), "").0, 202);

    until("pointsman is asked again", || {
        pointsman.deletions.wanted() == ["shop"]
    })
    .await;
    pointsman.deletions.done("shop");
    until("it is gone", || shown(&station).0 == 404).await;

    // One that is added later is told as well, and nothing waits for it.
    let goodshed = component(&station, "goodshed", true).await;
    until("goodshed is told", || goodshed.deletions.is_deleted("shop")).await;
    assert_eq!(shown(&station).0, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_waits_for_logbook_to_remove_the_lines() {
    let station = Station::new();
    ok(&station.apply("kind: Tenant\nname: shop\n"));
    let logbook = component(&station, "logbook", true).await;
    assert_eq!(station.send("DELETE", CONFIRMED, &station.ops(), "").0, 202);
    until("logbook is asked", || {
        logbook.deletions.wanted() == ["shop"]
    })
    .await;
    assert!(waits_for(&station, "logbook"));
    logbook.deletions.done("shop");
    until("it is gone", || shown(&station).0 == 404).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_component_holds_it_up_until_its_registration_is_removed() {
    let station = Station::new();
    ok(&station.apply("kind: Tenant\nname: shop\n"));
    let _goodshed = component(&station, "goodshed", false).await;
    assert_eq!(station.send("DELETE", CONFIRMED, &station.ops(), "").0, 202);
    until("it says why", || {
        shown(&station)
            .1
            .contains("cannot remove what a tenant had")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(waits_for(&station, "goodshed"));

    let path = "/v1/component/goodshed";
    assert_eq!(station.send("DELETE", path, &station.ops(), "").0, 204);
    until("it is gone", || shown(&station).0 == 404).await;
}

/// `stationmaster delete tenant shop`, with `typed` at the terminal.
fn delete_at_the_terminal(station: &Station, typed: &str) -> Output {
    let mut child = Command::new(PROGRAM)
        .args(["delete", "tenant", "shop"])
        .env("STATIONMASTER_URL", format!("http://{}/", station.address))
        .env("STATIONMASTER_ACCOUNT", "stationmaster::account/ops")
        .env("STATIONMASTER_KEY", station.path("ops.key"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(typed.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_asks_for_the_name_and_waits() {
    let station = Station::new();
    ok(&station.apply("kind: Tenant\nname: shop\n"));
    let goodshed = component(&station, "goodshed", true).await;
    for typed in ["", "shop2\n", "yes\n"] {
        let output = delete_at_the_terminal(&station, typed);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(shown(&station).0, 200);
    }
    let deletions = goodshed.deletions.clone();
    let remove = tokio::spawn(async move {
        until("goodshed is asked", || deletions.wanted() == ["shop"]).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        deletions.done("shop");
    });
    let output = tokio::task::block_in_place(|| delete_at_the_terminal(&station, "shop\n"));
    remove.await.unwrap();
    let said = ok(&output);
    for part in [
        "This removes the tenant shop for good",
        "Type the name of the tenant to go on: ",
        "waiting for  goodshed\n",
        "deleted      shop\n",
        "TENANT_SHOP__",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
}
