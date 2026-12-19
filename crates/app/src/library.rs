//! What the sidebar shows, and where links lead.

use std::{collections::HashMap, fs, io, ops::Range, path::Path};

use neon_vault::{
    Entry, Error, INBOX, InboxItem, Names, NotePath, PROJECTS, Project, Resolution, Result, Vault,
    links,
};

/// The open vault and what was last read from it.
pub struct Library {
    vault: Vault,
    contents: Contents,
}

/// The vault's contents at one moment, without the notes' text.
pub struct Contents {
    inbox: Vec<InboxItem>,
    projects: Vec<Project>,
    /// Notes outside the inbox and projects, sorted by path.
    others: Vec<Entry>,
    names: Names,
}

/// Where following a link leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Note(NotePath),
    /// Several notes have the name; sorted.
    Choose(Vec<NotePath>),
    /// No note has the name. This is where it would go: beside the note that
    /// links to it, or from the root if the link names a folder.
    New(NotePath),
}

/// A link in the text, for drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Byte range of the whole link.
    pub range: Range<usize>,
    /// Whether it names exactly one note.
    pub resolves: bool,
}

impl Library {
    /// Opens a vault, making the folder, `Inbox/` and `Projects/` if needed.
    pub fn open(root: &Path) -> Result<Self> {
        let vault = Vault::open(root)?;
        ensure_folder(&vault, INBOX)?;
        ensure_folder(&vault, PROJECTS)?;
        let contents = Contents::read(&vault)?;
        Ok(Self { vault, contents })
    }

    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    pub fn inbox(&self) -> &[InboxItem] {
        &self.contents.inbox
    }

    pub fn projects(&self) -> &[Project] {
        &self.contents.projects
    }

    pub fn others(&self) -> &[Entry] {
        &self.contents.others
    }

    /// Reads the vault again. Returns whether anything listed changed.
    pub fn refresh(&mut self) -> Result<bool> {
        Ok(self.replace(Contents::read(&self.vault)?))
    }

    /// Takes newly read contents, so a large vault can be read off the main
    /// thread. Returns whether anything listed changed.
    pub fn replace(&mut self, fresh: Contents) -> bool {
        let old = &self.contents;
        let changed = fresh.inbox != old.inbox
            || fresh.projects != old.projects
            || fresh.others != old.others
            || fresh.names.paths() != old.names.paths();
        self.contents = fresh;
        changed
    }

    /// Where the link at byte `offset` of `text` leads, if there is one. `from` is
    /// the note holding the text.
    pub fn follow(
        &self,
        from: &NotePath,
        text: &str,
        offset: usize,
    ) -> Option<(Range<usize>, Target)> {
        follow_in(&self.contents.names, from, text, offset)
    }

    /// Every link in `text`, in order.
    pub fn spans(&self, text: &str) -> Vec<Span> {
        spans_in(&self.contents.names, text)
    }

    /// What to write between `[[` and `]]` for each note whose name contains
    /// `typed`, ignoring case: names starting with it first, then by name. A name
    /// that several notes share is given as its path without `.md`.
    pub fn complete(&self, typed: &str, limit: usize) -> Vec<String> {
        complete_in(&self.contents.names, typed, limit)
    }
}

/// Creates `name` in the vault if it is missing. Refuses anything else that is
/// there, including a symlink, since notes must stay inside the vault.
fn ensure_folder(vault: &Vault, name: &str) -> Result<()> {
    let path = vault.root().join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => {
            let message = format!("{name} must be a folder, not a file or a symlink");
            Err(Error::Io(path, io::Error::other(message)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&path).map_err(|error| Error::Io(path, error))
        }
        Err(error) => Err(Error::Io(path, error)),
    }
}

impl Contents {
    pub fn read(vault: &Vault) -> Result<Self> {
        let entries = vault.list()?;
        Ok(Self {
            inbox: vault.inbox()?,
            projects: vault.projects()?,
            others: entries
                .iter()
                .filter(|entry| is_other(entry.path.as_str()))
                .cloned()
                .collect(),
            names: Names::new(entries.into_iter().map(|entry| entry.path).collect()),
        })
    }
}

