//! Where the camera component lives, its one-time registration, and the check that the copy
//! Windows would load is this build's and can't be changed by the user.
//!
//! - It lives in `%ProgramFiles%\Evani.Link\Camera\evani-link-camera.dll`, a folder only
//!   administrators can change (SYSTEM and Administrators full control; Users, Authenticated
//!   Users and Local Service read and run). Never under the user profile: the 2026 Cross Device
//!   Frame Server bug (CVE-2026-66804) came from a component in a user-writable path.
//! - It is registered machine-wide (Windows' Frame Server reads only HKLM), by
//!   [`install`], which runs only in `evani-link-camera-setup install`, started with Windows'
//!   administrator OK on the owner's click. The agent never asks for administrator rights; it only
//!   runs [`check`].
//! - [`check`] is read-only and needs no rights. It says `ready` only when the registration points
//!   at exactly that file, the file is still the one the setup wrote (its SHA-256, recorded by the
//!   setup beside the registration), the component there is this build's component version
//!   ([`crate::COMPONENT_VERSION`]), and neither the file nor its folder can be changed by the user
//!   running it.
//! - The one-time OK is asked again only when the component itself changes (0.6.4): an
//!   Evani.Link or Evani.App update that carries the same component version leaves the setup as
//!   it is, even though the build's own file differs by a byte. A component whose code changed
//!   gets a new version (a test holds the code's fingerprint per version), and then the next
//!   check says `update_needed`.

use serde::Serialize;

/// Windows 11 (build 22000) brought the virtual camera API.
pub const MIN_BUILD: u32 = 22000;

/// What [`check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// Set up, this build's copy, safe: the camera can be made.
    Ready,
    /// Not set up on this PC yet (the one-time step).
    NotSetUp,
    /// Set up, but another component version: the one-time step again updates it.
    UpdateNeeded,
    /// The registration points somewhere else, or the file or its folder can be changed by the
    /// user: never used. The one-time step puts it right.
    Unsafe,
    /// Windows 10 or older: there is no virtual camera API.
    Unsupported,
}

impl SetupState {
    /// A plain sentence for the person.
    pub fn text(self) -> &'static str {
        match self {
            SetupState::Ready => "The camera is set up on this PC.",
            SetupState::NotSetUp => "Set up the camera (needs a one-time OK from Windows).",
            SetupState::UpdateNeeded => {
                "Update the camera (needs a one-time OK from Windows): this PC has another version of it."
            }
            SetupState::Unsafe => {
                "The camera's setup on this PC isn't safe to use. Set it up again (needs a one-time OK from Windows)."
            }
            SetupState::Unsupported => "Using another PC's camera needs Windows 11.",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SetupState::Ready => "ready",
            SetupState::NotSetUp => "not_set_up",
            SetupState::UpdateNeeded => "update_needed",
            SetupState::Unsafe => "unsafe",
            SetupState::Unsupported => "unsupported",
        }
    }
}

/// What [`check`] reads from Windows, gathered first so the verdict is a plain function.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub windows_build: u32,
    /// The registered `InprocServer32` path, if any.
    pub registered: Option<String>,
    /// Where the file must be.
    pub expected_path: String,
    /// The SHA-256 of the file there, if it exists.
    pub file_hash: Option<String>,
    /// The SHA-256 the setup recorded when it wrote the file (beside the registration, in a
    /// key only administrators can change), if any.
    pub recorded_hash: Option<String>,
    /// The component version the setup recorded, if any (setups before 0.6.4 recorded none).
    pub installed_version: Option<u32>,
    /// This build's component version ([`crate::COMPONENT_VERSION`]).
    pub expected_version: u32,
    /// The user running the check can change the file or its folder (or it couldn't be told).
    pub user_can_change: bool,
}

/// Two Windows paths are the same file: case and slashes aside.
pub fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_matches('"').replace('/', "\\").to_lowercase();
    norm(a) == norm(b)
}

