//! Making, moving and renaming notes and folders without breaking links.

use std::{
    collections::HashMap,
    fs,
    io::{self, ErrorKind},
    ops::Range,
};

use crate::{
    Error, FolderPath, INBOX, Index, Kind, Link, Names, Note, NotePath, Resolution, Result, Vault,
    front_matter,
    inbox::note_links,
    vault::{io_at, same_file, sync_parent},
};

/// What a move did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Each note that moved: where it was and where it is.
    pub notes: Vec<(NotePath, NotePath)>,
    /// Notes whose links were rewritten, at their new paths, sorted.
    pub relinked: Vec<NotePath>,
    /// Notes that still have a broken link because they changed meanwhile or
    /// could not be written, at their new paths, sorted.
    pub not_relinked: Vec<NotePath>,
}

impl Vault {
    /// Makes a folder and any folders above it. Succeeds if it already exists.
    pub fn create_folder(&self, folder: &FolderPath) -> Result<()> {
        let _lock = self.lock()?;
        if !self.checked_folder(folder)? {
            let dir = self.root().join(folder.as_str());
            fs::create_dir_all(&dir).map_err(io_at(&dir))?;
        }
        Ok(())
    }

    /// Moves or renames a note, then rewrites every link that led to it and no
    /// longer does. Never replaces a file.
    pub fn move_note(&self, from: &NotePath, to: &NotePath) -> Result<Moved> {
        if from == to {
            self.read(from)?;
            return Ok(Moved::default());
        }
        // The links are read before the move, so each one can be checked
        // against the names it had. The lock keeps other writers out meanwhile.
        let (before, after) = {
            let _lock = self.lock()?;
            let before = Index::build(self)?;
            self.rename_locked(from, to)?;
            // The move stands even if this fails: a page is also known by its text.
            let _ = self.pages_moved_locked(&[(from.clone(), to.clone())]);
            (before, self.names_after())
        };
        Ok(self.relink(before, after, vec![(from.clone(), to.clone())]))
    }

