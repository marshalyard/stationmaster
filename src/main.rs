//! stationmaster: decides who may do what.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use telegraph::identity::Key;
use telegraph::log::{self, Shipper};
use telegraph::trace::Tracer;
use telegraph::{info, process, warn};
use tokio::sync::oneshot;

use stationmaster::client::{documents, question, token, Client};
use stationmaster::config::Config;
use stationmaster::server::Server;
use stationmaster::state::State;

const USAGE: &str = "usage:
  stationmaster run <config.yaml>
  stationmaster check <config.yaml>
  stationmaster operator add <config.yaml> <name> <public key> [<tenant>]
  stationmaster restored <config.yaml>
  stationmaster key <file>
  stationmaster apply -f <file.yaml>
  stationmaster explain --as <caller> [--tenant <tenant>] <action> <resource> [<fact>=<value>...]
  stationmaster accept <component>
  stationmaster delete tenant <name>
  stationmaster token --for <component>
  stationmaster --version | --help";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["--version" | "-V"] => {
            println!("stationmaster {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["check", path] => load(path).map(|_| println!("ok")),
        ["run", path] => run(path),
        ["operator", "add", path, name, key] => add_operator(path, name, key, None),
        ["operator", "add", path, name, key, tenant] => add_operator(path, name, key, Some(tenant)),
        ["restored", path] => load(path).and_then(|config| open(&config)?.restored()),
        ["accept", component] => runtime().and_then(|runtime| {
            let client = Client::new(&env)?;
            runtime.block_on(client.accept(component))
        }),
        ["delete", "tenant", tenant] => delete_tenant(tenant),
        ["token", "--for", component] => token(&env, component).map(|token| println!("{token}")),
        ["key", path] => Key::open(Path::new(path))
            .map(|key| println!("{}", key.public()))
            .map_err(|problem| format!("{path}: {problem}")),
        ["apply", "-f", path] => apply(path),
        ["explain", "--as", caller, "--tenant", tenant, ref rest @ ..] => {
            explain(caller, tenant, rest)
        }
        ["explain", "--as", caller, ref rest @ ..] => explain(caller, "", rest),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))
}

fn load(path: &str) -> Result<Config, String> {
    stationmaster::config::load(&read(path)?, &env)
        .map_err(|problems| format!("{path}:\n{problems}"))
}

fn open(config: &Config) -> Result<State, String> {
    std::fs::create_dir_all(&config.storage)
        .map_err(|error| format!("{}: {error}", config.storage.display()))?;
    State::open(&config.storage)
}

fn add_operator(path: &str, name: &str, key: &str, tenant: Option<&str>) -> Result<(), String> {
    let name = open(&load(path)?)?.add_operator(name, key, tenant)?;
    println!("{name}");
    Ok(())
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Runtime::new().map_err(|error| error.to_string())
}

fn apply(path: &str) -> Result<(), String> {
    let documents = documents(&read(path)?).map_err(|problem| format!("{path}: {problem}"))?;
    let client = Client::new(&env)?;
    runtime()?.block_on(client.apply(documents))
}

fn delete_tenant(tenant: &str) -> Result<(), String> {
    let client = Client::new(&env)?;
    println!(
        "This removes the tenant {tenant} for good: its accounts, groups, roles and policies, functions,\n\
         subscriptions, code, waiting events, dead letters, usage and logs. The name cannot be used again."
    );
    print!("Type the name of the tenant to go on: ");
    std::io::stdout()
        .flush()
        .map_err(|problem| problem.to_string())?;
    let mut typed = String::new();
    std::io::stdin()
        .read_line(&mut typed)
        .map_err(|problem| problem.to_string())?;
    let typed = typed.trim_end_matches(['\r', '\n']);
    let mut say = |line: String| println!("{line}");
    runtime()?.block_on(client.delete_tenant(tenant, typed, &mut say))
}

fn explain(caller: &str, tenant: &str, args: &[&str]) -> Result<(), String> {
    let question = question(caller, tenant, args)?;
    let client = Client::new(&env)?;
    runtime()?.block_on(client.explain(&question))
}

fn run(path: &str) -> Result<(), String> {
    let config = load(path)?;
    let state = open(&config)?;
    runtime()?.block_on(serve(config, state))
}

async fn serve(config: Config, state: State) -> Result<(), String> {
    let tracer = match &config.tracing {
        Some(tracing) => Tracer::start("stationmaster", env!("CARGO_PKG_VERSION"), tracing)
            .map_err(|error| error.to_string())?,
        None => Tracer::off(),
    };
    let shipper = match &config.logbook {
        Some(logbook) => {
            let me = Some(state.identity());
            let shipper = Shipper::start(&logbook.url, "stationmaster", me)
                .map_err(|error| format!("logbook: {error}"))?;
            log::send_to(shipper.clone());
            Some(shipper)
        }
        None => None,
    };
    info!("the public key for components is {}", state.public_key());
    let server = Server::bind(config.listen, state, tracer.clone())
        .await
        .map_err(|error| format!("cannot listen: {error}"))?;
    // Installed before saying we are listening; until then a signal ends the process.
    let (mut hang_up, mut end) = process::signals().map_err(|error| error.to_string())?;
    let address = server.local_addr().map_err(|error| error.to_string())?;
    info!("listening on {address}");
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    }));
    loop {
        tokio::select! {
            () = hang_up.asked() => warn!("a change of the config needs a restart"),
            () = end.asked() => break,
        }
    }
    info!("stopping");
    let _ = stop.send(());
    let finish = async {
        let _ = server.await;
        // After the last spans have ended and the last lines were written.
        let lines = async {
            if let Some(shipper) = &shipper {
                shipper.flush().await;
            }
        };
        tokio::join!(tracer.flush(), lines);
    };
    end.finish(finish, "cutting off requests that still run")
        .await;
    Ok(())
}
