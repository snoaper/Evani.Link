//! This computer's device key and its list of paired computers (SPEC 2.1, 2.2
//! step 6, 2.4 and 2.5), both kept in a per-user settings folder.
//!
//! The folder is `Evani.Link` inside the per-user local settings folder that
//! the `dirs` crate finds:
//!
//! | System  | Folder |
//! |---|---|
//! | Windows | `%LOCALAPPDATA%\Evani.Link` (`C:\Users\<name>\AppData\Local\Evani.Link`) |
//! | macOS   | `~/Library/Application Support/Evani.Link` |
//!
//! On Windows it is the *local* folder, not the roaming one, so a roaming
//! profile never copies the device key to a second computer and gives two
//! computers the same identity. `--config-dir` or `$EVANI_LINK_CONFIG_DIR`
//! point it somewhere else (the tests do that).
//!
//! Files in it:
//! - `device.key`: this computer's secret key, hex. Owner-only on macOS. The
//!   spec keeps it in the OS key store (SPEC 7.2); a file is the spike's stand-in.
//! - `paired-devices.json`: the computers this one accepts. Public keys only,
//!   nothing secret.

use std::{
    path::{Path, PathBuf},
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};

/// Name of the settings folder inside the per-user folder.
pub const APP_DIR: &str = "Evani.Link";
/// This computer's secret key, inside the settings folder.
pub const KEY_FILE: &str = "device.key";
/// The paired list, inside the settings folder.
pub const TRUST_FILE: &str = "paired-devices.json";
/// Overrides the settings folder (used by the tests).
pub const CONFIG_DIR_ENV: &str = "EVANI_LINK_CONFIG_DIR";

/// Version of the paired-list file format.
const FORMAT: u32 = 1;
/// Longest device name kept. Names come from the other computer.
const MAX_NAME: usize = 64;

/// The per-user settings folder, or `None` if the system has no such folder.
pub fn default_config_dir() -> Option<PathBuf> {
    dirs::config_local_dir().map(|d| d.join(APP_DIR))
}

/// Where this computer's key and paired list live: `explicit` (from
/// `--config-dir`), else `$EVANI_LINK_CONFIG_DIR`, else the per-user folder.
pub fn config_dir(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os(CONFIG_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    default_config_dir().context("cannot find this user's settings folder; use --config-dir <DIR>")
}

/// Reads the device key from `path`, or makes one and saves it there (SPEC 2.1:
/// made on the computer at first run; the private half never leaves it).
pub fn load_or_create_key(path: &Path) -> anyhow::Result<SecretKey> {
    if path.exists() {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read the key file {}", path.display()))?;
        return SecretKey::from_str(text.trim())
            .with_context(|| format!("the key file {} is not valid", path.display()));
    }
    let key = SecretKey::generate();
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("cannot create the folder {}", dir.display()))?;
    }
    let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(path, hex + "\n")
        .with_context(|| format!("cannot write the key file {}", path.display()))?;
    restrict_to_owner(path);
    Ok(key)
}

/// The key file is a secret: on macOS (and other Unix) make it readable by its
/// owner only. On Windows a file in the user's own folders is already private.
#[cfg(unix)]
fn restrict_to_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) {}

/// A short form of a key for people to compare: the first 16 hex digits in
/// groups of four, for example `9f2c-1a0b-77de-0311`. Only for showing; every
/// check uses the whole key.
pub fn fingerprint(key: &EndpointId) -> String {
    let hex = key.to_string();
    hex.as_bytes()[..16]
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or("????"))
        .collect::<Vec<_>>()
        .join("-")
}

/// A device name from the other computer, made safe to keep and show: no
/// control characters, at most 64 characters.
pub fn clean_name(name: &str) -> String {
    let kept: String = name.chars().filter(|c| !c.is_control()).collect();
    let short: String = kept.trim().chars().take(MAX_NAME).collect();
    let short = short.trim().to_string();
    if short.is_empty() {
        "unnamed computer".into()
    } else {
        short
    }
}

/// Seconds since 1970-01-01 UTC, now.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `2026-11-15 10:04 UTC` for a time in seconds since 1970-01-01 UTC.
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Days since 1970-01-01 to a calendar date (proleptic Gregorian), counting
    // in 400-year cycles that start on 1 March so the leap day comes last.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3_600,
        (rest % 3_600) / 60
    )
}

/// One paired computer: its pinned key and what it said about itself when the
/// two were paired (SPEC 2.2 step 6). Account details join later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub key: EndpointId,
    pub name: String,
    pub os: String,
    pub arch: String,
    /// When the two were paired, in seconds since 1970-01-01 UTC.
    pub paired_at: u64,
}

