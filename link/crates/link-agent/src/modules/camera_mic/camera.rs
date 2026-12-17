//! Camera sharing in the agent (0.6.4): "Let my other PC use this PC's camera", its trust
//! gate, and, on the PC at the other end, the virtual camera ("<PC name> camera") its call
//! apps see (`link-vcam`). The local API is `/v1/camera` (API.md section 10).
//!
//! Rules:
//! - Each paired computer needs its own saved grant. A specific Camera decision
//!   takes priority over an older combined "Allow peripherals" setting.
//!   `PUT /v1/camera` false is the lending PC's Stop (until it is put back on, the switch is
//!   turned on again for a PC, or the agent starts again). Off is instant: every picture
//!   stops and the camera closes.
//! - A camera stream is answered only for a paired, trusted PC whose link is ready on the
//!   home network (this network or this computer): never over the internet or a relay,
//!   whatever "Same network only" says. The check comes before anything is read, and again
//!   every second while pictures go: unpairing, a dropped link or a path off the home network
//!   ends them at once.
//! - The camera opens only on demand from a permitted preview or virtual camera.
//!   The last viewer leaving ends capture.
//! - Nothing is recorded or saved on either PC: each picture is encoded, sent, decoded and
//!   handed to the virtual camera, and the next one replaces it.
//! - Windows' camera privacy settings stay in charge on both PCs: a refusal is said plainly,
//!   never worked around, and the virtual camera shows it in big letters instead of a black
//!   picture.

use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::EndpointId;
use link_api::{self as api, Event};
use link_core::{
    handshake::LinkState,
    node::{Node, PathStatus, PeerStatus},
    path::{self, PathKind, Scope},
};
use link_proto::StreamKind;
use link_screen::{
    Codec, Dialer, EndReason, FastEvent, Gate, PathCheck, PathFault, ProbeAnswer, RefuseReason,
    ScreenShare, ShareConfig, Source, WatchError, WatchRequest,
};
use link_trust::paired::PairedList;
use link_vcam::wire::Status as CamStatus;
use tokio::sync::{Notify, mpsc, watch};
use tracing::{info, warn};

use crate::product::{Product, screen};

/// Test hook: `pattern` shares a moving test pattern instead of this PC's camera, so tests
/// never open a real camera.
pub const TEST_CAMERA_ENV: &str = "EVANI_LINK_TEST_CAMERA";

/// Test hook: `ready` or `open` puts a stand-in in place of the virtual camera (nothing is
/// added to Windows); with `open` a call app "opens" it at once.
pub const TEST_VCAM_ENV: &str = "EVANI_LINK_TEST_VCAM";

/// How soon a watch that ended for a passing reason is tried again while a call app still has
/// the camera open.
const AGAIN_AFTER: Duration = Duration::from_secs(3);

/// How long the camera's setup check is believed.
const SETUP_FRESH: Duration = Duration::from_secs(5);

/// After the virtual camera couldn't be made: the next try waits this long, then twice as long each time, at most
/// [`RETRY_MAX`]. Until 0.6.7 it was tried again at once, for as long as the cause lasted: with Windows' camera
/// privacy setting blocking it, about 850 tries a second on the owner's PC (21 Nov 2026), a whole processor core, an
/// 8 MB log every half minute and a camera event to every listener each time. A change that can make it work (a
/// PC offering its camera again, the setup check) still tries at once once the wait is over; the wait itself ends
/// with one timer.
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(300);

/// How long to wait before the next try after `tries` failed ones (1 or more).
fn retry_wait(tries: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1u32 << tries.saturating_sub(1).min(16))
        .min(RETRY_MAX)
}

/// How long this PC asks for pictures (JPEG) instead of video after its H.264 decoder couldn't
/// open or kept failing.
const H264_LOST_FOR: Duration = Duration::from_secs(60);

/// After this many pictures in a row that couldn't be decoded the watch ends (about 2 s).
const DECODE_ERRORS: u32 = 60;

/// Until when this PC's H.264 decoder is left alone (see [`H264_LOST_FOR`]).
#[derive(Debug, Default)]
struct DecoderLost(Mutex<Option<Instant>>);

impl DecoderLost {
    const fn new() -> DecoderLost {
        DecoderLost(Mutex::new(None))
    }

    fn lose(&self) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now() + H264_LOST_FOR);
    }

    fn is_lost(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some_and(|until| Instant::now() < until)
    }
}

/// This program's.
static H264_LOST: DecoderLost = DecoderLost::new();

/// "The camera works only when both PCs are on the same home network" (or the microphone).
pub(crate) fn home_only(what: &str) -> String {
    format!("{what} works only when both PCs are on the same home network")
}

/// A camera connection's own path must be direct and on the home network: checked when it
/// opens and every second after.
pub(crate) fn path_check() -> PathCheck {
    home_path_check("The camera")
}

/// A device's own connection (camera or microphone, `what`) must be direct and on the home
/// network.
pub(crate) fn home_path_check(what: &'static str) -> PathCheck {
    Arc::new(move |conn| match path::selected(conn) {
        PathKind::Direct(addr) => match path::link_scope(addr.ip()) {
            Scope::SameNetwork | Scope::ThisComputer => Ok(()),
            Scope::Internet => Err(PathFault::WrongNetwork(format!(
                "{} (this connection goes over the internet).",
                home_only(what)
            ))),
        },
        other => Err(PathFault::NotDirect(format!(
            "{what} needs a direct connection, and this one is \"{other}\"."
        ))),
    })
}

/// What the link's state says about a camera request from a paired PC: only `Ready` on the
/// home network is allowed. A link being made again is `LinkNotReady` (asked again in a
/// moment); a link that is up but not on the home network (the internet, a relay) is
/// `NotSameNetwork`.
pub(crate) fn link_verdict(
    name: &str,
    state: LinkState,
    path: &PathStatus,
) -> Result<(), (RefuseReason, String)> {
    home_verdict("The camera", name, state, path)
}

/// [`link_verdict`] for any device lent on the home network only (`what`: "The camera",
/// "The microphone").
pub(crate) fn home_verdict(
    what: &str,
    name: &str,
    state: LinkState,
    path: &PathStatus,
) -> Result<(), (RefuseReason, String)> {
    if state != LinkState::Ready {
        return Err((
            RefuseReason::LinkNotReady,
            format!(
                "The link to {name} isn't ready for a moment. Evani.Link tries again by itself."
            ),
        ));
    }
    if screen::home_network(path) {
        return Ok(());
    }
    if matches!(path, PathStatus::Waiting(_) | PathStatus::AsleepOffline) {
        return Err((
            RefuseReason::LinkNotReady,
            format!("The link to {name} is changing its path. Evani.Link tries again by itself."),
        ));
    }
    Err((
        RefuseReason::NotSameNetwork,
        format!("{} ({name} is on \"{}\").", home_only(what), path.label()),
    ))
}

const ONLY_PAIRED: &str = "Only your paired PCs can use this camera.";

/// The trust gate for camera streams: on the paired list (and the list is trusted), linked,
/// and on the home network.
pub(crate) fn gate(paired: Arc<Mutex<PairedList>>, node: Node) -> Gate {
    Arc::new(move |peer: &EndpointId| {
        let trusted = {
            let list = paired.lock().unwrap_or_else(|p| p.into_inner());
            list.refusal().is_none() && list.contains(peer)
        };
        if !trusted {
            return Err((RefuseReason::NotPaired, ONLY_PAIRED.to_string()));
        }
        match node.peer(peer) {
            Some(st) => link_verdict(&st.name, st.state, &st.path),
            None => Err((RefuseReason::NotPaired, ONLY_PAIRED.to_string())),
        }
    })
}

