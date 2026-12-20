//! Turns a LaTeX document in a vault into a PDF.
//!
//! Neon brings no TeX of its own, which would be far larger than Neon. It runs the one
//! on this computer: `latexmk` from a TeX Live such as MacTeX or TinyTeX, or Tectonic.
//!
//! A document may come from an agent, so the program runs in a sandbox: it reads no
//! one's files but the vault's, nothing hidden in it, and cannot write to it.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use neon_vault::{NotePath, Vault};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod report;

/// Typesets one document, again and again as it changes. What TeX writes next to the
/// PDF is kept between runs, which makes the next one faster, and goes when this does.
pub struct Typesetter {
    /// Counts the runs asked for. A run that is no longer the latest stops.
    latest: Arc<AtomicU64>,
    /// Where to look for TeX.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    folders: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    out: Arc<std::sync::Mutex<Option<tempfile::TempDir>>>,
}

impl Default for Typesetter {
    fn default() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        // An app that Finder starts does not get the shell's `PATH`.
        let usual = [
            PathBuf::from("/Library/TeX/texbin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/local/bin"),
            home.join("Library/TinyTeX/bin/universal-darwin"),
            home.join(".cargo/bin"),
            home.join(".local/bin"),
        ];
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::with_folders(std::env::split_paths(&path).chain(usual).collect())
    }
}

impl Typesetter {
    fn with_folders(folders: Vec<PathBuf>) -> Self {
        Self {
            latest: Arc::default(),
            folders,
            #[cfg(target_os = "macos")]
            out: Arc::default(),
        }
    }

    /// Typesets the document at `path` when called: its PDF, or what is wrong with it,
    /// one problem to a line. That can take a while, so call it off the main thread.
    /// Asking again stops a run that has not ended, as does dropping the typesetter.
    pub fn run(
        &self,
        vault: Vault,
        path: NotePath,
    ) -> impl FnOnce() -> Result<Vec<u8>, String> + Send + use<> {
        let number = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let latest = self.latest.clone();
        let stopped = move || latest.load(Ordering::Relaxed) != number;
        #[cfg(target_os = "macos")]
        {
            let (folders, out) = (self.folders.clone(), self.out.clone());
            move || macos::typeset(&vault, &path, &folders, &out, &stopped)
        }
        #[cfg(not(target_os = "macos"))]
        move || {
            let _ = (vault, path, stopped);
            Err("Neon typesets LaTeX only on a Mac for now.".into())
        }
    }
}

impl Drop for Typesetter {
    fn drop(&mut self) {
        self.latest.fetch_add(1, Ordering::Relaxed);
    }
}
