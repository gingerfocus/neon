//! Finds a newer release of Neon on GitHub, and puts it in place of the app that is
//! running.
//!
//! Neon has no Developer ID, so a release is trusted because GitHub served it over
//! HTTPS from Neon's own repository and it has the checksum GitHub lists for it.
//! The old app stays where it is until the new one has been checked and has started.

use std::{
    fmt, fs, io,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde_json::Value;
use sha2::{Digest as _, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const API: &str = "https://api.github.com/repos/gingerfocus/neon/releases/latest";
const FILES: &str = "https://github.com/gingerfocus/neon/releases/download/";
/// Every release, for people.
pub const PAGE: &str = "https://github.com/gingerfocus/neon/releases";

const CHECK_TIME: Duration = Duration::from_secs(20);
const DOWNLOAD_TIME: Duration = Duration::from_secs(15 * 60);
const REPLY_LIMIT: u64 = 4 << 20;
const IMAGE_LIMIT: u64 = 1 << 30;

/// The numbers of a version such as `0.2.2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u64; 3]);

impl Version {
    /// The version that is running.
    pub fn current() -> Self {
        Self::read(env!("CARGO_PKG_VERSION")).unwrap_or(Self([0; 3]))
    }

    /// Reads `0.2.2` or `v0.2.2`. Anything more, as in `1.0.0-beta`, is refused.
    fn read(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
        let mut next = || parts.next()?.parse().ok();
        let version = Self([next()?, next()?, next()?]);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// A release that is newer than this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// What is new, for people.
    pub page: String,
    /// The disk image for this computer, if the release has one.
    pub image: Option<Image>,
}

/// A disk image with the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub url: String,
    /// In lower-case hex.
    pub sha256: String,
}

impl Release {
    /// Whether Neon can install it.
    pub fn has_image(&self) -> bool {
        self.image.is_some()
    }
}

/// The app bundle that is running, if Neon was started from one.
pub fn running_app() -> Option<PathBuf> {
    bundle_of(&std::env::current_exe().ok()?.canonicalize().ok()?)
}

fn bundle_of(program: &Path) -> Option<PathBuf> {
    let inside = program.parent()?;
    let app = inside.parent()?.parent()?;
    (inside.ends_with("Contents/MacOS") && app.extension()? == "app").then(|| app.to_path_buf())
}

/// Asks GitHub for the newest release. `None` if this is the newest.
pub fn check() -> Result<Option<Release>, String> {
    check_at(API, FILES, Version::current())
}

fn check_at(api: &str, files: &str, current: Version) -> Result<Option<Release>, String> {
    let mut reply = agent(api, CHECK_TIME)
        .get(api)
        .header("accept", "application/vnd.github+json")
        .call()
        .map_err(|error| format!("Could not reach GitHub: {error}"))?;
    match reply.status().as_u16() {
        200 => {}
        // There is no release yet.
        404 => return Ok(None),
        status => return Err(format!("GitHub answered with status {status}.")),
    }
    let mut body = Vec::new();
    reply
        .body_mut()
        .as_reader()
        .take(REPLY_LIMIT)
        .read_to_end(&mut body)
        .map_err(|error| format!("Could not reach GitHub: {error}"))?;
    let release = serde_json::from_slice(&body)
        .ok()
        .and_then(|reply| read_release(&reply, files))
        .ok_or("GitHub's answer was not understood.")?;
    Ok((release.version > current).then_some(release))
}

/// `files` is where images may come from.
fn read_release(reply: &Value, files: &str) -> Option<Release> {
    let version = Version::read(reply.get("tag_name")?.as_str()?)?;
    let name = format!("Neon-{version}-{}.dmg", arch());
    let image = reply.get("assets")?.as_array()?.iter().find_map(|asset| {
        let text = |key| asset.get(key)?.as_str();
        let url = text("browser_download_url")?;
        let sha256 = text("digest")?.strip_prefix("sha256:")?;
        (text("name")? == name && url.starts_with(files)).then(|| Image {
            url: url.to_owned(),
            sha256: sha256.to_ascii_lowercase(),
        })
    });
    Some(Release {
        version,
        page: format!("{PAGE}/tag/v{version}"),
        image,
    })
}

/// The processor's name as `uname -m` gives it, which `packaging/mac.sh` uses.
fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// The HTTP client for one call, with the platform's certificates.
fn agent(url: &str, timeout: Duration) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            // A redirect must not lead away from HTTPS. Only tests start without it.
            .https_only(url.starts_with("https://"))
            .tls_config(tls)
            .timeout_connect(Some(CHECK_TIME))
            .timeout_global(Some(timeout))
            .build(),
    )
}

