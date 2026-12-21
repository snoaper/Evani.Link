//! The API client used by the CLI (`evani-link status | peers | pair | join |
//! open | jobs | send-job | settings | stats | log`) and the tray app
//! (BUILD-PLAN M4, M10). One typed method per route, plus [`EventStream`].
//!
//! Every call opens the pipe or socket, checks the program at the other end
//! (see [`ExpectedServer`]) before sending anything, sends one request with
//! the token, and closes. Errors are [`ClientError`]s whose `Display` is the
//! plain sentence to show, e.g. "Evani.Link isn't running on this computer.
//! Start it from the Start menu."

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;

use crate::endpoint::{self, Endpoint, ExpectedServer};
use crate::error::{ClientError, ErrorBody};
use crate::screen::*;
use crate::sys;
use crate::token::{self, ApiToken};
use crate::types::*;

#[cfg(windows)]
type Conn = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type Conn = tokio::net::UnixStream;

/// Largest answer read (the log and job lists stay far below it).
const MAX_RESPONSE: usize = 32 << 20;
/// Longest single events line.
const MAX_EVENT_LINE: usize = 4 << 20;

/// How to authenticate a raw request ([`Client::raw`]); the typed methods use
/// the client's token.
#[derive(Debug, Clone)]
pub enum RawAuth {
    /// The client's own token.
    Token,
    /// No `Authorization` header at all.
    None,
    /// This token instead.
    Other(ApiToken),
    /// This exact `Authorization` header value.
    Header(String),
}

/// An answer to [`Client::raw`].
#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl RawResponse {
    /// The body as JSON.
    pub fn json(&self) -> Result<serde_json::Value, ClientError> {
        serde_json::from_slice(&self.body).map_err(ClientError::protocol)
    }
}

/// A client of one agent's API.
#[derive(Debug, Clone)]
pub struct Client {
    endpoint: Endpoint,
    expected: ExpectedServer,
    fixed_token: Option<ApiToken>,
    cached_token: Arc<Mutex<Option<ApiToken>>>,
    timeout: Duration,
    busy_wait: Duration,
    events_idle: Duration,
}

impl Client {
    /// A client for the agent of this settings folder. It expects the agent
    /// program ([`ExpectedServer::Agent`]) and reads the token from the folder.
    pub fn new(settings_dir: impl Into<PathBuf>) -> Result<Self, ClientError> {
        let dir = settings_dir.into();
        let endpoint = Endpoint::for_settings_dir(&dir).map_err(|e| ClientError::Settings {
            detail: e.to_string(),
        })?;
        Ok(Client {
            endpoint,
            expected: ExpectedServer::Agent,
            fixed_token: None,
            cached_token: Arc::new(Mutex::new(None)),
            timeout: Duration::from_secs(30),
            busy_wait: Duration::from_secs(5),
            events_idle: Duration::from_secs(45),
        })
    }

    /// A client for this user's agent: `$EVANI_LINK_CONFIG_DIR`, else the
    /// per-user settings folder.
    pub fn for_this_user() -> Result<Self, ClientError> {
        Self::new(endpoint::settings_dir(None)?)
    }

    /// Which program to accept at the other end (default: the agent).
    pub fn expect(mut self, expected: ExpectedServer) -> Self {
        self.expected = expected;
        self
    }

    /// Use this token instead of reading the settings folder's file.
    pub fn with_token(mut self, token: ApiToken) -> Self {
        self.fixed_token = Some(token);
        self
    }

