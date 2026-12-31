//! The program as people use it: the server and its command line.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use telegraph::identity::{Signer, Signers, SHORT};

use common::*;

const EXAMPLE: &str = include_str!("../examples/shop.yaml");

#[test]
fn the_example_works_as_the_readme_says() {
    let mut station = Station::new();
    let first = ok(&station.apply(EXAMPLE));
    // The file starts with the group, which needs all the others.
    assert!(
        first.starts_with("stationmaster::tenant/shop\nstationmaster::user/mira\n"),
        "{first}"
    );
    assert_eq!(ok(&station.apply(EXAMPLE)), first);
    let explain = |args: &[&str]| {
        let all = [&["explain", "--as", "mira", "--tenant", "shop"], args].concat();
        ok(&station.command(&all))
    };
    let run = "stationmaster:shop:policy/run-orders";
    let call = |function| explain(&["roundhouse:CallFunction", function]);
    assert_eq!(
        call("function/orders-new"),
        format!("allowed by {run}, statement 1\n")
    );
    assert_eq!(
        call("function/orders-refund"),
        format!("denied by {run}, statement 2\n")
    );
    assert_eq!(
        call("function/other"),
        "no policy of tenant shop allows it\n"
    );
    let send = |source| explain(&["pointsman:SendEvent", "events", source]);
    assert_eq!(
        send("event.source=/shop/web"),
        format!("allowed by {run}, statement 3\n")
    );
    assert_eq!(
        send("event.source=/bank"),
        "no policy of tenant shop allows it\n"
    );
    station.stop();
    station.start();
    assert_eq!(ok(&station.apply(EXAMPLE)), first);
}

#[test]
fn a_file_with_a_mistake_is_not_applied() {
    let station = Station::new();
    let user = "kind: User\nname: a\n---\n";
    for (rest, problem) in [
        (
            "kind: Usr\nname: b\n",
            "the document at line 4: there is no kind `Usr`",
        ),
        ("kind: User\n", "the document at line 4: it has no `name`"),
        ("# more\nkind: [\n", "line 5"),
        ("kind: User\nname: b\nname: c\n", "line 6"),
    ] {
        let said = failed(&station.apply(&format!("{user}{rest}")));
        assert!(said.contains(problem), "{said}");
    }
    let said = failed(&station.apply("kind: User\nname: b\nemail: x\n"));
    assert!(said.contains("user/b: unknown field `email`"), "{said}");
    let (status, answer) = station.send("GET", "/v1/user", &station.ops(), "");
    assert!(status == 200 && answer.ends_with("\r\n[]"), "{answer}");
}

#[test]
fn a_stranger_learns_nothing() {
    let station = Station::new();
    let (ops, key) = ("stationmaster::account/ops", "ops.key");
    let good = station.ops();
    let wrong = [
        String::new(),
        "Marshalyard-Token: x\r\n".into(),
        // A key that nobody registered, and the right one for someone else or somewhere else.
        station.token(ops, "other.key", HERE, SHORT),
        station.token("stationmaster::account/boss", key, HERE, SHORT),
        station.token(ops, key, "roundhouse::component/roundhouse", SHORT),
        // For much longer than an account's token may last.
        station.token(ops, key, HERE, Duration::from_secs(86_400)),
        good.replace("Marshalyard-Token: ", "Authorization: Basic "),
    ];
    for headers in &wrong {
        for path in ["/v1/user", "/v1/tenants/none/group/g", "/nothing"] {
            let (status, answer) = station.send("GET", path, headers, "");
            assert_eq!(status, 401, "{headers}");
            assert!(answer.contains("www-authenticate: Bearer\r\n"), "{answer}");
        }
        assert_eq!(station.send("PUT", "/v1/user/me", headers, "{}").0, 401);
    }
    assert_eq!(station.send("GET", "/v1/user", &good, "").0, 200);
    let bearer = good.replace("Marshalyard-Token: ", "Authorization: Bearer ");
    assert_eq!(station.send("GET", "/v1/user", &bearer, "").0, 200);
    for path in ["/healthz", "/readyz", "/metrics"] {
        assert_eq!(station.send("GET", path, "", "").0, 200);
    }
}

