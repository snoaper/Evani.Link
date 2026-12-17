//! Camera sharing in the local API (`/v1/camera`; `link/docs/API.md` section 10, 0.6.4).
//!
//! Both halves are in one answer:
//! - local camera availability, restored grants and the paired computer
//!   using it now, if any.
//! - another PC's camera here: the paired PCs on this network that let this PC use theirs, the
//!   one-time setup of the camera component on this PC, and the virtual camera
//!   ("<PC name> camera") call apps on this PC see.
//!
//! Home network only. Nothing is recorded or saved.

use serde::{Deserialize, Serialize};

use crate::screen::ScreenPeer;

/// Choose a paired source for the local Windows virtual camera without opening it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSelection {
    pub id: crate::DeviceId,
}

/// The one-time setup of the camera component on this PC (needed only to use another PC's
/// camera here; sharing this PC's own camera needs none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraSetup {
    /// Set up, this build's copy, in its protected folder.
    Ready,
    /// Not set up yet: "Set up the camera (needs a one-time OK from Windows)".
    #[default]
    NotSetUp,
    /// An older copy: the one-time step again updates it.
    UpdateNeeded,
    /// The registration or the file isn't safe to use (it points elsewhere, or the user could
    /// change it): never used until the one-time step puts it right.
    Unsafe,
    /// Windows 10 or older, or not Windows.
    Unsupported,
    #[serde(other)]
    Unknown,
}

/// The virtual camera on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualCameraState {
    /// No paired PC on this network lets this PC use its camera.
    #[default]
    None,
    /// "<PC> camera" is in call apps' camera lists, waiting for one to open it.
    Ready,
    /// A call app on this PC has it open and the other PC's pictures come.
    InUse,
    /// A call app has it open but the other PC's camera can't be used right now; `text` says
    /// why (Windows' camera privacy settings there, another app has it, it was switched off,
    /// the link is down). The camera shows the same in big letters instead of a black picture.
    NoPicture,
    /// The one-time setup on this PC comes first.
    NeedsSetup,
    /// It couldn't be added; `text` says why.
    Failed,
    #[serde(other)]
    Unknown,
}

/// The camera call apps on this PC see.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VirtualCamera {
    pub state: VirtualCameraState,
    /// The name call apps show ("Omen camera"), when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The paired PC whose camera it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ScreenPeer>,
    /// Pictures shown since an app opened it (a count only: nothing is kept).
    #[serde(default)]
    pub pictures: u64,
    pub text: String,
}

/// `GET /v1/camera` and `PUT /v1/camera` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraState {
    /// At least one saved camera permission is active and global Stop is off.
    pub sharing: bool,
    /// The paired PC using this PC's camera now (a call app there has it open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_use_by: Option<ScreenPeer>,
    /// This PC's camera in a plain sentence.
    pub text: String,
    /// The paired PCs on this network that let this PC use their camera.
    #[serde(default)]
    pub sources: Vec<ScreenPeer>,
    /// The one-time setup of the camera on this PC.
    #[serde(default)]
    pub setup: CameraSetup,
    #[serde(default)]
    pub setup_text: String,
    /// The camera call apps on this PC see (another PC's).
    #[serde(default)]
    pub virtual_camera: VirtualCamera,
}

impl CameraState {
    /// This PC's half, with its plain sentence; the other half is left empty.
    pub fn new(sharing: bool, in_use_by: Option<ScreenPeer>) -> CameraState {
        let text = match (sharing, &in_use_by) {
            (false, _) => "Off. Your other PC can't use this PC's camera.".to_string(),
            (true, None) => {
                "On. Your other PC can use this camera in calls on this network. A light and a notice show whenever it does."
                    .to_string()
            }
            (true, Some(p)) => format!("{} is using this camera.", p.name),
        };
        CameraState {
            sharing,
            in_use_by,
            text,
            sources: Vec::new(),
            setup: CameraSetup::default(),
            setup_text: String::new(),
            virtual_camera: VirtualCamera::default(),
        }
    }
}

/// `PUT /v1/camera` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraRequest {
    pub sharing: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DeviceId;

    fn omen() -> ScreenPeer {
        ScreenPeer {
            id: DeviceId::parse(&"a1".repeat(32)).unwrap(),
            name: "Omen".into(),
        }
    }

    #[test]
    fn plain_sentences() {
        assert_eq!(
            CameraState::new(false, None).text,
            "Off. Your other PC can't use this PC's camera."
        );
        assert!(CameraState::new(true, None).text.starts_with("On. "));
        assert_eq!(
            CameraState::new(true, Some(omen())).text,
            "Omen is using this camera."
        );
    }

    #[test]
    fn shapes_round_trip_and_unknown_values_are_tolerated() {
        let mut s = CameraState::new(true, Some(omen()));
        s.sources = vec![omen()];
        s.setup = CameraSetup::Ready;
        s.virtual_camera = VirtualCamera {
            state: VirtualCameraState::InUse,
            name: Some("Omen camera".into()),
            source: Some(omen()),
            pictures: 12,
            text: "x".into(),
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["setup"], "ready");
        assert_eq!(json["virtual_camera"]["state"], "in_use");
        let back: CameraState = serde_json::from_value(json).unwrap();
        assert_eq!(back, s);
        let later: VirtualCameraState = serde_json::from_str("\"something_new\"").unwrap();
        assert_eq!(later, VirtualCameraState::Unknown);
        let bad: Result<CameraRequest, _> = serde_json::from_str(r#"{"sharing":true,"x":1}"#);
        assert!(bad.is_err());
    }
}