    /// Time allowed for one request (default 30 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// An events stream fails after this much silence (default 45 s; the
    /// agent sends `keepalive` every 15 s).
    pub fn with_events_idle(mut self, idle: Duration) -> Self {
        self.events_idle = idle;
        self
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    fn token(&self, reload: bool) -> Result<ApiToken, ClientError> {
        if let Some(t) = &self.fixed_token {
            return Ok(t.clone());
        }
        let mut cache = self
            .cached_token
            .lock()
            .map_err(|_| ClientError::io("token cache poisoned"))?;
        if reload || cache.is_none() {
            *cache = Some(token::read(self.endpoint.settings_dir())?);
        }
        cache.clone().ok_or_else(|| ClientError::TokenMissing {
            path: self.endpoint.token_path().display().to_string(),
        })
    }

    /// Opens the pipe or socket and checks the program at the other end.
    async fn connect(&self) -> Result<Conn, ClientError> {
        #[cfg(windows)]
        {
            let pipe = sys::connect(self.endpoint.address(), self.busy_wait).await?;
            let pid = sys::server_pid(&pipe).map_err(|e| ClientError::NotOurAgent {
                detail: format!("the system can't say which program it is: {e}"),
            })?;
            let mine = sys::current_user_sid().map_err(ClientError::io)?;
            match sys::process_user_sid(pid) {
                Ok(theirs) if theirs == mine => {}
                Ok(_) => {
                    return Err(ClientError::NotOurAgent {
                        detail: format!("process {pid} runs as another user"),
                    });
                }
                Err(e) => {
                    return Err(ClientError::NotOurAgent {
                        detail: format!("can't tell who runs process {pid}: {e}"),
                    });
                }
            }
            self.expected.check_process(Some(pid))?;
            Ok(pipe)
        }
        #[cfg(unix)]
        {
            let stream = sys::connect(
                std::path::Path::new(self.endpoint.address()),
                self.busy_wait,
            )
            .await?;
            match sys::peer_uid(&stream) {
                Ok(uid) if uid == sys::current_uid() => {}
                Ok(uid) => {
                    return Err(ClientError::NotOurAgent {
                        detail: format!("it runs as another user (user ID {uid})"),
                    });
                }
                Err(e) => {
                    return Err(ClientError::NotOurAgent {
                        detail: format!("can't tell who it runs as: {e}"),
                    });
                }
            }
            self.expected.check_process(sys::peer_pid(&stream))?;
            Ok(stream)
        }
    }

    async fn open(&self) -> Result<(SendRequest<Full<Bytes>>, JoinHandle<()>), ClientError> {
        let conn = self.connect().await?;
        let (sender, connection) = http1::handshake(TokioIo::new(conn))
            .await
            .map_err(ClientError::io)?;
        let task = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok((sender, task))
    }

    fn build(
        method: &str,
        path: &str,
        auth: Option<HeaderValue>,
        body: Option<Vec<u8>>,
    ) -> Result<Request<Full<Bytes>>, ClientError> {
        let method = Method::from_bytes(method.as_bytes()).map_err(ClientError::protocol)?;
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "evani-link")
            .header(header::ACCEPT, "application/json");
        if let Some(a) = auth {
            b = b.header(header::AUTHORIZATION, a);
        }
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        b.body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(ClientError::protocol)
    }

