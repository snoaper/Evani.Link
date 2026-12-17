//! Wi-Fi while this computer's real screen is watched.
//!
//! A wireless adapter looks around for other networks every so often, and while it
//! looks it is off its own channel: the pictures wait for tens to hundreds of
//! milliseconds, which shows as a hitch every minute or so. Windows has a "media
//! streaming mode" for exactly this: the adapter's driver puts those looks off
//! while a program holds the mode.
//!
//! [`Streaming`] asks for it on every wireless adapter that is connected, for as
//! long as at least one watcher gets this computer's real screen (never for a test
//! picture). Windows keeps the mode only while the handle that asked is open, so it
//! ends when the last watcher goes and when this program ends, however it ends.
//! Nothing is written to the computer's settings, and it needs no administrator.
//!
//! `wlanapi.dll` is part of Windows and is loaded from System32 only when first
//! needed; a computer without the wireless service simply has no mode to set. The
//! few declarations below are written from the Windows SDK's `wlanapi.h`
//! (10.0.28000.0), so no feature of the `windows` crate is added.

/// Set to anything to leave the wireless adapters alone (to tell this mode's effect
/// from the rest when looking into a problem).
pub const NO_WIFI_MODE_ENV: &str = "EVANI_LINK_NO_WIFI_STREAMING_MODE";

/// Held while a watcher gets this computer's real screen.
pub struct Streaming(());

impl Streaming {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Streaming {
        imp::begin();
        Streaming(())
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        imp::end();
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn begin() {}
    pub fn end() {}
}

#[cfg(windows)]
mod imp {
    use std::{
        ffi::c_void,
        ptr::null_mut,
        sync::{Mutex, OnceLock},
    };

    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{GUID, s, w};

    /// `WLAN_API_VERSION_2_0`.
    const CLIENT_VERSION: u32 = 2;
    /// `wlan_intf_opcode_media_streaming_mode` (the fourth of `WLAN_INTF_OPCODE`).
    const MEDIA_STREAMING_MODE: u32 = 3;
    /// `wlan_interface_state_connected`.
    const CONNECTED: u32 = 1;
    /// `WLAN_MAX_NAME_LENGTH`.
    const NAME_LENGTH: usize = 256;
    /// More adapters than any computer has: a guard against a list misread.
    const MOST_ADAPTERS: usize = 64;

    /// `WLAN_INTERFACE_INFO`.
    #[repr(C)]
    struct Adapter {
        id: GUID,
        description: [u16; NAME_LENGTH],
        state: u32,
    }

    /// `WLAN_INTERFACE_INFO_LIST`: `count` adapters follow from `first` on.
    #[repr(C)]
    struct AdapterList {
        count: u32,
        index: u32,
        first: [Adapter; 1],
    }

    const _: () = assert!(std::mem::size_of::<Adapter>() == 532);
    const _: () = assert!(std::mem::offset_of!(Adapter, state) == 528);
    const _: () = assert!(std::mem::offset_of!(AdapterList, first) == 8);

    type Handle = *mut c_void;

