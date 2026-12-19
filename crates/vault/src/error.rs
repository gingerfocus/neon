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
    /// A title, agent or source name that cannot be used as a file name or link.
    InvalidName(String),
    /// The note was not published by an agent, so an agent may not change it.
    NotAsset(NotePath),
    /// Asset text must not bring its own front matter; Neon writes it.
    HasFrontMatter,
    /// A page's body is not a whole HTML document.
    NotHtml,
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
            Self::InvalidName(name) => write!(f, "not a usable name: {name:?}"),
            Self::NotAsset(path) => write!(f, "{path} was not published by an agent"),
            Self::HasFrontMatter => write!(f, "leave out the front matter; send only the body"),
            Self::NotHtml => write!(
                f,
                "send a whole HTML document, starting with <!DOCTYPE html> or <html>"
            ),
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