    /// Connects and checks the server first, then works out the
    /// `Authorization` header (so "isn't running" wins over "no token", and the
    /// token is read only once the server has passed the check).
    async fn send_once(
        &self,
        method: &str,
        path: &str,
        auth: impl FnOnce() -> Result<Option<HeaderValue>, ClientError>,
        body: Option<Vec<u8>>,
    ) -> Result<RawResponse, ClientError> {
        let fut = async {
            let (mut sender, task) = self.open().await?;
            let req = Self::build(method, path, auth()?, body)?;
            let resp = sender.send_request(req).await.map_err(ClientError::io)?;
            let status = resp.status().as_u16();
            let content_type = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let body = Limited::new(resp.into_body(), MAX_RESPONSE)
                .collect()
                .await
                .map_err(ClientError::io)?
                .to_bytes()
                .to_vec();
            drop(sender);
            task.abort();
            Ok(RawResponse {
                status,
                content_type,
                body,
            })
        };
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    fn bearer(token: &ApiToken) -> Option<HeaderValue> {
        HeaderValue::from_str(&format!("Bearer {}", token.to_hex())).ok()
    }

    /// Sends one request exactly as given and returns the answer as it came,
    /// errors included (diagnostics and tests; prefer the typed methods).
    pub async fn raw(
        &self,
        method: &str,
        path: &str,
        auth: RawAuth,
        body: Option<Vec<u8>>,
    ) -> Result<RawResponse, ClientError> {
        let header = || -> Result<Option<HeaderValue>, ClientError> {
            match auth {
                RawAuth::Token => Ok(Self::bearer(&self.token(false)?)),
                RawAuth::None => Ok(None),
                RawAuth::Other(t) => Ok(Self::bearer(&t)),
                RawAuth::Header(h) => HeaderValue::from_str(&h)
                    .map(Some)
                    .map_err(ClientError::protocol),
            }
        };
        self.send_once(method, path, header, body).await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&(dyn ErasedSerialize + Sync)>,
    ) -> Result<T, ClientError> {
        let bytes = match body {
            Some(b) => Some(b.to_json()?),
            None => None,
        };
        let used = Mutex::new(None::<ApiToken>);
        let first = || -> Result<Option<HeaderValue>, ClientError> {
            let t = self.token(false)?;
            let h = Self::bearer(&t);
            if let Ok(mut u) = used.lock() {
                *u = Some(t);
            }
            Ok(h)
        };
        let mut resp = self.send_once(method, path, first, bytes.clone()).await?;
        if resp.status == 401 && self.fixed_token.is_none() {
            // The agent may have made a new token since we read ours: read it
            // again and retry once. A 401 changed nothing, so this is safe.
            let fresh = self.token(true)?;
            let old = used.lock().ok().and_then(|u| u.clone());
            if old.is_none_or(|o| !fresh.matches(&o)) {
                resp = self
                    .send_once(method, path, || Ok(Self::bearer(&fresh)), bytes)
                    .await?;
            }
        }
        decode(resp)
    }

    // ----- typed routes (see link/docs/API.md) -----

    /// `GET /v1/status`.
    pub async fn status(&self) -> Result<Status, ClientError> {
        self.call("GET", "/v1/status", None).await
    }

    /// `GET /v1/peers`.
    pub async fn peers(&self) -> Result<Vec<Peer>, ClientError> {
        let list: PeerList = self.call("GET", "/v1/peers", None).await?;
        Ok(list.peers)
    }

    /// `DELETE /v1/peers/{id}`: unpair.
    pub async fn remove_peer(&self, id: &DeviceId) -> Result<Ack, ClientError> {
        self.call("DELETE", &format!("/v1/peers/{id}"), None).await
    }

    /// `DELETE /v1/peers`: "Remove all pairings".
    pub async fn remove_all_peers(&self) -> Result<Ack, ClientError> {
        self.call("DELETE", "/v1/peers", None).await
    }

    /// `POST /v1/peers/{id}/update`: "Update Laptop B".
    pub async fn update_peer(&self, id: &DeviceId) -> Result<UpdateProgress, ClientError> {
        self.call("POST", &format!("/v1/peers/{id}/update"), None)
            .await
    }

    /// `POST /v1/pairing/offer`: "Add my other computer".
    pub async fn pairing_offer(&self) -> Result<PairingSession, ClientError> {
        self.call("POST", "/v1/pairing/offer", None).await
    }

    /// `POST /v1/pairing/join`: "Join my other computer".
    pub async fn pairing_join(&self, req: &JoinRequest) -> Result<PairingSession, ClientError> {
        self.call("POST", "/v1/pairing/join", Some(req)).await
    }

    /// `GET /v1/pairing/{id}`.
    pub async fn pairing(&self, id: &PairingId) -> Result<PairingSession, ClientError> {
        self.call("GET", &format!("/v1/pairing/{id}"), None).await
    }

    /// `POST /v1/pairing/{id}/confirm`: Yes to "Pair with Omen 16?".
    pub async fn pairing_confirm(&self, id: &PairingId) -> Result<PairingSession, ClientError> {
        self.call("POST", &format!("/v1/pairing/{id}/confirm"), None)
            .await
    }

    /// `DELETE /v1/pairing/{id}`: cancel, or No.
    pub async fn pairing_cancel(&self, id: &PairingId) -> Result<PairingSession, ClientError> {
        self.call("DELETE", &format!("/v1/pairing/{id}"), None)
            .await
    }

    /// `PUT /v1/open`.
    pub async fn set_open(&self, req: &OpenRequest) -> Result<OpenStatus, ClientError> {
        self.call("PUT", "/v1/open", Some(req)).await
    }

    /// `GET /v1/settings`.
    pub async fn settings(&self) -> Result<Settings, ClientError> {
        self.call("GET", "/v1/settings", None).await
    }

    /// `PUT /v1/settings`.
    pub async fn update_settings(&self, patch: &SettingsPatch) -> Result<Settings, ClientError> {
        self.call("PUT", "/v1/settings", Some(patch)).await
    }

    /// `PUT /v1/paused`.
    pub async fn set_paused(&self, paused: bool) -> Result<PauseState, ClientError> {
        self.call("PUT", "/v1/paused", Some(&PauseRequest { paused }))
            .await
    }

    /// `POST /v1/cache/clear`.
    pub async fn clear_cache(&self) -> Result<CacheCleared, ClientError> {
        self.call("POST", "/v1/cache/clear", None).await
    }

    /// `POST /v1/quit`.
    pub async fn quit(&self) -> Result<Ack, ClientError> {
        self.call("POST", "/v1/quit", None).await
    }

    /// `GET /v1/jobs`.
    pub async fn jobs(&self) -> Result<JobLists, ClientError> {
        self.call("GET", "/v1/jobs", None).await
    }

    /// `POST /v1/jobs`.
    pub async fn send_job(&self, job: &NewJob) -> Result<Job, ClientError> {
        self.call("POST", "/v1/jobs", Some(job)).await
    }

    /// `GET /v1/jobs/{id}`.
    pub async fn job(&self, id: &JobId) -> Result<Job, ClientError> {
        self.call("GET", &format!("/v1/jobs/{id}"), None).await
    }

    /// `POST /v1/jobs/{id}/cancel`.
    pub async fn cancel_job(&self, id: &JobId) -> Result<Job, ClientError> {
        self.call("POST", &format!("/v1/jobs/{id}/cancel"), None)
            .await
    }

    /// `POST /v1/jobs/{id}/retry`.
    pub async fn retry_job(&self, id: &JobId) -> Result<Job, ClientError> {
        self.call("POST", &format!("/v1/jobs/{id}/retry"), None)
            .await
    }

    /// `POST /v1/updates/check`.
    pub async fn check_updates(&self) -> Result<UpdateCheck, ClientError> {
        self.call("POST", "/v1/updates/check", None).await
    }

    pub async fn report_release(&self, report: &ReleaseReport) -> Result<Ack, ClientError> {
        self.call("POST", "/v1/updates/report", Some(report)).await
    }

    /// `GET /v1/stats/connections`.
    pub async fn connection_stats(&self) -> Result<ConnectionStats, ClientError> {
        self.call("GET", "/v1/stats/connections", None).await
    }

    /// `GET /v1/log?since=&limit=`.
    pub async fn log(&self, query: LogQuery) -> Result<LogPage, ClientError> {
        let mut path = "/v1/log".to_string();
        let mut sep = '?';
        if let Some(s) = query.since {
            path.push_str(&format!("{sep}since={s}"));
            sep = '&';
        }
        if let Some(l) = query.limit {
            path.push_str(&format!("{sep}limit={l}"));
        }
        self.call("GET", &path, None).await
    }

    /// `GET /v1/events`: opens the stream. The first event is `connected`.
    pub async fn events(&self) -> Result<EventStream, ClientError> {
        let fut = async {
            let (mut sender, task) = self.open().await?;
            let token = self.token(false)?;
            let req = Self::build("GET", "/v1/events", Self::bearer(&token), None)?;
            let resp = sender.send_request(req).await.map_err(ClientError::io)?;
            let status = resp.status().as_u16();
            if status != 200 {
                let body = Limited::new(resp.into_body(), MAX_RESPONSE)
                    .collect()
                    .await
                    .map_err(ClientError::io)?
                    .to_bytes()
                    .to_vec();
                task.abort();
                return Err(decode::<serde_json::Value>(RawResponse {
                    status,
                    content_type: None,
                    body,
                })
                .err()
                .unwrap_or_else(|| ClientError::protocol("the events stream did not start")));
            }
            Ok(EventStream {
                body: resp.into_body(),
                buf: Vec::new(),
                _sender: sender,
                task,
                idle: self.events_idle,
                done: false,
            })
        };
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| ClientError::Timeout)?
    }
}

