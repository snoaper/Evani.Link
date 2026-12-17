//! Windows: the per-user named pipe, its security descriptor, the server-process
//! check, and the user-only token file (BUILD-PLAN M4 "Transport", "Token").
//!
//! - Pipe name: `\\.\pipe\evani-link-<16 hex>`, the hex being the first 8 bytes
//!   of SHA-256 over `evani-link/api-pipe/v1\n<user SID>\n<settings folder>`
//!   (absolute, `\` separators, lower case, no trailing `\`). Two settings
//!   folders on one PC give two pipes; two users never share one.
//! - Created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (a name someone else holds
//!   makes the server refuse to start), `PIPE_REJECT_REMOTE_CLIENTS`, and the
//!   security descriptor `O:<SID>D:P(A;;GA;;;<SID>)`: a protected DACL with one
//!   entry, full access for the current user and nobody else.
//! - Clients open the pipe with `SECURITY_IDENTIFICATION` (tokio's default), so
//!   a squatter can't impersonate them, then check the server process with
//!   `GetNamedPipeServerProcessId` before sending a single byte (see
//!   [`crate::ExpectedServer`]).

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE, HLOCAL,
    LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
    SE_OBJECT_TYPE, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_MODE,
};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::{ClientError, ServerError};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win(e: windows::core::Error) -> io::Error {
    io::Error::from(e)
}

/// Turns a SID into its `S-1-5-21-...` text.
fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut s = PWSTR::null();
    // SAFETY: `sid` points at a valid SID owned by the caller; `s` receives a
    // LocalAlloc'd string that is freed below.
    unsafe { ConvertSidToStringSidW(sid, &mut s) }.map_err(win)?;
    // SAFETY: `s` is a valid NUL-terminated wide string from the call above.
    let out = unsafe { s.to_string() }.map_err(|e| io::Error::other(e.to_string()));
    // SAFETY: frees the buffer ConvertSidToStringSidW allocated.
    unsafe { LocalFree(Some(HLOCAL(s.0 as *mut c_void))) };
    out
}

/// The user SID of an access token, as text.
fn token_user_sid(token: HANDLE) -> io::Result<String> {
    let mut len = 0u32;
    // SAFETY: a size query with no buffer; `len` receives the size needed.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements keep the TOKEN_USER suitably aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            len,
            &mut len,
        )
    }
    .map_err(win)?;
    // SAFETY: the call filled `buf` with a TOKEN_USER whose SID points inside `buf`.
    let tu = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    sid_to_string(tu.User.Sid)
}

/// The current user's SID, e.g. `S-1-5-21-...-1001`.
pub fn current_user_sid() -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo-handle of this process; `token` receives a new handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(win)?;
    // SAFETY: `token` is a valid handle we own from here on.
    let owned = unsafe { OwnedHandle::from_raw_handle(token.0) };
    token_user_sid(HANDLE(owned.as_raw_handle()))
}

/// The user SID a process runs as.
pub fn process_user_sid(pid: u32) -> io::Result<String> {
    // SAFETY: plain call; the handle is owned below.
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(win)?;
    // SAFETY: `process` is a valid handle we own from here on.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let mut token = HANDLE::default();
    // SAFETY: `process` is valid; `token` receives a new handle.
    unsafe { OpenProcessToken(HANDLE(process.as_raw_handle()), TOKEN_QUERY, &mut token) }
        .map_err(win)?;
    // SAFETY: `token` is a valid handle we own from here on.
    let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    token_user_sid(HANDLE(token.as_raw_handle()))
}

/// The full path of a process's program file.
pub fn process_image(pid: u32) -> io::Result<PathBuf> {
    // SAFETY: plain call; the handle is owned below.
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(win)?;
    // SAFETY: `process` is a valid handle we own from here on.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let mut buf = vec![0u16; 32_768];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` holds `size` u16s.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .map_err(win)?;
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buf[..size as usize],
    )))
}

/// A security descriptor made from SDDL text, freed on drop.
pub struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is immutable memory owned by this value.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: as above; it is only read after creation.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let w = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        // SAFETY: `w` is NUL-terminated; `sd` receives a LocalAlloc'd descriptor.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(win)?;
        Ok(SecurityDescriptor(sd))
    }

    /// Full access for the current user only, with that user as owner. `rights`
    /// is `GA` (generic all; for the pipe) or `FA` (file all; for files).
    pub fn current_user_only(rights: &str) -> io::Result<Self> {
        let sid = current_user_sid()?;
        Self::from_sddl(&format!("O:{sid}D:P(A;;{rights};;;{sid})"))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }

    fn dacl(&self) -> io::Result<*mut ACL> {
        let mut present = windows::core::BOOL(0);
        let mut defaulted = windows::core::BOOL(0);
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `self.0` is a valid descriptor; the ACL points inside it.
        unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted) }
            .map_err(win)?;
        if !present.as_bool() || acl.is_null() {
            return Err(io::Error::other(
                "the security descriptor has no access list",
            ));
        }
        Ok(acl)
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: frees the descriptor ConvertStringSecurityDescriptor... allocated.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// The normalised settings-folder text that goes into the pipe name.
pub fn normalised_folder(dir: &Path) -> io::Result<String> {
    let abs = std::path::absolute(dir)?;
    let mut s = abs.to_string_lossy().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    Ok(s.to_lowercase())
}

