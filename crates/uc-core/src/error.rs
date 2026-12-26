use std::{fmt, io, sync::OnceLock};

pub type VfsResult<T> = Result<T, VfsError>;

/// Error category, used to pick a recovery (retry, skip, fall back) without
/// parsing messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VfsErrorKind {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    NoSpace,
    CrossDevice,
    NotADirectory,
    IsADirectory,
    DirectoryNotEmpty,
    InvalidName,
    InvalidInput,
    Unsupported,
    Cancelled,
    Auth,
    Connection,
    /// The disk was taken out.
    NoDevice,
    Io,
}

/// Cloneable so that one failure can be shown in the UI and kept in a job log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VfsError {
    pub kind: VfsErrorKind,
    pub path: Option<String>,
    pub message: String,
}

impl VfsError {
    pub fn new(kind: VfsErrorKind, message: impl Into<String>) -> Self {
        Self { kind, path: None, message: message.into() }
    }
    pub fn unsupported(what: &str) -> Self {
        Self::new(VfsErrorKind::Unsupported, format!("{what} is not supported here"))
    }
    pub fn cancelled() -> Self {
        Self::new(VfsErrorKind::Cancelled, "cancelled")
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new(VfsErrorKind::Io, message)
    }
    /// Attach a path unless a more specific one is already there.
    pub fn at(mut self, path: impl fmt::Display) -> Self {
        self.path.get_or_insert_with(|| path.to_string());
        self
    }
    pub fn is_cancelled(&self) -> bool {
        self.kind == VfsErrorKind::Cancelled
    }
}

/// Says in the language of the user what a kind of error means. The messages
/// themselves come from systems and servers and are mostly in English.
pub static DESCRIBE: OnceLock<fn(VfsErrorKind) -> Option<String>> = OnceLock::new();

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(p) = &self.path {
            write!(f, "{p}: ")?;
        }
        match DESCRIBE.get().and_then(|d| d(self.kind)) {
            Some(d) if self.kind == VfsErrorKind::Cancelled => f.write_str(&d),
            Some(d) => write!(f, "{d} ({})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for VfsError {}

impl From<io::Error> for VfsError {
    fn from(e: io::Error) -> Self {
        // A VfsError that travelled through an `io::Read`/`Write` keeps its kind.
        if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<VfsError>()) {
            return inner.clone();
        }
        #[cfg(windows)]
        if let Some(kind) = e.raw_os_error().and_then(windows_kind) {
            let mut text = e.to_string();
            if e.raw_os_error() == Some(1314) {
                text += " (symbolic links need an administrator or the developer mode of Windows)";
            }
            return Self::new(kind, text);
        }
        use io::ErrorKind as K;
        let kind = match e.kind() {
            K::NotFound => VfsErrorKind::NotFound,
            K::PermissionDenied | K::ReadOnlyFilesystem => VfsErrorKind::PermissionDenied,
            K::AlreadyExists => VfsErrorKind::AlreadyExists,
            K::StorageFull | K::QuotaExceeded => VfsErrorKind::NoSpace,
            K::CrossesDevices => VfsErrorKind::CrossDevice,
            K::NotADirectory => VfsErrorKind::NotADirectory,
            K::IsADirectory => VfsErrorKind::IsADirectory,
            K::DirectoryNotEmpty => VfsErrorKind::DirectoryNotEmpty,
            K::InvalidFilename => VfsErrorKind::InvalidName,
            K::InvalidInput => VfsErrorKind::InvalidInput,
            K::Unsupported => VfsErrorKind::Unsupported,
            K::ConnectionRefused
            | K::ConnectionReset
            | K::ConnectionAborted
            | K::NotConnected
            | K::BrokenPipe
            | K::TimedOut
            | K::HostUnreachable
            | K::NetworkUnreachable
            | K::StaleNetworkFileHandle => VfsErrorKind::Connection,
            // What a mounted share says when its server is gone.
            _ if HOST_DOWN.is_some() && e.raw_os_error() == HOST_DOWN => VfsErrorKind::Connection,
            _ => VfsErrorKind::Io,
        };
        Self::new(kind, e.to_string())
    }
}

/// `EHOSTDOWN`
const HOST_DOWN: Option<i32> = if cfg!(target_os = "linux") {
    Some(112)
} else if cfg!(target_os = "macos") {
    Some(64)
} else {
    None
};

/// What the standard library has no name for, or a misleading one.
#[cfg(windows)]
fn windows_kind(code: i32) -> Option<VfsErrorKind> {
    Some(match code {
        // Invalid drive, not ready, no such device, not connected.
        15 | 21 | 55 | 433 | 1167 => VfsErrorKind::NoDevice,
        // The server has no such share.
        67 => VfsErrorKind::NotFound,
        // Write protected, blocked by policy, a privilege is missing.
        19 | 1260 | 1314 => VfsErrorKind::PermissionDenied,
        // The server or the way to it.
        51 | 53 | 54 | 59 | 64 | 121 | 1203 | 1222 | 1231 | 1232 | 1236 | 2250 => {
            VfsErrorKind::Connection
        }
        // The server wants to know who we are.
        86 | 1219 | 1244 | 1272 | 1326..=1331 | 1907 | 1909 | 2202 => VfsErrorKind::Auth,
        _ => return None,
    })
}

impl From<VfsError> for io::Error {
    fn from(e: VfsError) -> Self {
        let kind = match e.kind {
            VfsErrorKind::NotFound => io::ErrorKind::NotFound,
            VfsErrorKind::PermissionDenied => io::ErrorKind::PermissionDenied,
            VfsErrorKind::AlreadyExists => io::ErrorKind::AlreadyExists,
            VfsErrorKind::NoSpace => io::ErrorKind::StorageFull,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_survives_io_round_trip() {
        let e = VfsError::cancelled().at("/a");
        assert_eq!(VfsError::from(io::Error::from(e.clone())), e);
    }

    #[test]
    fn unknown_errors_are_no_lost_connection() {
        assert_eq!(VfsError::from(io::Error::other("Failure")).kind, VfsErrorKind::Io);
        let e = VfsError::from(io::Error::from(io::ErrorKind::ConnectionReset));
        assert_eq!(e.kind, VfsErrorKind::Connection);
    }
}