impl Client {
    /// `GET /v1/diagnostics`: the text behind "Copy diagnostics".
    pub async fn diagnostics(&self) -> Result<crate::types::Diagnostics, ClientError> {
        self.call("GET", "/v1/diagnostics", None).await
    }

    /// `GET /v1/adapters`: this computer's network adapters.
    pub async fn adapters(&self) -> Result<crate::types::AdapterList, ClientError> {
        self.call("GET", "/v1/adapters", None).await
    }

    /// `GET /v1/input`: shared keyboard and mouse.
    pub async fn input(&self) -> Result<crate::input::InputState, ClientError> {
        self.call("GET", "/v1/input", None).await
    }

    pub async fn assist(
        &self,
        request: &crate::AssistRequest,
    ) -> Result<serde_json::Value, ClientError> {
        self.call("POST", "/v1/input/codex", Some(request)).await
    }

    /// `PUT /v1/input`: change its settings.
    pub async fn set_input(
        &self,
        patch: &crate::input::InputPatch,
    ) -> Result<crate::input::InputState, ClientError> {
        self.call("PUT", "/v1/input", Some(patch)).await
    }

    /// `POST /v1/input/view`: open the full-screen view of `peer` (on monitor
    /// `monitor` here, or the one under the pointer).
    pub async fn open_view(
        &self,
        peer: &crate::types::DeviceId,
        monitor: Option<u32>,
    ) -> Result<crate::input::InputState, ClientError> {
        let req = crate::input::ViewRequest {
            peer: peer.clone(),
            monitor,
        };
        self.call("POST", "/v1/input/view", Some(&req)).await
    }

    /// `DELETE /v1/input/view`: close the full-screen view.
    pub async fn close_view(&self) -> Result<crate::input::InputState, ClientError> {
        self.call("DELETE", "/v1/input/view", None).await
    }

    /// `POST /v1/input/release`.
    pub async fn release_input(&self) -> Result<crate::input::InputState, ClientError> {
        self.call("POST", "/v1/input/release", None).await
    }

    /// `GET /v1/clipboard`: what the paired computers copied last.
    pub async fn clipboard(&self) -> Result<crate::input::ClipboardState, ClientError> {
        self.call("GET", "/v1/clipboard", None).await
    }

    /// `POST /v1/clipboard/{id}/paste`: that computer's copy onto this clipboard
    /// (`into: None`) or into a folder. Files may take a while: give the client a
    /// long timeout ([`Client::with_timeout`]).
    pub async fn paste_from(
        &self,
        id: &DeviceId,
        into: Option<String>,
    ) -> Result<crate::input::PasteResult, ClientError> {
        let body = crate::input::PasteRequest { into };
        self.call("POST", &format!("/v1/clipboard/{id}/paste"), Some(&body))
            .await
    }

