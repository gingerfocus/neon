//! Single-instance deep-link forwarding on Linux over a user-private Unix socket.
//!
//! When a browser invokes `neon neon://auth/callback?...` while Neon is already
//! running, the new process hands the URL to the running window and exits so the
//! in-memory PKCE sign-in can finish.

use std::{
    fs,
    io::{BufRead as _, BufReader, ErrorKind, Read as _, Write as _},
    os::unix::{
        fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedSender;

const SOCKET_NAME: &str = "neon.sock";
const MAX_URL_BYTES: usize = 8192;
const MAX_URLS_PER_CONN: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Removes the socket when the running instance exits, only if it is still the
/// same inode created by this instance.
pub struct Guard {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.dev() == self.dev
            && meta.ino() == self.ino
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Returns the current process's effective UID safely via `/proc/self`.
fn current_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|meta| meta.uid())
}

/// Returns `true` when `dir` is a real directory (not a symlink) owned by this
/// user and inaccessible to group/others.
fn is_private_dir(dir: &Path, expected_uid: u32) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    meta.file_type().is_dir() && meta.uid() == expected_uid && (meta.mode() & 0o077 == 0)
}

/// Returns the user-private socket path under `$XDG_RUNTIME_DIR`, if available
/// and verified private to this user.
fn socket_path() -> Option<PathBuf> {
    let uid = current_uid()?;
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    (dir.is_absolute() && is_private_dir(&dir, uid)).then(|| dir.join(SOCKET_NAME))
}

fn is_valid_url(url: &str) -> bool {
    url.len() <= MAX_URL_BYTES
        && url.starts_with("neon://")
        && !url.chars().any(char::is_control)
}

/// Sends valid `neon://` URLs to an already-running Neon instance. Returns `true`
/// only if at least one URL was accepted and flushed.
pub fn forward(urls: &[String]) -> bool {
    let Some(path) = socket_path() else {
        return false;
    };
    forward_to(&path, urls)
}

fn forward_to(path: &Path, urls: &[String]) -> bool {
    let valid: Vec<&str> = urls
        .iter()
        .map(String::as_str)
        .filter(|url| is_valid_url(url))
        .collect();
    if valid.is_empty() {
        return false;
    }
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    for url in valid {
        if writeln!(stream, "{url}").is_err() {
            return false;
        }
    }
    stream.flush().is_ok()
}

/// Listens for forwarded `neon://` links from later invocations.
pub fn listen(tx: UnboundedSender<String>) -> Option<Guard> {
    let path = socket_path()?;
    let uid = current_uid()?;
    listen_at(path, uid, tx)
}

fn listen_at(path: PathBuf, uid: u32, tx: UnboundedSender<String>) -> Option<Guard> {
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_socket() || meta.uid() != uid {
                return None;
            }
            match UnixStream::connect(&path) {
                // Another Neon instance owns this socket.
                Ok(_) => return None,
                // Only reclaim a truly dead socket.
                Err(connect_err) if connect_err.kind() == ErrorKind::ConnectionRefused => {
                    fs::remove_file(&path).ok()?;
                    UnixListener::bind(&path).ok()?
                }
                Err(_) => return None,
            }
        }
        Err(_) => return None,
    };
    if fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_err() {
        let _ = fs::remove_file(&path);
        return None;
    }
    let Ok(meta) = fs::symlink_metadata(&path) else {
        let _ = fs::remove_file(&path);
        return None;
    };
    let guard = Guard {
        path,
        dev: meta.dev(),
        ino: meta.ino(),
    };
    thread::Builder::new()
        .name("neon-ipc".into())
        .spawn(move || serve(listener, tx))
        .ok()?;
    Some(guard)
}

fn serve(listener: UnixListener, tx: UnboundedSender<String>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            break;
        };
        let deadline = Instant::now() + IO_TIMEOUT;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let max_bytes = ((MAX_URL_BYTES + 1) * MAX_URLS_PER_CONN) as u64;
        let mut reader = BufReader::new(stream.take(max_bytes));
        for _ in 0..MAX_URLS_PER_CONN {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let _ = reader.get_ref().get_ref().set_read_timeout(Some(remaining));
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let url = line.trim();
                    if is_valid_url(url) && tx.unbounded_send(url.to_owned()).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_channel::mpsc::unbounded;

    use super::*;

    #[test]
    fn forwards_only_valid_neon_urls() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let uid = current_uid().unwrap();
        assert!(is_private_dir(dir.path(), uid));

        let path = dir.path().join(SOCKET_NAME);
        let (tx, mut rx) = unbounded();
        let guard = listen_at(path.clone(), uid, tx).unwrap();
        assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);

        // Invalid-only payloads must return false instead of silently succeeding.
        assert!(!forward_to(
            &path,
            &[
                "https://example.com".into(),
                "neon://links\r\ninjected".into(),
                "neon://bad\x07bell".into(),
            ]
        ));

        assert!(forward_to(
            &path,
            &[
                "https://example.com".into(),
                "neon://links?table=1\r\ninjected".into(),
                "neon://settings".into(),
            ]
        ));
        let mut received = None;
        for _ in 0..50 {
            if let Ok(url) = rx.try_recv() {
                received = Some(url);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(received.as_deref(), Some("neon://settings"));
        assert!(rx.try_recv().is_err());

        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn recovers_from_stale_socket_and_preserves_replaced_file() {
        let dir = tempfile::tempdir().unwrap();
        let uid = current_uid().unwrap();
        let path = dir.path().join(SOCKET_NAME);
        // Bind and drop without listening to leave a stale socket file.
        let dead = UnixListener::bind(&path).unwrap();
        drop(dead);
        assert!(path.exists());

        let (tx, _rx) = unbounded();
        let guard = listen_at(path.clone(), uid, tx).unwrap();
        // If another file replaces the socket path, Guard::drop must leave it intact.
        fs::remove_file(&path).unwrap();
        fs::write(&path, "other").unwrap();
        drop(guard);
        assert_eq!(fs::read_to_string(&path).unwrap(), "other");
    }

    #[test]
    fn rejects_symlink_or_world_accessible_dir() {
        let dir = tempfile::tempdir().unwrap();
        let uid = current_uid().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_private_dir(dir.path(), uid));

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(!is_private_dir(&link, uid));
    }
}
