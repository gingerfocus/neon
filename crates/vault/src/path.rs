use std::{fmt, str::FromStr};

use crate::{Error, Result};

/// A note's path from the vault root, such as `Projects/Orbits/Notes.md`.
///
/// Always `/`-separated and ending in `.md`, with no empty, `.`, `..` or hidden
/// component, so joining one to the root cannot leave the vault.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NotePath(String);

impl NotePath {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        let path = path.into();
        let visible = path.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && !part.contains(['\\', '\0', '\n', '\r'])
        });
        if visible && path.ends_with(".md") {
            Ok(Self(path))
        } else {
            Err(Error::InvalidPath(path))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name links use: the file name without `.md`.
    pub fn name(&self) -> &str {
        let file = self.0.rsplit('/').next().unwrap_or(&self.0);
        file.strip_suffix(".md").unwrap_or(file)
    }

    /// The containing folder, or `""` at the vault root.
    pub fn folder(&self) -> &str {
        self.0.rsplit_once('/').map_or("", |(folder, _)| folder)
    }
}

impl fmt::Display for NotePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for NotePath {
    type Err = Error;
    fn from_str(path: &str) -> Result<Self> {
        Self::new(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_into_name_and_folder() {
        let path = NotePath::new("Projects/Orbits/Two bodies.md").unwrap();
        assert_eq!(
            (path.name(), path.folder()),
            ("Two bodies", "Projects/Orbits")
        );
        let path = NotePath::new("Top.md").unwrap();
        assert_eq!((path.name(), path.folder()), ("Top", ""));
    }

    #[test]
    fn refuses_paths_that_leave_or_hide_in_the_vault() {
        for bad in [
            "",
            ".md",
            "/a.md",
            "../a.md",
            "a/../b.md",
            "./a.md",
            "a//b.md",
            "a\\b.md",
            ".obsidian/a.md",
            "a/.priv.md",
            "a.txt",
            "a",
            "a\0.md",
            "a\n.md",
        ] {
            assert!(NotePath::new(bad).is_err(), "{bad:?} was accepted");
        }
    }
}
