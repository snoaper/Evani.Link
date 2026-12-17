//! A loopback web bridge for the tray window's HTML (BUILD-PLAN M10 checks 2 and 3).
//!
//! It serves the window's files (`link-tray/ui`) on `http://127.0.0.1:<port>/` and
//! passes every `/v1/...` request to an agent's local API over its pipe or
//! socket, so a hidden, muted test browser can show and drive the real screens:
//!
//! ```text
//! cargo run -p link-api --example ui_bridge -- --ui crates/link-tray/ui            (mock agent: FakeCore::demo())
//! cargo run -p link-api --example ui_bridge -- --ui crates/link-tray/ui --agent <settings folder>
//! ```
//!
//! With no `--agent`, the API is served by [`FakeCore::demo`] in this process and
//! two test hooks play the other computer: `POST /mock/join/{pairing id}` (the
//! other computer joins the pairing) and `POST /mock/scenario/{name}`.
//!
//! Test tool only: it listens on 127.0.0.1, never on another address, and the
//! product never runs it. The agent itself has no TCP listener (M4 check 4).

use std::convert::Infallible;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use link_api::{
    ApiServer, Client, DeviceId, ExpectedServer, FakeCore, LinkState, PairingId, PathKind,
    PathStatus, RawAuth, SCREEN_STREAM_TYPE, ScreenRecord, ServerConfig, StreamQuery, WaitReason,
    json_record, picture_record,
};
use tokio::sync::mpsc;

enum Out {
    Full(Option<Bytes>),
    Lines(mpsc::Receiver<Bytes>),
}

impl Body for Out {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            Out::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            Out::Lines(rx) => rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b)))),
        }
    }
}

struct Bridge {
    ui: PathBuf,
    client: Client,
    fake: Option<Arc<FakeCore>>,
}

