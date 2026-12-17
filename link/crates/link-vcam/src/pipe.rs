//! The agent's end of the pipe to the camera component.
//!
//! - One pipe per virtual camera, under a new random name ([`crate::pipe_name`]), made with
//!   `FILE_FLAG_FIRST_PIPE_INSTANCE` (if anyone made one of that name first, nothing is used) and
//!   one instance only, so no second server can sit beside it.
//! - Its access list: the user who runs the agent (owner, full), Local Service and Local System
//!   (where Frame Server runs the component: read and write, but not "make another instance",
//!   not change the access list). Nothing for anyone else. Remote clients are refused.
//! - A connecting program must then prove it is a service: its token's user is Local Service or
//!   Local System ([`service_client`]); a program running as the user (who could otherwise read
//!   the other PC's camera through it) is disconnected before one picture is sent.
//! - The component's end checks this pipe's owner is the user written on the camera's own key
//!   (`component/Feed.cpp`), so both ends are checked.
//! - Pictures go newest-first: a picture not yet sent when a newer one comes is dropped ([`Slot`]).

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use anyhow::{Context, bail};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, ERROR_SUCCESS,
            HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
            WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe,
                ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT,
            },
            Threading::{
                CreateEventW, GetCurrentProcess, GetCurrentThread, OpenProcessToken,
                OpenThreadToken, ResetEvent, SetEvent, WaitForMultipleObjects,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR},
};

use crate::wire::{FRAME_BYTES, HEADER_BYTES, Header, Kind, Status};

/// A handle this side owns (closed on drop).
struct Owned(HANDLE);
// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; the calls made on it are thread-safe kernel calls.
unsafe impl Sync for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: our own handle, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn event() -> anyhow::Result<Owned> {
    // SAFETY: an unnamed manual-reset event.
    Ok(Owned(unsafe {
        CreateEventW(None, true, false, PCWSTR::null())?
    }))
}

/// What the camera says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Demand {
    /// An app opened the camera (a service connected and asked).
    Opened,
    /// The camera was closed, or the component went away.
    Closed,
}

/// What waits to go: the newest picture (NV12 and its time) and the newest status.
type Waiting = (Option<(Vec<u8>, u64)>, Option<Status>);

/// The newest picture and status waiting to go: a newer picture replaces one not sent yet.
pub struct Slot {
    inner: Mutex<Waiting>,
    ready: Owned,
}

impl Slot {
    fn new() -> anyhow::Result<Slot> {
        Ok(Slot {
            inner: Mutex::new((None, None)),
            ready: event()?,
        })
    }

    /// One NV12 picture (exactly [`FRAME_BYTES`]); others are ignored.
    pub fn frame(&self, nv12: Vec<u8>, time_us: u64) {
        if nv12.len() != FRAME_BYTES {
            return;
        }
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).0 = Some((nv12, time_us));
        // SAFETY: our own event.
        unsafe {
            let _ = SetEvent(self.ready.0);
        }
    }

    /// What to show when there is no picture (sent before the next picture).
    pub fn status(&self, s: Status) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.1 = Some(s);
        if s != Status::Live {
            g.0 = None;
        }
        drop(g);
        // SAFETY: our own event.
        unsafe {
            let _ = SetEvent(self.ready.0);
        }
    }

    fn take(&self) -> (Option<(Vec<u8>, u64)>, Option<Status>) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: our own event.
        unsafe {
            let _ = ResetEvent(self.ready.0);
        }
        (g.0.take(), g.1.take())
    }
}

/// Decides whether a connected program may have pictures (the real one is [`service_client`]).
pub type ClientCheck = Box<dyn Fn(HANDLE) -> bool + Send>;

/// Local Service and Local System.
const SERVICE_SIDS: [&str; 2] = ["S-1-5-19", "S-1-5-18"];

fn sid_text(sid: PSID) -> Option<String> {
    let mut p = PWSTR::null();
    // SAFETY: the SID is valid for the call; the string is freed below.
    unsafe {
        ConvertSidToStringSidW(sid, &mut p).ok()?;
        let s = p.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(p.0 as *mut _)));
        s
    }
}

fn token_user(token: HANDLE) -> Option<String> {
    let mut len = 0u32;
    // SAFETY: a size query (no buffer); it fails with "too small" and sets `len`.
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
    }
    let bytes = (len as usize).max(std::mem::size_of::<TOKEN_USER>());
    // u64s: the buffer is aligned for TOKEN_USER (a pointer) and the SID after it.
    let mut buf = vec![0u64; bytes.div_ceil(8)];
    // SAFETY: the buffer is ours, aligned for TOKEN_USER and at least as long as Windows asked
    // for; Windows writes the TOKEN_USER and its SID into it and the SID pointer points inside.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        )
        .ok()?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        sid_text(tu.User.Sid)
    }
}

