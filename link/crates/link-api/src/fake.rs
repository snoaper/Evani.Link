//! [`FakeCore`]: an in-memory [`Core`] for the API's tests (BUILD-PLAN M4 check 1)
//! and for M10's mock agent ("written first so M10 can start on a mock").
//!
//! It behaves like the agent at the level of the API: refusals with the same
//! codes and sentences (Premium needed, unknown computer, finished job ...), an
//! event on every change, and test hooks that play the other computer's part
//! (a link changes state, the other computer joins a pairing, a job moves on).
//! [`FakeCore::mutations`] counts every change, so a test can prove a refused
//! request changed nothing (check 2).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hyper::body::Bytes;
use tokio::sync::{broadcast, mpsc};

use crate::core::{ApiResult, Core, EventBus};
use crate::error::ApiError;
use crate::screen::*;
use crate::types::*;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The fake agent's whole state. Public so a test can compare snapshots.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeState {
    pub status: Status,
    pub peers: Vec<Peer>,
    pub pairings: BTreeMap<PairingId, PairingSession>,
    pub settings: Settings,
    pub jobs: JobLists,
    pub stats: ConnectionStats,
    pub log: Vec<LogEntry>,
    pub quit_requested: bool,
    pub cache_bytes: u64,
    pub newest_version: Option<String>,
    /// "Share this screen" on this (fake) computer; off at start.
    pub screen: ShareState,
    /// "Let my other PC use this PC's camera" on this (fake) computer; off at start.
    pub camera_sharing: bool,
    /// "Allow peripherals" per paired (fake) computer, once set (0.6.4).
    pub peripherals: Vec<(DeviceId, bool, u64)>,
    pub media: Vec<(DeviceId, crate::MediaAccess)>,
    /// This (fake) computer's microphone is lent (0.6.4).
    pub mic_sharing: bool,
    /// Paired computers sharing their screen (none until a test adds one).
    pub screen_sources: Vec<ScreenSource>,
    /// Shared keyboard and mouse settings (all off at start).
    pub input: crate::input::InputSettings,
    /// What this (fake) computer's mouse and keyboard are doing: `ready`,
    /// `controlling`, `controlled` (with the other computer's ID).
    pub input_mode: (String, Option<DeviceId>),
    /// The full-screen view open now (`POST /v1/input/view`): which computer, on
    /// which monitor here.
    pub input_view: Option<(DeviceId, u32)>,
    /// The paired computers' latest copies.
    pub clip_offers: Vec<crate::input::ClipboardOffer>,
    /// Why the last copy made here didn't reach the other computers, if it didn't.
    pub clip_why: Option<String>,
    /// This (fake) computer's monitors.
    pub input_screen: Vec<crate::input::MonitorBox>,
    /// The network adapters `GET /v1/adapters` lists (robustness 4).
    pub adapters: Vec<Adapter>,
    /// Strings registered as secret: never in the diagnostics (robustness 9).
    pub secrets: Vec<String>,
    /// Lines the fake's connection log holds, for the diagnostics.
    pub connection_log: Vec<String>,
    /// How long `debug` logging lasts before it returns to `normal` by itself.
    pub debug_hold: std::time::Duration,
    /// App messages and files (0.6.0).
    pub app: FakeApp,
    next_id: u64,
}

/// The fake agent's app messages and files.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FakeApp {
    /// Posted messages: (to, channel, id) and where each is.
    pub sent: Vec<(DeviceId, String, AppId, crate::app::AppMessageState)>,
    /// Each channel's inbox, oldest first.
    pub inbox: BTreeMap<String, Vec<crate::app::AppMessage>>,
    /// Each channel's next inbox number.
    pub next_seq: BTreeMap<String, u64>,
    /// Open expectations: the file ID, what was expected, and until when.
    pub expected: Vec<(AppId, crate::app::AppFileExpect, u64)>,
    /// Files both ways, oldest first.
    pub files: Vec<crate::app::AppFile>,
}

/// An in-memory agent.
pub struct FakeCore {
    state: Mutex<FakeState>,
    bus: EventBus,
    mutations: AtomicU64,
    /// The picture streams open now, by the computer watched (each ends with its
    /// reader): what `POST /v1/screen/sources/{id}/key` answers from.
    screen_watches: Mutex<Vec<(DeviceId, std::sync::Weak<()>)>>,
    /// Woken when an app message arrives (held `GET /v1/app/messages`).
    app_arrived: tokio::sync::Notify,
}

/// A device ID made from one repeated byte (for tests and the mock).
pub fn fake_device_id(byte: u8) -> DeviceId {
    DeviceId::from_bytes(&[byte; 32])
}

/// A peer as the fake shows it.
pub fn fake_peer(byte: u8, name: &str, link: LinkState, path: PathStatus) -> Peer {
    Peer {
        id: fake_device_id(byte),
        name: name.into(),
        fingerprint: format!("{byte:02X}{byte:02X}-{byte:02X}{byte:02X}-{byte:02X}{byte:02X}"),
        os: "windows".into(),
        link,
        link_text: link.text().into(),
        path,
        signalling: SignallingFlag::new(false),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        open: PeerOpen::new(false, None),
        resources: None,
        last_seen_unix: Some(now_unix()),
        paired_unix: now_unix(),
        retry_in_secs: None,
        next_attempt_at: None,
        attempt: 0,
    }
}

/// An adapter as the fake lists it.
pub fn fake_adapter(name: &str, kind: &str, kind_text: &str, addr: &str) -> Adapter {
    Adapter {
        name: name.into(),
        kind: kind.into(),
        kind_text: kind_text.into(),
        addresses: vec![addr.into()],
    }
}

/// The settings lines of the diagnostics (shared with the agent's wording).
pub fn settings_lines(s: &Settings, open: bool) -> Vec<String> {
    vec![
        format!("Introductions: {:?}", s.introductions.choice),
        format!("Direct only: {}", if s.direct_only { "on" } else { "off" }),
        format!(
            "Never use the signalling service: {}",
            if s.never_use_signalling { "on" } else { "off" }
        ),
        format!(
            "Network adapter: {}",
            s.bind_adapter.as_deref().unwrap_or("Any")
        ),
        format!(
            "Detailed log: {}",
            if s.log_level == LogLevel::Debug {
                "on"
            } else {
                "off"
            }
        ),
        format!("Open to jobs: {}", if open { "on" } else { "off" }),
    ]
}

impl Default for FakeCore {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeCore {
    /// A fresh agent: no paired computers, closed to jobs, the preview
    /// Premium stub, "Direct only" on.
    pub fn new() -> Self {
        let settings = Settings::default();
        let status = Status {
            api_version: API_VERSION,
            agent_version: env!("CARGO_PKG_VERSION").into(),
            build: crate::build::summary(),
            device: ThisDevice {
                id: fake_device_id(0x11),
                name: "This PC".into(),
                fingerprint: "1111-1111-1111".into(),
                os: std::env::consts::OS.into(),
                os_version: "test".into(),
                arch: std::env::consts::ARCH.into(),
            },
            introductions: settings.introductions_status(&[]),
            direct_only: settings.direct_only,
            open: OpenStatus::new(false, OpenConditions::default(), None, vec![]),
            premium: PremiumStatus::new(PremiumState::PreviewNotChecked, None),
            firewall: FirewallStatus::new(if cfg!(windows) {
                FirewallState::Ready
            } else {
                FirewallState::NotNeeded
            }),
            paused: false,
            jobs_refused: None,
            pairings_refused: None,
            settings_refused: None,
            peers_total: 0,
            peers_linked: 0,
            update_busy: false,
        };
        FakeCore {
            state: Mutex::new(FakeState {
                status,
                peers: Vec::new(),
                pairings: BTreeMap::new(),
                settings,
                jobs: JobLists {
                    sent: Vec::new(),
                    running_for_others: Vec::new(),
                },
                stats: ConnectionStats {
                    attempts: 0,
                    direct_same_network: 0,
                    direct_internet: 0,
                    direct_this_computer: 0,
                    relayed_own: 0,
                    no_direct_path: 0,
                    direct_percent: None,
                    median_secs_to_direct: None,
                    port_mapping_worked: 0,
                    ipv6_available: 0,
                    introductions_used: 0,
                    no_direct_reasons: BTreeMap::new(),
                    since_unix: None,
                    text: ConnectionStats::summary_text(0, 0, None),
                },
                log: Vec::new(),
                quit_requested: false,
                cache_bytes: 0,
                newest_version: None,
                screen: ShareState::new(false, Vec::new()),
                camera_sharing: false,
                peripherals: Vec::new(),
                media: Vec::new(),
                mic_sharing: false,
                screen_sources: Vec::new(),
                input: crate::input::InputSettings::default(),
                input_mode: ("ready".into(), None),
                input_view: None,
                clip_offers: Vec::new(),
                clip_why: None,
                input_screen: vec![crate::input::MonitorBox {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080,
                    scale_pct: 100,
                }],
                adapters: vec![
                    fake_adapter("Wi-Fi", "wifi", "Wi-Fi", "192.168.1.20"),
                    fake_adapter("Ethernet", "ethernet", "Ethernet", "192.168.1.21"),
                    fake_adapter(
                        "vEthernet (WSL)",
                        "virtual",
                        "Virtual network",
                        "172.20.0.1",
                    ),
                ],
                secrets: Vec::new(),
                connection_log: Vec::new(),
                debug_hold: std::time::Duration::from_secs(3600),
                app: FakeApp::default(),
                next_id: 1,
            }),
            bus: EventBus::default(),
            mutations: AtomicU64::new(0),
            screen_watches: Mutex::new(Vec::new()),
            app_arrived: tokio::sync::Notify::new(),
        }
    }

