use std::fmt;
use std::io;
use std::path::PathBuf;

/// Crate-wide result alias backed by [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Typed application error with user-readable `Display`.
#[derive(Debug)]
pub enum Error {
    Io {
        path: Option<PathBuf>,
        source: io::Error,
    },
    InvalidPath {
        path: PathBuf,
        reason: String,
    },
    Cancelled,
    AlreadyExists {
        path: PathBuf,
    },
    Portal {
        message: String,
    },
    Image {
        path: PathBuf,
        message: String,
    },
    Config {
        message: String,
    },
}

impl Error {
    pub fn io(source: io::Error) -> Self {
        Self::Io { path: None, source }
    }

    pub fn io_path(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }

    pub fn invalid_path(path: impl Into<PathBuf>, reason: impl Into<String>) -> Self {
        Self::InvalidPath {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub fn portal(message: impl Into<String>) -> Self {
        Self::Portal {
            message: message.into(),
        }
    }

    pub fn image(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::Image {
            path: path.into(),
            message: message.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::Config {
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                path: Some(path),
                source,
            } => write!(f, "{}: {source}", path.display()),
            Self::Io { path: None, source } => write!(f, "{source}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "Invalid path {}: {reason}", path.display())
            }
            Self::Cancelled => write!(f, "Operation cancelled"),
            Self::AlreadyExists { path } => write!(f, "Already exists: {}", path.display()),
            Self::Portal { message } => write!(f, "Portal error: {message}"),
            Self::Image { path, message } => {
                write!(f, "Image error for {}: {message}", path.display())
            }
            Self::Config { message } => write!(f, "Configuration error: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::io(source)
    }
}
