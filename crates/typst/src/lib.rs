//! Turns a Typst document in a vault into a PDF.
//!
//! A document may come from an agent, so it reads nothing outside the vault, nothing
//! hidden in it, and no network but for one thing: a package such as `@preview/cetz`
//! comes from Typst's registry, and is kept where the `typst` command keeps it. A
//! package reads only its own files.

use std::{
    any::Any,
    collections::HashMap,
    fs,
    io::{self, Read},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration as Time,
};

use neon_vault::{NotePath, Vault};
use typst::{
    Library, LibraryExt as _, World, WorldExt as _,
    diag::{FileError, FileResult, SourceDiagnostic},
    foundations::{Bytes, Datetime, Duration},
    syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot},
    text::{Font, FontBook},
    utils::LazyHash,
};
use typst_kit::{downloader::Downloader, packages::SystemPackages};
use typst_layout::PagedDocument;
use typst_pdf::PdfOptions;

/// How many compilations a cached result that is not used stays for.
const CACHED: usize = 10;

/// The fonts that Typst brings.
static FONTS: LazyLock<(LazyHash<FontBook>, Vec<Font>)> = LazyLock::new(|| {
    let fonts: Vec<Font> = typst_assets::fonts()
        .flat_map(|data| Font::iter(Bytes::new(data)))
        .collect();
    (LazyHash::new(FontBook::from_fonts(&fonts)), fonts)
});

static LIBRARY: LazyLock<LazyHash<Library>> = LazyLock::new(|| LazyHash::new(Library::default()));

/// How long fetching one package may take.
const FETCHING: Time = Time::from_secs(60);

static PACKAGES: LazyLock<SystemPackages> = LazyLock::new(|| {
    let agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(FETCHING))
        .build();
    SystemPackages::new(Web(agent.into()))
});

/// Fetches packages.
struct Web(ureq::Agent);

impl Downloader for Web {
    fn stream(&self, _: &dyn Any, url: &str) -> io::Result<(Option<usize>, Box<dyn Read>)> {
        match self.0.get(url).call() {
            Ok(reply) => Ok((None, Box::new(reply.into_body().into_reader()))),
            Err(ureq::Error::StatusCode(404)) => Err(io::ErrorKind::NotFound.into()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

/// The document at `path` as a PDF, or what is wrong with it, one problem to a
/// line. This can take a while, so it should not run on the main thread.
pub fn pdf(vault: &Vault, path: &NotePath) -> Result<Vec<u8>, String> {
    pdf_with(vault, path, &PACKAGES)
}

fn pdf_with(vault: &Vault, path: &NotePath, packages: &SystemPackages) -> Result<Vec<u8>, String> {
    // The compiler is large, and a fault in it must not take unsaved notes along.
    let made = catch_unwind(AssertUnwindSafe(|| compile(vault, path, packages)));
    typst::comemo::evict(CACHED);
    made.unwrap_or_else(|_| Err("Typst stopped unexpectedly on this document.".into()))
}

fn compile(vault: &Vault, path: &NotePath, packages: &SystemPackages) -> Result<Vec<u8>, String> {
    let (world, document) = lay_out(vault, path, packages)?;
    typst_pdf::pdf(&document, &PdfOptions::default()).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(|error| world.describe(error)).collect();
        lines.join("\n")
    })
}

fn lay_out<'a>(
    vault: &Vault,
    path: &NotePath,
    packages: &'a SystemPackages,
) -> Result<(VaultWorld<'a>, PagedDocument), String> {
    let note = vault.read(path).map_err(|error| error.to_string())?;
    let id = VirtualPath::new(path.as_str())
        .map(|path| RootedPath::new(VirtualRoot::Project, path).intern())
        .map_err(|error| error.to_string())?;
    let world = VaultWorld {
        root: vault.root().to_owned(),
        packages,
        document: Source::new(id, note.text),
        files: Mutex::default(),
    };
    let document = typst::compile::<PagedDocument>(&world)
        .output
        .map_err(|errors| {
            let lines: Vec<String> = errors.iter().map(|error| world.describe(error)).collect();
            lines.join("\n")
        })?;
    Ok((world, document))
}

/// A vault as Typst sees it: `/` is the vault's folder.
struct VaultWorld<'a> {
    root: PathBuf,
    packages: &'a SystemPackages,
    document: Source,
    /// What was read, so that one compilation sees one version of each file.
    files: Mutex<HashMap<FileId, FileResult<Bytes>>>,
}