#[test]
fn the_api_answers_with_the_right_status() {
    let station = Station::new();
    let ops = station.ops();
    let send = |method, path, body| station.send(method, path, &ops, body).0;
    assert_eq!(send("PUT", "/v1/tenant/shop", "{}"), 201);
    assert_eq!(send("PUT", "/v1/tenant/shop", "{}"), 200);
    assert_eq!(send("GET", "/v1/tenants/shop/policy/admin", ""), 200);
    assert_eq!(send("GET", "/v1/tenants/shop/policy", ""), 200);
    assert_eq!(send("GET", "/v1/tenants/shop/changes?after=2", ""), 200);
    assert_eq!(send("GET", "/v1/changes", ""), 200);
    assert_eq!(send("GET", "/v1/changes?after=-", ""), 400);
    assert_eq!(send("GET", "/v1/tenants/shop/policy/none", ""), 404);
    assert_eq!(send("PUT", "/v1/tenants/shop/group/g", "{"), 400);
    assert_eq!(
        send(
            "PUT",
            "/v1/tenants/shop/group/g",
            "{\"policies\":[\"none\"]}"
        ),
        400
    );
    assert_eq!(
        send(
            "PUT",
            "/v1/tenants/shop/role/r",
            "{\"policies\":[\"viewer\"]}"
        ),
        201
    );
    assert_eq!(send("DELETE", "/v1/tenants/shop/policy/viewer", ""), 409);
    assert_eq!(send("DELETE", "/v1/tenants/shop/role/r", ""), 204);
    assert_eq!(send("POST", "/v1/tenants/shop/role/r", ""), 405);
    // An empty tenant is not the installation.
    for path in [
        "/v1/tenants//account",
        "/v1/",
        "/v1/thing/x",
        "/v1/user/a/b",
        "/v2/user",
        "/v1/tenants/shop",
    ] {
        assert_eq!(send("GET", path, ""), 404, "{path}");
    }
    let large = format!("\"{}\"", "x".repeat(256 * 1024));
    assert_eq!(send("PUT", "/v1/user/a", &large), 413);

    // Someone known who may do nothing is told what is missing, and the log says why.
    let key = ok(&station.command(&["key", &station.path("ci.key")]));
    let account = format!(
        "kind: Account\nname: ci\ntenant: shop\nkey: '{}'\n",
        key.trim()
    );
    ok(&station.apply(&account));
    let ci = "stationmaster:shop:account/ci";
    let output = station.command_as(
        ci,
        "ci.key",
        &[
            "explain",
            "--as",
            "mira",
            "roundhouse:CallFunction",
            "roundhouse:shop:function/f",
        ],
    );
    let what = format!("{ci} may not stationmaster:Explain on roundhouse:shop:function/f");
    assert_eq!(failed(&output), format!("{what} (403)\n"));
    let log = station.log();
    assert!(
        log.contains(&format!(
            "refused: {what}: no policy of tenant shop allows it"
        )),
        "{log}"
    );
    let (_, metrics) = station.send("GET", "/metrics", "", "");
    for line in [
        "stationmaster_requests_total{status=\"403\"} 1",
        "stationmaster_things{kind=\"tenant\"} 1",
    ] {
        assert!(metrics.contains(line), "{metrics}");
    }
}

#[test]
fn an_operator_is_added_only_while_it_stands_still() {
    let mut station = Station::new();
    let key = "b".repeat(64);
    let config = station.path("config.yaml");
    let add = ["operator", "add", &config, "second", &key];
    let said = failed(&station.command(&add));
    assert!(said.contains("another stationmaster is using it"), "{said}");
    station.stop();
    ok(&station.command(&add));
    station.start();
    let (_, all) = station.send("GET", "/v1/account", &station.ops(), "");
    assert!(all.contains("account/second"), "{all}");
}

#[test]
fn what_was_answered_survives_a_kill() {
    let mut station = Station::new();
    for round in 0..5 {
        let path = format!("/v1/user/u{round}");
        assert_eq!(station.send("PUT", &path, &station.ops(), "{}").0, 201);
        let mut child = station.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        station.start();
        assert_eq!(station.send("GET", &path, &station.ops(), "").0, 200);
    }
}

#[test]
fn the_command_line_says_what_is_missing() {
    let station = Station::new();
    let explain = ["explain", "--as", "mira", "roundhouse:CallFunction", "x"];
    let without = Command::new(PROGRAM)
        .args(explain)
        .env_remove("STATIONMASTER_ACCOUNT")
        .output();
    assert!(failed(&without.unwrap()).contains("set STATIONMASTER_ACCOUNT"));
    let said = failed(&station.command_as("stationmaster::account/ops", "none.key", &explain));
    assert!(said.contains("there is no such file"), "{said}");
    assert!(!PathBuf::from(station.path("none.key")).exists());
    assert_eq!(station.command(&["serve"]).status.code(), Some(2));
    let said = failed(&station.command(&["token", "--for", "goodshet"]));
    assert!(said.contains("there are gatehouse, goodshed"), "{said}");
    ok(&station.command(&["check", &station.path("config.yaml")]));
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/stationmaster.example.yaml");
    ok(&station.command(&["check", example]));
}

/// The first request that is sent to `listener`: its token, and its body.
fn received(listener: &TcpListener) -> (String, String) {
    let mut stream = BufReader::new(listener.accept().unwrap().0);
    let (mut token, mut length) = (String::new(), 0);
    let mut line = String::new();
    while stream.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if let Some(value) = line.strip_prefix("marshalyard-token:") {
            token = value.trim().into();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
    stream.get_mut().write_all(answer).unwrap();
    (token, String::from_utf8(body).unwrap())
}

#[test]
fn what_stationmaster_says_goes_to_logbook_signed_as_itself() {
    let logbook = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut station = Station::new();
    station.stop();
    let address = logbook.local_addr().unwrap();
    station.more = format!("logbook: {{ url: 'http://{address}' }}\n");
    station.start();
    let (send, sent) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(received(&logbook)));
    let (token, body) = sent.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(body.contains(HERE), "{body}");
    assert!(body.contains("listening on "), "{body}");
    // The key that components have in their config is all that logbook needs to know it by.
    let signers = Signers::new([Signer {
        name: HERE.parse().unwrap(),
        key: station.public_key().parse().unwrap(),
        speaks_for: Vec::new(),
        longest: SHORT,
    }]);
    let audience = "stationmaster::component/logbook".parse().unwrap();
    let caller = signers.check(&token, &audience).unwrap();
    assert_eq!(caller.name.as_str(), HERE);
}