    /// Sample data for M10's mock: two linked computers (one waiting for a
    /// direct path), jobs in both lists, a connection summary and a log.
    pub fn demo() -> Self {
        let core = FakeCore::new();
        {
            let mut s = core.lock();
            let mut omen = fake_peer(
                0xa1,
                "Omen 16",
                LinkState::Ready,
                PathStatus::new(PathKind::DirectSameNetwork),
            );
            omen.open = PeerOpen::new(true, None);
            omen.resources = Some(ResourcesSummary::from_reports(
                &link_proto::CapabilityReport {
                    cores: 24,
                    ram_bytes: 32_000_000_000,
                    gpus: vec![link_proto::GpuInfo {
                        name: "NVIDIA GeForce RTX 5080 Laptop GPU".into(),
                        vram_bytes: 16_000_000_000,
                        backend: link_proto::GpuBackend::Cuda,
                        driver: "580".into(),
                    }],
                    ..Default::default()
                },
                &link_proto::ResourceReport {
                    cpu_free_permille: 820,
                    ram_free_bytes: 24_000_000_000,
                    gpu_free_vram_bytes: Some(14_000_000_000),
                    disk_free_bytes: 400_000_000_000,
                    ..Default::default()
                },
            ));
            let mut mac = fake_peer(
                0xb2,
                "MacBook Air",
                LinkState::WaitingForDirect,
                PathStatus::waiting(WaitReason::BlockedByRouters, "MacBook Air"),
            );
            mac.os = "macos".into();
            mac.signalling = SignallingFlag::new(true);
            s.peers = vec![omen, mac];
            // Live monitors: this PC is a 16:10 laptop, Omen 16 a 16:10 laptop with
            // a wide monitor above it, the Mac a 1470 × 956 point screen. Omen 16
            // saved the arrangement last.
            let mb = |x, y, w, h, scale_pct| crate::input::MonitorBox {
                x,
                y,
                w,
                h,
                scale_pct,
            };
            s.input_screen = vec![mb(0, 0, 2880, 1800, 200)];
            s.input.peers = vec![
                crate::input::InputPeerSetting {
                    sharing: None,
                    id: fake_device_id(0xa1),
                    side: crate::input::ScreenSide::Right,
                    // Nobody is allowed until the owner ticks it (M4 check 1).
                    allowed: false,
                    saved: Some(crate::input::LayoutStamp {
                        version: 3,
                        saved_unix_ms: now_ms().saturating_sub(42 * 60 * 1000),
                        by: fake_device_id(0xa1),
                        by_name: "Omen 16".into(),
                    }),
                    screen: vec![mb(0, 0, 2560, 1600, 150), mb(-320, -1440, 3440, 1440, 100)],
                    switch_hotkey: None,
                },
                crate::input::InputPeerSetting {
                    sharing: None,
                    id: fake_device_id(0xb2),
                    side: crate::input::ScreenSide::Left,
                    allowed: false,
                    saved: None,
                    screen: vec![mb(0, 0, 1470, 956, 100)],
                    switch_hotkey: None,
                },
            ];
            // Omen 16 copied some files (shared keyboard and mouse stays off).
            s.clip_offers = vec![crate::input::ClipboardOffer {
                peer: crate::input::InputPeerRef {
                    id: fake_device_id(0xa1),
                    name: "Omen 16".into(),
                },
                kind: "files".into(),
                copied_unix_ms: now_ms(),
                text: "3 files (12.4 MB)".into(),
                count: Some(3),
                bytes: Some(13_002_342),
            }];
            let now = now_unix();
            let omen_ref = JobPeer {
                id: fake_device_id(0xa1),
                name: "Omen 16".into(),
            };
            s.jobs.sent.push(Job {
                id: JobId::from_bytes(&[0x01; 16]),
                direction: JobDirection::Sent,
                job_type: "selftest.hash".into(),
                title: "Check the link with a test job".into(),
                peer: Some(omen_ref.clone()),
                state: JobState::Running,
                state_text: JobState::Running.text(JobDirection::Sent, Some("Omen 16")),
                progress_permille: Some(420),
                note: "Hashing 3 of 7 files".into(),
                queue_position: None,
                parts: vec![],
                declined: None,
                failed: None,
                cancelled: None,
                relayed: false,
                created_unix: now - 60,
                updated_unix: now,
                can_cancel: true,
                can_retry: false,
                result_folder: None,
            });
            s.jobs.sent.push(Job {
                id: JobId::from_bytes(&[0x02; 16]),
                direction: JobDirection::Sent,
                job_type: "selftest.hash".into(),
                title: "Hash a folder".into(),
                peer: Some(omen_ref.clone()),
                state: JobState::Declined,
                state_text: JobState::Declined.text(JobDirection::Sent, Some("Omen 16")),
                progress_permille: None,
                note: String::new(),
                queue_position: None,
                parts: vec![],
                declined: Some(Reason::decline(
                    link_proto::DeclineReason::OnBattery,
                    "Omen 16",
                )),
                failed: None,
                cancelled: None,
                relayed: false,
                created_unix: now - 3600,
                updated_unix: now - 3590,
                can_cancel: false,
                can_retry: true,
                result_folder: None,
            });
            s.jobs.running_for_others.push(Job {
                id: JobId::from_bytes(&[0x03; 16]),
                direction: JobDirection::RunningForOther,
                job_type: "selftest.hash".into(),
                title: "Test job".into(),
                peer: Some(omen_ref),
                state: JobState::Done,
                state_text: JobState::Done.text(JobDirection::RunningForOther, Some("Omen 16")),
                progress_permille: Some(1000),
                note: String::new(),
                queue_position: None,
                parts: vec![],
                declined: None,
                failed: None,
                cancelled: None,
                relayed: false,
                created_unix: now - 7200,
                updated_unix: now - 7100,
                can_cancel: false,
                can_retry: false,
                result_folder: None,
            });
            let mut reasons = BTreeMap::new();
            reasons.insert("blocked_by_routers".to_string(), 2);
            s.stats = ConnectionStats {
                attempts: 20,
                direct_same_network: 14,
                direct_internet: 4,
                direct_this_computer: 0,
                relayed_own: 0,
                no_direct_path: 2,
                direct_percent: Some(90.0),
                median_secs_to_direct: Some(1.4),
                port_mapping_worked: 3,
                ipv6_available: 12,
                introductions_used: 6,
                no_direct_reasons: reasons,
                since_unix: Some(now - 86_400),
                text: ConnectionStats::summary_text(20, 18, Some(1.4)),
            };
            s.cache_bytes = 1_500_000_000;
            refresh_counts(&mut s);
        }
        core.record(LogKind::Agent, None, "Evani.Link started.");
        core.record(
            LogKind::Connection,
            Some(("Omen 16", 0xa1)),
            "Linked to Omen 16: Direct, same network. Signalling: not used.",
        );
        core
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        // A poisoned lock only means a test panicked mid-update; keep going.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn changed(&self) {
        self.mutations.fetch_add(1, Ordering::SeqCst);
    }

    /// `GET /v1/peripherals` for the fake: every pretend link counts as on the home network.
    fn peripherals_state(&self) -> crate::peripherals::PeripheralsState {
        use crate::peripherals::{Devices, PeripheralsLink, PeripheralsPeer, PeripheralsState};
        let s = self.lock();
        let peers = s
            .peers
            .iter()
            .map(|p| {
                let set = s.peripherals.iter().find(|(id, _, _)| id == &p.id);
                let (allowed, chosen, at) =
                    set.map_or((false, false, 0), |(_, on, at)| (*on, true, *at));
                let state = match p.link {
                    LinkState::Ready => PeripheralsLink::Ready,
                    LinkState::UpdateNeeded => PeripheralsLink::UpdateNeeded,
                    _ => PeripheralsLink::NotLinked,
                };
                let ready = state == PeripheralsLink::Ready && allowed;
                let access = s
                    .media
                    .iter()
                    .find(|(id, _)| id == &p.id)
                    .map(|(_, m)| *m)
                    .unwrap_or(crate::MediaAccess {
                        camera: allowed,
                        mic: allowed,
                    });
                PeripheralsPeer {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    allowed,
                    chosen,
                    changed_unix_ms: at,
                    media: Some(access),
                    state,
                    text: match (state, allowed) {
                        (PeripheralsLink::UpdateNeeded, _) => format!(
                            "{} needs the latest Evani.App for Allow peripherals.",
                            p.name
                        ),
                        (_, true) => format!("{} may use this PC's peripherals.", p.name),
                        (_, false) => format!("{} can't use this PC's peripherals.", p.name),
                    },
                    devices: Devices {
                        input: ready,
                        screen: ready,
                        camera: state == PeripheralsLink::Ready
                            && access.camera
                            && s.camera_sharing,
                        mic: state == PeripheralsLink::Ready && access.mic && s.mic_sharing,
                    },
                }
            })
            .collect();
        PeripheralsState {
            peers,
            supports: Devices {
                input: true,
                screen: true,
                camera: true,
                mic: true,
            },
            text: "Allow peripherals (the mock agent).".into(),
        }
    }

    fn publish(&self, e: Event) {
        self.bus.publish(e);
    }

    /// `debug` logging returns to `normal` by itself when its hour is up
    /// (robustness 9; the hour is shortened with [`FakeCore::set_debug_hold`]).
    pub fn expire_debug(&self) {
        let ended = {
            let mut s = self.lock();
            let due = s.settings.log_level == LogLevel::Debug
                && s.settings
                    .log_level_until_unix
                    .is_some_and(|u| u <= now_unix());
            if due {
                s.settings.log_level = LogLevel::Normal;
                s.settings.log_level_until_unix = None;
                Some(s.settings.clone())
            } else {
                None
            }
        };
        if let Some(settings) = ended {
            self.changed();
            self.publish(Event::Settings {
                settings: Box::new(settings),
            });
        }
    }

    /// TEST hook: how long `debug` logging lasts.
    pub fn set_debug_hold(&self, hold: std::time::Duration) {
        self.lock().debug_hold = hold;
    }

    /// TEST hook: a string the diagnostics must never contain.
    pub fn register_secret(&self, secret: impl Into<String>) {
        self.lock().secrets.push(secret.into());
    }

