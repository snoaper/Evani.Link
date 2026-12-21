//! The [`Core`] trait: what the API server asks of the agent, one method per
//! route (BUILD-PLAN M4), and the [`EventBus`] behind `GET /v1/events`.
//!
//! `link-agent` implements [`Core`] on top of `link-core`, `link-trust`,
//! `link-jobs` and `link-update`; [`crate::FakeCore`] implements it in memory for
//! the tests and for M10's mock. The server checks the token, the route, the IDs
//! and the request bodies (each request type's `validate()`) before it calls a
//! method, so a method gets well-formed input only.
//!
//! Rule (SPEC 4.1): "open to jobs" is changed only through [`Core::set_open`],
//! i.e. only by a program of this computer's own user holding the token.

use std::future::Future;

use hyper::body::Bytes;
use tokio::sync::{broadcast, mpsc};

use crate::error::ApiError;
use crate::screen::*;
use crate::types::*;

/// What a route returns: the answer, or an [`ApiError`] with a plain sentence.
pub type ApiResult<T> = Result<T, ApiError>;

/// The agent behind the API. One method per route; see `link/docs/API.md`.
///
/// Implement it with plain `async fn`s; each returned future must be `Send`.
pub trait Core: Send + Sync + 'static {
    /// `GET /v1/status`.
    fn status(&self) -> impl Future<Output = ApiResult<Status>> + Send;
    /// `GET /v1/peers`.
    fn peers(&self) -> impl Future<Output = ApiResult<Vec<Peer>>> + Send;
    /// `DELETE /v1/peers/{id}`: unpair (SPEC 2.5). Tells the other computer if
    /// it is reachable, deletes the pin and that peer's cached job files.
    fn remove_peer(&self, id: &DeviceId) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `DELETE /v1/peers`: "Remove all pairings". Unpairs every computer (telling
    /// each one that is reachable) and starts a fresh, empty paired list; the only
    /// way out of a refused list (`pairings_refused`, BUILD-PLAN M2 robustness 7).
    fn remove_all_peers(&self) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `POST /v1/pairing/offer`: "Add my other computer" (SPEC 2.2 step 1).
    /// Refuse with [`ApiError::premium_needed`] without Premium.
    fn pairing_offer(&self) -> impl Future<Output = ApiResult<PairingSession>> + Send;
    /// `POST /v1/pairing/join`: "Join my other computer" (SPEC 2.2 step 2).
    fn pairing_join(
        &self,
        req: JoinRequest,
    ) -> impl Future<Output = ApiResult<PairingSession>> + Send;
    /// `GET /v1/pairing/{id}`.
    fn pairing(&self, id: &PairingId) -> impl Future<Output = ApiResult<PairingSession>> + Send;
    /// `POST /v1/pairing/{id}/confirm`: "Pair with Omen 16?" answered Yes on
    /// this computer (SPEC 2.2 step 5).
    fn pairing_confirm(
        &self,
        id: &PairingId,
    ) -> impl Future<Output = ApiResult<PairingSession>> + Send;
    /// `DELETE /v1/pairing/{id}`: cancel, or answer No to the question.
    fn pairing_cancel(
        &self,
        id: &PairingId,
    ) -> impl Future<Output = ApiResult<PairingSession>> + Send;
    /// `PUT /v1/open` (SPEC 4.1). Refuse turning it on without Premium.
    fn set_open(&self, req: OpenRequest) -> impl Future<Output = ApiResult<OpenStatus>> + Send;
    /// `GET /v1/settings`.
    fn settings(&self) -> impl Future<Output = ApiResult<Settings>> + Send;
    /// `PUT /v1/settings`: apply the patch (already validated) and return all settings.
    fn update_settings(
        &self,
        patch: SettingsPatch,
    ) -> impl Future<Output = ApiResult<Settings>> + Send;
    /// `PUT /v1/paused`: the tray's "Pause Evani.Link".
    fn set_paused(&self, req: PauseRequest) -> impl Future<Output = ApiResult<PauseState>> + Send;
    /// `POST /v1/cache/clear`: the Settings screen's "Clear cache".
    fn clear_cache(&self) -> impl Future<Output = ApiResult<CacheCleared>> + Send;
    /// `POST /v1/quit`: stop the agent cleanly (Goodbye `quitting` to every peer).
    /// Answer first, then stop.
    fn quit(&self) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `GET /v1/jobs`: both lists of SPEC 5.6.
    fn jobs(&self) -> impl Future<Output = ApiResult<JobLists>> + Send;
    /// `POST /v1/jobs` (body already validated).
    fn send_job(&self, req: NewJob) -> impl Future<Output = ApiResult<Job>> + Send;
    /// `GET /v1/jobs/{id}`.
    fn job(&self, id: &JobId) -> impl Future<Output = ApiResult<Job>> + Send;
    /// `POST /v1/jobs/{id}/cancel` (SPEC 5.5).
    fn cancel_job(&self, id: &JobId) -> impl Future<Output = ApiResult<Job>> + Send;
    /// `POST /v1/jobs/{id}/retry`.
    fn retry_job(&self, id: &JobId) -> impl Future<Output = ApiResult<Job>> + Send;
    /// `POST /v1/updates/check` (SPEC 3.3).
    fn check_updates(&self) -> impl Future<Output = ApiResult<UpdateCheck>> + Send;
    fn report_release(&self, req: ReleaseReport) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `POST /v1/peers/{id}/update`: "Update Laptop B" (SPEC 3.5).
    fn update_peer(&self, id: &DeviceId) -> impl Future<Output = ApiResult<UpdateProgress>> + Send;
    /// `GET /v1/stats/connections` (BUILD-PLAN M2's connection log, summed up).
    fn connection_stats(&self) -> impl Future<Output = ApiResult<ConnectionStats>> + Send;
    /// `GET /v1/log?since=&limit=` (SPEC 7.4).
    fn log(&self, query: LogQuery) -> impl Future<Output = ApiResult<LogPage>> + Send;
    /// `GET /v1/events`: a new subscription to the agent's [`EventBus`].
    fn subscribe(&self) -> broadcast::Receiver<Event>;
    /// `GET /v1/screen/share`: "Share this screen" and who is watching.
    fn screen_share(&self) -> impl Future<Output = ApiResult<ShareState>> + Send;
    /// `GET /v1/camera` (0.6.4): "Let my other PC use this PC's camera", who uses it now,
    /// and the other PCs' cameras on this PC (the setup and the virtual camera).
    fn camera(&self) -> impl Future<Output = ApiResult<crate::camera::CameraState>> + Send;
    /// `PUT /v1/camera`: the switch on or off. Off ends the pictures at once. Turning it on is
    /// for the owner's own click, after the Windows question on this PC (the app asks it).
    fn set_camera(
        &self,
        req: crate::camera::CameraRequest,
    ) -> impl Future<Output = ApiResult<crate::camera::CameraState>> + Send;
    fn select_camera(
        &self,
        _id: &DeviceId,
    ) -> impl Future<Output = ApiResult<crate::CameraState>> + Send {
        std::future::ready(Err(crate::ApiError::unavailable(
            "Virtual camera unavailable.",
        )))
    }
    /// Full token required. A camera never falls back to the computer's screen.
    fn camera_stream(
        &self,
        _id: &DeviceId,
    ) -> impl Future<Output = ApiResult<mpsc::Receiver<Bytes>>> + Send {
        std::future::ready(Err(crate::ApiError::unavailable(
            "Camera preview is unavailable.",
        )))
    }
    /// Mac setup can report the mode or request an add-only Keychain item.
    /// No response ever includes a credential.
    fn keychain_setup(
        &self,
        _request: crate::KeychainSetup,
    ) -> impl Future<Output = ApiResult<crate::KeychainMode>> + Send {
        std::future::ready(Ok(crate::KeychainMode::Unavailable))
    }
    /// Changes only the selected peer and media device.
    fn set_media(
        &self,
        _req: crate::MediaRequest,
    ) -> impl Future<Output = ApiResult<crate::PeripheralsState>> + Send {
        std::future::ready(Err(crate::ApiError::unavailable(
            "Separate media switches are unavailable.",
        )))
    }
    /// `GET /v1/peripherals` (0.6.4): "Allow peripherals" for each paired PC.
    fn peripherals(
        &self,
    ) -> impl Future<Output = ApiResult<crate::peripherals::PeripheralsState>> + Send;
    /// `PUT /v1/peripherals`: set it for the PCs named (body already validated). 404
    /// `unknown_peer` when one isn't paired (then nothing changes). Off ends every stream of that
    /// PC at once.
    fn set_peripherals(
        &self,
        req: crate::peripherals::PeripheralsRequest,
    ) -> impl Future<Output = ApiResult<crate::peripherals::PeripheralsState>> + Send;
    /// `GET /v1/mic` (0.6.4): this PC's microphone (lent, who listens) and the paired PCs that
    /// lend theirs to this PC.
    fn mic(&self) -> impl Future<Output = ApiResult<crate::mic::MicState>> + Send;
    /// `PUT /v1/mic`: `false` is the lending PC's Stop; `true` lends it again (only where
    /// "Allow peripherals" is on).
    fn set_mic(
        &self,
        req: crate::mic::MicRequest,
    ) -> impl Future<Output = ApiResult<crate::mic::MicState>> + Send;
    fn mic_setup(&self) -> impl Future<Output = ApiResult<crate::mic::MicSetup>> + Send;
    fn configure_mic(
        &self,
        req: crate::mic::ConfigureMic,
    ) -> impl Future<Output = ApiResult<crate::mic::MicSetup>> + Send;
    fn audio_outputs(&self)
    -> impl Future<Output = ApiResult<Vec<crate::mic::AudioOutput>>> + Send;
    /// Plays through the named output only while the response stays open.
    fn listen_mic(
        &self,
        id: &DeviceId,
        req: crate::mic::ListenRequest,
    ) -> impl Future<Output = ApiResult<mpsc::Receiver<Bytes>>> + Send;
    /// `GET /v1/mic/sources/{id}/stream`: listens to that PC's microphone; each item is one
    /// record (`screen::json_record`, `mic::audio_record`). Dropping the receiver stops
    /// listening (the other PC closes its microphone once nobody here listens).
    fn mic_stream(
        &self,
        id: &DeviceId,
    ) -> impl Future<Output = ApiResult<mpsc::Receiver<Bytes>>> + Send;
    /// `PUT /v1/screen/share`: turn "Share this screen" on or off. Off ends every
    /// watcher's pictures at once.
    fn set_screen_share(
        &self,
        req: ShareRequest,
    ) -> impl Future<Output = ApiResult<ShareState>> + Send;
    /// `GET /v1/screen/sources`: asks every linked computer on this network, now,
    /// whether it shares its screen ("Look again").
    fn screen_sources(&self) -> impl Future<Output = ApiResult<ScreenSources>> + Send;
    /// `GET /v1/screen/sources/{id}/stream`: starts watching; each item is one
    /// record of the picture stream (`screen::json_record`, `screen::picture_record`).
    /// Dropping the receiver stops the pictures.
    fn screen_stream(
        &self,
        id: &DeviceId,
        query: StreamQuery,
    ) -> impl Future<Output = ApiResult<mpsc::Receiver<Bytes>>> + Send;
    fn set_screen_speaker(
        &self,
        req: crate::SpeakerRequest,
    ) -> impl Future<Output = ApiResult<ShareState>> + Send;
    /// `GET /v1/screen/sources/{id}/sound` listens with or without a picture.
    fn screen_sound(
        &self,
        id: &DeviceId,
        standalone: bool,
    ) -> impl Future<Output = ApiResult<mpsc::Receiver<Bytes>>> + Send;
    /// `POST /v1/screen/sources/{id}/key`: asks the computer whose screen is being
    /// watched through this API for a key picture next (a decoder starts, or
    /// starts again, in the middle of the pictures). 409 `conflict` when no watch
    /// of that screen is running here.
    fn screen_key(&self, id: &DeviceId) -> impl Future<Output = ApiResult<KeyAsked>> + Send;
    /// `GET /v1/input`: shared keyboard and mouse on this computer.
    fn input(&self) -> impl Future<Output = ApiResult<crate::input::InputState>> + Send;
    /// `PUT /v1/input`: change its settings (only the fields given).
    fn set_input(
        &self,
        req: crate::input::InputPatch,
    ) -> impl Future<Output = ApiResult<crate::input::InputState>> + Send;
    /// `POST /v1/input/release`: take this computer's mouse and keyboard back, and
    /// end another computer's control of this one.
    fn release_input(&self) -> impl Future<Output = ApiResult<crate::input::InputState>> + Send;
    fn assist(
        &self,
        _request: crate::AssistRequest,
    ) -> impl Future<Output = ApiResult<serde_json::Value>> + Send {
        async { Err(ApiError::unavailable("Codex control is unavailable.")) }
    }
    /// `POST /v1/input/view`: open the full-screen view of a paired computer, as
    /// its switch hotkey does (0.5.3). 409 `conflict` with the plain reason when
    /// it can't (sharing off, that computer not ready, no such monitor).
    fn open_view(
        &self,
        req: crate::input::ViewRequest,
    ) -> impl Future<Output = ApiResult<crate::input::InputState>> + Send;
    /// `DELETE /v1/input/view`: close it, as the same hotkey again does: every
    /// key and button held on the other computer is let go there.
    fn close_view(&self) -> impl Future<Output = ApiResult<crate::input::InputState>> + Send;
    /// `GET /v1/clipboard`: what each paired computer copied last (metadata only).
    fn clipboard(&self) -> impl Future<Output = ApiResult<crate::input::ClipboardState>> + Send;
    /// `POST /v1/clipboard/{id}/paste`: fetch that computer's copy onto this
    /// clipboard, or into a folder.
    fn paste_from(
        &self,
        id: &DeviceId,
        req: crate::input::PasteRequest,
    ) -> impl Future<Output = ApiResult<crate::input::PasteResult>> + Send;
    /// `GET /v1/diagnostics`: the text behind "Copy diagnostics", secrets masked.
    fn diagnostics(&self) -> impl Future<Output = ApiResult<crate::types::Diagnostics>> + Send;
    /// `GET /v1/adapters`: this computer's network adapters.
    fn adapters(&self) -> impl Future<Output = ApiResult<crate::types::AdapterList>> + Send;

    // --- App messages and files (0.6.0, API.md section 9) ---

    /// `POST /v1/app/messages`: into the outbox on disk before the answer; the same
    /// (to, channel, id) again changes nothing and answers with its current state.
    fn app_post_message(
        &self,
        req: crate::app::AppMessageRequest,
    ) -> impl Future<Output = ApiResult<crate::app::AppMessagePosted>> + Send;
    /// `GET /v1/app/messages`: the inbox after `after`, held up to `wait_ms` when empty.
    fn app_messages(
        &self,
        q: crate::app::AppMessagesQuery,
    ) -> impl Future<Output = ApiResult<crate::app::AppMessagePage>> + Send;
    /// `POST /v1/app/messages/ack`: the app saved everything up to `up_to`.
    fn app_ack(
        &self,
        req: crate::app::AppAckRequest,
    ) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `PUT /v1/app/files/expected/{id}`: take this one file from that computer.
    fn app_expect_file(
        &self,
        id: &AppId,
        req: crate::app::AppFileExpect,
    ) -> impl Future<Output = ApiResult<crate::app::AppExpected>> + Send;
    /// `DELETE /v1/app/files/expected/{id}`.
    fn app_forget_expected(&self, id: &AppId) -> impl Future<Output = ApiResult<Ack>> + Send;
    /// `POST /v1/app/files`: send one file from the channel's `out` folder.
    fn app_send_file(
        &self,
        req: crate::app::AppFileRequest,
    ) -> impl Future<Output = ApiResult<crate::app::AppFile>> + Send;
    /// `GET /v1/app/files?channel=`: newest first, both directions.
    fn app_files(
        &self,
        channel: Option<String>,
    ) -> impl Future<Output = ApiResult<crate::app::AppFileList>> + Send;
    /// `GET /v1/app/files/{id}`: 404 `not_found` when there is none.
    fn app_file(&self, id: &AppId) -> impl Future<Output = ApiResult<crate::app::AppFile>> + Send;
    /// `DELETE /v1/app/files/{id}`: cancel, delete a received file, forget a sent one.
    fn app_delete_file(&self, id: &AppId) -> impl Future<Output = ApiResult<Ack>> + Send;
}

/// The broadcast channel behind `GET /v1/events`. The agent keeps one and
/// publishes every change on it; each events stream subscribes.
#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Event>,
}

impl EventBus {
    /// Events kept for a slow reader before it gets a `lagged` event.
    pub const DEFAULT_CAPACITY: usize = 256;

    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        EventBus { tx }
    }

    /// Sends an event to every open events stream. Never blocks; with nobody
    /// listening the event is simply dropped.
    pub fn publish(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    /// How many events streams are open.
    pub fn listeners(&self) -> usize {
        self.tx.receiver_count()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        EventBus::new(Self::DEFAULT_CAPACITY)
    }
}
