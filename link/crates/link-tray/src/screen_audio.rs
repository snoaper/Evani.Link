//! A single speaker monitor per computer, shared by both tray windows. A
//! separate local API subscriber (for example a studio mix) has its own mute.
use crate::Shared;
use link_api::{Client, DeviceId, mic::MicRecord};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[path = "sound_output.rs"]
mod output;

#[derive(Default)]
pub(crate) struct Monitors(Mutex<HashMap<String, Entry>>);

impl Monitors {
    pub(crate) fn suspend(&self, app: &AppHandle, paused: bool) {
        let mut changed = Vec::new();
        {
            let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
            for (name, e) in entries.iter_mut() {
                if e.paused == paused {
                    continue;
                }
                let Ok(id) = DeviceId::parse(name) else {
                    continue;
                };
                let before = e.mode();
                e.paused = paused;
                e.refresh(app, &id, before, false);
                changed.push(e.snapshot(&id));
            }
        }
        for item in changed {
            let _ = app.emit("screen-audio", item);
        }
    }

    pub(crate) fn forget(&self, id: &DeviceId) {
        if let Some(mut entry) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id.as_str())
            && let Some(task) = entry.task.take()
        {
            task.abort();
        }
    }

    pub(crate) fn playing(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|m| m.mode().is_some() && m.status == "playing")
    }
}

#[derive(Default)]
struct Entry {
    views: usize,
    paused: bool,
    standalone: bool,
    muted: bool,
    output: Option<String>,
    blocked: bool,
    status: &'static str,
    generation: u64,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

#[derive(Serialize, Clone)]
pub(crate) struct Snapshot {
    id: String,
    viewing: bool,
    standalone: bool,
    muted: bool,
    system_output: bool,
    status: &'static str,
}

impl Entry {
    fn snapshot(&self, id: &DeviceId) -> Snapshot {
        Snapshot {
            id: id.to_string(),
            viewing: self.views > 0,
            standalone: self.standalone,
            muted: self.muted,
            system_output: self.output.is_none(),
            status: if self.status.is_empty() {
                "off"
            } else {
                self.status
            },
        }
    }

    fn mode(&self) -> Option<bool> {
        if self.paused || self.muted || self.blocked || (self.views == 0 && !self.standalone) {
            None
        } else {
            Some(self.standalone)
        }
    }

    fn refresh(&mut self, app: &AppHandle, id: &DeviceId, previous: Option<bool>, force: bool) {
        let desired = self.mode();
        if force
            || desired != previous
            || desired.is_none()
            || self.task.as_ref().is_none_or(|t| t.inner().is_finished())
        {
            if let Some(task) = self.task.take() {
                task.abort();
            }
            self.generation += 1;
            self.status = if self.views == 0 && !self.standalone {
                "off"
            } else if self.paused {
                "waiting"
            } else if self.muted {
                "muted"
            } else if self.blocked {
                "feedback"
            } else {
                "connecting"
            };
            if let Some(standalone) = desired {
                let app = app.clone();
                let id = id.clone();
                let generation = self.generation;
                let output = self.output.clone();
                self.task = Some(tauri::async_runtime::spawn(async move {
                    let shared = app.state::<Shared>().inner().clone();
                    let Ok(client) = shared.client() else {
                        return;
                    };
                    let update = |status: &'static str| {
                        let change = {
                            let mut map =
                                shared.monitors.0.lock().unwrap_or_else(|p| p.into_inner());
                            let Some(e) = map.get_mut(id.as_str()) else {
                                return;
                            };
                            if e.generation != generation || e.status == status {
                                return;
                            }
                            e.status = status;
                            e.snapshot(&id)
                        };
                        let _ = app.emit("screen-audio", change);
                    };
                    monitor(client, &id, standalone, output, update).await;
                }));
            }
        }
    }
}

/// A picture viewer owns one lease. Dropping a late, failed or closed viewer
/// releases only its lease. The independent speaker switch remains untouched.
pub(crate) struct Lease(AppHandle, DeviceId);
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = change(&self.0, &self.1, "detach", None);
    }
}

