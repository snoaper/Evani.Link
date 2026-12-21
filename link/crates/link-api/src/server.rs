//! The API server the agent mounts (BUILD-PLAN M4, M3 "Mounts the API server").
//!
//! HTTP/1.1 (hyper 1) over the per-user named pipe (Windows) or Unix socket
//! (macOS); there is no TCP listener anywhere in this crate. Every request is
//! handled in this order, so a refused request changes nothing:
//! 1. token check (`Authorization: Bearer`): 401 if missing or wrong;
//! 2. route match: 404 or 405;
//! 3. scope check: 403 `read_only_token` for a changing route with a read-only token;
//! 4. body: at most 1 MiB of JSON, parsed and validated: 400, 413 or 415;
//! 5. the [`Core`] method.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::core::Core;
use crate::endpoint::{Endpoint, EndpointInfo};
use crate::error::{ApiError, ErrorKind, ServerError};
use crate::routes::{self, ROUTES, RouteId, RouteMatch, RouteSpec};
use crate::screen::*;
use crate::sys;
use crate::token::{self, ApiToken, TokenScope};
use crate::types::*;

/// How the server runs. [`ServerConfig::new`] gives the defaults.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// The agent's settings folder: the token, the endpoint file and (macOS)
    /// the socket live here, and (Windows) it is part of the pipe name.
    pub settings_dir: PathBuf,
    /// The agent version for the `connected` event and `api-endpoint.json`.
    pub agent_version: String,
    /// Extra tokens besides the `api-token` file (scoped tokens, M15).
    pub extra_tokens: Vec<(ApiToken, TokenScope)>,
    /// Connections served at once; more are closed straight away.
    pub max_connections: usize,
    /// Largest request body.
    pub max_body_bytes: usize,
    /// An events stream sends `keepalive` after this much quiet.
    pub events_keepalive: Duration,
}

impl ServerConfig {
    pub fn new(settings_dir: impl Into<PathBuf>) -> Self {
        ServerConfig {
            settings_dir: settings_dir.into(),
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            extra_tokens: Vec::new(),
            max_connections: 64,
            max_body_bytes: 1 << 20,
            events_keepalive: Duration::from_secs(15),
        }
    }
}

struct Shared<C> {
    core: Arc<C>,
    tokens: RwLock<Vec<(ApiToken, TokenScope)>>,
    hits: Vec<AtomicU64>,
    max_body: usize,
    keepalive: Duration,
    agent_version: String,
    shutdown: watch::Receiver<bool>,
}

/// Starts the API server for one settings folder.
pub struct ApiServer;

impl ApiServer {
    /// Makes the settings folder and the token if needed, takes the pipe or
    /// socket (refusing a name someone already holds), writes
    /// `api-endpoint.json`, and serves until [`ServerHandle::shutdown`].
    /// Call it inside a Tokio runtime.
    pub async fn start<C: Core>(
        config: ServerConfig,
        core: Arc<C>,
    ) -> Result<ServerHandle, ServerError> {
        let dir = &config.settings_dir;
        std::fs::create_dir_all(dir).map_err(|e| ServerError::SettingsFolder {
            path: dir.display().to_string(),
            detail: e.to_string(),
        })?;
        let endpoint = Endpoint::for_settings_dir(dir).map_err(|e| ServerError::Security {
            detail: e.to_string(),
        })?;
        let token = token::load_or_create(dir)?;
        let app_token = token::load_or_create_file(dir, token::APP_TOKEN_FILE)?;
        let mut tokens = vec![(token, TokenScope::Full), (app_token, TokenScope::App)];
        tokens.extend(config.extra_tokens.iter().cloned());

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let shared = Arc::new(Shared {
            core,
            tokens: RwLock::new(tokens),
            hits: ROUTES.iter().map(|_| AtomicU64::new(0)).collect(),
            max_body: config.max_body_bytes,
            keepalive: config.events_keepalive,
            agent_version: config.agent_version.clone(),
            shutdown: shutdown_rx,
        });
        let sem = Arc::new(Semaphore::new(config.max_connections.max(1)));

        #[cfg(windows)]
        let (task, socket_file) = {
            let mut listener = sys::PipeListener::bind(endpoint.address())?;
            let shared = shared.clone();
            let mut stop = shared.shutdown.clone();
            let task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stopped(&mut stop) => break,
                        r = listener.accept() => match r {
                            Ok(pipe) => spawn_conn(pipe, shared.clone(), &sem),
                            Err(e) => {
                                tracing::warn!("API pipe accept failed: {e}");
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                }
            });
            (task, None::<PathBuf>)
        };

