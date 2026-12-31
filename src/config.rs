//! Loading and checking the config file.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::Deserialize;
use telegraph::config::{address, parse, Check, LogbookFile, TracingFile};
pub use telegraph::config::{Errors, Logbook, Tracing};

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    /// Where the database is kept.
    pub storage: PathBuf,
    /// Absent unless an endpoint is named.
    pub tracing: Option<Tracing>,
    /// Where stationmaster's own lines go, besides standard error.
    pub logbook: Option<Logbook>,
}

// The file as written, before checking.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    server: ServerFile,
    #[serde(default)]
    storage: StorageFile,
    #[serde(default)]
    tracing: TracingFile,
    logbook: Option<LogbookFile>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerFile {
    listen: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageFile {
    path: Option<String>,
}

/// Reads a config file's `text`. `env` looks up environment variables.
pub fn load(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, Errors> {
    let file: File = parse(text)?;
    let mut check = Check::new(env);
    let everywhere = SocketAddr::from(([0, 0, 0, 0], 8060));
    let listen = check.value("server.listen", file.server.listen, everywhere, address);
    let storage = "/var/lib/stationmaster".into();
    let storage = check.value("storage.path", file.storage.path, storage, |text| {
        Ok(PathBuf::from(text))
    });
    let tracing = check.tracing(file.tracing);
    let logbook = file.logbook.and_then(|raw| check.logbook(raw));
    check.finish(Config {
        listen,
        storage,
        tracing,
        logbook,
    })
}