pub(crate) fn attach(
    app: AppHandle,
    id: DeviceId,
    muted: Option<bool>,
    output: Option<String>,
) -> Lease {
    let _ = change(
        &app,
        &id,
        if muted == Some(true) {
            "attach_muted"
        } else {
            "attach"
        },
        output,
    );
    Lease(app, id)
}

fn change(
    app: &AppHandle,
    id: &DeviceId,
    action: &str,
    output: Option<String>,
) -> Result<Snapshot, String> {
    let output = output.filter(|s| !s.is_empty() && s.len() <= 4096);
    let shared = app.state::<Shared>();
    let result = {
        let mut map = shared.monitors.0.lock().unwrap_or_else(|p| p.into_inner());
        let e = map.entry(id.to_string()).or_default();
        let before = e.mode();
        let changing_output = action == "listen" && e.output != output;
        match action {
            "status" => return Ok(e.snapshot(id)),
            "attach" | "attach_muted" => {
                if e.views == 0 && !e.standalone {
                    e.muted = action == "attach_muted";
                    e.output = output;
                }
                e.views += 1;
            }
            "detach" => e.views = e.views.saturating_sub(1),
            "listen" => {
                e.output = output;
                e.standalone = true;
                e.muted = false;
            }
            "stop" => {
                e.standalone = false;
                if e.views > 0 {
                    e.muted = true;
                }
            }
            "output" => e.output = output,
            "mute" => e.muted = true,
            "unmute" => e.muted = false,
            "retry" => {}
            _ => return Err("Unknown computer sound action.".into()),
        }
        e.refresh(
            app,
            id,
            before,
            changing_output || matches!(action, "retry" | "output"),
        );
        e.snapshot(id)
    };
    let _ = app.emit("screen-audio", result.clone());
    Ok(result)
}

#[tauri::command]
pub(crate) fn screen_audio(
    window: WebviewWindow,
    id: String,
    action: String,
    output: Option<String>,
) -> Result<Snapshot, String> {
    if !matches!(
        action.as_str(),
        "status" | "mute" | "unmute" | "retry" | "listen" | "stop" | "output"
    ) || (window.label() != "main"
        && (window.label() != crate::REMOTE_WINDOW
            || matches!(action.as_str(), "listen" | "stop" | "output")))
    {
        return Err("Use the Evani.Link sound controls.".into());
    }
    let id = DeviceId::parse(&id).map_err(|e| e.message.clone())?;
    change(window.app_handle(), &id, &action, output)
}

// WASAPI includes our own playback. When this PC is also sending its speaker
// mix to that peer, suppress the return monitor to avoid an audio feedback loop.
#[cfg(windows)]
pub(crate) fn sending(app: &AppHandle, share: &link_api::ShareState) {
    let shared = app.state::<Shared>();
    let mut map = shared.monitors.0.lock().unwrap_or_else(|p| p.into_inner());
    for id in share
        .sound_to
        .iter()
        .chain(share.watchers.iter())
        .map(|p| p.id.to_string())
    {
        map.entry(id).or_default();
    }
    let mut changed = Vec::new();
    for (name, e) in map.iter_mut() {
        let Ok(id) = DeviceId::parse(name) else {
            continue;
        };
        let blocked = share.sound_to.as_ref().is_some_and(|p| p.id == id)
            || (share.sharing && share.sound && share.watchers.iter().any(|p| p.id == id));
        if blocked != e.blocked {
            let before = e.mode();
            e.blocked = blocked;
            e.refresh(app, &id, before, false);
            changed.push(e.snapshot(&id));
        }
    }
    drop(map);
    for one in changed {
        let _ = app.emit("screen-audio", one);
    }
}

/// Retry while the owner still wants playback. Dropping the lease, stopping,
/// muting, feedback protection and unpairing all abort this task.
fn retry_delay(failures: u32) -> Duration {
    Duration::from_millis(300 * (1 << failures.min(4)))
}

// A permanent speaker is normally connected all day. A stream of silence
// should neither look like audible playback nor postpone idle updates.
#[derive(Default)]
struct Playback {
    last_signal: Option<Instant>,
}