/// Whether a note belongs in the sidebar's "others": not under `Inbox/`, and not
/// under a project. A note directly in `Projects/` belongs to no project.
fn is_other(path: &str) -> bool {
    let in_inbox = path
        .strip_prefix(INBOX)
        .is_some_and(|rest| rest.starts_with('/'));
    let in_project = path
        .strip_prefix(PROJECTS)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| rest.contains('/'));
    !in_inbox && !in_project
}

fn follow_in(
    names: &Names,
    from: &NotePath,
    text: &str,
    offset: usize,
) -> Option<(Range<usize>, Target)> {
    let found = links(text);
    let link = found
        .iter()
        .find(|link| link.range.start <= offset && offset < link.range.end)
        .or_else(|| {
            found.iter().find(|link| {
                link.range.end == offset && !found.iter().any(|next| next.range.start == offset)
            })
        })?;
    let target = if link.target.is_empty() {
        Target::Note(from.clone())
    } else {
        match names.resolve(&link.target) {
            Resolution::Found(path) => Target::Note(path),
            Resolution::Ambiguous(paths) => Target::Choose(paths),
            Resolution::Missing => Target::New(new_note(from, &link.target)?),
        }
    };
    Some((link.range.clone(), target))
}

/// Where a link to a note that does not exist would create it.
fn new_note(from: &NotePath, target: &str) -> Option<NotePath> {
    let stem = strip_md(target.trim());
    let last = stem.rsplit('/').next().unwrap_or(stem);
    if looks_like_other_file(last) {
        return None;
    }
    let cleaned = stem
        .split('/')
        .map(clean_name)
        .collect::<Vec<_>>()
        .join("/");
    let path = if stem.contains('/') || from.folder().is_empty() {
        format!("{cleaned}.md")
    } else {
        format!("{}/{cleaned}.md", from.folder())
    };
    NotePath::new(path).ok()
}

/// `name` without a trailing `.md` in any case.
fn strip_md(name: &str) -> &str {
    match name.len().checked_sub(3).and_then(|at| name.get(at..)) {
        Some(ending) if ending.eq_ignore_ascii_case(".md") => &name[..name.len() - 3],
        _ => name,
    }
}

/// Whether a file name ends in an extension that is not `.md`: two to five ASCII
/// letters and digits, with at least one letter.
fn looks_like_other_file(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    (2..=5).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
        && !ext.eq_ignore_ascii_case("md")
}

