//! The HTTP API.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{ALLOW, WWW_AUTHENTICATE};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{Either, Full};
use hyper::body::Incoming;
use serde::de::DeserializeOwned;
use telegraph::connection::{Stream, CONNECT, REPORT};
use telegraph::error;
use telegraph::identity::{self, Name, Refused};
use telegraph::server::{answer, json as json_reply, operate, read, serve, with, Reply};
use telegraph::trace::{Context, Kind as SpanKind, Tracer};
use tokio::net::TcpListener;

use crate::metrics::Metrics;
use crate::model::{Kind, Refusal};
use crate::state::{Problem, State};

/// Further connections wait to be accepted.
const MAX_CONNECTIONS: usize = 128;
const MAX_BODY: usize = 256 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const SETTLE_EVERY: Duration = Duration::from_secs(1);

pub struct Server {
    listener: TcpListener,
    shared: Arc<Shared>,
}

struct Shared {
    state: State,
    metrics: Metrics,
    tracer: Tracer,
}

/// What a path names.
#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    Explain,
    Accept {
        component: &'a str,
    },
    Changes {
        tenant: &'a str,
    },
    All {
        tenant: &'a str,
        kind: Kind,
    },
    One {
        tenant: &'a str,
        kind: Kind,
        name: &'a str,
    },
}

impl Server {
    pub async fn bind(listen: SocketAddr, state: State, tracer: Tracer) -> io::Result<Self> {
        let listener = TcpListener::bind(listen).await?;
        let shared = Arc::new(Shared {
            state,
            metrics: Metrics::default(),
            tracer,
        });
        Ok(Self { listener, shared })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accepts connections until `stop` completes, then returns once the requests already in
    /// progress have been answered.
    pub async fn run_until(self, stop: impl Future<Output = ()>) {
        let shared = self.shared;
        let settling = tokio::spawn(settle(shared.clone()));
        let closing = shared.clone();
        let stop = async move {
            stop.await;
            closing.state.close();
        };
        serve(self.listener, MAX_CONNECTIONS, stop, move |request| {
            let shared = shared.clone();
            async move { respond(&shared, request).await }
        })
        .await;
        settling.abort();
    }
}

/// Notes what components say of deletions also when nobody asks. Never returns.
async fn settle(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(SETTLE_EVERY).await;
        let shared = shared.clone();
        // If it panicked, that is in the log, and it tries again.
        let _ = tokio::task::spawn_blocking(move || shared.state.settle()).await;
    }
}

/// A whole answer, or the changes for a component, which never end.
type Answer = Response<Either<Full<Bytes>, Stream>>;

async fn respond(shared: &Arc<Shared>, request: Request<Incoming>) -> Answer {
    let metrics = || {
        let (things, revision) = shared.state.counts();
        let spans = shared.tracer.counts();
        shared.metrics.render(&things, revision, spans)
    };
    if let Some(answer) = operate(&request, || Ok(()), metrics) {
        return answer.map(Either::Left);
    }
    let parent = request.headers().get("traceparent");
    let parent = parent.and_then(|v| Context::parse(v.to_str().ok()?));
    let span = shared
        .tracer
        .start_span("request", SpanKind::Server, parent);
    let answer = handle(shared, request).await;
    let status = answer.status();
    shared.metrics.answered(status.as_u16());
    if let Some(mut span) = span {
        span.number("http.response.status_code", status.as_u16().into());
        span.end(
            status
                .is_server_error()
                .then(|| format!("answered {status}")),
        );
    }
    answer
}

async fn handle(shared: &Arc<Shared>, request: Request<Incoming>) -> Answer {
    match checked(shared, request).await {
        Ok(answer) | Err(answer) => answer,
    }
}

async fn checked(shared: &Arc<Shared>, request: Request<Incoming>) -> Result<Answer, Answer> {
    let whole = |answer: Reply| answer.map(Either::Left);
    let (mut head, body) = request.into_parts();
    let caller = match identity::take(&mut head.headers, true) {
        None => Err("a token is needed, as Marshalyard-Token"),
        Some(token) => match shared.state.caller(&token) {
            Ok(caller) => Ok(caller.name),
            Err(Refused::Time) => Err("the token's time is not now: is the clock right?"),
            Err(Refused::Wrong(_)) => Err("the token is not valid"),
        },
    };
    // Before anything else, so that a stranger learns nothing of what there is.
    let caller = match caller {
        Ok(caller) => caller,
        Err(problem) => {
            let refusal = answer(StatusCode::UNAUTHORIZED, problem);
            return Err(whole(with(refusal, WWW_AUTHENTICATE, "Bearer")));
        }
    };
    let path = head.uri.path();
    let feed = match path {
        CONNECT | REPORT => {
            let feed = shared.state.feed(&caller);
            let problem = "only a component that an operator has added can connect";
            Some(feed.ok_or_else(|| whole(answer(StatusCode::FORBIDDEN, problem)))?)
        }
        _ => None,
    };
    if let (CONNECT, Some(feed)) = (path, &feed) {
        return Ok(feed.connect(head.uri.query()).map(Either::Right));
    }
    let body = read(body, MAX_BODY, BODY_TIMEOUT).await.map_err(whole)?;
    if let Some(feed) = feed {
        return Ok(whole(feed.report(&body)));
    }
    let shared = shared.clone();
    // Writing to the disk takes a while. It is not cut off if the caller leaves.
    let work = tokio::task::spawn_blocking(move || {
        let query = head.uri.query();
        perform(
            &shared.state,
            &caller,
            &head.method,
            head.uri.path(),
            query,
            &body,
        )
    });
    Ok(whole(work.await.unwrap_or_else(|problem| {
        error!("{problem}");
        answer(StatusCode::INTERNAL_SERVER_ERROR, "it failed")
    })))
}