    struct Api {
        open: unsafe extern "system" fn(u32, *mut c_void, *mut u32, *mut Handle) -> u32,
        close: unsafe extern "system" fn(Handle, *mut c_void) -> u32,
        list: unsafe extern "system" fn(Handle, *mut c_void, *mut *mut AdapterList) -> u32,
        set: unsafe extern "system" fn(
            Handle,
            *const GUID,
            u32,
            u32,
            *const c_void,
            *mut c_void,
        ) -> u32,
        free: unsafe extern "system" fn(*mut c_void),
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: a Windows library loaded from System32 only, and its documented
            // entry points with the signatures of `wlanapi.h`; it is never unloaded.
            unsafe {
                let lib =
                    LoadLibraryExW(w!("wlanapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                Some(Api {
                    open: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(u32, *mut c_void, *mut u32, *mut Handle) -> u32,
                    >(GetProcAddress(lib, s!("WlanOpenHandle"))?),
                    close: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(Handle, *mut c_void) -> u32,
                    >(GetProcAddress(lib, s!("WlanCloseHandle"))?),
                    list: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(
                            Handle,
                            *mut c_void,
                            *mut *mut AdapterList,
                        ) -> u32,
                    >(GetProcAddress(lib, s!("WlanEnumInterfaces"))?),
                    set: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(
                            Handle,
                            *const GUID,
                            u32,
                            u32,
                            *const c_void,
                            *mut c_void,
                        ) -> u32,
                    >(GetProcAddress(lib, s!("WlanSetInterface"))?),
                    free: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(*mut c_void),
                    >(GetProcAddress(lib, s!("WlanFreeMemory"))?),
                })
            }
        })
        .as_ref()
    }

    /// An open handle to the wireless service (closing it ends every mode it set).
    struct Session(Handle);

    // SAFETY: the handle is only a number for the wireless service, used under the
    // lock below.
    unsafe impl Send for Session {}

    impl Session {
        fn open(api: &Api) -> Option<Session> {
            let (mut version, mut handle) = (0u32, null_mut());
            // SAFETY: both out-pointers are valid for the call.
            let st = unsafe { (api.open)(CLIENT_VERSION, null_mut(), &mut version, &mut handle) };
            if st != 0 || handle.is_null() {
                tracing::debug!("screen: no wireless service to ask ({st})");
                return None;
            }
            Some(Session(handle))
        }

        /// This computer's wireless adapters: (name, connected, ID).
        fn adapters(&self, api: &Api) -> Vec<(String, bool, GUID)> {
            let mut list: *mut AdapterList = null_mut();
            // SAFETY: the service fills `list` with memory that is given back below.
            let st = unsafe { (api.list)(self.0, null_mut(), &mut list) };
            if st != 0 || list.is_null() {
                tracing::debug!("screen: the wireless adapters couldn't be listed ({st})");
                return Vec::new();
            }
            let mut out = Vec::new();
            // SAFETY: `count` entries of the documented layout follow `first`.
            unsafe {
                let count = ((*list).count as usize).min(MOST_ADAPTERS);
                let first = std::ptr::addr_of!((*list).first) as *const Adapter;
                for i in 0..count {
                    let a = &*first.add(i);
                    let end = a
                        .description
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(NAME_LENGTH);
                    out.push((
                        String::from_utf16_lossy(&a.description[..end]),
                        a.state == CONNECTED,
                        a.id,
                    ));
                }
                (api.free)(list as *mut c_void);
            }
            out
        }

        /// Asks for media streaming mode on every connected adapter; how many took it.
        fn ask(&self, api: &Api) -> usize {
            let mut took = 0;
            for (name, connected, id) in self.adapters(api) {
                if !connected {
                    continue;
                }
                let on: i32 = 1;
                // SAFETY: the adapter's ID from the list above and a BOOL of 4 bytes.
                let st = unsafe {
                    (api.set)(
                        self.0,
                        &id,
                        MEDIA_STREAMING_MODE,
                        std::mem::size_of::<i32>() as u32,
                        &on as *const i32 as *const c_void,
                        null_mut(),
                    )
                };
                if st == 0 {
                    took += 1;
                    tracing::info!(
                        "screen: Wi-Fi adapter \"{name}\" stops looking for other networks while this screen is watched"
                    );
                } else {
                    tracing::debug!("screen: Wi-Fi adapter \"{name}\" kept its mode ({st})");
                }
            }
            took
        }

        fn close(self, api: &Api) {
            // SAFETY: the handle this session opened; closing ends the modes it set.
            unsafe { (api.close)(self.0, null_mut()) };
        }
    }

    #[derive(Default)]
    struct State {
        watchers: u32,
        session: Option<Session>,
    }

    fn state() -> std::sync::MutexGuard<'static, State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub fn begin() {
        let mut st = state();
        st.watchers += 1;
        if std::env::var_os(super::NO_WIFI_MODE_ENV).is_some() {
            return;
        }
        let Some(api) = api() else { return };
        // Asked again for every watcher: an adapter that was away and came back has
        // dropped the mode.
        let session = st.session.take().or_else(|| Session::open(api));
        st.session = session.and_then(|s| {
            if s.ask(api) > 0 {
                Some(s)
            } else {
                // No Wi-Fi in use (a cable, or no adapter): nothing to hold.
                s.close(api);
                None
            }
        });
    }

    pub fn end() {
        let mut st = state();
        st.watchers = st.watchers.saturating_sub(1);
        if st.watchers == 0
            && let Some(s) = st.session.take()
            && let Some(api) = api()
        {
            s.close(api);
            tracing::info!("screen: the Wi-Fi adapters look for other networks again");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Read only: lists this computer's wireless adapters and sets nothing.
        #[test]
        #[ignore = "asks this computer's wireless service; run by hand"]
        fn this_computers_wireless_adapters_are_listed() {
            let Some(api) = api() else {
                eprintln!("no wlanapi.dll on this computer");
                return;
            };
            let Some(s) = Session::open(api) else {
                eprintln!("the wireless service didn't open (no wireless adapter?)");
                return;
            };
            let list = s.adapters(api);
            for (name, connected, id) in &list {
                eprintln!("adapter \"{name}\" connected={connected} id={id:?}");
            }
            eprintln!("{} wireless adapter(s)", list.len());
            for (name, _, _) in &list {
                assert!(!name.is_empty() && name.len() < NAME_LENGTH, "{name:?}");
            }
            s.close(api);
        }
    }
}