    /// TEST hook: a connection-log line for the diagnostics.
    pub fn add_connection_log(&self, line: impl Into<String>) {
        self.lock().connection_log.push(line.into());
    }

    /// TEST hook: a computer that is not linked and tries again in `secs`
    /// (robustness 2); `None` clears it.
    pub fn set_retry(&self, id: &DeviceId, secs: Option<u64>, attempt: u32) -> Option<Peer> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let peer = {
            let mut s = self.lock();
            let p = s.peers.iter_mut().find(|p| &p.id == id)?;
            p.retry_in_secs = secs;
            p.next_attempt_at = secs.map(|x| now_ms + x * 1000);
            p.attempt = attempt;
            p.clone()
        };
        self.changed();
        self.publish(Event::LinkState {
            peer: Box::new(peer.clone()),
        });
        Some(peer)
    }

    /// TEST hook: a computer that is not paired knocked (robustness 7).
    pub fn unknown_peer_knocks(&self, fingerprint: &str) {
        self.publish(Event::UnknownPeer {
            fingerprint: fingerprint.into(),
            at_unix: now_unix(),
        });
    }

    /// TEST hook: a link was refused with a typed code (robustness 9).
    pub fn refuse_link(&self, id: Option<&DeviceId>, code: &str, sentence: &str) {
        let name = id.and_then(|i| {
            self.lock()
                .peers
                .iter()
                .find(|p| &p.id == i)
                .map(|p| p.name.clone())
        });
        self.publish(Event::LinkRefused {
            peer_id: id.cloned(),
            peer_name: name,
            code: code.into(),
            sentence: sentence.into(),
        });
    }

    fn record(&self, kind: LogKind, peer: Option<(&str, u8)>, text: &str) {
        let entry = {
            let mut s = self.lock();
            let seq = s.log.last().map(|e| e.seq + 1).unwrap_or(1);
            let entry = LogEntry {
                seq,
                time_unix_ms: now_ms(),
                kind,
                peer: peer.map(|(n, b)| JobPeer {
                    id: fake_device_id(b),
                    name: n.into(),
                }),
                text: text.into(),
            };
            s.log.push(entry.clone());
            entry
        };
        self.publish(Event::Log {
            entry: Box::new(entry),
        });
    }

    fn new_id(s: &mut FakeState) -> [u8; 16] {
        let n = s.next_id;
        s.next_id += 1;
        let mut b = [0u8; 16];
        b[8..].copy_from_slice(&n.to_be_bytes());
        b[0] = 0xfa;
        b
    }

    // ----- hooks for tests and the mock -----

    /// An app message arrives from a paired computer, as the agent would store it.
    /// Returns its inbox number.
    pub fn app_message_arrives(
        &self,
        from: &DeviceId,
        channel: &str,
        id: AppId,
        body: &str,
    ) -> u64 {
        let (seq, peer) = {
            let mut s = self.lock();
            let name = s
                .peers
                .iter()
                .find(|p| &p.id == from)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let peer = crate::app::AppPeer {
                id: from.clone(),
                name,
            };
            let n = s.app.next_seq.entry(channel.to_string()).or_insert(1);
            let seq = *n;
            *n += 1;
            s.app
                .inbox
                .entry(channel.to_string())
                .or_default()
                .push(crate::app::AppMessage {
                    seq,
                    from: peer.clone(),
                    channel: channel.to_string(),
                    id,
                    body: body.to_string(),
                    sent_unix_ms: now_ms(),
                    received_unix_ms: now_ms(),
                });
            (seq, peer)
        };
        self.app_arrived.notify_waiters();
        self.publish(Event::AppMessage {
            channel: channel.to_string(),
            seq,
            from: peer,
        });
        seq
    }

    fn app_peer(&self, id: &DeviceId) -> ApiResult<(crate::app::AppPeer, bool)> {
        let s = self.lock();
        let p = s
            .peers
            .iter()
            .find(|p| &p.id == id)
            .ok_or_else(ApiError::unknown_peer)?;
        Ok((
            crate::app::AppPeer {
                id: p.id.clone(),
                name: p.name.clone(),
            },
            p.link == LinkState::Ready,
        ))
    }

    fn app_page(&self, q: &crate::app::AppMessagesQuery) -> crate::app::AppMessagePage {
        let s = self.lock();
        let all: Vec<_> = s
            .app
            .inbox
            .get(&q.channel)
            .map(|v| v.iter().filter(|m| m.seq > q.after).cloned().collect())
            .unwrap_or_default();
        let more = all.len() > q.limit as usize;
        let messages: Vec<_> = all.into_iter().take(q.limit as usize).collect();
        let next = messages.last().map(|m| m.seq).unwrap_or(q.after);
        crate::app::AppMessagePage {
            messages,
            next,
            more,
        }
    }

    /// How many changes the API made (0 after only refused requests).
    pub fn mutations(&self) -> u64 {
        self.mutations.load(Ordering::SeqCst)
    }

    /// A copy of the whole state.
    pub fn snapshot(&self) -> FakeState {
        self.lock().clone()
    }

    /// The event bus (to publish extra events in a test).
    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    /// Adds a paired computer (as if pairing had finished earlier).
    pub fn add_peer(&self, peer: Peer) {
        {
            let mut s = self.lock();
            s.peers.retain(|p| p.id != peer.id);
            s.peers.push(peer.clone());
            refresh_counts(&mut s);
        }
        self.publish(Event::LinkState {
            peer: Box::new(peer),
        });
    }

    /// The link to a computer changed state or path (BUILD-PLAN M4 check 5).
    pub fn set_link(&self, id: &DeviceId, link: LinkState, path: PathStatus) -> Option<Peer> {
        let peer = {
            let mut s = self.lock();
            let p = s.peers.iter_mut().find(|p| &p.id == id)?;
            p.link = link;
            p.link_text = link.text().into();
            p.path = path;
            p.last_seen_unix = Some(now_unix());
            let p = p.clone();
            refresh_counts(&mut s);
            p
        };
        self.publish(Event::LinkState {
            peer: Box::new(peer.clone()),
        });
        Some(peer)
    }

    /// The other computer joined an offered pairing: it now asks "Pair with X?".
    pub fn other_side_joins(&self, id: &PairingId, name: &str) -> Option<PairingSession> {
        let session = {
            let mut s = self.lock();
            let p = s.pairings.get_mut(id)?;
            if p.state.is_end() {
                return None;
            }
            p.peer = Some(PairingPeer {
                id: fake_device_id(0xc3),
                name: name.into(),
                fingerprint: "C3C3-C3C3-C3C3".into(),
                os: "windows".into(),
            });
            p.state = PairingState::ConfirmNeeded;
            p.text = PairingSession::state_text(p.state, p.role, Some(name));
            p.question = Some(p.text.clone());
            p.confirmed_there = true;
            p.clone()
        };
        self.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        Some(session)
    }

    /// Sets the Premium state (the stub's answer).
    pub fn set_premium(&self, state: PremiumState) {
        let status = {
            let mut s = self.lock();
            s.status.premium = PremiumStatus::new(state, None);
            s.status.clone()
        };
        self.publish(Event::Status {
            status: Box::new(status),
        });
    }

    /// Sets the firewall state (M10's first-run card).
    pub fn set_firewall(&self, state: FirewallState) {
        let status = {
            let mut s = self.lock();
            s.status.firewall = FirewallStatus::new(state);
            s.status.clone()
        };
        self.publish(Event::Status {
            status: Box::new(status),
        });
    }

    /// Marks the paired list as refused (BUILD-PLAN M2 robustness 7; M10's card).
    pub fn set_pairings_refused(&self, sentence: Option<String>) {
        let status = {
            let mut s = self.lock();
            s.status.pairings_refused = sentence;
            s.status.clone()
        };
        self.publish(Event::Status {
            status: Box::new(status),
        });
    }

    /// A job moved on (as the link would report it).
    pub fn set_job(
        &self,
        id: &JobId,
        state: JobState,
        progress_permille: Option<u16>,
    ) -> Option<Job> {
        let job = {
            let mut s = self.lock();
            let st = &mut *s;
            let job = st
                .jobs
                .sent
                .iter_mut()
                .chain(st.jobs.running_for_others.iter_mut())
                .find(|j| &j.id == id)?;
            set_job_state(job, state);
            job.progress_permille = progress_permille;
            job.clone()
        };
        self.publish(Event::Job {
            job: Box::new(job.clone()),
        });
        Some(job)
    }

    /// Whether `POST /v1/quit` was called.
    /// Another computer starts (or with `None`, stops) sharing its screen.
    pub fn set_screen_source(&self, id: &DeviceId, size: Option<(u32, u32)>) {
        let sources = {
            let mut s = self.lock();
            s.screen_sources.retain(|x| &x.peer.id != id);
            if let (Some((w, h)), Some(p)) = (size, s.peers.iter().find(|p| &p.id == id)) {
                let peer = ScreenPeer {
                    id: p.id.clone(),
                    name: p.name.clone(),
                };
                s.screen_sources
                    .push(ScreenSource::new(peer, w, h, vec!["jpeg".into()]));
            }
            let linked = s
                .peers
                .iter()
                .filter(|p| p.link == LinkState::Ready)
                .count() as u32;
            ScreenSources::new(s.screen_sources.clone(), linked, now_ms())
        };
        self.bus.publish(Event::ScreenSources {
            sources: Box::new(sources),
        });
    }

    pub fn quit_requested(&self) -> bool {
        self.lock().quit_requested
    }
}

fn refresh_counts(s: &mut FakeState) {
    s.status.peers_total = s.peers.len() as u32;
    s.status.peers_linked = s.peers.iter().filter(|p| p.link.is_linked()).count() as u32;
}

