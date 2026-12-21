//! Fetch only a signed release of this app from its fixed GitHub origin.
//! No peer supplies a URL, a filename, an executable, or an install path.
//! A normal Quit or an idle restart triggers an independent verification.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const BUILD: &str = include_str!("../../../APP_VERSION");
const ORIGIN: &str = "https://github.com/snoaper/Evani.Link/releases";
const PLATFORM: &str = if cfg!(windows) {
    "windows-x64"
} else {
    "macos-arm64"
};
const PUBLIC: &str = include_str!("../release-key.hex");
const LIMIT: u64 = 384 * 1024 * 1024;

#[cfg(any(target_os = "macos", test))]
mod recovery;

#[derive(Debug)]
struct Release {
    version: Version,
    len: u64,
    sha: [u8; 32],
}
impl Release {
    fn parse(bytes: &[u8], public: &str) -> Result<Self> {
        ensure!(bytes.len() <= 1024, "Wrong manifest size");
        let s = std::str::from_utf8(bytes)?;
        let (body, signature) = s.rsplit_once('\n').context("Missing signature")?;
        let key = VerifyingKey::from_bytes(
            &hex::decode(public.trim())?
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid key"))?,
        )?;
        key.verify_strict(
            body.as_bytes(),
            &Signature::from_slice(&hex::decode(signature)?)?,
        )
        .map_err(|_| anyhow::anyhow!("Release signature did not verify"))?;
        let parts: Vec<_> = body.split('\n').collect();
        ensure!(
            parts.len() == 5 && parts[0] == "Evani.Link release 1" && parts[2] == PLATFORM,
            "Wrong product or platform"
        );
        let version = Version::parse(parts[1])?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "Only stable updates are supported"
        );
        let len = parts[3].parse::<u64>()?;
        ensure!(len > 0 && len <= LIMIT, "Unexpected archive size");
        let sha = hex::decode(parts[4])?
            .try_into()
            .map_err(|_| anyhow::anyhow!("Invalid digest"))?;
        Ok(Self { version, len, sha })
    }
    fn archive(&self) -> String {
        if cfg!(windows) {
            format!("Evani-Link-Codex-{}-Windows-x64.zip", self.version)
        } else {
            format!("Evani-Link-Codex-{}-macOS-Apple-Silicon.zip", self.version)
        }
    }
    fn verify(&self, path: &Path) -> Result<()> {
        let mut f = fs::File::open(path)?;
        ensure!(f.metadata()?.len() == self.len, "Incomplete download");
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        ensure!(
            hash.finalize()[..] == self.sha,
            "Archive digest did not verify"
        );
        Ok(())
    }
}

fn program(path: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
                .join("System32")
                .join(format!("{path}.exe")),
        );
        cmd.creation_flags(0x08000000);
        cmd
    }
    #[cfg(not(windows))]
    {
        Command::new(Path::new("/usr/bin").join(path))
    }
}

fn get(path: &Path, url: &str, max: u64) -> Result<()> {
    let output = program("curl")
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--location",
            "--max-redirs",
            "4",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "240",
            "--max-filesize",
            &max.to_string(),
            "--output",
        ])
        .arg(path)
        .arg(url)
        .output()?;
    ensure!(
        output.status.success(),
        "Could not download the signed GitHub release"
    );
    ensure!(fs::metadata(path)?.len() <= max, "Oversize response");
    Ok(())
}

fn cache(bin: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    let base =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("No local application folder")?);
    #[cfg(not(windows))]
    let base =
        PathBuf::from(std::env::var_os("HOME").context("No home folder")?).join("Library/Caches");
    let id = hex::encode(Sha256::digest(bin.as_os_str().as_encoded_bytes()));
    Ok(base.join("EvaniLinkUpdates").join(&id[..16]))
}

fn manifest(root: &Path) -> Result<Release> {
    let file = root.join("release.txt");
    ensure!(
        fs::metadata(&file)?.len() <= 1024,
        "Invalid update manifest"
    );
    let bytes = fs::read(file)?;
    #[cfg(all(test, any(windows, target_os = "macos")))]
    if let Some(key) = restart_test::test_public_key() {
        return Release::parse(&bytes, &key);
    }
    Release::parse(&bytes, PUBLIC)
}

