//! The HTTP side: what the relay calls (BUILD-PLAN M11a, "link-access").
//!
//! iroh-relay 1.4.1 with `access.http.url` set (its `src/main.rs`, `HttpAccess`)
//! sends, for every computer that connects:
//!
//! ```text
//! POST <url>
//! X-Iroh-Endpoint-Id: <64 hex characters>
//! X-Iroh-NodeId: <the same, deprecated name>
//! Authorization: Bearer <token>            (only if the relay has one)
//! ```
//!
//! and lets the computer in only on status 200 with the body exactly `true`.
//! This service answers:
//!
//! | Request | Status | Body |
//! |---|---|---|
//! | `POST /relay-access`, key let in | 200 | `true` |
//! | `POST /relay-access`, key turned away | 200 | `false` |
//! | `POST /relay-access`, no or bad key | 400 | `false` |
//! | `POST /relay-access`, wrong or missing token | 401 | `false` |
//! | `GET /health` | 200 | `ok` |
//! | anything else | 404 or 405 | `false` |
//!
//! It keeps nothing but counters and, in account-service mode, the short decision
//! cache. Device keys are never logged at info level (SPEC 7.4); at debug level a
//! decision is logged with the shortened key.

use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode,
    body::Incoming,
    header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinSet};

use crate::{
    config::{Config, ConfigError},
    key::DeviceKey,
    rule::{self, Decision, Rule},
};

/// The path the relay is pointed at (`access.http.url` in `link/hints/relay.toml`).
pub const CHECK_PATH: &str = "/relay-access";
/// Health-check path (`link/hints/health.sh`).
pub const HEALTH_PATH: &str = "/health";
/// The header iroh-relay 1.4.1 puts the key in.
pub const ENDPOINT_ID_HEADER: &str = "x-iroh-endpoint-id";
/// The deprecated twin iroh-relay 1.4.1 still sends.
pub const NODE_ID_HEADER: &str = "x-iroh-nodeid";
/// Most connections served at once; more wait in the listen queue.
pub const MAX_CONNECTIONS: usize = 512;
/// How long a client may take to send its request headers.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// Counters, for the shutdown log line and for tests. Counts only, never keys.
#[derive(Debug, Default)]
pub struct Stats {
    allowed: AtomicU64,
    denied: AtomicU64,
    rejected: AtomicU64,
}

/// A copy of the counters at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsSnapshot {
    /// Checks answered `true`.
    pub allowed: u64,
    /// Checks answered `false` because of the rule.
    pub denied: u64,
    /// Requests refused before the rule: no key, bad key, wrong token, wrong path.
    pub rejected: u64,
}

impl Stats {
    /// Reads the counters.
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            allowed: self.allowed.load(Ordering::Relaxed),
            denied: self.denied.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
        }
    }
}

/// Everything a request needs.
#[derive(Debug)]
pub struct AccessService {
    rule: Rule,
    token: Option<String>,
    stats: Stats,
}

impl AccessService {
    /// A service applying `rule`, asking for `token` if one is given.
    pub fn new(rule: Rule, token: Option<String>) -> Self {
        AccessService {
            rule,
            token,
            stats: Stats::default(),
        }
    }

    /// The rule in force.
    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// The counters.
    pub fn stats(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }

    /// Answers one HTTP request. Never fails: every problem is a `false` answer.
    pub async fn handle<B>(&self, req: Request<B>) -> Response<Full<Bytes>> {
        let path = req.uri().path();
        if path == HEALTH_PATH {
            return if req.method() == Method::GET || req.method() == Method::HEAD {
                reply(StatusCode::OK, "ok")
            } else {
                self.reject(StatusCode::METHOD_NOT_ALLOWED)
            };
        }
        if path != CHECK_PATH {
            return self.reject(StatusCode::NOT_FOUND);
        }
        if req.method() != Method::POST {
            return self.reject(StatusCode::METHOD_NOT_ALLOWED);
        }
        if let Some(expected) = &self.token {
            let presented = req
                .headers()
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split_once(' '))
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                .map(|(_, t)| t.trim());
            if !presented.is_some_and(|t| same_secret(t.as_bytes(), expected.as_bytes())) {
                tracing::warn!("A check came without the right token and was refused.");
                return self.reject(StatusCode::UNAUTHORIZED);
            }
        }
        let key = match key_from_headers(req.headers()) {
            Ok(key) => key,
            Err(problem) => {
                tracing::warn!("A check was refused: {problem}");
                return self.reject(StatusCode::BAD_REQUEST);
            }
        };
        let decision = rule::decide(&self.rule, &key).await;
        match decision {
            Decision::Allow => {
                self.stats.allowed.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(key = %key.short(), "let in");
                reply(StatusCode::OK, "true")
            }
            Decision::Deny(reason) => {
                self.stats.denied.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(key = %key.short(), ?reason, "turned away");
                reply(StatusCode::OK, "false")
            }
        }
    }

    fn reject(&self, status: StatusCode) -> Response<Full<Bytes>> {
        self.stats.rejected.fetch_add(1, Ordering::Relaxed);
        reply(status, "false")
    }
}