/// The camera, or its test stand-in ([`TEST_CAMERA_ENV`]).
pub(crate) fn source_from_hook(v: Option<&str>) -> Source {
    match v.map(str::trim) {
        Some(v) if v.starts_with("pattern") => Source::TestCamera {
            width: link_vcam::wire::WIDTH,
            height: link_vcam::wire::HEIGHT,
        },
        _ => Source::Camera,
    }
}

/// The camera share for this PC (off).
pub(crate) fn new_share(name: &str, gate: Gate) -> ScreenShare {
    let source = source_from_hook(std::env::var(TEST_CAMERA_ENV).ok().as_deref());
    if source != Source::Camera {
        info!("Camera sharing uses the test pattern ({TEST_CAMERA_ENV}).");
    }
    ScreenShare::new(ShareConfig::camera(name, source), gate)
}

/// What the camera's pictures are asked for: 1280 x 720, 30 a second; H.264 when Windows'
/// own decoder is here, else pictures (JPEG, picture mode). The other PC sends the first
/// of these it can make.
pub(crate) fn watch_request() -> WatchRequest {
    watch_request_for(h264_decoder_here() && !H264_LOST.is_lost())
}

/// The Windows receiver may use H.264. The Mac always asks for JPEG.
#[cfg(windows)]
fn h264_decoder_here() -> bool {
    link_screen::decode::h264_available()
}

#[cfg(not(windows))]
fn h264_decoder_here() -> bool {
    false
}

fn watch_request_for(h264: bool) -> WatchRequest {
    WatchRequest {
        codecs: if h264 {
            vec![Codec::H264, Codec::Jpeg]
        } else {
            vec![Codec::Jpeg]
        },
        max_fps: link_vcam::wire::FPS,
        max_width: link_vcam::wire::WIDTH,
        max_height: link_vcam::wire::HEIGHT,
    }
}

// ---------------------------------------------------------------------------
// The PC that uses the other PC's camera
// ---------------------------------------------------------------------------

/// What happens after a watch ended while a call app still has the camera open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Again {
    /// Try again in a moment ([`AGAIN_AFTER`]).
    Soon,
    /// Wait until the other PC says its camera is switched on again.
    WhenSwitchedOn,
    /// Not again (this PC is no longer paired there).
    Never,
}

/// What the virtual camera shows after a refusal, and what happens next.
pub(crate) fn after_refusal(r: RefuseReason) -> (CamStatus, Again) {
    match r {
        RefuseReason::NotSharing => (CamStatus::Off, Again::WhenSwitchedOn),
        RefuseReason::Blocked => (CamStatus::Blocked, Again::Soon),
        RefuseReason::Busy => (CamStatus::Busy, Again::Soon),
        RefuseReason::NotPaired => (CamStatus::NoSignal, Again::Never),
        RefuseReason::NoCodec => (CamStatus::NoSignal, Again::WhenSwitchedOn),
        RefuseReason::CaptureFailed | RefuseReason::NotSameNetwork | RefuseReason::LinkNotReady => {
            (CamStatus::NoSignal, Again::Soon)
        }
    }
}

/// What the virtual camera shows after the pictures ended, and what happens next.
pub(crate) fn after_end(r: EndReason) -> (CamStatus, Again) {
    match r {
        EndReason::SharingStopped => (CamStatus::Off, Again::WhenSwitchedOn),
        EndReason::Blocked => (CamStatus::Blocked, Again::Soon),
        EndReason::CaptureFailed | EndReason::Error | EndReason::Closing => {
            (CamStatus::NoSignal, Again::Soon)
        }
    }
}

/// Where the virtual camera's pictures and statuses go.
pub(crate) trait VcamSink: Send + Sync {
    /// One 1280 x 720 NV12 picture.
    fn frame(&self, nv12: Vec<u8>, time_us: u64);
    /// What to show when no picture comes.
    fn status(&self, s: CamStatus);
}

/// Hears `true` when a call app opens the camera and `false` when it lets go.
pub(crate) type DemandFn = Box<dyn Fn(bool) + Send + Sync>;

/// Makes the virtual camera (the real one, or a stand-in in tests).
pub(crate) trait VcamHost: Send + Sync {
    fn auto_select(&self) -> bool {
        true
    }
    fn name(&self, peer: &str) -> String {
        link_vcam::friendly_name(peer)
    }
    /// The camera component's one-time setup on this PC, read-only.
    fn setup(&self) -> (api::CameraSetup, String);
    /// Makes the camera `name` (it blocks for a moment). It goes when the sink is dropped.
    fn create(&self, name: &str, demand: DemandFn) -> Result<Arc<dyn VcamSink>, String>;
}

/// What the `fail` stand-in says (the words Windows' camera privacy setting gets).
const TEST_REFUSED: &str =
    "Windows' camera privacy settings on this PC are blocking the camera (test).";

/// The stand-in of [`TEST_VCAM_ENV`]: nothing reaches Windows.
struct TestHost {
    open_at_once: bool,
    /// `fail`: every camera is refused, as Windows' camera privacy setting does.
    fail: bool,
}

/// Keeps the "an app opened it" hook alive for as long as the stand-in camera lives (the real
/// one's pipe thread does the same).
struct TestSink {
    _demand: DemandFn,
}

impl VcamSink for TestSink {
    fn frame(&self, nv12: Vec<u8>, _time_us: u64) {
        debug_assert_eq!(nv12.len(), link_vcam::wire::FRAME_BYTES);
    }
    fn status(&self, _s: CamStatus) {}
}

impl VcamHost for TestHost {
    fn setup(&self) -> (api::CameraSetup, String) {
        (
            api::CameraSetup::Ready,
            link_vcam::setup::SetupState::Ready.text().to_string(),
        )
    }

    fn create(&self, _name: &str, demand: DemandFn) -> Result<Arc<dyn VcamSink>, String> {
        if self.fail {
            return Err(TEST_REFUSED.to_string());
        }
        if self.open_at_once {
            demand(true);
        }
        Ok(Arc::new(TestSink { _demand: demand }))
    }
}

#[cfg(not(target_os = "macos"))]
fn api_setup(s: link_vcam::setup::SetupState) -> (api::CameraSetup, String) {
    use link_vcam::setup::SetupState as S;
    let a = match s {
        S::Ready => api::CameraSetup::Ready,
        S::NotSetUp => api::CameraSetup::NotSetUp,
        S::UpdateNeeded => api::CameraSetup::UpdateNeeded,
        S::Unsafe => api::CameraSetup::Unsafe,
        S::Unsupported => api::CameraSetup::Unsupported,
    };
    (a, s.text().to_string())
}

/// The real virtual camera: the component (set up once in Program Files), the locked-down pipe
/// to it and `MFCreateVirtualCamera`.
#[cfg(windows)]
struct WindowsHost;

#[cfg(windows)]
struct WindowsSink {
    slot: Arc<link_vcam::pipe::Slot>,
    cam: Mutex<Option<link_vcam::host::VirtualCamera>>,
    pipe: Mutex<Option<link_vcam::pipe::PipeServer>>,
}

#[cfg(windows)]
impl VcamSink for WindowsSink {
    fn frame(&self, nv12: Vec<u8>, time_us: u64) {
        self.slot.frame(nv12, time_us);
    }
    fn status(&self, s: CamStatus) {
        self.slot.status(s);
    }
}

#[cfg(windows)]
impl Drop for WindowsSink {
    fn drop(&mut self) {
        // The camera leaves the call apps' lists first, then its pipe closes.
        if let Some(cam) = self.cam.lock().unwrap_or_else(|p| p.into_inner()).take() {
            cam.remove();
        }
        drop(self.pipe.lock().unwrap_or_else(|p| p.into_inner()).take());
    }
}

#[cfg(windows)]
impl VcamHost for WindowsHost {
    fn setup(&self) -> (api::CameraSetup, String) {
        api_setup(link_vcam::setup::check())
    }

