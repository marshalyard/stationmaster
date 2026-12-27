//! The program as people use it: the server and its command line.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use telegraph::identity::{Identity, Key, SHORT};

const PROGRAM: &str = env!("CARGO_BIN_EXE_stationmaster");
const HERE: &str = "stationmaster::component/stationmaster";

struct Station {
    directory: tempfile::TempDir,
    child: Option<Child>,
    address: String,
}

impl Station {
    /// Running, with an operator `ops`.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config = format!(
            "server: {{ listen: '127.0.0.1:0' }}\nstorage: {{ path: '{}' }}\n",
            directory.path().join("data").display()
        );
        std::fs::write(directory.path().join("config.yaml"), config).unwrap();
        let mut station = Self {
            directory,
            child: None,
            address: String::new(),
        };
        let key = ok(&station.command(&["key", &station.path("ops.key")]));
        let added = station.command(&[
            "operator",
            "add",
            &station.path("config.yaml"),
            "ops",
            key.trim(),
        ]);
        assert_eq!(ok(&added), "stationmaster::account/ops\n");
        station.start();
        station
    }

    fn start(&mut self) {
        let log = self.directory.path().join("log");
        let mut child = Command::new(PROGRAM)
            .args(["run", &self.path("config.yaml")])
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let start = Instant::now();
        self.address = loop {
            let text = std::fs::read_to_string(&log).unwrap();
            // A line may be there only in part.
            let whole = text.split_inclusive('\n').find_map(|line| {
                let address = line.strip_prefix("listening on ")?;
                address.strip_suffix('\n')
            });
            if let Some(address) = whole {
                break address.into();
            }
            assert!(child.try_wait().unwrap().is_none(), "{text}");
            assert!(start.elapsed() < Duration::from_secs(20), "{text}");
            std::thread::sleep(Duration::from_millis(10));
        };
        self.child = Some(child);
    }

    fn stop(&mut self) {
        let mut child = self.child.take().unwrap();
        let id = child.id().to_string();
        Command::new("kill").args(["-TERM", &id]).status().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("log")).unwrap()
    }

    fn path(&self, file: &str) -> String {
        self.directory.path().join(file).to_str().unwrap().into()
    }

    fn command(&self, args: &[&str]) -> Output {
        self.command_as("stationmaster::account/ops", "ops.key", args)
    }

    fn command_as(&self, account: &str, key: &str, args: &[&str]) -> Output {
        Command::new(PROGRAM)
            .args(args)
            .env("STATIONMASTER_URL", format!("http://{}/", self.address))
            .env("STATIONMASTER_ACCOUNT", account)
            .env("STATIONMASTER_KEY", self.path(key))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn apply(&self, yaml: &str) -> Output {
        std::fs::write(self.path("apply.yaml"), yaml).unwrap();
        self.command(&["apply", "-f", &self.path("apply.yaml")])
    }

    /// A header with a token of `account`, for `audience`.
    fn token(&self, account: &str, key: &str, audience: &str, valid: Duration) -> String {
        let key = Arc::new(Key::open(&PathBuf::from(self.path(key))).unwrap());
        let name = account.parse().unwrap();
        let identity = Identity { name, key };
        let token = identity.token(&identity.name, &[&audience.parse().unwrap()], valid);
        format!("Marshalyard-Token: {token}\r\n")
    }

    fn ops(&self) -> String {
        self.token("stationmaster::account/ops", "ops.key", HERE, SHORT)
    }

    /// The status and the whole answer.
    fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let length = body.len();
        let request = format!("{method} {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {length}\r\n{headers}\r\n{body}");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        (answer[9..12].parse().unwrap(), answer)
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn ok(output: &Output) -> String {
    let problem = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{problem}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn failed(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8(output.stderr.clone()).unwrap()
}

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
            assert_eq!(station.send("GET", path, headers, "").0, 401, "{headers}");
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
    ok(&station.command(&["check", &station.path("config.yaml")]));
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/stationmaster.example.yaml");
    ok(&station.command(&["check", example]));
}
