//! The commands that talk to a running stationmaster.

use std::time::Duration;

use http::{Method, StatusCode};
use serde_json::{json, Map, Value};
use telegraph::client::{account, Api};
use telegraph::guard::component;
use telegraph::identity::{SHORT, SIGN_IN};

use crate::catalog;
use crate::model::Kind;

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
    for read in telegraph::config::documents(text)? {
        let at = read.line;
        all.push(document(read.fields).map_err(|p| format!("the document at line {at}: {p}"))?);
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

/// A token for a component, signed here: this asks nobody. goodshed takes one for an hour, because
/// `docker login` keeps it, and the others take none that is valid for longer than a minute.
pub fn token(env: &dyn Fn(&str) -> Option<String>, audience: &str) -> Result<String, String> {
    catalog::check_component(audience)?;
    let valid = match audience {
        "goodshed" => SIGN_IN,
        _ => SHORT,
    };
    let identity = account(env)?;
    Ok(identity.token(&identity.name, &[&component(audience)?], valid))
}

/// A stationmaster, and who asks it.
pub struct Client(Api);

/// Between two looks at whether a tenant is gone.
const LOOK_EVERY: Duration = Duration::from_secs(1);

impl Client {
    pub fn new(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let url = env("STATIONMASTER_URL").unwrap_or_else(|| "http://localhost:8060".into());
        Ok(Self(Api::new(&url, "stationmaster", account(env)?)?))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<(StatusCode, String), String> {
        let answer = self.0.send(method, path, &body.to_string()).await?;
        Ok((answer.status, answer.text))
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

    /// Deletes a tenant for which `typed` is what was typed to confirm it, and waits until it is gone,
    /// telling `say` of each line.
    pub async fn delete_tenant(
        &self,
        tenant: &str,
        typed: &str,
        say: &mut dyn FnMut(String),
    ) -> Result<(), String> {
        if typed != tenant {
            return Err("that is not the name: nothing was deleted".into());
        }
        let path = format!("/v1/tenant/{tenant}?confirm={tenant}");
        let (mut status, mut text) = self.send(Method::DELETE, &path, &Value::Null).await?;
        let mut waited = String::new();
        loop {
            match status {
                StatusCode::NO_CONTENT => break,
                // It was waited for, and is no longer there.
                StatusCode::NOT_FOUND if !waited.is_empty() => break,
                StatusCode::OK | StatusCode::ACCEPTED => {}
                _ => return Err(format!("{text} ({})", status.as_u16())),
            }
            let now = waiting(&text)?;
            if now != waited {
                say(now.clone());
                waited = now;
            }
            tokio::time::sleep(LOOK_EVERY).await;
            let path = format!("/v1/tenant/{tenant}");
            (status, text) = self.send(Method::GET, &path, &Value::Null).await?;
        }
        say(format!("deleted      {tenant}"));
        let variables = tenant.to_ascii_uppercase().replace('-', "_");
        say(format!(
            "\nStill yours to remove: variables that start with TENANT_{variables}__ in the files of \
             roundhouse,\nand functions or destinations of this tenant that are written in the config \
             of roundhouse or pointsman."
        ));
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

/// What a tenant that is being deleted waits for, from how it is shown. The reason is given when it is
/// not the usual one.
fn waiting(shown: &str) -> Result<String, String> {
    let shown: Value = serde_json::from_str(shown).map_err(|problem| problem.to_string())?;
    let all = shown["status"]["waiting"].as_array();
    let all: Vec<(&str, &str)> = all
        .into_iter()
        .flatten()
        .map(|one| {
            let component = one["component"].as_str().unwrap_or_default();
            let component = component.rsplit('/').next().unwrap_or_default();
            (component, one["reason"].as_str().unwrap_or_default())
        })
        .collect();
    let names: Vec<&str> = all.iter().map(|(component, _)| *component).collect();
    let mut lines = format!("waiting for  {}", names.join(", "));
    for (component, reason) in all {
        let usual = ["removing what the tenant had", "it has not answered yet"];
        if !usual.contains(&reason) {
            lines = format!("{lines}\n             {component}: {reason}");
        }
    }
    Ok(lines)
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
