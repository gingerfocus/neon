//! Runs TeX in the system's sandbox.

use std::{
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use std::os::unix::process::CommandExt as _;

use neon_vault::{NotePath, Vault};
use rustix::process::{Pid, Signal, kill_process_group};
use tempfile::TempDir;

use crate::report::problems;

const PROFILE: &str = include_str!("sandbox.sb");

/// A document can loop forever. Tectonic's first run downloads what it needs.
const LONGEST: Duration = Duration::from_secs(5 * 60);
/// How often a run is checked for its end.
const CHECK: Duration = Duration::from_millis(25);

/// `latexmk` gives names to a shell, where these mean something, or TeX reads them.
const UNSAFE_IN_NAME: [char; 8] = ['$', '`', '"', '%', '~', '#', '&', ';'];

const NO_TEX: &str = "Neon uses the LaTeX on this computer, and found none. Install \
    Tectonic (brew install tectonic), which is small, or a TeX Live with latexmk, such \
    as MacTeX or TinyTeX. Then save the document again.";

enum Tex {
    /// Runs TeX, BibTeX and the rest as often as the document needs.
    Latexmk(PathBuf),
    Tectonic(PathBuf),
}

pub fn typeset(
    vault: &Vault,
    path: &NotePath,
    folders: &[PathBuf],
    out: &Mutex<Option<TempDir>>,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
    // One run at a time uses the folder.
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    let said = |error: std::io::Error| format!("Could not run LaTeX: {error}");
    let text = vault.read(path).map_err(|error| error.to_string())?.text;
    if let Some(bad) = path.name().chars().find(|c| UNSAFE_IN_NAME.contains(c)) {
        return Err(format!("LaTeX cannot use a file with {bad} in its name."));
    }
    let tex = find(folders).ok_or(NO_TEX)?;
    if out.is_none() {
        *out = Some(tempfile::tempdir().map_err(said)?);
    }
    let dir = out.as_ref().expect("made above").path();
    let dir = dir.canonicalize().map_err(said)?;

    let printed = dir.join("neon-output.txt");
    let mut command = command(&tex, &text, vault.root(), path, &dir).map_err(said)?;
    let log = File::create(&printed).map_err(said)?;
    command
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(said)?)
        .stderr(log);
    let ended = wait(command.spawn().map_err(said)?, stopped).map_err(said)?;

    let made = match ended {
        Some(status) if status.success() => {
            let pdf = Path::new(path.name()).with_extension("pdf");
            fs::read(dir.join(pdf)).map_err(|_| "LaTeX made no pages.".to_owned())
        }
        Some(_) => {
            let output = fs::read(&printed).map_err(said)?;
            Err(problems(&String::from_utf8_lossy(&output), path.name()))
        }
        None => Err("LaTeX took too long, so Neon stopped it.".into()),
    };
    if made.is_err() {
        // What a broken run leaves can break the next one.
        *out = None;
    }
    made
}

fn find(folders: &[PathBuf]) -> Option<Tex> {
    let named = |name: &str| {
        let mut files = folders.iter().map(|folder| folder.join(name));
        files.find(|file| file.is_absolute() && file.is_file())
    };
    let latexmk = named("latexmk").map(Tex::Latexmk);
    latexmk.or_else(|| named("tectonic").map(Tex::Tectonic))
}