/// The pipe name for a settings folder and the current user.
pub fn pipe_name(settings_dir: &Path) -> io::Result<String> {
    let sid = current_user_sid()?;
    let folder = normalised_folder(settings_dir)?;
    Ok(pipe_name_for(&sid, &folder))
}

/// The pipe name for a SID and a normalised folder (see the module docs).
pub fn pipe_name_for(sid: &str, normalised_folder: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"evani-link/api-pipe/v1\n");
    h.update(sid.as_bytes());
    h.update(b"\n");
    h.update(normalised_folder.as_bytes());
    let digest = h.finalize();
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\evani-link-{hex}")
}

/// The server side: makes pipe instances with the user-only descriptor.
pub struct PipeListener {
    name: String,
    sd: SecurityDescriptor,
    next: NamedPipeServer,
}

impl PipeListener {
    /// Creates the first instance. Fails with [`ServerError::AlreadyInUse`] if
    /// any process already holds this pipe name.
    pub fn bind(name: &str) -> Result<Self, ServerError> {
        let sd =
            SecurityDescriptor::current_user_only("GA").map_err(|e| ServerError::Security {
                detail: e.to_string(),
            })?;
        let first = create_instance(name, &sd, true).map_err(|e| {
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                ServerError::AlreadyInUse {
                    detail: format!("the pipe {name} already exists"),
                }
            } else {
                ServerError::Io {
                    detail: format!("{name}: {e}"),
                }
            }
        })?;
        Ok(PipeListener {
            name: name.to_string(),
            sd,
            next: first,
        })
    }

    /// Waits for the next client. The pipe name stays held throughout: the next
    /// instance is created before the connected one is handed out.
    /// If the wait fails (a client came and went at once), that instance is
    /// replaced too, so the next call waits on a fresh one.
    pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        let waited = self.next.connect().await;
        let fresh = loop {
            match create_instance(&self.name, &self.sd, false) {
                Ok(p) => break p,
                Err(e) => {
                    tracing::warn!("cannot create another API pipe instance: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        };
        let connected = std::mem::replace(&mut self.next, fresh);
        waited.map(|()| connected)
    }
}

fn create_instance(
    name: &str,
    sd: &SecurityDescriptor,
    first: bool,
) -> io::Result<NamedPipeServer> {
    let mut sa = sd.attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first)
        .reject_remote_clients(true)
        .access_inbound(true)
        .access_outbound(true);
    // SAFETY: `sa` is a valid SECURITY_ATTRIBUTES whose descriptor lives in `sd`,
    // which outlives the call.
    unsafe { opts.create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void) }
}

/// Opens the pipe as a client. Waits up to `busy_wait` while every instance is busy.
pub async fn connect(name: &str, busy_wait: Duration) -> Result<NamedPipeClient, ClientError> {
    let start = Instant::now();
    loop {
        match ClientOptions::new().open(name) {
            Ok(c) => return Ok(c),
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
                return Err(ClientError::NotRunning);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                if start.elapsed() >= busy_wait {
                    return Err(ClientError::Busy);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
                return Err(ClientError::NotOurAgent {
                    detail: "the control channel doesn't let this user in".into(),
                });
            }
            Err(e) => return Err(ClientError::io(e)),
        }
    }
}

/// The process ID of the pipe's server.
pub fn server_pid(client: &NamedPipeClient) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: the client handle is valid for the call.
    unsafe { GetNamedPipeServerProcessId(HANDLE(client.as_raw_handle()), &mut pid) }
        .map_err(win)?;
    Ok(pid)
}

/// Writes `bytes` to a new file that only the current user can open, then moves
/// it to `path` (replacing an older one).
pub fn write_user_only_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let sd = SecurityDescriptor::current_user_only("FA")?;
    let sa = sd.attributes();
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd).map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = path.with_extension(format!(
        "{}.tmp",
        rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let w = wide(&tmp.to_string_lossy());
    // SAFETY: `w` is NUL-terminated; `sa` points at `sd`, alive for the call.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            Some(&sa as *const SECURITY_ATTRIBUTES),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(win)?;
    // SAFETY: `h` is a new, valid file handle; the File owns it from here on.
    let mut f = unsafe { std::fs::File::from_raw_handle(h.0) };
    let res = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = res.and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Sets a file's access list back to "the current user only" (protected, so
/// nothing is inherited from the folder).
pub fn restrict_to_user(path: &Path) -> io::Result<()> {
    let sd = SecurityDescriptor::current_user_only("FA")?;
    let acl = sd.dacl()?;
    let w = wide(&path.to_string_lossy());
    // SAFETY: `w` is NUL-terminated; `acl` points inside `sd`, alive for the call.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(w.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(acl as *const ACL),
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc.0 as i32));
    }
    Ok(())
}