    /// `POST /v1/app/messages`.
    pub async fn app_post_message(
        &self,
        req: &crate::app::AppMessageRequest,
    ) -> Result<crate::app::AppMessagePosted, ClientError> {
        self.call("POST", "/v1/app/messages", Some(req)).await
    }

    /// `GET /v1/app/messages?channel=&after=&limit=&wait_ms=`. With `wait_ms`, give
    /// the client a timeout longer than the wait ([`Client::with_timeout`]).
    pub async fn app_messages(
        &self,
        q: &crate::app::AppMessagesQuery,
    ) -> Result<crate::app::AppMessagePage, ClientError> {
        self.call("GET", &format!("/v1/app/messages?{}", q.to_query()), None)
            .await
    }

    /// `POST /v1/app/messages/ack`.
    pub async fn app_ack(&self, channel: &str, up_to: u64) -> Result<Ack, ClientError> {
        let body = crate::app::AppAckRequest {
            channel: channel.to_string(),
            up_to,
        };
        self.call("POST", "/v1/app/messages/ack", Some(&body)).await
    }

    /// `PUT /v1/app/files/expected/{id}`.
    pub async fn app_expect_file(
        &self,
        id: &AppId,
        req: &crate::app::AppFileExpect,
    ) -> Result<crate::app::AppExpected, ClientError> {
        self.call("PUT", &format!("/v1/app/files/expected/{id}"), Some(req))
            .await
    }

    /// `DELETE /v1/app/files/expected/{id}`.
    pub async fn app_forget_expected(&self, id: &AppId) -> Result<Ack, ClientError> {
        self.call("DELETE", &format!("/v1/app/files/expected/{id}"), None)
            .await
    }

    /// `POST /v1/app/files`. Checks the file's SHA-256 first: give the client a
    /// long timeout for a big file ([`Client::with_timeout`]).
    pub async fn app_send_file(
        &self,
        req: &crate::app::AppFileRequest,
    ) -> Result<crate::app::AppFile, ClientError> {
        self.call("POST", "/v1/app/files", Some(req)).await
    }

    /// `GET /v1/app/files?channel=`.
    pub async fn app_files(
        &self,
        channel: Option<&str>,
    ) -> Result<crate::app::AppFileList, ClientError> {
        let path = match channel {
            Some(c) => format!("/v1/app/files?channel={c}"),
            None => "/v1/app/files".to_string(),
        };
        self.call("GET", &path, None).await
    }

    /// `GET /v1/app/files/{id}`.
    pub async fn app_file(&self, id: &AppId) -> Result<crate::app::AppFile, ClientError> {
        self.call("GET", &format!("/v1/app/files/{id}"), None).await
    }

    /// `DELETE /v1/app/files/{id}`.
    pub async fn app_delete_file(&self, id: &AppId) -> Result<Ack, ClientError> {
        self.call("DELETE", &format!("/v1/app/files/{id}"), None)
            .await
    }

    /// `GET /v1/camera` (0.6.4).
    pub async fn camera(&self) -> Result<crate::camera::CameraState, ClientError> {
        self.call("GET", "/v1/camera", None).await
    }

    /// `PUT /v1/camera`: "Let my other PC use this PC's camera" on or off.
    pub async fn set_camera(
        &self,
        sharing: bool,
    ) -> Result<crate::camera::CameraState, ClientError> {
        self.call(
            "PUT",
            "/v1/camera",
            Some(&crate::camera::CameraRequest { sharing }),
        )
        .await
    }

    /// `GET /v1/peripherals` (0.6.4): "Allow peripherals" for each paired PC.
    pub async fn peripherals(&self) -> Result<crate::peripherals::PeripheralsState, ClientError> {
        self.call("GET", "/v1/peripherals", None).await
    }

    /// `PUT /v1/peripherals`: "Allow peripherals" on or off for one paired PC.
    pub async fn set_peripherals(
        &self,
        id: &DeviceId,
        allowed: bool,
    ) -> Result<crate::peripherals::PeripheralsState, ClientError> {
        self.call(
            "PUT",
            "/v1/peripherals",
            Some(&crate::peripherals::PeripheralsRequest {
                peers: vec![crate::peripherals::PeripheralsChange {
                    id: id.clone(),
                    allowed,
                }],
            }),
        )
        .await
    }

    /// `GET /v1/mic` (0.6.4).
    pub async fn mic(&self) -> Result<crate::mic::MicState, ClientError> {
        self.call("GET", "/v1/mic", None).await
    }

