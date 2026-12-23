use std::{
    fmt,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use sha2::{Digest, Sha256};

use crate::{Error, FolderPath, Kind, NotePath, Result};

/// Gives every temporary file of this process a distinct name.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A folder of notes.
#[derive(Clone, Debug)]
pub struct Vault {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub path: NotePath,
    pub text: String,
    pub revision: Revision,
}

/// Tells whether a file was written since it was last looked at. See [`Vault::stamp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp(u64, u64, SystemTime);

/// Identifies a note's exact content: the SHA-256 of its bytes, in lowercase hex.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Revision(String);

impl Revision {
    pub fn of(text: &str) -> Self {
        digest(text.as_bytes())
    }

    /// The revision of a document that is not text.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        digest(bytes)
    }

    /// A revision a caller was given earlier. Any other text simply never matches.
    pub fn from_hex(hex: impl Into<String>) -> Self {
        Self(hex.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Vault {
    /// Opens a folder, creating it if it does not exist.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        if matches!(fs::metadata(root), Ok(meta) if !meta.is_dir()) {
            let error = io::Error::new(ErrorKind::NotADirectory, "not a folder");
            return Err(Error::Io(root.to_path_buf(), error));
        }
        fs::create_dir_all(root).map_err(io_at(root))?;
        let root = fs::canonicalize(root).map_err(io_at(root))?;
        Ok(Self { root })
    }

    /// The canonical path of the folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every note, sorted by path. Hidden files and folders, symlinks and other
    /// file types are skipped, as are names [`NotePath`] refuses.
    pub fn list(&self) -> Result<Vec<NotePath>> {
        Ok(self.scan()?.0)
    }

    /// Every note as in [`Vault::list`], and every folder that could hold one,
    /// empty ones included. Both are sorted; the root is left out. No file is
    /// opened or looked up, so this costs one read of each folder.
    pub fn scan(&self) -> Result<(Vec<NotePath>, Vec<FolderPath>)> {
        let mut notes = Vec::new();
        let mut seen = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            let dir = self.root.join(&folder);
            let Some(reader) = gone_ok(fs::read_dir(&dir), &dir)? else {
                continue;
            };
            for item in reader {
                let Some(item) = gone_ok(item, &dir)? else {
                    continue;
                };
                let Ok(name) = item.file_name().into_string() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let Some(file_type) = gone_ok(item.file_type(), &item.path())? else {
                    continue;
                };
                let relative = if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                };
                if file_type.is_dir() {
                    let Ok(path) = FolderPath::new(relative.clone()) else {
                        continue;
                    };
                    seen.push(path);
                    folders.push(relative);
                } else if file_type.is_file() {
                    notes.extend(NotePath::new(relative));
                }
            }
        }
        notes.sort();
        seen.sort();
        Ok((notes, seen))
    }

    /// A document's text. A PDF is refused as not text, without reading it.
    pub fn read(&self, path: &NotePath) -> Result<Note> {
        let text = self.text(path)?;
        Ok(Note {
            path: path.clone(),
            revision: Revision::of(&text),
            text,
        })
    }

    /// [`Vault::read`] without the revision, which costs a hash of the whole text.
    pub(crate) fn text(&self, path: &NotePath) -> Result<String> {
        if path.kind() == Kind::Pdf {
            return Err(Error::NotUtf8(path.clone()));
        }
        let (file, _) = self.checked(path)?;
        String::from_utf8(read_bytes(path, &file)?).map_err(|_| Error::NotUtf8(path.clone()))
    }

    /// What changes whenever a file is written: its inode, size and time. It does not
    /// read the file. `None` if there is none.
    pub fn stamp(&self, path: &NotePath) -> Option<Stamp> {
        let (_, meta) = self.checked(path).ok()?;
        let meta = meta?;
        Some(Stamp(meta.ino(), meta.len(), meta.modified().ok()?))
    }

    /// A document's bytes as they are, for one that is not text.
    pub fn bytes(&self, path: &NotePath) -> Result<(Vec<u8>, Revision)> {
        let (file, _) = self.checked(path)?;
        let bytes = read_bytes(path, &file)?;
        let revision = digest(&bytes);
        Ok((bytes, revision))
    }

    /// Writes a new note, making its folders. Never replaces a file.
    pub fn create(&self, path: &NotePath, text: &str) -> Result<Revision> {
        let _lock = self.lock()?;
        let (dest, _) = self.checked(path)?;
        let temp = self.write_temp(text, None)?;
        self.make_folders(path)?;
        fs::hard_link(&temp.0, &dest).map_err(|error| link_error(error, path, &dest))?;
        sync_parent(&dest);
        Ok(digest(text.as_bytes()))
    }

    /// Replaces a note's text if it is still at `base`; otherwise it fails with
    /// [`crate::Error::Conflict`] and leaves the file alone.
    pub fn save(&self, path: &NotePath, text: &str, base: &Revision) -> Result<Revision> {
        let _lock = self.lock()?;
        let (dest, meta) = self.checked(path)?;
        let meta = meta.ok_or_else(|| Error::NotFound(path.clone()))?;
        let bytes = read_bytes(path, &dest)?;
        let current = digest(&bytes);
        if current != *base {
            return Err(Error::Conflict {
                path: path.clone(),
                current,
            });
        }
        if bytes == text.as_bytes() {
            return Ok(current);
        }
        let temp = self.write_temp(text, Some(meta.permissions()))?;
        fs::rename(&temp.0, &dest).map_err(io_at(&dest))?;
        sync_parent(&dest);
        Ok(digest(text.as_bytes()))
    }

    /// Moves a note, making its folders. Never replaces a file. Links
    /// are left as they are; [`Vault::move_note`] also fixes those.
    pub fn rename(&self, from: &NotePath, to: &NotePath) -> Result<()> {
        let _lock = self.lock()?;
        self.rename_locked(from, to)
    }

    /// [`Vault::rename`] for a caller that already holds the lock. Taking the
    /// lock twice in one process would wait forever.
    pub(crate) fn rename_locked(&self, from: &NotePath, to: &NotePath) -> Result<()> {
        let (from_file, from_meta) = self.checked(from)?;
        let from_meta = from_meta.ok_or_else(|| Error::NotFound(from.clone()))?;
        if from == to {
            return Ok(());
        }
        let (to_file, to_meta) = self.checked(to)?;
        self.make_folders(to)?;
        // On a case-insensitive file system, `a.md` and `A.md` are one file, so
        // the link fails. Only then may the name change in place.
        let case_only = from.as_str().to_lowercase() == to.as_str().to_lowercase()
            && to_meta.is_some_and(|meta| same_file(&meta, &from_meta));
        match fs::hard_link(&from_file, &to_file) {
            Ok(()) => fs::remove_file(&from_file).map_err(io_at(&from_file))?,
            Err(error) if case_only && error.kind() == ErrorKind::AlreadyExists => {
                fs::rename(&from_file, &to_file).map_err(io_at(&to_file))?;
            }
            Err(error) => return Err(link_error(error, to, &to_file)),
        }
        sync_parent(&to_file);
        Ok(())
    }

    /// The note's absolute path, after checking the path on disk: no folder on
    /// the way may be a symlink, and an existing note must be a regular file.
    /// Also returns the note's metadata if it exists.
    pub(crate) fn checked(&self, path: &NotePath) -> Result<(PathBuf, Option<Metadata>)> {
        let absolute = self.root.join(path.as_str());
        let parts: Vec<&str> = path.as_str().split('/').collect();
        let mut current = self.root.clone();
        for (index, part) in parts.iter().enumerate() {
            current.push(part);
            let last = index + 1 == parts.len();
            let meta = match fs::symlink_metadata(&current) {
                Ok(meta) => meta,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok((absolute, None));
                }
                Err(error) => return Err(io_at(&current)(error)),
            };
            let kind_ok = if last { meta.is_file() } else { meta.is_dir() };
            if meta.file_type().is_symlink() || !kind_ok {
                return Err(Error::InvalidPath(path.to_string()));
            }
            if last {
                return Ok((absolute, Some(meta)));
            }
        }
        Ok((absolute, None))
    }

    /// Takes the vault's write lock. The file is released when the result drops.
    pub(crate) fn lock(&self) -> Result<File> {
        self.lock_on("lock")
    }

    /// Takes the lock on the file `name` in `.neon`.
    pub(crate) fn lock_on(&self, name: &str) -> Result<File> {
        let dir = self.root.join(".neon");
        refuse_symlink(&dir)?;
        fs::create_dir_all(&dir).map_err(io_at(&dir))?;
        let path = dir.join(name);
        refuse_symlink(&path)?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io_at(&path))?;
        file.lock().map_err(io_at(&path))?;
        Ok(file)
    }

    /// Writes `text` to a new file in `.neon`. The caller must hold the lock.
    fn write_temp(&self, text: &str, permissions: Option<fs::Permissions>) -> Result<TempFile> {
        let number = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = self
            .root
            .join(".neon")
            .join(format!("{}-{number}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io_at(&path))?;
        let temp = TempFile(path);
        file.write_all(text.as_bytes()).map_err(io_at(&temp.0))?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions).map_err(io_at(&temp.0))?;
        }
        file.sync_all().map_err(io_at(&temp.0))?;
        Ok(temp)
    }

    /// Puts `text` in place of the file `name` in `.neon`. The caller must hold the lock.
    pub(crate) fn write_hidden(&self, name: &str, text: &str) -> Result<()> {
        let temp = self.write_temp(text, None)?;
        let file = self.root.join(".neon").join(name);
        fs::rename(&temp.0, &file).map_err(io_at(&file))
    }

    fn make_folders(&self, path: &NotePath) -> Result<()> {
        let dir = self.root.join(path.folder());
        fs::create_dir_all(&dir).map_err(io_at(&dir))
    }
}

