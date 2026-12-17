//! Disk helpers: free space (SPEC 6.4 "Pre-flight"), sizes in plain words (SPEC 8
//! "Out of disk"), permission bits (SPEC 9.3) and the one-step move into place
//! (SPEC 6.4 "Finish").

use std::{
    fs::{File, Metadata},
    io,
    path::{Path, PathBuf},
};

/// Bytes free for this user on the volume that holds `path` (or its nearest
/// existing parent folder). `None` if the system can't tell.
pub fn free_space(path: &Path) -> Option<u64> {
    let mut p: PathBuf = path.to_path_buf();
    loop {
        if p.exists() {
            return free_space_of(&p);
        }
        if !p.pop() {
            return None;
        }
    }
}

#[cfg(windows)]
fn free_space_of(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail: u64 = 0;
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, and
    // `avail` is a valid place for one u64.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut avail), None, None) }.ok()?;
    Some(avail)
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // the field types differ between systems
fn free_space_of(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c` is a NUL-terminated path and `st` is a valid statvfs buffer.
    let rc = unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so it filled the buffer.
    let st = unsafe { st.assume_init() };
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
fn free_space_of(_path: &Path) -> Option<u64> {
    None
}

/// Size of a "kilobyte" in what people see: Windows Explorer counts in 1024s,
/// macOS Finder in 1000s. The sentence describes this computer's disk, so it uses
/// this computer's way.
const K: f64 = if cfg!(target_os = "macos") {
    1000.0
} else {
    1024.0
};

#[derive(Clone, Copy)]
enum Round {
    Up,
    Down,
}

fn format_bytes_rounded(n: u64, round: Round) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if (n as f64) < K {
        return format!("{n} bytes");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= K && unit < UNITS.len() - 1 {
        value /= K;
        unit += 1;
    }
    // Whole units from ten up, tenths below; a tiny margin keeps float noise
    // (6.4999999) from changing the digit.
    let whole = value >= 10.0;
    let scaled = if whole { value } else { value * 10.0 };
    let rounded = match round {
        Round::Up => (scaled - 1e-9).ceil(),
        Round::Down => (scaled + 1e-9).floor(),
    };
    // "6 GB" rather than "6.0 GB".
    if whole || rounded % 10.0 == 0.0 {
        let units = if whole { rounded } else { rounded / 10.0 };
        format!("{units:.0} {}", UNITS[unit])
    } else {
        format!("{:.1} {}", rounded / 10.0, UNITS[unit])
    }
}

/// A size in plain words, rounded up ("needs 14 GB"), so an amount needed is
/// never understated.
pub fn format_bytes_up(n: u64) -> String {
    format_bytes_rounded(n, Round::Up)
}

/// A size in plain words, rounded down ("It has 6 GB"), so an amount available is
/// never overstated.
pub fn format_bytes(n: u64) -> String {
    format_bytes_rounded(n, Round::Down)
}

/// Permission bits to put in a manifest for a file on this computer (SPEC 9.3).
/// Windows has no Unix bits: read-only files say 0o444, others 0o644.
#[cfg(unix)]
pub fn local_mode(meta: &Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

/// Permission bits to put in a manifest for a file on this computer (SPEC 9.3).
/// Windows has no Unix bits: read-only files say 0o444, others 0o644.
#[cfg(not(unix))]
pub fn local_mode(meta: &Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    }
}

/// Applies permission bits from a manifest (SPEC 9.3: applied on the Mac, ignored on
/// Windows). Only the read, write and run bits are applied, never set-user-ID and
/// the like, and the owner can always read the file.
#[cfg(unix)]
pub fn apply_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode((mode & 0o777) | 0o400),
    )
}

/// Applies permission bits from a manifest (SPEC 9.3: ignored on Windows).
#[cfg(not(unix))]
pub fn apply_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Moves a checked file into place in one step (SPEC 6.4 "Finish"), replacing an
/// older file of the same name. If `from` and `to` are on different volumes, the
/// file is copied next to `to` first and then renamed, so `to` still appears whole
/// in one step.
pub fn move_into_place(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    remove_old(to)?;
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(first) => {
            // Across volumes: copy beside the target, then rename there.
            let name = to
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let beside = to.with_file_name(format!(".{name}.evani-partial"));
            if std::fs::copy(from, &beside).is_err() {
                let _ = std::fs::remove_file(&beside);
                return Err(first);
            }
            File::open(&beside)?.sync_all().ok();
            if let Err(e) = std::fs::rename(&beside, to) {
                let _ = std::fs::remove_file(&beside);
                return Err(e);
            }
            let _ = std::fs::remove_file(from);
            Ok(())
        }
    }
}

/// Removes an older file at `to` (also a read-only one, which Windows would not
/// let a rename replace). A folder there is left alone and the move then fails.
fn remove_old(to: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(to) {
        Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(to, perms);
            }
            std::fs::remove_file(to)
        }
        _ => Ok(()),
    }
}

/// True when the error means the disk is full.
pub fn is_disk_full(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::StorageFull || e.kind() == io::ErrorKind::QuotaExceeded {
        return true;
    }
    // ERROR_DISK_FULL (112) and ERROR_HANDLE_DISK_FULL (39) on Windows; ENOSPC (28)
    // and EDQUOT on Unix.
    match e.raw_os_error() {
        #[cfg(windows)]
        Some(112) | Some(39) => true,
        #[cfg(unix)]
        Some(code) if code == libc::ENOSPC || code == libc::EDQUOT => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_plainly() {
        let k = K as u64;
        assert_eq!(format_bytes(0), "0 bytes");
        assert_eq!(format_bytes(k - 1), format!("{} bytes", k - 1));
        assert_eq!(format_bytes(14 * k * k * k), "14 GB");
        assert_eq!(format_bytes_up(14 * k * k * k), "14 GB");
        // 13.2 GB: needs rounds up, has rounds down.
        let n = 13 * k * k * k + k * k * k / 5;
        assert_eq!(format_bytes_up(n), "14 GB");
        assert_eq!(format_bytes(n), "13 GB");
        // Under ten: one decimal.
        let n = 6 * k * k * k + k * k * k / 2;
        assert_eq!(format_bytes(n), "6.5 GB");
        assert_eq!(format_bytes(3 * k * k), "3 MB");
        // Needed just above available never reads as the same number.
        let a = 6 * k * k * k + 40 * k * k;
        assert_ne!(format_bytes_up(a + 1), format_bytes(a));
    }

    #[test]
    fn free_space_of_a_missing_path_uses_its_parent() {
        let here = std::env::current_dir().unwrap();
        let missing = here.join("no-such-folder-evani").join("deeper");
        let a = free_space(&here);
        let b = free_space(&missing);
        assert!(a.is_some(), "free space is known on this computer");
        assert!(b.is_some());
    }

    #[test]
    fn disk_full_is_recognised() {
        assert!(is_disk_full(&io::Error::from(io::ErrorKind::StorageFull)));
        assert!(!is_disk_full(&io::Error::from(io::ErrorKind::NotFound)));
        #[cfg(windows)]
        assert!(is_disk_full(&io::Error::from_raw_os_error(112)));
    }
}