/// `name` with characters that file names cannot hold replaced by spaces, and
/// runs of whitespace collapsed.
fn clean_name(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| {
            if c.is_control() || ":*?\"<>\\".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn spans_in(names: &Names, text: &str) -> Vec<Span> {
    links(text)
        .into_iter()
        .map(|link| {
            let resolves = link.target.is_empty()
                || matches!(names.resolve(&link.target), Resolution::Found(_));
            Span {
                range: link.range,
                resolves,
            }
        })
        .collect()
}

fn complete_in(names: &Names, typed: &str, limit: usize) -> Vec<String> {
    let typed = typed.trim().to_lowercase();
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for path in names.paths() {
        *name_counts.entry(path.name().to_lowercase()).or_default() += 1;
    }
    let by_path = typed.contains('/');

    let mut found: Vec<(bool, String, String)> = names
        .paths()
        .iter()
        .filter_map(|path| {
            let without_md = path.as_str().strip_suffix(".md").unwrap_or(path.as_str());
            let (key, shown) = if by_path {
                (without_md.to_lowercase(), without_md.to_owned())
            } else {
                let lower = path.name().to_lowercase();
                let shared = name_counts.get(&lower).is_some_and(|&count| count > 1);
                let shown = if shared { without_md } else { path.name() };
                (lower, shown.to_owned())
            };
            key.contains(&typed)
                .then(|| (!key.starts_with(&typed), shown.to_lowercase(), shown))
        })
        .collect();
    found.sort();
    found.dedup_by(|a, b| a.2 == b.2);
    found
        .into_iter()
        .take(limit)
        .map(|(_, _, shown)| shown)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn path(text: &str) -> NotePath {
        NotePath::new(text).unwrap()
    }

    fn names(paths: &[&str]) -> Names {
        Names::new(paths.iter().map(|p| path(p)).collect())
    }

    /// The fixture most link tests use: one unique name and one shared name.
    fn sample() -> Names {
        names(&[
            "Kamio.md",
            "Work/Kamio.md",
            "Projects/Orbits/Two bodies.md",
            "Journal/Kamio notes.md",
        ])
    }

    #[test]
    fn follow_finds_the_link_under_the_offset() {
        let text = "see [[Two bodies]] now";
        let from = path("Top.md");
        let expected = Target::Note(path("Projects/Orbits/Two bodies.md"));
        assert_eq!(
            follow_in(&sample(), &from, text, 6),
            Some((4..18, expected.clone()))
        );
        assert_eq!(
            follow_in(&sample(), &from, text, 4),
            Some((4..18, expected.clone()))
        );
        assert_eq!(
            follow_in(&sample(), &from, text, 18),
            Some((4..18, expected))
        );
        assert_eq!(follow_in(&sample(), &from, text, 19), None);
        assert_eq!(follow_in(&sample(), &from, text, 3), None);
    }

    #[test]
    fn end_of_a_link_loses_to_a_link_starting_there() {
        let text = "[[Kamio]][[Two bodies]]";
        let target = follow_in(&sample(), &path("Top.md"), text, 9).map(|(_, target)| target);
        assert_eq!(
            target,
            Some(Target::Note(path("Projects/Orbits/Two bodies.md")))
        );
    }

    #[test]
    fn heading_only_link_leads_to_its_own_note() {
        let from = path("Projects/Orbits/Notes.md");
        let found = follow_in(&sample(), &from, "[[#Orbits]]", 3);
        assert_eq!(found, Some((0..11, Target::Note(from))));
    }

    #[test]
    fn shared_name_leads_to_a_choice() {
        let shared = names(&["Work/Kamio.md", "Home/Kamio.md"]);
        let found = follow_in(&shared, &path("Top.md"), "[[Kamio]]", 2);
        assert_eq!(
            found.map(|(_, target)| target),
            Some(Target::Choose(vec![
                path("Home/Kamio.md"),
                path("Work/Kamio.md")
            ]))
        );
    }

    #[test]
    fn missing_note_leads_to_where_it_would_go() {
        let from = path("Projects/Orbits/Notes.md");
        let found = follow_in(&sample(), &from, "[[Nope]]", 2);
        assert_eq!(
            found.map(|(_, target)| target),
            Some(Target::New(path("Projects/Orbits/Nope.md")))
        );
    }

    #[test]
    fn new_note_goes_beside_the_linking_note_or_from_the_root() {
        let beside = path("Projects/Orbits/Notes.md");
        let root = path("Top.md");
        assert_eq!(
            new_note(&beside, "Nope"),
            Some(path("Projects/Orbits/Nope.md"))
        );
        assert_eq!(new_note(&root, "Nope"), Some(path("Nope.md")));
        assert_eq!(new_note(&beside, "Work/Nope"), Some(path("Work/Nope.md")));
        assert_eq!(
            new_note(&beside, "Projects/Two"),
            Some(path("Projects/Two.md"))
        );
    }

    #[test]
    fn new_note_does_not_double_the_extension() {
        let from = path("Top.md");
        assert_eq!(new_note(&from, "Nope.md"), Some(path("Nope.md")));
        assert_eq!(new_note(&from, "Nope.MD"), Some(path("Nope.md")));
    }

    #[test]
    fn new_note_replaces_characters_file_names_cannot_hold() {
        let from = path("Top.md");
        assert_eq!(new_note(&from, "a:b?c"), Some(path("a b c.md")));
        assert_eq!(
            new_note(&from, "  spaced   \t name "),
            Some(path("spaced name.md"))
        );
    }

    #[test]
    fn new_note_refuses_other_kinds_of_file_and_unusable_names() {
        let from = path("Top.md");
        assert_eq!(new_note(&from, "photo.png"), None);
        assert_eq!(new_note(&from, "PHOTO.JPG"), None);
        assert_eq!(new_note(&from, "../escape"), None);
        assert_eq!(new_note(&from, ".md"), None);
        assert_eq!(new_note(&from, "Folder/"), None);
    }

    #[test]
    fn short_or_digit_only_extensions_are_still_note_names() {
        let from = path("Top.md");
        assert_eq!(new_note(&from, "v1.2"), Some(path("v1.2.md")));
        assert_eq!(new_note(&from, "Plan.123"), Some(path("Plan.123.md")));
    }

    #[test]
    fn spans_mark_links_that_name_one_note() {
        let text = "[[Kamio]] [[Nope]] [[#x]] [[Two bodies]] [[Kamio#H]]";
        let resolves: Vec<bool> = spans_in(&sample(), text)
            .into_iter()
            .map(|span| span.resolves)
            .collect();
        assert_eq!(resolves, [true, false, true, true, true]);
        let shared = spans_in(&names(&["Work/Kamio.md", "Home/Kamio.md"]), "[[Kamio]]");
        assert!(!shared[0].resolves);
        let spans = spans_in(&sample(), text);
        assert_eq!(&text[spans[4].range.clone()], "[[Kamio#H]]");
        assert_eq!(spans[0].range, 0..9);
    }

    #[test]
    fn empty_typed_text_lists_every_name_sorted() {
        assert_eq!(
            complete_in(&sample(), "", 100),
            ["Kamio", "Kamio notes", "Two bodies", "Work/Kamio"]
        );
    }

    #[test]
    fn names_starting_with_the_typed_text_come_first() {
        let names = names(&["Zeta kamio.md", "Kamio.md"]);
        assert_eq!(complete_in(&names, "kam", 10), ["Kamio", "Zeta kamio"]);
    }

    #[test]
    fn typed_text_ignores_case_and_surrounding_spaces() {
        assert_eq!(
            complete_in(&sample(), "  KAM ", 10),
            complete_in(&sample(), "kam", 10)
        );
    }

    #[test]
    fn typed_slash_matches_paths_and_gives_the_path() {
        assert_eq!(
            complete_in(&sample(), "orbits/two", 10),
            ["Projects/Orbits/Two bodies"]
        );
    }

    #[test]
    fn completion_stops_at_the_limit() {
        assert_eq!(complete_in(&sample(), "", 2).len(), 2);
        assert!(complete_in(&sample(), "", 0).is_empty());
    }

    #[test]
    fn other_folders_are_not_others() {
        assert!(!is_other("Inbox/a.md"));
        assert!(!is_other("Projects/Orbits/a.md"));
        assert!(is_other("Projects/a.md"));
        assert!(is_other("Topics/a.md"));
        assert!(is_other("Inboxes/a.md"));
        assert!(is_other("a.md"));
    }

    #[test]
    fn open_creates_inbox_and_projects() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        assert!(dir.path().join("Inbox").is_dir());
        assert!(dir.path().join("Projects").is_dir());
        assert!(library.inbox().is_empty());
    }

    #[test]
    fn open_refuses_a_file_named_inbox() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Inbox"), "not a folder").unwrap();
        let error = Library::open(dir.path()).err().expect("open should refuse");
        assert!(matches!(error, Error::Io(..)), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn open_refuses_a_symlink_named_projects() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        symlink(elsewhere.path(), dir.path().join("Projects")).unwrap();
        let error = Library::open(dir.path()).err().expect("open should refuse");
        assert!(matches!(error, Error::Io(..)), "{error:?}");
    }

    #[test]
    fn open_lists_only_notes_outside_inbox_and_projects_as_others() {
        let dir = tempfile::tempdir().unwrap();
        for note in [
            "Loose.md",
            "Inbox/a.md",
            "Projects/Orbits/n.md",
            "Projects/top.md",
            "Topics/x.md",
        ] {
            let file = dir.path().join(note);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "text").unwrap();
        }
        let library = Library::open(dir.path()).unwrap();
        let others: Vec<&str> = library.others().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(others, ["Loose.md", "Projects/top.md", "Topics/x.md"]);
        assert_eq!(library.projects().len(), 1);
        assert_eq!(library.inbox().len(), 1);
    }

    #[test]
    fn refresh_reports_only_real_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = Library::open(dir.path()).unwrap();
        assert!(!library.refresh().unwrap());

        fs::write(dir.path().join("New.md"), "text").unwrap();
        assert!(library.refresh().unwrap());
        assert!(library.others().iter().any(|e| e.path.as_str() == "New.md"));
        assert!(!library.refresh().unwrap());
    }

    #[test]
    fn refresh_sees_new_names_for_links() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = Library::open(dir.path()).unwrap();
        fs::write(dir.path().join("Kamio.md"), "text").unwrap();
        library.refresh().unwrap();
        let from = path("Top.md");
        let found = library.follow(&from, "[[Kamio]]", 2).map(|(_, t)| t);
        assert_eq!(found, Some(Target::Note(path("Kamio.md"))));
    }
}
