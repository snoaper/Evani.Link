//! Shared keyboard and mouse, and "Paste from", in the local API (`/v1/input`,
//! `/v1/clipboard`; `link/docs/API.md` section 7).
//!
//! Everything starts off on every computer: "Share keyboard and mouse" and "Share
//! what I copy" are off, and no paired computer is allowed until the owner ticks it
//! on the computer that would be controlled (or read).

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::types::DeviceId;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssistRequest {
    Status,
    Pointer {
        peer: Option<DeviceId>,
    },
    Grant {
        peer: DeviceId,
    },
    Stop,
    Send {
        peer: DeviceId,
        action: link_proto::assist::Action,
    },
}

/// The release hotkey when the owner hasn't chosen one.
pub const DEFAULT_INPUT_HOTKEY: &str = "Ctrl+Alt+Esc";

/// The switch hotkey of paired computer `n` (1 = the first other PC, 2 = the
/// next ...) when the owner hasn't chosen one: Alt+Shift+1, Alt+Shift+2 ... (the
/// owner's choice, 0.5.3; 0.5.0 used Ctrl+Shift+2 ...). Exact modifiers, so AltGr
/// (Ctrl+Alt to Windows) never sets one off, and the press is masked so Alt+Shift
/// doesn't switch the input language. From the tenth on there is none until the
/// owner picks one. This PC has no switch hotkey of its own by default: the
/// same PC's hotkey again comes back (or Ctrl+Alt+Esc).
pub fn default_switch_hotkey(n: usize) -> Option<String> {
    (1..=9).contains(&n).then(|| format!("Alt+Shift+{n}"))
}

/// Which way the link to the other computers counts (0.5.0): from the live
/// connection (the default), or always as the home network or the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkChoice {
    /// Home network on a direct path in a private range, internet otherwise.
    #[default]
    Auto,
    Home,
    Internet,
}

impl NetworkChoice {
    pub fn name(self) -> &'static str {
        match self {
            NetworkChoice::Auto => "auto",
            NetworkChoice::Home => "home",
            NetworkChoice::Internet => "internet",
        }
    }
}

/// Where a paired computer sits, seen from this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScreenSide {
    Left,
    #[default]
    Right,
    Above,
    Below,
    /// Not next to this computer (the pointer never moves onto it).
    None,
}

/// Who saved the arrangement of a pair of computers, and when. Both computers of
/// a linked pair hold the same one: the newest save wins and is sent to the other
/// (higher `version` first, then the later time, then the larger computer ID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutStamp {
    /// One more than the newest version either computer had seen for the pair.
    pub version: u64,
    /// When, by the saving computer's clock (Unix milliseconds).
    pub saved_unix_ms: u64,
    /// The computer that saved it.
    pub by: DeviceId,
    pub by_name: String,
}

/// One monitor of a computer: its place on that computer's desktop in its own
/// pixels, and its scale in percent (100 = 96 dpi on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default = "hundred")]
    pub scale_pct: u32,
}

fn hundred() -> u32 {
    100
}

/// The two independent switches under “Share from this computer”.
/// Keyboard sends local input. Clipboard allows automatic exchange with this peer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSharing {
    pub keyboard: bool,
    pub clipboard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDevice {
    Keyboard,
    Control,
    Clipboard,
    /// One saved, two-way keyboard and mouse for this pairing.
    KeyboardMouse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputChoice {
    pub id: DeviceId,
    pub device: InputDevice,
    pub allowed: bool,
}

/// One paired computer's place and permission, as saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPeerSetting {
    pub id: DeviceId,
    #[serde(default)]
    pub side: ScreenSide,
    /// Absent in older files. The first per-peer choice preserves the existing
    /// active selections without granting anything new to the other computers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing: Option<InputSharing>,
    /// This computer lets that one control it (also clipboard in legacy files).
    /// (Never synced: each computer decides who may use it.)
    #[serde(default)]
    pub allowed: bool,
    /// The hotkey that opens that computer full screen here, at home or over the
    /// internet (`None`: the default for its place in the list, Alt+Shift+1 ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_hotkey: Option<String>,
    /// Who saved `side` last, and when (`None`: never saved, the default place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<LayoutStamp>,
    /// That computer's monitors, as it last sent them (empty: not known yet).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screen: Vec<MonitorBox>,
}