    /// `PUT /v1/mic`: `false` is the lending PC's Stop.
    pub async fn set_mic(&self, sharing: bool) -> Result<crate::mic::MicState, ClientError> {
        self.call("PUT", "/v1/mic", Some(&crate::mic::MicRequest { sharing }))
            .await
    }

    /// `GET /v1/mic/sources/{id}/stream`: listens to a PC's microphone. Drop the stream to
    /// stop listening.
    pub async fn mic_stream(&self, id: &DeviceId) -> Result<MicStream, ClientError> {
        self.audio_stream(
            "GET",
            format!("/v1/mic/sources/{}/stream", id.as_str()),
            None,
        )
        .await
    }

    pub async fn mic_setup(&self) -> Result<crate::mic::MicSetup, ClientError> {
        self.call("GET", "/v1/mic/setup", None).await
    }

    pub async fn configure_mic(
        &self,
        req: &crate::mic::ConfigureMic,
    ) -> Result<crate::mic::MicSetup, ClientError> {
        self.call("PUT", "/v1/mic/setup", Some(req)).await
    }

    pub async fn audio_outputs(&self) -> Result<Vec<crate::mic::AudioOutput>, ClientError> {
        self.call("GET", "/v1/mic/outputs", None).await
    }

    pub async fn listen_mic(
        &self,
        id: &DeviceId,
        output: String,
    ) -> Result<MicStream, ClientError> {
        let body = serde_json::to_vec(&crate::mic::ListenRequest { output })
            .map_err(ClientError::protocol)?;
        self.audio_stream(
            "POST",
            format!("/v1/mic/sources/{}/listen", id.as_str()),
            Some(body),
        )
        .await
    }

