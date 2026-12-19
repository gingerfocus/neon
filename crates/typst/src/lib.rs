//! Turns a Typst document in a vault into one self-contained web page, with
//! Typst's HTML output. Equations become MathML, and images become part of the page.
//!
//! A document may come from an agent, so it reads nothing outside the vault, nothing
//! hidden in it, and no network: packages such as `@preview/cetz` are refused.

use std::{
    collections::HashMap,
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

use neon_vault::{NotePath, Vault};
use typst::{
    Feature, Library, LibraryExt as _, World, WorldExt as _,
    diag::{FileError, FileResult, PackageError, SourceDiagnostic},
    foundations::{Bytes, Datetime, Duration},
    syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot},
    text::{Font, FontBook},
    utils::LazyHash,
};
use typst_html::{HtmlDocument, HtmlOptions};

/// How many compilations a cached result that is not used stays for.
const CACHED: usize = 10;

/// Typst's page has no look of its own. This comes first in its head, so whatever
/// the document sets wins.
const STYLE: &str = include_str!("page.css");

/// The fonts that Typst brings. Only drawings need them: the page's text uses the
/// reader's fonts.
static FONTS: LazyLock<(LazyHash<FontBook>, Vec<Font>)> = LazyLock::new(|| {
    let fonts: Vec<Font> = typst_assets::fonts()
        .flat_map(|data| Font::iter(Bytes::new(data)))
        .collect();
    (LazyHash::new(FontBook::from_fonts(&fonts)), fonts)
});

static LIBRARY: LazyLock<LazyHash<Library>> = LazyLock::new(|| {
    let features = [Feature::Html].into_iter().collect();
    LazyHash::new(Library::builder().with_features(features).build())
});

/// The document at `path` as a web page, or what is wrong with it, one problem to a
/// line. This can take a while, so it should not run on the main thread.
pub fn page(vault: &Vault, path: &NotePath) -> Result<String, String> {
    // The compiler is large, and a fault in it must not take unsaved notes along.
    let made = catch_unwind(AssertUnwindSafe(|| compile(vault, path)));
    typst::comemo::evict(CACHED);
    made.unwrap_or_else(|_| Err("Typst stopped unexpectedly on this document.".into()))
}

fn compile(vault: &Vault, path: &NotePath) -> Result<String, String> {
    let note = vault.read(path).map_err(|error| error.to_string())?;
    let main = VirtualPath::new(path.as_str())
        .map(|path| RootedPath::new(VirtualRoot::Project, path).intern())
        .map_err(|error| error.to_string())?;
    let world = VaultWorld {
        root: vault.root().to_owned(),
        main: Source::new(main, note.text),
        files: Mutex::default(),
    };
    let html = typst::compile::<HtmlDocument>(&world)
        .output
        .and_then(|document| typst_html::html(&document, &HtmlOptions::default()))
        .map_err(|errors| {
            let lines: Vec<String> = errors.iter().map(|error| world.describe(error)).collect();
            lines.join("\n")
        })?;
    Ok(styled(&html))
}

fn styled(html: &str) -> String {
    html.replacen("<head>", &format!("<head><style>{STYLE}</style>"), 1)
}

/// A vault as Typst sees it: `/` is the vault's folder.
struct VaultWorld {
    root: PathBuf,
    main: Source,
    /// What was read, so that one compilation sees one version of each file.
    files: Mutex<HashMap<FileId, FileResult<Bytes>>>,
}

impl VaultWorld {
    fn describe(&self, error: &SourceDiagnostic) -> String {
        let place = error.span.id().and_then(|id| {
            let start = self.range(error.span)?.start;
            let source = self.source(id).ok()?;
            let line = source.lines().byte_to_line(start)? + 1;
            Some(if id == self.main.id() {
                format!("Line {line}: ")
            } else {
                format!("{}, line {line}: ", id.get().vpath().get_without_slash())
            })
        });
        let mut text = format!("{}{}", place.unwrap_or_default(), error.message);
        for hint in &error.hints {
            text.push_str(&format!(" ({})", hint.v));
        }
        text
    }

