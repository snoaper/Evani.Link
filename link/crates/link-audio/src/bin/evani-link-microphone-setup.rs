//! The microphone helper only accepts a fixed command. There is no driver
//! path argument, download facility, certificate installation or restart.
#[cfg_attr(not(windows), allow(dead_code))]
fn main() {
    if std::env::args_os()
        .skip(1)
        .ne([std::ffi::OsStr::new("install")])
    {
        eprintln!("Use Set up microphone in Evani.Link.");
        std::process::exit(2);
    }
    #[cfg(all(windows, evani_signed_microphone))]
    std::process::exit(install());
    #[cfg(not(all(windows, evani_signed_microphone)))]
    {
        eprintln!("This build does not contain a Microsoft-signed microphone package.");
        std::process::exit(3);
    }
}

#[cfg(all(windows, evani_signed_microphone))]
fn install() -> i32 {
    // Link the native setup library through the library crate.
    if !link_audio::virtual_mic::BUNDLED {
        return 3;
    }
    static INF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/EvaniLinkMicrophone.inf"));
    static CAT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/EvaniLinkMicrophone.cat"));
    static SYS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/EvaniLinkMicrophone.sys"));
    unsafe extern "C" {
        fn evani_bind_microphone(
            inf: *const u8,
            inf_len: usize,
            cat: *const u8,
            cat_len: usize,
            sys: *const u8,
            sys_len: usize,
        ) -> i32;
    }
    // SAFETY: immutable bytes copied synchronously with their exact lengths.
    unsafe {
        evani_bind_microphone(
            INF.as_ptr(),
            INF.len(),
            CAT.as_ptr(),
            CAT.len(),
            SYS.as_ptr(),
            SYS.len(),
        )
    }
}