        #[cfg(unix)]
        let (task, socket_file) = {
            let (listener, path) = sys::bind(dir)?;
            let shared = shared.clone();
            let mut stop = shared.shutdown.clone();
            let me = sys::current_uid();
            let task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stopped(&mut stop) => break,
                        r = listener.accept() => match r {
                            Ok((stream, _)) => {
                                // The socket is 0600 in a 0700 folder; this is a second lock.
                                match sys::peer_uid(&stream) {
                                    Ok(uid) if uid == me => spawn_conn(stream, shared.clone(), &sem),
                                    _ => tracing::warn!("API: refused a connection from another user"),
                                }
                            }
                            Err(e) => {
                                tracing::warn!("API socket accept failed: {e}");
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                }
            });
            (task, Some(path))
        };

        let info = EndpointInfo {
            api_version: API_VERSION,
            agent_version: config.agent_version.clone(),
            address: endpoint.address().to_string(),
            pid: std::process::id(),
            token_file: endpoint.token_path().display().to_string(),
        };
        let info_path = endpoint.info_path();
        if let Ok(json) = serde_json::to_vec_pretty(&info)
            && let Err(e) = sys::write_user_only_file(&info_path, &json)
        {
            tracing::warn!("cannot write {}: {e}", info_path.display());
        }
        tracing::info!("local API listening on {}", endpoint.address());

        Ok(ServerHandle {
            endpoint,
            shutdown_tx,
            task,
            shared_hits: Box::new(HitsView(shared.clone())),
            add_token: Box::new(TokenAdder(shared)),
            socket_file,
            info_path,
        })
    }
}

fn spawn_conn<C: Core, IO>(io: IO, shared: Arc<Shared<C>>, sem: &Arc<Semaphore>)
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(permit) = sem.clone().try_acquire_owned() else {
        tracing::warn!("API: too many connections at once; closing a new one");
        return;
    };
    tokio::spawn(async move {
        let _permit = permit;
        serve_connection(io, shared).await;
    });
}

async fn serve_connection<C: Core, IO>(io: IO, shared: Arc<Shared<C>>)
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut stop = shared.shutdown.clone();
    let svc_shared = shared.clone();
    let svc = service_fn(move |req| {
        let shared = svc_shared.clone();
        async move { Ok::<_, Infallible>(handle(&shared, req).await) }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .max_buf_size(64 * 1024);
    let conn = builder.serve_connection(TokioIo::new(io), svc);
    tokio::pin!(conn);
    tokio::select! {
        r = conn.as_mut() => {
            if let Err(e) = r {
                tracing::debug!("API connection ended: {e}");
            }
        }
        _ = stopped(&mut stop) => {
            conn.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
        }
    }
}

/// The body of every answer: one JSON value, or the events stream.
pub(crate) enum ApiBody {
    Full(Option<Bytes>),
    Lines(mpsc::Receiver<Bytes>),
}

impl Body for ApiBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            ApiBody::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            ApiBody::Lines(rx) => rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b)))),
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self, ApiBody::Full(None))
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            ApiBody::Full(Some(b)) => SizeHint::with_exact(b.len() as u64),
            ApiBody::Full(None) => SizeHint::with_exact(0),
            ApiBody::Lines(_) => SizeHint::default(),
        }
    }
}

fn base_response(
    status: StatusCode,
    content_type: &'static str,
    body: ApiBody,
) -> Response<ApiBody> {
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-evani-link-api", HeaderValue::from_static("1"));
    resp
}

fn json_response<T: Serialize>(status: StatusCode, value: &T) -> Response<ApiBody> {
    match serde_json::to_vec(value) {
        Ok(v) => base_response(
            status,
            "application/json",
            ApiBody::Full(Some(Bytes::from(v))),
        ),
        Err(e) => error_response(&ApiError::internal(format!(
            "Evani.Link couldn't write its answer: {e}."
        ))),
    }
}

fn error_response(e: &ApiError) -> Response<ApiBody> {
    let status = StatusCode::from_u16(e.kind.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = serde_json::to_vec(&e.body()).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = base_response(
        status,
        "application/json",
        ApiBody::Full(Some(Bytes::from(body))),
    );
    if e.kind == ErrorKind::Unauthorized {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"evani-link\""),
        );
    }
    resp
}

