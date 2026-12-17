//! The virtual camera itself: "<PC name> camera", per user and for this session only (it goes
//! when the agent stops or calls [`VirtualCamera::remove`]), backed by the component.
//!
//! Made with `MFCreateVirtualCamera` (Windows 11). The agent writes where its pipe is, and the
//! user it runs as, on the camera's own device-interface key; the component reads them there.

use std::{sync::mpsc, thread::JoinHandle};

use windows::{
    Win32::{
        Media::MediaFoundation::{
            IMFAsyncCallback, MF_VERSION, MFCreateVirtualCamera, MFSTARTUP_FULL, MFShutdown,
            MFStartup, MFVirtualCameraAccess_CurrentUser, MFVirtualCameraLifetime_Session,
            MFVirtualCameraType_SoftwareCameraSource,
        },
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            Registry::REG_SZ,
        },
    },
    core::HSTRING,
};

/// Why the camera couldn't be made, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The component isn't registered on this PC (the one-time setup).
    NotSetUp,
    /// Windows' camera privacy setting on this PC doesn't let apps add a camera.
    PrivacyBlocked,
    /// No virtual camera API (Windows 10).
    Unsupported,
    Failed(String),
}

impl HostError {
    pub fn text(&self) -> String {
        match self {
            HostError::NotSetUp => crate::setup::SetupState::NotSetUp.text().to_string(),
            HostError::PrivacyBlocked => "Windows' camera privacy settings on this PC are blocking the camera. Turn on camera access in Windows Settings › Privacy & security › Camera.".to_string(),
            HostError::Unsupported => crate::setup::SetupState::Unsupported.text().to_string(),
            HostError::Failed(why) => format!("The camera couldn't be added on this PC ({why})."),
        }
    }

    fn from_hr(e: &windows::core::Error) -> HostError {
        match e.code().0 as u32 {
            0x8007_0005 => HostError::PrivacyBlocked,
            0x8004_0154 | 0x8004_0111 => HostError::NotSetUp,
            0x8007_007F | 0x8007_007E => HostError::Unsupported,
            _ => HostError::Failed(format!("{:#010x}", e.code().0 as u32)),
        }
    }
}

/// The camera, for as long as this lives.
pub struct VirtualCamera {
    done: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(|u| u.to_le_bytes())
        .collect()
}

impl VirtualCamera {
    /// Makes the camera and starts it. `pipe` must be a valid pipe name ([`crate::pipe_name_valid`]).
    pub fn create(friendly: &str, pipe: &str, owner_sid: &str) -> Result<VirtualCamera, HostError> {
        if !crate::pipe_name_valid(pipe) {
            return Err(HostError::Failed("bad pipe name".into()));
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), HostError>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (friendly, pipe, owner) = (
            friendly.to_string(),
            pipe.to_string(),
            owner_sid.to_string(),
        );
        let thread = std::thread::Builder::new()
            .name("evani-vcam".into())
            .spawn(move || {
                // SAFETY: COM and Media Foundation on this thread only; every start is matched
                // by its end below.
                unsafe {
                    let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                    let mf = MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok();
                    let made = (|| -> windows::core::Result<_> {
                        let cam = MFCreateVirtualCamera(
                            MFVirtualCameraType_SoftwareCameraSource,
                            MFVirtualCameraLifetime_Session,
                            MFVirtualCameraAccess_CurrentUser,
                            &HSTRING::from(friendly.as_str()),
                            &HSTRING::from(crate::CLSID),
                            None,
                        )?;
                        cam.AddRegistryEntry(
                            &HSTRING::from(crate::VALUE_PIPE),
                            &HSTRING::new(),
                            REG_SZ.0,
                            &utf16_bytes(&pipe),
                        )?;
                        cam.AddRegistryEntry(
                            &HSTRING::from(crate::VALUE_OWNER),
                            &HSTRING::new(),
                            REG_SZ.0,
                            &utf16_bytes(&owner),
                        )?;
                        cam.Start(None::<&IMFAsyncCallback>)?;
                        Ok(cam)
                    })();
                    match made {
                        Ok(cam) => {
                            let _ = ready_tx.send(Ok(()));
                            let _ = done_rx.recv();
                            let _ = cam.Remove();
                            let _ = cam.Shutdown();
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(HostError::from_hr(&e)));
                        }
                    }
                    if mf {
                        let _ = MFShutdown();
                    }
                    if com {
                        CoUninitialize();
                    }
                }
            })
            .map_err(|e| HostError::Failed(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(VirtualCamera {
                done: Some(done_tx),
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(HostError::Failed("the camera thread stopped".into())),
        }
    }

    /// Takes the camera away now (also on drop).
    pub fn remove(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(d) = self.done.take() {
            let _ = d.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_read_plainly() {
        let denied =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005u32 as i32));
        assert_eq!(HostError::from_hr(&denied), HostError::PrivacyBlocked);
        let unreg =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8004_0154u32 as i32));
        assert_eq!(HostError::from_hr(&unreg), HostError::NotSetUp);
        assert!(
            HostError::PrivacyBlocked
                .text()
                .contains("Privacy & security")
        );
    }

    #[test]
    fn a_bad_pipe_name_makes_no_camera() {
        assert!(matches!(
            VirtualCamera::create("PC camera", r"\\.\pipe\x", "S-1-5-21-1"),
            Err(HostError::Failed(_))
        ));
    }

    #[test]
    fn registry_values_are_utf16_with_their_end() {
        assert_eq!(utf16_bytes("ab"), vec![b'a', 0, b'b', 0, 0, 0]);
    }
}
