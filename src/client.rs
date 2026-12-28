//! The commands that talk to a running stationmaster.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use serde_json::{json, Map, Value};
use telegraph::client::{describe, http, Http};
use telegraph::config::parse;
use telegraph::guard::component;
use telegraph::identity::{Identity, Key, Name, SHORT, SIGN_IN};

use crate::catalog;
use crate::model::Kind;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ANSWER: usize = 64 * 1024 * 1024;

/// One document of a file.
#[derive(Debug, PartialEq)]
pub struct Document {
    tenant: String,
    kind: Kind,
    name: String,
    spec: Value,
}

/// Reads YAML documents, and gives them in an order in which they can be made.
pub fn documents(text: &str) -> Result<Vec<Document>, String> {
    let mut all = Vec::new();
    // Each is read alone, after as many empty lines as came before it: a mistake then has its line
    // in the file.
    let mut one = String::new();
    let mut lines = 0;
    for line in text.lines().chain(["---"]) {
        lines += 1;
        if line.trim_end() != "---" {
            one.push_str(line);
            one.push('\n');
            continue;
        }
        let is_empty = |line: &str| line.trim().is_empty() || line.trim().starts_with('#');
        if !one.lines().all(is_empty) {
            let fields = parse::<Map<String, Value>>(&one).map_err(|p| p.to_string())?;
            let at = 1 + one.lines().take_while(|line| is_empty(line)).count();
            all.push(document(fields).map_err(|p| format!("the document at line {at}: {p}"))?);
        }
        one = "\n".repeat(lines);
    }
    all.sort_by_key(|document| document.kind);
    Ok(all)
}

fn document(mut fields: Map<String, Value>) -> Result<Document, String> {
    let mut text = |field: &str| match fields.remove(field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("`{field}` is not text")),
    };
    let kind = text("kind")?.ok_or("it has no `kind`")?;
    let name = text("name")?.ok_or("it has no `name`")?;
    let tenant = text("tenant")?.unwrap_or_default();
    let known = Kind::ALL.into_iter().find(|known| {
        // `Policy`, as in other tools.
        let (first, rest) = known.as_str().split_at(1);
        kind == format!("{}{rest}", first.to_uppercase())
    });
    Ok(Document {
        tenant,
        kind: known.ok_or_else(|| format!("there is no kind `{kind}`"))?,
        name,
        spec: Value::Object(fields),
    })
}

/// Who runs the command. `env` looks up environment variables.
fn identity(env: &dyn Fn(&str) -> Option<String>) -> Result<Identity, String> {
    let need = |name: &str, what: &str| env(name).ok_or_else(|| format!("set {name} to {what}"));
    let name = need(
        "STATIONMASTER_ACCOUNT",
        "your account, such as stationmaster::account/mira",
    )?;
    let path = need("STATIONMASTER_KEY", "the file with its key")?;
    // Not made here: a new key would only be refused.
    if !Path::new(&path).exists() {
        return Err(format!("{path}: there is no such file"));
    }
    let key = Key::open(Path::new(&path)).map_err(|problem| format!("{path}: {problem}"))?;
    Ok(Identity {
        name: name.parse()?,
        key: Arc::new(key),
    })
}

/// A token for a component, signed here: this asks nobody. goodshed takes one for an hour, because
/// `docker login` keeps it, and the others take none that is valid for longer than a minute.
pub fn token(env: &dyn Fn(&str) -> Option<String>, audience: &str) -> Result<String, String> {
    catalog::check_component(audience)?;
    let valid = match audience {
        "goodshed" => SIGN_IN,
        _ => SHORT,
    };
    let identity = identity(env)?;
    Ok(identity.token(&identity.name, &[&component(audience)?], valid))
}

/// A stationmaster, and who asks it.
pub struct Client {
    url: String,
    identity: Identity,
    audience: Name,
    http: Http,
}

impl Client {
    pub fn new(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let url = env("STATIONMASTER_URL").unwrap_or_else(|| "http://localhost:8060".into());
        let identity = identity(env)?;
        let (http, _) = http(url.starts_with("https:")).map_err(|p| p.to_string())?;
        Ok(Self {
            url: url.trim_end_matches('/').into(),
            identity,
            audience: component("stationmaster")?,
            http,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<(StatusCode, String), String> {
        let uri: Uri = format!("{}{path}", self.url)
            .parse()
            .map_err(|_| format!("{}{path} is not an address", self.url))?;
        let mut request = Request::new(Full::new(Bytes::from(body.to_string())));
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        *request.headers_mut() = self.identity.headers(&self.audience);
        let answer = async {
            let answer = self.http.request(request).await.map_err(|p| describe(&p))?;
            let status = answer.status();
            let body = Limited::new(answer.into_body(), MAX_ANSWER).collect().await;
            let body = body.map_err(|problem| problem.to_string())?.to_bytes();
            Ok((status, String::from_utf8_lossy(&body).into_owned()))
        };
        let answer = tokio::time::timeout(TIMEOUT, answer).await;
        let answer = answer.unwrap_or_else(|_| Err("no answer in time".into()));
        answer.map_err(|problem: String| format!("{}: {problem}", self.url))
    }

    /// Makes or changes everything in `documents`, and stops at the first that is refused.
    pub async fn apply(&self, documents: Vec<Document>) -> Result<(), String> {
        for Document {
            tenant,
            kind,
            name,
            spec,
        } in documents
        {
            let place = match tenant.as_str() {
                "" => String::new(),
                tenant => format!("tenants/{tenant}/"),
            };
            let kind = kind.as_str();
            let path = format!("/v1/{place}{kind}/{name}");
            let (status, text) = self.send(Method::PUT, &path, &spec).await?;
            let named = format!("stationmaster:{tenant}:{kind}/{name}");
            if !status.is_success() {
                return Err(format!("{named}: {text} ({})", status.as_u16()));
            }
            println!("{named}");
        }
        Ok(())
    }

    /// Lets a component take what stationmaster has now, after a backup was restored.
    pub async fn accept(&self, component: &str) -> Result<(), String> {
        let path = format!("/v1/component/{component}/accept");
        let (status, text) = self.send(Method::POST, &path, &Value::Null).await?;
        if status.is_success() {
            return Ok(());
        }
        Err(format!("{text} ({})", status.as_u16()))
    }

    /// Prints whether `caller` may do something and why.
    pub async fn explain(&self, question: &Value) -> Result<(), String> {
        let (status, text) = self.send(Method::POST, "/v1/explain", question).await?;
        if !status.is_success() {
            return Err(format!("{text} ({})", status.as_u16()));
        }
        let answer: Value = serde_json::from_str(&text).map_err(|p| p.to_string())?;
        println!("{}", answer["reason"].as_str().unwrap_or_default());
        Ok(())
    }
}

/// What `explain` was asked. `args` are the action, the resource and any facts, such as
/// `event.type=order.created`.
pub fn question(caller: &str, tenant: &str, args: &[&str]) -> Result<Value, String> {
    let [action, resource, facts @ ..] = args else {
        return Err("name an action and a resource".into());
    };
    // `function/resize` belongs to the component of the action.
    let resource = match resource.contains(':') {
        true => (*resource).to_string(),
        false => {
            let component = action.split(':').next().unwrap_or_default();
            format!("{component}:{tenant}:{resource}")
        }
    };
    let mut stated = Map::new();
    for fact in facts {
        let (name, value) = fact.split_once('=').ok_or("a fact is written name=value")?;
        stated.insert(name.into(), value.into());
    }
    Ok(json!({"caller": caller, "action": action, "resource": resource, "facts": stated}))
}
