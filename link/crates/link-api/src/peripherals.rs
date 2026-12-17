//! "Allow peripherals" in the local API (`/v1/peripherals`; `link/docs/API.md` section 11,
//! 0.6.4): one switch per paired PC that lets it use this PC's keyboard and mouse, screen,
//! camera and microphone together.
//!
//! The agent remembers it (`peripherals.json`), so it holds from the agent's start, before any
//! app runs. Evani.App keeps the two PCs' switches the same (its app channel
//! `evani.peripherals`); the agent decides only for this PC's own devices. Streams still start
//! only when someone views or uses them. The camera and microphone are lent on the home network
//! only.

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::types::DeviceId;

/// How one paired PC's link stands for "Allow peripherals".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeripheralsLink {
    /// Linked on the home network with the same version: everything allowed works.
    Ready,
    /// The PCs run different Evani.Link versions: nothing new is lent to it, and `text` says
    /// which PC needs the update.
    UpdateNeeded,
    /// Linked over the internet or a relay: the camera and microphone stay off; keyboard and
    /// mouse and screen follow their own internet rules.
    NotHomeNetwork,
    /// Not linked right now.
    #[default]
    NotLinked,
    #[serde(other)]
    Unknown,
}

/// What one paired PC may use on this PC right now (or this PC can lend at all, in
/// [`PeripheralsState::supports`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Devices {
    pub input: bool,
    pub screen: bool,
    pub camera: bool,
    pub mic: bool,
}

/// A media grant is independent of permission to control a computer or see its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaAccess {
    pub camera: bool,
    pub mic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaDevice {
    Camera,
    Mic,
}

impl MediaAccess {
    pub fn set(&mut self, device: MediaDevice, allowed: bool) {
        match device {
            MediaDevice::Camera => self.camera = allowed,
            MediaDevice::Mic => self.mic = allowed,
        }
    }

    pub fn allows(&self, device: MediaDevice) -> bool {
        match device {
            MediaDevice::Camera => self.camera,
            MediaDevice::Mic => self.mic,
        }
    }
}

/// One local decision for exactly one paired computer and one media device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaRequest {
    pub id: DeviceId,
    pub device: MediaDevice,
    pub allowed: bool,
}

/// One paired PC in `GET /v1/peripherals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeripheralsPeer {
    pub id: DeviceId,
    pub name: String,
    /// That PC may use this PC's keyboard and mouse, screen, camera and microphone.
    pub allowed: bool,
    /// The legacy group switch was explicitly set for this computer. An
    /// independent camera or microphone decision does not change this field.
    pub chosen: bool,
    /// When the switch was last set, in milliseconds since 1970 (0 when never).
    #[serde(default)]
    pub changed_unix_ms: u64,
    pub state: PeripheralsLink,
    /// A plain sentence about this PC.
    pub text: String,
    /// What it may use on this PC right now.
    pub devices: Devices,
    /// Absent on older agents, which offered only the combined switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaAccess>,
}

/// `GET /v1/peripherals` and `PUT /v1/peripherals` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeripheralsState {
    pub peers: Vec<PeripheralsPeer>,
    /// What this PC can lend: `input` false without Evani Premium, `camera` true on macOS and Windows,
    /// `mic` false with no microphone.
    pub supports: Devices,
    /// A plain sentence for the whole.
    pub text: String,
}

/// One change in `PUT /v1/peripherals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeripheralsChange {
    pub id: DeviceId,
    pub allowed: bool,
}

/// `PUT /v1/peripherals` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeripheralsRequest {
    pub peers: Vec<PeripheralsChange>,
}

impl PeripheralsRequest {
    /// At least one PC, at most 64, each once.
    pub fn validate(&self) -> Result<(), ApiError> {
        if self.peers.is_empty() {
            return Err(ApiError::bad_request(
                "Say which paired PC to change (peers is empty).",
            ));
        }
        if self.peers.len() > 64 {
            return Err(ApiError::bad_request("Change at most 64 PCs at once."));
        }
        for (i, p) in self.peers.iter().enumerate() {
            if self.peers[..i].iter().any(|q| q.id == p.id) {
                return Err(ApiError::bad_request(
                    "The same PC is named twice in peers.",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(b: &str) -> DeviceId {
        DeviceId::parse(&b.repeat(32)).unwrap()
    }

    #[test]
    fn shapes_round_trip_and_unknown_values_are_tolerated() {
        let s = PeripheralsState {
            peers: vec![PeripheralsPeer {
                id: id("a1"),
                name: "Omen".into(),
                allowed: true,
                chosen: true,
                changed_unix_ms: 1_763_200_000_000,
                state: PeripheralsLink::UpdateNeeded,
                text: "Omen needs the latest Evani.App for Allow peripherals.".into(),
                devices: Devices::default(),
                media: None,
            }],
            supports: Devices {
                input: true,
                screen: true,
                camera: true,
                mic: false,
            },
            text: "x".into(),
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["peers"][0]["state"], "update_needed");
        assert_eq!(json["supports"]["mic"], false);
        let back: PeripheralsState = serde_json::from_value(json).unwrap();
        assert_eq!(back, s);
        let later: PeripheralsLink = serde_json::from_str("\"something_new\"").unwrap();
        assert_eq!(later, PeripheralsLink::Unknown);
    }

    #[test]
    fn requests_are_checked() {
        let ok: PeripheralsRequest = serde_json::from_str(&format!(
            r#"{{"peers":[{{"id":"{}","allowed":true}}]}}"#,
            "a1".repeat(32)
        ))
        .unwrap();
        assert!(ok.validate().is_ok());
        let empty = PeripheralsRequest { peers: vec![] };
        assert!(empty.validate().is_err());
        let twice = PeripheralsRequest {
            peers: vec![
                PeripheralsChange {
                    id: id("a1"),
                    allowed: true,
                },
                PeripheralsChange {
                    id: id("a1"),
                    allowed: false,
                },
            ],
        };
        assert!(twice.validate().is_err());
        let extra: Result<PeripheralsRequest, _> = serde_json::from_str(&format!(
            r#"{{"peers":[{{"id":"{}","allowed":true,"camera":true}}]}}"#,
            "a1".repeat(32)
        ));
        assert!(extra.is_err(), "no per-device fields: one switch");
    }
}