async fn handle<C: Core>(shared: &Shared<C>, req: Request<Incoming>) -> Response<ApiBody> {
    let mut allow = None;
    let result = handle_inner(shared, req, &mut allow).await;
    match result {
        Ok((id, resp)) => {
            if resp.status().is_success() {
                shared.hits[RouteSpec::index(id)].fetch_add(1, Ordering::Relaxed);
            }
            resp
        }
        Err(e) => {
            let mut resp = error_response(&e);
            if let Some(a) = allow.and_then(|a: String| HeaderValue::from_str(&a).ok()) {
                resp.headers_mut().insert(header::ALLOW, a);
            }
            resp
        }
    }
}

fn authorize<C>(shared: &Shared<C>, headers: &HeaderMap) -> Result<TokenScope, ApiError> {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(ApiError::unauthorized)?;
    let (scheme, rest) = value
        .trim()
        .split_once(' ')
        .ok_or_else(ApiError::unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(ApiError::unauthorized());
    }
    let presented = ApiToken::from_hex(rest).ok_or_else(ApiError::unauthorized)?;
    let tokens = shared.tokens.read().map_err(|_| ApiError::unauthorized())?;
    // Look at every token, so the time taken doesn't say which one nearly matched.
    let mut found = None;
    for (t, scope) in tokens.iter() {
        if t.matches(&presented) && found.is_none() {
            found = Some(*scope);
        }
    }
    found.ok_or_else(ApiError::unauthorized)
}