fn stage(cache: &Path) -> Result<String> {
    fs::create_dir_all(cache)?;
    let tmp = tempfile::Builder::new()
        .prefix("check-")
        .tempdir_in(cache)?;
    let dir = tmp.path();
    let meta = dir.join("release.txt");
    get(
        &meta,
        &format!("{ORIGIN}/latest/download/evani-link-{PLATFORM}.txt"),
        1024,
    )?;
    let latest = manifest(dir)?;
    let current = Version::parse(BUILD.trim())?;
    if latest.version <= current {
        return Ok(format!("Up to date · {current}"));
    }
    let pending = cache.join("ready");
    if let Ok(existing) = manifest(&pending)
        && existing.version >= latest.version
        && existing.verify(&pending.join("package.zip")).is_ok()
    {
        return Ok(format!("{} is ready to install.", existing.version));
    }
    let zip = dir.join("package.zip");
    get(
        &zip,
        &format!("{ORIGIN}/download/v{}/{}", latest.version, latest.archive()),
        latest.len,
    )?;
    latest.verify(&zip)?;
    ensure!(!cache.join("cancelled").exists(), "Update cancelled");
    if pending.exists() {
        let retired = tempfile::tempdir_in(cache)?;
        swap(&pending, dir, &retired.path().join("old"))?;
    } else {
        fs::rename(dir, pending)?;
    }
    Ok(format!("{} is ready to install.", latest.version))
}

fn apply(cache: &Path, bin: &Path) -> Result<String> {
    let pending = cache.join("ready");
    if !pending.exists() {
        return Ok("No pending update.".into());
    }
    let latest = manifest(&pending)?;
    ensure!(
        latest.version > Version::parse(BUILD.trim())?,
        "Already installed or older"
    );
    let work = tempfile::Builder::new()
        .prefix("install-")
        .tempdir_in(cache)?;
    let zip = work.path().join("package.zip");
    fs::copy(pending.join("package.zip"), &zip)?;
    latest.verify(&zip)?;
    // No archive is extracted before signature, target, version, length and
    // digest have all been verified. Extraction takes place in a fresh folder.
    let unpack = work.path().join("unpacked");
    fs::create_dir(&unpack)?;
    #[cfg(windows)]
    let status = program("tar")
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&unpack)
        .status()?;
    #[cfg(not(windows))]
    let status = program("ditto")
        .args(["-x", "-k"])
        .arg(&zip)
        .arg(&unpack)
        .status()?;
    ensure!(status.success(), "Could not unpack update");
    ensure!(!cache.join("cancelled").exists(), "Update cancelled");
    install(bin, &unpack, &latest.version)?;
    // Keep the old binaries for manual recovery and preserve all user data.
    fs::rename(&pending, work.path().join("consumed"))?;
    Ok(format!(
        "Installed {}. Open Evani Link again.",
        latest.version
    ))
}

// Both paths have to be on the same volume before any change to live files.
fn swap(old: &Path, new: &Path, backup: &Path) -> Result<()> {
    ensure!(
        new.exists() && old.exists() && !backup.try_exists()?,
        "Incomplete update or backup already present"
    );
    fs::rename(old, backup)?;
    if let Err(e) = fs::rename(new, old) {
        fs::rename(backup, old).context("Restore the previous copy from its backup")?;
        return Err(e.into());
    }
    Ok(())
}

#[cfg(windows)]
const WINDOWS_FILES: [&str; 10] = [
    "evani-link-agent.exe",
    "evani-link-tray.exe",
    "evani-link.exe",
    "evani-link-codex.exe",
    "evani-link-firewall.exe",
    "evani-link-camera-setup.exe",
    "evani-link-microphone-setup.exe",
    "evani-link-jobhost.exe",
    "evani-link-updater.exe",
    "licences",
];