    /// Moves or renames a folder with everything in it, then rewrites the links
    /// that would break. Never replaces or merges into a folder.
    pub fn move_folder(&self, from: &FolderPath, to: &FolderPath) -> Result<Moved> {
        // The Inbox is where agents publish, so it cannot be moved away.
        if from.is_root() || to.is_root() || from.as_str() == INBOX {
            return Err(Error::InvalidPath(from.to_string()));
        }
        if from == to {
            return Ok(Moved::default());
        }
        // Folder names are compared without case, as the file system may.
        if to
            .as_str()
            .to_lowercase()
            .starts_with(&format!("{}/", from.as_str().to_lowercase()))
        {
            return Err(Error::InvalidPath(to.to_string()));
        }
        let from_dir = self.root().join(from.as_str());
        let to_dir = self.root().join(to.as_str());
        let case_only = from.as_str().to_lowercase() == to.as_str().to_lowercase();
        let (before, after, notes) = {
            let _lock = self.lock()?;
            if !self.checked_folder(from)? {
                return Err(Error::Io(from_dir, io::Error::from(ErrorKind::NotFound)));
            }
            // Checked before the target, so a symlink on the way is always refused.
            let parent = to.parent().unwrap_or_default();
            let parent_exists = self.checked_folder(&parent)?;
            let from_meta = fs::symlink_metadata(&from_dir).map_err(io_at(&from_dir))?;
            // POSIX rename(2) would silently replace an empty folder, so the
            // target must be checked first. A case-only change is the same folder.
            match fs::symlink_metadata(&to_dir) {
                Ok(meta) if case_only && same_file(&meta, &from_meta) => {}
                Ok(_) => {
                    let error = io::Error::from(ErrorKind::AlreadyExists);
                    return Err(Error::Io(to_dir, error));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(io_at(&to_dir)(error)),
            }
            let before = Index::build(self)?;
            let notes = self
                .list()?
                .into_iter()
                .filter(|entry| from.holds(entry.path.as_str()))
                .map(|entry| -> Result<(NotePath, NotePath)> {
                    let rest = &entry.path.as_str()[from.as_str().len()..];
                    let new = NotePath::new(format!("{to}{rest}"))?;
                    Ok((entry.path, new))
                })
                .collect::<Result<Vec<_>>>()?;
            if !parent_exists {
                let dir = self.root().join(parent.as_str());
                fs::create_dir_all(&dir).map_err(io_at(&dir))?;
            }
            fs::rename(&from_dir, &to_dir).map_err(io_at(&to_dir))?;
            sync_parent(&to_dir);
            let _ = self.pages_moved_locked(&notes);
            (before, self.names_after(), notes)
        };
        Ok(self.relink(before, after, notes))
    }

    /// Whether the folder exists. Every part of its path that exists must be a
    /// real folder, so a symlink or a file on the way is refused. A folder that
    /// does not exist yet is `Ok(false)`, not an error.
    fn checked_folder(&self, folder: &FolderPath) -> Result<bool> {
        let mut current = self.root().to_path_buf();
        for part in folder.as_str().split('/').filter(|part| !part.is_empty()) {
            current.push(part);
            match fs::symlink_metadata(&current) {
                // `symlink_metadata` does not follow links, so a symlink is not a dir.
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(Error::InvalidPath(folder.to_string())),
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(io_at(&current)(error)),
            }
        }
        Ok(true)
    }

    /// Every note's path now, for resolving links after a move. `None` if the
    /// vault cannot be listed, so the caller reports the notes instead.
    fn names_after(&self) -> Option<Names> {
        let paths = self.list().ok()?.into_iter().map(|entry| entry.path);
        Some(Names::new(paths.collect()))
    }

    /// Rewrites the links that a move broke. `before` was read before the move
    /// and `notes` are the moved notes, old path then new. Each note is saved
    /// at its new path, against the revision it was read at.
    fn relink(
        &self,
        before: Index,
        after: Option<Names>,
        mut notes: Vec<(NotePath, NotePath)>,
    ) -> Moved {
        let map: HashMap<NotePath, NotePath> = notes.iter().cloned().collect();
        let here = |path: &NotePath| map.get(path).cloned().unwrap_or_else(|| path.clone());
        let mut relinked = Vec::new();
        let mut not_relinked = Vec::new();
        for note in before.notes() {
            let new_path = here(&note.path);
            let Some(after) = after.as_ref() else {
                not_relinked.push(new_path);
                continue;
            };
            let (edits, complete) = link_edits(&before, after, note, &here);
            let mut failed = !complete;
            if !edits.is_empty() {
                let text = apply(&note.text, &edits);
                // A save that fails leaves the note as it was. The move still stands.
                match self.save(&new_path, &text, &note.revision) {
                    Ok(_) => relinked.push(new_path.clone()),
                    Err(_) => failed = true,
                }
            }
            if failed {
                not_relinked.push(new_path);
            }
        }
        relinked.sort();
        not_relinked.sort();
        notes.sort_by(|a, b| a.0.cmp(&b.0));
        Moved {
            notes,
            relinked,
            not_relinked,
        }
    }
}

/// The edits that make a note's links name their targets after a move, and
/// whether every broken link got one. A link that did not resolve before, or
/// has no target such as `[[#Heading]]`, is left alone.
fn link_edits(
    before: &Index,
    after: &Names,
    note: &Note,
    here: &impl Fn(&NotePath) -> NotePath,
) -> (Vec<(Range<usize>, String)>, bool) {
    let mut edits = Vec::new();
    let mut complete = true;
    for link in note_links(note) {
        if link.target.is_empty() {
            continue;
        }
        let Resolution::Found(old) = before.resolve(&link.target) else {
            continue;
        };
        let wanted = here(&old);
        if matches!(after.resolve(&link.target), Resolution::Found(ref found) if *found == wanted) {
            continue;
        }
        match spelling(after, &wanted) {
            Some(text) => edits.push((target_span(&note.text, &link), in_text(note, text))),
            None => complete = false,
        }
    }
    (edits, complete)
}

/// How a link can name `path` so that it resolves to that note: its bare name
/// if that works, else its path from the root. `None` if neither can be
/// written in a link.
fn spelling(names: &Names, path: &NotePath) -> Option<String> {
    let full = path.as_str().strip_suffix(".md").unwrap_or(path.as_str());
    [path.name(), full]
        .into_iter()
        .find(|&text| {
            !text.contains(['[', ']', '#', '^', '|'])
                && matches!(names.resolve(text), Resolution::Found(ref found) if found == path)
        })
        .map(str::to_owned)
}

/// `text` as it must be written in the note: a comment's sources are a quoted
/// scalar, so its characters are escaped the way front matter escapes them.
fn in_text(note: &Note, text: String) -> String {
    if note.path.kind() != Kind::Markdown {
        front_matter::for_comment(&front_matter::escape(&text))
    } else {
        text
    }
}

/// The bytes of a link's target, without the spaces around it. It is found by
/// the same rules as the link parser: the alias starts at the first `|`, unless
/// a `\` escapes it, and the heading at the first `#`.
fn target_span(text: &str, link: &Link) -> Range<usize> {
    let open = if link.embed { 3 } else { 2 };
    let start = link.range.start + open;
    let inner = &text[start..link.range.end - 2];
    let mut target = match inner.find('|') {
        Some(bar) if inner[..bar].ends_with('\\') => &inner[..bar - 1],
        Some(bar) => &inner[..bar],
        None => inner,
    };
    if let Some(hash) = target.find('#') {
        target = &target[..hash];
    }
    let lead = target.len() - target.trim_start().len();
    (start + lead)..(start + lead + target.trim().len())
}

/// `text` with each edit's range replaced. Edits are in order and do not overlap.
fn apply(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, new) in edits {
        out.push_str(&text[at..range.start]);
        out.push_str(new);
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        os::unix::fs::symlink,
        time::{Duration, SystemTime},
    };

