use crate::{fmt, io};
use vros_rt::Error;

/// VROS calls return their error; there is no per-thread "last error".
pub fn errno() -> io::RawOsError {
    0
}

pub fn is_interrupted(_code: io::RawOsError) -> bool {
    false // no signals
}

pub fn decode_error_kind(code: io::RawOsError) -> io::ErrorKind {
    use io::ErrorKind as K;
    match Error::from_code(code) {
        Some(Error::UnknownCall) => K::Unsupported,
        Some(Error::BadAddress | Error::InvalidArgument | Error::BadHandle | Error::WrongType) => {
            K::InvalidInput
        }
        Some(Error::NotUtf8) => K::InvalidData,
        Some(Error::AccessDenied) => K::PermissionDenied,
        Some(Error::OutOfMemory) => K::OutOfMemory,
        Some(Error::TimedOut) => K::TimedOut,
        Some(Error::LimitReached) => K::QuotaExceeded,
        Some(Error::ShouldWait) => K::WouldBlock,
        Some(Error::PeerClosed) => K::BrokenPipe,
        Some(Error::BufferTooSmall) => K::InvalidInput,
        Some(Error::NotFound) => K::NotFound,
        Some(Error::AlreadyExists) => K::AlreadyExists,
        Some(Error::NotADirectory) => K::NotADirectory,
        Some(Error::IsADirectory) => K::IsADirectory,
        Some(Error::DirectoryNotEmpty) => K::DirectoryNotEmpty,
        Some(Error::NoSpace) => K::StorageFull,
        Some(Error::ReadOnly) => K::ReadOnlyFilesystem,
        Some(Error::Corrupt) => K::InvalidData,
        Some(Error::IoError) => K::Other,
        Some(Error::ConnectionRefused) => K::ConnectionRefused,
        Some(Error::ConnectionReset) => K::ConnectionReset,
        Some(Error::NotConnected) => K::NotConnected,
        Some(Error::AddressInUse) => K::AddrInUse,
        Some(Error::HostUnreachable) => K::HostUnreachable,
        None => K::Uncategorized,
    }
}

pub fn format_error(code: io::RawOsError, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match Error::from_code(code) {
        Some(e) => f.write_str(e.describe()),
        None => write!(f, "unknown error {code}"),
    }
}