#[cfg(windows)]
fn install(bin: &Path, unpack: &Path, version: &Version) -> Result<()> {
    ensure!(
        bin.file_name().is_some_and(|s| s == "bin")
            && bin
                .parent()
                .is_some_and(|p| p.join("plugin.json").is_file()),
        "Use the portable Evani Link package"
    );
    let src = unpack.join("plugins/evani-link/bin");
    let names = WINDOWS_FILES;
    // Keep unrelated files in place. Never replace another install or a Codex
    // cache. A previous app build is kept beside this installation.
    let parent = bin.parent().context("Missing plugin folder")?;
    let staging = tempfile::Builder::new()
        .prefix("upgrade-")
        .tempdir_in(parent)?;
    let ready = staging.path().join("new");
    fs::create_dir(&ready)?;
    for name in names {
        ensure!(bin.join(name).exists(), "Incomplete portable package");
        copy_tree(&src.join(name), &ready.join(name))?;
    }
    let previous = parent.join(format!("before-{version}"));
    fs::create_dir(&previous)?;
    let mut installed = Vec::new();
    for name in names {
        let result = swap(&bin.join(name), &ready.join(name), &previous.join(name));
        if let Err(e) = result {
            for name in installed.into_iter().rev() {
                swap(&bin.join(name), &previous.join(name), &ready.join(name))?;
            }
            let _ = fs::remove_dir(&previous);
            return Err(e);
        }
        installed.push(name);
    }
    Ok(())
}

