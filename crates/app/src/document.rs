//! The open note, and what to do when the file changes underneath it.

use neon_vault::{Error, Note, NotePath, Result, Revision, Vault};

/// A note open in the editor. The editor holds the text being edited; this holds
/// what the file said when it was last read or written.
pub struct Document {
    path: NotePath,
    base: Revision,
    saved: String,
}

/// What the file says now, compared with what the document last knew.
#[derive(Debug)]
pub enum Disk {
    Same,
    /// Another program changed it.
    Changed(Note),
    Gone,
}

/// Tries of [`Document::overwrite`] before a race with another writer is reported.
const OVERWRITE_TRIES: usize = 3;

impl Document {
    pub fn open(vault: &Vault, path: &NotePath) -> Result<Self> {
        let note = vault.read(path)?;
        Ok(Self {
            path: path.clone(),
            base: note.revision,
            saved: note.text,
        })
    }

    pub fn path(&self) -> &NotePath {
        &self.path
    }

    /// The text at the last read or write.
    pub fn saved(&self) -> &str {
        &self.saved
    }

    pub fn is_dirty(&self, text: &str) -> bool {
        self.saved != text
    }

    /// Writes `text` if it differs from the saved text. Fails with
    /// [`neon_vault::Error::Conflict`] if the file changed, and leaves both alone.
    pub fn save(&mut self, vault: &Vault, text: &str) -> Result<()> {
        if !self.is_dirty(text) {
            return Ok(());
        }
        let base = vault.save(&self.path, text, &self.base)?;
        self.base = base;
        self.saved = text.to_owned();
        Ok(())
    }

    /// Reads the file and compares it. Changes nothing.
    pub fn disk(&self, vault: &Vault) -> Result<Disk> {
        match vault.read(&self.path) {
            Ok(note) if note.revision == self.base => Ok(Disk::Same),
            Ok(note) => Ok(Disk::Changed(note)),
            Err(Error::NotFound(_)) => Ok(Disk::Gone),
            Err(error) => Err(error),
        }
    }

    /// Accepts a version read from disk as the saved one.
    pub fn accept(&mut self, note: Note) {
        self.base = note.revision;
        self.saved = note.text;
    }

    /// Writes `text` over whatever the file says now, or creates it again if it
    /// is gone. Only for when the user chose to keep their version.
    pub fn overwrite(&mut self, vault: &Vault, text: &str) -> Result<()> {
        let mut result = self.write_over(vault, text);
        for _ in 1..OVERWRITE_TRIES {
            if !matches!(
                result,
                Err(Error::Conflict { .. } | Error::NotFound(_) | Error::Exists(_))
            ) {
                break;
            }
            result = self.write_over(vault, text);
        }
        self.base = result?;
        self.saved = text.to_owned();
        Ok(())
    }

    /// One attempt at [`Document::overwrite`], returning the new revision.
    fn write_over(&self, vault: &Vault, text: &str) -> Result<Revision> {
        match vault.read(&self.path) {
            Ok(note) => vault.save(&self.path, text, &note.revision),
            Err(Error::NotFound(_)) => vault.create(&self.path, text),
            Err(error) => Err(error),
        }
    }

    /// Records that the file was moved.
    pub fn moved(&mut self, to: NotePath) {
        self.path = to;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        time::{Duration, SystemTime},
    };

    use neon_vault::Error;
    use tempfile::TempDir;

    use super::*;

    const NOTE: &str = "Note.md";

