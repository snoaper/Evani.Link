//! `evani-link-camera-setup`: the camera's one-time setup on the PC that uses another PC's
//! camera. Evani.App starts `install` with Windows' administrator OK only when the owner clicks
//! "Set up the camera (needs a one-time OK from Windows)", the same way it starts the firewall
//! helper. The agent never starts it and never asks for administrator rights.
//!
//! ```text
//! evani-link-camera-setup install   copy the component into Program Files and register it (administrator)
//! evani-link-camera-setup remove    take the registration and the file away (administrator)
//! evani-link-camera-setup check     read-only: prints {"state":"ready"|...,"text":"..."}
//! ```
//!
//! The component it installs is carried inside this program (built with it), so nothing is
//! copied from a folder the user can write to. Exit code 0 on success, 1 on failure, 2 for a
//! wrong command.

fn usage() -> ! {
    eprintln!("Usage: evani-link-camera-setup install|remove|check");
    std::process::exit(2)
}

#[cfg(windows)]
const DLL: &[u8] = include_bytes!(env!("EVANI_VCAM_DLL"));

fn main() {
    let what = std::env::args().nth(1).unwrap_or_else(|| usage());
    match what.as_str() {
        "check" => {
            let s = link_vcam::setup::check();
            println!(
                "{}",
                serde_json::json!({ "state": s.name(), "text": s.text() })
            );
        }
        #[cfg(windows)]
        "install" => match link_vcam::setup::install(DLL, link_vcam::DLL_SHA256) {
            Ok(()) => println!("The camera is set up on this PC."),
            Err(e) => {
                eprintln!("The camera couldn't be set up: {e:#}");
                std::process::exit(1)
            }
        },
        #[cfg(windows)]
        "remove" => match link_vcam::setup::remove() {
            Ok(()) => println!("The camera setup was removed from this PC."),
            Err(e) => {
                eprintln!("The camera setup couldn't be removed: {e:#}");
                std::process::exit(1)
            }
        },
        _ => usage(),
    }
}
