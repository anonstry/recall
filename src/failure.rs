//! Why a source gave no answer, named as Python named it: agents read these lines.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct SourceError {
    /// The name of the Python exception the same failure raised, such as `OperationalError`.
    pub kind: String,
    pub message: String,
}

impl SourceError {
    pub fn new(kind: &str, message: impl Into<String>) -> SourceError {
        SourceError { kind: kind.to_string(), message: message.into() }
    }

    /// Whether Python's `open_cache` caught it (OperationalError, OSError) to
    /// fall back on the read-only cache.
    pub fn falls_back_to_read_only(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "OperationalError" | "OSError" | "PermissionError" | "FileNotFoundError" | "IsADirectoryError"
        )
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for SourceError {}

impl From<rusqlite::Error> for SourceError {
    fn from(error: rusqlite::Error) -> SourceError {
        SourceError::new(sqlite_error_kind(&error), sqlite_message(&error))
    }
}

impl From<std::io::Error> for SourceError {
    fn from(error: std::io::Error) -> SourceError {
        let kind = match error.kind() {
            std::io::ErrorKind::NotFound => "FileNotFoundError",
            std::io::ErrorKind::PermissionDenied => "PermissionError",
            std::io::ErrorKind::IsADirectory => "IsADirectoryError",
            _ => "OSError",
        };
        let message = match error.raw_os_error() {
            Some(number) => {
                let text = error.to_string();
                let text = text.split(" (os error").next().unwrap_or(&text).to_string();
                format!("[Errno {number}] {text}")
            }
            None => error.to_string(),
        };
        SourceError::new(kind, message)
    }
}

/// The class Python's `sqlite3` module raises for the same result code.
fn sqlite_error_kind(error: &rusqlite::Error) -> &'static str {
    use rusqlite::ErrorCode::*;
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => match failure.code {
            DatabaseCorrupt | NotADatabase => "DatabaseError",
            ConstraintViolation | TypeMismatch => "IntegrityError",
            InternalMalfunction | NotFound => "InternalError",
            OutOfMemory => "MemoryError",
            TooBig => "DataError",
            ApiMisuse | ParameterOutOfRange => "InterfaceError",
            _ => "OperationalError",
        },
        rusqlite::Error::SqlInputError { .. } => "OperationalError",
        _ => "InterfaceError",
    }
}

fn sqlite_message(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.clone(),
        rusqlite::Error::SqliteFailure(failure, None) => failure.to_string(),
        other => other.to_string(),
    }
}

/// Whether SQLite said another connection holds the lock.
pub fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::DatabaseBusy)
}