    fn create(&self, name: &str, demand: DemandFn) -> Result<Arc<dyn VcamSink>, String> {
        use link_vcam::pipe::{Demand, PipeServer};
        // Only this build's copy, in its protected folder, is ever used.
        if link_vcam::setup::check() != link_vcam::setup::SetupState::Ready {
            return Err(link_vcam::setup::check().text().to_string());
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| format!("no random name for the pipe ({e})"))?;
        let pipe_name = link_vcam::pipe_name(random);
        let sid = link_vcam::pipe::current_user_sid().map_err(|e| format!("{e:#}"))?;
        let pipe = PipeServer::start(
            &pipe_name,
            &sid,
            Box::new(link_vcam::pipe::service_client),
            move |d| demand(d == Demand::Opened),
        )
        .map_err(|e| format!("{e:#}"))?;
        let cam =
            link_vcam::host::VirtualCamera::create(name, &pipe_name, &sid).map_err(|e| e.text())?;
        Ok(Arc::new(WindowsSink {
            slot: pipe.slot(),
            cam: Mutex::new(Some(cam)),
            pipe: Mutex::new(Some(pipe)),
        }))
    }
}

/// The camera extension is registered once on the Mac. It only receives
/// pictures after a local source choice and a call app's request.
#[cfg(target_os = "macos")]
struct MacHost;

#[cfg(target_os = "macos")]
impl VcamHost for MacHost {
    fn setup(&self) -> (api::CameraSetup, String) {
        use link_vcam::setup::SetupState;
        match link_vcam::macos::setup() {
            SetupState::Ready=>(api::CameraSetup::Ready,"Evani.Link Camera is available on this Mac.".into()),
            SetupState::NotSetUp=>(api::CameraSetup::NotSetUp,"Choose Set up camera, then approve Evani.Link Camera in macOS.".into()),
            _=>(api::CameraSetup::Unsupported,"Preview is available. Call apps need the signed Mac edition with Evani.Link Camera.".into()),
        }
    }
    fn create(&self, _name: &str, demand: DemandFn) -> Result<Arc<dyn VcamSink>, String> {
        Ok(Arc::new(link_vcam::macos::Producer::start(demand)?))
    }
    fn auto_select(&self) -> bool {
        false
    }
    fn name(&self, _peer: &str) -> String {
        "Evani.Link Camera".into()
    }
}