/// `path` is inside `root` (both plain absolute Windows paths): no `..`, no `\\?\`, no streams.
pub fn path_under(root: &str, path: &str) -> bool {
    let p = path.replace('/', "\\");
    if p.contains("..") || p.starts_with(r"\\") || p.get(2..).is_some_and(|r| r.contains(':')) {
        return false;
    }
    let mut r = root.replace('/', "\\").to_lowercase();
    if !r.ends_with('\\') {
        r.push('\\');
    }
    p.to_lowercase().starts_with(&r) && p.len() > r.len()
}

/// The verdict on what was read.
pub fn judge(f: &Facts) -> SetupState {
    if f.windows_build < MIN_BUILD {
        return SetupState::Unsupported;
    }
    let Some(reg) = &f.registered else {
        return SetupState::NotSetUp;
    };
    if !same_path(reg, &f.expected_path) {
        return SetupState::Unsafe;
    }
    let Some(hash) = &f.file_hash else {
        return SetupState::NotSetUp;
    };
    if f.user_can_change {
        return SetupState::Unsafe;
    }
    // A setup from before component versions (the camera branch's first build): set up again.
    let (Some(version), Some(recorded)) = (f.installed_version, &f.recorded_hash) else {
        return SetupState::UpdateNeeded;
    };
    // The file isn't the one the setup wrote: never used until it is set up again.
    if !hash.eq_ignore_ascii_case(recorded) {
        return SetupState::Unsafe;
    }
    if version != f.expected_version {
        return SetupState::UpdateNeeded;
    }
    SetupState::Ready
}

/// The folder's own access list: SYSTEM and Administrators full control; Users, Authenticated
/// Users and Local Service (Frame Server) read and run; nothing inherited from above, so it
/// can't be widened by a parent.
pub const FOLDER_SDDL: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;AU)(A;OICI;0x1200a9;;;LS)";

/// The registry key of the component's class (under HKLM).
pub fn clsid_key() -> String {
    format!(r"SOFTWARE\Classes\CLSID\{}", crate::CLSID)
}

#[cfg(windows)]
pub use imp::{check, check_facts, install, program_files, remove};