    use tempfile::TempDir;

    use super::*;

    fn np(path: &str) -> NotePath {
        NotePath::new(path).expect("valid note path")
    }

    fn fp(path: &str) -> FolderPath {
        FolderPath::new(path).expect("valid folder path")
    }

    fn open() -> (TempDir, Vault) {
        let dir = tempfile::tempdir().expect("temp dir");
        let vault = Vault::open(dir.path()).expect("open vault");
        (dir, vault)
    }

    fn put(vault: &Vault, path: &str, text: &str) {
        vault.create(&np(path), text).expect("create");
    }

    fn text(vault: &Vault, path: &str) -> String {
        vault.read(&np(path)).expect("read").text
    }

    fn names(vault: &Vault) -> Vec<String> {
        vault
            .list()
            .expect("list")
            .into_iter()
            .map(|entry| entry.path.to_string())
            .collect()
    }

    /// A vault holding `folder`, a symlink to a directory outside it.
    fn linked() -> (TempDir, TempDir, Vault) {
        let outside = tempfile::tempdir().expect("outside dir");
        let (dir, vault) = open();
        symlink(outside.path(), dir.path().join("folder")).expect("symlink folder");
        (dir, outside, vault)
    }

    #[test]
    fn rename_relinks_plain_heading_alias_and_embed_links() {
        let (_dir, vault) = open();
        put(&vault, "A.md", "# A");
        put(
            &vault,
            "B.md",
            "[[A]] [[A#Intro]] [[A|the a]] ![[A]] [[A#^blk|x]]",
        );
        let moved = vault
            .move_note(&np("A.md"), &np("Renamed.md"))
            .expect("move");
        assert_eq!(moved.notes, [(np("A.md"), np("Renamed.md"))]);
        assert_eq!(moved.relinked, [np("B.md")]);
        assert!(moved.not_relinked.is_empty());
        assert_eq!(
            text(&vault, "B.md"),
            "[[Renamed]] [[Renamed#Intro]] [[Renamed|the a]] ![[Renamed]] [[Renamed#^blk|x]]"
        );
    }

    #[test]
    fn moving_to_another_folder_keeps_bare_links_and_their_mtime() {
        let (dir, vault) = open();
        put(&vault, "Old/Name.md", "body");
        put(&vault, "Other.md", "[[Name]]");
        put(&vault, "Second.md", "[[Old/Name]]");
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        File::options()
            .write(true)
            .open(dir.path().join("Other.md"))
            .expect("open")
            .set_modified(old)
            .expect("set mtime");
        let moved = vault
            .move_note(&np("Old/Name.md"), &np("New/Name.md"))
            .expect("move");
        assert_eq!(moved.relinked, [np("Second.md")]);
        assert_eq!(text(&vault, "Other.md"), "[[Name]]");
        assert_eq!(text(&vault, "Second.md"), "[[Name]]");
        let mtime = fs::metadata(dir.path().join("Other.md"))
            .expect("metadata")
            .modified()
            .expect("mtime");
        assert_eq!(mtime, old);
    }