impl TrustedDevice {
    /// One line for a list: name, system, short key, date.
    pub fn summary(&self) -> String {
        format!(
            "{} ({} {}), key {}, paired {}",
            self.name,
            self.os,
            self.arch,
            fingerprint(&self.key),
            format_utc(self.paired_at)
        )
    }
}

#[derive(Serialize, Deserialize)]
struct StoredDevice {
    key: String,
    name: String,
    os: String,
    arch: String,
    paired_at: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredList {
    format: u32,
    devices: Vec<StoredDevice>,
}

/// The computers this one is paired with. Only these are ever answered or
/// dialled (SPEC 1.4, 2.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustList {
    devices: Vec<TrustedDevice>,
}

impl TrustList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn devices(&self) -> &[TrustedDevice] {
        &self.devices
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    pub fn len(&self) -> usize {
        self.devices.len()
    }

    pub fn get(&self, key: &EndpointId) -> Option<&TrustedDevice> {
        self.devices.iter().find(|d| d.key == *key)
    }

    pub fn contains(&self, key: &EndpointId) -> bool {
        self.get(key).is_some()
    }

    /// Adds a computer, or refreshes its record if it was paired before.
    pub fn pin(&mut self, device: TrustedDevice) {
        match self.devices.iter_mut().find(|d| d.key == device.key) {
            Some(d) => *d = device,
            None => self.devices.push(device),
        }
    }

    /// The one paired computer that `query` names: its exact name (any case),
    /// or the start of its key (at least 4 hex digits; spaces and dashes are
    /// ignored, so a fingerprint works too).
    pub fn find(&self, query: &str) -> Result<&TrustedDevice, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("Say which computer: its name or the start of its key.".into());
        }
        let by_name: Vec<&TrustedDevice> = self
            .devices
            .iter()
            .filter(|d| d.name.to_lowercase() == q.to_lowercase())
            .collect();
        let hits = if !by_name.is_empty() {
            by_name
        } else {
            let hex: String = q
                .chars()
                .filter(|c| !matches!(c, ' ' | '-'))
                .collect::<String>()
                .to_ascii_lowercase();
            if hex.len() >= 4 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                self.devices
                    .iter()
                    .filter(|d| d.key.to_string().starts_with(&hex))
                    .collect()
            } else {
                Vec::new()
            }
        };
        match hits.as_slice() {
            [one] => Ok(one),
            [] => Err(format!(
                "No paired computer is called \"{q}\" or has a key starting with it. \
                 Run `evani-link devices` to see the list."
            )),
            many => Err(format!(
                "More than one paired computer matches \"{q}\": {}. Use the start of the key \
                 instead.",
                many.iter()
                    .map(|d| format!("{} (key {})", d.name, fingerprint(&d.key)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// Removes the one computer that `query` names (see [`TrustList::find`]).
    pub fn remove(&mut self, query: &str) -> Result<TrustedDevice, String> {
        let key = self.find(query)?.key;
        let at = self
            .devices
            .iter()
            .position(|d| d.key == key)
            .expect("found above");
        Ok(self.devices.remove(at))
    }

    /// Reads the list from `path`. A missing file is an empty list.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        let damaged = |why: String| {
            anyhow::anyhow!(
                "The list of paired computers in {} is damaged ({why}). Remove that file to \
                 start again; you will need to pair the computers again.",
                path.display()
            )
        };
        let stored: StoredList = serde_json::from_str(&text).map_err(|e| damaged(e.to_string()))?;
        if stored.format != FORMAT {
            return Err(damaged(format!(
                "format {} is not known to this version",
                stored.format
            )));
        }
        let mut list = Self::new();
        for d in stored.devices {
            let key = EndpointId::from_str(&d.key)
                .map_err(|_| damaged(format!("{:?} is not a device key", d.key)))?;
            list.pin(TrustedDevice {
                key,
                name: clean_name(&d.name),
                os: d.os,
                arch: d.arch,
                paired_at: d.paired_at,
            });
        }
        Ok(list)
    }

    /// Writes the list to `path`: first to a temporary file next to it, then
    /// renamed over it, so a crash never leaves half a list.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create the folder {}", dir.display()))?;
        }
        let stored = StoredList {
            format: FORMAT,
            devices: self
                .devices
                .iter()
                .map(|d| StoredDevice {
                    key: d.key.to_string(),
                    name: d.name.clone(),
                    os: d.os.clone(),
                    arch: d.arch.clone(),
                    paired_at: d.paired_at,
                })
                .collect(),
        };
        let text = serde_json::to_string_pretty(&stored)? + "\n";
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("cannot replace {}", path.display()))?;
        Ok(())
    }
}