/// Why a request carried no usable key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HeaderProblem {
    #[error("it carried no X-Iroh-Endpoint-Id header.")]
    Missing,
    #[error("its X-Iroh-Endpoint-Id header is not a device key.")]
    Malformed,
    #[error("its X-Iroh-Endpoint-Id and X-Iroh-NodeId headers name different keys.")]
    Conflicting,
    #[error("it carried more than one X-Iroh-Endpoint-Id header.")]
    Repeated,
}

/// Reads the key from `X-Iroh-Endpoint-Id`, or the deprecated `X-Iroh-NodeId` if
/// that is the only one. Both present must agree.
pub fn key_from_headers(headers: &hyper::HeaderMap) -> Result<DeviceKey, HeaderProblem> {
    let one = |name: &str| -> Result<Option<DeviceKey>, HeaderProblem> {
        let mut values = headers.get_all(name).iter();
        let Some(first) = values.next() else {
            return Ok(None);
        };
        if values.next().is_some() {
            return Err(HeaderProblem::Repeated);
        }
        let text = first.to_str().map_err(|_| HeaderProblem::Malformed)?;
        DeviceKey::parse(text)
            .map(Some)
            .map_err(|_| HeaderProblem::Malformed)
    };
    match (one(ENDPOINT_ID_HEADER)?, one(NODE_ID_HEADER)?) {
        (Some(a), Some(b)) if a != b => Err(HeaderProblem::Conflicting),
        (Some(a), _) | (None, Some(a)) => Ok(a),
        (None, None) => Err(HeaderProblem::Missing),
    }
}

/// Compares two secrets in time that does not depend on where they differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn reply(status: StatusCode, body: &'static str) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Why the service could not start. Plain sentences.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(
        "Could not listen on {addr}: {source}. Another program may be using that port; choose another with --listen."
    )]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// A running `evani-link-access`.
