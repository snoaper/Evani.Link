//! The Windows sandbox (BUILD-PLAN M7 "Sandbox, Windows"; SPEC 7.1, 9.1).
//!
//! - The job's whole process tree runs in a Job Object: kill on close, a job-wide
//!   memory limit, an active-process limit, a hard CPU rate cap from the
//!   open-to-jobs share, below-normal priority, no breakaway, crashes end the
//!   process instead of showing a dialog, and no access to the clipboard, the
//!   desktop or system settings.
//! - It starts from a copy of this program's token with every privilege removed
//!   (and the Administrators group disabled, if this program was elevated) and the
//!   integrity level lowered to Low (S-1-16-4096). A Low process can write only to
//!   objects labelled Low: the job's writable folders.
//! - It starts suspended with `CREATE_NO_WINDOW`, is put in the Job Object, then
//!   resumed, so no process of the job ever runs outside it.
//! - Only its three standard handles are inherited (an explicit handle list).
//! - The Job Object reports to an I/O completion port: a memory-limit hit, a
//!   process-limit hit and "no process left" arrive as messages.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::iter::repeat_n;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, CREATE_RESTRICTED_TOKEN_FLAGS, CreateRestrictedToken, CreateWellKnownSid,
    DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, GetLengthSid, GetSecurityDescriptorDacl,
    GetSecurityDescriptorSacl, GetTokenInformation, LABEL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel, TokenUser,
    UNPROTECTED_DACL_SECURITY_INFORMATION, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid,
    WinLowLabelSid,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PRIORITY_CLASS,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectAssociateCompletionPortInformation, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, OpenProcessToken, OpenThread,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, SuspendThread, THREAD_SUSPEND_RESUME, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use super::{SpawnError, SpawnRequest, Spawned, TreeSignals};

// Job Object messages (winnt.h).
const MSG_ACTIVE_PROCESS_LIMIT: u32 = 3;
const MSG_ACTIVE_PROCESS_ZERO: u32 = 4;
const MSG_JOB_MEMORY_LIMIT: u32 = 10;
const MSG_PROCESS_MEMORY_LIMIT: u32 = 9;
/// Exit code given to processes the runner ends.
pub const KILLED_EXIT_CODE: u32 = 0xE0A1_0001;
/// Longest command line Windows accepts, in UTF-16 units.
const MAX_COMMAND_LINE: usize = 32_767;
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// A kernel handle closed on drop.
struct Handle(HANDLE);

// SAFETY: a kernel handle is a process-wide number; it may be used and closed from
// any thread.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle is owned by this value and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn os(e: windows::core::Error) -> io::Error {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else {
        io::Error::other(e.message())
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Apply the DACL or the SACL (mandatory label) written in `sddl` to `path`.
fn apply_sddl(path: &Path, sddl: &str, dacl: bool) -> io::Result<()> {
    let text = wide(OsStr::new(sddl));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated SDDL string; `sd` receives a LocalAlloc'ed descriptor
    // that is freed below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(text.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(os)?;
    let result = (|| {
        let mut present = BOOL(0);
        let mut defaulted = BOOL(0);
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `sd` is the valid descriptor made above; `acl` points into it.
        if dacl {
            unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted) }
        } else {
            unsafe { GetSecurityDescriptorSacl(sd, &mut present, &mut acl, &mut defaulted) }
        }
        .map_err(os)?;
        let p = wide(path.as_os_str());
        let (info, d, s) = if dacl {
            (
                DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                Some(acl as *const ACL),
                None,
            )
        } else {
            (LABEL_SECURITY_INFORMATION, None, Some(acl as *const ACL))
        };
        // SAFETY: `p` is a NUL-terminated path; `acl` stays valid while `sd` lives.
        let err = unsafe {
            SetNamedSecurityInfoW(PCWSTR(p.as_ptr()), SE_FILE_OBJECT, info, None, None, d, s)
        };
        if err != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(err.0 as i32));
        }
        Ok(())
    })();
    // SAFETY: frees the descriptor allocated by the conversion above.
    unsafe {
        LocalFree(Some(HLOCAL(sd.0)));
    }
    result
}