/// The saved settings (`shared-input.json` in the settings folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSettings {
    /// After narrowing permissions, newly paired computers start with both switches off.
    #[serde(default)]
    pub by_peer: bool,
    /// "Share keyboard and mouse". Off by default.
    #[serde(default)]
    pub enabled: bool,
    /// "Share what I copy" with the allowed computers, also while "Share keyboard and
    /// mouse" is off. Off by default.
    #[serde(default)]
    pub clipboard: bool,
    /// What is copied is shared with the allowed computers whenever "Share keyboard
    /// and mouse" is on (0.6.5: the shared clipboard comes with the shared keyboard,
    /// so the one switch is enough). On by default; switching "Share what I copy"
    /// off turns this off too.
    #[serde(default = "yes")]
    pub clipboard_with_input: bool,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    /// Swap Ctrl and Command between a Mac and a Windows PC.
    #[serde(default = "yes")]
    pub swap_ctrl_cmd: bool,
    #[serde(default)]
    pub peers: Vec<InputPeerSetting>,
    /// This computer's own switch hotkey (brings the mouse and keyboard back from
    /// a computer shown full screen). `None`: none (the default since 0.5.3; the
    /// same PC's hotkey again, or the release hotkey, comes back).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_switch_hotkey: Option<String>,
    /// How the link counts: from the connection (default), home or internet.
    #[serde(default)]
    pub network: NetworkChoice,
}

fn default_hotkey() -> String {
    DEFAULT_INPUT_HOTKEY.into()
}

fn yes() -> bool {
    true
}

impl Default for InputSettings {
    fn default() -> Self {
        InputSettings {
            by_peer: false,
            enabled: false,
            clipboard: false,
            clipboard_with_input: true,
            hotkey: default_hotkey(),
            swap_ctrl_cmd: true,
            peers: Vec::new(),
            own_switch_hotkey: None,
            network: NetworkChoice::Auto,
        }
    }
}

impl InputSettings {
    /// Whether what is copied here is shared with the allowed computers now: "Share
    /// what I copy" is on, or "Share keyboard and mouse" is on and the clipboard goes
    /// with it. (A computer allowed to use this keyboard and mouse can already copy
    /// and paste here, so this lends it nothing more.)
    pub fn shares_copies(&self) -> bool {
        self.clipboard || (self.enabled && self.clipboard_with_input)
    }

    /// A peer's saved setting, or the default (to the right, not allowed).
    pub fn peer(&self, id: &DeviceId) -> InputPeerSetting {
        self.peers
            .iter()
            .find(|p| &p.id == id)
            .cloned()
            .unwrap_or(InputPeerSetting {
                id: id.clone(),
                sharing: self.by_peer.then(InputSharing::default),
                side: ScreenSide::Right,
                allowed: false,
                switch_hotkey: None,
                saved: None,
                screen: Vec::new(),
            })
    }

    pub fn sharing_for(&self, peer: &InputPeerSetting) -> InputSharing {
        let flags = peer.sharing.unwrap_or_else(|| {
            if self.by_peer {
                InputSharing::default()
            } else {
                InputSharing {
                    keyboard: true,
                    clipboard: peer.allowed,
                }
            }
        });
        InputSharing {
            keyboard: self.enabled && flags.keyboard,
            clipboard: self.shares_copies() && flags.clipboard,
        }
    }