#[cfg(not(windows))]
pub fn check() -> SetupState {
    SetupState::Unsupported
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::{Context, bail};
    use std::path::{Path, PathBuf};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree},
            Security::{
                ACL, AccessCheck,
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
                    SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
                },
                DACL_SECURITY_INFORMATION, DuplicateToken, GENERIC_MAPPING,
                GROUP_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
                OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PROTECTED_DACL_SECURITY_INFORMATION,
                PSECURITY_DESCRIPTOR, SecurityIdentification, TOKEN_DUPLICATE, TOKEN_ELEVATION,
                TOKEN_QUERY, TokenElevation,
            },
            Storage::FileSystem::{
                DELETE, FILE_ADD_FILE, FILE_ALL_ACCESS, FILE_APPEND_DATA,
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE,
                FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_WRITE_DATA, GetFileAttributesW,
                INVALID_FILE_ATTRIBUTES, MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING,
                MOVEFILE_WRITE_THROUGH, MoveFileExW, WRITE_DAC, WRITE_OWNER,
            },
            System::{
                Registry::{
                    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE,
                    REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
                    RegDeleteTreeW, RegGetValueW, RegSetValueExW,
                },
                Threading::{GetCurrentProcess, OpenProcessToken},
            },
            UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
        },
        core::{HSTRING, PCWSTR, PWSTR},
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// `%ProgramFiles%` (for this 64-bit program: `C:\Program Files`).
    pub fn program_files() -> anyhow::Result<PathBuf> {
        // SAFETY: a plain shell call; the returned string is freed below.
        unsafe {
            let p: PWSTR = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
            let s = p.to_string();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            Ok(PathBuf::from(s?))
        }
    }

    fn dll_path() -> anyhow::Result<PathBuf> {
        Ok(program_files()?
            .join(crate::DLL_FOLDER)
            .join(crate::DLL_NAME))
    }

    fn windows_build() -> u32 {
        let mut buf = [0u16; 32];
        let mut size = (buf.len() * 2) as u32;
        let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
        let name = wide("CurrentBuildNumber");
        // SAFETY: the buffer and its size are ours.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
        };
        if r != ERROR_SUCCESS {
            return 0;
        }
        String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)])
            .trim()
            .parse()
            .unwrap_or(0)
    }

    fn registered_path() -> Option<String> {
        reg_read(&format!(r"{}\InprocServer32", clsid_key()), None)
    }

    /// A text value under HKLM (the 64-bit view), or `None`.
    fn reg_read(subkey: &str, value: Option<&str>) -> Option<String> {
        let key = wide(subkey);
        let name = value.map(wide);
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer and its size are ours; the 64-bit view is read on purpose.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                RRF_RT_REG_SZ | windows::Win32::System::Registry::RRF_SUBKEY_WOW6464KEY,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]);
        Some(s.trim_end_matches('\0').to_string())
    }

    fn sha256_file(p: &Path) -> Option<String> {
        use sha2::Digest;
        let bytes = std::fs::read(p).ok()?;
        Some(
            sha2::Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }

    /// Whether the user running this can get any of `rights` on `path` (by its access list and
    /// owner, as Windows itself would decide). Errors count as "can".
    fn user_may(path: &Path, rights: u32) -> bool {
        let p = HSTRING::from(path.as_os_str());
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: Win32 security calls on our own buffers; every handle and allocation is freed.
        unsafe {
            let r = GetNamedSecurityInfoW(
                &p,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                &mut sd,
            );
            if r != ERROR_SUCCESS {
                return true;
            }
            let mut process = HANDLE::default();
            let mut ident = HANDLE::default();
            let ok = OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut process,
            )
            .is_ok()
                && DuplicateToken(process, SecurityIdentification, &mut ident).is_ok();
            let mut can = true;
            if ok {
                let mapping = GENERIC_MAPPING {
                    GenericRead: FILE_GENERIC_READ.0,
                    GenericWrite: FILE_GENERIC_WRITE.0,
                    GenericExecute: FILE_GENERIC_EXECUTE.0,
                    GenericAll: FILE_ALL_ACCESS.0,
                };
                let mut privs = PRIVILEGE_SET::default();
                let mut privs_len = std::mem::size_of::<PRIVILEGE_SET>() as u32;
                let mut granted = 0u32;
                let mut status = windows::core::BOOL(0);
                // MAXIMUM_ALLOWED: what this user would get.
                if AccessCheck(
                    sd,
                    ident,
                    0x0200_0000,
                    &mapping,
                    Some(&mut privs),
                    &mut privs_len,
                    &mut granted,
                    &mut status,
                )
                .is_ok()
                {
                    can = status.as_bool() && granted & rights != 0;
                }
            }
            if !ident.is_invalid() {
                let _ = CloseHandle(ident);
            }
            if !process.is_invalid() {
                let _ = CloseHandle(process);
            }
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            can
        }
    }

    /// What Windows has now, for [`judge`].
    pub fn check_facts() -> Facts {
        let path = dll_path().ok();
        let file_hash = path.as_deref().and_then(sha256_file);
        let user_can_change = match &path {
            Some(p) if file_hash.is_some() => {
                let file_rights =
                    FILE_WRITE_DATA.0 | FILE_APPEND_DATA.0 | WRITE_DAC.0 | WRITE_OWNER.0 | DELETE.0;
                let dir_rights =
                    FILE_ADD_FILE.0 | FILE_DELETE_CHILD.0 | WRITE_DAC.0 | WRITE_OWNER.0 | DELETE.0;
                user_may(p, file_rights) || p.parent().is_none_or(|d| user_may(d, dir_rights))
            }
            _ => false,
        };
        Facts {
            windows_build: windows_build(),
            registered: registered_path(),
            expected_path: path.map(|p| p.display().to_string()).unwrap_or_default(),
            file_hash,
            recorded_hash: reg_read(&clsid_key(), Some(crate::VALUE_COMPONENT_SHA256)),
            installed_version: reg_read(&clsid_key(), Some(crate::VALUE_COMPONENT_VERSION))
                .and_then(|v| v.trim().parse().ok()),
            expected_version: crate::COMPONENT_VERSION,
            user_can_change,
        }
    }

    /// Read-only, no rights needed.
    pub fn check() -> SetupState {
        judge(&check_facts())
    }

    fn elevated() -> bool {
        // SAFETY: a token query on this process.
        unsafe {
            let mut t = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).is_err() {
                return false;
            }
            let mut e = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = GetTokenInformation(
                t,
                TokenElevation,
                Some(&mut e as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(t);
            ok && e.TokenIsElevated != 0
        }
    }

    fn is_reparse(p: &Path) -> bool {
        let w = HSTRING::from(p.as_os_str());
        // SAFETY: a plain attribute read.
        let a = unsafe { GetFileAttributesW(&w) };
        a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    }

    /// Gives `dir` the folder access list (protected: nothing inherited).
    fn protect(dir: &Path) -> anyhow::Result<()> {
        let sddl = wide(FOLDER_SDDL);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: Win32 security calls on our own buffers; the descriptor is freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
            let mut present = windows::core::BOOL(0);
            let mut defaulted = windows::core::BOOL(0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let got = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted);
            let p = HSTRING::from(dir.as_os_str());
            let r = if got.is_ok() {
                SetNamedSecurityInfoW(
                    &p,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(dacl),
                    None,
                )
            } else {
                windows::Win32::Foundation::ERROR_INVALID_DATA
            };
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            if r != ERROR_SUCCESS {
                bail!("couldn't set the camera folder's access list ({})", r.0);
            }
        }
        Ok(())
    }

    fn reg_set(key: HKEY, name: Option<&str>, value: &str) -> anyhow::Result<()> {
        let v = wide(value);
        let n = name.map(wide);
        // SAFETY: the value bytes are ours and include the final zero.
        let r = unsafe {
            RegSetValueExW(
                key,
                n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                Some(0),
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    v.as_ptr() as *const u8,
                    v.len() * 2,
                )),
            )
        };
        if r != ERROR_SUCCESS {
            bail!("couldn't write the camera's registration ({})", r.0);
        }
        Ok(())
    }

    fn reg_create(path: &str) -> anyhow::Result<HKEY> {
        let p = wide(path);
        let mut key = HKEY::default();
        // SAFETY: the key handle is returned to the caller, who closes it.
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(p.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE | KEY_READ | KEY_WOW64_64KEY,
                None,
                &mut key,
                None,
            )
        };
        if r != ERROR_SUCCESS {
            bail!("couldn't make the camera's registration ({})", r.0);
        }
        Ok(key)
    }

    /// The one-time setup (administrator only): the component into Program Files with its own
    /// access list, then its registration. `dll` is the setup helper's own copy (carried inside
    /// it), so no file from a user-writable folder is ever copied.
    pub fn install(dll: &[u8], expected_sha256: &str) -> anyhow::Result<()> {
        if windows_build() < MIN_BUILD {
            bail!("{}", SetupState::Unsupported.text());
        }
        if !elevated() {
            bail!("The camera setup needs Windows' administrator OK.");
        }
        {
            use sha2::Digest;
            let h: String = sha2::Sha256::digest(dll)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if !h.eq_ignore_ascii_case(expected_sha256) {
                bail!("the camera component inside the setup helper is damaged");
            }
        }
        let pf = program_files()?;
        let parent = pf.join("Evani.Link");
        let dir = pf.join(crate::DLL_FOLDER);
        for d in [&parent, &dir] {
            if is_reparse(d) {
                bail!(
                    "{} is a link to somewhere else; the camera isn't set up there",
                    d.display()
                );
            }
            std::fs::create_dir_all(d).with_context(|| format!("couldn't make {}", d.display()))?;
            protect(d)?;
        }
        let target = dir.join(crate::DLL_NAME);
        let fresh = dir.join(format!("{}.new", crate::DLL_NAME));
        std::fs::write(&fresh, dll).context("couldn't write the camera component")?;
        let (wf, wt) = (
            HSTRING::from(fresh.as_os_str()),
            HSTRING::from(target.as_os_str()),
        );
        // SAFETY: plain file moves inside the folder we just protected.
        unsafe {
            if MoveFileExW(&wf, &wt, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH).is_err() {
                // The old copy is in use (an app has the camera open): move it aside, removed at
                // the next restart, and put the new one in its place.
                let aside = dir.join(format!("{}.old", crate::DLL_NAME));
                let wa = HSTRING::from(aside.as_os_str());
                let _ = MoveFileExW(&wa, PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
                MoveFileExW(&wt, &wa, MOVEFILE_REPLACE_EXISTING)
                    .context("couldn't replace the camera component in use")?;
                let _ = MoveFileExW(&wa, PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
                MoveFileExW(&wf, &wt, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
                    .context("couldn't put the camera component in place")?;
            }
        }
        if !sha256_file(&target).is_some_and(|h| h.eq_ignore_ascii_case(expected_sha256)) {
            bail!("the camera component in Program Files isn't the one written");
        }
        let class = reg_create(&clsid_key())?;
        // The component's own version and the file's hash, beside the registration (only
        // administrators can change them): the agent's check compares the file against them,
        // so an app update with the same component version never asks for this step again.
        let res = reg_set(class, None, "Evani.Link camera")
            .and_then(|_| {
                reg_set(
                    class,
                    Some(crate::VALUE_COMPONENT_VERSION),
                    &crate::COMPONENT_VERSION.to_string(),
                )
            })
            .and_then(|_| {
                reg_set(
                    class,
                    Some(crate::VALUE_COMPONENT_SHA256),
                    &expected_sha256.to_ascii_lowercase(),
                )
            });
        // SAFETY: closing the key we created.
        unsafe {
            let _ = RegCloseKey(class);
        }
        res?;
        let server = reg_create(&format!(r"{}\InprocServer32", clsid_key()))?;
        let res = reg_set(server, None, &target.display().to_string())
            .and_then(|_| reg_set(server, Some("ThreadingModel"), "Both"));
        // SAFETY: closing the key we created.
        unsafe {
            let _ = RegCloseKey(server);
        }
        res
    }

    /// Takes the setup away again (administrator only): the registration, then the file (at the
    /// next restart if an app still has the camera open) and the folders when empty.
    pub fn remove() -> anyhow::Result<()> {
        if !elevated() {
            bail!("Removing the camera setup needs Windows' administrator OK.");
        }
        let k = wide(&clsid_key());
        // SAFETY: deleting our own class key in the 64-bit view.
        let r = unsafe {
            let mut root = HKEY::default();
            let base = wide(r"SOFTWARE\Classes\CLSID");
            let opened = windows::Win32::System::Registry::RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(base.as_ptr()),
                Some(0),
                KEY_READ | KEY_WRITE | KEY_WOW64_64KEY,
                &mut root,
            );
            let r = if opened == ERROR_SUCCESS {
                let name = wide(crate::CLSID);
                let r = RegDeleteTreeW(root, PCWSTR(name.as_ptr()));
                let _ = RegCloseKey(root);
                r
            } else {
                opened
            };
            let _ = k;
            r
        };
        if r != ERROR_SUCCESS && r != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
            bail!("couldn't remove the camera's registration ({})", r.0);
        }
        let pf = program_files()?;
        let dir = pf.join(crate::DLL_FOLDER);
        let target = dir.join(crate::DLL_NAME);
        if target.exists() && std::fs::remove_file(&target).is_err() {
            let w = HSTRING::from(target.as_os_str());
            // SAFETY: schedule the in-use file's removal at the next restart.
            unsafe {
                let _ = MoveFileExW(&w, PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
            }
        }
        let _ = std::fs::remove_dir(&dir);
        let _ = std::fs::remove_dir(pf.join("Evani.Link"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Facts {
        Facts {
            windows_build: 26100,
            registered: Some(r"C:\Program Files\Evani.Link\Camera\evani-link-camera.dll".into()),
            expected_path: r"C:\Program Files\Evani.Link\Camera\evani-link-camera.dll".into(),
            file_hash: Some("ab".repeat(32)),
            recorded_hash: Some("AB".repeat(32)),
            installed_version: Some(crate::COMPONENT_VERSION),
            expected_version: crate::COMPONENT_VERSION,
            user_can_change: false,
        }
    }

    #[test]
    fn only_a_safe_copy_of_this_component_version_is_ready() {
        assert_eq!(judge(&ready()), SetupState::Ready);
        let mut f = ready();
        f.windows_build = 19045;
        assert_eq!(judge(&f), SetupState::Unsupported);
        let mut f = ready();
        f.registered = None;
        assert_eq!(judge(&f), SetupState::NotSetUp);
        let mut f = ready();
        f.file_hash = None;
        assert_eq!(judge(&f), SetupState::NotSetUp);
        // Another component version: the one-time step again.
        let mut f = ready();
        f.installed_version = Some(crate::COMPONENT_VERSION + 1);
        assert_eq!(judge(&f), SetupState::UpdateNeeded);
        let mut f = ready();
        f.expected_version = crate::COMPONENT_VERSION + 1;
        assert_eq!(judge(&f), SetupState::UpdateNeeded);
        // A setup from the first camera build recorded no version or hash.
        let mut f = ready();
        f.installed_version = None;
        assert_eq!(judge(&f), SetupState::UpdateNeeded);
        let mut f = ready();
        f.recorded_hash = None;
        assert_eq!(judge(&f), SetupState::UpdateNeeded);
    }

    /// The point of component versions (0.6.4): a new Evani.Link or Evani.App build whose own
    /// copy of the component differs (another compiler, another build) leaves a set-up PC
    /// `ready`, so Windows' administrator OK is not asked for again on every update.
    #[test]
    fn a_new_app_build_with_the_same_component_version_asks_nothing_again() {
        let f = ready();
        // This build's own file hash is not part of the check at all.
        assert_eq!(judge(&f), SetupState::Ready);
    }

    #[test]
    fn a_file_that_changed_after_setup_is_never_used() {
        let mut f = ready();
        f.file_hash = Some("cd".repeat(32));
        assert_eq!(judge(&f), SetupState::Unsafe);
    }

    #[test]
    fn a_user_writable_or_moved_component_is_never_used() {
        // Registered from the user's own folder (the 2026 Cross Device bug's shape).
        let mut f = ready();
        f.registered = Some(r"C:\Users\ExampleUser\AppData\Local\Evani\evani-link-camera.dll".into());
        assert_eq!(judge(&f), SetupState::Unsafe);
        // In the right place but changeable by the user.
        let mut f = ready();
        f.user_can_change = true;
        assert_eq!(judge(&f), SetupState::Unsafe);
    }

    #[test]
    fn paths() {
        assert!(same_path(
            r"C:\Program Files\A\b.dll",
            r#""c:/program files/a/B.DLL""#
        ));
        assert!(path_under(
            r"C:\Program Files",
            r"C:\Program Files\Evani.Link\Camera\x.dll"
        ));
        assert!(!path_under(
            r"C:\Program Files",
            r"C:\Program Files\..\Users\x.dll"
        ));
        assert!(!path_under(r"C:\Program Files", r"C:\Program Files"));
        assert!(!path_under(
            r"C:\Program Files",
            r"\\?\C:\Program Files\x.dll"
        ));
        assert!(!path_under(
            r"C:\Program Files",
            r"C:\Program Files\x.dll:evil"
        ));
        assert!(!path_under(r"C:\Program Files", r"C:\Program FilesX\x.dll"));
    }

    #[test]
    fn the_folder_access_list_lets_only_administrators_change_it() {
        // Full control (FA) only for SYSTEM and Administrators; everyone else read and run.
        for ace in FOLDER_SDDL.split('(').skip(1) {
            let ace = ace.trim_end_matches(')');
            let parts: Vec<&str> = ace.split(';').collect();
            let (rights, who) = (parts[2], parts[5]);
            if rights == "FA" {
                assert!(who == "SY" || who == "BA", "{ace}");
            } else {
                assert_eq!(rights, "0x1200a9", "{ace}");
            }
        }
        assert!(
            FOLDER_SDDL.starts_with("D:PAI"),
            "protected: nothing inherited"
        );
        assert!(!FOLDER_SDDL.contains(";;;WD)"), "never Everyone");
    }
}
