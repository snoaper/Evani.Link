//! Evani.Link camera sharing, the receiving side: "<PC name> camera", a Windows 11 virtual camera
//! that ordinary call apps see.
//!
//! | Part | What it is |
//! |---|---|
//! | `component/` | the media source Windows' Frame Server loads (C++, adapted from VCamSample, MIT: `component/LICENSE`); built by `build.rs` into `evani-link-camera.dll` |
//! | [`wire`] | the messages on the pipe between the agent and the component (fixed 32-byte headers, checked field by field on both ends) |
//! | [`nv12`] | pictures in the component's one format (1280 x 720 NV12): fitting a decoded picture in, a test pattern |
//! | [`setup`] | where the component lives (Program Files, never the user profile), its registration, and the check that it is this build's copy |
//! | [`pipe`] | the agent's end of the pipe: locked to this user, Local Service and Local System; only a service may connect |
//! | [`host`] | the virtual camera itself (per user, for this session only), made with `MFCreateVirtualCamera` |
//!
//! Rules: nothing is recorded or saved; Windows' own camera privacy switches stay in charge (a
//! refusal is reported, never worked around); the component is set up once by an administrator,
//! through Evani.Link's own setup helper (`evani-link-camera-setup`), never by the agent.

#[cfg(target_os = "macos")]
pub mod macos;
pub mod nv12;
pub mod setup;
pub mod wire;

#[cfg(windows)]
pub mod host;
#[cfg(windows)]
pub mod pipe;

/// The component's class id: `{c3f7f766-d49f-4be1-991b-cbb9c98238d4}` (Evani.Link's own, not
/// VCamSample's). The same value is in `component/dllmain.cpp`.
pub const CLSID: &str = "{c3f7f766-d49f-4be1-991b-cbb9c98238d4}";

/// The component's file name.
pub const DLL_NAME: &str = "evani-link-camera.dll";

/// Its folder under Program Files.
pub const DLL_FOLDER: &str = r"Evani.Link\Camera";

/// The pipe's name starts with this, then 32 lower-case hex digits (a new name each time the
/// virtual camera is made). The component accepts no other name.
pub const PIPE_PREFIX: &str = r"\\.\pipe\EvaniLink.Camera.";

/// The values the agent writes on the virtual camera's own device-interface key
/// (`IMFVirtualCamera::AddRegistryEntry`), read by the component when an app opens it.
pub const VALUE_PIPE: &str = "EvaniLinkPipe";
pub const VALUE_OWNER: &str = "EvaniLinkOwner";

/// The SHA-256 of the component this build made (lower-case hex). Used only by the setup helper
/// to check its own carried copy; the agent's check doesn't compare it (0.6.4).
#[cfg(windows)]
pub const DLL_SHA256: &str = env!("EVANI_VCAM_DLL_SHA256");

/// The camera component's own version (0.6.4). The one-time administrator OK is asked again only
/// when this changes, never because Evani.Link or Evani.App was rebuilt. Raise it whenever the
/// component's code (`component/`) or the pipe's messages ([`wire`]) change, and record the new
/// fingerprint in [`COMPONENT_FINGERPRINT`]; a test fails until both are done.
pub const COMPONENT_VERSION: u32 = 1;

/// SHA-256 over the component's code and the pipe's messages for [`COMPONENT_VERSION`]: the files
/// of `component/` and `src/wire.rs`, sorted by name, each as `name\n` then its text with line
/// endings as `\n`. See the test `the_component_version_moves_with_its_code`.
pub const COMPONENT_FINGERPRINT: &str =
    "1cffef46f7f5dfc11bd73ea524d8ac16d2b196efb1721b5a1aae270e68d04ce9";

/// The registry values the setup writes beside the component's registration (HKLM, only
/// administrators can change them): its version and the SHA-256 of the file it wrote.
pub const VALUE_COMPONENT_VERSION: &str = "EvaniLinkComponentVersion";
pub const VALUE_COMPONENT_SHA256: &str = "EvaniLinkComponentSha256";

/// The pipe name for a 16-byte random value.
pub fn pipe_name(random: [u8; 16]) -> String {
    let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("{PIPE_PREFIX}{hex}")
}

/// The form the component accepts: the prefix and 32 lower-case hex digits.
pub fn pipe_name_valid(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|rest| {
        rest.len() == 32
            && rest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// The camera's name in call apps: "<PC name> camera" (Windows adds "Windows Virtual Camera").
/// Control characters are dropped and it is kept short.
pub fn friendly_name(pc: &str) -> String {
    let clean: String = pc
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect::<String>()
        .trim()
        .to_string();
    if clean.is_empty() {
        "Evani.Link camera".to_string()
    } else {
        format!("{clean} camera")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names_round_trip_and_nothing_else_passes() {
        let n = pipe_name([0xab; 16]);
        assert!(pipe_name_valid(&n), "{n}");
        assert!(!pipe_name_valid(
            r"\\.\pipe\EvaniLink.Camera.ABABABABABABABABABABABABABABABAB"
        ));
        assert!(!pipe_name_valid(r"\\.\pipe\EvaniLink.Camera.abab"));
        assert!(!pipe_name_valid(
            r"\\.\pipe\Other.abababababababababababababababab"
        ));
        assert!(!pipe_name_valid(&format!("{n}0")));
    }

    /// The fingerprint of the component's code and the pipe's messages, as recorded for
    /// [`COMPONENT_VERSION`].
    fn component_fingerprint() -> String {
        use sha2::Digest;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files: Vec<(String, std::path::PathBuf)> =
            std::fs::read_dir(root.join("component"))
                .expect("component folder")
                .map(|e| e.expect("entry").path())
                .filter(|p| p.is_file())
                .map(|p| {
                    (
                        format!("component/{}", p.file_name().unwrap().to_string_lossy()),
                        p,
                    )
                })
                .collect();
        files.push(("src/wire.rs".into(), root.join("src").join("wire.rs")));
        files.sort();
        let mut h = sha2::Sha256::new();
        for (name, path) in files {
            let text = std::fs::read_to_string(&path)
                .expect("component file")
                .replace("\r\n", "\n");
            h.update(name.as_bytes());
            h.update(b"\n");
            h.update(text.as_bytes());
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A changed component (or pipe) without a new component version would leave PCs using the
    /// old one without asking: raise [`COMPONENT_VERSION`] and record the new fingerprint.
    #[test]
    fn the_component_version_moves_with_its_code() {
        let now = component_fingerprint();
        assert_eq!(
            now, COMPONENT_FINGERPRINT,
            "The camera component's code or pipe messages changed. Raise COMPONENT_VERSION (now {COMPONENT_VERSION}) \
             and set COMPONENT_FINGERPRINT to \"{now}\" in link-vcam/src/lib.rs."
        );
    }

    #[test]
    fn friendly_names() {
        assert_eq!(friendly_name("Omen 16"), "Omen 16 camera");
        assert_eq!(friendly_name("  \u{7}Desk\n"), "Desk camera");
        assert_eq!(friendly_name(""), "Evani.Link camera");
        assert!(friendly_name(&"x".repeat(200)).len() <= 48 + 7);
    }
}