/// Adds `device` to the list saved at `path` (load, pin, save).
pub fn pin_to_file(path: &Path, device: TrustedDevice) -> anyhow::Result<()> {
    let mut list = TrustList::load(path)?;
    list.pin(device);
    list.save(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::var_os("EVANI_LINK_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp"))
            .join("unit-trust")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn device(seed: u8, name: &str) -> TrustedDevice {
        TrustedDevice {
            key: SecretKey::from_bytes(&[seed; 32]).public(),
            name: name.into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            paired_at: 1_700_000_000,
        }
    }

    #[test]
    fn save_load_round_trip_and_missing_file_is_empty() {
        let dir = tmp("round-trip");
        let path = dir.join(TRUST_FILE);
        assert!(TrustList::load(&path).unwrap().is_empty());

        let mut list = TrustList::new();
        list.pin(device(1, "Omen 16"));
        list.pin(device(2, "MacBook"));
        list.save(&path).unwrap();
        let back = TrustList::load(&path).unwrap();
        assert_eq!(back, list);
        assert_eq!(back.len(), 2);
        assert!(back.contains(&device(2, "x").key));
        assert!(!back.contains(&device(3, "x").key));
        assert!(!dir.join("paired-devices.json.tmp").exists());

        // Pairing the same computer again refreshes its record, no duplicate.
        pin_to_file(&path, device(1, "Omen 16 (renamed)")).unwrap();
        let back = TrustList::load(&path).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(
            back.get(&device(1, "x").key).unwrap().name,
            "Omen 16 (renamed)"
        );
    }

    #[test]
    fn damaged_file_gets_a_plain_message() {
        let dir = tmp("damaged");
        let path = dir.join(TRUST_FILE);
        std::fs::write(&path, "{ not json").unwrap();
        let err = TrustList::load(&path).unwrap_err().to_string();
        assert!(
            err.contains("is damaged") && err.contains("pair the computers again"),
            "{err}"
        );
        std::fs::write(
            &path,
            r#"{"format":1,"devices":[{"key":"zz","name":"x","os":"","arch":"","paired_at":0}]}"#,
        )
        .unwrap();
        assert!(TrustList::load(&path).is_err());
    }

    #[test]
    fn find_and_remove_by_name_or_key_start() {
        let mut list = TrustList::new();
        let omen = device(1, "Omen 16");
        let mac = device(2, "MacBook");
        list.pin(omen.clone());
        list.pin(mac.clone());

        assert_eq!(list.find("omen 16").unwrap().key, omen.key);
        assert_eq!(list.find(&fingerprint(&mac.key)).unwrap().key, mac.key);
        assert_eq!(list.find(&mac.key.to_string()[..6]).unwrap().key, mac.key);
        assert!(list.find("abc").unwrap_err().contains("No paired computer"));
        assert!(
            list.find("Laptop")
                .unwrap_err()
                .contains("No paired computer")
        );

        // Two with the same name: refused, the keys are named instead.
        let mut twins = list.clone();
        twins.pin(device(3, "MacBook"));
        let err = twins.find("MacBook").unwrap_err();
        assert!(err.contains("More than one"), "{err}");

        let removed = list.remove("Omen 16").unwrap();
        assert_eq!(removed.key, omen.key);
        assert_eq!(list.len(), 1);
        assert!(!list.contains(&omen.key));
        assert!(list.remove("Omen 16").is_err());
    }

    #[test]
    fn key_file_is_made_once_and_then_reused() {
        let dir = tmp("key");
        let path = dir.join("sub").join(KEY_FILE);
        let a = load_or_create_key(&path).unwrap();
        let b = load_or_create_key(&path).unwrap();
        assert_eq!(a.public(), b.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn names_dates_fingerprints_and_folder() {
        assert_eq!(clean_name("  Omen\n16\u{7}  "), "Omen16");
        assert_eq!(clean_name("\n\t"), "unnamed computer");
        assert_eq!(clean_name(&"x".repeat(100)).len(), 64);
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14 22:13 UTC");
        let key = device(1, "x").key;
        let fp = fingerprint(&key);
        assert_eq!(fp.len(), 19);
        assert_eq!(fp.replace('-', ""), key.to_string()[..16]);
        // The per-user folder ends in Evani.Link; nothing is written by asking.
        if let Some(dir) = default_config_dir() {
            assert!(dir.ends_with(APP_DIR), "{}", dir.display());
        }
        assert_eq!(
            config_dir(Some(Path::new("x"))).unwrap(),
            PathBuf::from("x")
        );
    }
}