impl VaultWorld<'_> {
    fn describe(&self, error: &SourceDiagnostic) -> String {
        let place = error.span.id().and_then(|id| {
            let start = self.range(error.span)?.start;
            let source = self.source(id).ok()?;
            let line = source.lines().byte_to_line(start)? + 1;
            Some(if id == self.document.id() {
                format!("Line {line}: ")
            } else {
                let (root, path) = (id.get().root(), id.get().vpath());
                match root {
                    VirtualRoot::Project => {
                        format!("{}, line {line}: ", path.get_without_slash())
                    }
                    VirtualRoot::Package(package) => {
                        format!("{package}{}, line {line}: ", path.get_with_slash())
                    }
                }
            })
        });
        let mut text = format!("{}{}", place.unwrap_or_default(), error.message);
        for hint in &error.hints {
            text.push_str(&format!(" ({})", hint.v));
        }
        text
    }

    /// Reads a file that Typst asks for by its path from the root of the vault or of a
    /// package.
    fn read(&self, id: &RootedPath) -> FileResult<Bytes> {
        let path = id.vpath().get_without_slash();
        match id.root() {
            VirtualRoot::Project if path.split('/').any(|part| part.starts_with('.')) => {
                Err(FileError::AccessDenied)
            }
            VirtualRoot::Project => read_in(&self.root, path),
            VirtualRoot::Package(package) => {
                let folder = self.packages.obtain(package)?;
                // A package of the user's own is often a link to where they work on it.
                let root = fs::canonicalize(folder.path())
                    .map_err(|error| FileError::from_io(error, folder.path()))?;
                read_in(&root, path)
            }
        }
    }
}

/// Reads the file at `path` in `root`, which has no links in it.
fn read_in(root: &Path, path: &str) -> FileResult<Bytes> {
    let file = root.join(path);
    let failed = |error| FileError::from_io(error, Path::new(path));
    // Symlinks are followed only to learn that they lead outside.
    let real = fs::canonicalize(&file).map_err(failed)?;
    if !real.starts_with(root) {
        return Err(FileError::AccessDenied);
    }
    if !real.is_file() {
        return Err(FileError::IsDirectory);
    }
    fs::read(&real).map(Bytes::new).map_err(failed)
}

