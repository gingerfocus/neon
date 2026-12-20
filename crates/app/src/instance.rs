//! Single-instance deep-link forwarding on Linux over a user-private Unix socket.
//!
//! When a browser invokes `neon neon://auth/callback?...` while Neon is already
//! running, the new process hands the URL to the running window and exits so the
//! in-memory PKCE sign-in can finish.

use std::{
    fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{
        fs::PermissionsExt as _,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use futures_channel::mpsc::UnboundedSender;

const SOCKET_NAME: &str = "neon.sock";
const MAX_URL_BYTES: u64 = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Removes the socket when the running instance exits.
pub struct Guard(PathBuf);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Returns the user-private socket path under `$XDG_RUNTIME_DIR`, if available.
fn socket_path() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    (dir.is_absolute() && dir.is_dir()).then(|| dir.join(SOCKET_NAME))
}

/// Sends `urls` to an already-running Neon instance. Returns `true` if accepted.
pub fn forward(urls: &[String]) -> bool {
    let Some(path) = socket_path() else {
        return false;
    };
    forward_to(&path, urls)
}

fn forward_to(path: &Path, urls: &[String]) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    for url in urls {
        if !url.starts_with("neon://") || url.contains(['\n', '\r']) {
            continue;
        }
        if writeln!(stream, "{url}").is_err() {
            return false;
        }
    }
    stream.flush().is_ok()
}

/// Listens for forwarded `neon://` links from later invocations.
pub fn listen(tx: UnboundedSender<String>) -> Option<Guard> {
    let path = socket_path()?;
    listen_at(path, tx)
}

fn listen_at(path: PathBuf, tx: UnboundedSender<String>) -> Option<Guard> {
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(&path).is_ok() {
                // Another Neon instance owns this socket.
                return None;
            }
            let _ = fs::remove_file(&path);
            UnixListener::bind(&path).ok()?
        }
        Err(_) => return None,
    };
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    let guard = Guard(path);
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
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let reader = BufReader::new(stream.take(MAX_URL_BYTES * 8));
        for line in reader.lines() {
            let Ok(line) = line else {
                break;
            };
            let url = line.trim();
            if url.len() as u64 <= MAX_URL_BYTES
                && url.starts_with("neon://")
                && tx.unbounded_send(url.to_owned()).is_err()
            {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_channel::mpsc::unbounded;

    use super::*;

    #[test]
    fn forwards_neon_urls_and_ignores_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SOCKET_NAME);
        let (tx, mut rx) = unbounded();
        let guard = listen_at(path.clone(), tx).unwrap();

        assert!(forward_to(
            &path,
            &[
                "https://example.com".into(),
                "neon://links?table=1\r\ninjected".into(),
                "neon://settings".into(),
            ]
        ));
        // Give the listener thread a moment to read the line.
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
    fn recovers_from_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SOCKET_NAME);
        // Bind and leak the file without listening.
        let dead = UnixListener::bind(&path).unwrap();
        drop(dead);
        assert!(path.exists());

        let (tx, _rx) = unbounded();
        let guard = listen_at(path.clone(), tx);
        assert!(guard.is_some());
        drop(guard);
    }
}
