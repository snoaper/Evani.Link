//! End-to-end test of the install and relaunch in a disposable application.
//! Only the test binary has the temporary, thread-local verification key.
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use std::cell::OnceCell;

thread_local! {
    static KEY: OnceCell<String> = const { OnceCell::new() };
}
pub(super) fn test_public_key() -> Option<String> {
    KEY.with(|k| k.get().cloned())
}

fn probe(out: &Path) {
    // The test tray only writes a marker relative to its own location.
    let src = out.with_file_name("probe.rs");
    fs::write(
        &src,
        r#"#![cfg_attr(windows, windows_subsystem="windows")]
fn main() {
    let me = std::env::current_exe().unwrap();
    let folder = if cfg!(windows) { me.parent().unwrap() } else { me.ancestors().nth(4).unwrap() };
    std::fs::write(folder.join("reopened.txt"),b"new").unwrap();
}"#,
    )
    .unwrap();
    let mut compiler = Command::new("rustc");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        compiler.creation_flags(0x08000000);
    }
    assert!(
        compiler
            .arg(&src)
            .arg("-o")
            .arg(out)
            .status()
            .unwrap()
            .success()
    );
    fs::remove_file(src).unwrap();
}

#[cfg(windows)]
fn fixture(root: &Path, source: &Path, zip: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let live = root.join("live/plugins/evani-link/bin");
    let new = source.join("plugins/evani-link/bin");
    for bin in [&live, &new] {
        fs::create_dir_all(bin).unwrap();
        fs::write(bin.parent().unwrap().join("plugin.json"), "{}").unwrap();
        for file in WINDOWS_FILES {
            if file == "licences" {
                fs::create_dir(bin.join(file)).unwrap();
                fs::write(bin.join(file).join("test"), "notice").unwrap();
            } else {
                fs::write(bin.join(file), "old").unwrap();
            }
        }
    }
    probe(&new.join("evani-link-tray.exe"));
    assert!(
        program("tar")
            .arg("-a")
            .arg("-cf")
            .arg(zip)
            .arg("-C")
            .arg(source)
            .arg("plugins")
            .status()
            .unwrap()
            .success()
    );
    let saved = live
        .parent()
        .unwrap()
        .join("before-99.0.0/evani-link-tray.exe");
    (live.clone(), live.join("reopened.txt"), saved)
}

#[cfg(target_os = "macos")]
fn fixture(root: &Path, source: &Path, zip: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let apps = root.join("Applications");
    let bin = apps.join("Evani.Link.app/Contents/MacOS");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("evani-link-tray"), "old").unwrap();
    let bundle = source.join("Evani Link/Evani.Link.app");
    fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
    probe(&bundle.join("Contents/MacOS/evani-link-tray"));
    fs::write(
        bundle.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>evani-link-tray</string>
<key>CFBundleIdentifier</key><string>app.evani.link</string>
<key>CFBundleName</key><string>Evani.Link</string>
<key>CFBundleVersion</key><string>99.0.0</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>"#,
    )
    .unwrap();
    assert!(
        program("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&bundle)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        program("ditto")
            .args(["-c", "-k"])
            .arg(source)
            .arg(zip)
            .status()
            .unwrap()
            .success()
    );
    let saved = apps.join(".Evani.Link-before-99.0.0.recovery/Contents/MacOS/evani-link-tray");
    (bin, apps.join("reopened.txt"), saved)
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Run on the disposable Apple silicon runner only"
)]
fn signed_install_waits_for_commit_and_reopens_the_new_copy() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let ready = cache.join("ready");
    fs::create_dir_all(&ready).unwrap();
    let zip = ready.join("package.zip");
    let (bin, marker, backup) = fixture(root.path(), &root.path().join("unpacked"), &zip);
    let bytes = fs::read(&zip).unwrap();
    let sha = hex::encode(Sha256::digest(&bytes));
    let key = SigningKey::from_bytes(&[27; 32]);
    let body = format!(
        "Evani.Link release 1\n99.0.0\n{PLATFORM}\n{}\n{sha}",
        bytes.len()
    );
    let signed = format!(
        "{body}\n{}",
        hex::encode(key.sign(body.as_bytes()).to_bytes())
    );
    fs::write(ready.join("release.txt"), signed).unwrap();
    assert!(
        pending_version(&cache).is_err(),
        "Shipping key accepted a test package"
    );
    KEY.with(|k| k.set(hex::encode(key.verifying_key().as_bytes())).unwrap());
    assert!(apply_and_restart(&cache, &bin, io::empty()).is_err());
    assert!(!marker.exists() && !backup.exists() && ready.exists());
    fs::write(&zip, b"incomplete").unwrap();
    assert!(apply_and_restart(&cache, &bin, &b"APPLY\n"[..]).is_err());
    assert!(!marker.exists() && !backup.exists());
    fs::write(&zip, bytes).unwrap();
    let answer = apply_and_restart(&cache, &bin, &b"APPLY\n"[..]).unwrap();
    assert!(answer.contains("99.0.0"));
    for _ in 0..100 {
        if fs::read(&marker).is_ok_and(|s| s == b"new") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(fs::read(marker).unwrap(), b"new");
    assert_eq!(fs::read(backup).unwrap(), b"old");
    assert!(!ready.exists());
    eprintln!(
        "Verified signed upgrade, interruption, damaged payload rejection, backup and launch of the new tray."
    );
}