/// This program's user, as an SID string (`S-1-5-21-...`).
fn user_sid() -> io::Result<String> {
    static SID: OnceLock<Option<String>> = OnceLock::new();
    SID.get_or_init(|| read_user_sid().ok())
        .clone()
        .ok_or_else(|| io::Error::other("the current user could not be read"))
}

fn read_user_sid() -> io::Result<String> {
    let mut raw = HANDLE(std::ptr::null_mut());
    // SAFETY: opens this process's own token for reading.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) }.map_err(os)?;
    let token = Handle(raw);
    let mut len = 0u32;
    // SAFETY: a size query; it fails with "insufficient buffer" by design.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` holds at least `len` bytes, aligned for TOKEN_USER.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }
    .map_err(os)?;
    // SAFETY: the buffer now starts with a TOKEN_USER whose SID points into it.
    let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
    let mut text = PWSTR::null();
    // SAFETY: `sid` is valid while `buf` lives; `text` is LocalAlloc'ed and freed below.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(os)?;
    // SAFETY: a NUL-terminated string from the call above.
    let s = unsafe { text.to_string() }.map_err(|_| io::Error::other("the user's ID is not text"));
    // SAFETY: frees the string allocated by ConvertSidToStringSidW.
    unsafe {
        LocalFree(Some(HLOCAL(text.0.cast())));
    }
    s
}

/// Make a folder writable for a job started at Low integrity: give this program's
/// user full control of it (the owner may always change a folder's permissions;
/// some folders, e.g. directly under `C:\`, grant only "modify", and changing the
/// label needs more), then label it Low integrity, inherited by everything made
/// inside it (`S:(ML;OICI;NW;;;LW)`). Only folders labelled this way are writable
/// for the job.
pub fn prepare_writable_dir(path: &Path) -> io::Result<()> {
    match user_sid() {
        Ok(sid) => {
            if let Err(e) = apply_sddl(path, &format!("D:(A;OICI;FA;;;{sid})"), true) {
                tracing::debug!(error = %e, folder = %path.display(), "could not add the owner's full control");
            }
        }
        Err(e) => tracing::debug!(error = %e, "could not read the current user"),
    }
    apply_sddl(path, "S:(ML;OICI;NW;;;LW)", false)
}

fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` holds `size` bytes, enough for any SID.
    unsafe { CreateWellKnownSid(kind, None, Some(PSID(buf.as_mut_ptr().cast())), &mut size) }
        .map_err(os)?;
    buf.truncate(size as usize);
    Ok(buf)
}

fn is_elevated(token: HANDLE) -> bool {
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    // SAFETY: `e` is the right size for TokenElevation.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut e as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok.is_ok() && e.TokenIsElevated != 0
}

/// A primary token for the job: this program's token, privileges removed (unless
/// the type needs them), Administrators disabled if elevated, integrity Low.
fn low_token(minimal_privileges: bool) -> io::Result<Handle> {
    let mut raw = HANDLE(std::ptr::null_mut());
    // SAFETY: opens this process's own token with the rights needed below.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut raw,
        )
    }
    .map_err(os)?;
    let own = Handle(raw);

    let mut admins = Vec::new();
    let mut disable = Vec::new();
    if is_elevated(own.0) {
        admins = well_known_sid(WinBuiltinAdministratorsSid)?;
        disable.push(SID_AND_ATTRIBUTES {
            Sid: PSID(admins.as_mut_ptr().cast()),
            Attributes: 0,
        });
    }
    let flags = if minimal_privileges {
        DISABLE_MAX_PRIVILEGE
    } else {
        CREATE_RESTRICTED_TOKEN_FLAGS(0)
    };
    let mut raw = HANDLE(std::ptr::null_mut());
    // SAFETY: `own` is a valid token; `disable` points at SIDs alive in `admins`.
    unsafe {
        CreateRestrictedToken(
            own.0,
            flags,
            (!disable.is_empty()).then_some(&disable[..]),
            None,
            None,
            &mut raw,
        )
    }
    .map_err(os)?;
    let token = Handle(raw);
    drop(admins);

    let mut low = well_known_sid(WinLowLabelSid)?;
    let psid = PSID(low.as_mut_ptr().cast());
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: psid,
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    // SAFETY: `label` and the SID it points to live across the call.
    unsafe {
        SetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(psid),
        )
    }
    .map_err(os)?;
    Ok(token)
}

/// Append one argument, quoted so the Microsoft C runtime (and Rust's `std::env`)
/// reads it back exactly. No shell is involved, so `& | < > ^ %` need no escaping.
pub fn append_arg(cmd: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
    let w: Vec<u16> = arg.encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "An argument contains a NUL character.",
        ));
    }
    let q = '"' as u16;
    let bs = '\\' as u16;
    let plain = !w.is_empty()
        && !w.iter().any(|&c| {
            c == ' ' as u16 || c == '\t' as u16 || c == '\n' as u16 || c == 0x0b || c == q
        });
    if plain {
        cmd.extend(w);
        return Ok(());
    }
    cmd.push(q);
    let mut backslashes = 0usize;
    for c in w {
        if c == bs {
            backslashes += 1;
            continue;
        }
        if c == q {
            cmd.extend(repeat_n(bs, backslashes * 2 + 1));
        } else {
            cmd.extend(repeat_n(bs, backslashes));
        }
        backslashes = 0;
        cmd.push(c);
    }
    cmd.extend(repeat_n(bs, backslashes * 2));
    cmd.push(q);
    Ok(())
}

/// The whole command line: the quoted program, then each argument.
pub fn command_line(program: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    let prog: Vec<u16> = program.as_os_str().encode_wide().collect();
    if prog.contains(&('"' as u16)) || prog.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The program path can't be written on a command line.",
        ));
    }
    let mut cmd = Vec::with_capacity(prog.len() + 64);
    cmd.push('"' as u16);
    cmd.extend(prog);
    cmd.push('"' as u16);
    for a in args {
        cmd.push(' ' as u16);
        append_arg(&mut cmd, a)?;
    }
    if cmd.len() >= MAX_COMMAND_LINE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The job's argument list is longer than Windows allows.",
        ));
    }
    cmd.push(0);
    Ok(cmd)
}

fn env_block(env: &[(OsString, OsString)]) -> io::Result<Vec<u16>> {
    let mut b = Vec::new();
    for (k, v) in env {
        let kw: Vec<u16> = k.encode_wide().collect();
        let vw: Vec<u16> = v.encode_wide().collect();
        if kw.is_empty() || kw.contains(&0) || kw.contains(&('=' as u16)) || vw.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "An environment variable can't be passed to the job.",
            ));
        }
        b.extend(kw);
        b.push('=' as u16);
        b.extend(vw);
        b.push(0);
    }
    if env.is_empty() {
        b.push(0);
    }
    b.push(0);
    Ok(b)
}

fn set_info<T>(job: &Handle, class: JOBOBJECTINFOCLASS, info: &T) -> io::Result<()> {
    // SAFETY: `info` is the structure `class` expects, alive across the call.
    unsafe {
        SetInformationJobObject(
            job.0,
            class,
            (info as *const T).cast::<c_void>(),
            size_of::<T>() as u32,
        )
    }
    .map_err(os)
}

fn pipe() -> io::Result<(Handle, Handle)> {
    let mut r = HANDLE(std::ptr::null_mut());
    let mut w = HANDLE(std::ptr::null_mut());
    // SAFETY: two out-pointers; the pipe handles are not inheritable.
    unsafe { CreatePipe(&mut r, &mut w, None, 0) }.map_err(os)?;
    Ok((Handle(r), Handle(w)))
}

fn inheritable(h: &Handle) -> io::Result<()> {
    // SAFETY: changes only the inherit flag of a handle we own.
    unsafe { SetHandleInformation(h.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.map_err(os)
}

fn into_file(h: Handle) -> File {
    let raw = h.0.0;
    std::mem::forget(h);
    // SAFETY: ownership of the handle moves from `h` into the File.
    File::from(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// The job's process tree.
pub struct Tree {
    job: Handle,
    port: Handle,
    process: Handle,
    pid: u32,
    exit: Option<i32>,
    suspended: Vec<u32>,
    empty: bool,
}

/// Start the job's program in the sandbox.
pub fn spawn(req: &SpawnRequest<'_>) -> Result<Spawned, SpawnError> {
    let token = low_token(req.minimal_privileges)
        .map_err(|e| SpawnError::new("prepare the job's restricted sign-in token", e))?;

    // SAFETY: an anonymous Job Object with default security.
    let job = Handle(
        unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| SpawnError::new("create the job's Job Object", os(e)))?,
    );
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
        | JOB_OBJECT_LIMIT_JOB_MEMORY
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PRIORITY_CLASS;
    limits.BasicLimitInformation.ActiveProcessLimit = req.max_processes.max(1);
    limits.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS.0;
    limits.JobMemoryLimit = usize::try_from(req.memory_bytes).unwrap_or(usize::MAX);
    set_info(&job, JobObjectExtendedLimitInformation, &limits)
        .map_err(|e| SpawnError::new("set the job's memory and process limits", e))?;

    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
            | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
            | JOB_OBJECT_UILIMIT_EXITWINDOWS
            | JOB_OBJECT_UILIMIT_GLOBALATOMS
            | JOB_OBJECT_UILIMIT_HANDLES
            | JOB_OBJECT_UILIMIT_READCLIPBOARD
            | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
            | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
    };
    set_info(&job, JobObjectBasicUIRestrictions, &ui)
        .map_err(|e| SpawnError::new("set the job's desktop restrictions", e))?;

    if req.cpu_percent < 100 {
        let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            ..Default::default()
        };
        cpu.Anonymous.CpuRate = u32::from(req.cpu_percent.max(1)) * 100;
        if let Err(e) = set_info(&job, JobObjectCpuRateControlInformation, &cpu) {
            // Not fatal: the priority class still keeps the job behind the user.
            tracing::warn!(error = %e, "could not cap the job's processor share");
        }
    }

    // SAFETY: a new completion port, not tied to a file.
    let port = Handle(
        unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }
            .map_err(|e| SpawnError::new("create the job's message port", os(e)))?,
    );
    let assoc = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
        CompletionKey: std::ptr::null_mut(),
        CompletionPort: port.0,
    };
    set_info(&job, JobObjectAssociateCompletionPortInformation, &assoc)
        .map_err(|e| SpawnError::new("connect the job's message port", e))?;

    // Standard handles: NUL in, two pipes out.
    let nul = File::open("NUL").map_err(|e| SpawnError::new("open the null device", e))?;
    let nul = Handle(HANDLE(nul.into_raw_handle()));
    let (out_r, out_w) = pipe().map_err(|e| SpawnError::new("create the output pipe", e))?;
    let (err_r, err_w) = pipe().map_err(|e| SpawnError::new("create the error pipe", e))?;
    for h in [&nul, &out_w, &err_w] {
        inheritable(h).map_err(|e| SpawnError::new("pass the standard handles", e))?;
    }

    let mut cmd = command_line(req.program, req.args)
        .map_err(|e| SpawnError::new("build the job's argument list", e))?;
    let env = env_block(req.env).map_err(|e| SpawnError::new("build the job's environment", e))?;
    let app = wide(req.program.as_os_str());
    let cwd = wide(req.cwd.as_os_str());

    // Attribute list naming exactly the handles to inherit, and the Job Object.
    let mut size = 0usize;
    // SAFETY: a size query; it fails with "insufficient buffer" by design.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 2, None, &mut size) };
    let mut attr_buf = vec![0usize; size.div_ceil(size_of::<usize>()).max(1)];
    let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());
    // SAFETY: `attr_buf` is at least `size` bytes and pointer-aligned.
    unsafe { InitializeProcThreadAttributeList(Some(attrs), 2, None, &mut size) }
        .map_err(|e| SpawnError::new("prepare the handle list", os(e)))?;
    let handles = [nul.0, out_w.0, err_w.0];
    // SAFETY: `handles` outlives the CreateProcessAsUserW call below.
    let upd = unsafe {
        UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()),
            size_of_val(&handles),
            None,
            None,
        )
    };
    if let Err(e) = upd {
        // SAFETY: the list was initialised above.
        unsafe { DeleteProcThreadAttributeList(attrs) };
        return Err(SpawnError::new("set the handle list", os(e)));
    }
    // The program starts inside its Job Object (Windows 10 and later). Assigning it
    // after the start left a gap: an agent killed between the two (a crash, or the
    // restart tests) left the suspended program outside any Job Object, never
    // ended, holding evani-link-jobhost.exe open (so it could not be replaced).
    let jobs = [job.0];
    // SAFETY: `jobs` outlives the CreateProcessAsUserW call below.
    let in_job = unsafe {
        UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some(jobs.as_ptr().cast()),
            size_of_val(&jobs),
            None,
            None,
        )
    }
    .is_ok();

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = nul.0;
    si.StartupInfo.hStdOutput = out_w.0;
    si.StartupInfo.hStdError = err_w.0;
    si.lpAttributeList = attrs;
    let mut pi = PROCESS_INFORMATION::default();
    let flags = CREATE_SUSPENDED
        | CREATE_NO_WINDOW
        | CREATE_UNICODE_ENVIRONMENT
        | EXTENDED_STARTUPINFO_PRESENT
        | BELOW_NORMAL_PRIORITY_CLASS;
    // SAFETY: every pointer refers to a live, NUL-terminated buffer; `si` is a
    // STARTUPINFOEXW as EXTENDED_STARTUPINFO_PRESENT says.
    let created = unsafe {
        CreateProcessAsUserW(
            Some(token.0),
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            flags,
            Some(env.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            &si.StartupInfo,
            &mut pi,
        )
    };
    // SAFETY: the list is no longer needed once the process exists (or failed).
    unsafe { DeleteProcThreadAttributeList(attrs) };
    created.map_err(|e| SpawnError::new("start the job's program", os(e)))?;
    let process = Handle(pi.hProcess);
    let thread = Handle(pi.hThread);
    // The child holds its own copies of the write ends now.
    drop((nul, out_w, err_w));

    // SAFETY: both handles are valid; the process is still suspended.
    if !in_job && let Err(e) = unsafe { AssignProcessToJobObject(job.0, process.0) } {
        // SAFETY: ends the suspended process that could not be contained.
        unsafe {
            let _ = TerminateProcess(process.0, KILLED_EXIT_CODE);
        }
        return Err(SpawnError::new(
            "put the job's program in its Job Object",
            os(e),
        ));
    }
    // SAFETY: resumes the main thread of the process we just made.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        let err = io::Error::last_os_error();
        // SAFETY: ends the job we could not start.
        unsafe {
            let _ = TerminateJobObject(job.0, KILLED_EXIT_CODE);
        }
        return Err(SpawnError::new("resume the job's program", err));
    }
    drop(thread);

    Ok(Spawned {
        tree: Tree {
            job,
            port,
            process,
            pid: pi.dwProcessId,
            exit: None,
            suspended: Vec::new(),
            empty: false,
        },
        stdout: into_file(out_r),
        stderr: into_file(err_r),
    })
}

impl Tree {
    pub fn root_pid(&self) -> u32 {
        self.pid
    }

    /// Wait up to `wait` for messages from the Job Object.
    pub fn poll(&mut self, wait: Duration) -> TreeSignals {
        let mut sig = TreeSignals::default();
        let mut ms = wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        loop {
            let mut code = 0u32;
            let mut key = 0usize;
            let mut ov: *mut OVERLAPPED = std::ptr::null_mut();
            // SAFETY: out-pointers to locals; the port is ours.
            let got =
                unsafe { GetQueuedCompletionStatus(self.port.0, &mut code, &mut key, &mut ov, ms) };
            if got.is_err() {
                break;
            }
            match code {
                MSG_JOB_MEMORY_LIMIT | MSG_PROCESS_MEMORY_LIMIT => sig.memory_limit = true,
                MSG_ACTIVE_PROCESS_LIMIT => sig.process_limit = true,
                MSG_ACTIVE_PROCESS_ZERO => self.empty = true,
                _ => {}
            }
            ms = 0;
        }
        sig
    }

    /// The root process's exit code once it has ended.
    pub fn root_exit(&mut self) -> Option<i32> {
        if self.exit.is_some() {
            return self.exit;
        }
        // SAFETY: a zero-wait on our own process handle.
        if unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_OBJECT_0 {
            let mut code = 0u32;
            // SAFETY: out-pointer to a local.
            if unsafe { GetExitCodeProcess(self.process.0, &mut code) }.is_ok() {
                self.exit = Some(code as i32);
            } else {
                self.exit = Some(-1);
            }
        }
        self.exit
    }

    /// The IDs of every process in the job right now.
    pub fn process_ids(&mut self) -> Vec<u32> {
        #[repr(C)]
        struct List {
            assigned: u32,
            listed: u32,
            ids: [usize; 512],
        }
        let mut list = List {
            assigned: 0,
            listed: 0,
            ids: [0; 512],
        };
        // SAFETY: `list` has the layout of JOBOBJECT_BASIC_PROCESS_ID_LIST with room
        // for 512 entries.
        let ok = unsafe {
            QueryInformationJobObject(
                Some(self.job.0),
                JobObjectBasicProcessIdList,
                (&mut list as *mut List).cast(),
                size_of::<List>() as u32,
                None,
            )
        };
        if ok.is_err() {
            return Vec::new();
        }
        let n = (list.listed as usize).min(list.ids.len());
        list.ids[..n].iter().map(|&p| p as u32).collect()
    }

    /// True once the Job Object has reported that no process is left; every
    /// message it posted before that has been read by then.
    pub fn settled(&mut self) -> bool {
        self.empty
    }

    /// Processes still alive in the job.
    pub fn alive_count(&mut self) -> usize {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: `info` is the structure this class fills.
        let ok = unsafe {
            QueryInformationJobObject(
                Some(self.job.0),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        };
        if ok.is_err() {
            return usize::from(!self.empty);
        }
        info.ActiveProcesses as usize
    }

    /// Windows enforces the memory limit itself; see [`Tree::poll`].
    pub fn memory_bytes(&mut self) -> Option<u64> {
        None
    }

    fn job_threads(&mut self) -> Vec<u32> {
        let pids = self.process_ids();
        let mut out = Vec::new();
        // SAFETY: a snapshot of every thread on the system, closed below.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else {
            return out;
        };
        let snap = Handle(snap);
        let mut te = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        // SAFETY: walks the snapshot with a correctly sized entry.
        let mut more = unsafe { Thread32First(snap.0, &mut te) }.is_ok();
        while more {
            if pids.contains(&te.th32OwnerProcessID) {
                out.push(te.th32ThreadID);
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snap.0, &mut te) }.is_ok();
        }
        out
    }

    /// Freeze every thread of the job (SPEC 8 "Job checkpoints and pauses").
    pub fn suspend(&mut self) -> io::Result<()> {
        for tid in self.job_threads() {
            // SAFETY: opens a thread of our own job for suspend/resume only.
            if let Ok(h) = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, tid) } {
                let h = Handle(h);
                // SAFETY: valid thread handle.
                if unsafe { SuspendThread(h.0) } != u32::MAX {
                    self.suspended.push(tid);
                }
            }
        }
        Ok(())
    }

    /// Thaw the threads [`Tree::suspend`] froze.
    pub fn resume(&mut self) -> io::Result<()> {
        for tid in std::mem::take(&mut self.suspended) {
            // SAFETY: as in `suspend`.
            if let Ok(h) = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, tid) } {
                let h = Handle(h);
                // SAFETY: valid thread handle.
                unsafe { ResumeThread(h.0) };
            }
        }
        Ok(())
    }

    /// End every process of the job and wait (up to 10 s) until none is left.
    pub fn kill(&mut self) -> io::Result<()> {
        // SAFETY: ends every process in our own Job Object.
        unsafe { TerminateJobObject(self.job.0, KILLED_EXIT_CODE) }.map_err(os)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.alive_count() > 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::other(
                    "Some of the job's programs did not end in time.",
                ));
            }
            self.poll(Duration::from_millis(50));
        }
        // SAFETY: the root process has ended; this returns at once.
        unsafe { WaitForSingleObject(self.process.0, 5_000) };
        self.root_exit();
        Ok(())
    }
}

/// True while a process with this ID is running.
pub fn process_alive(pid: u32) -> bool {
    // SAFETY: opens a process for a wait only.
    match unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(h) => {
            let h = Handle(h);
            // SAFETY: zero-wait on a valid handle.
            unsafe { WaitForSingleObject(h.0, 0) == WAIT_TIMEOUT }
        }
        Err(e) => os(e).raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    /// Split a command line the way Windows' own parser does.
    fn split(cmd: &[u16]) -> Vec<String> {
        let mut n = 0i32;
        // SAFETY: `cmd` is NUL-terminated; the result is freed with LocalFree.
        let argv = unsafe { CommandLineToArgvW(PCWSTR(cmd.as_ptr()), &mut n) };
        assert!(!argv.is_null());
        let mut out = Vec::new();
        for i in 0..n as usize {
            // SAFETY: CommandLineToArgvW returned `n` valid strings.
            let s = unsafe { (*argv.add(i)).to_string() }.unwrap();
            out.push(s);
        }
        // SAFETY: frees the block CommandLineToArgvW allocated.
        unsafe { LocalFree(Some(HLOCAL(argv.cast()))) };
        out
    }

    #[test]
    fn hostile_arguments_round_trip_through_the_command_line() {
        let args: Vec<&str> = vec![
            "plain",
            "",
            " ",
            "two words",
            "; | & ` $( ) \" ' % ^ < >",
            "line\nbreak",
            "tab\there",
            "trailing\\",
            "trailing\\\\",
            "\\\"",
            "a\\\\\"b",
            "\"quoted\"",
            "%PATH%",
            "!VAR!",
            "& calc.exe",
            "日本語 ünïcødé 🚀",
        ];
        let os: Vec<OsString> = args.iter().map(OsString::from).collect();
        let cmd = command_line(Path::new("C:\\Program Files\\x\\tool.exe"), &os).unwrap();
        let got = split(&cmd);
        assert_eq!(got[0], "C:\\Program Files\\x\\tool.exe");
        assert_eq!(&got[1..], &args[..]);
    }

    proptest::proptest! {
        #[test]
        fn any_text_round_trips(args in proptest::collection::vec("[^\u{0}]{0,24}", 1..6)) {
            let os: Vec<OsString> = args.iter().map(OsString::from).collect();
            let cmd = command_line(Path::new("C:\\t.exe"), &os).unwrap();
            let got = split(&cmd);
            proptest::prop_assert_eq!(&got[1..], &args[..]);
        }
    }

    #[test]
    fn nul_and_quotes_in_the_program_are_refused() {
        assert!(command_line(Path::new("C:\\a\"b.exe"), &[]).is_err());
        assert!(command_line(Path::new("C:\\a.exe"), &[OsString::from("a\0b")]).is_err());
    }
}
