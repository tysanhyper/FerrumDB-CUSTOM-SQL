use std::fmt;

/// Unified error type for all FerrumDB layers (Storage, Index, SQL, Execution).
#[derive(Debug)]
pub enum DbError {
    Io(std::io::Error),
    Serialization(String),
    Storage(String),
    Syntax(String),
    Execution(String),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::Io(e) => write!(f, "I/O error: {e}"),
            DbError::Serialization(msg) => write!(f, "Serialization error: {msg}"),
            DbError::Storage(msg) => write!(f, "Storage error: {msg}"),
            DbError::Syntax(msg) => write!(f, "SQL syntax error: {msg}"),
            DbError::Execution(msg) => write!(f, "Execution error: {msg}"),
        }
    }
}

impl std::error::Error for DbError {}

impl From<std::io::Error> for DbError {
    fn from(err: std::io::Error) -> Self {
        DbError::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, DbError>;