fn perform(
    state: &State,
    caller: &Name,
    method: &Method,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> Reply {
    let Some(target) = target(path) else {
        return answer(StatusCode::NOT_FOUND, "there is nothing at this path");
    };
    let done = match (&target, method) {
        (Target::Explain, &Method::POST) => {
            json(body).and_then(|question| state.explain(caller, &question))
        }
        (Target::Accept { component }, &Method::POST) => state.accept(caller, component),
        (Target::Changes { tenant }, &Method::GET) => {
            after(query).and_then(|after| state.changes(caller, tenant, after))
        }
        (Target::All { tenant, kind }, &Method::GET) => state.list(caller, tenant, *kind),
        (Target::One { tenant, kind, name }, &Method::GET) => {
            state.get(caller, tenant, *kind, name)
        }
        (Target::One { tenant, kind, name }, &Method::PUT) => {
            let put = json(body).and_then(|spec| state.put(caller, tenant, *kind, name, spec));
            match put {
                Ok((true, value)) => return json_reply(StatusCode::CREATED, &value),
                Ok((false, value)) => Ok(value),
                Err(problem) => Err(problem),
            }
        }
        (
            Target::One {
                tenant: "",
                kind: Kind::Tenant,
                name,
            },
            &Method::DELETE,
        ) => {
            let confirm = query.and_then(|query| query.strip_prefix("confirm="));
            match state.delete_tenant(caller, name, confirm.unwrap_or_default()) {
                Ok(None) => return answer(StatusCode::NO_CONTENT, ""),
                Ok(Some(deleting)) => return json_reply(StatusCode::ACCEPTED, &deleting),
                Err(problem) => Err(problem),
            }
        }
        (Target::One { tenant, kind, name }, &Method::DELETE) => {
            match state.delete(caller, tenant, *kind, name) {
                Ok(()) => return answer(StatusCode::NO_CONTENT, ""),
                Err(problem) => Err(problem),
            }
        }
        (target, _) => {
            let allow = match target {
                Target::Explain | Target::Accept { .. } => "POST",
                Target::Changes { .. } | Target::All { .. } => "GET",
                Target::One { .. } => "GET, PUT, DELETE",
            };
            let answer = answer(StatusCode::METHOD_NOT_ALLOWED, "not with this method");
            return with(answer, ALLOW, allow);
        }
    };
    match done {
        Ok(value) => json_reply(StatusCode::OK, &value),
        Err(Problem::NotAllowed(what)) => answer(StatusCode::FORBIDDEN, &what),
        Err(Problem::Refused(refusal)) => {
            let status = match refusal {
                Refusal::Wrong(_) => StatusCode::BAD_REQUEST,
                Refusal::Conflict(_) => StatusCode::CONFLICT,
                Refusal::Missing => StatusCode::NOT_FOUND,
            };
            answer(status, &refusal.to_string())
        }
        Err(Problem::Failed(problem)) => {
            error!("{problem}");
            answer(StatusCode::INTERNAL_SERVER_ERROR, "it failed")
        }
    }
}

/// `/v1/tenants/{tenant}/{kind}/{name}`, or `/v1/{kind}/{name}` for what belongs to no tenant.
fn target(path: &str) -> Option<Target<'_>> {
    let parts: Vec<&str> = path.strip_prefix("/v1/")?.split('/').collect();
    let (tenant, rest) = match parts[..] {
        ["explain"] => return Some(Target::Explain),
        ["component", component, "accept"] => return Some(Target::Accept { component }),
        ["tenants", "", ..] => return None,
        ["tenants", tenant, ref rest @ ..] => (tenant, rest),
        ref rest => ("", rest),
    };
    Some(match *rest {
        ["changes"] => Target::Changes { tenant },
        [kind] => Target::All {
            tenant,
            kind: Kind::parse(kind)?,
        },
        [kind, name] => Target::One {
            tenant,
            kind: Kind::parse(kind)?,
            name,
        },
        _ => return None,
    })
}

fn json<T: DeserializeOwned>(body: &[u8]) -> Result<T, Problem> {
    serde_json::from_slice(body)
        .map_err(|problem| Problem::Refused(Refusal::Wrong(problem.to_string())))
}

/// The number in `?after=7`.
fn after(query: Option<&str>) -> Result<u64, Problem> {
    let Some(query) = query else { return Ok(0) };
    let number = query
        .strip_prefix("after=")
        .and_then(|n| n.parse::<u32>().ok());
    let problem = || Refusal::Wrong("the query can only be `after=` and a revision".into());
    Ok(number.ok_or_else(problem)?.into())
}
