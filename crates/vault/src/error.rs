use std::{fmt, io, path::PathBuf};

use crate::{NotePath, Revision};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    /// Not a vault-relative path to a visible `.md` file.
    InvalidPath(String),
    NotFound(NotePath),
    /// A note already exists where one was to be created or moved.
    Exists(NotePath),
    /// The note changed since the caller read it.
    Conflict {
        path: NotePath,
        current: Revision,
    },
    NotUtf8(NotePath),
    Io(PathBuf, io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(path) => write!(f, "not a path to a note in the vault: {path:?}"),
            Self::NotFound(path) => write!(f, "no note at {path}"),
            Self::Exists(path) => write!(f, "a note already exists at {path}"),
            Self::Conflict { path, current } => write!(
                f,
                "{path} changed since it was read; it is now at revision {current}"
            ),
            Self::NotUtf8(path) => write!(f, "{path} is not UTF-8 text"),
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(_, error) => Some(error),
            _ => None,
        }
    }
}