async fn read_body(body: Incoming, limit: usize) -> Result<Bytes, ApiError> {
    match Limited::new(body, limit).collect().await {
        Ok(c) => Ok(c.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(ApiError::new(
            ErrorKind::TooLarge,
            "too_large",
            format!("The request is too large (at most {} KB).", limit / 1024),
        )),
        Err(e) => Err(ApiError::bad_request(format!(
            "The request couldn't be read: {e}."
        ))),
    }
}

fn parse_json<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Result<T, ApiError> {
    if let Some(ct) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        let mime = ct.split(';').next().unwrap_or("").trim();
        if !mime.eq_ignore_ascii_case("application/json") {
            return Err(ApiError::new(
                ErrorKind::UnsupportedMediaType,
                "unsupported_media_type",
                "Send the request's details as JSON (Content-Type: application/json).",
            ));
        }
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Err(ApiError::bad_request(
            "This request needs its details as a JSON body.",
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        ApiError::bad_request(format!("The request's details weren't understood: {e}."))
    })
}

fn param<T>(p: &Option<String>, parse: fn(&str) -> Result<T, ApiError>) -> Result<T, ApiError> {
    parse(p.as_deref().unwrap_or(""))
}

async fn handle_inner<C: Core>(
    shared: &Shared<C>,
    req: Request<Incoming>,
    allow: &mut Option<String>,
) -> Result<(RouteId, Response<ApiBody>), ApiError> {
    // 1. Token first: an unauthorised caller learns nothing, not even the routes.
    let scope = authorize(shared, req.headers())?;

    // 2. Route.
    let (spec, p) = match routes::match_route(req.method().as_str(), req.uri().path()) {
        RouteMatch::Found { spec, param } => (spec, param),
        RouteMatch::MethodNotAllowed { allowed } => {
            *allow = Some(allowed.join(", "));
            return Err(ApiError::new(
                ErrorKind::MethodNotAllowed,
                "method_not_allowed",
                format!(
                    "{} can't be used with {}. Use {}.",
                    req.uri().path(),
                    req.method(),
                    allowed.join(" or ")
                ),
            ));
        }
        RouteMatch::NotFound => {
            return Err(ApiError::not_found(format!(
                "There is no {} in Evani.Link's control API.",
                req.uri().path()
            )));
        }
    };

    // 3. Scope.
    if spec.changes && scope == TokenScope::ReadOnly {
        return Err(ApiError::forbidden(
            "read_only_token",
            "This program may look at Evani.Link but not change it.",
        ));
    }
    if spec.full_scope_only() && scope == TokenScope::ReadOnly {
        return Err(ApiError::forbidden(
            "read_only_token",
            "Access to media streams and local audio outputs needs the full Evani.Link token.",
        ));
    }
    if scope == TokenScope::App && !spec.app_scope() {
        return Err(ApiError::forbidden(
            "forbidden",
            "This program may only carry app messages and files with Evani.Link, and look \
             at its status and paired computers.",
        ));
    }

    let query = req.uri().query().map(str::to_string);
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let body = read_body(body, shared.max_body).await?;
    let core = &*shared.core;

    // 4 and 5. Body, then the core.
    let resp = match spec.id {
        RouteId::Status => ok(&core.status().await?),
        RouteId::Peers => ok(&PeerList {
            peers: core.peers().await?,
        }),
        RouteId::RemoveAllPeers => ok(&core.remove_all_peers().await?),
        RouteId::RemovePeer => ok(&core.remove_peer(&param(&p, DeviceId::parse)?).await?),
        RouteId::UpdatePeer => ok(&core.update_peer(&param(&p, DeviceId::parse)?).await?),
        RouteId::PairingOffer => ok(&core.pairing_offer().await?),
        RouteId::PairingJoin => {
            let r: JoinRequest = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.pairing_join(r).await?)
        }
        RouteId::Pairing => ok(&core.pairing(&param(&p, PairingId::parse)?).await?),
        RouteId::PairingConfirm => ok(&core.pairing_confirm(&param(&p, PairingId::parse)?).await?),
        RouteId::PairingCancel => ok(&core.pairing_cancel(&param(&p, PairingId::parse)?).await?),
        RouteId::SetOpen => {
            let r: OpenRequest = parse_json(&headers, &body)?;
            if let Some(c) = &r.conditions {
                c.validate()?;
            }
            ok(&core.set_open(r).await?)
        }
        RouteId::Settings => ok(&core.settings().await?),
        RouteId::UpdateSettings => {
            let r: SettingsPatch = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.update_settings(r).await?)
        }
        RouteId::SetPaused => {
            let r: PauseRequest = parse_json(&headers, &body)?;
            ok(&core.set_paused(r).await?)
        }
        RouteId::ClearCache => ok(&core.clear_cache().await?),
        RouteId::Quit => ok(&core.quit().await?),
        RouteId::Jobs => ok(&core.jobs().await?),
        RouteId::SendJob => {
            let r: NewJob = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.send_job(r).await?)
        }
        RouteId::Job => ok(&core.job(&param(&p, JobId::parse)?).await?),
        RouteId::CancelJob => ok(&core.cancel_job(&param(&p, JobId::parse)?).await?),
        RouteId::RetryJob => ok(&core.retry_job(&param(&p, JobId::parse)?).await?),
        RouteId::CheckUpdates => ok(&core.check_updates().await?),
        RouteId::ReportRelease => ok(&core.report_release(parse_json(&headers, &body)?).await?),
        RouteId::ConnectionStats => ok(&core.connection_stats().await?),
        RouteId::Log => {
            let q = routes::parse_log_query(query.as_deref()).map_err(ApiError::bad_request)?;
            ok(&core.log(q).await?)
        }
        RouteId::Events => events_response(shared),
        RouteId::ScreenShare => ok(&core.screen_share().await?),
        RouteId::Camera => ok(&core.camera().await?),
        RouteId::SetCamera => {
            let r: crate::camera::CameraRequest = parse_json(&headers, &body)?;
            ok(&core.set_camera(r).await?)
        }
        RouteId::SelectCamera => {
            let req: crate::CameraSelection = parse_json(&headers, &body)?;
            ok(&core.select_camera(&req.id).await?)
        }
        RouteId::CameraStream => {
            let id = param(&p, DeviceId::parse)?;
            let rx = core.camera_stream(&id).await?;
            base_response(StatusCode::OK, SCREEN_STREAM_TYPE, ApiBody::Lines(rx))
        }
        RouteId::KeychainSetup => ok(&core.keychain_setup(parse_json(&headers, &body)?).await?),
        RouteId::SetMedia => ok(&core.set_media(parse_json(&headers, &body)?).await?),
        RouteId::Peripherals => ok(&core.peripherals().await?),
        RouteId::SetPeripherals => {
            let r: crate::peripherals::PeripheralsRequest = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.set_peripherals(r).await?)
        }
        RouteId::Mic => ok(&core.mic().await?),
        RouteId::SetMic => {
            let r: crate::mic::MicRequest = parse_json(&headers, &body)?;
            ok(&core.set_mic(r).await?)
        }
        RouteId::MicSetup => ok(&core.mic_setup().await?),
        RouteId::ConfigureMic => {
            let req = parse_json(&headers, &body)?;
            ok(&core.configure_mic(req).await?)
        }
        RouteId::AudioOutputs => ok(&core.audio_outputs().await?),
        RouteId::ListenMic => {
            let id = param(&p, DeviceId::parse)?;
            let req: crate::mic::ListenRequest = parse_json(&headers, &body)?;
            if req.output.trim().is_empty() || req.output.len() > 4096 {
                return Err(ApiError::bad_request("Choose a local audio output."));
            }
            let rx = core.listen_mic(&id, req).await?;
            base_response(
                StatusCode::OK,
                crate::mic::MIC_STREAM_TYPE,
                ApiBody::Lines(rx),
            )
        }
        RouteId::MicStream => {
            let id = param(&p, DeviceId::parse)?;
            let rx = core.mic_stream(&id).await?;
            base_response(
                StatusCode::OK,
                crate::mic::MIC_STREAM_TYPE,
                ApiBody::Lines(rx),
            )
        }
        RouteId::SetScreenShare => {
            let r: ShareRequest = parse_json(&headers, &body)?;
            ok(&core.set_screen_share(r).await?)
        }
        RouteId::ScreenSources => ok(&core.screen_sources().await?),
        RouteId::ScreenStream => {
            let id = param(&p, DeviceId::parse)?;
            let q = StreamQuery::parse(query.as_deref())?;
            let rx = core.screen_stream(&id, q).await?;
            base_response(StatusCode::OK, SCREEN_STREAM_TYPE, ApiBody::Lines(rx))
        }
        RouteId::SetScreenSpeaker => {
            let req: crate::SpeakerRequest = parse_json(&headers, &body)?;
            ok(&core.set_screen_speaker(req).await?)
        }
        RouteId::ScreenSound => {
            let id = param(&p, DeviceId::parse)?;
            let standalone = match query.as_deref() {
                None | Some("") | Some("standalone=0") => false,
                Some("standalone=1") => true,
                _ => {
                    return Err(ApiError::bad_request(
                        "Use standalone=1 for sound without a picture.",
                    ));
                }
            };
            let rx = core.screen_sound(&id, standalone).await?;
            base_response(
                StatusCode::OK,
                crate::mic::MIC_STREAM_TYPE,
                ApiBody::Lines(rx),
            )
        }
        RouteId::ScreenKey => ok(&core.screen_key(&param(&p, DeviceId::parse)?).await?),
        RouteId::Input => ok(&core.input().await?),
        RouteId::SetInput => {
            let r: crate::input::InputPatch = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.set_input(r).await?)
        }
        RouteId::ReleaseInput => ok(&core.release_input().await?),
        RouteId::Assist => ok(&core.assist(parse_json(&headers, &body)?).await?),
        RouteId::OpenView => {
            let r: crate::input::ViewRequest = parse_json(&headers, &body)?;
            ok(&core.open_view(r).await?)
        }
        RouteId::CloseView => ok(&core.close_view().await?),
        RouteId::Clipboard => ok(&core.clipboard().await?),
        RouteId::PasteFrom => {
            let id = param(&p, DeviceId::parse)?;
            let r: crate::input::PasteRequest = parse_json(&headers, &body)?;
            ok(&core.paste_from(&id, r).await?)
        }
        RouteId::Diagnostics => ok(&core.diagnostics().await?),
        RouteId::Adapters => ok(&core.adapters().await?),
        RouteId::AppPostMessage => {
            let r: crate::app::AppMessageRequest = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.app_post_message(r).await?)
        }
        RouteId::AppMessages => {
            let q = crate::app::AppMessagesQuery::parse(query.as_deref())?;
            ok(&core.app_messages(q).await?)
        }
        RouteId::AppAck => {
            let r: crate::app::AppAckRequest = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.app_ack(r).await?)
        }
        RouteId::AppExpectFile => {
            let id = param(&p, AppId::parse)?;
            let r: crate::app::AppFileExpect = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.app_expect_file(&id, r).await?)
        }
        RouteId::AppForgetExpected => {
            ok(&core.app_forget_expected(&param(&p, AppId::parse)?).await?)
        }
        RouteId::AppSendFile => {
            let r: crate::app::AppFileRequest = parse_json(&headers, &body)?;
            r.validate()?;
            ok(&core.app_send_file(r).await?)
        }
        RouteId::AppFiles => {
            let channel = crate::app::parse_files_query(query.as_deref())?;
            ok(&core.app_files(channel).await?)
        }
        RouteId::AppFile => ok(&core.app_file(&param(&p, AppId::parse)?).await?),
        RouteId::AppDeleteFile => ok(&core.app_delete_file(&param(&p, AppId::parse)?).await?),
    };
    Ok((spec.id, resp))
}