/// One entry of an access list, as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AceInfo {
    /// `true` for "allow", `false` for any other entry type.
    pub allow: bool,
    pub sid: String,
    pub mask: u32,
}

/// An object's owner and access list, as read back with `GetSecurityInfo`
/// (BUILD-PLAN M4 check 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityReport {
    pub owner: String,
    /// The access list doesn't inherit anything from its parent.
    pub protected: bool,
    pub entries: Vec<AceInfo>,
}

impl SecurityReport {
    /// Whether exactly one entry exists and it allows the given SID.
    pub fn only_allows(&self, sid: &str) -> bool {
        self.entries.len() == 1 && self.entries[0].allow && self.entries[0].sid == sid
    }
}

fn report_from(
    owner: PSID,
    dacl: *mut ACL,
    sd: PSECURITY_DESCRIPTOR,
) -> io::Result<SecurityReport> {
    let mut control = 0u16;
    let mut rev = 0u32;
    // SAFETY: `sd` is the valid descriptor returned with `owner` and `dacl`.
    unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut rev) }.map_err(win)?;
    let owner = sid_to_string(owner)?;
    let mut entries = Vec::new();
    if !dacl.is_null() {
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` is valid; `info` is the right size for the class.
        unsafe {
            GetAclInformation(
                dacl,
                &mut info as *mut _ as *mut c_void,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        }
        .map_err(win)?;
        for i in 0..info.AceCount {
            let mut ace: *mut c_void = std::ptr::null_mut();
            // SAFETY: `i` is below the entry count.
            unsafe { GetAce(dacl, i, &mut ace) }.map_err(win)?;
            // SAFETY: every entry starts with an ACE_HEADER.
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            // Allow (0) and deny (1) entries share ACCESS_ALLOWED_ACE's layout.
            if header.AceType <= 1 {
                // SAFETY: the layout check above.
                let a = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
                let sid = PSID(&a.SidStart as *const u32 as *mut c_void);
                entries.push(AceInfo {
                    allow: header.AceType == 0,
                    sid: sid_to_string(sid)?,
                    mask: a.Mask,
                });
            } else {
                entries.push(AceInfo {
                    allow: false,
                    sid: format!("(entry type {})", header.AceType),
                    mask: 0,
                });
            }
        }
    }
    Ok(SecurityReport {
        owner,
        protected: control & SE_DACL_PROTECTED.0 != 0,
        entries,
    })
}

fn security_of_handle(handle: HANDLE, kind: SE_OBJECT_TYPE) -> io::Result<SecurityReport> {
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle; out-pointers receive data inside `sd`, freed below.
    let rc = unsafe {
        GetSecurityInfo(
            handle,
            kind,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner as *mut PSID),
            None,
            Some(&mut dacl as *mut *mut ACL),
            None,
            Some(&mut sd as *mut PSECURITY_DESCRIPTOR),
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc.0 as i32));
    }
    let out = report_from(owner, dacl, sd);
    // SAFETY: frees the descriptor GetSecurityInfo allocated.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    out
}

/// Reads back the security of the pipe through a connected client handle.
pub fn pipe_security(client: &NamedPipeClient) -> io::Result<SecurityReport> {
    security_of_handle(HANDLE(client.as_raw_handle()), SE_KERNEL_OBJECT)
}

/// Reads back the security of a file.
pub fn file_security(path: &Path) -> io::Result<SecurityReport> {
    let w = wide(&path.to_string_lossy());
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `w` is NUL-terminated; out-pointers receive data inside `sd`.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(w.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner as *mut PSID),
            None,
            Some(&mut dacl as *mut *mut ACL),
            None,
            &mut sd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc.0 as i32));
    }
    let out = report_from(owner, dacl, sd);
    // SAFETY: frees the descriptor GetNamedSecurityInfoW allocated.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names_differ_per_folder_and_user() {
        let a = pipe_name_for("S-1-5-21-1", r"c:\users\a\appdata\local\evani.link");
        let b = pipe_name_for("S-1-5-21-1", r"c:\temp\second");
        let c = pipe_name_for("S-1-5-21-2", r"c:\users\a\appdata\local\evani.link");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with(r"\\.\pipe\evani-link-"));
        assert_eq!(a.len(), r"\\.\pipe\evani-link-".len() + 16);
    }

    #[test]
    fn folder_text_ignores_case_slashes_and_trailing_separator() {
        let a = normalised_folder(Path::new("C:/Temp/Evani.Link/")).unwrap();
        let b = normalised_folder(Path::new(r"c:\temp\evani.link")).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn current_user_sid_reads() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert_eq!(process_user_sid(std::process::id()).unwrap(), sid);
        let img = process_image(std::process::id()).unwrap();
        assert!(img.is_absolute(), "{}", img.display());
    }
}