/// Downloads a release and puts it in place of `app`, which may be running. If any
/// step fails, `app` is as it was.
pub fn install(release: &Release, app: &Path) -> Result<(), String> {
    let image = release
        .image
        .as_ref()
        .ok_or("This release has no app for this computer.")?;
    let work = Work::beside(app)?;
    let file = work.0.join("Neon.dmg");
    download(image, &file)?;
    let new = work.unpack(&file)?;
    run("codesign", &["--verify", "--deep", "--strict"], &[&new])?;
    starts_as(&new, release.version)?;
    swap(app, &new, &work.0.join("Old.app"))
        .map_err(|error| format!("Could not replace {}: {error}", app.display()))
}

fn download(image: &Image, to: &Path) -> Result<(), String> {
    let failed = |error: &dyn fmt::Display| format!("Could not download it: {error}");
    let mut reply = agent(&image.url, DOWNLOAD_TIME)
        .get(&image.url)
        .call()
        .map_err(|error| failed(&error))?;
    if reply.status() != 200 {
        return Err(failed(&format!("status {}", reply.status().as_u16())));
    }
    let mut from = reply.body_mut().as_reader().take(IMAGE_LIMIT);
    let mut file = fs::File::create_new(to).map_err(|error| failed(&error))?;
    let mut hash = Sha256::new();
    let mut part = vec![0; 64 << 10];
    loop {
        match from.read(&mut part) {
            Ok(0) => break,
            Ok(size) => {
                hash.update(&part[..size]);
                file.write_all(&part[..size])
                    .map_err(|error| failed(&error))?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(failed(&error)),
        }
    }
    let found: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if found == image.sha256 {
        Ok(())
    } else {
        Err("The download is damaged: its checksum is not the one GitHub lists.".into())
    }
}

/// A folder beside the app, so that the new app only has to be renamed. It goes away
/// with all that is in it.
struct Work(PathBuf);

impl Work {
    fn beside(app: &Path) -> Result<Self, String> {
        let parent = app.parent().ok_or("The app is not in a folder.")?;
        let folder = parent.join(format!(".Neon-update-{}", std::process::id()));
        fs::create_dir(&folder).map_err(|error| {
            format!(
                "Neon cannot change the folder it is in, {}: {error}",
                parent.display()
            )
        })?;
        Ok(Self(folder))
    }

    fn mounted(&self) -> PathBuf {
        self.0.join("image")
    }

    /// Copies the app out of the disk image.
    fn unpack(&self, image: &Path) -> Result<PathBuf, String> {
        let (from, new) = (self.mounted(), self.0.join("Neon.app"));
        fs::create_dir(&from).map_err(|error| format!("Could not open the image: {error}"))?;
        run(
            "hdiutil",
            &["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"],
            &[&from, image],
        )?;
        let copied = run("ditto", &[], &[&from.join("Neon.app"), &new]);
        run("hdiutil", &["detach", "-quiet", "-force"], &[&from])?;
        copied.map(|()| new)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        // Nothing can be done about a failure here, and the app itself is not in it.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs one of the system's own programs.
fn run(program: &str, options: &[&str], paths: &[&Path]) -> Result<(), String> {
    let output = Command::new(Path::new("/usr/bin").join(program))
        .args(options)
        .args(paths)
        .output()
        .map_err(|error| format!("Could not run {program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "The new app was refused by {program}: {}",
        why.trim()
    ))
}

/// Checks that the new app runs on this computer and is the version it should be.
fn starts_as(app: &Path, version: Version) -> Result<(), String> {
    let output = Command::new(app.join("Contents/MacOS/neon"))
        .arg("--version")
        .output()
        .map_err(|error| format!("The new app does not start: {error}"))?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && said.trim() == format!("neon {version}") {
        Ok(())
    } else {
        Err(format!("The new app is not Neon {version}."))
    }
}

/// Puts `new` where `app` is. If that fails, the old one goes back.
fn swap(app: &Path, new: &Path, old: &Path) -> io::Result<()> {
    fs::rename(app, old)?;
    fs::rename(new, app).inspect_err(|_| {
        let _ = fs::rename(old, app);
    })
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader},
        net::TcpListener,
        thread,
    };

    use super::*;

    /// Answers one request per reply, in order. Returns where it listens.
    fn serve(replies: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&stream).lines();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        address
    }

    #[cfg(target_os = "macos")]
    fn sha256(bytes: &[u8]) -> String {
        let hash = Sha256::digest(bytes);
        hash.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn reply(tag: &str, files: &str) -> Vec<u8> {
        let name = format!("Neon-{}-{}.dmg", &tag[1..], arch());
        format!(
            r#"{{"tag_name":"{tag}","assets":[
                {{"name":"notes.txt","browser_download_url":"{files}notes.txt","digest":"sha256:00"}},
                {{"name":"{name}","browser_download_url":"{files}{tag}/{name}","digest":"sha256:AB"}}]}}"#
        )
        .into_bytes()
    }

    const CURRENT: Version = Version([0, 2, 2]);

    #[test]
    fn versions_are_compared_by_number() {
        let read = |text| Version::read(text).unwrap();
        assert!(read("v0.10.0") > read("0.9.12"));
        assert_eq!(read("v1.2.3").to_string(), "1.2.3");
        for text in ["", "1.2", "1.2.3.4", "1.0.0-beta", "nightly"] {
            assert_eq!(Version::read(text), None, "{text}");
        }
        assert_ne!(Version::current(), Version([0; 3]));
    }

    #[test]
    fn only_a_newer_release_is_offered() {
        for (tag, newer) in [("v0.2.1", false), ("v0.2.2", false), ("v0.3.0", true)] {
            let api = serve(vec![("200 OK", reply(tag, FILES))]);
            let found = check_at(&api, FILES, CURRENT).unwrap();
            assert_eq!(found.is_some(), newer, "{tag}");
            if let Some(release) = found {
                assert!(release.has_image());
                assert_eq!(release.image.unwrap().sha256, "ab");
                assert!(release.page.ends_with("/releases/tag/v0.3.0"));
            }
        }
        let api = serve(vec![("404 Not Found", Vec::new())]);
        assert_eq!(check_at(&api, FILES, CURRENT), Ok(None));
        for answer in [
            ("403 Forbidden", Vec::new()),
            ("200 OK", b"<html>".to_vec()),
        ] {
            assert!(check_at(&serve(vec![answer]), FILES, CURRENT).is_err());
        }
    }

    #[test]
    fn an_image_from_elsewhere_or_without_a_checksum_is_not_offered() {
        let elsewhere = reply("v0.3.0", "https://example.com/");
        let unchecked = String::from_utf8(reply("v0.3.0", FILES))
            .unwrap()
            .replace("digest", "other");
        for body in [elsewhere, unchecked.into_bytes()] {
            let release = check_at(&serve(vec![("200 OK", body)]), FILES, CURRENT);
            assert!(!release.unwrap().unwrap().has_image());
        }
    }

    #[test]
    fn the_app_is_found_from_the_program_in_it() {
        let app = Path::new("/Applications/Neon.app");
        assert_eq!(
            bundle_of(&app.join("Contents/MacOS/neon")).as_deref(),
            Some(app)
        );
        assert_eq!(bundle_of(Path::new("/usr/local/bin/neon")), None);
        assert_eq!(bundle_of(Path::new("/a/Contents/MacOS/neon")), None);
    }

    #[cfg(target_os = "macos")]
    mod mac {
        use std::os::unix::fs::PermissionsExt as _;

        use super::*;

        /// An app that says it is `version`.
        fn app(at: &Path, version: &str) {
            let programs = at.join("Contents/MacOS");
            fs::create_dir_all(&programs).unwrap();
            let program = programs.join("neon");
            fs::write(&program, format!("#!/bin/sh\necho neon {version}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            let plist = "<plist version=\"1.0\"><dict>\
                <key>CFBundleExecutable</key><string>neon</string>\
                <key>CFBundleIdentifier</key><string>neon.test</string>\
                <key>CFBundlePackageType</key><string>APPL</string></dict></plist>";
            fs::write(at.join("Contents/Info.plist"), plist).unwrap();
        }

        /// A folder with the app 0.2.2, and the bytes of an image with `version`.
        fn setup(version: &str, signed: bool) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("Apps/Neon.app");
            app(&old, "0.2.2");
            let from = dir.path().join("from");
            app(&from.join("Neon.app"), version);
            if signed {
                run("codesign", &["-s", "-"], &[&from.join("Neon.app")]).unwrap();
            }
            let image = dir.path().join("new.dmg");
            let options = ["create", "-quiet", "-format", "UDZO", "-srcfolder"];
            run("hdiutil", &options, &[&from, &image]).unwrap();
            let bytes = fs::read(&image).unwrap();
            (dir, old, bytes)
        }

        fn release(bytes: Vec<u8>, sha256: String) -> Release {
            Release {
                version: Version([0, 3, 0]),
                page: String::new(),
                image: Some(Image {
                    url: serve(vec![("200 OK", bytes)]),
                    sha256,
                }),
            }
        }

        fn says(app: &Path, version: [u64; 3]) -> bool {
            starts_as(app, Version(version)).is_ok()
        }

        fn files_beside(app: &Path) -> usize {
            fs::read_dir(app.parent().unwrap()).unwrap().count()
        }

        #[test]
        fn a_release_takes_the_place_of_the_app() {
            let (_dir, app, bytes) = setup("0.3.0", true);
            let sum = sha256(&bytes);
            install(&release(bytes, sum), &app).unwrap();
            assert!(says(&app, [0, 3, 0]));
            assert_eq!(files_beside(&app), 1);
        }

        fn refuses(app: &Path, release: &Release, why: &str) {
            let error = install(release, app).unwrap_err();
            assert!(error.contains(why), "{error}");
            assert!(says(app, [0, 2, 2]));
            assert_eq!(files_beside(app), 1);
        }

        #[test]
        fn a_damaged_download_leaves_the_app_as_it_was() {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("Neon.app");
            app(&old, "0.2.2");
            refuses(&old, &release(b"half".to_vec(), "00".into()), "checksum");
            let sum = sha256(b"not an image");
            refuses(&old, &release(b"not an image".to_vec(), sum), "hdiutil");
        }

        #[test]
        fn an_app_that_is_not_signed_is_refused() {
            let (_dir, app, bytes) = setup("0.3.0", false);
            let sum = sha256(&bytes);
            refuses(&app, &release(bytes, sum), "codesign");
        }

        #[test]
        fn an_app_of_another_version_is_refused() {
            let (_dir, app, bytes) = setup("0.2.9", true);
            let sum = sha256(&bytes);
            refuses(&app, &release(bytes, sum), "not Neon 0.3.0");
        }

        #[test]
        fn a_failed_swap_puts_the_old_app_back() {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("Neon.app");
            app(&old, "0.2.2");
            let missing = dir.path().join("missing");
            assert!(swap(&old, &missing, &dir.path().join("Old.app")).is_err());
            assert!(says(&old, [0, 2, 2]));
        }
    }
}