    /// Update one direction atomically. Enabling a previously disabled master
    /// switch cannot restore latent grants to other peers, even after a restart.
    pub fn choose(&mut self, paired: &[DeviceId], choice: &InputChoice) -> Result<(), ApiError> {
        if !paired.contains(&choice.id) {
            return Err(ApiError::unknown_peer());
        }
        let mut enabled = false;
        let mut clipboard = false;
        let mut peers = Vec::with_capacity(paired.len());
        for id in paired {
            let mut p = self.peer(id);
            let mut flags = self.sharing_for(&p);
            p.allowed &= self.enabled;
            if id == &choice.id {
                match choice.device {
                    InputDevice::Keyboard => flags.keyboard = choice.allowed,
                    InputDevice::Clipboard => flags.clipboard = choice.allowed,
                    InputDevice::Control => p.allowed = choice.allowed,
                    InputDevice::KeyboardMouse => {
                        p.allowed = choice.allowed;
                        flags.keyboard = choice.allowed;
                    }
                }
            }
            enabled |= flags.keyboard || p.allowed;
            clipboard |= flags.clipboard;
            p.sharing = Some(flags);
            peers.push(p);
        }
        self.peers = peers;
        self.enabled = enabled;
        self.clipboard = clipboard;
        self.clipboard_with_input = false;
        self.by_peer = true;
        Ok(())
    }

    /// The latest save among every pair this computer is in, by time (each pair
    /// counts its own versions, so versions of different pairs can't be compared;
    /// within one pair both computers hold the same stamp anyway).
    pub fn last_saved(&self) -> Option<LayoutStamp> {
        self.peers
            .iter()
            .filter_map(|p| p.saved.as_ref())
            .max_by(|a, b| {
                (a.saved_unix_ms, a.version, a.by.as_str()).cmp(&(
                    b.saved_unix_ms,
                    b.version,
                    b.by.as_str(),
                ))
            })
            .cloned()
    }
}

/// One paired computer in `GET /v1/input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPeer {
    pub id: DeviceId,
    pub name: String,
    /// `windows`, `macos` ...
    pub os: String,
    pub side: ScreenSide,
    /// Effective switches for this peer. Absent on agents with only the combined setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing: Option<InputSharing>,
    /// This computer allows it to control this one.
    pub allowed: bool,
    pub linked: bool,
    /// `off`, `offline`, `connecting`, `ready`, `refused`, `controlling`,
    /// `controlled_by`.
    pub state: String,
    /// The plain sentence for `state`.
    pub text: String,
    /// Where the link runs now: `home`, `internet`, or empty when not linked
    /// directly (0.5.0).
    #[serde(default)]
    pub place: String,
    /// The hotkey that opens it full screen, at home or over the internet ("" when none).
    #[serde(default)]
    pub switch_hotkey: String,
    /// Who saved its place last, and when (the same on both computers once linked).
    #[serde(default)]
    pub saved: Option<LayoutStamp>,
    /// Its monitors, as it last sent them (empty: not known yet; draw 16:9).
    #[serde(default)]
    pub screen: Vec<MonitorBox>,
}

/// `GET /v1/input`, `PUT /v1/input`, and the `input` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputState {
    /// Non-prompting OS check made by the process running the keyboard hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility_trusted: Option<bool>,
    #[serde(default)]
    pub capture_ready: bool,
    pub enabled: bool,
    pub clipboard: bool,
    pub hotkey: String,
    pub swap_ctrl_cmd: bool,
    /// Premium allows the feature on this computer.
    pub premium: bool,
    /// `off`, `waiting_permission`, `capture_error`, `ready`, `controlling`, `controlled`.
    pub mode: String,
    /// The computer on the other end while `controlling` or `controlled`.
    pub other: Option<InputPeerRef>,
    pub peers: Vec<InputPeer>,
    /// What the window says at the top ("Omen 16 is using this PC ...").
    pub text: String,
    /// Why it can't work right now (a missing permission ...).
    pub problem: Option<String>,
    /// The last thing that happened.
    pub notice: Option<String>,
    /// What can't be controlled yet, for the window's small print.
    pub limits: Vec<String>,
    /// This computer's own switch hotkey ("" when none, the default since 0.5.3).
    #[serde(default)]
    pub own_switch_hotkey: String,
    /// `auto`, `home` or `internet` (see [`NetworkChoice`]).
    #[serde(default)]
    pub network: String,
    /// While this computer's mouse and keyboard work on another computer in a
    /// full-screen view (its switch hotkey or `POST /v1/input/view`, at home or
    /// over the internet): that computer, the monitor here to cover, and where
    /// its picture comes from. The tray (or Evani.App) shows it there.
    #[serde(default)]
    pub remote_view: Option<RemoteView>,
    /// A notice to pop up on screen (a file drag refused over the internet),
    /// with its number: the tray shows each number once.
    #[serde(default)]
    pub alert: Option<String>,
    #[serde(default)]
    pub alert_seq: u64,
    /// This computer's monitors now.
    #[serde(default)]
    pub screen: Vec<MonitorBox>,
    /// The newest arrangement save among this computer's pairs ("Last saved ... on ...").
    #[serde(default)]
    pub last_saved: Option<LayoutStamp>,
    /// What is copied here is shared with the allowed computers right now (0.6.5):
    /// "Share what I copy" is on, or it goes with "Share keyboard and mouse", and
    /// Premium allows it. `clipboard` stays the saved switch itself.
    #[serde(default)]
    pub sharing_copies: bool,
}