#[derive(Debug)]
pub struct AccessServer {
    local_addr: SocketAddr,
    service: Arc<AccessService>,
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl AccessServer {
    /// Checks the configuration, builds the rule, binds and starts serving.
    pub async fn start(config: &Config) -> Result<Self, StartError> {
        config.validate()?;
        let rule = config.build_rule()?;
        let listener =
            TcpListener::bind(config.listen)
                .await
                .map_err(|source| StartError::Bind {
                    addr: config.listen,
                    source,
                })?;
        let local_addr = listener.local_addr().map_err(|source| StartError::Bind {
            addr: config.listen,
            source,
        })?;
        let service = Arc::new(AccessService::new(rule, config.token.clone()));
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(serve(listener, service.clone(), wait_true(stopped)));
        Ok(AccessServer {
            local_addr,
            service,
            stop,
            task,
        })
    }

    /// The address actually bound (useful with port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The URL to put in the relay's `access.http.url`.
    pub fn check_url(&self) -> String {
        format!("http://{}{}", self.local_addr, CHECK_PATH)
    }

    /// The service (rule and counters).
    pub fn service(&self) -> &Arc<AccessService> {
        &self.service
    }

    /// Stops listening, gives open requests a moment to finish, and returns the
    /// final counters.
    pub async fn shutdown(self) -> StatsSnapshot {
        let _ = self.stop.send(true);
        let _ = self.task.await;
        self.service.stats()
    }
}

async fn wait_true(mut rx: tokio::sync::watch::Receiver<bool>) {
    // An error means the sender is gone, which also means "stop".
    let _ = rx.wait_for(|stop| *stop).await;
}

/// Serves `listener` until `shutdown` completes, then waits up to two seconds for
/// open connections.
pub async fn serve(
    listener: TcpListener,
    service: Arc<AccessService>,
    shutdown: impl Future<Output = ()>,
) {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut conns = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        // Wait for a free slot first, so a flood waits in the kernel's queue.
        let permit = tokio::select! {
            _ = &mut shutdown => break,
            p = limit.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            },
        };
        let (stream, _peer) = tokio::select! {
            _ = &mut shutdown => break,
            r = listener.accept() => match r {
                Ok(s) => s,
                Err(err) => {
                    // Out of file handles and the like: wait a little, keep serving.
                    tracing::warn!("Could not accept a connection: {err}.");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let _ = stream.set_nodelay(true);
        let service = service.clone();
        conns.spawn(async move {
            let _permit = permit;
            let svc = service_fn(move |req: Request<Incoming>| {
                let service = service.clone();
                async move { Ok::<_, Infallible>(service.handle(req).await) }
            });
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT)
                .serve_connection(TokioIo::new(stream), svc);
            if let Err(err) = conn.await {
                tracing::debug!("connection ended: {err}");
            }
        });
        // Reap finished connections so the set does not grow.
        while conns.try_join_next().is_some() {}
    }
    drop(listener);
    let drain = async { while conns.join_next().await.is_some() {} };
    if tokio::time::timeout(Duration::from_secs(2), drain)
        .await
        .is_err()
    {
        conns.abort_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{allow_file::AllowFile, rule::Rule};
    use http_body_util::BodyExt;

    const A: &str = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b";
    const B: &str = "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35";

    fn req(method: Method, path: &str, headers: &[(&str, &str)]) -> Request<()> {
        let mut b = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(()).unwrap()
    }

    async fn answer(svc: &AccessService, r: Request<()>) -> (StatusCode, String) {
        let res = svc.handle(r).await;
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn answers_true_and_false_like_the_relay_expects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("allow.txt");
        std::fs::write(&path, format!("{A}\n")).unwrap();
        let svc = AccessService::new(
            Rule::AllowFile(Arc::new(AllowFile::open(&path).unwrap())),
            None,
        );

        let r = req(
            Method::POST,
            CHECK_PATH,
            &[("X-Iroh-Endpoint-Id", A), ("X-Iroh-NodeId", A)],
        );
        assert_eq!(answer(&svc, r).await, (StatusCode::OK, "true".into()));
        let r = req(Method::POST, CHECK_PATH, &[("X-Iroh-Endpoint-Id", B)]);
        assert_eq!(answer(&svc, r).await, (StatusCode::OK, "false".into()));
        // Only the deprecated header: still understood.
        let r = req(Method::POST, CHECK_PATH, &[("X-Iroh-NodeId", A)]);
        assert_eq!(answer(&svc, r).await, (StatusCode::OK, "true".into()));
        assert_eq!(
            svc.stats(),
            StatsSnapshot {
                allowed: 2,
                denied: 1,
                rejected: 0
            }
        );
    }

    #[tokio::test]
    async fn bad_requests_get_false() {
        let svc = AccessService::new(Rule::Everyone, None);
        let cases = [
            (req(Method::POST, CHECK_PATH, &[]), StatusCode::BAD_REQUEST),
            (
                req(Method::POST, CHECK_PATH, &[("X-Iroh-Endpoint-Id", "nope")]),
                StatusCode::BAD_REQUEST,
            ),
            (
                req(
                    Method::POST,
                    CHECK_PATH,
                    &[("X-Iroh-Endpoint-Id", A), ("X-Iroh-NodeId", B)],
                ),
                StatusCode::BAD_REQUEST,
            ),
            (
                req(
                    Method::POST,
                    CHECK_PATH,
                    &[("X-Iroh-Endpoint-Id", A), ("X-Iroh-Endpoint-Id", A)],
                ),
                StatusCode::BAD_REQUEST,
            ),
            (
                req(Method::GET, CHECK_PATH, &[("X-Iroh-Endpoint-Id", A)]),
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (
                req(Method::POST, "/other", &[("X-Iroh-Endpoint-Id", A)]),
                StatusCode::NOT_FOUND,
            ),
        ];
        for (r, want) in cases {
            assert_eq!(answer(&svc, r).await, (want, "false".into()));
        }
        assert_eq!(svc.stats().rejected, 6);
        assert_eq!(svc.stats().allowed, 0);
        let r = req(Method::GET, HEALTH_PATH, &[]);
        assert_eq!(answer(&svc, r).await, (StatusCode::OK, "ok".into()));
    }

    #[tokio::test]
    async fn token_is_required_when_set() {
        let svc = AccessService::new(Rule::Everyone, Some("0123456789abcdef0123".into()));
        let r = req(Method::POST, CHECK_PATH, &[("X-Iroh-Endpoint-Id", A)]);
        assert_eq!(
            answer(&svc, r).await,
            (StatusCode::UNAUTHORIZED, "false".into())
        );
        let r = req(
            Method::POST,
            CHECK_PATH,
            &[
                ("X-Iroh-Endpoint-Id", A),
                ("Authorization", "Bearer wrong-token-wrong-token"),
            ],
        );
        assert_eq!(
            answer(&svc, r).await,
            (StatusCode::UNAUTHORIZED, "false".into())
        );
        let r = req(
            Method::POST,
            CHECK_PATH,
            &[
                ("X-Iroh-Endpoint-Id", A),
                ("Authorization", "Bearer 0123456789abcdef0123"),
            ],
        );
        assert_eq!(answer(&svc, r).await, (StatusCode::OK, "true".into()));
    }

    #[test]
    fn secret_compare() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"abcd"));
    }
}