fn command(
    tex: &Tex,
    text: &str,
    vault: &Path,
    path: &NotePath,
    out: &Path,
) -> std::io::Result<Command> {
    let (Tex::Latexmk(program) | Tex::Tectonic(program)) = tex;
    let home = std::env::home_dir().unwrap_or_default();
    let home = home.canonicalize().unwrap_or(home);
    let cache = std::env::var_os("TECTONIC_CACHE_DIR").map(PathBuf::from);
    let cache = cache.unwrap_or_else(|| home.join("Library/Caches/Tectonic"));
    let cache = cache.canonicalize().unwrap_or(cache);
    let vault = vault.canonicalize()?;
    let real = program.canonicalize()?;
    // The TeX Live that a program is in, which may be in the home folder.
    let tree = real
        .ancestors()
        .find(|folder| folder.ends_with("texmf-dist"))
        .and_then(Path::parent)
        .unwrap_or(&real);

    let mut command = Command::new("/usr/bin/sandbox-exec");
    for (name, value) in [
        ("VAULT", vault.as_os_str()),
        ("HIDDEN", &hidden_in(&vault)),
        ("OUT", out.as_os_str()),
        ("PROGRAM", real.as_os_str()),
        ("TREE", tree.as_os_str()),
        ("HOME", home.as_os_str()),
        ("TECTONIC", cache.as_os_str()),
    ] {
        let mut set = OsString::from(format!("{name}="));
        set.push(value);
        command.arg("-D").arg(set);
    }
    command.args(["-p", PROFILE]).arg(program);
    let mut folder = OsString::from(program.parent().unwrap_or(Path::new("/")));
    folder.push(":/usr/bin:/bin");
    command
        // A document can print what is in its environment.
        .env_clear()
        .env("PATH", folder)
        .env("HOME", &home)
        .env("TMPDIR", out)
        .env("LC_ALL", "en_US.UTF-8")
        .env("TECTONIC_CACHE_DIR", &cache)
        // TeX breaks the lines it prints, also inside a file's name.
        .env("max_print_line", "1000")
        .current_dir(vault.join(path.folder()))
        // So that stopping it also stops what it started.
        .process_group(0);
    match tex {
        Tex::Latexmk(_) => command
            // A `latexmkrc` beside the document would be run as a program.
            .arg("-norc")
            .arg(engine(text))
            .args(["-interaction=nonstopmode", "-halt-on-error"])
            .args(["-file-line-error", "-no-shell-escape"])
            .arg(joined("-outdir=", out)),
        Tex::Tectonic(_) => command
            .args(["--untrusted", "--color=never"])
            .arg(joined("--outdir=", out))
            // The same document then gives the same PDF, which is not shown again.
            .env("SOURCE_DATE_EPOCH", today()),
    };
    let file = path.as_str().rsplit('/').next().unwrap_or_default();
    command.arg(format!("./{file}"));
    Ok(command)
}

fn joined(option: &str, value: &Path) -> OsString {
    let mut joined = OsString::from(option);
    joined.push(value);
    joined
}

/// When the local day started, which Tectonic turns back into the local date.
fn today() -> String {
    let now = jiff::Zoned::now();
    let start = now.start_of_day().unwrap_or(now);
    start.timestamp().as_second().to_string()
}

/// A pattern for what is hidden in the vault. Any character but a plain one becomes
/// `.`, so that nothing in the vault's own path is read as a pattern.
fn hidden_in(vault: &Path) -> OsString {
    let vault = vault.as_os_str().as_encoded_bytes().iter();
    let plain = vault.map(|&byte| match byte {
        b'/' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => char::from(byte),
        _ => '.',
    });
    format!("^{}/(.*/)?\\.", plain.collect::<String>()).into()
}

/// The option for the TeX that a comment at the top asks for, as TeXShop and others
/// read it: `% !TEX program = xelatex`.
fn engine(text: &str) -> &'static str {
    let asked = text
        .lines()
        .take_while(|line| line.trim().is_empty() || line.starts_with('%'))
        .find_map(|line| {
            let line = line.to_lowercase();
            let (key, value) = line.split_once('=')?;
            (key.contains("!tex") && key.trim_end().ends_with("program"))
                .then(|| value.trim().to_owned())
        });
    match asked.as_deref() {
        Some("xelatex") => "-pdfxe",
        Some("lualatex") => "-pdflua",
        _ => "-pdf",
    }
}