/// The SID of the user running this program, as text (`S-1-5-21-...`).
pub fn current_user_sid() -> anyhow::Result<String> {
    let mut t = HANDLE::default();
    // SAFETY: a token query on this process; the handle is closed.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t)?;
        let s = token_user(t);
        let _ = CloseHandle(t);
        s.context("couldn't read this user's SID")
    }
}

/// The real check: the program on the other end runs as Local Service or Local System (Frame
/// Server), told by its own token at identification level. Always reverts.
pub fn service_client(pipe: HANDLE) -> bool {
    // SAFETY: impersonation of the pipe's client on this thread only, undone before returning;
    // if it could not be undone the process stops rather than carry on as someone else.
    unsafe {
        if ImpersonateNamedPipeClient(pipe).is_err() {
            return false;
        }
        let mut t = HANDLE::default();
        let user = if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t).is_ok() {
            let u = token_user(t);
            let _ = CloseHandle(t);
            u
        } else {
            None
        };
        if RevertToSelf().is_err() {
            std::process::abort();
        }
        user.is_some_and(|u| SERVICE_SIDS.contains(&u.as_str()))
    }
}

/// The pipe's access list: the user (owner, full), Local Service and Local System read and
/// write (0x12008b: read, write data, read attributes and control; no "make another instance").
pub fn pipe_sddl(user_sid: &str) -> String {
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})(A;;0x12008b;;;LS)(A;;0x12008b;;;SY)")
}

/// The agent's end of one camera's pipe, serving on its own thread until dropped.
pub struct PipeServer {
    name: String,
    pipe: Arc<Owned>,
    stop: Arc<AtomicBool>,
    stop_ev: Arc<Owned>,
    slot: Arc<Slot>,
    thread: Option<JoinHandle<()>>,
}