    /// A vault holding `Note.md` with `text`.
    fn vault_with(text: &str) -> (TempDir, Vault, NotePath) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let path = NotePath::new(NOTE).unwrap();
        vault.create(&path, text).unwrap();
        (dir, vault, path)
    }

    fn file(dir: &TempDir) -> std::path::PathBuf {
        dir.path().join(NOTE)
    }

    /// Changes the file the way another program would.
    fn change_outside(dir: &TempDir, text: &str) {
        fs::write(file(dir), text).unwrap();
    }

    #[test]
    fn open_keeps_the_text_as_saved() {
        let (_dir, vault, path) = vault_with("hello");
        let doc = Document::open(&vault, &path).unwrap();
        assert_eq!(doc.saved(), "hello");
        assert!(!doc.is_dirty("hello"));
        assert!(doc.is_dirty("hello!"));
    }

    #[test]
    fn saves_can_follow_one_another() {
        let (dir, vault, path) = vault_with("one");
        let mut doc = Document::open(&vault, &path).unwrap();
        doc.save(&vault, "two").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "two");
        doc.save(&vault, "three").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "three");
        assert_eq!(doc.saved(), "three");
    }

    #[test]
    fn external_change_makes_save_conflict_and_changes_nothing() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        change_outside(&dir, "theirs");

        let error = doc.save(&vault, "mine").unwrap_err();
        assert!(matches!(error, Error::Conflict { .. }), "{error:?}");
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "theirs");
        assert_eq!(doc.saved(), "hello");
        assert!(doc.is_dirty("mine"));
    }

    #[test]
    fn keeping_my_version_overwrites_the_external_change() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        change_outside(&dir, "theirs");
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Changed(_)));

        doc.overwrite(&vault, "mine").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "mine");
        assert_eq!(doc.saved(), "mine");
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Same));
        doc.save(&vault, "mine again").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "mine again");
    }

    #[test]
    fn accepting_the_disk_version_lets_saves_continue() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        change_outside(&dir, "theirs");
        let Disk::Changed(note) = doc.disk(&vault).unwrap() else {
            panic!("expected a change");
        };

        doc.accept(note);
        assert_eq!(doc.saved(), "theirs");
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Same));
        doc.save(&vault, "mine").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "mine");
    }

    #[test]
    fn disk_is_same_again_when_the_text_returns_to_the_saved_one() {
        let (dir, vault, path) = vault_with("hello");
        let doc = Document::open(&vault, &path).unwrap();
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Same));
        change_outside(&dir, "other");
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Changed(_)));
        change_outside(&dir, "hello");
        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Same));
    }

    #[test]
    fn deleted_file_is_gone_and_saving_it_fails_without_changes() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        fs::remove_file(file(&dir)).unwrap();

        assert!(matches!(doc.disk(&vault).unwrap(), Disk::Gone));
        let error = doc.save(&vault, "mine").unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{error:?}");
        assert_eq!(doc.saved(), "hello");
    }

    #[test]
    fn overwrite_recreates_a_deleted_file() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        fs::remove_file(file(&dir)).unwrap();

        doc.overwrite(&vault, "mine").unwrap();
        assert_eq!(fs::read_to_string(file(&dir)).unwrap(), "mine");
        assert_eq!(doc.saved(), "mine");
    }

    #[test]
    fn overwrite_refuses_a_file_that_is_not_utf8() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        fs::write(file(&dir), [0xff, 0xfe]).unwrap();

        let error = doc.overwrite(&vault, "mine").unwrap_err();
        assert!(matches!(error, Error::NotUtf8(_)), "{error:?}");
        assert_eq!(fs::read(file(&dir)).unwrap(), [0xff, 0xfe]);
        assert_eq!(doc.saved(), "hello");
    }

    #[test]
    fn unchanged_save_does_not_touch_the_file() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::options()
            .write(true)
            .open(file(&dir))
            .unwrap()
            .set_modified(old)
            .unwrap();

        doc.save(&vault, "hello").unwrap();
        assert_eq!(fs::metadata(file(&dir)).unwrap().modified().unwrap(), old);

        doc.save(&vault, "bye").unwrap();
        assert_ne!(fs::metadata(file(&dir)).unwrap().modified().unwrap(), old);
    }

    #[test]
    fn moved_document_saves_to_its_new_path() {
        let (dir, vault, path) = vault_with("hello");
        let mut doc = Document::open(&vault, &path).unwrap();
        let to = NotePath::new("Moved.md").unwrap();
        fs::rename(file(&dir), dir.path().join("Moved.md")).unwrap();

        doc.moved(to.clone());
        assert_eq!(doc.path(), &to);
        doc.save(&vault, "bye").unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("Moved.md")).unwrap(),
            "bye"
        );
    }
}