#[cfg(windows)]
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_file() {
        fs::copy(from, to)?;
    } else {
        ensure!(meta.is_dir(), "Unexpected package entry");
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let item = entry?;
            copy_tree(&item.path(), &to.join(item.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn install(bin: &Path, unpack: &Path, version: &Version) -> Result<()> {
    let app = bin
        .parent()
        .and_then(Path::parent)
        .context("Run the installed app")?;
    ensure!(
        app.ends_with("Evani.Link.app") && bin.ends_with("Contents/MacOS"),
        "Run the installed app"
    );
    let parent = app.parent().context("No Applications folder")?;
    ensure!(
        parent.ends_with("Applications"),
        "Move Evani.Link to Applications first"
    );
    let staging = tempfile::Builder::new()
        .prefix(".evani-upgrade-")
        .tempdir_in(parent)?;
    let candidate = staging.path().join("Evani.Link.app");
    ensure!(
        program("ditto")
            .arg(unpack.join("Evani Link/Evani.Link.app"))
            .arg(&candidate)
            .status()?
            .success(),
        "Could not stage app"
    );
    ensure!(
        program("codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(&candidate)
            .status()?
            .success(),
        "Invalid Mac signature"
    );
    let plist = candidate.join("Contents/Info.plist");
    for (field, expected) in [
        ("CFBundleIdentifier", "app.evani.link".to_string()),
        ("CFBundleVersion", version.to_string()),
    ] {
        let out = program("plutil")
            .args(["-extract", field, "raw", "-o", "-"])
            .arg(&plist)
            .output()?;
        ensure!(
            out.status.success() && String::from_utf8(out.stdout)?.trim() == expected,
            "Unexpected app metadata"
        );
    }
    swap(app, &candidate, &recovery::pending(parent, version))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn install(_: &Path, _: &Path, _: &Version) -> Result<()> {
    bail!("Unsupported platform")
}

/// Never ask the live app to stop on an unverified pending version.
fn pending_version(cache: &Path) -> Result<Option<Version>> {
    let pending = cache.join("ready");
    if cache.join("cancelled").exists() || !pending.exists() {
        return Ok(None);
    }
    let release = manifest(&pending)?;
    ensure!(
        release.version > Version::parse(BUILD.trim())?,
        "Stale update"
    );
    release.verify(&pending.join("package.zip"))?;
    Ok(Some(release.version))
}

fn restart(bin: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new(bin.join("evani-link-tray.exe"))
            .current_dir(bin)
            .creation_flags(0x08000000)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Could not reopen the Link tray")?;
    }
    #[cfg(target_os = "macos")]
    {
        let app = bin.parent().and_then(Path::parent).context("No app")?;
        ensure!(
            app.ends_with("Evani.Link.app") && bin.ends_with("Contents/MacOS"),
            "Wrong app"
        );
        // Absolute path. Launch Services must never select the saved backup.
        ensure!(
            program("open")
                .arg("-g")
                .arg(app)
                .args(["--args", "--updated"])
                .status()?
                .success(),
            "Could not reopen Evani.Link"
        );
    }
    Ok(())
}

/// A pipe handshake lets the tray abandon an update if its last idle or
/// permission check fails. EOF before the commit leaves the app intact.
fn apply_and_restart(cache: &Path, bin: &Path, mut decision: impl Read) -> Result<String> {
    let target = pending_version(cache)?.context("No approved update is pending")?;
    #[cfg(target_os = "macos")]
    {
        let app = bin
            .parent()
            .and_then(Path::parent)
            .context("Missing Mac app")?;
        let parent = app.parent().context("Missing Applications folder")?;
        ensure!(
            app.ends_with("Evani.Link.app")
                && bin.ends_with("Contents/MacOS")
                && parent.ends_with("Applications"),
            "Run Evani.Link from Applications"
        );
        ensure!(
            !recovery::pending(parent, &target).try_exists()?,
            "The previous recovery copy is still present"
        );
        let _test = tempfile::Builder::new()
            .prefix(".evani-write-test-")
            .tempdir_in(parent)?;
    }
    #[cfg(windows)]
    {
        let parent = bin.parent().context("Missing plugin folder")?;
        ensure!(
            bin.ends_with("bin")
                && parent.join("plugin.json").is_file()
                && WINDOWS_FILES.iter().all(|f| bin.join(f).exists()),
            "Incomplete portable package"
        );
        ensure!(
            !parent.join(format!("before-{target}")).try_exists()?,
            "The previous recovery copy is still present"
        );
        let _test = tempfile::tempdir_in(parent)?;
    }
    println!("READY");
    io::stdout().flush()?;
    let mut command = [0; 6];
    decision.read_exact(&mut command)?;
    ensure!(&command == b"APPLY\n", "Restart cancelled");
    std::thread::sleep(Duration::from_secs(4));
    // Even a cancellation or a failed swap must leave the user with Link running.
    let result = if cache.join("cancelled").exists() {
        Err(anyhow::anyhow!("Update cancelled"))
    } else {
        apply(cache, bin)
    };
    if result.is_err() {
        // A locked file must not cause an endless restart loop on launch.
        let _ = fs::write(cache.join("failed-version"), target.to_string());
    }
    restart(bin)?;
    result?;
    Ok(format!("Installed {target}. Link reopened."))
}

fn run() -> Result<String> {
    let exe = std::env::current_exe()?;
    let bin = exe.parent().context("No program folder")?;
    let cache = cache(bin)?;
    let action = std::env::args().nth(1).unwrap_or_default();
    if action == "--verify" {
        let mut args = std::env::args_os().skip(2);
        let path = PathBuf::from(args.next().context("Manifest required")?);
        let r = Release::parse(&fs::read(path)?, PUBLIC)?;
        r.verify(Path::new(&args.next().context("ZIP required")?))?;
        return Ok(format!("Verified {} {}", r.version, PLATFORM));
    }
    if action == "--apply" && (!cache.join("ready").exists() || cache.join("cancelled").exists()) {
        return Ok("No pending update.".into());
    }
    fs::create_dir_all(&cache)?;
    // A Stop during a slow download must win, including an immediate Quit.
    if action == "--cancel" {
        fs::write(cache.join("cancelled"), b"1")?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join("update.lock"))?;
    if let Err(e) = lock.try_lock() {
        if action == "--cancel" {
            return Ok("Automatic updates are off.".into());
        }
        return Err(anyhow::anyhow!(e).context("Another update is in progress"));
    }
    let result = match action.as_str() {
        #[cfg(target_os = "macos")]
        "--finish-recovery" => {
            // Separate from download preferences. Runs only from this
            // installation after the replacement has launched successfully.
            return recovery::finish(bin, &cache, &Version::parse(BUILD.trim())?);
        }
        "--check" => {
            let _ = fs::remove_file(cache.join("failed-version"));
            if cache.join("cancelled").exists() {
                fs::remove_file(cache.join("cancelled"))?;
            }
            stage(&cache)
        }
        "--check-automatic" => {
            ensure!(
                !cache.join("cancelled").exists(),
                "Automatic updates are off"
            );
            stage(&cache).and_then(|message| {
                if let Ok(failed) = fs::read_to_string(cache.join("failed-version"))
                    && let Ok(release) = manifest(&cache.join("ready"))
                    && failed == release.version.to_string() {
                    bail!("Automatic retry paused after an installation error. Check for updates locally to retry.");
                }
                Ok(message)
            })
        }
        "--ready" => {
            return Ok(pending_version(&cache)?
                .map(|v| v.to_string())
                .unwrap_or_default());
        }
        "--apply-restart" => apply_and_restart(&cache, bin, io::stdin()),
        "--apply" => {
            // The tray requests application only after a normal Quit.
            std::thread::sleep(Duration::from_secs(3));
            apply(&cache, bin)
        }
        "--cancel" => {
            let ready = cache.join("ready");
            if ready.exists() {
                let tmp = tempfile::tempdir_in(&cache)?;
                fs::rename(ready, tmp.path().join("cancelled"))?;
            }
            Ok("Automatic updates are off.".into())
        }
        "--status" => return Ok(fs::read_to_string(cache.join("status.txt")).unwrap_or_default()),
        _ => bail!("Use --check, --status, --cancel or --apply"),
    };
    let message = match &result {
        Ok(text) => text.clone(),
        Err(e) => format!("Update stopped. {e}"),
    };
    fs::write(cache.join("status.txt"), message.as_bytes())?;
    result
}

fn main() {
    match run() {
        Ok(message) => {
            let _ = writeln!(io::stdout(), "{message}");
        }
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod restart_test;

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    #[test]
    fn only_a_matching_signed_target_and_intact_archive_pass() {
        let key = SigningKey::from_bytes(&[19u8; 32]);
        let public = hex::encode(key.verifying_key().to_bytes());
        let hash = hex::encode(Sha256::digest(b"abc"));
        let signed = |target: &str, version: &str| {
            let body = format!("Evani.Link release 1\n{version}\n{target}\n3\n{hash}");
            format!(
                "{body}\n{}",
                hex::encode(key.sign(body.as_bytes()).to_bytes())
            )
        };
        let good = signed(PLATFORM, "1.0.0");
        let release = Release::parse(good.as_bytes(), &public).unwrap();
        assert!(Release::parse(good.as_bytes(), PUBLIC).is_err());
        assert!(Release::parse(good.replace("1.0.0", "9.0.0").as_bytes(), &public).is_err());
        assert!(Release::parse(signed("wrong", "1.0.0").as_bytes(), &public).is_err());
        assert!(Release::parse(signed(PLATFORM, "2.0.0-dev").as_bytes(), &public).is_err());
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("zip");
        fs::write(&file, b"abc").unwrap();
        release.verify(&file).unwrap();
        fs::write(&file, b"abd").unwrap();
        assert!(release.verify(&file).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn portable_swap_rolls_back_a_locked_file_and_keeps_unrelated_files() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("live/bin");
        let unpack = temp.path().join("unpack");
        let from = unpack.join("plugins/evani-link/bin");
        fs::create_dir_all(&live).unwrap();
        fs::create_dir_all(&from).unwrap();
        fs::write(live.parent().unwrap().join("plugin.json"), b"{}").unwrap();
        fs::write(live.join("mine"), b"keep").unwrap();
        for name in WINDOWS_FILES {
            if name == "licences" {
                fs::create_dir(live.join(name)).unwrap();
                fs::create_dir(from.join(name)).unwrap();
            } else {
                fs::write(live.join(name), b"old").unwrap();
                fs::write(from.join(name), b"new").unwrap();
            }
        }
        let version = Version::new(1, 2, 3);
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(live.join(WINDOWS_FILES[4]))
            .unwrap();
        assert!(install(&live, &unpack, &version).is_err());
        drop(lock);
        for name in &WINDOWS_FILES[..9] {
            assert_eq!(fs::read(live.join(name)).unwrap(), b"old");
        }
        install(&live, &unpack, &version).unwrap();
        for name in &WINDOWS_FILES[..9] {
            assert_eq!(fs::read(live.join(name)).unwrap(), b"new");
            assert_eq!(
                fs::read(live.parent().unwrap().join("before-1.2.3").join(name)).unwrap(),
                b"old"
            );
        }
        assert_eq!(fs::read(live.join("mine")).unwrap(), b"keep");
    }
    #[test]
    fn refuse_a_missing_candidate_and_keep_the_previous_app() {
        let d = tempfile::tempdir().unwrap();
        let (live, next, backup) = (
            d.path().join("app"),
            d.path().join("new"),
            d.path().join("backup"),
        );
        fs::write(&live, b"original").unwrap();
        assert!(swap(&live, &next, &backup).is_err());
        fs::write(&next, b"replacement").unwrap();
        swap(&live, &next, &backup).unwrap();
        assert_eq!(fs::read(live).unwrap(), b"replacement");
        assert_eq!(fs::read(backup).unwrap(), b"original");
    }
}