    /// Reads a file that Typst asks for by its path from the vault's root.
    fn read(&self, path: &str) -> FileResult<Bytes> {
        if path.split('/').any(|part| part.starts_with('.')) {
            return Err(FileError::AccessDenied);
        }
        let file = self.root.join(path);
        let failed = |error| FileError::from_io(error, Path::new(path));
        // Symlinks are followed only to learn that they lead outside.
        let real = fs::canonicalize(&file).map_err(failed)?;
        if !real.starts_with(&self.root) {
            return Err(FileError::AccessDenied);
        }
        if !real.is_file() {
            return Err(FileError::IsDirectory);
        }
        fs::read(&real).map(Bytes::new).map_err(failed)
    }
}

impl World for VaultWorld {
    fn library(&self) -> &LazyHash<Library> {
        &LIBRARY
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &FONTS.0
    }

    fn main(&self) -> FileId {
        self.main.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() {
            return Ok(self.main.clone());
        }
        let bytes = self.file(id)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| FileError::InvalidUtf8)?;
        Ok(Source::new(id, text.to_owned()))
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        let path = id.get();
        if matches!(path.root(), VirtualRoot::Package(_)) {
            let why = "Neon does not download Typst packages".into();
            return Err(FileError::Package(PackageError::Other(Some(why))));
        }
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_insert_with(|| self.read(path.vpath().get_without_slash()))
            .clone()
    }

    fn font(&self, index: usize) -> Option<Font> {
        FONTS.1.get(index).cloned()
    }

    /// The date in UTC, or at the offset the document asks for.
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        let seconds = offset.map_or(0, |offset| offset.seconds() as i64);
        let now = jiff::Timestamp::now().as_second().checked_add(seconds)?;
        let date = jiff::Timestamp::from_second(now)
            .ok()?
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
        Datetime::from_ymd(
            date.year().into(),
            date.month().try_into().ok()?,
            date.day().try_into().ok()?,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;

    fn vault(files: &[(&str, &str)]) -> (TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        for (path, text) in files {
            let file = dir.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        (dir, vault)
    }

    fn made(vault: &Vault) -> Result<String, String> {
        page(vault, &NotePath::new("Work/Doc.typ").unwrap())
    }

    #[test]
    fn a_document_becomes_a_page_with_its_math_and_the_files_it_uses() {
        let (_dir, vault) = vault(&[
            (
                "Work/Doc.typ",
                "#import \"lib.typ\": who\n= Orbits\nBy #who, $E = m c^2$.\n\
                 #read(\"/Data/one.txt\")\n#image(\"dot.svg\")",
            ),
            ("Work/lib.typ", "#let who = [Kepler]"),
            ("Data/one.txt", "Data here"),
            (
                "Work/dot.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>",
            ),
        ]);
        let html = made(&vault).unwrap();
        for part in [
            "<style>",
            "Orbits</h",
            "Kepler",
            "<math",
            "Data here",
            "data:image/svg+xml",
        ] {
            assert!(html.contains(part), "no {part} in {html}");
        }
    }

    #[test]
    fn a_mistake_is_told_with_its_line() {
        let (_dir, vault) = vault(&[("Work/Doc.typ", "Fine.\n\n#nope()\n")]);
        let problem = made(&vault).unwrap_err();
        assert!(problem.starts_with("Line 3: unknown variable"), "{problem}");
    }

    #[test]
    fn a_document_reads_only_visible_files_in_the_vault() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        let (dir, vault) = vault(&[(".neon/state.txt", "secret")]);
        fs::create_dir(dir.path().join("Work")).unwrap();
        symlink(
            outside.path().join("secret.txt"),
            dir.path().join("Work/link.txt"),
        )
        .unwrap();
        symlink(outside.path(), dir.path().join("Work/folder")).unwrap();
        let climb = format!("../../../../../..{}/secret.txt", outside.path().display());
        for path in [
            "link.txt",
            "folder/secret.txt",
            "/.neon/state.txt",
            "/etc/passwd",
            &climb,
        ] {
            fs::write(
                dir.path().join("Work/Doc.typ"),
                format!("#read(\"{path}\")"),
            )
            .unwrap();
            assert!(made(&vault).is_err(), "{path} was read");
        }
    }

    #[test]
    fn packages_are_refused_without_a_download() {
        let (_dir, vault) = vault(&[("Work/Doc.typ", "#import \"@preview/cetz:0.4.2\"")]);
        let problem = made(&vault).unwrap_err();
        assert!(problem.contains("does not download"), "{problem}");
    }
}