#[cfg(target_os = "macos")]
impl VcamSink for link_vcam::macos::Producer {
    fn frame(&self, nv12: Vec<u8>, _time_us: u64) {
        self.picture(Some(nv12));
    }
    fn status(&self, s: CamStatus) {
        if s != CamStatus::Live {
            self.picture(None);
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
struct NoHost;

#[cfg(not(any(windows, target_os = "macos")))]
impl VcamHost for NoHost {
    fn setup(&self) -> (api::CameraSetup, String) {
        api_setup(link_vcam::setup::SetupState::Unsupported)
    }
    fn create(&self, _name: &str, _demand: DemandFn) -> Result<Arc<dyn VcamSink>, String> {
        Err(link_vcam::setup::SetupState::Unsupported.text().to_string())
    }
}

#[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
struct MacTestHost;

#[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
impl VcamHost for MacTestHost {
    fn setup(&self) -> (api::CameraSetup, String) {
        (api::CameraSetup::Ready, "Isolated camera test".into())
    }
    fn create(&self, name: &str, demand: DemandFn) -> Result<Arc<dyn VcamSink>, String> {
        TestHost {
            open_at_once: true,
            fail: false,
        }
        .create(name, demand)
    }
    fn auto_select(&self) -> bool {
        MacHost.auto_select()
    }
    fn name(&self, peer: &str) -> String {
        MacHost.name(peer)
    }
}

/// The host for this run: the stand-in when [`TEST_VCAM_ENV`] asks for it.
pub(crate) fn host_from_env() -> Arc<dyn VcamHost> {
    let test = if cfg!(target_os = "macos") && !cfg!(feature = "isolated-desktop-test") {
        None
    } else {
        std::env::var(TEST_VCAM_ENV).ok()
    };
    match test.as_deref().map(str::trim) {
        #[cfg(all(target_os = "macos", feature = "isolated-desktop-test"))]
        Some("mac-call") => Arc::new(MacTestHost),
        Some("open") => Arc::new(TestHost {
            open_at_once: true,
            fail: false,
        }),
        Some("ready") => Arc::new(TestHost {
            open_at_once: false,
            fail: false,
        }),
        Some("fail") => Arc::new(TestHost {
            open_at_once: false,
            fail: true,
        }),
        #[cfg(windows)]
        _ => Arc::new(WindowsHost),
        #[cfg(target_os = "macos")]
        _ => Arc::new(MacHost),
        #[cfg(not(any(windows, target_os = "macos")))]
        _ => Arc::new(NoHost),
    }
}

/// What one virtual camera shows in the API.
struct View {
    now: Mutex<(api::VirtualCameraState, String)>,
    opened: AtomicBool,
    pictures: AtomicU64,
    /// The other PC no longer offers its camera: the camera goes once the app lets go.
    gone_when_closed: AtomicBool,
}

impl View {
    fn set(&self, state: api::VirtualCameraState, text: String) {
        *self.now.lock().unwrap_or_else(|p| p.into_inner()) = (state, text);
    }
    fn get(&self) -> (api::VirtualCameraState, String) {
        self.now.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// One virtual camera, for one paired PC's camera. Dropping it ends its task, and the camera
/// leaves the call apps' lists once its last picture has gone.
struct Bridge {
    peer: EndpointId,
    peer_name: String,
    name: String,
    view: Arc<View>,
    kick: Arc<Notify>,
    _stop: watch::Sender<bool>,
}

#[derive(Default)]
struct Rx {
    bridge: Option<Bridge>,
    /// An explicit choice lasts until this agent exits. Losing the selected
    /// peer must never silently switch a call to another computer's camera.
    selected: Option<EndpointId>,
    /// A camera is being made (it takes a moment, off the async threads).
    making: bool,
    /// The last camera that couldn't be made: for which PC, why, when and how many tries in a row.
    failed: Option<Failed>,
    /// A timer runs for the next try after a failure ([`retry_wait`]).
    retry_armed: bool,
}

struct Failed {
    peer: EndpointId,
    why: String,
    at: Instant,
    tries: u32,
}

/// The receiving side: at most one virtual camera, for the first paired PC on this network
/// that lets this one use its camera.
pub(crate) struct Receiving {
    host: Arc<dyn VcamHost>,
    rx: Mutex<Rx>,
    setup: crate::product::slow::SlowLook<(api::CameraSetup, String)>,
}

impl Receiving {
    pub(crate) fn new(host: Arc<dyn VcamHost>) -> Receiving {
        Receiving {
            host,
            rx: Mutex::new(Rx::default()),
            setup: crate::product::slow::SlowLook::new(SETUP_FRESH),
        }
    }

    fn rx(&self) -> std::sync::MutexGuard<'_, Rx> {
        self.rx.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The setup check, at most every few seconds (it reads the registry and hashes the file,
    /// off the async threads' work).
    fn setup_now(&self) -> (api::CameraSetup, String) {
        self.setup.get(|| self.host.setup())
    }

    /// Does the setup check now (at start, on a blocking thread).
    pub(crate) fn warm(&self) {
        let _ = self.setup_now();
    }

    /// Takes the camera away now (unpaired, or the agent is stopping).
    fn remove(&self, only_for: Option<&EndpointId>) {
        let mut rx = self.rx();
        if !self.host.auto_select() && only_for.is_none_or(|key| rx.selected.as_ref() == Some(key))
        {
            rx.selected = None;
            rx.failed = None;
        }
        if rx
            .bridge
            .as_ref()
            .is_some_and(|b| only_for.is_none_or(|k| *k == b.peer))
            && let Some(b) = rx.bridge.take()
        {
            info!("{} was taken away.", b.name);
        }
    }

    fn view(
        &self,
        sources: &[api::ScreenPeer],
        setup: &(api::CameraSetup, String),
    ) -> api::VirtualCamera {
        use api::VirtualCameraState as V;
        let rx = self.rx();
        if let Some(b) = &rx.bridge {
            let (state, text) = b.view.get();
            return api::VirtualCamera {
                state,
                name: Some(b.name.clone()),
                source: sources
                    .iter()
                    .find(|s| s.id == crate::product::convert::device_id(&b.peer))
                    .cloned()
                    .or_else(|| {
                        Some(api::ScreenPeer {
                            id: crate::product::convert::device_id(&b.peer),
                            name: b.peer_name.clone(),
                        })
                    }),
                pictures: b.view.pictures.load(Ordering::Relaxed),
                text,
            };
        }
        if !self.host.auto_select() && rx.selected.is_none() && !sources.is_empty() {
            return api::VirtualCamera {
                state: if setup.0 == api::CameraSetup::NotSetUp {
                    V::NeedsSetup
                } else {
                    V::None
                },
                text: if setup.0 == api::CameraSetup::Ready {
                    "Choose a paired camera for calls on this Mac.".into()
                } else {
                    setup.1.clone()
                },
                ..Default::default()
            };
        }
        let Some(first) = sources.iter().find(|source| {
            rx.selected
                .is_none_or(|k| crate::product::convert::device_id(&k) == source.id)
        }) else {
            return api::VirtualCamera {
                state: V::None,
                text: if rx.selected.is_some() {
                    "The selected camera is unavailable. Choose a different computer for calls."
                        .into()
                } else {
                    "No paired computer on this network is offering a camera.".into()
                },
                ..Default::default()
            };
        };
        let name = self.host.name(&first.name);
        let (state, text) = match setup.0 {
            api::CameraSetup::Ready => match &rx.failed {
                Some(f) if !rx.making => (V::Failed, f.why.clone()),
                _ => (
                    V::Ready,
                    format!("{name} is being added to your call apps."),
                ),
            },
            api::CameraSetup::Unsupported => (V::Failed, setup.1.clone()),
            _ => (V::NeedsSetup, setup.1.clone()),
        };
        api::VirtualCamera {
            state,
            name: Some(name),
            source: Some(first.clone()),
            pictures: 0,
            text,
        }
    }
}

/// Feeds pictures to the decoder on a thread of its own; the newest win when it falls behind
/// (then a key picture is asked for).
struct Decoding {
    tx: Option<std::sync::mpsc::SyncSender<(Vec<u8>, u64)>>,
    want_key: Arc<AtomicBool>,
    /// The decoder couldn't open, or failed [`DECODE_ERRORS`] pictures in a row: end the watch.
    failed: Arc<AtomicBool>,
}

impl Decoding {
    fn start(codec: Codec, sink: Arc<dyn VcamSink>, view: Arc<View>) -> Decoding {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(Vec<u8>, u64)>(3);
        let want_key = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let (wk, f) = (want_key.clone(), failed.clone());
        let spawned = std::thread::Builder::new()
            .name("evani-camera-decode".into())
            .spawn(move || {
                if !decode_loop(codec, rx, sink, view, wk) {
                    f.store(true, Ordering::SeqCst);
                }
            });
        if let Err(e) = spawned {
            warn!("camera: the decoder thread didn't start: {e}");
            failed.store(true, Ordering::SeqCst);
        }
        Decoding {
            tx: Some(tx),
            want_key,
            failed,
        }
    }

    fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    /// `false`: the picture was dropped (the decoder is behind).
    fn push(&self, data: Vec<u8>, time_us: u64) -> bool {
        match self.tx.as_ref().map(|t| t.try_send((data, time_us))) {
            Some(Ok(())) => true,
            _ => {
                self.want_key.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    fn wants_key(&self) -> bool {
        self.want_key.swap(false, Ordering::Relaxed)
    }
}

/// The decoder for the pictures a watch started with: Windows' own, H.264 or JPEG.
#[cfg(windows)]
enum CameraDecoder {
    H264(link_screen::decode::H264Decoder),
    Jpeg(link_screen::decode::JpegDecoder),
}

/// Elsewhere there is no decoder: none can be made, so `decode_loop` ends the watch.
#[cfg(not(any(windows, target_os = "macos")))]
enum CameraDecoder {}

#[cfg(windows)]
impl CameraDecoder {
    fn new(codec: Codec) -> anyhow::Result<CameraDecoder> {
        Ok(match codec {
            Codec::H264 => CameraDecoder::H264(link_screen::decode::H264Decoder::new()?),
            Codec::Jpeg => CameraDecoder::Jpeg(link_screen::decode::JpegDecoder::new()?),
        })
    }

    /// Decodes one picture into `out` (the virtual camera's 1280 x 720 NV12). `Ok(false)`:
    /// nothing to show yet (the H.264 decoder waits for a key picture).
    fn fit(&mut self, data: &[u8], out: &mut Vec<u8>) -> anyhow::Result<bool> {
        use link_vcam::nv12;
        match self {
            CameraDecoder::H264(d) => Ok(match d.decode(data)? {
                Some(p) => nv12::from_nv12(p.width, p.height, &p.y, p.stride, &p.uv, p.stride, out),
                None => false,
            }),
            CameraDecoder::Jpeg(d) => {
                let p = d.decode(data)?;
                Ok(nv12::from_bgra(p.width, p.height, &p.data, p.stride, out))
            }
        }
    }
}

#[cfg(target_os = "macos")]
struct CameraDecoder(link_vcam::macos::Decoder);
#[cfg(target_os = "macos")]
impl CameraDecoder {
    fn new(codec: Codec) -> anyhow::Result<Self> {
        anyhow::ensure!(codec == Codec::Jpeg, "Mac call camera requires JPEG.");
        Ok(Self(link_vcam::macos::Decoder::default()))
    }
    fn fit(&mut self, data: &[u8], out: &mut Vec<u8>) -> anyhow::Result<bool> {
        self.0.decode(data, out)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl CameraDecoder {
    fn new(codec: Codec) -> anyhow::Result<CameraDecoder> {
        anyhow::bail!("this platform does not have a {} decoder", codec.name())
    }

    fn fit(&mut self, _data: &[u8], _out: &mut Vec<u8>) -> anyhow::Result<bool> {
        match *self {}
    }
}

/// Decodes until the pictures end (`true`), or until the decoder can't open or fails
/// [`DECODE_ERRORS`] pictures in a row (`false`).
fn decode_loop(
    codec: Codec,
    rx: std::sync::mpsc::Receiver<(Vec<u8>, u64)>,
    sink: Arc<dyn VcamSink>,
    view: Arc<View>,
    want_key: Arc<AtomicBool>,
) -> bool {
    let mut dec = match CameraDecoder::new(codec) {
        Ok(d) => d,
        Err(e) => {
            warn!("camera: the {} decoder didn't open: {e:#}", codec.name());
            return false;
        }
    };
    let mut out = Vec::with_capacity(link_vcam::wire::FRAME_BYTES);
    let mut errors = 0u32;
    while let Ok((data, time_us)) = rx.recv() {
        match dec.fit(&data, &mut out) {
            Ok(shown) => {
                errors = 0;
                if shown {
                    let picture = std::mem::replace(
                        &mut out,
                        Vec::with_capacity(link_vcam::wire::FRAME_BYTES),
                    );
                    sink.frame(picture, time_us);
                    view.pictures.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(e) => {
                errors += 1;
                if errors >= DECODE_ERRORS {
                    warn!(
                        "camera: {errors} {} pictures in a row couldn't be decoded ({e:#})",
                        codec.name()
                    );
                    return false;
                }
                want_key.store(true, Ordering::Relaxed);
            }
        }
    }
    true
}

type Changed = Arc<dyn Fn() + Send + Sync>;

/// One watch of the other PC's camera while a call app has the virtual camera open: until
/// the pictures end (or the task is aborted because the app let go).
async fn watch_once(
    node: Node,
    peer: EndpointId,
    peer_name: String,
    cam_name: String,
    sink: Arc<dyn VcamSink>,
    view: Arc<View>,
    changed: Changed,
) -> Again {
    use api::VirtualCameraState as V;
    view.set(V::NoPicture, format!("Connecting to {peer_name}'s camera…"));
    changed();
    let dial: Dialer = Arc::new(move || {
        let node = node.clone();
        Box::pin(async move { node.dial_camera(&peer).await })
    });
    let mut w = match link_screen::watch_fast(dial, &watch_request()).await {
        Ok(w) => w,
        Err(WatchError::Refused { reason, message }) => {
            let (st, again) = after_refusal(reason);
            info!("{peer_name}'s camera: {message} ({})", reason.name());
            sink.status(st);
            view.set(V::NoPicture, message);
            changed();
            return again;
        }
        Err(WatchError::Failed(e)) => {
            sink.status(CamStatus::NoSignal);
            view.set(
                V::NoPicture,
                format!("{peer_name}'s camera can't be reached right now ({e})."),
            );
            changed();
            return Again::Soon;
        }
    };
    info!(
        "Using {peer_name}'s camera ({}x{} at {}, {}).",
        w.started.width, w.started.height, w.started.fps, w.started.encoder
    );
    let decoding = Decoding::start(w.started.codec, sink.clone(), view.clone());
    let mut live = false;
    // Live once a picture is decoded and in the camera, not when one arrives.
    let mut shown = view.pictures.load(Ordering::Relaxed);
    loop {
        match w.next().await {
            Some(FastEvent::Picture(h, data)) => {
                if decoding.failed() {
                    // The watch ends here; the next one asks for pictures if video was the
                    // trouble.
                    let video = w.started.codec == Codec::H264;
                    if video {
                        H264_LOST.lose();
                    }
                    sink.status(CamStatus::NoSignal);
                    view.set(
                        V::NoPicture,
                        if video {
                            format!(
                                "This PC couldn't show the video from {peer_name}'s camera; \
                                 trying again with pictures."
                            )
                        } else {
                            format!(
                                "This PC couldn't show the pictures from {peer_name}'s camera; \
                                 trying again."
                            )
                        },
                    );
                    changed();
                    return Again::Soon;
                }
                if !decoding.push(data, h.pts_us) || decoding.wants_key() {
                    w.request_key();
                }
                if !live && view.pictures.load(Ordering::Relaxed) > shown {
                    live = true;
                    sink.status(CamStatus::Live);
                    view.set(
                        V::InUse,
                        format!("{cam_name} is in use in a call app on this PC."),
                    );
                    changed();
                }
            }
            Some(FastEvent::Stats(_)) | Some(FastEvent::Resumed { .. }) => {}
            Some(FastEvent::Stalled { waited_ms, .. }) => {
                if live && waited_ms >= 2_000 {
                    live = false;
                    shown = view.pictures.load(Ordering::Relaxed);
                    sink.status(CamStatus::NoSignal);
                    view.set(
                        V::NoPicture,
                        format!("The pictures from {peer_name} stopped; connecting again."),
                    );
                    changed();
                }
            }
            Some(FastEvent::Ended { reason, message }) => {
                let (st, again) = after_end(reason);
                info!("{peer_name}'s camera: {message}");
                sink.status(st);
                view.set(V::NoPicture, message);
                changed();
                return again;
            }
            None => {
                sink.status(CamStatus::NoSignal);
                view.set(
                    V::NoPicture,
                    format!("{peer_name} stopped sending pictures."),
                );
                changed();
                return Again::Soon;
            }
        }
    }
}

/// One virtual camera's life: watches while a call app has it open, stops the moment the
/// app lets go, tries again while it stays open.
#[allow(clippy::too_many_arguments)]
async fn run_bridge(
    me: Weak<Product>,
    node: Node,
    peer: EndpointId,
    peer_name: String,
    cam_name: String,
    sink: Arc<dyn VcamSink>,
    view: Arc<View>,
    mut demand: mpsc::UnboundedReceiver<bool>,
    mut stop: watch::Receiver<bool>,
    kick: Arc<Notify>,
) {
    use api::VirtualCameraState as V;
    let changed: Changed = {
        let me = me.clone();
        Arc::new(move || {
            if let Some(p) = me.upgrade() {
                p.publish_camera();
            }
        })
    };
    let ready = |view: &View| {
        view.set(V::Ready, format!("{cam_name} is ready in your call apps."));
    };
    sink.status(CamStatus::NoSignal);
    let mut watching: Option<tokio::task::JoinHandle<Again>> = None;
    let mut again_at: Option<tokio::time::Instant> = None;
    // The camera's own end went away (its pipe closed): nothing more is heard from it, and
    // the camera lives on until it is taken away.
    let mut deaf = false;
    let start = |watching: &mut Option<tokio::task::JoinHandle<Again>>| {
        *watching = Some(tokio::spawn(watch_once(
            node.clone(),
            peer,
            peer_name.clone(),
            cam_name.clone(),
            sink.clone(),
            view.clone(),
            changed.clone(),
        )));
    };
    loop {
        let open = view.opened.load(Ordering::Relaxed);
        let due = again_at.filter(|_| open && watching.is_none());
        tokio::select! {
            d = demand.recv(), if !deaf => match d {
                Some(true) => {
                    if !view.opened.swap(true, Ordering::Relaxed) {
                        info!("A call app opened {cam_name}.");
                    }
                    if watching.is_none() {
                        start(&mut watching);
                    }
                }
                Some(false) => {
                    if view.opened.swap(false, Ordering::Relaxed) {
                        info!("{cam_name} was closed; {peer_name}'s camera is let go.");
                    }
                    if let Some(w) = watching.take() {
                        w.abort();
                    }
                    again_at = None;
                    view.pictures.store(0, Ordering::Relaxed);
                    sink.status(CamStatus::NoSignal);
                    ready(&view);
                    changed();
                    if view.gone_when_closed.load(Ordering::Relaxed)
                        && let Some(p) = me.upgrade()
                    {
                        p.camera_refresh();
                    }
                }
                None => deaf = true,
            },
            r = async { watching.as_mut().expect("checked").await }, if watching.is_some() => {
                watching = None;
                again_at = match r.unwrap_or(Again::Soon) {
                    Again::Soon => Some(tokio::time::Instant::now() + AGAIN_AFTER),
                    Again::WhenSwitchedOn | Again::Never => None,
                };
            }
            _ = kick.notified() => {
                if view.opened.load(Ordering::Relaxed) && watching.is_none() {
                    again_at = None;
                    start(&mut watching);
                }
            }
            _ = async { tokio::time::sleep_until(due.expect("checked")).await }, if due.is_some() => {
                again_at = None;
                start(&mut watching);
            }
            _ = stop.changed() => break,
        }
    }
    if let Some(w) = watching.take() {
        w.abort();
    }
}

impl Product {
    /// Wiring done once at start: what the other PCs say about their cameras, and who uses
    /// this one.
    pub(crate) fn start_camera(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.camera.on_announce(Arc::new(move |peer, st| {
            if let Some(p) = weak.upgrade() {
                info!(
                    "{} {} camera sharing.",
                    st.name,
                    if st.sharing {
                        "switched on"
                    } else {
                        "switched off"
                    }
                );
                let on = st.sharing;
                p.camera_seen.set(peer, st);
                p.camera_refresh();
                if on {
                    p.camera_kick(&peer);
                }
                p.publish_camera();
            }
        }));
        let weak = Arc::downgrade(self);
        let mut watchers = self.camera.subscribe_watchers();
        tokio::spawn(async move {
            let mut before: Vec<EndpointId> = Vec::new();
            while watchers.changed().await.is_ok() {
                let Some(p) = weak.upgrade() else { return };
                let now = p.camera.watchers();
                for k in now.iter().filter(|k| !before.contains(k)) {
                    info!("{} is using this camera.", screen::screen_peer(&p, k).name);
                }
                for k in before.iter().filter(|k| !now.contains(k)) {
                    info!(
                        "{} stopped using this camera; it is closed.",
                        screen::screen_peer(&p, k).name
                    );
                }
                before = now;
                p.publish_camera();
            }
        });
    }

    /// The paired PCs on the home network that let this one use their camera.
    fn camera_sources(&self) -> Vec<(EndpointId, api::ScreenPeer)> {
        let paired = self.paired_list();
        self.camera_seen
            .sharing()
            .into_iter()
            .filter(|(k, _)| paired.contains(k))
            .filter(|(k, _)| {
                self.node
                    .peer(k)
                    .is_some_and(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
            })
            .map(|(k, st)| {
                let mut peer = screen::screen_peer(self, &k);
                if peer.name.is_empty() {
                    peer.name = st.name;
                }
                (k, peer)
            })
            .collect()
    }

    fn camera_state(&self) -> api::CameraState {
        let in_use_by = self
            .camera
            .watchers()
            .first()
            .map(|k| screen::screen_peer(self, k));
        let mut s = api::CameraState::new(self.camera.sharing(), in_use_by);
        let sources: Vec<api::ScreenPeer> =
            self.camera_sources().into_iter().map(|(_, p)| p).collect();
        let setup = self.camera_rx.setup_now();
        s.virtual_camera = self.camera_rx.view(&sources, &setup);
        s.sources = sources;
        s.setup = setup.0;
        s.setup_text = setup.1;
        s
    }

    pub(crate) fn publish_camera(&self) {
        self.bus.publish(Event::Camera {
            camera: Box::new(self.camera_state()),
        });
    }

    /// The other PC switched its camera (back) on: a call app waiting here tries now.
    fn camera_kick(&self, peer: &EndpointId) {
        if let Some(b) = self.camera_rx.rx().bridge.as_ref()
            && b.peer == *peer
        {
            b.kick.notify_one();
        }
    }

    /// Select only an offered camera, and never change sources during a call.
    pub(crate) fn api_select_camera(
        self: &Arc<Self>,
        id: &api::DeviceId,
    ) -> api::ApiResult<api::CameraState> {
        let key =
            crate::product::convert::endpoint_id(id).ok_or_else(api::ApiError::unknown_peer)?;
        if self.camera_rx.setup_now().0 != api::CameraSetup::Ready {
            return Err(api::ApiError::conflict(
                "conflict",
                "Set up the virtual camera first.",
            ));
        }
        if !self.camera_sources().iter().any(|(k, _)| *k == key) {
            return Err(api::ApiError::conflict(
                "conflict",
                "This computer is not offering its camera on this network.",
            ));
        }
        {
            let mut rx = self.camera_rx.rx();
            if rx
                .bridge
                .as_ref()
                .is_some_and(|b| b.peer != key && b.view.opened.load(Ordering::Acquire))
            {
                return Err(api::ApiError::conflict(
                    "conflict",
                    "Close the camera in your call app before switching.",
                ));
            }
            rx.selected = Some(key);
            rx.failed = None;
        }
        self.camera_refresh();
        self.publish_camera();
        Ok(self.camera_state())
    }

    /// Makes the virtual camera for the first PC that offers its camera (once this PC is set
    /// up), or takes it away when none does. A camera a call app has open stays until the app
    /// lets go (it shows why there are no pictures).
    pub(crate) fn camera_refresh(self: &Arc<Self>) {
        let sources = self.camera_sources();
        let setup = self.camera_rx.setup_now();
        let mut rx = self.camera_rx.rx();
        if let Some(b) = &rx.bridge {
            let offered = setup.0 == api::CameraSetup::Ready
                && rx.selected.is_none_or(|k| k == b.peer)
                && sources.iter().any(|(k, _)| *k == b.peer);
            if offered {
                b.view.gone_when_closed.store(false, Ordering::Relaxed);
            } else if b.view.opened.load(Ordering::Relaxed) {
                b.view.gone_when_closed.store(true, Ordering::Relaxed);
            } else if let Some(b) = rx.bridge.take() {
                info!("{} left your call apps.", b.name);
            }
        }
        if rx.bridge.is_some()
            || rx.making
            || setup.0 != api::CameraSetup::Ready
            || (!self.camera_rx.host.auto_select() && rx.selected.is_none())
        {
            return;
        }
        let Some((peer, source)) = sources
            .into_iter()
            .find(|(k, _)| rx.selected.is_none_or(|id| id == *k))
        else {
            return;
        };
        // It failed for this PC a moment ago: the next try waits (one timer), never again at once.
        if let Some(f) = &rx.failed
            && f.peer == peer
        {
            let wait = retry_wait(f.tries);
            let since = f.at.elapsed();
            if since < wait {
                if !rx.retry_armed {
                    rx.retry_armed = true;
                    let me = Arc::downgrade(self);
                    let left = wait - since;
                    tokio::spawn(async move {
                        tokio::time::sleep(left).await;
                        if let Some(p) = me.upgrade() {
                            p.camera_rx.rx().retry_armed = false;
                            p.camera_refresh();
                        }
                    });
                }
                return;
            }
        }
        rx.making = true;
        drop(rx);
        let me = self.clone();
        let host = self.camera_rx.host.clone();
        tokio::spawn(async move {
            let name = host.name(&source.name);
            let (demand_tx, demand_rx) = mpsc::unbounded_channel::<bool>();
            let made = {
                let name = name.clone();
                tokio::task::spawn_blocking(move || {
                    host.create(
                        &name,
                        Box::new(move |open| {
                            let _ = demand_tx.send(open);
                        }),
                    )
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            };
            let still_offered = me.camera_sources().iter().any(|(k, _)| *k == peer);
            let mut rx = me.camera_rx.rx();
            rx.making = false;
            if !still_offered
                || rx.selected.is_some_and(|k| k != peer)
                || (!me.camera_rx.host.auto_select() && rx.selected != Some(peer))
            {
                drop(rx);
                drop(made);
                me.camera_refresh();
                me.publish_camera();
                return;
            }
            match made {
                Ok(sink) => {
                    info!("{name} is ready in your call apps.");
                    rx.failed = None;
                    let view = Arc::new(View {
                        now: Mutex::new((
                            api::VirtualCameraState::Ready,
                            format!("{name} is ready in your call apps."),
                        )),
                        opened: AtomicBool::new(false),
                        pictures: AtomicU64::new(0),
                        gone_when_closed: AtomicBool::new(false),
                    });
                    let kick = Arc::new(Notify::new());
                    let (stop_tx, stop_rx) = watch::channel(false);
                    tokio::spawn(run_bridge(
                        Arc::downgrade(&me),
                        me.node.clone(),
                        peer,
                        source.name.clone(),
                        name.clone(),
                        sink,
                        view.clone(),
                        demand_rx,
                        stop_rx,
                        kick.clone(),
                    ));
                    rx.bridge = Some(Bridge {
                        peer,
                        peer_name: source.name.clone(),
                        name,
                        view,
                        kick,
                        _stop: stop_tx,
                    });
                }
                Err(why) => {
                    let tries = match &rx.failed {
                        Some(f) if f.peer == peer => f.tries.saturating_add(1),
                        _ => 1,
                    };
                    warn!(
                        "{name} couldn't be added: {why} (try {tries}; the next in {} s)",
                        retry_wait(tries).as_secs()
                    );
                    rx.failed = Some(Failed {
                        peer,
                        why,
                        at: Instant::now(),
                        tries,
                    });
                }
            }
            drop(rx);
            me.publish_camera();
            // Something changed while it was being made.
            me.camera_refresh();
        });
    }

    /// A peer's link changed: tell it this camera is offered (it just came back) and ask what
    /// it offers; or, when the link left the home network or dropped, end its pictures now and
    /// forget what it said.
    pub(crate) fn camera_on_peer(self: &Arc<Self>, st: &PeerStatus) {
        if st.state == LinkState::Ready && screen::home_network(&st.path) {
            if self.camera.status_for(&st.key).sharing {
                self.camera_announce_to(vec![st.key]);
            }
            self.camera_probe(st.key);
        } else {
            if self.camera.end_watch(&st.key) {
                info!(
                    "The link to {} went away: its use of this camera ended.",
                    st.name
                );
            }
            let was = self.camera_seen.sharing().iter().any(|(k, _)| *k == st.key);
            self.camera_seen.forget(&st.key);
            if was {
                self.camera_refresh();
                self.publish_camera();
            }
        }
    }

    /// The pairing is gone: its pictures end now, its camera leaves this PC.
    pub(crate) fn camera_forget(&self, key: &EndpointId) {
        self.camera.end_watch(key);
        self.camera_seen.forget(key);
        self.camera_rx.remove(Some(key));
        self.publish_camera();
    }

    /// The agent is stopping: every picture ends and the virtual camera goes.
    pub(crate) fn camera_close(&self) {
        self.camera.close();
        self.camera_rx.remove(None);
    }

    /// Tells each PC whether this camera is lent to it now (each hears its own answer).
    pub(crate) fn camera_announce_to(self: &Arc<Self>, keys: Vec<EndpointId>) {
        for key in keys {
            let Some(conn) = self.node.connection(&key) else {
                continue;
            };
            let status = self.camera.status_for(&key);
            tokio::spawn(async move {
                if let Err(e) = link_screen::announce_on(&conn, StreamKind::Camera, &status).await {
                    tracing::debug!("camera: couldn't tell {}: {e:#}", key.fmt_short());
                }
            });
        }
    }

    fn camera_probe(self: &Arc<Self>, key: EndpointId) {
        let Some(conn) = self.node.connection(&key) else {
            return;
        };
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            let answer = link_screen::probe_on(&conn, StreamKind::Camera).await;
            let Some(p) = me.upgrade() else { return };
            match answer {
                Ok(ProbeAnswer::Status(st)) => {
                    let on = st.sharing;
                    p.camera_seen.set(key, st);
                    p.camera_refresh();
                    if on {
                        p.camera_kick(&key);
                    }
                    p.publish_camera();
                }
                Ok(ProbeAnswer::Refused { .. }) => {
                    p.camera_seen.forget(&key);
                    p.camera_refresh();
                    p.publish_camera();
                }
                // An older Evani.Link has no cameras; or no answer in time.
                Err(e) => tracing::debug!("camera: no answer from {}: {e:#}", key.fmt_short()),
            }
        });
    }

    /// The local viewer uses the existing camera-only connection. JPEG works in both
    /// WebKit and WebView2, even without a virtual camera or hardware decoder.
    pub(crate) async fn api_camera_stream(
        self: &Arc<Self>,
        id: &api::DeviceId,
    ) -> api::ApiResult<mpsc::Receiver<bytes::Bytes>> {
        let key =
            crate::product::convert::endpoint_id(id).ok_or_else(api::ApiError::unknown_peer)?;
        {
            let paired = self.paired_list();
            if paired.refusal().is_some() || !paired.contains(&key) {
                return Err(api::ApiError::unknown_peer());
            }
        }
        let status = self
            .node
            .peer(&key)
            .ok_or_else(api::ApiError::unknown_peer)?;
        link_verdict(&status.name, status.state, &status.path).map_err(
            |(reason, msg)| match reason {
                RefuseReason::NotPaired => api::ApiError::unknown_peer(),
                RefuseReason::LinkNotReady => api::ApiError::link_not_ready(msg),
                _ => api::ApiError::conflict("conflict", msg),
            },
        )?;
        let peer = screen::screen_peer(self, &key);
        let node = self.node.clone();
        let dial: Dialer = Arc::new(move || {
            let node = node.clone();
            Box::pin(async move { node.dial_camera(&key).await })
        });
        let watching = link_screen::watch_fast(dial, &watch_request_for(false))
            .await
            .map_err(|e| match e {
                WatchError::Refused { message, .. } => api::ApiError::conflict("conflict", message),
                WatchError::Failed(e) => {
                    api::ApiError::unavailable(format!("The camera could not be reached. {e}"))
                }
            })?;
        Ok(screen::stream_fast(peer, watching, Arc::new(Notify::new())))
    }

    /// `GET /v1/camera`.
    pub(crate) fn api_camera(self: &Arc<Self>) -> api::CameraState {
        // The one-time setup may have just been done.
        self.camera_refresh();
        self.camera_state()
    }

    /// `PUT /v1/camera`. `false` is the lending PC's Stop: every picture ends at once. `true`
    /// lends it again, only to the PCs "Allow peripherals" is on for (409 when it is on for
    /// none).
    pub(crate) fn api_set_camera(self: &Arc<Self>, on: bool) -> api::ApiResult<api::CameraState> {
        if on && !self.any_media_allowed(api::MediaDevice::Camera) {
            return Err(api::ApiError::conflict(
                "conflict",
                "Choose a paired computer before sharing this device.",
            ));
        }
        let was = self.peripherals.set_stopped(api::MediaDevice::Camera, !on);
        if was == on {
            info!(
                "This PC's camera is {} for the PCs Allow peripherals is on for.",
                if on { "lent again" } else { "stopped" }
            );
        }
        let (_, changed, _) = self.apply_peripherals();
        if changed {
            let keys = self
                .node
                .peers()
                .into_iter()
                .filter(|s| s.state == LinkState::Ready && screen::home_network(&s.path))
                .map(|s| s.key)
                .collect();
            self.camera_announce_to(keys);
        }
        let state = self.camera_state();
        self.bus.publish(Event::Camera {
            camera: Box::new(state.clone()),
        });
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A camera that can't be made is tried again after 2 s, then 4, 8 … never more than every 5 minutes.
    #[test]
    fn a_failed_camera_waits_longer_each_time() {
        assert_eq!(retry_wait(1), Duration::from_secs(2));
        assert_eq!(retry_wait(2), Duration::from_secs(4));
        assert_eq!(retry_wait(3), Duration::from_secs(8));
        assert_eq!(retry_wait(9), Duration::from_secs(300));
        assert_eq!(retry_wait(u32::MAX), Duration::from_secs(300));
        assert_eq!(retry_wait(0), Duration::from_secs(2));
    }

    /// Only `Ready` on the home network (this network or this computer) lets a camera be used:
    /// never the internet, a relay, or a link being made again.
    #[test]
    fn the_camera_is_for_the_home_network_only() {
        let states = [
            LinkState::Connecting,
            LinkState::Authenticating,
            LinkState::VersionCheck,
            LinkState::PremiumCheck,
            LinkState::Ready,
            LinkState::UpdateNeeded,
            LinkState::Updating,
            LinkState::PremiumNeeded,
            LinkState::Reconnecting,
            LinkState::Asleep,
            LinkState::WaitingDirect,
            LinkState::Closed,
        ];
        let paths = [
            PathStatus::DirectThisComputer,
            PathStatus::DirectSameNetwork,
            PathStatus::DirectInternet,
            PathStatus::Relayed,
            PathStatus::Waiting("no direct path yet".into()),
            PathStatus::AsleepOffline,
        ];
        for state in states {
            for path in &paths {
                let v = link_verdict("Omen", state, path);
                let allowed = state == LinkState::Ready
                    && matches!(
                        path,
                        PathStatus::DirectThisComputer | PathStatus::DirectSameNetwork
                    );
                assert_eq!(v.is_ok(), allowed, "{state:?} on {path:?}");
                if state == LinkState::Ready
                    && matches!(path, PathStatus::DirectInternet | PathStatus::Relayed)
                {
                    let (reason, message) = v.unwrap_err();
                    assert_eq!(reason, RefuseReason::NotSameNetwork, "{path:?}");
                    assert!(message.contains("same home network"), "{message}");
                }
            }
        }
    }

    #[test]
    fn tests_never_open_a_real_camera_unless_asked() {
        assert_eq!(source_from_hook(None), Source::Camera);
        assert_eq!(source_from_hook(Some("nonsense")), Source::Camera);
        assert_eq!(
            source_from_hook(Some("pattern")),
            Source::TestCamera {
                width: 1280,
                height: 720
            }
        );
        assert!(source_from_hook(Some(" pattern:640x360 ")).is_camera());
    }

    /// Windows' privacy settings show as "blocked" (and are tried again in a moment, in case
    /// the owner changed them there); switched off waits for it to be switched on; an unpaired
    /// PC is never asked again.
    #[test]
    fn what_the_virtual_camera_shows() {
        assert_eq!(
            after_refusal(RefuseReason::Blocked),
            (CamStatus::Blocked, Again::Soon)
        );
        assert_eq!(
            after_refusal(RefuseReason::NotSharing),
            (CamStatus::Off, Again::WhenSwitchedOn)
        );
        assert_eq!(
            after_refusal(RefuseReason::NotPaired),
            (CamStatus::NoSignal, Again::Never)
        );
        assert_eq!(
            after_refusal(RefuseReason::Busy),
            (CamStatus::Busy, Again::Soon)
        );
        assert_eq!(
            after_end(EndReason::SharingStopped),
            (CamStatus::Off, Again::WhenSwitchedOn)
        );
        assert_eq!(
            after_end(EndReason::Blocked),
            (CamStatus::Blocked, Again::Soon)
        );
        assert_eq!(after_end(EndReason::Error).0, CamStatus::NoSignal);
    }

    #[test]
    fn the_watch_asks_for_720p30_h264_then_pictures() {
        let r = watch_request_for(true);
        assert_eq!(r.codecs, vec![Codec::H264, Codec::Jpeg]);
        assert_eq!((r.max_width, r.max_height, r.max_fps), (1280, 720, 30));
        // Without Windows' H.264 decoder: pictures only.
        assert_eq!(watch_request_for(false).codecs, vec![Codec::Jpeg]);
        // This PC's own choice is one of the two.
        assert_eq!(
            watch_request().codecs,
            watch_request_for(h264_decoder_here() && !H264_LOST.is_lost()).codecs
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_call_camera_never_chooses_another_source() {
        let rx = Receiving::new(Arc::new(MacHost));
        let source = |x: u8| {
            let key = iroh::SecretKey::from_bytes(&[x; 32]).public();
            (
                key,
                api::ScreenPeer {
                    id: crate::product::convert::device_id(&key),
                    name: "Desk".into(),
                },
            )
        };
        let (key, a) = source(9);
        let (_, b) = source(10);
        let setup = (api::CameraSetup::Ready, String::new());
        assert!(!rx.host.auto_select());
        assert!(rx.view(&[a.clone(), b.clone()], &setup).source.is_none());
        rx.rx().selected = Some(key);
        let selected = rx.view(&[b.clone(), a.clone()], &setup);
        assert_eq!(selected.name.as_deref(), Some("Evani.Link Camera"));
        assert_eq!(selected.source.unwrap().id, a.id);
        assert!(rx.view(&[b], &setup).source.is_none());
        rx.remove(Some(&key));
        assert!(rx.view(&[a], &setup).source.is_none());
    }

    /// Picture mode end to end on this side: a JPEG from the other PC goes into the virtual
    /// camera's frame using the receiving computer's native image decoder.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_picture_mode_picture_fills_the_virtual_camera() {
        use link_screen::{Quality, Source, make};
        let req = watch_request_for(false);
        let source = Source::TestCamera {
            width: 1280,
            height: 720,
        };
        let mut maker =
            make::open_in_memory(&source, Codec::Jpeg, &req, Quality::default()).expect("a maker");
        let mut dec = CameraDecoder::new(Codec::Jpeg).unwrap();
        let mut out = Vec::new();
        let mut shown = 0;
        for _ in 0..4 {
            if let make::Next::Picture(p) = maker
                .next(std::time::Duration::from_millis(35), false)
                .unwrap()
            {
                assert!(dec.fit(&p.data, &mut out).unwrap());
                assert_eq!(out.len(), link_vcam::wire::FRAME_BYTES);
                assert_ne!(out, link_vcam::nv12::black());
                shown += 1;
            }
        }
        assert!(shown > 0);
        assert!(dec.fit(b"not a picture", &mut out).is_err());
    }

    fn test_view() -> Arc<View> {
        Arc::new(View {
            now: Mutex::new((api::VirtualCameraState::Ready, String::new())),
            opened: AtomicBool::new(true),
            pictures: AtomicU64::new(0),
            gone_when_closed: AtomicBool::new(false),
        })
    }

    /// Pictures that never decode end the watch (the decoder says it failed) instead of a blank
    /// camera asking for a key picture forever; nothing reaches the camera meanwhile.
    #[test]
    fn a_decoder_that_keeps_failing_ends_the_watch() {
        let view = test_view();
        let sink: Arc<dyn VcamSink> = Arc::new(TestSink {
            _demand: Box::new(|_| ()),
        });
        let d = Decoding::start(Codec::Jpeg, sink, view.clone());
        let until = Instant::now() + Duration::from_secs(20);
        while !d.failed() && Instant::now() < until {
            d.push(b"not a picture".to_vec(), 0);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(d.failed(), "the decoder never gave up");
        assert_eq!(view.pictures.load(Ordering::Relaxed), 0);
    }

    /// Good pictures keep it going, and each one decoded counts (what "live" waits for).
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn decoded_pictures_are_counted_and_the_decoder_keeps_going() {
        use link_screen::{Quality, Source, make};
        let req = watch_request_for(false);
        let source = Source::TestCamera {
            width: 640,
            height: 360,
        };
        let mut maker =
            make::open_in_memory(&source, Codec::Jpeg, &req, Quality::default()).expect("a maker");
        let view = test_view();
        let sink: Arc<dyn VcamSink> = Arc::new(TestSink {
            _demand: Box::new(|_| ()),
        });
        let d = Decoding::start(Codec::Jpeg, sink, view.clone());
        let until = Instant::now() + Duration::from_secs(20);
        while view.pictures.load(Ordering::Relaxed) < 3 && Instant::now() < until {
            if let make::Next::Picture(p) = maker.next(Duration::from_millis(35), false).unwrap() {
                d.push(p.data, 0);
            }
        }
        assert!(view.pictures.load(Ordering::Relaxed) >= 3);
        assert!(!d.failed());
    }

    #[test]
    fn a_lost_h264_decoder_means_pictures_for_a_while() {
        let l = DecoderLost::new();
        assert!(!l.is_lost());
        l.lose();
        assert!(l.is_lost());
        // While lost, the watch asks for pictures only.
        assert_eq!(watch_request_for(!l.is_lost()).codecs, vec![Codec::Jpeg]);
    }

    #[test]
    fn the_test_stand_in_adds_nothing_to_windows_and_opens_when_asked() {
        let opened = Arc::new(AtomicBool::new(false));
        let o = opened.clone();
        let host = TestHost {
            open_at_once: true,
            fail: false,
        };
        assert_eq!(host.setup().0, api::CameraSetup::Ready);
        let _sink = host
            .create(
                "Omen camera",
                Box::new(move |v| o.store(v, Ordering::SeqCst)),
            )
            .unwrap();
        assert!(opened.load(Ordering::SeqCst));
    }
}