    async fn audio_stream(
        &self,
        method: &str,
        path: String,
        body: Option<Vec<u8>>,
    ) -> Result<MicStream, ClientError> {
        let fut = async {
            let (mut sender, task) = self.open().await?;
            let token = self.token(false)?;
            let req = Self::build(method, &path, Self::bearer(&token), body)?;
            let resp = sender.send_request(req).await.map_err(ClientError::io)?;
            let status = resp.status().as_u16();
            if status != 200 {
                let body = Limited::new(resp.into_body(), MAX_RESPONSE)
                    .collect()
                    .await
                    .map_err(ClientError::io)?
                    .to_bytes()
                    .to_vec();
                task.abort();
                return Err(decode::<serde_json::Value>(RawResponse {
                    status,
                    content_type: None,
                    body,
                })
                .err()
                .unwrap_or_else(|| ClientError::protocol("the audio stream did not start")));
            }
            Ok(MicStream {
                body: resp.into_body(),
                buf: Vec::new(),
                _sender: sender,
                task,
                done: false,
            })
        };
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    /// `GET /v1/screen/share`.
    pub async fn screen_share(&self) -> Result<ShareState, ClientError> {
        self.call("GET", "/v1/screen/share", None).await
    }

    /// `PUT /v1/screen/share`: "Share this screen" on or off.
    pub async fn set_screen_share(&self, sharing: bool) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: None,
                to: None,
                sharing,
                sound: None,
                quality: None,
            }),
        )
        .await
    }

    /// Start sharing, with an explicit choice about computer sound.
    pub async fn share_screen_with_sound(&self, sound: bool) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: None,
                to: None,
                sharing: true,
                sound: Some(sound),
                quality: None,
            }),
        )
        .await
    }

    /// Share a picture with just the selected computer for this session.
    pub async fn share_screen_to(
        &self,
        id: &DeviceId,
        sound: bool,
    ) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: None,
                to: Some(id.clone()),
                sharing: true,
                sound: Some(sound),
                quality: None,
            }),
        )
        .await
    }

    /// Remember this pairing after the owner's Connect action.
    pub async fn remember_home_share(
        &self,
        id: &DeviceId,
        sound: bool,
    ) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: Some(true),
                to: Some(id.clone()),
                sharing: true,
                sound: Some(sound),
                quality: None,
            }),
        )
        .await
    }

    pub async fn stop_home_connection(&self, id: &DeviceId) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: Some(false),
                to: Some(id.clone()),
                sharing: false,
                sound: None,
                quality: None,
            }),
        )
        .await
    }

    pub async fn set_screen_speaker(
        &self,
        to: Option<&DeviceId>,
    ) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/sound",
            Some(&crate::SpeakerRequest {
                home: None,
                to: to.cloned(),
                temporary: false,
            }),
        )
        .await
    }

    /// Choose a default speaker or microphone on the one saved Home pair.
    pub async fn choose_home_audio(
        &self,
        peer: &DeviceId,
        device: crate::HomeAudioDevice,
        here: bool,
    ) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/sound",
            Some(&crate::SpeakerRequest {
                home: Some(crate::HomeAudioChoice {
                    peer: peer.clone(),
                    device,
                    here,
                }),
                to: None,
                temporary: false,
            }),
        )
        .await
    }

    /// Independent computer sound. The sender must choose this PC.
    pub async fn speaker_stream(&self, id: &DeviceId) -> Result<MicStream, ClientError> {
        self.audio_stream(
            "GET",
            format!("/v1/screen/sources/{}/sound?standalone=1", id.as_str()),
            None,
        )
        .await
    }

    /// Stereo playback sound alongside a current screen view. The audio record
    /// framing is shared with the microphone API, the source and grants are separate.
    pub async fn screen_sound(&self, id: &DeviceId) -> Result<MicStream, ClientError> {
        self.audio_stream(
            "GET",
            format!("/v1/screen/sources/{}/sound", id.as_str()),
            None,
        )
        .await
    }

    /// `PUT /v1/screen/share` with a picture quality too.
    pub async fn set_screen_quality(
        &self,
        sharing: bool,
        quality: ScreenQuality,
    ) -> Result<ShareState, ClientError> {
        self.call(
            "PUT",
            "/v1/screen/share",
            Some(&ShareRequest {
                reconnect: None,
                to: None,
                sharing,
                sound: None,
                quality: Some(quality),
            }),
        )
        .await
    }

    /// `GET /v1/screen/sources`: asks the linked computers now ("Look again").
    pub async fn screen_sources(&self) -> Result<ScreenSources, ClientError> {
        self.call("GET", "/v1/screen/sources", None).await
    }

    /// `GET /v1/screen/sources/{id}/stream`: watches a computer's screen. Drop
    /// the stream to stop watching.
    pub async fn screen_stream(
        &self,
        id: &DeviceId,
        query: &StreamQuery,
    ) -> Result<ScreenStream, ClientError> {
        let path = format!(
            "/v1/screen/sources/{}/stream?{}",
            id.as_str(),
            query.to_query()
        );
        self.picture_stream(path).await
    }

    /// Select a virtual camera source for the running agent.
    pub async fn select_camera(&self, id: &DeviceId) -> Result<crate::CameraState, ClientError> {
        self.call(
            "PUT",
            "/v1/camera/source",
            Some(&crate::CameraSelection { id: id.clone() }),
        )
        .await
    }

    /// Camera-only JPEG stream. No screen access is requested.
    pub async fn camera_stream(&self, id: &DeviceId) -> Result<ScreenStream, ClientError> {
        self.picture_stream(format!("/v1/camera/sources/{}/stream", id.as_str()))
            .await
    }

    /// A single media grant. This never updates input or screen permissions.
    pub async fn set_media(
        &self,
        req: &crate::MediaRequest,
    ) -> Result<crate::PeripheralsState, ClientError> {
        self.call("PUT", "/v1/peripherals/media", Some(req)).await
    }

    async fn picture_stream(&self, path: String) -> Result<ScreenStream, ClientError> {
        let fut = async {
            let (mut sender, task) = self.open().await?;
            let token = self.token(false)?;
            let req = Self::build("GET", &path, Self::bearer(&token), None)?;
            let resp = sender.send_request(req).await.map_err(ClientError::io)?;
            let status = resp.status().as_u16();
            if status != 200 {
                let body = Limited::new(resp.into_body(), MAX_RESPONSE)
                    .collect()
                    .await
                    .map_err(ClientError::io)?
                    .to_bytes()
                    .to_vec();
                task.abort();
                return Err(decode::<serde_json::Value>(RawResponse {
                    status,
                    content_type: None,
                    body,
                })
                .err()
                .unwrap_or_else(|| ClientError::protocol("the picture stream did not start")));
            }
            Ok(ScreenStream {
                body: resp.into_body(),
                buf: Vec::new(),
                _sender: sender,
                task,
                done: false,
            })
        };
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    /// `POST /v1/screen/sources/{id}/key`: asks for a key picture on the stream
    /// that watches that computer (a decoder that starts in the middle needs one).
    pub async fn screen_key(&self, id: &DeviceId) -> Result<KeyAsked, ClientError> {
        self.call(
            "POST",
            &format!("/v1/screen/sources/{}/key", id.as_str()),
            None,
        )
        .await
    }
}

/// `GET /v1/screen/sources/{id}/stream` as [`ScreenRecord`]s.
pub struct ScreenStream {
    body: Incoming,
    buf: Vec<u8>,
    _sender: SendRequest<Full<Bytes>>,
    task: JoinHandle<()>,
    done: bool,
}