impl Playback {
    fn observe(&mut self, pcm: &[u8], now: Instant) -> Option<&'static str> {
        let audible = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .any(|s| i16::from_le_bytes(*s).unsigned_abs() > 32);
        if audible {
            if self.last_signal.replace(now).is_none() {
                return Some("playing");
            }
        } else if self
            .last_signal
            .is_some_and(|last| now.duration_since(last) >= Duration::from_secs(2))
        {
            self.last_signal = None;
            return Some("quiet");
        }
        None
    }
}

// The audio feed is bounded. Keep draining it while a USB output opens,
// and discard stale audio during an outage. A second format announcement
// after a lag must not open another stream over the same device.
enum Speaker<T> {
    Start,
    Opening(tokio::sync::oneshot::Receiver<Option<T>>),
    Connected(T),
    Retry(Instant),
}

impl<T: Send + 'static> Speaker<T> {
    fn poll(
        &mut self,
        now: Instant,
        failures: &mut u32,
        open: impl FnOnce() -> Option<T> + Send + 'static,
        healthy: impl FnOnce(&mut T) -> bool,
    ) -> Option<&'static str> {
        use tokio::sync::oneshot::{self, error::TryRecvError};
        match self {
            Self::Connected(player) => {
                if healthy(player) {
                    return None;
                }
            }
            Self::Opening(rx) => match rx.try_recv() {
                Ok(Some(player)) => {
                    *self = Self::Connected(player);
                    *failures = 0;
                    return Some("quiet");
                }
                Err(TryRecvError::Empty) => return None,
                _ => {}
            },
            Self::Retry(at) if now < *at => return None,
            Self::Retry(_) | Self::Start => {
                let (tx, rx) = oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    if !tx.is_closed() {
                        let _ = tx.send(open());
                    }
                });
                *self = Self::Opening(rx);
                return None;
            }
        }
        *failures = failures.saturating_add(1);
        *self = Self::Retry(now + retry_delay(*failures));
        Some("output")
    }
}