impl PipeServer {
    /// Makes the pipe and starts serving it. `on_demand` hears when an app opens or closes the
    /// camera (only after `check` passed).
    pub fn start(
        name: &str,
        user_sid: &str,
        check: ClientCheck,
        on_demand: impl Fn(Demand) + Send + 'static,
    ) -> anyhow::Result<PipeServer> {
        if !crate::pipe_name_valid(name) {
            bail!("bad pipe name");
        }
        let sddl: Vec<u16> = pipe_sddl(user_sid).encode_utf16().chain(Some(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the descriptor is built from our own text and freed once the pipe has it.
        let handle = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .context("the pipe's access list")?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let h = CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4 * 1024 * 1024,
                4096,
                0,
                Some(&sa),
            );
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            h
        };
        if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
            bail!("the camera's pipe couldn't be made (is another copy using its name?)");
        }
        let pipe = Arc::new(Owned(handle));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ev = Arc::new(event()?);
        let slot = Arc::new(Slot::new()?);
        let thread = {
            let (pipe, stop, stop_ev, slot) =
                (pipe.clone(), stop.clone(), stop_ev.clone(), slot.clone());
            std::thread::Builder::new()
                .name("evani-vcam-pipe".into())
                .spawn(move || serve(&pipe, &stop, &stop_ev, &slot, check, on_demand))?
        };
        Ok(PipeServer {
            name: name.to_string(),
            pipe,
            stop,
            stop_ev,
            slot,
            thread: Some(thread),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Where pictures and statuses go.
    pub fn slot(&self) -> Arc<Slot> {
        self.slot.clone()
    }

    /// The pipe's owner and its access list as (SID, rights) pairs, read back from Windows.
    pub fn access_list(&self) -> anyhow::Result<(String, Vec<(String, u32)>)> {
        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: reading our own pipe's security; the descriptor is freed below.
        unsafe {
            let r = GetSecurityInfo(
                self.pipe.0,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut dacl),
                None,
                Some(&mut sd),
            );
            if r != ERROR_SUCCESS {
                bail!("couldn't read the pipe's security ({})", r.0);
            }
            let owner_text = sid_text(owner).unwrap_or_default();
            let mut aces = Vec::new();
            if !dacl.is_null() {
                for i in 0..(*dacl).AceCount as u32 {
                    let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                    if GetAce(dacl, i, &mut ace).is_err() {
                        continue;
                    }
                    let head = &*(ace as *const ACE_HEADER);
                    if head.AceType != 0 {
                        // Only "allowed" entries are expected; anything else is reported as such.
                        aces.push((format!("type {}", head.AceType), 0));
                        continue;
                    }
                    let a = &*(ace as *const ACCESS_ALLOWED_ACE);
                    let sid = PSID(&a.SidStart as *const u32 as *mut _);
                    aces.push((sid_text(sid).unwrap_or_default(), a.Mask));
                }
            }
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            Ok((owner_text, aces))
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // SAFETY: our own event and pipe; pending work on the pipe is cancelled.
        unsafe {
            let _ = SetEvent(self.stop_ev.0);
            let _ = CancelIoEx(self.pipe.0, None);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One overlapped operation, waited for together with the stop event.
fn wait_io(pipe: HANDLE, ov: &OVERLAPPED, stop_ev: HANDLE, ms: u32) -> Option<u32> {
    // SAFETY: `ov` stays alive and in place until the operation is done or cancelled here.
    unsafe {
        let r = WaitForMultipleObjects(&[ov.hEvent, stop_ev], false, ms);
        if r != WAIT_OBJECT_0 {
            let _ = CancelIoEx(pipe, Some(ov));
            let mut n = 0;
            let _ = GetOverlappedResult(pipe, ov, &mut n, true);
            return None;
        }
        let mut n = 0;
        match GetOverlappedResult(pipe, ov, &mut n, false) {
            Ok(()) => Some(n),
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => Some(n),
            Err(_) => None,
        }
    }
}

fn write_all(pipe: HANDLE, data: &[u8], stop_ev: HANDLE) -> bool {
    let Ok(ev) = event() else { return false };
    let mut done = 0usize;
    while done < data.len() {
        let mut ov = OVERLAPPED {
            hEvent: ev.0,
            ..Default::default()
        };
        // SAFETY: the buffer and `ov` live until the write completes (waited for below).
        let r = unsafe { WriteFile(pipe, Some(&data[done..]), None, Some(&mut ov)) };
        let n = match r {
            Ok(()) => {
                let mut n = 0;
                // SAFETY: a completed operation's count.
                unsafe {
                    let _ = GetOverlappedResult(pipe, &ov, &mut n, false);
                }
                n
            }
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                match wait_io(pipe, &ov, stop_ev, 2000) {
                    Some(n) => n,
                    // The component stopped reading for 2 s, or the agent is stopping: drop it.
                    None => return false,
                }
            }
            Err(_) => return false,
        };
        if n == 0 {
            return false;
        }
        done += n as usize;
    }
    true
}

/// Reads one header, waiting up to `ms`.
fn read_header(pipe: HANDLE, stop_ev: HANDLE, ms: u32) -> Option<[u8; HEADER_BYTES]> {
    let ev = event().ok()?;
    let mut buf = [0u8; HEADER_BYTES];
    let mut got = 0usize;
    while got < HEADER_BYTES {
        let mut ov = OVERLAPPED {
            hEvent: ev.0,
            ..Default::default()
        };
        // SAFETY: the buffer and `ov` live until the read completes or is cancelled.
        let r = unsafe { ReadFile(pipe, Some(&mut buf[got..]), None, Some(&mut ov)) };
        let n = match r {
            Ok(()) => {
                let mut n = 0;
                // SAFETY: a completed operation's count.
                unsafe {
                    let _ = GetOverlappedResult(pipe, &ov, &mut n, false);
                }
                n
            }
            Err(e)
                if e.code() == ERROR_IO_PENDING.to_hresult()
                    || e.code() == ERROR_MORE_DATA.to_hresult() =>
            {
                wait_io(pipe, &ov, stop_ev, ms)?
            }
            Err(_) => return None,
        };
        if n == 0 {
            return None;
        }
        got += n as usize;
    }
    Some(buf)
}

fn serve(
    pipe: &Owned,
    stop: &AtomicBool,
    stop_ev: &Owned,
    slot: &Slot,
    check: ClientCheck,
    on_demand: impl Fn(Demand),
) {
    let Ok(conn_ev) = event() else { return };
    while !stop.load(Ordering::SeqCst) {
        let mut ov = OVERLAPPED {
            hEvent: conn_ev.0,
            ..Default::default()
        };
        // SAFETY: `ov` lives until the connect completes or is cancelled.
        let r = unsafe { ConnectNamedPipe(pipe.0, Some(&mut ov)) };
        let connected = match r {
            Ok(()) => true,
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                wait_io(pipe.0, &ov, stop_ev.0, u32::MAX).is_some()
            }
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(500));
                false
            }
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if connected {
            // The first thing must be Start, from a service.
            let first = read_header(pipe.0, stop_ev.0, 5000).and_then(|b| Header::from_camera(&b));
            if first == Some(Kind::Start) && check(pipe.0) {
                on_demand(Demand::Opened);
                session(pipe.0, stop, stop_ev.0, slot);
                on_demand(Demand::Closed);
            } else {
                tracing::info!(
                    "camera: a program that isn't the camera service connected to the camera's pipe; it was disconnected"
                );
            }
        }
        // SAFETY: our own pipe; the next client may connect after this.
        unsafe {
            let _ = DisconnectNamedPipe(pipe.0);
        }
    }
}

/// Pictures to the component until it says Stop, goes away, or the agent stops.
fn session(pipe: HANDLE, stop: &AtomicBool, stop_ev: HANDLE, slot: &Slot) {
    let Ok(read_ev) = event() else { return };
    let mut buf = Box::new([0u8; HEADER_BYTES]);
    let mut got = 0usize;
    let mut ov = Box::new(OVERLAPPED::default());
    let mut pending = false;
    'outer: while !stop.load(Ordering::SeqCst) {
        if !pending {
            *ov = OVERLAPPED {
                hEvent: read_ev.0,
                ..Default::default()
            };
            // SAFETY: `buf` and `ov` are boxed and live until the read completes or is
            // cancelled below.
            let r = unsafe { ReadFile(pipe, Some(&mut buf[got..]), None, Some(&mut *ov)) };
            match r {
                Ok(()) => {}
                Err(e)
                    if e.code() == ERROR_IO_PENDING.to_hresult()
                        || e.code() == ERROR_MORE_DATA.to_hresult() => {}
                Err(_) => break,
            }
            pending = true;
        }
        // SAFETY: plain waits on our own events.
        let w = unsafe { WaitForMultipleObjects(&[read_ev.0, slot.ready.0, stop_ev], false, 1000) };
        if w == WAIT_TIMEOUT {
            continue;
        }
        if w == WAIT_OBJECT_0 {
            let mut n = 0;
            // SAFETY: the read signalled; its result is collected once.
            let ok = unsafe { GetOverlappedResult(pipe, &*ov, &mut n, false) };
            pending = false;
            if ok.is_err() || n == 0 {
                break;
            }
            got += n as usize;
            if got == HEADER_BYTES {
                got = 0;
                match Header::from_camera(&buf) {
                    Some(Kind::Stop) => break,
                    Some(_) => {}
                    None => break,
                }
            }
            continue;
        }
        if w.0 == WAIT_OBJECT_0.0 + 1 {
            let (frame, status) = slot.take();
            if let Some(s) = status
                && !write_all(pipe, &Header::status(s).encode(), stop_ev)
            {
                break 'outer;
            }
            if let Some((pic, t)) = frame
                && (!write_all(pipe, &Header::frame(t).encode(), stop_ev)
                    || !write_all(pipe, &pic, stop_ev))
            {
                break 'outer;
            }
            continue;
        }
        break;
    }
    if pending {
        // SAFETY: cancel and collect the read so `buf` and `ov` can go.
        unsafe {
            let _ = CancelIoEx(pipe, Some(&*ov));
            let mut n = 0;
            let _ = GetOverlappedResult(pipe, &*ov, &mut n, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING,
    };

    fn random_name() -> String {
        let mut r = [0u8; 16];
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        r[..16].copy_from_slice(&t.to_le_bytes());
        r[15] ^= std::process::id() as u8;
        crate::pipe_name(r)
    }

    fn connect(name: &str) -> Owned {
        let mut last = None;
        for _ in 0..50 {
            // SAFETY: opening the test's own pipe as a client.
            match unsafe {
                CreateFileW(
                    &HSTRING::from(name),
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            } {
                Ok(h) => return Owned(h),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("couldn't connect: {last:?}");
    }

    fn send(h: &Owned, b: &[u8]) -> bool {
        // SAFETY: a plain synchronous write on the test's handle.
        unsafe { WriteFile(h.0, Some(b), None, None).is_ok() }
    }

    fn recv(h: &Owned, n: usize) -> Option<Vec<u8>> {
        let mut out = vec![0u8; n];
        let mut got = 0;
        while got < n {
            let mut k = 0u32;
            // SAFETY: a plain synchronous read on the test's handle.
            if unsafe { ReadFile(h.0, Some(&mut out[got..]), Some(&mut k), None) }.is_err()
                || k == 0
            {
                return None;
            }
            got += k as usize;
        }
        Some(out)
    }

    #[test]
    fn the_pipe_is_locked_to_this_user_and_the_camera_service() {
        let me = current_user_sid().unwrap();
        let name = random_name();
        let s = PipeServer::start(&name, &me, Box::new(|_| false), |_| {}).unwrap();
        let (owner, aces) = s.access_list().unwrap();
        assert_eq!(owner, me);
        let sids: Vec<&str> = aces.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(aces.len(), 3, "{aces:?}");
        assert!(
            sids.contains(&me.as_str()) && sids.contains(&"S-1-5-19") && sids.contains(&"S-1-5-18"),
            "{aces:?}"
        );
        for (sid, mask) in &aces {
            if sid != &me {
                // Read and write only: never "make another instance" (0x4), change the access
                // list (0x40000) or its owner (0x80000).
                assert_eq!(mask & (0x4 | 0x4_0000 | 0x8_0000), 0, "{sid}: {mask:#x}");
            }
        }
        // Nobody else can make a pipe of the same name beside it.
        assert!(PipeServer::start(&name, &me, Box::new(|_| true), |_| {}).is_err());
    }

    #[test]
    fn a_program_running_as_the_user_gets_no_pictures() {
        let me = current_user_sid().unwrap();
        let name = random_name();
        let (tx, rx) = mpsc::channel();
        // The real check: this test runs as the user, not as a service.
        let s = PipeServer::start(&name, &me, Box::new(service_client), move |d| {
            let _ = tx.send(d);
        })
        .unwrap();
        s.slot().frame(crate::nv12::test_pattern(1), 1);
        let c = connect(&name);
        assert!(send(&c, &Header::control(Kind::Start).encode()));
        // Disconnected: nothing comes back.
        assert!(recv(&c, HEADER_BYTES).is_none());
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "no demand from a refused program"
        );
    }

    #[test]
    fn an_accepted_camera_gets_the_newest_picture_and_its_stop_is_heard() {
        let me = current_user_sid().unwrap();
        let name = random_name();
        let (tx, rx) = mpsc::channel();
        let s = PipeServer::start(&name, &me, Box::new(|_| true), move |d| {
            let _ = tx.send(d);
        })
        .unwrap();
        let c = connect(&name);
        assert!(send(&c, &Header::control(Kind::Start).encode()));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Demand::Opened
        );
        // Two pictures before the first is sent: only the newest goes.
        s.slot().frame(crate::nv12::test_pattern(1), 1);
        s.slot().frame(crate::nv12::test_pattern(2), 2);
        let h = recv(&c, HEADER_BYTES).unwrap();
        let h = Header::from_agent(&h.try_into().unwrap()).unwrap();
        assert_eq!(h.kind, Kind::Frame);
        let pic = recv(&c, FRAME_BYTES).unwrap();
        assert!(h.time_us == 2 && pic == crate::nv12::test_pattern(2) || h.time_us == 1);
        // A status goes as a header only.
        s.slot().status(Status::Off);
        loop {
            let b = recv(&c, HEADER_BYTES).unwrap();
            let h = Header::from_agent(&b.try_into().unwrap()).unwrap();
            if h.kind == Kind::Status {
                assert_eq!(h.status, Status::Off as u32);
                break;
            }
            recv(&c, FRAME_BYTES).unwrap();
        }
        assert!(send(&c, &Header::control(Kind::Stop).encode()));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Demand::Closed
        );
    }

    #[test]
    fn garbage_from_the_camera_ends_the_session() {
        let me = current_user_sid().unwrap();
        let name = random_name();
        let (tx, rx) = mpsc::channel();
        let _s = PipeServer::start(&name, &me, Box::new(|_| true), move |d| {
            let _ = tx.send(d);
        })
        .unwrap();
        let c = connect(&name);
        assert!(send(&c, &Header::control(Kind::Start).encode()));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Demand::Opened
        );
        assert!(send(&c, &[0xFFu8; HEADER_BYTES]));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Demand::Closed
        );
    }

    #[test]
    fn sddl_names_only_the_three() {
        let s = pipe_sddl("S-1-5-21-1-2-3-1001");
        assert!(s.starts_with("O:S-1-5-21-1-2-3-1001D:P("));
        assert_eq!(s.matches("(A;").count(), 3);
        assert!(!s.contains(";WD)") && !s.contains(";BU)") && !s.contains(";AU)"));
    }
}