/// Deletes its file when dropped, so a failed write leaves nothing behind.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn digest(bytes: &[u8]) -> Revision {
    let hash = Sha256::digest(bytes);
    Revision(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn io_at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |error| Error::Io(path.to_path_buf(), error)
}

/// Treats an entry that vanished during a walk as absent rather than as an error.
fn gone_ok<T>(result: io::Result<T>, path: &Path) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(path)(error)),
    }
}

fn read_bytes(path: &NotePath, file: &Path) -> Result<Vec<u8>> {
    fs::read(file).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            Error::NotFound(path.clone())
        } else {
            Error::Io(file.to_path_buf(), error)
        }
    })
}

fn link_error(error: io::Error, path: &NotePath, dest: &Path) -> Error {
    if error.kind() == ErrorKind::AlreadyExists {
        Error::Exists(path.clone())
    } else {
        Error::Io(dest.to_path_buf(), error)
    }
}

pub(crate) fn refuse_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let error = io::Error::new(ErrorKind::InvalidInput, "is a symbolic link");
            Err(Error::Io(path.to_path_buf(), error))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_at(path)(error)),
    }
}

pub(crate) fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Makes a new or moved name durable. Best effort: the change has already
/// happened, and some file systems cannot sync a folder.
pub(crate) fn sync_parent(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = File::open(dir).and_then(|dir| dir.sync_all());
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        os::unix::{
            ffi::OsStrExt,
            fs::{PermissionsExt, symlink},
        },
        thread,
    };

    use tempfile::TempDir;

    use super::*;

    fn note(path: &str) -> NotePath {
        NotePath::new(path).expect("test path is valid")
    }

    fn open() -> (TempDir, Vault) {
        let dir = tempfile::tempdir().expect("temp dir");
        let vault = Vault::open(dir.path()).expect("open vault");
        (dir, vault)
    }

    /// A vault holding `folder` and `file.md`, which are symlinks to `secret.md`
    /// and its folder in a second directory outside the vault.
    fn linked() -> (TempDir, TempDir, Vault) {
        let outside = tempfile::tempdir().expect("outside dir");
        fs::write(outside.path().join("secret.md"), "outside").expect("write secret");
        let (dir, vault) = open();
        symlink(outside.path(), dir.path().join("folder")).expect("symlink folder");
        symlink(outside.path().join("secret.md"), dir.path().join("file.md"))
            .expect("symlink file");
        (dir, outside, vault)
    }

    fn neon_files(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root.join(".neon"))
            .expect("read .neon")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn names(vault: &Vault) -> Vec<String> {
        vault
            .list()
            .expect("list")
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn revision_of_abc_is_its_sha256() {
        assert_eq!(
            Revision::of("abc").as_str(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn read_revision_is_the_hash_of_the_exact_bytes() {
        let (dir, vault) = open();
        fs::write(dir.path().join("a.md"), b"a\r\n").expect("write");
        let note = vault.read(&note("a.md")).expect("read");
        assert_eq!(note.revision, Revision::of("a\r\n"));
    }

    #[test]
    fn open_creates_a_missing_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("new/vault");
        let vault = Vault::open(&root).expect("open");
        assert!(root.is_dir());
        let canonical = fs::canonicalize(&root).expect("canonical");
        assert_eq!(vault.root(), canonical.as_path());
    }

    #[test]
    fn open_refuses_a_path_that_is_a_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("plain");
        fs::write(&file, "x").expect("write");
        let error = Vault::open(&file).expect_err("file");
        assert!(matches!(error, Error::Io(ref path, ref source)
            if *path == file && source.kind() == ErrorKind::NotADirectory));
    }

    #[test]
    fn read_returns_the_text_and_its_revision() {
        let (_dir, vault) = open();
        let revision = vault.create(&note("a.md"), "hello").expect("create");
        let found = vault.read(&note("a.md")).expect("read");
        assert_eq!(found.text, "hello");
        assert_eq!(found.revision, revision);
        assert_eq!(found.path, note("a.md"));
    }

    #[test]
    fn read_of_a_missing_note_is_not_found() {
        let (_dir, vault) = open();
        let error = vault.read(&note("gone.md")).expect_err("missing");
        assert!(matches!(error, Error::NotFound(path) if path == note("gone.md")));
    }

    #[test]
    fn read_rejects_bytes_that_are_not_utf8() {
        let (dir, vault) = open();
        fs::write(dir.path().join("a.md"), [0xff, b'\n']).expect("write");
        let error = vault.read(&note("a.md")).expect_err("not utf-8");
        assert!(matches!(error, Error::NotUtf8(path) if path == note("a.md")));
    }

    #[test]
    fn read_refuses_a_note_in_a_symlinked_folder() {
        let (_dir, _outside, vault) = linked();
        let error = vault.read(&note("folder/secret.md")).expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
    }

    #[test]
    fn read_refuses_a_symlinked_note() {
        let (_dir, _outside, vault) = linked();
        let error = vault.read(&note("file.md")).expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
    }

    #[test]
    fn create_makes_missing_parent_folders() {
        let (_dir, vault) = open();
        vault.create(&note("a/b/c.md"), "deep").expect("create");
        assert_eq!(names(&vault), ["a/b/c.md"]);
    }

    #[test]
    fn create_never_replaces_an_existing_file() {
        let (dir, vault) = open();
        fs::write(dir.path().join("a.md"), "old").expect("write");
        let error = vault.create(&note("a.md"), "new").expect_err("exists");
        assert!(matches!(error, Error::Exists(path) if path == note("a.md")));
        assert_eq!(
            fs::read_to_string(dir.path().join("a.md")).expect("read"),
            "old"
        );
    }

    #[test]
    fn create_leaves_no_temp_file_after_success() {
        let (dir, vault) = open();
        vault.create(&note("a.md"), "text").expect("create");
        assert_eq!(neon_files(dir.path()), ["lock"]);
    }

    #[test]
    fn create_removes_its_temp_file_when_the_destination_exists() {
        let (dir, vault) = open();
        vault.create(&note("a.md"), "one").expect("create");
        vault.create(&note("a.md"), "two").expect_err("exists");
        assert_eq!(neon_files(dir.path()), ["lock"]);
    }

    #[test]
    fn create_refuses_a_symlinked_folder() {
        let (dir, outside, vault) = linked();
        let error = vault
            .create(&note("folder/new.md"), "x")
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(!outside.path().join("new.md").exists());
        assert!(dir.path().join("folder").is_symlink());
    }

    #[test]
    fn create_refuses_a_symlinked_file() {
        let (_dir, outside, vault) = linked();
        let error = vault.create(&note("file.md"), "x").expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        let secret = fs::read_to_string(outside.path().join("secret.md")).expect("read");
        assert_eq!(secret, "outside");
    }

    #[test]
    fn save_replaces_the_text_when_the_revision_matches() {
        let (_dir, vault) = open();
        let base = vault.create(&note("a.md"), "old").expect("create");
        let revision = vault.save(&note("a.md"), "new", &base).expect("save");
        assert_eq!(revision, Revision::of("new"));
        let found = vault.read(&note("a.md")).expect("read");
        assert_eq!((found.text.as_str(), found.revision), ("new", revision));
    }

    #[test]
    fn save_conflict_leaves_the_file_bytes_unchanged() {
        let (dir, vault) = open();
        let base = vault.create(&note("a.md"), "one").expect("create");
        fs::write(dir.path().join("a.md"), "two").expect("other writer");
        let error = vault
            .save(&note("a.md"), "mine", &base)
            .expect_err("conflict");
        assert!(matches!(error, Error::Conflict { ref current, .. }
            if *current == Revision::of("two")));
        assert_eq!(
            fs::read_to_string(dir.path().join("a.md")).expect("read"),
            "two"
        );
    }

    #[test]
    fn save_of_a_missing_note_is_not_found() {
        let (_dir, vault) = open();
        let base = Revision::of("");
        let error = vault
            .save(&note("gone.md"), "x", &base)
            .expect_err("missing");
        assert!(matches!(error, Error::NotFound(path) if path == note("gone.md")));
    }

    #[test]
    fn save_with_the_same_text_does_not_write_the_file() {
        let (dir, vault) = open();
        let base = vault.create(&note("a.md"), "same").expect("create");
        let file = dir.path().join("a.md");
        let before = fs::metadata(&file).expect("metadata").ino();
        vault.save(&note("a.md"), "same", &base).expect("save");
        let after = fs::metadata(&file).expect("metadata").ino();
        assert_eq!(before, after);
    }

    #[test]
    fn save_keeps_the_file_permissions() {
        let (dir, vault) = open();
        let base = vault.create(&note("a.md"), "old").expect("create");
        let file = dir.path().join("a.md");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("chmod");
        vault.save(&note("a.md"), "new", &base).expect("save");
        let mode = fs::metadata(&file).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }

    #[test]
    fn save_leaves_no_temp_file_after_success_or_conflict() {
        let (dir, vault) = open();
        let base = vault.create(&note("a.md"), "one").expect("create");
        let next = vault.save(&note("a.md"), "two", &base).expect("save");
        vault
            .save(&note("a.md"), "three", &base)
            .expect_err("conflict");
        assert_eq!(vault.read(&note("a.md")).expect("read").revision, next);
        assert_eq!(neon_files(dir.path()), ["lock"]);
    }

    #[test]
    fn save_refuses_a_note_in_a_symlinked_folder() {
        let (_dir, outside, vault) = linked();
        let base = Revision::of("outside");
        let error = vault
            .save(&note("folder/secret.md"), "changed", &base)
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        let secret = fs::read_to_string(outside.path().join("secret.md")).expect("read");
        assert_eq!(secret, "outside");
    }

    #[test]
    fn save_refuses_a_symlinked_note() {
        let (_dir, outside, vault) = linked();
        let base = Revision::of("outside");
        let error = vault
            .save(&note("file.md"), "changed", &base)
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        let secret = fs::read_to_string(outside.path().join("secret.md")).expect("read");
        assert_eq!(secret, "outside");
    }

    #[test]
    fn concurrent_saves_from_two_vaults_lose_no_lines() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = Vault::open(dir.path()).expect("open");
        let second = Vault::open(dir.path()).expect("open");
        let path = note("log.md");
        first.create(&path, "").expect("create");
        thread::scope(|scope| {
            for thread_number in 0..8 {
                let vault = if thread_number % 2 == 0 {
                    &first
                } else {
                    &second
                };
                let path = &path;
                scope.spawn(move || {
                    for line in 0..10 {
                        let added = format!("thread {thread_number} line {line}\n");
                        loop {
                            let current = vault.read(path).expect("read");
                            let text = current.text + &added;
                            match vault.save(path, &text, &current.revision) {
                                Ok(_) => break,
                                Err(Error::Conflict { .. }) => continue,
                                Err(error) => panic!("save failed: {error}"),
                            }
                        }
                    }
                });
            }
        });
        let text = first.read(&path).expect("read").text;
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.sort();
        let mut expected: Vec<String> = (0..8)
            .flat_map(|thread_number| {
                (0..10).map(move |line| format!("thread {thread_number} line {line}"))
            })
            .collect();
        expected.sort();
        assert_eq!(lines, expected);
    }

    #[test]
    fn rename_moves_the_content_and_makes_folders() {
        let (dir, vault) = open();
        vault.create(&note("a.md"), "moved").expect("create");
        vault
            .rename(&note("a.md"), &note("x/y/b.md"))
            .expect("rename");
        assert!(dir.path().join("x/y").is_dir());
        assert_eq!(vault.read(&note("x/y/b.md")).expect("read").text, "moved");
        assert!(matches!(vault.read(&note("a.md")), Err(Error::NotFound(_))));
    }

    #[test]
    fn rename_never_replaces_an_existing_file() {
        let (_dir, vault) = open();
        vault.create(&note("a.md"), "one").expect("create");
        vault.create(&note("b.md"), "two").expect("create");
        let error = vault
            .rename(&note("a.md"), &note("b.md"))
            .expect_err("exists");
        assert!(matches!(error, Error::Exists(path) if path == note("b.md")));
        assert_eq!(vault.read(&note("a.md")).expect("read").text, "one");
        assert_eq!(vault.read(&note("b.md")).expect("read").text, "two");
    }

    #[test]
    fn rename_of_a_missing_source_is_not_found() {
        let (_dir, vault) = open();
        let error = vault
            .rename(&note("a.md"), &note("b.md"))
            .expect_err("missing");
        assert!(matches!(error, Error::NotFound(path) if path == note("a.md")));
    }

    #[test]
    fn rename_to_the_same_path_does_nothing() {
        let (_dir, vault) = open();
        vault.create(&note("a.md"), "text").expect("create");
        vault.rename(&note("a.md"), &note("a.md")).expect("rename");
        assert_eq!(vault.read(&note("a.md")).expect("read").text, "text");
    }

    #[test]
    fn rename_changes_only_the_case_of_a_name() {
        let (_dir, vault) = open();
        vault.create(&note("a.md"), "text").expect("create");
        vault.rename(&note("a.md"), &note("A.md")).expect("rename");
        assert_eq!(names(&vault), ["A.md"]);
        assert_eq!(vault.read(&note("A.md")).expect("read").text, "text");
    }

    #[test]
    fn rename_refuses_a_note_in_a_symlinked_folder() {
        let (_dir, outside, vault) = linked();
        let error = vault
            .rename(&note("folder/secret.md"), &note("moved.md"))
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(outside.path().join("secret.md").exists());
        assert!(!outside.path().join("moved.md").exists());
    }

    #[test]
    fn rename_refuses_a_symlinked_note() {
        let (_dir, outside, vault) = linked();
        let error = vault
            .rename(&note("file.md"), &note("moved.md"))
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(outside.path().join("secret.md").exists());
    }

    #[test]
    fn rename_refuses_a_destination_in_a_symlinked_folder() {
        let (dir, outside, vault) = linked();
        vault.create(&note("a.md"), "keep").expect("create");
        let error = vault
            .rename(&note("a.md"), &note("folder/a.md"))
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(dir.path().join("a.md").exists());
        assert!(!outside.path().join("a.md").exists());
    }

    #[test]
    fn rename_leaves_no_temp_file_behind() {
        let (dir, vault) = open();
        vault.create(&note("a.md"), "text").expect("create");
        vault.rename(&note("a.md"), &note("b.md")).expect("rename");
        assert_eq!(neon_files(dir.path()), ["lock"]);
    }

    #[test]
    fn lock_refuses_a_symlinked_neon_folder() {
        let (dir, vault) = open();
        let outside = tempfile::tempdir().expect("outside dir");
        symlink(outside.path(), dir.path().join(".neon")).expect("symlink");
        let error = vault.create(&note("a.md"), "x").expect_err("symlink");
        assert!(matches!(error, Error::Io(_, ref source)
            if source.kind() == ErrorKind::InvalidInput));
        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn lock_refuses_a_symlinked_lock_file() {
        let (dir, vault) = open();
        let outside = tempfile::tempdir().expect("outside dir");
        let target = outside.path().join("target");
        fs::create_dir(dir.path().join(".neon")).expect("make .neon");
        symlink(&target, dir.path().join(".neon/lock")).expect("symlink");
        let error = vault.create(&note("a.md"), "x").expect_err("symlink");
        assert!(matches!(error, Error::Io(_, ref source)
            if source.kind() == ErrorKind::InvalidInput));
        assert!(!target.exists());
    }

    #[test]
    fn list_returns_notes_sorted_by_path() {
        let (_dir, vault) = open();
        for path in ["sub/c.md", "b.md", "A.md"] {
            vault.create(&note(path), "x").expect("create");
        }
        assert_eq!(names(&vault), ["A.md", "b.md", "sub/c.md"]);
    }

    #[test]
    fn list_skips_hidden_files_and_folders() {
        let (dir, vault) = open();
        fs::write(dir.path().join(".hidden.md"), "x").expect("write");
        fs::create_dir(dir.path().join(".obsidian")).expect("mkdir");
        fs::write(dir.path().join(".obsidian/a.md"), "x").expect("write");
        vault.create(&note("visible.md"), "x").expect("create");
        assert_eq!(names(&vault), ["visible.md"]);
    }

    #[test]
    fn list_skips_symlinks() {
        let (_dir, _outside, vault) = linked();
        vault.create(&note("a.md"), "x").expect("create");
        assert_eq!(names(&vault), ["a.md"]);
    }

    #[test]
    fn list_skips_files_that_are_not_markdown() {
        let (dir, vault) = open();
        fs::write(dir.path().join("plain.txt"), "x").expect("write");
        fs::write(dir.path().join("image.png"), "x").expect("write");
        vault.create(&note("a.md"), "x").expect("create");
        assert_eq!(names(&vault), ["a.md"]);
    }

    #[test]
    fn list_skips_names_that_note_path_refuses() {
        let (dir, vault) = open();
        fs::write(dir.path().join("a\\b.md"), "x").expect("write");
        vault.create(&note("c.md"), "x").expect("create");
        assert_eq!(names(&vault), ["c.md"]);
    }

    #[test]
    fn list_skips_names_that_are_not_utf8() {
        let (dir, vault) = open();
        let bad = dir.path().join(OsStr::from_bytes(b"bad\xff.md"));
        if fs::write(&bad, "x").is_err() {
            // APFS refuses such names, so there is nothing to skip on this file system.
            eprintln!("skipped: this file system refuses non-UTF-8 names");
            return;
        }
        vault.create(&note("c.md"), "x").expect("create");
        assert_eq!(names(&vault), ["c.md"]);
    }
}
