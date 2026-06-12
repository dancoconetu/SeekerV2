/// Error types for the SeekerV2 name screening database.
///
/// Every fallible operation in the crate returns [`Result<T>`] which wraps
/// either a success value or one of the [`Error`] variants below.  The
/// design favours descriptive, typed errors over bare strings so that
/// callers can match on specific failure modes (e.g. corrupt data vs.
/// I/O error).
use std::fmt;

/// All error kinds that can arise during database operations.
#[derive(Debug)]
pub enum Error {
    /// Wraps an underlying `std::io::Error` (file open, read, write, mmap, etc.).
    Io(std::io::Error),
    /// The on-disk database file is corrupted, truncated, or has an
    /// invalid magic number / version.
    Corrupt(String),
    /// A requested name or identifier was not present in the database.
    NotFound(String),
    /// An attempt was made to access a record with an identifier that
    /// exceeds the current capacity of the index.
    IndexOutOfBounds(u32),
    /// Serialisation or deserialisation failure via bincode or JSON.
    Serialize(String),
    /// An operation was attempted that requires the database to be
    /// saved to disk first (e.g. mmap recovery on an in-memory-only
    /// database).
    NotSaved,
    /// User-supplied input (name, config, query) failed validation.
    InvalidInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {}", e),
            Error::Corrupt(msg) => write!(f, "Corrupt database: {}", msg),
            Error::NotFound(msg) => write!(f, "Not found: {}", msg),
            Error::IndexOutOfBounds(id) => write!(f, "Index out of bounds: {}", id),
            Error::Serialize(msg) => write!(f, "Serialization error: {}", msg),
            Error::NotSaved => write!(f, "Database not saved yet"),
            Error::InvalidInput(msg) => write!(f, "Invalid input: {}", msg),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            // Delegate to the inner I/O error so callers can inspect the
            // OS-level cause (e.g. `ErrorKind::PermissionDenied`).
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<bincode::Error> for Error {
    fn from(e: bincode::Error) -> Self {
        Error::Serialize(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Serialize(e.to_string())
    }
}

/// Convenience alias for `std::result::Result<T, Error>`.
///
/// This is the primary result type used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;