/// A computer named in [`InputState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPeerRef {
    pub id: DeviceId,
    pub name: String,
}

/// The full-screen view in [`InputState::remote_view`] (0.5.3; 0.5.0 had only
/// `id` and `name`, still first). Whoever shows it (the tray, Evani.App) covers
/// `monitor` with a borderless, always-on-top window showing the picture stream
/// at `stream`, takes no input in it (this computer's mouse and keyboard are
/// already captured and sent by the agent), and hides it when `remote_view` goes
/// back to `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteView {
    pub id: DeviceId,
    pub name: String,
    /// The monitor here to cover, in this computer's desktop pixels (physical,
    /// as Windows places them; `scale_pct` is that monitor's scale): the one the
    /// pointer was on when the hotkey went down, or the one asked for.
    pub monitor: MonitorBox,
    /// Its place in [`InputState::screen`].
    pub monitor_index: u32,
    /// The other computer's monitor shown (0 = its main one; the only one for now).
    #[serde(default)]
    pub remote_monitor: u32,
    /// How many monitors the other computer has (0: not known, an older one).
    #[serde(default)]
    pub remote_monitors: u32,
    /// `hotkey` (its switch hotkey) or `api` (`POST /v1/input/view`).
    pub by: String,
    /// That computer's switch hotkey: pressing it again closes the view ("" when none).
    #[serde(default)]
    pub hotkey: String,
    /// Every way back, for the window's hint: "Alt+Shift+1 or Ctrl+Alt+Esc".
    #[serde(default)]
    pub back: String,
    /// `home` or `internet`: where the link runs ("" when not known).
    #[serde(default)]
    pub place: String,
    /// The picture stream to show (`GET`, API.md section 6), with this view's
    /// limits: `/v1/screen/sources/{id}/stream?codec=h264,jpeg&max_fps=...`.
    pub stream: String,
    /// The other computer took the view message (its edge gives nothing back,
    /// its pointer stays on the monitor shown, and it shows its screen even with
    /// "Share this screen" off). False with an older Evani.Link: at home its
    /// "Share this screen" must then be on for a picture.
    #[serde(default)]
    pub full: bool,
}

/// `POST /v1/input/view` body: open the full-screen view of a paired computer
/// (what its switch hotkey does).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewRequest {
    /// The computer to use.
    pub peer: DeviceId,
    /// The monitor here to cover ([`InputState::screen`] index); left out: the
    /// one under the pointer.
    #[serde(default)]
    pub monitor: Option<u32>,
}

/// The picture stream's query for a full-screen view: 1080p at 30 pictures a
/// second over the internet (kind to home uplinks), the monitor's own size up to
/// 2560x1600 at 60 at home.
pub fn view_stream_query(internet: bool) -> &'static str {
    if internet {
        "codec=h264,jpeg&max_fps=30&max_width=1920&max_height=1080"
    } else {
        "codec=h264,jpeg&max_fps=60&max_width=2560&max_height=1600"
    }
}

/// One peer change in [`InputPatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputPeerPatch {
    pub id: DeviceId,
    #[serde(default)]
    pub side: Option<ScreenSide>,
    #[serde(default)]
    pub allowed: Option<bool>,
    /// A new switch hotkey ("" puts the default back).
    #[serde(default)]
    pub switch_hotkey: Option<String>,
}

