//! macOS indexes an app even when the name starts with a dot. Keep one
//! rollback ZIP, never a growing set of launchable bundles in Applications.
use super::*;

const PREFIX: &str = ".Evani.Link-before-";

pub(super) fn pending(parent: &Path, target: &Version) -> PathBuf {
    parent.join(format!("{PREFIX}{target}.recovery"))
}

fn target(name: &str, current: &Version) -> Option<Version> {
    let name = name.strip_prefix(PREFIX)?;
    let raw = name
        .strip_suffix(".recovery")
        .or_else(|| name.strip_suffix(".app"))?;
    let version = Version::parse(raw).ok()?;
    (version.pre.is_empty()
        && version.build.is_empty()
        && version.to_string() == raw
        && &version <= current)
        .then_some(version)
}

fn candidates(parent: &Path, current: &Version) -> Result<Vec<(Version, PathBuf)>> {
    let mut list = Vec::new();
    for item in fs::read_dir(parent)? {
        let item = item?;
        if let Some(version) = item
            .file_name()
            .to_str()
            .and_then(|name| target(name, current))
            && item.file_type()?.is_dir()
        {
            list.push((version, item.path()));
        }
    }
    list.sort_unstable_by(|a, b| b.cmp(a));
    Ok(list)
}

#[cfg(target_os = "macos")]
fn metadata(app: &Path, key: &str) -> Result<String> {
    let output = program("plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()?;
    ensure!(output.status.success(), "Cannot read recovery app metadata");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

// Packages contain only directories and plain files. Refuse symlinks,
// unexpected top-level items, device files and user additions.
#[cfg(target_os = "macos")]
fn check_tree(path: &Path, depth: u8) -> Result<()> {
    ensure!(
        depth < 32 && fs::symlink_metadata(path)?.is_dir(),
        "Unexpected recovery folder"
    );
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        ensure!(
            depth != 0 || entry.file_name() == "Contents",
            "Unrelated recovery entry"
        );
        let kind = entry.file_type()?;
        if kind.is_dir() {
            check_tree(&entry.path(), depth + 1)?;
        } else {
            ensure!(kind.is_file(), "Unexpected recovery file");
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn identity(app: &Path) -> Result<Version> {
    check_tree(app, 0)?;
    ensure!(
        app.join("Contents/MacOS/evani-link-updater").is_file()
            && app.join("Contents/MacOS/evani-link-agent").is_file()
            && app.join("Contents/MacOS/evani-link-tray").is_file()
            && metadata(app, "CFBundleIdentifier")? == "app.evani.link"
            && metadata(app, "CFBundleExecutable")? == "evani-link-tray"
            && metadata(app, "CFBundlePackageType")? == "APPL",
        "Unexpected recovery app"
    );
    let version = Version::parse(&metadata(app, "CFBundleVersion")?)?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "Unexpected recovery build"
    );
    Ok(version)
}

#[cfg(target_os = "macos")]
fn verified(app: &Path) -> Result<Version> {
    let version = identity(app)?;
    ensure!(
        program("codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(app)
            .output()?
            .status
            .success(),
        "Invalid recovery bundle signature"
    );
    Ok(version)
}

#[cfg(target_os = "macos")]
fn copy(args: &[&str], from: &Path, to: &Path) -> Result<()> {
    ensure!(
        program("ditto")
            .args(args)
            .arg(from)
            .arg(to)
            .output()?
            .status
            .success(),
        "Could not prepare the recovery archive"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn finish(bin: &Path, cache: &Path, current: &Version) -> Result<String> {
    let live = bin.parent().and_then(Path::parent).context("No app")?;
    let parent = live.parent().context("No Applications folder")?;
    ensure!(
        bin.ends_with("Contents/MacOS")
            && live.ends_with("Evani.Link.app")
            && parent.ends_with("Applications"),
        "Run the installed copy"
    );
    let list = candidates(parent, current)?;
    if list.is_empty() {
        return Ok("No previous apps to archive.".into());
    }
    ensure!(
        verified(live)? == *current,
        "The current app could not be verified"
    );
    let archive = cache.join("previous.zip");
    let mut saved = false;
    let mut count = 0;
    for (target, path) in list {
        // The number in the backup name is the build that replaced it.
        // Leave manually copied, newer or unrecognised folders untouched.
        let Ok(old) = identity(&path) else { continue };
        if old >= target {
            continue;
        }
        let work = tempfile::Builder::new()
            .prefix("recovery-")
            .tempdir_in(cache)?;
        let bundle = work.path().join("Evani.Link.app");
        copy(&[], &path, &bundle)?;
        if verified(&bundle).ok().as_ref() != Some(&old) {
            continue;
        }
        // A previous launch may have archived the newest copy and then
        // stopped during cleanup. Never replace it with an older migration.
        if !saved && (target == *current || !archive.try_exists()?) {
            let zip = work.path().join("previous.zip");
            copy(&["-c", "-k", "--keepParent"], &bundle, &zip)?;
            let restore = work.path().join("check");
            copy(&["-x", "-k"], &zip, &restore)?;
            ensure!(
                verified(&restore.join("Evani.Link.app"))? == old,
                "Recovery archive verification failed"
            );
            if archive.try_exists()? {
                ensure!(
                    fs::symlink_metadata(&archive)?.is_file(),
                    "Unexpected recovery destination"
                );
            }
            // A same-volume rename replaces the last ZIP only after the
            // newly created archive has passed extraction and verification.
            fs::rename(zip, &archive)?;
        }
        ensure!(
            fs::symlink_metadata(&archive)?.is_file(),
            "Missing recovery ZIP"
        );
        saved = true;
        // Move the specific entry into a private, same-volume directory
        // before the final signature check. A replacement at the original
        // path can never be removed. Preserve anything we cannot verify.
        let retiring = tempfile::Builder::new()
            .prefix(".evani-retire-")
            .tempdir_in(parent)?;
        let held = retiring.path().join("Evani.Link.app");
        fs::rename(&path, &held)?;
        if verified(&held).ok().as_ref() != Some(&old) {
            let hold = retiring.keep();
            if !path.try_exists()? {
                fs::rename(&held, &path)?;
                fs::remove_dir(hold)?;
            }
            continue;
        }
        retiring.close()?;
        count += 1;
    }
    Ok(format!("Retired {count} previous Link apps."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_own_stable_app_backups_through_the_running_version_are_candidates() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path();
        let current = Version::new(0, 7, 19);
        for name in [
            "Evani.Link.app",
            "Evani.Link 2.app",
            ".Evani.Link-before-0.7.19.app copy",
            ".Evani.Link-before-0.7.20.app",
            ".Evani.Link-before-0.7.19-dev.app",
            ".Evani.Link-before-0.7.19+local.app",
            ".Evani.Link-before-0.7.2.zip",
            ".Evani.Link-before-0.07.11.app",
            "Other.app",
        ] {
            fs::create_dir(parent.join(name)).unwrap();
        }
        for build in 7..19 {
            fs::create_dir(parent.join(format!(".Evani.Link-before-0.7.{build}.app"))).unwrap();
        }
        let backup = pending(parent, &current);
        fs::create_dir(&backup).unwrap();
        fs::write(parent.join(".Evani.Link-before-0.7.3.app"), b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            parent.join("Other.app"),
            parent.join(".Evani.Link-before-0.7.4.app"),
        )
        .unwrap();
        let found = candidates(parent, &current).unwrap();
        assert_eq!(found.len(), 13);
        assert_eq!(found[0], (current, backup));
        assert_eq!(found[1].0, Version::new(0, 7, 18));
        assert_eq!(found[12].0, Version::new(0, 7, 7));
    }

    #[cfg(target_os = "macos")]
    fn signed_fixture(app: &Path, version: &str) {
        let bin = app.join("Contents/MacOS");
        fs::create_dir_all(&bin).unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>evani-link-tray</string>
<key>CFBundleIdentifier</key><string>app.evani.link</string>
<key>CFBundleName</key><string>Evani.Link</string>
<key>CFBundleVersion</key><string>{version}</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        let sign = |path: &Path| {
            assert!(
                program("codesign")
                    .args(["--force", "--sign", "-", "--timestamp=none"])
                    .arg(path)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        for name in ["evani-link-tray", "evani-link-agent", "evani-link-updater"] {
            let path = bin.join(name);
            fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            sign(&path);
        }
        sign(app);
        assert_eq!(verified(app).unwrap().to_string(), version);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_migrates_old_apps_to_one_verified_nonlaunchable_backup_after_restart() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("Applications");
        let cache = root.path().join("cache");
        fs::create_dir(&cache).unwrap();
        let live = apps.join("Evani.Link.app");
        let bin = live.join("Contents/MacOS");
        let current = Version::new(0, 7, 19);
        signed_fixture(&live, "0.7.19");
        let manual = apps.join("Evani.Link 2.app");
        let latest = apps.join(".Evani.Link-before-0.7.19.app");
        signed_fixture(&manual, "0.7.18");
        copy(&[], &manual, &latest).unwrap();
        let earlier = apps.join(".Evani.Link-before-0.7.18.app");
        signed_fixture(&earlier, "0.7.17");
        let invalid = apps.join(".Evani.Link-before-0.7.12.app");
        fs::create_dir(&invalid).unwrap();
        fs::write(invalid.join("keep.txt"), "owner file").unwrap();
        let archive = cache.join("previous.zip");
        assert!(finish(&bin, &cache, &Version::new(0, 7, 20)).is_err());
        assert!(latest.exists() && earlier.exists() && !archive.exists());
        finish(&bin, &cache, &current).unwrap();
        assert!(!latest.exists() && !earlier.exists());
        assert!(live.exists() && manual.exists());
        assert_eq!(
            fs::read_to_string(invalid.join("keep.txt")).unwrap(),
            "owner file"
        );
        let check = root.path().join("restored");
        copy(&["-x", "-k"], &archive, &check).unwrap();
        assert_eq!(
            verified(&check.join("Evani.Link.app")).unwrap(),
            Version::new(0, 7, 18)
        );
        let next = Version::new(0, 7, 20);
        let held = pending(&apps, &next);
        fs::rename(&live, &held).unwrap();
        signed_fixture(&live, "0.7.20");
        finish(&bin, &cache, &next).unwrap();
        finish(&bin, &cache, &next).unwrap();
        assert!(live.exists() && !held.exists());
        let again = root.path().join("again");
        copy(&["-x", "-k"], &archive, &again).unwrap();
        assert_eq!(verified(&again.join("Evani.Link.app")).unwrap(), current);
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
    }
}
