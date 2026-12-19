use std::{fmt, str::FromStr};

use crate::{Error, Result};

/// A document's path from the vault root, such as `Projects/Orbits/Notes.md`.
///
/// It is a Markdown note if it ends in `.md`, or a web page if it ends in
/// `.html`. Always `/`-separated, with no empty, `.`, `..` or hidden component,
/// so joining one to the root cannot leave the vault.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NotePath(String);

impl NotePath {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        let path = path.into();
        let visible = path.split('/').all(is_visible_name);
        if visible && (path.ends_with(".md") || path.ends_with(".html")) {
            Ok(Self(path))
        } else {
            Err(Error::InvalidPath(path))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is a web page rather than a Markdown note.
    pub fn is_html(&self) -> bool {
        self.0.ends_with(".html")
    }

    /// The name links use: the file name, without `.md` for a note. A web page
    /// keeps its ending, as in `[[Report.html]]`, so it never shares a name with
    /// a note.
    pub fn name(&self) -> &str {
        let file = self.0.rsplit('/').next().unwrap_or(&self.0);
        file.strip_suffix(".md").unwrap_or(file)
    }

    /// The containing folder, or `""` at the vault root.
    pub fn folder(&self) -> &str {
        self.0.rsplit_once('/').map_or("", |(folder, _)| folder)
    }
}

/// A folder's path from the vault root, such as `Projects/Orbits`. The root is `""`.
///
/// Has no empty, `.`, `..` or hidden component, like [`NotePath`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FolderPath(String);

impl FolderPath {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        let path = path.into();
        if path.is_empty() || path.split('/').all(is_visible_name) {
            Ok(Self(path))
        } else {
            Err(Error::InvalidPath(path))
        }
    }

    pub fn root() -> Self {
        Self::default()
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The last component, or `""` for the root.
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or("")
    }

    /// The folder holding this one, or `None` for the root.
    pub fn parent(&self) -> Option<Self> {
        if self.is_root() {
            return None;
        }
        Some(Self(
            self.0.rsplit_once('/').map_or("", |(up, _)| up).to_owned(),
        ))
    }

    /// The folder `name` in this one.
    pub fn folder(&self, name: &str) -> Result<Self> {
        Self::new(self.join(name))
    }

    /// The document called `name` in this folder, where `name` is as
    /// [`NotePath::name`] gives it: one without `.html` is a note.
    pub fn note(&self, name: &str) -> Result<NotePath> {
        if name.ends_with(".html") {
            return NotePath::new(self.join(name));
        }
        NotePath::new(format!("{}.md", self.join(name)))
    }

    /// Whether `path` is this folder or anything inside it, at any depth.
    pub fn holds(&self, path: &str) -> bool {
        self.is_root()
            || path
                .strip_prefix(&self.0)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }

    fn join(&self, name: &str) -> String {
        if self.is_root() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.0)
        }
    }
}

impl fmt::Display for FolderPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_visible_name(part: &str) -> bool {
    !part.is_empty() && !part.starts_with('.') && !part.contains(['\\', '\0', '\n', '\r'])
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
    fn a_web_page_keeps_its_ending_in_its_name() {
        let page = NotePath::new("Work/Report.html").unwrap();
        assert!(page.is_html());
        assert_eq!(page.name(), "Report.html");
        let folder = FolderPath::new("Other").unwrap();
        assert_eq!(
            folder.note(page.name()).unwrap().as_str(),
            "Other/Report.html"
        );
        assert!(!folder.note("Report").unwrap().is_html());
    }

    #[test]
    fn folders_join_split_and_hold() {
        let root = FolderPath::root();
        let deep = root.folder("A").unwrap().folder("B").unwrap();
        assert_eq!(deep.as_str(), "A/B");
        assert_eq!(deep.name(), "B");
        assert_eq!(deep.parent().unwrap().parent(), Some(root.clone()));
        assert_eq!(root.parent(), None);
        assert_eq!(deep.note("x").unwrap().as_str(), "A/B/x.md");
        assert_eq!(root.note("x").unwrap().as_str(), "x.md");
        assert!(deep.holds("A/B/x.md") && deep.holds("A/B") && root.holds("x.md"));
        assert!(!deep.holds("A/Bc/x.md"));
        for bad in ["/", "A/", "/A", "../A", ".git", "A//B"] {
            assert!(FolderPath::new(bad).is_err(), "{bad:?} was accepted");
        }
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