impl World for VaultWorld<'_> {
    fn library(&self) -> &LazyHash<Library> {
        &LIBRARY
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &FONTS.0
    }

    fn main(&self) -> FileId {
        self.document.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.document.id() {
            return Ok(self.document.clone());
        }
        let bytes = self.file(id)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| FileError::InvalidUtf8)?;
        Ok(Source::new(id, text.to_owned()))
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_insert_with(|| self.read(id.get()))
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
    use std::{os::unix::fs::symlink, sync::Arc};

    use tempfile::TempDir;
    use typst::layout::{Frame, FrameItem};
    use typst_kit::packages::{FsPackages, UniversePackages};

    use super::*;

    #[derive(Default)]
    struct Seen {
        text: String,
        shapes: usize,
        images: usize,
    }

    fn inspect(frame: &Frame, seen: &mut Seen) {
        for (_, item) in frame.items() {
            match item {
                FrameItem::Group(group) => inspect(&group.frame, seen),
                FrameItem::Text(text) => seen.text.push_str(&text.text),
                FrameItem::Shape(..) => seen.shapes += 1,
                FrameItem::Image(..) => seen.images += 1,
                FrameItem::Link(..) | FrameItem::Tag(..) => {}
            }
        }
    }

    fn laid_out(vault: &Vault, path: &str, packages: &SystemPackages) -> (PagedDocument, Seen) {
        let (_, document) = lay_out(vault, &NotePath::new(path).unwrap(), packages).unwrap();
        let mut seen = Seen::default();
        for page in document.pages() {
            inspect(&page.frame, &mut seen);
        }
        (document, seen)
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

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

    fn made(vault: &Vault) -> Result<Vec<u8>, String> {
        pdf(vault, &NotePath::new("Work/Doc.typ").unwrap())
    }

    #[test]
    fn a_document_becomes_a_pdf_with_its_math_and_the_files_it_uses() {
        let (_dir, vault) = vault(&[
            (
                "Work/Doc.typ",
                "#set document(title: [Orbits])\n#import \"lib.typ\": who\n= Orbits\n\
                 By #who, $E = m c^2$.\n#read(\"/Data/one.txt\")\n#image(\"dot.svg\")",
            ),
            ("Work/lib.typ", "#let who = [Kepler]"),
            ("Data/one.txt", "Data here"),
            (
                "Work/dot.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>",
            ),
        ]);
        let bytes = made(&vault).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(
            contains_bytes(&bytes, b"Orbits"),
            "missing document title in PDF"
        );
        let (_, seen) = laid_out(&vault, "Work/Doc.typ", &PACKAGES);
        for part in ["Orbits", "Kepler", "Data here", "𝐸=𝑚𝑐2"] {
            assert!(
                seen.text.contains(part),
                "missing {part:?} in {:?}",
                seen.text
            );
        }
        assert_eq!(seen.images, 1, "expected dot.svg image frame");
    }

    #[test]
    fn a_document_keeps_page_layout_and_drawings() {
        let (_dir, vault) = vault(&[(
            "Work/Doc.typ",
            "#set document(title: [Drawing])\n#set page(width: 9cm, height: 6cm)\n\
             #set text(size: 9pt)\n\
             #block(breakable: false)[Words]\n\
             #block(width: 2cm, height: 1cm, place(curve(curve.line((1cm, 1cm)))))\n\
             #box(layout(room => box(width: room.width, height: 1cm, fill: red)))",
        )]);
        let bytes = made(&vault).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(
            contains_bytes(&bytes, b"Drawing"),
            "missing document title in PDF"
        );
        let (document, seen) = laid_out(&vault, "Work/Doc.typ", &PACKAGES);
        assert_eq!(document.pages().len(), 1);
        let size = document.pages()[0].frame.size();
        let width_pt = 9.0 * 72.0 / 2.54;
        let height_pt = 6.0 * 72.0 / 2.54;
        assert!((size.x.to_pt() - width_pt).abs() < 0.01, "{size:?}");
        assert!((size.y.to_pt() - height_pt).abs() < 0.01, "{size:?}");
        assert!(seen.text.contains("Words"), "{:?}", seen.text);
        assert!(
            seen.shapes >= 2,
            "expected curve and filled box shapes, got {}",
            seen.shapes
        );
        assert!(
            contains_bytes(&bytes, b"/MediaBox"),
            "missing /MediaBox in PDF"
        );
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

    /// Has nothing, and says what it was asked for.
    struct Nothing(Arc<Mutex<Vec<String>>>);

    impl Downloader for Nothing {
        fn stream(&self, _: &dyn Any, url: &str) -> io::Result<(Option<usize>, Box<dyn Read>)> {
            self.0.lock().unwrap().push(url.to_owned());
            Err(io::ErrorKind::NotFound.into())
        }
    }

    #[test]
    fn a_package_is_used_from_disk_or_asked_for_and_reads_only_its_own_files() {
        let (dir, vault) = vault(&[("secret.txt", "secret")]);
        let kept = tempfile::tempdir().unwrap();
        let package = kept.path().join("local/hi/0.1.0");
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("typst.toml"),
            "[package]\nname = \"hi\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
        )
        .unwrap();
        symlink(dir.path().join("secret.txt"), package.join("link.txt")).unwrap();
        fs::write(
            package.join("lib.typ"),
            "#let hi = read(\"hi.txt\")\n#let bad(path) = read(path)",
        )
        .unwrap();
        fs::write(package.join("hi.txt"), "Hi there").unwrap();

        let asked = Arc::new(Mutex::new(Vec::new()));
        let packages = SystemPackages::from_parts(
            Some(FsPackages::new(kept.path())),
            Some(FsPackages::new(kept.path().join("cache"))),
            UniversePackages::new(Nothing(asked.clone())),
        );
        let made = |text: &str| {
            let path = NotePath::new("Doc.typ").unwrap();
            fs::write(dir.path().join("Doc.typ"), text).unwrap();
            pdf_with(&vault, &path, &packages)
        };
        let bytes = made("#import \"@local/hi:0.1.0\": hi\n#hi").unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        let (_, seen) = laid_out(&vault, "Doc.typ", &packages);
        assert!(seen.text.contains("Hi there"), "{:?}", seen.text);
        for path in ["/secret.txt", "link.txt", "../../../../secret.txt"] {
            let text = format!("#import \"@local/hi:0.1.0\": bad\n#bad(\"{path}\")");
            let problem = made(&text).unwrap_err();
            assert!(
                problem.starts_with("@local/hi:0.1.0/lib.typ, line 2: "),
                "{problem}"
            );
        }
        assert!(asked.lock().unwrap().is_empty());

        let problem = made("#import \"@preview/cetz:0.4.2\"").unwrap_err();
        assert!(
            problem.starts_with("Line 1: package not found"),
            "{problem}"
        );
        let url = "https://packages.typst.org/preview/cetz-0.4.2.tar.gz";
        assert_eq!(asked.lock().unwrap()[0], url);
    }
}