fn set_job_state(job: &mut Job, state: JobState) {
    let peer = job.peer.as_ref().map(|p| p.name.clone());
    job.state = state;
    job.state_text = state.text(job.direction, peer.as_deref());
    job.can_cancel = !state.is_end();
    job.can_retry = state.can_retry() && job.direction == JobDirection::Sent;
    job.updated_unix = now_unix();
}

impl FakeCore {
    /// Another computer "copies" something (or, with `None`, its copy is gone).
    pub fn set_clip_offer(&self, offer: Option<crate::input::ClipboardOffer>, of: &DeviceId) {
        {
            let mut s = self.lock();
            s.clip_offers.retain(|o| &o.peer.id != of);
            if let Some(o) = offer {
                s.clip_offers.insert(0, o);
            }
        }
        self.changed();
        let c = self.clipboard_state();
        self.bus.publish(Event::Clipboard {
            clipboard: Box::new(c),
        });
    }

    /// What was copied here didn't reach the other computers, for this reason
    /// (or, with `None`, the next copy did).
    pub fn set_clip_why(&self, why: Option<String>) {
        self.lock().clip_why = why;
        self.changed();
        let c = self.clipboard_state();
        self.bus.publish(Event::Clipboard {
            clipboard: Box::new(c),
        });
    }

    /// Renames this computer and a paired one (long names for the arranger).
    pub fn set_names(&self, me: &str, peer: &DeviceId, name: &str) {
        {
            let mut s = self.lock();
            s.status.device.name = me.into();
            if let Some(p) = s.peers.iter_mut().find(|p| &p.id == peer) {
                p.name = name.into();
            }
        }
        self.changed();
        let st = self.input_state();
        self.bus.publish(Event::Input {
            input: Box::new(st),
        });
    }

    /// As if `peer` saved a newer arrangement and sent it here: on `peer`, this
    /// computer sits at `side_there`, so here `peer` sits on the opposite side.
    pub fn layout_from_peer(&self, peer: &DeviceId, side_there: crate::input::ScreenSide) {
        use crate::input::ScreenSide as S;
        {
            let mut s = self.lock();
            let name = s
                .peers
                .iter()
                .find(|p| &p.id == peer)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let mut set = s.input.peer(peer);
            set.side = match side_there {
                S::Left => S::Right,
                S::Right => S::Left,
                S::Above => S::Below,
                S::Below => S::Above,
                S::None => S::None,
            };
            set.saved = Some(crate::input::LayoutStamp {
                version: s.input.last_saved().map_or(0, |x| x.version) + 1,
                saved_unix_ms: now_ms(),
                by: peer.clone(),
                by_name: name,
            });
            s.input.peers.retain(|x| x.id != set.id);
            s.input.peers.push(set);
        }
        self.changed();
        let st = self.input_state();
        self.bus.publish(Event::Input {
            input: Box::new(st),
        });
    }

    /// The (fake) computer is now being controlled by `by`, controlling `by`, or
    /// neither (`mode` = `controlled`, `controlling`, `ready`).
    pub fn set_input_mode(&self, mode: &str, by: Option<&DeviceId>) {
        self.lock().input_mode = (mode.to_string(), by.cloned());
        self.changed();
        let st = self.input_state();
        self.bus.publish(Event::Input {
            input: Box::new(st),
        });
    }

    fn clipboard_state(&self) -> crate::input::ClipboardState {
        let s = self.lock();
        crate::input::ClipboardState {
            sharing: s.input.shares_copies(),
            own: None,
            peers: s.clip_offers.clone(),
            why: s.clip_why.clone(),
        }
    }

    fn input_state(&self) -> crate::input::InputState {
        use crate::input::*;
        let s = self.lock();
        let premium = s.status.premium.state != PremiumState::Missing;
        let name_of = |id: &DeviceId| {
            s.peers
                .iter()
                .find(|p| &p.id == id)
                .map(|p| p.name.clone())
                .unwrap_or_default()
        };
        let (mode, other) = if !s.input.enabled {
            ("off".to_string(), None)
        } else {
            (s.input_mode.0.clone(), s.input_mode.1.clone())
        };
        let peers = s
            .peers
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let set = s.input.peer(&p.id);
                let linked = p.link == LinkState::Ready;
                let (state, text) = if !s.input.enabled {
                    ("off", "Share keyboard and mouse is off.".to_string())
                } else if other.as_ref() == Some(&p.id) && mode == "controlling" {
                    (
                        "controlling",
                        format!("This PC's mouse and keyboard are on {}.", p.name),
                    )
                } else if other.as_ref() == Some(&p.id) && mode == "controlled" {
                    ("controlled_by", format!("{} is using this PC.", p.name))
                } else if !linked {
                    ("offline", format!("{} isn't linked right now.", p.name))
                } else if set.side == ScreenSide::None {
                    ("ready", format!("{} isn't placed next to this PC.", p.name))
                } else {
                    (
                        "ready",
                        format!(
                            "Move the pointer off the {} edge to use {}.",
                            side_word(set.side),
                            p.name
                        ),
                    )
                };
                InputPeer {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    os: p.os.clone(),
                    side: set.side,
                    allowed: set.allowed,
                    sharing: Some(s.input.sharing_for(&set)),
                    linked,
                    state: state.into(),
                    text,
                    place: if linked { "home".into() } else { String::new() },
                    switch_hotkey: set
                        .switch_hotkey
                        .clone()
                        .or_else(|| default_switch_hotkey(i + 1))
                        .unwrap_or_default(),
                    saved: set.saved.clone(),
                    screen: set.screen.clone(),
                }
            })
            .collect();
        let other_ref = other.as_ref().map(|id| InputPeerRef {
            id: id.clone(),
            name: name_of(id),
        });
        let text = input_text(&mode, other_ref.as_ref(), &s.input.hotkey);
        InputState {
            enabled: s.input.enabled,
            clipboard: s.input.clipboard,
            hotkey: s.input.hotkey.clone(),
            swap_ctrl_cmd: s.input.swap_ctrl_cmd,
            premium,
            mode,
            other: other_ref,
            peers,
            text,
            problem: None,
            notice: None,
            limits: input_limits(),
            own_switch_hotkey: s.input.own_switch_hotkey.clone().unwrap_or_default(),
            network: s.input.network.name().into(),
            remote_view: s.input_view.as_ref().and_then(|(id, m)| {
                let i = s.peers.iter().position(|p| &p.id == id)?;
                let monitor = *s.input_screen.get(*m as usize)?;
                let hotkey = s
                    .input
                    .peer(id)
                    .switch_hotkey
                    .or_else(|| default_switch_hotkey(i + 1))
                    .unwrap_or_default();
                Some(RemoteView {
                    id: id.clone(),
                    name: name_of(id),
                    monitor,
                    monitor_index: *m,
                    remote_monitor: 0,
                    remote_monitors: 1,
                    by: "api".into(),
                    back: if hotkey.is_empty() {
                        s.input.hotkey.clone()
                    } else {
                        format!("{hotkey} or {}", s.input.hotkey)
                    },
                    hotkey,
                    place: "home".into(),
                    stream: format!(
                        "/v1/screen/sources/{}/stream?{}",
                        id.as_str(),
                        view_stream_query(false)
                    ),
                    full: true,
                })
            }),
            alert: None,
            alert_seq: 0,
            screen: s.input_screen.clone(),
            last_saved: s.input.last_saved(),
            sharing_copies: s.input.shares_copies() && premium,
            capture_ready: s.input.enabled && premium,
            accessibility_trusted: None,
        }
    }
}

impl Core for FakeCore {
    async fn status(&self) -> ApiResult<Status> {
        Ok(self.lock().status.clone())
    }

    async fn peers(&self) -> ApiResult<Vec<Peer>> {
        Ok(self.lock().peers.clone())
    }

    async fn remove_peer(&self, id: &DeviceId) -> ApiResult<Ack> {
        let name = {
            let mut s = self.lock();
            let pos = s
                .peers
                .iter()
                .position(|p| &p.id == id)
                .ok_or_else(ApiError::unknown_peer)?;
            let p = s.peers.remove(pos);
            refresh_counts(&mut s);
            p.name
        };
        self.changed();
        self.publish(Event::PeerRemoved {
            peer_id: id.clone(),
        });
        self.record(LogKind::Pairing, None, &format!("Removed {name}."));
        Ok(Ack::new(format!(
            "{name} was removed. It can't link to this computer any more."
        )))
    }

    async fn remove_all_peers(&self) -> ApiResult<Ack> {
        let gone = {
            let mut s = self.lock();
            let gone: Vec<DeviceId> = s.peers.drain(..).map(|p| p.id).collect();
            s.status.pairings_refused = None;
            refresh_counts(&mut s);
            gone
        };
        self.changed();
        for peer_id in gone {
            self.publish(Event::PeerRemoved { peer_id });
        }
        self.record(LogKind::Pairing, None, "Removed all pairings.");
        Ok(Ack::new(
            "All pairings were removed. Pair your computers again with a new code.",
        ))
    }

    async fn update_peer(&self, id: &DeviceId) -> ApiResult<UpdateProgress> {
        let (peer, ours) = {
            let s = self.lock();
            let p = s
                .peers
                .iter()
                .find(|p| &p.id == id)
                .ok_or_else(ApiError::unknown_peer)?;
            (
                JobPeer {
                    id: p.id.clone(),
                    name: p.name.clone(),
                },
                s.status.agent_version.clone(),
            )
        };
        self.changed();
        let u = UpdateProgress {
            text: format!("Asked {} to update to {ours}.", peer.name),
            peer: Some(peer),
            version: ours,
            stage: UpdateStage::Requested,
        };
        self.publish(Event::Update {
            update: Box::new(u.clone()),
        });
        Ok(u)
    }

