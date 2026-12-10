//! "File in use" (Phase 7.7): another program holds a file open, so Windows
//! refuses to change it (os error 32 / 33). Said plainly, with a retry,
//! never as "not found".
use std::io;

/// Windows' sharing / lock violation, or an error already marked busy.
pub fn is_in_use(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::ResourceBusy || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
}

/// The message for a file that is open elsewhere.
pub fn message(shown: &str) -> String {
    format!("{shown} is open in another program, so Orchid can't change it. Close it there, then retry.")
}

/// `e` explained for `shown` (a root-relative path): busy files get the
/// plain message and `ResourceBusy`; anything else keeps its kind.
pub fn explain(e: io::Error, shown: &str) -> io::Error {
    if is_in_use(&e) {
        io::Error::new(io::ErrorKind::ResourceBusy, message(shown))
    } else {
        io::Error::new(e.kind(), format!("{shown}: {e}"))
    }
}