fn answer(status: u16, ctype: &str, body: impl Into<Bytes>) -> Response<Out> {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header("content-type", ctype)
        .header("cache-control", "no-store")
        .body(Out::Full(Some(body.into())))
        .expect("response")
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

impl Bridge {
    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Result<Response<Out>, Infallible> {
        let method = req.method().as_str().to_string();
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());
        let path = req.uri().path().to_string();
        if path == "/v1/events" {
            return Ok(self.events().await);
        }
        if path.starts_with("/v1/screen/sources/") && path.ends_with("/stream") {
            return Ok(self.screen_stream(&path, req.uri().query()).await);
        }
        if path.starts_with("/v1/") {
            let body = match req.into_body().collect().await {
                Ok(b) => b.to_bytes().to_vec(),
                Err(_) => Vec::new(),
            };
            let body = (!body.is_empty()).then_some(body);
            return Ok(
                match self.client.raw(&method, &pq, RawAuth::Token, body).await {
                    Ok(r) => answer(
                        r.status,
                        r.content_type.as_deref().unwrap_or("application/json"),
                        r.body,
                    ),
                    Err(e) => answer(
                        503,
                        "application/json",
                        serde_json::json!({"error": {"code": e.code(), "message": e.to_string()}})
                            .to_string(),
                    ),
                },
            );
        }
        if let Some(rest) = path.strip_prefix("/mock/") {
            return Ok(self.mock(rest));
        }
        Ok(self.file(&path))
    }

    async fn events(&self) -> Response<Out> {
        let (tx, rx) = mpsc::channel::<Bytes>(64);
        let client = self
            .client
            .clone()
            .with_events_idle(Duration::from_secs(3600));
        tokio::spawn(async move {
            let Ok(mut stream) = client.events().await else {
                return;
            };
            while let Some(Ok(ev)) = stream.next().await {
                let mut line = serde_json::to_vec(&ev).unwrap_or_default();
                line.push(b'\n');
                if tx.send(Bytes::from(line)).await.is_err() {
                    break;
                }
            }
        });
        Response::builder()
            .status(200)
            .header("content-type", "application/x-ndjson")
            .header("cache-control", "no-store")
            .body(Out::Lines(rx))
            .expect("response")
    }

    /// Passes a picture stream through, record by record.
    async fn screen_stream(&self, path: &str, query: Option<&str>) -> Response<Out> {
        let id = path
            .trim_start_matches("/v1/screen/sources/")
            .trim_end_matches("/stream");
        let (Ok(id), Ok(q)) = (DeviceId::parse(id), StreamQuery::parse(query)) else {
            return answer(
                400,
                "application/json",
                r#"{"error":{"code":"bad_request","message":"bad stream request"}}"#,
            );
        };
        let mut stream = match self.client.screen_stream(&id, &q).await {
            Ok(s) => s,
            Err(e) => {
                let status = e.status().unwrap_or(503);
                return answer(
                    status,
                    "application/json",
                    serde_json::json!({"error": {"code": e.code(), "message": e.to_string()}})
                        .to_string(),
                );
            }
        };
        let (tx, rx) = mpsc::channel::<Bytes>(2);
        tokio::spawn(async move {
            while let Some(Ok(rec)) = stream.next().await {
                let bytes = match rec {
                    ScreenRecord::Json(v) => json_record(&v),
                    ScreenRecord::Picture(h, d) => picture_record(&h, &d),
                };
                if tx.send(Bytes::from(bytes)).await.is_err() {
                    break;
                }
            }
        });
        Response::builder()
            .status(200)
            .header("content-type", SCREEN_STREAM_TYPE)
            .header("cache-control", "no-store")
            .body(Out::Lines(rx))
            .expect("response")
    }

    fn mock(&self, rest: &str) -> Response<Out> {
        let Some(fake) = &self.fake else {
            return answer(404, "text/plain", "mock hooks need the mock agent");
        };
        let parts: Vec<&str> = rest.split('/').collect();
        match parts.as_slice() {
            ["join", id] => {
                let Ok(id) = PairingId::parse(id) else {
                    return answer(400, "text/plain", "bad pairing id");
                };
                match fake.other_side_joins(&id, "Omen 16") {
                    Some(s) => answer(
                        200,
                        "application/json",
                        serde_json::to_vec(&s).unwrap_or_default(),
                    ),
                    None => answer(404, "text/plain", "no such pairing"),
                }
            }
            ["scenario", name] => {
                let omen = link_api::fake::fake_device_id(0xa1);
                let mac = link_api::fake::fake_device_id(0xb2);
                match *name {
                    // The Mac retries in 12 s (M10 check 7); the Omen is asleep.
                    "waiting" => {
                        fake.set_link(&omen, LinkState::Asleep, PathStatus::asleep("Omen 16"));
                        fake.set_link(
                            &mac,
                            LinkState::WaitingForDirect,
                            PathStatus::waiting(WaitReason::StillTrying, "MacBook Air"),
                        );
                    }
                    "linked" => {
                        fake.set_link(
                            &omen,
                            LinkState::Ready,
                            PathStatus::new(PathKind::DirectSameNetwork),
                        );
                    }
                    "firewall" => {
                        fake.set_firewall(link_api::FirewallState::Missing);
                    }
                    // The Omen shares its screen (the mock draws a moving picture).
                    "screen_source" => {
                        fake.set_screen_source(&omen, Some((1920, 1080)));
                    }
                    "no_screen_source" => {
                        fake.set_screen_source(&omen, None);
                    }
                    // Shared keyboard and mouse: the Omen uses this PC, this PC
                    // uses the Omen, or neither.
                    "input_controlled" => fake.set_input_mode("controlled", Some(&omen)),
                    "input_controlling" => fake.set_input_mode("controlling", Some(&omen)),
                    "input_ready" => fake.set_input_mode("ready", None),
                    // A copy made here that didn't reach the other computers, with
                    // the reason; then one that did.
                    "clip_why" => fake.set_clip_why(Some(
                        "What was copied isn't text, a picture or files, so it stays on this computer."
                            .into(),
                    )),
                    "clip_why_gone" => fake.set_clip_why(None),
                    // The arranger: long names, and Omen 16 saving a newer arrangement
                    // (this PC below it, so here it sits above).
                    "layout_names" => {
                        fake.set_names("STUDIO-LAPTOP", &omen, "STUDIO-DESKTOP-WORKSTATION-2");
                    }
                    "layout_from_omen" => {
                        fake.layout_from_peer(&omen, link_api::input::ScreenSide::Below);
                    }
                    // The paired list can't be trusted (M2 robustness 7).
                    "pairings_refused" => {
                        fake.set_pairings_refused(Some(
                            "The list of paired computers is damaged (EOF while parsing an \
                             object at line 3 column 0), so nothing will connect. Remove all \
                             pairings in Evani.Link and pair your computers again."
                                .into(),
                        ));
                    }
                    // Robustness (M10 checks 7-11): the Mac tries again in 12 s, the
                    // Omen is asleep.
                    "retry12" => {
                        fake.set_link(&omen, LinkState::Asleep, PathStatus::asleep("Omen 16"));
                        fake.set_link(
                            &mac,
                            LinkState::WaitingForDirect,
                            PathStatus::waiting(WaitReason::StillTrying, "MacBook Air"),
                        );
                        fake.set_retry(&mac, Some(12), 2);
                    }
                    // The Mac tries again in 2 s, for the count to reach 0.
                    "retry2" => {
                        fake.set_retry(&mac, Some(2), 3);
                    }
                    "unknown_peer" => fake.unknown_peer_knocks("7c2e-91ab-04d3-55f0"),
                    "refused" => fake.refuse_link(
                        Some(&omen),
                        "not_entitled",
                        "Omen 16 needs Evani.Link Premium to link with this computer.",
                    ),
                    // Detailed logging lasts 3 s instead of an hour.
                    "debug_short" => fake.set_debug_hold(std::time::Duration::from_secs(3)),
                    // Things Copy diagnostics must never contain.
                    "secrets" => {
                        for s in [
                            "endpointabc123ticketzz9q8w7e6r5t4y3u2i1o0p",
                            "482-913",
                            "tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0",
                            "192.168.1.77",
                        ] {
                            fake.register_secret(s);
                        }
                        fake.add_connection_log(
                            "dial Omen 16 at 192.168.1.77:4433 ticket                              endpointabc123ticketzz9q8w7e6r5t4y3u2i1o0p code 482-913 token                              tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0",
                        );
                    }
                    _ => return answer(404, "text/plain", "unknown scenario"),
                }
                answer(200, "text/plain", "ok")
            }
            _ => answer(404, "text/plain", "unknown mock hook"),
        }
    }

    fn file(&self, path: &str) -> Response<Out> {
        let rel = path.trim_start_matches('/');
        let rel = if rel.is_empty() { "index.html" } else { rel };
        let rel = Path::new(rel);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return answer(400, "text/plain", "bad path");
        }
        let full = self.ui.join(rel);
        match std::fs::read(&full) {
            Ok(b) => answer(200, content_type(&full), b),
            Err(_) => answer(404, "text/plain", "not found"),
        }
    }
}