    #[test]
    fn move_that_makes_a_bare_name_ambiguous_writes_the_path() {
        let (_dir, vault) = open();
        put(&vault, "Work/Kamio.md", "x");
        put(&vault, "Loose.md", "y");
        put(&vault, "Ref.md", "[[Kamio]]");
        let moved = vault
            .move_note(&np("Loose.md"), &np("Archive/Kamio.md"))
            .expect("move");
        assert_eq!(moved.relinked, [np("Ref.md")]);
        assert_eq!(text(&vault, "Ref.md"), "[[Work/Kamio]]");
    }

    #[test]
    fn links_between_notes_in_one_moved_folder_are_fixed() {
        let (_dir, vault) = open();
        put(&vault, "Old/A.md", "[[B]] [[Old/B]] [[B#x]]");
        put(&vault, "Old/B.md", "[[A]]");
        let moved = vault
            .move_folder(&fp("Old"), &fp("New"))
            .expect("move folder");
        assert_eq!(
            moved.notes,
            [
                (np("Old/A.md"), np("New/A.md")),
                (np("Old/B.md"), np("New/B.md")),
            ]
        );
        assert_eq!(moved.relinked, [np("New/A.md")]);
        assert_eq!(text(&vault, "New/A.md"), "[[B]] [[B]] [[B#x]]");
        assert_eq!(text(&vault, "New/B.md"), "[[A]]");
    }

    #[test]
    fn a_moved_note_relinks_its_own_links() {
        let (_dir, vault) = open();
        put(&vault, "Old/Self.md", "[[Self]] [[Old/Self#Top]]");
        vault
            .move_note(&np("Old/Self.md"), &np("Elsewhere/Self.md"))
            .expect("move");
        assert_eq!(text(&vault, "Elsewhere/Self.md"), "[[Self]] [[Self#Top]]");
    }

    #[test]
    fn unresolved_and_ambiguous_links_are_left_alone() {
        let (_dir, vault) = open();
        put(&vault, "X/Dup.md", "x");
        put(&vault, "Y/Dup.md", "y");
        put(&vault, "Old/B.md", "b");
        put(
            &vault,
            "A.md",
            "[[Missing]] [[Old/Missing]] [[Dup]] [[#Top]]",
        );
        let moved = vault
            .move_note(&np("Old/B.md"), &np("New/B.md"))
            .expect("move");
        assert!(moved.relinked.is_empty());
        assert_eq!(
            text(&vault, "A.md"),
            "[[Missing]] [[Old/Missing]] [[Dup]] [[#Top]]"
        );
    }

    #[test]
    fn links_in_code_are_not_rewritten() {
        let (_dir, vault) = open();
        put(&vault, "Old/B.md", "b");
        let body = "```\n[[Old/B]]\n```\n`[[Old/B]]` [[Old/B]]";
        put(&vault, "A.md", body);
        vault
            .move_note(&np("Old/B.md"), &np("New/B.md"))
            .expect("move");
        assert_eq!(
            text(&vault, "A.md"),
            "```\n[[Old/B]]\n```\n`[[Old/B]]` [[B]]"
        );
    }

    #[test]
    fn existing_file_or_empty_folder_target_is_refused() {
        let (dir, vault) = open();
        put(&vault, "Old/B.md", "b");
        fs::write(dir.path().join("Plain"), "file").expect("write file");
        vault.create_folder(&fp("Empty")).expect("make folder");
        for target in ["Plain", "Empty"] {
            let error = vault
                .move_folder(&fp("Old"), &fp(target))
                .expect_err("exists");
            assert!(matches!(error, Error::Io(_, ref source)
                if source.kind() == ErrorKind::AlreadyExists));
        }
        assert_eq!(text(&vault, "Old/B.md"), "b");
        assert!(dir.path().join("Empty").is_dir());
        assert_eq!(
            fs::read_to_string(dir.path().join("Plain")).expect("read"),
            "file"
        );
    }

