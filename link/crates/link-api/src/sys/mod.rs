//! Platform code: the named pipe on Windows, the Unix socket on macOS (and
//! other Unix systems, for development). Nothing here ever opens a TCP port.

#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(unix)]
pub mod unix;
#[cfg(unix)]
pub use self::unix::*;

#[cfg(not(any(windows, unix)))]
compile_error!("link-api supports Windows (named pipe) and Unix (socket) systems only");
