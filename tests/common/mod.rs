//! A running stationmaster, for tests.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use telegraph::identity::{Identity, Key, SHORT};

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_stationmaster");
pub const HERE: &str = "stationmaster::component/stationmaster";

pub struct Station {
    pub directory: tempfile::TempDir,
    pub child: Option<Child>,
    pub address: String,
    /// Further sections of the config, from the next start on.
    pub more: String,
}

impl Station {
    /// Running, with an operator `ops`.
    pub fn new() -> Self {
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
            more: String::new(),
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

    pub fn start(&mut self) {
        self.start_at("127.0.0.1:0");
    }

    /// Listens where components already look for it.
    pub fn start_at(&mut self, address: &str) {
        let config = format!(
            "server: {{ listen: '{address}' }}\nstorage: {{ path: '{}' }}\n{}",
            self.path("data"),
            self.more
        );
        std::fs::write(self.path("config.yaml"), config).unwrap();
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

    pub fn stop(&mut self) {
        let mut child = self.child.take().unwrap();
        let id = child.id().to_string();
        Command::new("kill").args(["-TERM", &id]).status().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("log")).unwrap()
    }

    /// What components need to have in their config.
    pub fn public_key(&self) -> String {
        let log = self.log();
        let line = log
            .lines()
            .find_map(|line| line.strip_prefix("the public key for components is "));
        line.unwrap().into()
    }

    pub fn path(&self, file: &str) -> String {
        self.directory.path().join(file).to_str().unwrap().into()
    }

    pub fn command(&self, args: &[&str]) -> Output {
        self.command_as("stationmaster::account/ops", "ops.key", args)
    }

    pub fn command_as(&self, account: &str, key: &str, args: &[&str]) -> Output {
        Command::new(PROGRAM)
            .args(args)
            .env("STATIONMASTER_URL", format!("http://{}/", self.address))
            .env("STATIONMASTER_ACCOUNT", account)
            .env("STATIONMASTER_KEY", self.path(key))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    pub fn apply(&self, yaml: &str) -> Output {
        std::fs::write(self.path("apply.yaml"), yaml).unwrap();
        self.command(&["apply", "-f", &self.path("apply.yaml")])
    }

    /// A header with a token of `account`, for `audience`.
    pub fn token(&self, account: &str, key: &str, audience: &str, valid: Duration) -> String {
        let key = Arc::new(Key::open(&PathBuf::from(self.path(key))).unwrap());
        let name = account.parse().unwrap();
        let identity = Identity { name, key };
        let token = identity.token(&identity.name, &[&audience.parse().unwrap()], valid);
        format!("Marshalyard-Token: {token}\r\n")
    }

    pub fn ops(&self) -> String {
        self.token("stationmaster::account/ops", "ops.key", HERE, SHORT)
    }

    /// The status and the whole answer.
    pub fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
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

pub fn ok(output: &Output) -> String {
    let problem = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{problem}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

pub fn failed(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8(output.stderr.clone()).unwrap()
}
