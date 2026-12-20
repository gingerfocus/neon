//! Notices when any program changes the vault.

use std::path::Path;

use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

/// Sends one `()` for each change to a visible file until the watcher is dropped.
pub fn watch(root: &Path) -> notify::Result<(RecommendedWatcher, UnboundedReceiver<()>)> {
    let (sender, receiver) = unbounded();
    let base = root.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        // An error can mean events were lost, so it counts as a change.
        if event.map_or(true, |event| matters(&base, &event)) {
            let _ = sender.unbounded_send(());
        }
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    Ok((watcher, receiver))
}

fn matters(root: &Path, event: &Event) -> bool {
    !matches!(event.kind, EventKind::Access(_))
        && (event.paths.is_empty()
            || event
                .paths
                .iter()
                .any(|path| is_visible(root, path) || is_copies(root, path)))
}

/// Whether this is the list of private copies on Kamio. An agent's upload ends after
/// its note is written, and only this file tells.
fn is_copies(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root)
        .is_ok_and(|inside| inside == Path::new(".neon/private.json"))
}

/// Whether no part of the path below the root is hidden. Neon's own lock and
/// temporary files are in `.neon`.
fn is_visible(root: &Path, path: &Path) -> bool {
    let inside = path.strip_prefix(root).unwrap_or(path);
    !inside
        .components()
        .any(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt as _;

    #[test]
    fn a_new_note_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (watcher, mut changes) = watch(&root).unwrap();
        // Gives up by ending the stream, so the test cannot hang.
        let stop = std::thread::spawn(move || {
            std::thread::park_timeout(std::time::Duration::from_secs(20));
            drop(watcher);
        });
        std::fs::write(root.join("A.md"), "text").unwrap();
        let noticed = gpui_kit::block_on(changes.next());
        stop.thread().unpark();
        assert_eq!(noticed, Some(()));
    }

    #[test]
    fn hidden_files_do_not_matter() {
        let root = Path::new("/home/me/.notes");
        let event = |path: &str| Event::new(EventKind::Any).add_path(root.join(path));
        assert!(matters(root, &event("Inbox/A.md")));
        assert!(!matters(root, &event(".neon/lock")));
        assert!(!matters(root, &event(".neon/published.json")));
        assert!(matters(root, &event(".neon/private.json")));
        assert!(!matters(root, &event("Projects/.DS_Store")));
        assert!(matters(root, &Event::new(EventKind::Any)));
    }
}