/// `PUT /v1/input` body: only the fields given change.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputPatch {
    /// Set only one home-screen switch, leaving other active choices alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<InputChoice>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// "Share what I copy": `false` also stops the clipboard going with "Share
    /// keyboard and mouse"; `true` shares copies even while that is off.
    #[serde(default)]
    pub clipboard: Option<bool>,
    /// The clipboard goes with "Share keyboard and mouse" (the default) or not.
    #[serde(default)]
    pub clipboard_with_input: Option<bool>,
    #[serde(default)]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub swap_ctrl_cmd: Option<bool>,
    #[serde(default)]
    pub peers: Vec<InputPeerPatch>,
    /// This computer's own switch hotkey ("" puts Ctrl+Shift+1 back).
    #[serde(default)]
    pub own_switch_hotkey: Option<String>,
    #[serde(default)]
    pub network: Option<NetworkChoice>,
}

impl InputPatch {
    pub fn validate(&self) -> Result<(), ApiError> {
        if let Some(change) = &self.share {
            let only = Self {
                share: Some(change.clone()),
                ..Default::default()
            };
            if *self != only {
                return Err(ApiError::bad_request(
                    "Change one sharing switch at a time.",
                ));
            }
        }
        if let Some(h) = &self.hotkey
            && (h.trim().is_empty() || h.len() > 64)
        {
            return Err(ApiError::bad_request(
                "The hotkey must be like Ctrl+Alt+Esc.",
            ));
        }
        let switch = self
            .own_switch_hotkey
            .iter()
            .chain(self.peers.iter().filter_map(|p| p.switch_hotkey.as_ref()));
        for h in switch {
            if h.len() > 64 {
                return Err(ApiError::bad_request(
                    "A switch hotkey must be like Ctrl+Shift+2.",
                ));
            }
        }
        Ok(())
    }
}

/// What a computer copied, in `GET /v1/clipboard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardOffer {
    pub peer: InputPeerRef,
    /// `text`, `image`, `files`.
    pub kind: String,
    pub copied_unix_ms: u64,
    /// "3 files (12.0 MB)", "a picture (1920 × 1080)".
    pub text: String,
    /// For files: how many and how big.
    pub count: Option<u64>,
    pub bytes: Option<u64>,
}

/// `GET /v1/clipboard` and the `clipboard` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardState {
    /// "Share what I copy" is on here.
    pub sharing: bool,
    /// What this computer copied last (when sharing).
    pub own: Option<ClipboardOffer>,
    /// The latest copy on each paired computer, newest first.
    pub peers: Vec<ClipboardOffer>,
    /// Why the last copy didn't go to a linked paired computer, or didn't come
    /// here, in a plain sentence (0.6.5). Left out when there is nothing to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// `POST /v1/clipboard/{id}/paste` body.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasteRequest {
    /// Save into this folder. Without it, the copy goes onto this computer's
    /// clipboard (paste it with Ctrl+V).
    #[serde(default)]
    pub into: Option<String>,
}

/// `POST /v1/clipboard/{id}/paste` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteResult {
    /// Files written (for a folder paste).
    pub saved: Vec<String>,
    pub text: String,
}

/// "left", "right", "top", "bottom": the edge of this screen that leads there.
pub fn side_word(side: ScreenSide) -> &'static str {
    match side {
        ScreenSide::Left => "left",
        ScreenSide::Right => "right",
        ScreenSide::Above => "top",
        ScreenSide::Below => "bottom",
        ScreenSide::None => "",
    }
}

/// The sentence at the top of the Keyboard & mouse tab.
pub fn input_text(mode: &str, other: Option<&InputPeerRef>, hotkey: &str) -> String {
    match (mode, other) {
        ("off", _) => "Share keyboard and mouse is off on this PC.".into(),
        ("waiting_permission", _) => "Waiting for macOS Accessibility permission.".into(),
        ("capture_error", _) => "The keyboard and mouse listener is unavailable.".into(),
        ("controlling", Some(o)) => format!(
            "This PC's mouse and keyboard are working on {}. Press {hotkey} to bring them back.",
            o.name
        ),
        ("viewing", Some(o)) => format!(
            "This PC's mouse and keyboard are working on {}, shown full screen. Press the same switch hotkey again (or {hotkey}) to come back.",
            o.name
        ),
        ("controlled", Some(o)) => format!(
            "{} is using this PC with its mouse and keyboard. Press {hotkey} to stop it.",
            o.name
        ),
        _ => "Ready. Move the pointer off the edge of the screen towards another PC to use it."
            .into(),
    }
}