async fn monitor(
    client: &Client,
    id: &DeviceId,
    standalone: bool,
    output: Option<String>,
    update: impl Fn(&'static str),
) {
    let mut failures = 0u32;
    let output = output.map(std::sync::Arc::<str>::from);
    loop {
        let mut reason = "reconnecting";
        let result = if standalone {
            client.speaker_stream(id).await
        } else {
            client.screen_sound(id).await
        };
        let mut speaker: Option<Speaker<output::Player>> = None;
        let mut output_failures = 0;
        let mut activity = Playback::default();
        if let Ok(mut stream) = result {
            while let Ok(Some(Ok(record))) =
                tokio::time::timeout(Duration::from_secs(12), stream.next()).await
            {
                match &record {
                    MicRecord::Json(v) if v["type"] == "started" => {
                        if v["channels"] != 2
                            || v["sample_rate"] != output::HZ
                            || v["frame_samples"] != output::SAMPLES
                            || v["codec"] != "pcm_s16le"
                            || v["source"]["id"] != id.as_str()
                        {
                            reason = "unsupported";
                            break;
                        }
                        speaker.get_or_insert(Speaker::Start);
                        failures = 0;
                    }
                    MicRecord::Json(v) if v["type"] == "paused" => {
                        speaker = None;
                        output_failures = 0;
                        update("waiting");
                        failures = 0;
                    }
                    MicRecord::Json(v) if v["type"] == "ended" => match v["reason"].as_str() {
                        Some("unsupported") => {
                            reason = "unsupported";
                            break;
                        }
                        Some("unavailable") => {
                            reason = "source";
                            break;
                        }
                        _ => break,
                    },
                    _ => {}
                }
                let Some(route) = &mut speaker else { continue };
                let now = Instant::now();
                let preferred = output.clone();
                if let Some(state) = route.poll(
                    now,
                    &mut output_failures,
                    move || output::Player::open(preferred.as_deref()),
                    output::Player::healthy,
                ) {
                    activity = Playback::default();
                    update(state);
                }
                if let Speaker::Connected(player) = route {
                    let samples = match &record {
                        MicRecord::Audio(block) => {
                            if !player.push(block) {
                                reason = "unsupported";
                                break;
                            }
                            block.pcm.as_slice()
                        }
                        MicRecord::Json(v) if v["type"] == "idle" => &[],
                        _ => continue,
                    };
                    if let Some(state) = activity.observe(samples, now) {
                        update(state);
                    }
                }
            }
        }
        drop(speaker);
        failures = failures.saturating_add(1);
        update(reason);
        tokio::time::sleep(retry_delay(failures)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_slow_monitor_never_blocks_the_feed_or_reopens_for_each_start() {
        let now = Instant::now();
        let mut failures = 0;
        let mut route = Speaker::<u8>::Start;
        let (tx, rx) = std::sync::mpsc::channel();
        let no_open = || panic!("duplicate output open");
        assert_eq!(
            route.poll(
                now,
                &mut failures,
                move || rx.recv_timeout(Duration::from_secs(2)).ok(),
                |_| true
            ),
            None
        );
        for _ in 0..45 {
            assert_eq!(route.poll(now, &mut failures, no_open, |_| true), None);
            assert!(matches!(route, Speaker::Opening(_)));
        }
        tx.send(7).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while route.poll(now, &mut failures, no_open, |_| true).is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(route, Speaker::Connected(7)));
        assert_eq!(route.poll(now, &mut failures, no_open, |_| true), None);
        assert!(matches!(route, Speaker::Connected(7)));
    }

    #[tokio::test]
    async fn an_unplugged_or_changed_output_recovers_without_reconnecting_the_computers() {
        let mut now = Instant::now();
        let mut failures = 0;
        let mut route = Speaker::Connected("old output");
        let no_open = || panic!("unexpected output retry");
        assert_eq!(
            route.poll(now, &mut failures, no_open, |_| false),
            Some("output")
        );
        assert!(matches!(route, Speaker::Retry(_)));
        for next in [None, Some("returned monitor")] {
            assert_eq!(route.poll(now, &mut failures, no_open, |_| true), None);
            let Speaker::Retry(at) = route else {
                panic!("missing backoff")
            };
            now = at;
            assert_eq!(route.poll(now, &mut failures, move || next, |_| true), None);
            let status = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(state) = route.poll(now, &mut failures, no_open, |_| true) {
                        return state;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(status, if next.is_some() { "quiet" } else { "output" });
        }
        assert_eq!(failures, 0);
        assert!(matches!(route, Speaker::Connected("returned monitor")));
    }

    #[test]
    fn permanent_speakers_are_idle_between_tracks_but_stay_connected() {
        let now = Instant::now();
        let mut a = Playback::default();
        assert_eq!(a.observe(&[0, 0, 0, 0], now), None);
        assert_eq!(a.observe(&[0, 0, 1, 1], now), Some("playing"));
        assert_eq!(a.observe(&[0, 0, 0, 0], now + Duration::from_secs(1)), None);
        assert_eq!(
            a.observe(&[0, 0, 0, 0], now + Duration::from_secs(2)),
            Some("quiet")
        );
        assert_eq!(a.observe(&[0, 0], now + Duration::from_secs(30)), None);
        assert_eq!(
            a.observe(&[0, 2, 0, 0], now + Duration::from_secs(45)),
            Some("playing")
        );
    }
    #[test]
    fn reconnect_after_long_disconnect_keeps_a_bounded_delay() {
        assert_eq!(retry_delay(1), Duration::from_millis(600));
        for n in [5, 6, 30, 200, u32::MAX] {
            assert_eq!(retry_delay(n), Duration::from_millis(4800));
        }
    }
    #[test]
    fn closing_a_window_keeps_speaker_mode_and_muting_stops_only_monitor() {
        let mut e = Entry {
            views: 2,
            ..Default::default()
        };
        assert_eq!(e.mode(), Some(false));
        e.views -= 1;
        assert_eq!(e.mode(), Some(false));
        e.standalone = true;
        e.views -= 1;
        assert_eq!(e.mode(), Some(true));
        e.muted = true;
        assert_eq!(e.mode(), None);
        e.muted = false;
        e.blocked = true;
        assert_eq!(e.mode(), None);
        e.blocked = false;
        e.standalone = false;
        assert_eq!(e.mode(), None);
    }
}