impl ScreenStream {
    /// The next record; `None` when the stream ended. Pictures stop after 30 s of
    /// silence (an error), since a sharing computer sends at least one a second.
    pub async fn next(&mut self) -> Option<Result<ScreenRecord, ClientError>> {
        loop {
            match crate::screen::parse_record(&self.buf) {
                Ok(Some((rec, used))) => {
                    self.buf.drain(..used);
                    return Some(Ok(rec));
                }
                Ok(None) => {}
                Err(e) => {
                    self.done = true;
                    return Some(Err(ClientError::protocol(e)));
                }
            }
            if self.done {
                return None;
            }
            match tokio::time::timeout(Duration::from_secs(30), self.body.frame()).await {
                Err(_) => {
                    self.done = true;
                    return Some(Err(ClientError::Timeout));
                }
                Ok(None) => {
                    self.done = true;
                    return None;
                }
                Ok(Some(Err(e))) => {
                    self.done = true;
                    return Some(Err(ClientError::io(e)));
                }
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        self.buf.extend_from_slice(&data);
                    }
                }
            }
        }
    }
}

impl Drop for ScreenStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `GET /v1/mic/sources/{id}/stream` as [`crate::mic::MicRecord`]s (0.6.4).
pub struct MicStream {
    body: Incoming,
    buf: Vec<u8>,
    _sender: SendRequest<Full<Bytes>>,
    task: JoinHandle<()>,
    done: bool,
}

impl MicStream {
    /// The next record; `None` when the stream ended. Sound comes every 20 ms and a `stalled`
    /// record at least every second while it pauses, so 30 s of silence is an error.
    pub async fn next(&mut self) -> Option<Result<crate::mic::MicRecord, ClientError>> {
        loop {
            match crate::mic::parse_mic_record(&self.buf) {
                Ok(Some((rec, used))) => {
                    self.buf.drain(..used);
                    return Some(Ok(rec));
                }
                Ok(None) => {}
                Err(e) => {
                    self.done = true;
                    return Some(Err(ClientError::protocol(e)));
                }
            }
            if self.done {
                return None;
            }
            match tokio::time::timeout(Duration::from_secs(30), self.body.frame()).await {
                Err(_) => {
                    self.done = true;
                    return Some(Err(ClientError::Timeout));
                }
                Ok(None) => {
                    self.done = true;
                    return None;
                }
                Ok(Some(Err(e))) => {
                    self.done = true;
                    return Some(Err(ClientError::io(e)));
                }
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        self.buf.extend_from_slice(&data);
                    }
                }
            }
        }
    }
}

impl Drop for MicStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serialises a request body behind a `dyn`, so `call` stays one function.
trait ErasedSerialize {
    fn to_json(&self) -> Result<Vec<u8>, ClientError>;
}

impl<T: Serialize> ErasedSerialize for T {
    fn to_json(&self) -> Result<Vec<u8>, ClientError> {
        serde_json::to_vec(self).map_err(ClientError::protocol)
    }
}

fn decode<T: DeserializeOwned>(resp: RawResponse) -> Result<T, ClientError> {
    if (200..300).contains(&resp.status) {
        return serde_json::from_slice(&resp.body).map_err(ClientError::protocol);
    }
    match serde_json::from_slice::<ErrorBody>(&resp.body) {
        Ok(e) => Err(ClientError::Api {
            status: resp.status,
            code: e.error.code,
            message: e.error.message,
        }),
        Err(_) => Err(ClientError::Api {
            status: resp.status,
            code: "internal".into(),
            message: format!(
                "Evani.Link answered with an error it didn't explain (HTTP {}).",
                resp.status
            ),
        }),
    }
}

/// `GET /v1/events` as a stream of [`Event`]s.
pub struct EventStream {
    body: Incoming,
    buf: Vec<u8>,
    _sender: SendRequest<Full<Bytes>>,
    task: JoinHandle<()>,
    idle: Duration,
    done: bool,
}

impl EventStream {
    /// The next event; `None` when the agent ended the stream. An error after
    /// [`Client::with_events_idle`] of silence means the agent stopped answering.
    pub async fn next(&mut self) -> Option<Result<Event, ClientError>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                return Some(serde_json::from_slice(&line).map_err(ClientError::protocol));
            }
            if self.done {
                return None;
            }
            match tokio::time::timeout(self.idle, self.body.frame()).await {
                Err(_) => {
                    self.done = true;
                    return Some(Err(ClientError::Timeout));
                }
                Ok(None) => {
                    self.done = true;
                    if !self.buf.iter().all(u8::is_ascii_whitespace) {
                        let rest = std::mem::take(&mut self.buf);
                        return Some(serde_json::from_slice(&rest).map_err(ClientError::protocol));
                    }
                    return None;
                }
                Ok(Some(Err(e))) => {
                    self.done = true;
                    return Some(Err(ClientError::io(e)));
                }
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        if self.buf.len() + data.len() > MAX_EVENT_LINE {
                            self.done = true;
                            return Some(Err(ClientError::protocol("an event line is too long")));
                        }
                        self.buf.extend_from_slice(&data);
                    }
                }
            }
        }
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}