/// The small print the window shows under the feature.
pub fn input_limits() -> Vec<String> {
    vec![
        "Windows that run as administrator, the lock screen and sign-in screens can't be controlled from another computer yet.".into(),
        "Ctrl+Alt+Delete is never sent to the other computer.".into(),
        "On a Mac, allow Evani Link in Privacy & Security > Accessibility. Physical keyboard and mouse sharing does not require screen sharing or a Codex grant.".into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_choices_do_not_enable_other_devices_or_other_computers() {
        let a = DeviceId::from_bytes(&[1; 32]);
        let b = DeviceId::from_bytes(&[2; 32]);
        let peers = [a.clone(), b.clone()];
        let mut s = InputSettings::default();
        let mut saved = s.peer(&b);
        saved.allowed = true; // inactive legacy permission
        s.peers.push(saved);
        let change = |device, allowed| InputChoice {
            id: a.clone(),
            device,
            allowed,
        };
        s.choose(&peers, &change(InputDevice::Clipboard, true))
            .unwrap();
        assert!(!s.enabled && !s.peer(&a).allowed && s.sharing_for(&s.peer(&a)).clipboard);
        s.choose(&peers, &change(InputDevice::Keyboard, true))
            .unwrap();
        assert!(s.enabled && !s.peer(&a).allowed && !s.peer(&b).allowed);
        assert_eq!(s.sharing_for(&s.peer(&b)), InputSharing::default());
        s.choose(&peers, &change(InputDevice::Control, true))
            .unwrap();
        s.choose(&peers, &change(InputDevice::Keyboard, false))
            .unwrap();
        assert!(s.enabled && s.peer(&a).allowed && !s.sharing_for(&s.peer(&a)).keyboard);
        s.choose(&peers, &change(InputDevice::Control, false))
            .unwrap();
        assert!(!s.enabled && s.shares_copies());
        let reload: InputSettings =
            serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(reload, s);
        assert!(s.choose(&[], &change(InputDevice::Keyboard, true)).is_err());
        assert_eq!(reload, s);
        s.choose(&peers, &change(InputDevice::KeyboardMouse, true))
            .unwrap();
        assert!(s.enabled && s.peer(&a).allowed && s.sharing_for(&s.peer(&a)).keyboard);
        assert!(!s.peer(&b).allowed && !s.sharing_for(&s.peer(&b)).keyboard);
        s.choose(&peers, &change(InputDevice::KeyboardMouse, false))
            .unwrap();
        assert!(!s.enabled && !s.peer(&a).allowed && s.sharing_for(&s.peer(&a)).clipboard);
    }

    #[test]
    fn existing_active_choices_survive_migration_and_new_pairings_start_off() {
        let a = DeviceId::from_bytes(&[1; 32]);
        let b = DeviceId::from_bytes(&[2; 32]);
        let c = DeviceId::from_bytes(&[3; 32]);
        let mut s = InputSettings {
            enabled: true,
            ..Default::default()
        };
        let mut saved = s.peer(&b);
        saved.allowed = true;
        s.peers.push(saved);
        s.choose(
            &[a.clone(), b.clone()],
            &InputChoice {
                id: a.clone(),
                device: InputDevice::Keyboard,
                allowed: false,
            },
        )
        .unwrap();
        assert_eq!(
            s.sharing_for(&s.peer(&b)),
            InputSharing {
                keyboard: true,
                clipboard: true
            }
        );
        assert!(s.peer(&b).allowed);
        assert_eq!(s.sharing_for(&s.peer(&c)), InputSharing::default());
        assert_eq!(s.sharing_for(&s.peer(&a)), InputSharing::default());
        let bad = InputPatch {
            share: Some(InputChoice {
                id: a,
                device: InputDevice::Clipboard,
                allowed: true,
            }),
            enabled: Some(true),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn settings_default_to_off_and_read_old_files() {
        let s: InputSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, InputSettings::default());
        assert!(!s.enabled && !s.clipboard);
        // The clipboard goes with the shared keyboard and mouse (0.6.5): nothing is
        // shared while that is off, and an old file (no such field) follows it too.
        assert!(s.clipboard_with_input && !s.shares_copies());
        let on: InputSettings =
            serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert!(on.shares_copies());
        let kept_here: InputSettings =
            serde_json::from_str(r#"{"enabled":true,"clipboard_with_input":false}"#).unwrap();
        assert!(!kept_here.shares_copies());
        let only_copies: InputSettings = serde_json::from_str(r#"{"clipboard":true}"#).unwrap();
        assert!(only_copies.shares_copies());
        assert_eq!(s.hotkey, "Ctrl+Alt+Esc");
        let id = DeviceId::from_bytes(&[0xab; 32]);
        let p = s.peer(&id);
        assert_eq!(p.side, ScreenSide::Right);
        assert!(!p.allowed);
    }

    #[test]
    fn last_saved_is_the_latest_save_of_any_pair() {
        let stamp = |version, ms, b| LayoutStamp {
            version,
            saved_unix_ms: ms,
            by: DeviceId::from_bytes(&[b; 32]),
            by_name: format!("pc{b}"),
        };
        let mut s = InputSettings::default();
        for (b, st) in [(1u8, stamp(9, 1_000, 1)), (2, stamp(1, 5_000, 2))] {
            let mut p = s.peer(&DeviceId::from_bytes(&[b; 32]));
            p.saved = Some(st);
            s.peers.push(p);
        }
        // Pair 1 has saved more often, but pair 2 saved last.
        assert_eq!(s.last_saved().unwrap().by_name, "pc2");
        assert_eq!(InputSettings::default().last_saved(), None);
    }

    #[test]
    fn switch_hotkeys_default_to_alt_shift_n_for_the_other_pcs() {
        assert_eq!(default_switch_hotkey(1).as_deref(), Some("Alt+Shift+1"));
        assert_eq!(default_switch_hotkey(9).as_deref(), Some("Alt+Shift+9"));
        assert_eq!(default_switch_hotkey(0), None);
        assert_eq!(default_switch_hotkey(10), None);
        assert_eq!(InputSettings::default().own_switch_hotkey, None);
    }

    #[test]
    fn a_0_5_0_reader_still_reads_the_view_and_view_requests_are_strict() {
        let v = RemoteView {
            id: DeviceId::from_bytes(&[3; 32]),
            name: "Desk".into(),
            monitor: MonitorBox {
                x: -1920,
                y: 0,
                w: 1920,
                h: 1080,
                scale_pct: 100,
            },
            monitor_index: 0,
            remote_monitor: 0,
            remote_monitors: 2,
            by: "hotkey".into(),
            hotkey: "Alt+Shift+1".into(),
            back: "Alt+Shift+1 or Ctrl+Alt+Esc".into(),
            place: "home".into(),
            stream: "/v1/screen/sources/x/stream".into(),
            full: true,
        };
        let json = serde_json::to_value(&v).unwrap();
        let old: InputPeerRef = serde_json::from_value(json).unwrap();
        assert_eq!(old.name, "Desk");
        let id = "ab".repeat(32);
        let r: ViewRequest = serde_json::from_str(&format!(r#"{{"peer":"{id}"}}"#)).unwrap();
        assert_eq!(r.monitor, None);
        assert!(
            serde_json::from_str::<ViewRequest>(&format!(r#"{{"peer":"{id}","x":1}}"#)).is_err()
        );
        assert!(view_stream_query(true).contains("max_fps=30"));
    }

    #[test]
    fn patches_refuse_unknown_fields() {
        assert!(serde_json::from_str::<InputPatch>(r#"{"enabled":true,"x":1}"#).is_err());
        let json = format!(
            r#"{{"peers":[{{"id":"{}","side":"left"}}]}}"#,
            "ab".repeat(32)
        );
        let p: InputPatch = serde_json::from_str(&json).unwrap();
        assert_eq!(p.peers[0].side, Some(ScreenSide::Left));
        assert!(
            InputPatch {
                hotkey: Some(String::new()),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}