    async fn pairing_offer(&self) -> ApiResult<PairingSession> {
        let session = {
            let mut s = self.lock();
            if !s.status.premium.state.allows_jobs() {
                return Err(ApiError::premium_needed(
                    "Adding a computer needs Evani Premium on both computers.",
                ));
            }
            let id = PairingId::from_bytes(&Self::new_id(&mut s));
            let session = PairingSession {
                id: id.clone(),
                role: PairingRole::Offer,
                state: PairingState::WaitingForOther,
                text: PairingSession::state_text(
                    PairingState::WaitingForOther,
                    PairingRole::Offer,
                    None,
                ),
                code: Some("4-amber-kite".into()),
                ticket: Some(format!("evanilinkfaketicket{}", id.as_str())),
                expires_unix: now_unix() + 600,
                peer: None,
                question: None,
                confirmed_here: false,
                confirmed_there: false,
                error: None,
            };
            s.pairings.insert(id, session.clone());
            session
        };
        self.changed();
        self.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        Ok(session)
    }

    async fn pairing_join(&self, req: JoinRequest) -> ApiResult<PairingSession> {
        let session = {
            let mut s = self.lock();
            if !s.status.premium.state.allows_jobs() {
                return Err(ApiError::premium_needed(
                    "Joining a computer needs Evani Premium on both computers.",
                ));
            }
            let id = PairingId::from_bytes(&Self::new_id(&mut s));
            // The fake finds the other computer at once ("Omen 16").
            let name = "Omen 16";
            let state = PairingState::ConfirmNeeded;
            let session = PairingSession {
                id: id.clone(),
                role: PairingRole::Join,
                state,
                text: PairingSession::state_text(state, PairingRole::Join, Some(name)),
                code: None,
                ticket: None,
                expires_unix: now_unix() + 600,
                peer: Some(PairingPeer {
                    id: fake_device_id(0xa1),
                    name: name.into(),
                    fingerprint: "A1A1-A1A1-A1A1".into(),
                    os: "windows".into(),
                }),
                question: Some(format!("Pair with {name}?")),
                confirmed_here: false,
                confirmed_there: req.ticket.is_some() || !req.code.is_empty(),
                error: None,
            };
            s.pairings.insert(id, session.clone());
            session
        };
        self.changed();
        self.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        Ok(session)
    }

    async fn pairing(&self, id: &PairingId) -> ApiResult<PairingSession> {
        self.lock()
            .pairings
            .get(id)
            .cloned()
            .ok_or_else(ApiError::unknown_pairing)
    }

    async fn pairing_confirm(&self, id: &PairingId) -> ApiResult<PairingSession> {
        let (session, new_peer) = {
            let mut s = self.lock();
            let p = s
                .pairings
                .get_mut(id)
                .ok_or_else(ApiError::unknown_pairing)?;
            if p.state != PairingState::ConfirmNeeded {
                return Err(ApiError::conflict(
                    "conflict",
                    "There is nothing to confirm yet: the other computer hasn't joined.",
                ));
            }
            p.confirmed_here = true;
            let name = p.peer.as_ref().map(|x| x.name.clone());
            p.state = if p.confirmed_there {
                PairingState::Paired
            } else {
                PairingState::WaitingForOtherConfirm
            };
            p.text = PairingSession::state_text(p.state, p.role, name.as_deref());
            p.question = None;
            let session = p.clone();
            let new_peer = (session.state == PairingState::Paired)
                .then(|| session.peer.clone())
                .flatten()
                .map(|pp| {
                    let mut peer = fake_peer(
                        0xa1,
                        &pp.name,
                        LinkState::Ready,
                        PathStatus::new(PathKind::DirectThisComputer),
                    );
                    peer.id = pp.id;
                    peer.fingerprint = pp.fingerprint;
                    peer
                });
            if let Some(peer) = &new_peer {
                s.peers.retain(|x| x.id != peer.id);
                s.peers.push(peer.clone());
                refresh_counts(&mut s);
            }
            (session, new_peer)
        };
        self.changed();
        self.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        if let Some(peer) = new_peer {
            self.publish(Event::LinkState {
                peer: Box::new(peer),
            });
        }
        Ok(session)
    }

    async fn pairing_cancel(&self, id: &PairingId) -> ApiResult<PairingSession> {
        let session = {
            let mut s = self.lock();
            let p = s
                .pairings
                .get_mut(id)
                .ok_or_else(ApiError::unknown_pairing)?;
            if p.state.is_end() {
                return Err(ApiError::conflict(
                    "conflict",
                    "That pairing has already ended.",
                ));
            }
            p.state = PairingState::Cancelled;
            p.text = PairingSession::state_text(p.state, p.role, None);
            p.question = None;
            p.clone()
        };
        self.changed();
        self.publish(Event::Pairing {
            pairing: Box::new(session.clone()),
        });
        Ok(session)
    }

    async fn set_open(&self, req: OpenRequest) -> ApiResult<OpenStatus> {
        let open = {
            let mut s = self.lock();
            if req.open && !s.status.premium.state.allows_jobs() {
                return Err(ApiError::premium_needed(
                    "This computer can only be open to jobs with Evani Premium.",
                ));
            }
            let conditions = req
                .conditions
                .unwrap_or_else(|| s.status.open.conditions.clone());
            let running_for = s.status.open.running_for.clone();
            s.status.open = OpenStatus::new(req.open, conditions, None, running_for);
            s.status.open.clone()
        };
        self.changed();
        self.publish(Event::Open {
            open: Box::new(open.clone()),
        });
        self.record(
            LogKind::Settings,
            None,
            if open.open {
                "Open to jobs was turned on."
            } else {
                "Open to jobs was turned off."
            },
        );
        Ok(open)
    }

    async fn settings(&self) -> ApiResult<Settings> {
        self.expire_debug();
        Ok(self.lock().settings.clone())
    }

    async fn update_settings(&self, patch: SettingsPatch) -> ApiResult<Settings> {
        if let Some(a) = patch.bind_adapter.as_deref().map(str::trim)
            && !a.is_empty()
            && !self.lock().adapters.iter().any(|x| x.name == a)
        {
            return Err(ApiError::bad_request(
                "That isn't the name of a network adapter on this computer.",
            ));
        }
        let debug_on = patch.log_level == Some(LogLevel::Debug);
        let settings = {
            let mut s = self.lock();
            let mut new = s.settings.clone();
            patch.apply_to(&mut new);
            if debug_on {
                new.log_level_until_unix = Some(now_unix() + s.debug_hold.as_secs());
            }
            s.status.direct_only = new.direct_only;
            s.status.introductions = new.introductions_status(&[]);
            s.settings = new.clone();
            new
        };
        self.changed();
        self.publish(Event::Settings {
            settings: Box::new(settings.clone()),
        });
        Ok(settings)
    }

    async fn set_paused(&self, req: PauseRequest) -> ApiResult<PauseState> {
        let status = {
            let mut s = self.lock();
            s.status.paused = req.paused;
            s.status.clone()
        };
        self.changed();
        self.publish(Event::Status {
            status: Box::new(status),
        });
        Ok(PauseState::new(req.paused))
    }

    async fn clear_cache(&self) -> ApiResult<CacheCleared> {
        let freed = {
            let mut s = self.lock();
            std::mem::take(&mut s.cache_bytes)
        };
        self.changed();
        Ok(CacheCleared::new(freed))
    }

    async fn quit(&self) -> ApiResult<Ack> {
        self.lock().quit_requested = true;
        self.changed();
        Ok(Ack::new("Evani.Link is stopping."))
    }

    async fn jobs(&self) -> ApiResult<JobLists> {
        Ok(self.lock().jobs.clone())
    }

    async fn send_job(&self, req: NewJob) -> ApiResult<Job> {
        let job = {
            let mut s = self.lock();
            let peer = match &req.run_on {
                Some(id) => {
                    let p = s
                        .peers
                        .iter()
                        .find(|p| &p.id == id)
                        .ok_or_else(ApiError::unknown_peer)?;
                    Some(JobPeer {
                        id: p.id.clone(),
                        name: p.name.clone(),
                    })
                }
                None => s.peers.first().map(|p| JobPeer {
                    id: p.id.clone(),
                    name: p.name.clone(),
                }),
            };
            let now = now_unix();
            let state = JobState::Offered;
            let job = Job {
                id: JobId::from_bytes(&Self::new_id(&mut s)),
                direction: JobDirection::Sent,
                job_type: req.job_type.clone(),
                title: req.title.clone().unwrap_or_else(|| req.job_type.clone()),
                state_text: state.text(JobDirection::Sent, peer.as_ref().map(|p| p.name.as_str())),
                peer,
                state,
                progress_permille: None,
                note: String::new(),
                queue_position: None,
                parts: vec![],
                declined: None,
                failed: None,
                cancelled: None,
                relayed: false,
                created_unix: now,
                updated_unix: now,
                can_cancel: true,
                can_retry: false,
                result_folder: None,
            };
            s.jobs.sent.push(job.clone());
            job
        };
        self.changed();
        self.publish(Event::Job {
            job: Box::new(job.clone()),
        });
        Ok(job)
    }

    async fn job(&self, id: &JobId) -> ApiResult<Job> {
        let s = self.lock();
        s.jobs
            .sent
            .iter()
            .chain(s.jobs.running_for_others.iter())
            .find(|j| &j.id == id)
            .cloned()
            .ok_or_else(ApiError::unknown_job)
    }

    async fn cancel_job(&self, id: &JobId) -> ApiResult<Job> {
        let job = {
            let mut s = self.lock();
            let st = &mut *s;
            let job = st
                .jobs
                .sent
                .iter_mut()
                .chain(st.jobs.running_for_others.iter_mut())
                .find(|j| &j.id == id)
                .ok_or_else(ApiError::unknown_job)?;
            if job.state.is_end() {
                return Err(ApiError::conflict(
                    "conflict",
                    "That job has already finished.",
                ));
            }
            let by = match job.direction {
                JobDirection::Sent => "requester",
                JobDirection::RunningForOther => "worker",
            };
            set_job_state(job, JobState::Cancelled);
            job.cancelled = Some(Cancellation {
                by: by.into(),
                reason: "Cancelled on this computer.".into(),
            });
            job.clone()
        };
        self.changed();
        self.publish(Event::Job {
            job: Box::new(job.clone()),
        });
        Ok(job)
    }