    #[test]
    fn folder_cannot_move_into_itself() {
        let (_dir, vault) = open();
        put(&vault, "Old/B.md", "b");
        for target in ["Old/Sub", "old/Sub"] {
            let error = vault
                .move_folder(&fp("Old"), &fp(target))
                .expect_err("into itself");
            assert!(matches!(error, Error::InvalidPath(_)));
        }
        assert_eq!(names(&vault), ["Old/B.md"]);
    }

    #[test]
    fn inbox_and_root_cannot_be_moved_but_can_receive() {
        let (_dir, vault) = open();
        put(&vault, "Inbox/Item.md", "x");
        put(&vault, "A.md", "[[Item]]");
        let error = vault
            .move_folder(&fp("Inbox"), &fp("Archive"))
            .expect_err("inbox");
        assert!(matches!(error, Error::InvalidPath(_)));
        let error = vault
            .move_folder(&FolderPath::root(), &fp("Archive"))
            .expect_err("root");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert_eq!(names(&vault), ["A.md", "Inbox/Item.md"]);
        vault
            .move_note(&np("A.md"), &np("Inbox/A.md"))
            .expect("move into inbox");
        assert_eq!(names(&vault), ["Inbox/A.md", "Inbox/Item.md"]);
    }

    #[test]
    fn symlinked_folders_are_refused_as_source_or_target() {
        let (dir, outside, vault) = linked();
        fs::create_dir(dir.path().join("Real")).expect("mkdir");
        fs::write(outside.path().join("secret.md"), "outside").expect("write");
        let error = vault
            .move_folder(&fp("folder"), &fp("Moved"))
            .expect_err("symlink source");
        assert!(matches!(error, Error::InvalidPath(_)));
        let error = vault
            .move_folder(&fp("Real"), &fp("folder/Sub"))
            .expect_err("symlink target");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(dir.path().join("Real").is_dir());
        assert!(!outside.path().join("Sub").exists());
    }

    #[test]
    fn case_only_rename_of_a_note_and_a_folder() {
        let (_dir, vault) = open();
        put(&vault, "a.md", "text");
        vault
            .move_note(&np("a.md"), &np("A.md"))
            .expect("note case");
        assert_eq!(names(&vault), ["A.md"]);
        put(&vault, "Ideas/x.md", "idea");
        put(&vault, "Ref.md", "[[Ideas/x]]");
        vault
            .move_folder(&fp("Ideas"), &fp("ideas"))
            .expect("folder case");
        assert_eq!(names(&vault), ["A.md", "Ref.md", "ideas/x.md"]);
        assert_eq!(text(&vault, "ideas/x.md"), "idea");
        assert_eq!(text(&vault, "Ref.md"), "[[Ideas/x]]");
    }

    #[test]
    fn non_note_files_move_with_their_folder() {
        let (dir, vault) = open();
        put(&vault, "Old/B.md", "b");
        fs::write(dir.path().join("Old/picture.png"), "png").expect("write");
        let moved = vault
            .move_folder(&fp("Old"), &fp("New"))
            .expect("move folder");
        assert_eq!(moved.notes, [(np("Old/B.md"), np("New/B.md"))]);
        assert_eq!(
            fs::read_to_string(dir.path().join("New/picture.png")).expect("read"),
            "png"
        );
        assert!(!dir.path().join("Old").exists());
    }

    #[test]
    fn empty_folders_move_and_moved_notes_are_sorted_by_old_path() {
        let (_dir, vault) = open();
        put(&vault, "Old/z.md", "z");
        put(&vault, "Old/Deep/a.md", "a");
        vault.create_folder(&fp("Old/Empty")).expect("make folder");
        let moved = vault
            .move_folder(&fp("Old"), &fp("New"))
            .expect("move folder");
        let old: Vec<&str> = moved.notes.iter().map(|(from, _)| from.as_str()).collect();
        assert_eq!(old, ["Old/Deep/a.md", "Old/z.md"]);
        assert!(vault.root().join("New/Empty").is_dir());
    }

    #[test]
    fn missing_folder_source_is_not_found() {
        let (_dir, vault) = open();
        let error = vault
            .move_folder(&fp("Nope"), &fp("Other"))
            .expect_err("missing");
        assert!(matches!(error, Error::Io(_, ref source)
            if source.kind() == ErrorKind::NotFound));
    }