/// Waits for the end. `None` if it was stopped or took too long.
fn wait(mut child: Child, stopped: &dyn Fn() -> bool) -> std::io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if stopped() || start.elapsed() > LONGEST {
            kill_process_group(Pid::from_child(&child), Signal::KILL).ok();
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(CHECK);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::Typesetter;

    /// A vault with `Work/Doc.tex`, and a `tectonic` that is this shell script. It
    /// gets the folder for the PDF as `$out` and runs in the real sandbox.
    fn setup(script: &str) -> (TempDir, Vault, Typesetter) {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = (dir.path().join("vault"), dir.path().join("bin"));
        fs::create_dir_all(root.join("Work")).unwrap();
        fs::create_dir(&bin).unwrap();
        fs::write(root.join("Work/Doc.tex"), "Hello").unwrap();
        let program = bin.join("tectonic");
        let script = format!("#!/bin/sh\nout=\"${{3#--outdir=}}\"\n{script}\n");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let vault = Vault::open(&root).unwrap();
        (dir, vault, Typesetter::with_folders(vec![bin]))
    }

    fn doc() -> NotePath {
        NotePath::new("Work/Doc.tex").unwrap()
    }

    #[test]
    fn a_document_becomes_what_the_program_wrote() {
        let (_dir, vault, tex) = setup("cat \"$4\" ../more.txt > \"$out/Doc.pdf\"");
        fs::write(vault.root().join("more.txt"), " there").unwrap();
        assert_eq!(tex.run(vault, doc())().unwrap(), b"Hello there");
    }

    #[test]
    fn a_mistake_is_told_with_its_line() {
        let (_dir, vault, tex) = setup("echo 'error: Doc.tex:3: Bad' >&2; exit 1");
        assert_eq!(tex.run(vault, doc())().unwrap_err(), "Line 3: Bad");
    }

    #[test]
    fn a_document_reads_only_visible_files_in_the_vault_and_writes_none() {
        let (dir, vault, tex) = setup(
            "for file in ../../secret.txt link.txt ../.neon/state.txt; do\n\
             cat \"$file\" >> \"$out/Doc.pdf\"; done\n\
             echo changed > Doc.tex; echo new > new.txt; echo \"$SECRET\" >> \"$out/Doc.pdf\"\n\
             ls ../.. >> \"$out/Doc.pdf\"; true",
        );
        fs::write(dir.path().join("secret.txt"), "secret").unwrap();
        fs::create_dir_all(vault.root().join(".neon")).unwrap();
        fs::write(vault.root().join(".neon/state.txt"), "secret").unwrap();
        let work = vault.root().join("Work");
        symlink(dir.path().join("secret.txt"), work.join("link.txt")).unwrap();
        assert_eq!(tex.run(vault, doc())().unwrap(), b"\n");
        assert_eq!(fs::read(work.join("Doc.tex")).unwrap(), b"Hello");
        assert!(!work.join("new.txt").exists());
    }

    #[test]
    fn asking_again_stops_the_run_and_what_it_started() {
        let (_dir, vault, tex) = setup("sleep 600 & wait");
        let first = tex.run(vault.clone(), doc());
        let running = thread::spawn(first);
        let start = Instant::now();
        thread::sleep(CHECK);
        drop(tex);
        assert!(running.join().unwrap().is_err());
        assert!(start.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn without_tex_or_with_a_name_for_the_shell_nothing_runs() {
        let (dir, vault, tex) = setup("exit 1");
        let name = "Work/$(x).tex";
        fs::write(vault.root().join(name), "").unwrap();
        let problem = tex.run(vault.clone(), NotePath::new(name).unwrap())();
        assert!(problem.unwrap_err().contains('$'));
        let none = Typesetter::with_folders(vec![dir.path().to_owned()]);
        assert_eq!(none.run(vault, doc())().unwrap_err(), NO_TEX);
    }

    #[test]
    fn a_comment_at_the_top_chooses_the_engine() {
        for (text, option) in [
            ("\\documentclass{article}", "-pdf"),
            ("% !TEX program = xelatex\n", "-pdfxe"),
            ("%!TeX TS-program=LuaLaTeX\r\n", "-pdflua"),
            ("\\begin{document}\n% !TEX program = xelatex", "-pdf"),
        ] {
            assert_eq!(engine(text), option, "{text}");
        }
    }
}