    async fn retry_job(&self, id: &JobId) -> ApiResult<Job> {
        let job = {
            let mut s = self.lock();
            let st = &mut *s;
            let job = st
                .jobs
                .sent
                .iter_mut()
                .chain(st.jobs.running_for_others.iter_mut())
                .find(|j| &j.id == id)
                .ok_or_else(ApiError::unknown_job)?;
            if job.direction != JobDirection::Sent || !job.state.can_retry() {
                return Err(ApiError::conflict(
                    "conflict",
                    "Only a job this computer sent that was declined, cancelled or failed can be \
                     tried again.",
                ));
            }
            set_job_state(job, JobState::Offered);
            job.declined = None;
            job.failed = None;
            job.cancelled = None;
            job.progress_permille = None;
            job.clone()
        };
        self.changed();
        self.publish(Event::Job {
            job: Box::new(job.clone()),
        });
        Ok(job)
    }

    async fn report_release(&self, _r: ReleaseReport) -> ApiResult<Ack> {
        Ok(Ack::new("Update status recorded."))
    }

    async fn check_updates(&self) -> ApiResult<UpdateCheck> {
        let s = self.lock();
        let ours = s.status.agent_version.clone();
        let peers = s
            .peers
            .iter()
            .map(|p| {
                PeerVersion::new(
                    JobPeer {
                        id: p.id.clone(),
                        name: p.name.clone(),
                    },
                    p.version.clone(),
                    &ours,
                )
            })
            .collect();
        let text = match &s.newest_version {
            Some(v) if *v != ours => format!("Evani.Link {v} is available."),
            _ => "This computer has the newest version it knows of.".into(),
        };
        Ok(UpdateCheck {
            current_version: ours,
            newest_version: s.newest_version.clone(),
            text,
            peers,
        })
    }

    async fn connection_stats(&self) -> ApiResult<ConnectionStats> {
        Ok(self.lock().stats.clone())
    }

    async fn log(&self, query: LogQuery) -> ApiResult<LogPage> {
        let s = self.lock();
        let since = query.since.unwrap_or(0);
        let entries: Vec<LogEntry> = s
            .log
            .iter()
            .filter(|e| e.seq > since)
            .take(query.effective_limit())
            .cloned()
            .collect();
        let next = entries.last().map(|e| e.seq).unwrap_or(since);
        Ok(LogPage { entries, next })
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.bus.subscribe()
    }

    async fn screen_share(&self) -> ApiResult<ShareState> {
        Ok(self.lock().screen.clone())
    }

    async fn camera(&self) -> ApiResult<crate::camera::CameraState> {
        Ok(crate::camera::CameraState::new(
            self.lock().camera_sharing,
            None,
        ))
    }

    async fn set_camera(
        &self,
        req: crate::camera::CameraRequest,
    ) -> ApiResult<crate::camera::CameraState> {
        let camera = {
            let mut s = self.lock();
            s.camera_sharing = req.sharing;
            crate::camera::CameraState::new(s.camera_sharing, None)
        };
        self.changed();
        self.bus.publish(Event::Camera {
            camera: Box::new(camera.clone()),
        });
        Ok(camera)
    }

    async fn set_media(&self, req: crate::MediaRequest) -> ApiResult<crate::PeripheralsState> {
        let mut access = self
            .peripherals_state()
            .peers
            .into_iter()
            .find(|p| p.id == req.id)
            .and_then(|p| p.media)
            .ok_or_else(ApiError::unknown_peer)?;
        access.set(req.device, req.allowed);
        {
            let mut s = self.lock();
            s.media.retain(|(id, _)| id != &req.id);
            s.media.push((req.id, access));
            let unmodified = s
                .peripherals
                .iter()
                .any(|(id, on, _)| *on && !s.media.iter().any(|(k, _)| k == id));
            s.camera_sharing = unmodified || s.media.iter().any(|(_, a)| a.camera);
            s.mic_sharing = unmodified || s.media.iter().any(|(_, a)| a.mic);
        }
        let state = self.peripherals_state();
        self.bus.publish(Event::Peripherals {
            peripherals: Box::new(state.clone()),
        });
        Ok(state)
    }

    async fn select_camera(&self, id: &DeviceId) -> ApiResult<crate::CameraState> {
        let p = self
            .peripherals_state()
            .peers
            .into_iter()
            .find(|p| &p.id == id)
            .ok_or_else(ApiError::unknown_peer)?;
        if !p.devices.camera {
            return Err(ApiError::conflict("conflict", "This camera is off."));
        }
        let mut state = self.camera().await?;
        state.virtual_camera.source = Some(crate::ScreenPeer {
            id: p.id,
            name: p.name,
        });
        Ok(state)
    }

    async fn camera_stream(&self, id: &DeviceId) -> ApiResult<mpsc::Receiver<Bytes>> {
        let peer = self
            .peripherals_state()
            .peers
            .into_iter()
            .find(|p| &p.id == id)
            .ok_or_else(ApiError::unknown_peer)?;
        if !peer.devices.camera {
            return Err(ApiError::conflict("conflict", "This camera is off."));
        }
        let (tx, rx) = mpsc::channel(2);
        let started = serde_json::json!({"type": "started", "codec": "jpeg", "width": 320, "height": 180, "fps": 15, "source": {"id": peer.id, "name": peer.name}});
        let _ = tx.try_send(Bytes::from(json_record(&started)));
        let header = PictureHeader {
            key: true,
            width: 320,
            height: 180,
            seq: 1,
            pts_us: 0,
            captured_unix_ms: 0,
        };
        let _ = tx.try_send(Bytes::from(picture_record(
            &header,
            &demo_picture(320, 180, 1),
        )));
        Ok(rx)
    }

    async fn peripherals(&self) -> ApiResult<crate::peripherals::PeripheralsState> {
        Ok(self.peripherals_state())
    }