    #[test]
    fn unwritable_names_are_reported_and_left_alone() {
        let (_dir, vault) = open();
        put(&vault, "Old/Note^1.md", "n");
        put(&vault, "A.md", "[[Old/Note^1]]");
        let moved = vault
            .move_folder(&fp("Old"), &fp("New"))
            .expect("move folder");
        assert_eq!(moved.not_relinked, [np("A.md")]);
        assert!(moved.relinked.is_empty());
        assert_eq!(text(&vault, "A.md"), "[[Old/Note^1]]");
    }

    #[test]
    fn create_folder_makes_nested_folders_and_accepts_existing_ones() {
        let (dir, vault) = open();
        vault.create_folder(&fp("a/b/c")).expect("nested");
        assert!(dir.path().join("a/b/c").is_dir());
        vault.create_folder(&fp("a/b")).expect("existing");
        vault.create_folder(&FolderPath::root()).expect("root");
    }

    #[test]
    fn create_folder_refuses_a_file_or_symlink_on_the_way() {
        let (dir, outside, vault) = linked();
        fs::write(dir.path().join("plain"), "x").expect("write");
        let error = vault
            .create_folder(&fp("plain/x"))
            .expect_err("file on the way");
        assert!(matches!(error, Error::InvalidPath(_)));
        let error = vault
            .create_folder(&fp("folder/x"))
            .expect_err("symlink on the way");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(!outside.path().join("x").exists());
    }

    #[test]
    fn move_to_the_same_path_changes_nothing() {
        let (_dir, vault) = open();
        put(&vault, "A.md", "[[A]]");
        let moved = vault.move_note(&np("A.md"), &np("A.md")).expect("move");
        assert_eq!(moved, Moved::default());
        assert_eq!(names(&vault), ["A.md"]);
    }

    #[test]
    fn moving_a_source_rewrites_it_inside_a_page_comment_and_keeps_the_escape() {
        let (_dir, vault) = open();
        put(&vault, "x.md", "# X");
        let (path, _) = vault
            .publish(&crate::NewAsset {
                format: crate::Format::Html,
                title: "Rep".into(),
                body: "<!DOCTYPE html>\n<p>x</p>\n".into(),
                agent: "Claude".into(),
                sources: vec!["x".into()],
            })
            .expect("publish");
        let moved = vault.move_note(&np("x.md"), &np("a>b.md")).expect("move");
        assert_eq!(moved.relinked, vec![path.clone()]);
        assert!(moved.not_relinked.is_empty());
        let body = self::text(&vault, path.as_str());
        assert!(body.contains("  - \"[[a\\u003eb]]\"\n-->\n"), "{body}");
        assert!(body.ends_with("<p>x</p>\n"));
    }

    #[test]
    fn a_link_to_a_page_by_name_survives_moving_the_page() {
        let (_dir, vault) = open();
        put(&vault, "Notes.md", "See [[Rep.html]]");
        put(&vault, "Work/Rep.html", "<!DOCTYPE html>\n");
        let moved = vault
            .move_note(&np("Work/Rep.html"), &np("Other/Rep.html"))
            .expect("move");
        assert!(moved.relinked.is_empty() && moved.not_relinked.is_empty());
        assert_eq!(text(&vault, "Notes.md"), "See [[Rep.html]]");

        let moved = vault
            .move_note(&np("Other/Rep.html"), &np("Other/Ren.html"))
            .expect("rename");
        assert_eq!(moved.relinked, [np("Notes.md")]);
        assert_eq!(text(&vault, "Notes.md"), "See [[Ren.html]]");
    }

    #[test]
    fn a_page_keeps_its_links_when_its_folder_moves() {
        let (_dir, vault) = open();
        put(&vault, "Notes.md", "See [[Rep.html]]");
        put(&vault, "Work/Rep.html", "<!DOCTYPE html>\n");
        let moved = vault
            .move_folder(&fp("Work"), &fp("Done"))
            .expect("move folder");
        assert!(moved.relinked.is_empty() && moved.not_relinked.is_empty());
        assert_eq!(text(&vault, "Notes.md"), "See [[Rep.html]]");
        assert!(vault.read(&np("Done/Rep.html")).is_ok());
    }
}