fn arg(name: &str) -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == name {
            return it.next();
        }
    }
    None
}

#[tokio::main]
async fn main() {
    let ui = PathBuf::from(arg("--ui").unwrap_or_else(|| "crates/link-tray/ui".into()));
    let port: u16 = arg("--port").and_then(|p| p.parse().ok()).unwrap_or(0);
    let mut _keep = None;
    let mut fake = None;
    let client = match arg("--agent") {
        Some(dir) => Client::new(PathBuf::from(dir)).expect("the agent's settings folder"),
        None => {
            let dir =
                std::env::temp_dir().join(format!("evani-link-ui-mock-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("mock settings folder");
            let core = Arc::new(FakeCore::demo());
            let server = ApiServer::start(ServerConfig::new(&dir), core.clone())
                .await
                .expect("mock API server starts");
            _keep = Some((server, dir.clone()));
            fake = Some(core);
            Client::new(&dir)
                .expect("client")
                .expect(ExpectedServer::Process(std::process::id()))
        }
    };
    let bridge = Arc::new(Bridge { ui, client, fake });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind 127.0.0.1");
    let addr = listener.local_addr().expect("address");
    println!("ui-bridge listening http://{addr}/");
    loop {
        let Ok((io, _)) = listener.accept().await else {
            continue;
        };
        let b = bridge.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| b.clone().handle(req));
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(io), svc)
                .await;
        });
    }
}