    async fn set_peripherals(
        &self,
        req: crate::peripherals::PeripheralsRequest,
    ) -> ApiResult<crate::peripherals::PeripheralsState> {
        {
            let mut s = self.lock();
            if req
                .peers
                .iter()
                .any(|c| !s.peers.iter().any(|p| p.id == c.id))
            {
                return Err(ApiError::unknown_peer());
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            for c in &req.peers {
                s.media.retain(|(id, _)| id != &c.id);
                s.peripherals.retain(|(id, _, _)| id != &c.id);
                s.peripherals.push((c.id.clone(), c.allowed, now));
            }
            let any = s.peripherals.iter().any(|(_, on, _)| *on);
            s.camera_sharing = any;
            s.mic_sharing = any;
        }
        let state = self.peripherals_state();
        self.changed();
        self.bus.publish(Event::Peripherals {
            peripherals: Box::new(state.clone()),
        });
        Ok(state)
    }

    async fn mic(&self) -> ApiResult<crate::mic::MicState> {
        Ok(crate::mic::MicState::new(self.lock().mic_sharing, None))
    }

    async fn set_mic(&self, req: crate::mic::MicRequest) -> ApiResult<crate::mic::MicState> {
        let mic = {
            let mut s = self.lock();
            let lendable = s.peripherals.iter().any(|(_, on, _)| *on);
            if req.sharing && !lendable {
                return Err(ApiError::conflict(
                    "conflict",
                    "Turn on Allow peripherals for your other PC first: the microphone follows it.",
                ));
            }
            s.mic_sharing = req.sharing;
            crate::mic::MicState::new(s.mic_sharing, None)
        };
        self.changed();
        self.bus.publish(Event::Mic {
            mic: Box::new(mic.clone()),
        });
        Ok(mic)
    }

    async fn mic_setup(&self) -> ApiResult<crate::mic::MicSetup> {
        Ok(crate::mic::MicSetup::default())
    }
    async fn configure_mic(
        &self,
        _req: crate::mic::ConfigureMic,
    ) -> ApiResult<crate::mic::MicSetup> {
        self.mic_setup().await
    }
    async fn audio_outputs(&self) -> ApiResult<Vec<crate::mic::AudioOutput>> {
        Ok(vec![crate::mic::AudioOutput {
            id: "demo".into(),
            name: "Test output".into(),
        }])
    }

    async fn listen_mic(
        &self,
        id: &DeviceId,
        req: crate::mic::ListenRequest,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        if req.output != "demo" {
            return Err(ApiError::bad_request("Output not found."));
        }
        let mut feed = self.mic_stream(id).await?;
        let (tx, rx) = mpsc::channel(2);
        tokio::spawn(async move {
            while let Some(record) = feed.recv().await {
                if record.get(4) == Some(&crate::screen::RECORD_JSON)
                    && tx.send(record).await.is_err()
                {
                    break;
                }
            }
        });
        Ok(rx)
    }

    async fn mic_stream(&self, id: &DeviceId) -> ApiResult<mpsc::Receiver<Bytes>> {
        let (name, lends) = {
            let s = self.lock();
            let Some(p) = s.peers.iter().find(|p| &p.id == id) else {
                return Err(ApiError::unknown_peer());
            };
            let lends = s.peripherals.iter().any(|(k, on, _)| k == id && *on);
            (p.name.clone(), lends)
        };
        if !lends {
            return Err(ApiError::conflict(
                "conflict",
                "That PC doesn't lend this PC its microphone. Turn on Allow peripherals on it.",
            ));
        }
        // The mock sends half a second of silence, then ends.
        let (tx, rx) = mpsc::channel::<Bytes>(64);
        let source = serde_json::json!({ "id": id.as_str(), "name": name });
        tokio::spawn(async move {
            let started = serde_json::json!({
                "type": "started", "codec": "pcm_s16le", "sample_rate": 48_000,
                "channels": 1, "frame_samples": 960, "source": source,
            });
            if tx
                .send(Bytes::from(crate::screen::json_record(&started)))
                .await
                .is_err()
            {
                return;
            }
            let silence = vec![0u8; 1920];
            for seq in 1..=25u64 {
                let rec = crate::mic::audio_record(false, seq, (seq - 1) * 20_000, 0, &silence);
                if tx.send(Bytes::from(rec)).await.is_err() {
                    return;
                }
            }
            let ended = serde_json::json!({
                "type": "ended", "reason": "closing", "message": "The mock agent stopped."
            });
            let _ = tx
                .send(Bytes::from(crate::screen::json_record(&ended)))
                .await;
        });
        Ok(rx)
    }

    async fn set_screen_share(&self, req: ShareRequest) -> ApiResult<ShareState> {
        let share = {
            let mut s = self.lock();
            let mut next = ShareState::new(req.sharing, Vec::new());
            next.quality = req.quality.unwrap_or(s.screen.quality);
            next.sound_to = s.screen.sound_to.clone();
            if req.sharing {
                next.sound = req.sound.unwrap_or(s.screen.sound);
                next.screen_to = match req.to {
                    Some(id) => {
                        let p = s
                            .peers
                            .iter()
                            .find(|p| p.id == id)
                            .ok_or_else(ApiError::unknown_peer)?;
                        Some(ScreenPeer {
                            id,
                            name: p.name.clone(),
                        })
                    }
                    None => s.screen.screen_to.clone(),
                };
                if req.reconnect.unwrap_or(s.screen.reconnect_to.is_some())
                    && next.screen_to.is_some()
                {
                    next.reconnect_to = next.screen_to.clone();
                    next.reconnect_screen = next.sharing;
                    next.reconnect_sound = next.sound;
                    next.reconnect_speaker = next.sound_to == next.screen_to;
                }
            }
            s.screen = next.clone();
            next
        };
        self.changed();
        self.bus.publish(Event::ScreenShare {
            share: Box::new(share.clone()),
        });
        Ok(share)
    }

    async fn screen_sources(&self) -> ApiResult<ScreenSources> {
        let s = self.lock();
        let linked = s
            .peers
            .iter()
            .filter(|p| p.link == LinkState::Ready)
            .count() as u32;
        Ok(ScreenSources::new(
            s.screen_sources.clone(),
            linked,
            now_ms(),
        ))
    }

    async fn set_screen_speaker(&self, req: crate::SpeakerRequest) -> ApiResult<ShareState> {
        let state = {
            let mut s = self.lock();
            if let Some(choice) = req.home {
                if req.to.is_some()
                    || req.temporary
                    || s.screen.reconnect_to.as_ref().map(|p| &p.id) != Some(&choice.peer)
                {
                    return Err(ApiError::bad_request("Select the connected Home computer."));
                }
                match choice.device {
                    crate::HomeAudioDevice::Output => {
                        s.screen.output_here = Some(choice.here);
                        s.screen.reconnect_speaker = !choice.here;
                        s.screen.sound_to = if choice.here {
                            None
                        } else {
                            s.screen.reconnect_to.clone()
                        };
                    }
                    crate::HomeAudioDevice::Microphone => {
                        s.screen.microphone_here = Some(choice.here)
                    }
                }
            } else {
                s.screen.sound_to = if let Some(id) = req.to {
                    let p = s
                        .peers
                        .iter()
                        .find(|p| p.id == id)
                        .ok_or_else(ApiError::unknown_peer)?;
                    Some(ScreenPeer {
                        id,
                        name: p.name.clone(),
                    })
                } else {
                    None
                };
            }
            s.screen.clone()
        };
        self.changed();
        self.bus.publish(Event::ScreenShare {
            share: Box::new(state.clone()),
        });
        Ok(state)
    }

    async fn screen_sound(
        &self,
        id: &DeviceId,
        standalone: bool,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        if !self.lock().peers.iter().any(|p| &p.id == id) {
            return Err(ApiError::unknown_peer());
        }
        if !standalone
            && !self
                .screen_watches
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|(d, w)| d == id && w.strong_count() > 0)
        {
            return Err(ApiError::conflict(
                "conflict",
                "Open this screen before listening.",
            ));
        }
        // Mock sources offer pictures alone. Report the real waiting state.
        let (tx, rx) = mpsc::channel(1);
        let paused = serde_json::json!({"type":"paused","reason":"sound_off"});
        let _ = tx.try_send(Bytes::from(json_record(&paused)));
        Ok(rx)
    }