fn ok<T: Serialize>(value: &T) -> Response<ApiBody> {
    json_response(StatusCode::OK, value)
}

fn line(event: &Event) -> Option<Bytes> {
    let mut v = serde_json::to_vec(event).ok()?;
    v.push(b'\n');
    Some(Bytes::from(v))
}

fn events_response<C: Core>(shared: &Shared<C>) -> Response<ApiBody> {
    // Subscribe before answering, so nothing published after the client sees
    // the answer can be missed.
    let rx = shared.core.subscribe();
    let (tx, body_rx) = mpsc::channel::<Bytes>(64);
    let first = Event::Connected {
        api_version: API_VERSION,
        agent_version: shared.agent_version.clone(),
    };
    tokio::spawn(forward_events(
        rx,
        tx,
        first,
        shared.keepalive,
        shared.shutdown.clone(),
    ));
    base_response(
        StatusCode::OK,
        "application/x-ndjson",
        ApiBody::Lines(body_rx),
    )
}

async fn forward_events(
    mut rx: broadcast::Receiver<Event>,
    tx: mpsc::Sender<Bytes>,
    first: Event,
    keepalive: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let send = |e: &Event| line(e);
    if let Some(l) = send(&first)
        && tx.send(l).await.is_err()
    {
        return;
    }
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + keepalive, keepalive);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let next = tokio::select! {
            _ = tx.closed() => break,
            _ = stopped(&mut stop) => break,
            _ = tick.tick() => Event::Keepalive,
            r = rx.recv() => match r {
                Ok(e) => {
                    tick.reset();
                    e
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => Event::Lagged { missed },
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
        if let Some(l) = send(&next)
            && tx.send(l).await.is_err()
        {
            break;
        }
    }
}

struct HitsView<C>(Arc<Shared<C>>);
struct TokenAdder<C>(Arc<Shared<C>>);

trait HitsDyn: Send + Sync {
    fn hits(&self) -> Vec<u64>;
}
impl<C: Core> HitsDyn for HitsView<C> {
    fn hits(&self) -> Vec<u64> {
        self.0
            .hits
            .iter()
            .map(|h| h.load(Ordering::Relaxed))
            .collect()
    }
}

trait TokensDyn: Send + Sync {
    fn add(&self, token: ApiToken, scope: TokenScope);
    fn remove(&self, token: &ApiToken);
}
impl<C: Core> TokensDyn for TokenAdder<C> {
    fn add(&self, token: ApiToken, scope: TokenScope) {
        if let Ok(mut t) = self.0.tokens.write() {
            t.push((token, scope));
        }
    }
    fn remove(&self, token: &ApiToken) {
        if let Ok(mut t) = self.0.tokens.write() {
            // The main token (first) stays.
            let keep_first = t.first().cloned();
            t.retain(|(x, _)| !x.matches(token));
            if let Some(first) = keep_first
                && !t.iter().any(|(x, _)| x.matches(&first.0))
            {
                t.insert(0, first);
            }
        }
    }
}

/// A running API server. Dropping it without [`ServerHandle::shutdown`]
/// leaves the server running until the runtime stops.
pub struct ServerHandle {
    endpoint: Endpoint,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
    shared_hits: Box<dyn HitsDyn>,
    add_token: Box<dyn TokensDyn>,
    socket_file: Option<PathBuf>,
    info_path: PathBuf,
}

impl ServerHandle {
    /// Where the server listens.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Successful answers per route since the start, in [`ROUTES`] order.
    pub fn route_hits(&self) -> Vec<(&'static RouteSpec, u64)> {
        ROUTES.iter().zip(self.shared_hits.hits()).collect()
    }

    /// Accepts another token from now on (scoped tokens for Evani.App, M15).
    pub fn add_token(&self, token: ApiToken, scope: TokenScope) {
        self.add_token.add(token, scope);
    }

    /// Stops accepting an extra token. The `api-token` file's token stays.
    pub fn remove_token(&self, token: &ApiToken) {
        self.add_token.remove(token);
    }

    /// Stops accepting, ends open connections and events streams (2 s grace),
    /// and removes the socket (macOS) and `api-endpoint.json`.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.task).await;
        if let Some(sock) = &self.socket_file {
            let _ = std::fs::remove_file(sock);
        }
        remove_info_if_ours(&self.info_path);
    }
}

fn remove_info_if_ours(path: &Path) {
    let ours = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<EndpointInfo>(&b).ok())
        .is_some_and(|i| i.pid == std::process::id());
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

/// Resolves once shutdown is asked for. Returns nothing, so no watch guard is
/// held across a later `.await` (that would make the task not `Send`).
async fn stopped(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|s| *s).await;
}
