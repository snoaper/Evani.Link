//! macOS (and other Unix, for development): the per-user Unix socket and the
//! user-only token file (BUILD-PLAN M4 "Transport", "Token").
//!
//! - Socket: `<settings folder>/run/api.sock`. The `run` folder is made with
//!   mode 0700 and must belong to the current user; the socket is set to 0600.
//! - A live socket at that path makes the server refuse to start; a stale one
//!   (nothing answers) is removed and replaced.
//! - Clients check the peer's user ID with `getpeereid` (macOS) before sending a
//!   single byte, then the peer process (see [`crate::ExpectedServer`]).

use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::net::{UnixListener, UnixStream};

use crate::error::{ClientError, ServerError};

/// The folder holding the socket.
pub const RUN_DIR: &str = "run";
/// The socket's file name.
pub const SOCKET_FILE: &str = "api.sock";
/// The longest socket path macOS accepts (`sun_path` is 104 bytes with the NUL).
const MAX_SOCKET_PATH: usize = 103;

pub fn socket_path(settings_dir: &Path) -> PathBuf {
    settings_dir.join(RUN_DIR).join(SOCKET_FILE)
}

/// This process's effective user ID.
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// The user ID at the other end of a connected socket.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: the descriptor is a connected socket; the out-pointers are valid.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = stream.as_raw_fd();
        Ok(stream.peer_cred()?.uid())
    }
}

/// The process ID at the other end, where the system tells it.
pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    stream
        .peer_cred()
        .ok()
        .and_then(|c| c.pid())
        .and_then(|p| u32::try_from(p).ok())
}

/// The program file of a process.
pub fn process_image(pid: u32) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let pid =
            libc::c_int::try_from(pid).map_err(|_| io::Error::other("process ID too large"))?;
        // SAFETY: `buf` holds PROC_PIDPATHINFO_MAXSIZE bytes.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        buf.truncate(n as usize);
        Ok(PathBuf::from(String::from_utf8_lossy(&buf).into_owned()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/{pid}/exe"))
    }
}

/// Makes `<settings>/run` with mode 0700, owned by this user.
fn prepare_run_dir(settings_dir: &Path) -> Result<PathBuf, ServerError> {
    let folder_err = |p: &Path, e: &dyn std::fmt::Display| ServerError::SettingsFolder {
        path: p.display().to_string(),
        detail: e.to_string(),
    };
    std::fs::create_dir_all(settings_dir).map_err(|e| folder_err(settings_dir, &e))?;
    let run = settings_dir.join(RUN_DIR);
    match std::fs::DirBuilder::new().mode(0o700).create(&run) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(folder_err(&run, &e)),
    }
    let meta = std::fs::symlink_metadata(&run).map_err(|e| folder_err(&run, &e))?;
    if !meta.is_dir() || meta.uid() != current_uid() {
        return Err(ServerError::Security {
            detail: format!(
                "{} is not a folder that belongs to this user",
                run.display()
            ),
        });
    }
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| folder_err(&run, &e))?;
    Ok(run)
}

/// Binds the socket. Refuses if a live server already answers there.
pub fn bind(settings_dir: &Path) -> Result<(UnixListener, PathBuf), ServerError> {
    prepare_run_dir(settings_dir)?;
    let path = socket_path(settings_dir);
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(ServerError::SettingsFolder {
            path: settings_dir.display().to_string(),
            detail: "the folder's path is too long for the control socket; use a shorter one"
                .into(),
        });
    }
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if !meta.file_type().is_socket() {
            return Err(ServerError::AlreadyInUse {
                detail: format!("{} is in the way and is not a socket", path.display()),
            });
        }
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err(ServerError::AlreadyInUse {
                detail: format!("something already answers at {}", path.display()),
            });
        }
        // Stale: left over from a crash. Nothing answers; replace it.
        std::fs::remove_file(&path).map_err(|e| ServerError::Io {
            detail: format!("{}: {e}", path.display()),
        })?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| ServerError::Io {
        detail: format!("{}: {e}", path.display()),
    })?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
        ServerError::Security {
            detail: format!("{}: {e}", path.display()),
        }
    })?;
    Ok((listener, path))
}

/// Connects to the socket as a client. Waits up to `busy_wait` while the
/// server's queue of new connections is full.
pub async fn connect(path: &Path, busy_wait: Duration) -> Result<UnixStream, ClientError> {
    let start = Instant::now();
    loop {
        match UnixStream::connect(path).await {
            Ok(s) => return Ok(s),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(ClientError::NotRunning);
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return Err(ClientError::NotOurAgent {
                    detail: "the control socket doesn't let this user in".into(),
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if start.elapsed() >= busy_wait {
                    return Err(ClientError::Busy);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(ClientError::io(e)),
        }
    }
}

/// Writes `bytes` to a new 0600 file, then moves it to `path`.
pub fn write_user_only_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd).map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = path.with_extension(format!(
        "{}.tmp",
        rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Makes sure a file belongs to this user and only this user can read it.
pub fn restrict_to_user(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.uid() != current_uid() {
        return Err(io::Error::other(format!(
            "{} is not a file that belongs to this user",
            path.display()
        )));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// A file's permission bits (for the tests).
pub fn mode_of(path: &Path) -> io::Result<u32> {
    Ok(std::fs::symlink_metadata(path)?.mode() & 0o777)
}