    async fn screen_stream(
        &self,
        id: &DeviceId,
        query: StreamQuery,
    ) -> ApiResult<mpsc::Receiver<Bytes>> {
        let source = {
            let s = self.lock();
            if !s.peers.iter().any(|p| &p.id == id) {
                return Err(ApiError::unknown_peer());
            }
            s.screen_sources.iter().find(|x| &x.peer.id == id).cloned()
        };
        let Some(source) = source else {
            return Err(ApiError::conflict(
                "conflict",
                "That computer isn't sharing its screen. Turn on Share this screen on it, then \
                 look again.",
            ));
        };
        if !query.codecs.iter().any(|c| c == "jpeg") {
            return Err(ApiError::conflict(
                "conflict",
                "The mock agent sends JPEG pictures only.",
            ));
        }
        // The mock draws its pretend screen at most 960 x 540 (it is a stand-in).
        let (w, h) = fit_even(
            source.width,
            source.height,
            query.max_width.min(960),
            query.max_height.min(540),
        );
        let fps = query.max_fps.min(15);
        let (tx, rx) = mpsc::channel::<Bytes>(2);
        let peer = source.peer.clone();
        let open = std::sync::Arc::new(());
        {
            let mut watches = self
                .screen_watches
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            watches.retain(|(_, w)| w.strong_count() > 0);
            watches.push((id.clone(), std::sync::Arc::downgrade(&open)));
        }
        tokio::spawn(async move {
            // Kept until this stream's reader has gone.
            let _open = open;
            let started = serde_json::json!({
                "type": "started", "codec": "jpeg", "codec_string": "",
                "width": w, "height": h, "fps": fps,
                "source": { "id": peer.id, "name": peer.name },
            });
            if tx.send(Bytes::from(json_record(&started))).await.is_err() {
                return;
            }
            let t0 = std::time::Instant::now();
            let mut tick =
                tokio::time::interval(std::time::Duration::from_millis(1000 / fps as u64));
            for seq in 1u64.. {
                tick.tick().await;
                let jpeg = demo_picture(w, h, seq);
                let header = PictureHeader {
                    key: true,
                    width: w as u16,
                    height: h as u16,
                    seq,
                    pts_us: t0.elapsed().as_micros() as u64,
                    captured_unix_ms: now_ms(),
                };
                if tx
                    .send(Bytes::from(picture_record(&header, &jpeg)))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        Ok(rx)
    }

    async fn screen_key(&self, id: &DeviceId) -> ApiResult<KeyAsked> {
        if !self.lock().peers.iter().any(|p| &p.id == id) {
            return Err(ApiError::unknown_peer());
        }
        let watched = self
            .screen_watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|(d, w)| d == id && w.strong_count() > 0);
        if !watched {
            return Err(ApiError::conflict(
                "conflict",
                "That computer's screen isn't being watched right now.",
            ));
        }
        // Every picture of the mock is a key picture already.
        Ok(KeyAsked { asked: true })
    }

    async fn input(&self) -> ApiResult<crate::input::InputState> {
        Ok(self.input_state())
    }

    async fn set_input(
        &self,
        req: crate::input::InputPatch,
    ) -> ApiResult<crate::input::InputState> {
        {
            let mut s = self.lock();
            if let Some(change) = &req.share {
                let paired: Vec<_> = s.peers.iter().map(|p| p.id.clone()).collect();
                s.input.choose(&paired, change)?;
            }
            if let Some(v) = req.enabled {
                s.input.enabled = v;
            }
            if let Some(v) = req.clipboard {
                s.input.clipboard = v;
            }
            if let Some(h) = &req.hotkey {
                s.input.hotkey = h.trim().to_string();
            }
            if let Some(v) = req.swap_ctrl_cmd {
                s.input.swap_ctrl_cmd = v;
            }
            for p in &req.peers {
                if !s.peers.iter().any(|x| x.id == p.id) {
                    return Err(ApiError::unknown_peer());
                }
                let mut set = s.input.peer(&p.id);
                if let Some(side) = p.side {
                    set.side = side;
                    // Every save of a place is stamped, as on the real agent.
                    set.saved = Some(crate::input::LayoutStamp {
                        version: set.saved.as_ref().map_or(0, |x| x.version) + 1,
                        saved_unix_ms: now_ms(),
                        by: s.status.device.id.clone(),
                        by_name: s.status.device.name.clone(),
                    });
                }
                if let Some(a) = p.allowed {
                    set.allowed = a;
                }
                s.input.peers.retain(|x| x.id != set.id);
                s.input.peers.push(set);
            }
        }
        self.changed();
        let st = self.input_state();
        self.bus.publish(Event::Input {
            input: Box::new(st.clone()),
        });
        Ok(st)
    }

    async fn assist(&self, request: crate::AssistRequest) -> ApiResult<serde_json::Value> {
        match request {
            crate::AssistRequest::Status | crate::AssistRequest::Stop => {
                Ok(serde_json::json!({"active": false}))
            }
            _ => Err(ApiError::unavailable("This demo has no shared desktop.")),
        }
    }

    async fn release_input(&self) -> ApiResult<crate::input::InputState> {
        self.lock().input_view = None;
        self.set_input_mode("ready", None);
        Ok(self.input_state())
    }

    async fn open_view(
        &self,
        req: crate::input::ViewRequest,
    ) -> ApiResult<crate::input::InputState> {
        {
            let s = self.lock();
            if !s.peers.iter().any(|p| p.id == req.peer) {
                return Err(ApiError::unknown_peer());
            }
            if !s.input.enabled {
                return Err(ApiError::conflict(
                    "conflict",
                    "Share keyboard and mouse is off on this PC.",
                ));
            }
            let m = req.monitor.unwrap_or(0) as usize;
            if m >= s.input_screen.len() {
                return Err(ApiError::conflict(
                    "conflict",
                    format!("This PC has no monitor {}.", m + 1),
                ));
            }
        }
        self.lock().input_view = Some((req.peer.clone(), req.monitor.unwrap_or(0)));
        self.set_input_mode("controlling", Some(&req.peer));
        Ok(self.input_state())
    }

    async fn close_view(&self) -> ApiResult<crate::input::InputState> {
        let open = self.lock().input_view.take().is_some();
        if open {
            self.set_input_mode("ready", None);
        }
        Ok(self.input_state())
    }

    async fn clipboard(&self) -> ApiResult<crate::input::ClipboardState> {
        Ok(self.clipboard_state())
    }

    async fn diagnostics(&self) -> ApiResult<Diagnostics> {
        let s = self.lock();
        let facts = crate::diagnostics::Facts {
            version: s.status.agent_version.clone(),
            build: s.status.build.clone(),
            os: s.status.device.os.clone(),
            os_version: s.status.device.os_version.clone(),
            arch: s.status.device.arch.clone(),
            fingerprint: s.status.device.fingerprint.clone(),
            firewall: s.status.firewall.text.clone(),
            counted: Vec::new(),
            peers: s
                .peers
                .iter()
                .map(|p| {
                    format!(
                        "{} ({}): {}, {}",
                        p.name, p.fingerprint, p.link_text, p.path.text
                    )
                })
                .collect(),
            settings: settings_lines(&s.settings, s.status.open.open),
            connection_log: s.connection_log.clone(),
        };
        Ok(crate::diagnostics::render(&facts, &s.secrets, now_unix()))
    }

    async fn adapters(&self) -> ApiResult<AdapterList> {
        let s = self.lock();
        Ok(AdapterList {
            adapters: s.adapters.clone(),
            chosen: s.settings.bind_adapter.clone(),
        })
    }

    async fn app_post_message(
        &self,
        req: crate::app::AppMessageRequest,
    ) -> ApiResult<crate::app::AppMessagePosted> {
        use crate::app::AppMessageState as St;
        let (peer, ready) = self.app_peer(&req.to)?;
        let state = {
            let mut s = self.lock();
            let found = s
                .app
                .sent
                .iter()
                .find(|(t, c, i, _)| t == &req.to && c == &req.channel && i == &req.id)
                .map(|x| x.3);
            match found {
                Some(st) => st,
                None => {
                    let st = if ready { St::Delivered } else { St::Queued };
                    s.app
                        .sent
                        .push((req.to.clone(), req.channel.clone(), req.id.clone(), st));
                    st
                }
            }
        };
        self.changed();
        let text = match state {
            St::Delivered => format!("Delivered to {}.", peer.name),
            St::Queued => format!("Waiting for {} to come back.", peer.name),
        };
        Ok(crate::app::AppMessagePosted {
            id: req.id,
            to: peer,
            state,
            text,
        })
    }

    async fn app_messages(
        &self,
        q: crate::app::AppMessagesQuery,
    ) -> ApiResult<crate::app::AppMessagePage> {
        let until = tokio::time::Instant::now() + std::time::Duration::from_millis(q.wait_ms);
        loop {
            let notified = self.app_arrived.notified();
            let page = self.app_page(&q);
            if !page.messages.is_empty() || tokio::time::Instant::now() >= until {
                return Ok(page);
            }
            let _ = tokio::time::timeout_at(until, notified).await;
        }
    }

    async fn app_ack(&self, req: crate::app::AppAckRequest) -> ApiResult<Ack> {
        {
            let mut s = self.lock();
            if let Some(v) = s.app.inbox.get_mut(&req.channel) {
                v.retain(|m| m.seq > req.up_to);
            }
        }
        self.changed();
        Ok(Ack {
            ok: true,
            text: "Acknowledged.".into(),
        })
    }

    async fn app_expect_file(
        &self,
        id: &AppId,
        req: crate::app::AppFileExpect,
    ) -> ApiResult<crate::app::AppExpected> {
        self.app_peer(&req.from)?;
        let expires = now_unix() + crate::app::EXPECTATION_SECS;
        {
            let mut s = self.lock();
            s.app
                .expected
                .retain(|(i, e, _)| !(i == id && e.from == req.from && e.channel == req.channel));
            s.app.expected.push((id.clone(), req, expires));
        }
        self.changed();
        Ok(crate::app::AppExpected {
            ok: true,
            expires_unix: expires,
        })
    }

    async fn app_forget_expected(&self, id: &AppId) -> ApiResult<Ack> {
        self.lock().app.expected.retain(|(i, _, _)| i != id);
        self.changed();
        Ok(Ack {
            ok: true,
            text: "No longer expected.".into(),
        })
    }

    async fn app_send_file(
        &self,
        req: crate::app::AppFileRequest,
    ) -> ApiResult<crate::app::AppFile> {
        use crate::app::{AppFileDirection as D, AppFileState as St};
        let (peer, ready) = self.app_peer(&req.to)?;
        let file = {
            let mut s = self.lock();
            if let Some(f) = s.app.files.iter().find(|f| {
                f.id == req.id
                    && f.channel == req.channel
                    && f.peer.id == req.to
                    && f.direction == D::Sent
            }) {
                return Ok(f.clone());
            }
            let state = if ready { St::Sending } else { St::Queued };
            let f = crate::app::AppFile {
                id: req.id.clone(),
                channel: req.channel.clone(),
                direction: D::Sent,
                state_text: match state {
                    St::Sending => format!("Sending to {}", peer.name),
                    _ => format!("Waiting for {} to come back", peer.name),
                },
                peer,
                size: req.size,
                sha256: req.sha256.clone(),
                bytes_done: 0,
                state,
                path: None,
                failed: None,
                created_unix: now_unix(),
                updated_unix: now_unix(),
            };
            s.app.files.push(f.clone());
            f
        };
        self.changed();
        self.publish(Event::AppFile {
            file: Box::new(file.clone()),
        });
        Ok(file)
    }

    async fn app_files(&self, channel: Option<String>) -> ApiResult<crate::app::AppFileList> {
        let s = self.lock();
        let mut files: Vec<_> = s
            .app
            .files
            .iter()
            .filter(|f| channel.as_ref().is_none_or(|c| &f.channel == c))
            .cloned()
            .collect();
        files.reverse();
        Ok(crate::app::AppFileList { files })
    }

    async fn app_file(&self, id: &AppId) -> ApiResult<crate::app::AppFile> {
        self.lock()
            .app
            .files
            .iter()
            .rev()
            .find(|f| &f.id == id)
            .cloned()
            .ok_or_else(|| {
                ApiError::not_found("There is no app file with that ID on this computer.")
            })
    }

    async fn app_delete_file(&self, id: &AppId) -> ApiResult<Ack> {
        {
            let mut s = self.lock();
            let before = s.app.files.len();
            s.app.files.retain(|f| &f.id != id);
            if s.app.files.len() == before {
                return Err(ApiError::not_found(
                    "There is no app file with that ID on this computer.",
                ));
            }
        }
        self.changed();
        Ok(Ack {
            ok: true,
            text: "The file and its record were removed.".into(),
        })
    }

    async fn paste_from(
        &self,
        id: &DeviceId,
        req: crate::input::PasteRequest,
    ) -> ApiResult<crate::input::PasteResult> {
        let offer = {
            let s = self.lock();
            if !s.peers.iter().any(|p| &p.id == id) {
                return Err(ApiError::unknown_peer());
            }
            s.clip_offers.iter().find(|o| &o.peer.id == id).cloned()
        };
        let Some(o) = offer else {
            return Err(ApiError::conflict(
                "conflict",
                "Nothing copied on that computer has reached this one yet.",
            ));
        };
        Ok(crate::input::PasteResult {
            saved: Vec::new(),
            text: match req.into {
                Some(dir) => format!("Saved {} from {} in {dir}.", o.text, o.peer.name),
                None => format!(
                    "Copied {} from {}. Paste it with Ctrl+V.",
                    o.text, o.peer.name
                ),
            },
        })
    }
}

/// The source's size scaled down to fit, with even sides.
fn fit_even(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (w.max(16), h.max(16));
    let s = f64::min(
        1.0,
        f64::min(max_w as f64 / w as f64, max_h as f64 / h as f64),
    );
    (
        ((w as f64 * s) as u32).max(16) & !1,
        ((h as f64 * s) as u32).max(16) & !1,
    )
}

/// A moving picture for the mock's screen: a desktop-like backdrop, a window and a
/// block that moves with `seq`. Real agents send the real screen.
fn demo_picture(w: u32, h: u32, seq: u64) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let mut rgb = vec![0u8; wu * hu * 3];
    let bx = (seq as usize * 9) % wu.saturating_sub(wu / 8).max(1);
    for y in 0..hu {
        for x in 0..wu {
            let i = (y * wu + x) * 3;
            let mut c = [
                (30 + y * 60 / hu) as u8,
                (60 + x * 80 / wu) as u8,
                (120 + y * 80 / hu) as u8,
            ];
            // A window.
            if x > wu / 6 && x < wu * 5 / 6 && y > hu / 6 && y < hu * 5 / 6 {
                c = if y < hu / 6 + hu / 18 {
                    [235, 238, 243]
                } else {
                    [250, 250, 252]
                };
            }
            // Text-like lines in the window.
            if x > wu / 5 && x < wu * 3 / 4 && y > hu / 3 && y < hu * 3 / 4 && (y / 6) % 3 == 0 {
                c = [120, 128, 140];
            }
            // The moving block.
            if x >= bx && x < bx + wu / 8 && y > hu * 5 / 6 + 4 && y < hu - 4 {
                c = [255, 196, 0];
            }
            rgb[i..i + 3].copy_from_slice(&c);
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 70);
    let _ = enc.encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb);
    out
}
