//! Publishes web pages to a Kamio account.
//!
//! Every page published is public: anyone with its address can read it. All calls
//! wait for the network, so they must not run on the main thread.

mod store;

use serde_json::{Value, json};
use std::{ffi::OsString, fmt, io::Read, path::PathBuf, time::Duration};
use ureq::{
    Body,
    http::Response,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// The service pages go to.
pub const SERVER: &str = "https://kamio.ink";
/// Where the user finds a login token.
pub const ACCOUNT_PAGE: &str = "https://kamio.ink/account";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const QUICK_TIMEOUT: Duration = Duration::from_secs(30);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(300);
/// Limit for single-page replies.
const REPLY_LIMIT: u64 = 64 * 1024;
/// How much of an unexplained error body is shown.
const MESSAGE_CHARS: usize = 200;
const NOT_UNDERSTOOD: &str = "the reply was not understood";

/// A connection to one server with the session kept on this computer.
///
/// The session is shared with the `kamio` command: `$KAMIO_TOKEN`, or the file
/// `client.json`. It is read again on every call, so signing in with either one
/// works for both.
#[derive(Clone, Debug)]
pub struct Client {
    /// Such as `https://kamio.ink`, without a trailing `/`.
    server: String,
    /// `$KAMIO_TOKEN`, if it is set. It wins over the file.
    given: Option<Token>,
    /// `client.json`.
    store: PathBuf,
}

/// A secret. Its `Debug` text does not show it.
#[derive(Clone)]
struct Token(String);

/// A page that is now public.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// Such as `0123456789abcdef.html`.
    pub filename: String,
    /// Where anyone can read it.
    pub url: String,
}

#[derive(Debug)]
pub enum Error {
    /// There is no session, or the server no longer accepts it.
    SignedOut,
    /// The login token was refused.
    BadToken,
    /// The page is larger than the server takes.
    TooLarge,
    /// The account has no room left.
    QuotaFull,
    /// Too many requests; try again later.
    Busy,
    /// The server could not be reached.
    Offline(String),
    /// The session file could not be read or written.
    Store(String),
    /// Anything else the server said.
    Server { status: u16, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Client {
    /// The user's client for [`SERVER`]. `None` if the home folder is unknown.
    pub fn from_environment() -> Option<Self> {
        Self::from_values(
            std::env::var("KAMIO_TOKEN").ok(),
            std::env::var_os("XDG_STATE_HOME"),
            std::env::home_dir(),
        )
    }

    /// A client for another server and session file, as tests use.
    pub fn new(server: impl Into<String>, store: PathBuf) -> Self {
        Self {
            server: server.into().trim_end_matches('/').to_string(),
            given: None,
            store,
        }
    }

    /// Whether a session is kept. The server may still refuse it.
    pub fn signed_in(&self) -> bool {
        matches!(self.session(), Ok(Some(_)))
    }

    /// Exchanges a login token for a session and keeps only the session.
    pub fn sign_in(&self, login_token: &str) -> Result<()> {
        let login = login_token.trim();
        if login.is_empty() {
            return Err(Error::BadToken);
        }
        // Checked before the server is asked, so a damaged file is never overwritten.
        let document = store::Document::load(&self.store).map_err(|e| self.stored(e))?;

        let reply = self.post_login(login)?;
        if !reply.is_success() {
            return Err(login_failure(&reply, &[login]));
        }
        let session = session_cookie(&reply.cookies).ok_or_else(|| not_understood(reply.status))?;
        document
            .with_session(&self.server, &session.0)
            .save(&self.store)
            .map_err(|e| self.stored(e))
    }

    /// Makes a web page public. The same page always gets the same address, so
    /// publishing it twice is harmless.
    pub fn publish(&self, html: &str) -> Result<Published> {
        let session = self.signed_in_session()?;
        let response = agent(PUBLISH_TIMEOUT)
            .post(self.url("/api/v1/priv/blobs?ext=html"))
            .header("Cookie", cookie_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "text/html; charset=utf-8")
            .send(html)
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        self.published(&reply)
    }

    /// All static uploads belonging to this session, newest first.
    pub fn list(&self) -> Result<Vec<Published>> {
        let session = self.signed_in_session()?;
        let response = agent(QUICK_TIMEOUT)
            .get(self.url("/api/v1/priv/blobs"))
            .header("Cookie", cookie_header(&session))
            .call()
            .map_err(offline)?;
        let reply = Reply::limited(response, 16 * 1024 * 1024)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        let fail = || not_understood(reply.status);
        let rows: Vec<Value> = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
        rows.iter()
            .map(|row| {
                let name = row["filename"]
                    .as_str()
                    .filter(|name| valid_filename(name))
                    .ok_or_else(fail)?;
                Ok(Published {
                    filename: name.to_owned(),
                    url: self.url(&format!("/blob/{name}")),
                })
            })
            .collect()
    }

    /// Takes a page down again.
    pub fn remove(&self, page: &Published) -> Result<()> {
        if !valid_filename(&page.filename) {
            return Err(Error::Server {
                status: 0,
                message: "the page name is not valid".into(),
            });
        }
        let session = self.signed_in_session()?;
        let response = agent(QUICK_TIMEOUT)
            .delete(self.url(&format!("/api/v1/priv/blobs/{}", page.filename)))
            .header("Cookie", cookie_header(&session))
            .header("Origin", self.server.as_str())
            .call()
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        // A page that is already gone is what the caller wanted.
        if reply.is_success() || reply.status == 404 {
            Ok(())
        } else {
            Err(failure(&reply, &[session.0.as_str()]))
        }
    }

    fn from_values(
        given: Option<String>,
        xdg_state: Option<OsString>,
        home: Option<PathBuf>,
    ) -> Option<Self> {
        // The spec's state folder is used only when it is absolute.
        let state = xdg_state
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home.map(|home| home.join(".local/state")))?;
        let mut client = Self::new(SERVER, state.join("kamio").join("client.json"));
        client.given = given
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| Token(text.to_string()));
        Some(client)
    }

    /// The session to use: `$KAMIO_TOKEN` if set, else the file's. A session that
    /// cannot be sent in a header counts as none.
    fn session(&self) -> std::result::Result<Option<Token>, String> {
        if let Some(given) = &self.given {
            return Ok(Token::usable(&given.0));
        }
        let document = store::Document::load(&self.store)?;
        Ok(document.session(&self.server).and_then(Token::usable))
    }

    fn signed_in_session(&self) -> Result<Token> {
        self.session()
            .map_err(|e| self.stored(e))?
            .ok_or(Error::SignedOut)
    }

    fn stored(&self, why: String) -> Error {
        Error::Store(format!("{}: {why}", self.store.display()))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server)
    }

    fn post_login(&self, login: &str) -> Result<Reply> {
        let body = json!({ "token": login }).to_string();
        let response = agent(QUICK_TIMEOUT)
            .post(self.url("/api/v1/auth/login"))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        Reply::read(response)
    }

    /// Reads the server's reply to a publish. It must name the page and a link to it.
    fn published(&self, reply: &Reply) -> Result<Published> {
        let fail = || not_understood(reply.status);
        let value: Value = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
        let filename = value
            .get("filename")
            .and_then(Value::as_str)
            .filter(|name| name.ends_with(".html") && valid_filename(name))
            .ok_or_else(fail)?;
        let url = value
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| self.valid_url(url))
            .ok_or_else(fail)?;
        Ok(Published {
            filename: filename.to_string(),
            url: url.to_string(),
        })
    }

    /// Links are https, or start with the server when tests use a local one.
    fn valid_url(&self, url: &str) -> bool {
        (url.starts_with("https://") || url.starts_with(&self.server))
            && url.bytes().all(|byte| byte.is_ascii_graphic())
    }
}

/// The HTTP client for one call. It never follows a redirect, since that would
/// send the session somewhere else. The platform's certificates are used.
fn agent(timeout: Duration) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            // A proxy from the environment would also receive the session.
            .proxy(None)
            .tls_config(tls)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(timeout))
            .build(),
    )
}

/// A reply, with its body cut to [`REPLY_LIMIT`].
struct Reply {
    status: u16,
    cookies: Vec<String>,
    body: Vec<u8>,
}

impl Reply {
    fn read(response: Response<Body>) -> Result<Self> {
        Self::limited(response, REPLY_LIMIT)
    }

    fn limited(mut response: Response<Body>, limit: u64) -> Result<Self> {
        let status = response.status().as_u16();
        let cookies = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(str::to_string)
            .collect();
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(limit)
            .read_to_end(&mut body)
            .map_err(|e| Error::Offline(e.to_string()))?;
        Ok(Self {
            status,
            cookies,
            body,
        })
    }

    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn offline(error: ureq::Error) -> Error {
    Error::Offline(error.to_string())
}

fn not_understood(status: u16) -> Error {
    Error::Server {
        status,
        message: NOT_UNDERSTOOD.into(),
    }
}

/// The login token is refused by 400, 401 and 403; other errors are general.
fn login_failure(reply: &Reply, secrets: &[&str]) -> Error {
    match reply.status {
        400 | 401 | 403 => Error::BadToken,
        _ => failure(reply, secrets),
    }
}

fn failure(reply: &Reply, secrets: &[&str]) -> Error {
    match reply.status {
        401 => Error::SignedOut,
        413 => Error::TooLarge,
        507 => Error::QuotaFull,
        429 => Error::Busy,
        status => Error::Server {
            status,
            message: message_of(&reply.body, secrets),
        },
    }
}

/// The server's own explanation, if it gave one. Secrets are hidden first, so
/// that a cut cannot leave half of one behind.
fn message_of(body: &[u8], secrets: &[&str]) -> String {
    if let Some(message) = json_message(body) {
        return clean(&scrub(&message, secrets));
    }
    let text = scrub(&String::from_utf8_lossy(body), secrets);
    clean(&text).chars().take(MESSAGE_CHARS).collect()
}

fn json_message(body: &[u8]) -> Option<String> {
    let Value::Object(map) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    ["error", "message"]
        .iter()
        .find_map(|key| map.get(*key)?.as_str())
        .map(str::to_string)
}

fn scrub(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |text, secret| {
            text.replace(secret, "[hidden]")
        })
}

/// Control characters would break the line they are shown on.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// The session from the first `auth_token` cookie the server set that can be
/// sent back.
fn session_cookie(set_cookies: &[String]) -> Option<Token> {
    set_cookies
        .iter()
        .filter_map(|line| line.split(';').next()?.split_once('='))
        .filter(|(name, _)| name.trim() == "auth_token")
        .find_map(|(_, value)| Token::usable(value.trim()))
}

fn cookie_header(session: &Token) -> String {
    format!("auth_token={}", session.0)
}

/// Only a single path segment with a simple extension.
fn valid_filename(name: &str) -> bool {
    let Some((stem, ext)) = name.split_once('.') else {
        return false;
    };
    (1..=10).contains(&ext.len())
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Token {
    /// A session is sent in a header, so it must be printable ASCII without `;`.
    fn usable(text: &str) -> Option<Self> {
        let safe = !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic() && b != b';');
        safe.then(|| Self(text.to_string()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SignedOut => f.write_str("not signed in to Kamio"),
            Error::BadToken => f.write_str("Kamio did not accept that login token"),
            Error::TooLarge => f.write_str("this page is too large for Kamio"),
            Error::QuotaFull => f.write_str("your Kamio account is full"),
            Error::Busy => f.write_str("Kamio is busy; try again in a minute"),
            Error::Offline(why) => write!(f, "could not reach Kamio: {why}"),
            Error::Store(why) => write!(f, "could not use the saved sign-in: {why}"),
            Error::Server { status, message } if message.is_empty() => {
                write!(f, "Kamio answered with error {status}")
            }
            Error::Server { status, message } => {
                write!(f, "Kamio answered with error {status}: {message}")
            }
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        thread::{self, JoinHandle},
    };
    use tempfile::{TempDir, tempdir};

    const LOGIN: &str = "login-token-secret";
    const SESSION: &str = "session-secret-1";
    const HTML: &str = "<h1>Hello</h1>";
    const PAGE: &str = "0123456789abcdef.html";
    const PUBLISHED: &str = r#"{"filename": "0123456789abcdef.html", "url": "https://pages.test/0123456789abcdef.html"}"#;

    /// A complete HTTP reply that closes the connection.
    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn read_request(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            head.push_str(&line);
        }
        let mut body = vec![0; length];
        std::io::Read::read_exact(&mut reader, &mut body).unwrap();
        head.push_str("\r\n");
        head.push_str(&String::from_utf8_lossy(&body));
        head
    }

    /// A server on 127.0.0.1 that answers one connection per reply, in order, and
    /// returns the raw requests it got. With no replies it never accepts.
    fn serve(replies: Vec<String>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            replies
                .into_iter()
                .map(|reply| {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let request = read_request(&mut stream);
                    stream.write_all(reply.as_bytes()).unwrap();
                    request
                })
                .collect()
        });
        (url, handle)
    }

    /// A listener nothing answers. Anything that connects to it is recorded.
    fn quiet_server() -> (String, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        (
            format!("http://{}", listener.local_addr().unwrap()),
            listener,
        )
    }

    fn contacted(listener: &TcpListener) -> bool {
        listener.accept().is_ok()
    }

    fn client_for(server: &str, dir: &TempDir) -> Client {
        Client::new(server, dir.path().join("state/kamio/client.json"))
    }

    fn write_file(dir: &TempDir, text: &str) -> PathBuf {
        let path = dir.path().join("state/kamio/client.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn file_with_session(dir: &TempDir, server: &str, session: &str) -> PathBuf {
        let text = format!(r#"{{"servers": {{"{server}": "{session}"}}}}"#);
        write_file(dir, &text)
    }

    fn login_reply(cookie: &str) -> String {
        let body = format!(r#"{{"token": "{LOGIN}", "ok": true}}"#);
        reply(
            "200 OK",
            &format!("Set-Cookie: {cookie}; Path=/; HttpOnly\r\n"),
            &body,
        )
    }

    fn signed_in_client(server: &str, dir: &TempDir) -> Client {
        file_with_session(dir, server, SESSION);
        client_for(server, dir)
    }

    fn header_lines(request: &str) -> Vec<&str> {
        request.lines().collect()
    }

    /// Header names are case-insensitive, and ureq writes them lowercase.
    fn has_header(request: &str, line: &str) -> bool {
        header_lines(request)
            .iter()
            .any(|sent| sent.eq_ignore_ascii_case(line))
    }

    #[test]
    fn trailing_slash_is_removed_from_the_server() {
        let client = Client::new("http://127.0.0.1:9/", PathBuf::from("x"));
        assert_eq!(client.server, "http://127.0.0.1:9");
    }

    #[test]
    fn environment_store_prefers_an_absolute_state_folder() {
        let client = Client::from_values(None, Some("/xdg".into()), Some("/home/u".into()));
        assert_eq!(
            client.unwrap().store,
            PathBuf::from("/xdg/kamio/client.json")
        );
    }

    #[test]
    fn environment_store_uses_home_when_state_folder_is_relative() {
        let client = Client::from_values(None, Some("relative".into()), Some("/home/u".into()));
        assert_eq!(
            client.unwrap().store,
            PathBuf::from("/home/u/.local/state/kamio/client.json")
        );
    }

    #[test]
    fn environment_store_is_unknown_without_a_home_folder() {
        assert!(Client::from_values(None, None, None).is_none());
    }

    #[test]
    fn blank_environment_token_is_no_token() {
        let client = Client::from_values(Some("  \n".into()), None, Some("/h".into())).unwrap();
        assert!(client.given.is_none());
    }

    #[test]
    fn environment_token_wins_over_the_file() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("201 Created", "", PUBLISHED)]);
        file_with_session(&dir, &url, "file-session");
        let mut client = client_for(&url, &dir);
        client.given = Some(Token("env-session".into()));

        client.publish(HTML).unwrap();

        let requests = handle.join().unwrap();
        assert!(has_header(&requests[0], "Cookie: auth_token=env-session"));
    }

    #[test]
    fn sign_in_sends_the_login_token_with_origin() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply(&format!("auth_token={SESSION}"))]);

        client_for(&url, &dir).sign_in(LOGIN).unwrap();

        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with("POST /api/v1/auth/login "));
        assert!(has_header(request, &format!("Origin: {url}")));
        assert!(request.ends_with(&format!(r#"{{"token":"{LOGIN}"}}"#)));
    }

    #[test]
    fn sign_in_keeps_the_session_but_not_the_login_token() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply(&format!("auth_token={SESSION}"))]);
        let client = client_for(&url, &dir);

        client.sign_in(&format!("  {LOGIN}  ")).unwrap();
        handle.join().unwrap();

        let saved = fs::read_to_string(&client.store).unwrap();
        assert!(saved.contains(SESSION));
        assert!(!saved.contains(LOGIN));
        assert!(client.signed_in());
    }

    #[test]
    fn sign_in_keeps_other_servers_and_unknown_keys() {
        let dir = tempdir().unwrap();
        let path = write_file(
            &dir,
            r#"{"servers": {"https://other.example": "keep-me", "http://old": "old"}, "extra": {"n": 1}}"#,
        );
        let (url, handle) = serve(vec![login_reply(&format!("auth_token={SESSION}"))]);

        Client::new(&url, path.clone()).sign_in(LOGIN).unwrap();
        handle.join().unwrap();

        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["servers"]["https://other.example"], "keep-me");
        assert_eq!(saved["servers"]["http://old"], "old");
        assert_eq!(saved["servers"][url.as_str()], SESSION);
        assert_eq!(saved["extra"]["n"], 1);
    }

    #[test]
    fn saved_session_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply(&format!("auth_token={SESSION}"))]);
        let client = client_for(&url, &dir);

        client.sign_in(LOGIN).unwrap();
        handle.join().unwrap();

        let mode = fs::metadata(&client.store).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn login_refusals_mean_a_bad_token() {
        for status in ["400 Bad Request", "401 Unauthorized", "403 Forbidden"] {
            let dir = tempdir().unwrap();
            let (url, handle) = serve(vec![reply(status, "", r#"{"error": "no"}"#)]);
            let result = client_for(&url, &dir).sign_in(LOGIN);
            handle.join().unwrap();
            assert!(
                matches!(result, Err(Error::BadToken)),
                "{status}: {result:?}"
            );
        }
    }

    #[test]
    fn blank_login_token_is_refused_without_a_request() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![]);
        let result = client_for(&url, &dir).sign_in("   ");
        assert!(matches!(result, Err(Error::BadToken)));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn login_without_a_usable_cookie_is_not_understood() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply("auth_token=")]);
        let result = client_for(&url, &dir).sign_in(LOGIN);
        handle.join().unwrap();
        assert!(matches!(
            result,
            Err(Error::Server { status: 200, ref message }) if message == NOT_UNDERSTOOD
        ));
        assert!(!client_for(&url, &dir).signed_in());
    }

    #[test]
    fn publish_sends_cookie_origin_and_the_page() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("201 Created", "", PUBLISHED)]);
        let client = signed_in_client(&url, &dir);

        let page = client.publish(HTML).unwrap();

        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with("POST /api/v1/priv/blobs?ext=html "));
        assert!(has_header(
            request,
            &format!("Cookie: auth_token={SESSION}")
        ));
        assert!(has_header(request, &format!("Origin: {url}")));
        assert!(has_header(
            request,
            "Content-Type: text/html; charset=utf-8"
        ));
        assert!(request.ends_with(HTML));
        assert_eq!(page.filename, PAGE);
        assert_eq!(page.url, "https://pages.test/0123456789abcdef.html");
    }

    #[test]
    fn publish_accepts_a_page_already_there() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("200 OK", "", PUBLISHED)]);
        let page = signed_in_client(&url, &dir).publish(HTML).unwrap();
        handle.join().unwrap();
        assert_eq!(page.filename, PAGE);
    }

    #[test]
    fn publish_maps_each_refusal_to_its_own_error() {
        let cases = [
            ("401 Unauthorized", "Err(SignedOut)"),
            ("413 Payload Too Large", "Err(TooLarge)"),
            ("507 Insufficient Storage", "Err(QuotaFull)"),
            ("429 Too Many Requests", "Err(Busy)"),
        ];
        for (status, expected) in cases {
            let dir = tempdir().unwrap();
            let (url, handle) = serve(vec![reply(status, "", "")]);
            let result = signed_in_client(&url, &dir).publish(HTML);
            handle.join().unwrap();
            assert_eq!(format!("{result:?}"), expected, "{status}");
        }
    }

    #[test]
    fn server_errors_carry_the_json_message() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply(
            "500 Internal Server Error",
            "",
            r#"{"error": "boom"}"#,
        )]);
        let result = signed_in_client(&url, &dir).publish(HTML);
        handle.join().unwrap();
        assert!(matches!(
            result,
            Err(Error::Server { status: 500, ref message }) if message == "boom"
        ));
    }

    #[test]
    fn server_errors_without_json_carry_the_first_200_characters() {
        let dir = tempdir().unwrap();
        let body = format!("line one\nline two{}", "x".repeat(300));
        let (url, handle) = serve(vec![reply("502 Bad Gateway", "", &body)]);
        let result = signed_in_client(&url, &dir).publish(HTML);
        handle.join().unwrap();
        let Err(Error::Server { status, message }) = result else {
            panic!("expected a server error");
        };
        assert_eq!(status, 502);
        assert_eq!(message.chars().count(), 200);
        assert!(message.starts_with("line one line two"));
        assert!(!message.chars().any(char::is_control));
    }

    #[test]
    fn redirects_are_not_followed_and_no_credentials_are_sent_on() {
        let dir = tempdir().unwrap();
        let (elsewhere, watch) = quiet_server();
        let location = format!("Location: {elsewhere}/steal\r\n");
        let (url, handle) = serve(vec![reply("302 Found", &location, "")]);

        let result = signed_in_client(&url, &dir).publish(HTML);
        handle.join().unwrap();

        assert!(matches!(result, Err(Error::Server { status: 302, .. })));
        assert!(!contacted(&watch));
    }

    #[test]
    fn unreachable_server_is_offline() {
        let dir = tempdir().unwrap();
        let (url, listener) = quiet_server();
        drop(listener);
        let result = signed_in_client(&url, &dir).publish(HTML);
        assert!(matches!(result, Err(Error::Offline(_))));
    }

    #[test]
    fn publish_reply_with_a_bad_page_name_is_not_understood() {
        for body in [
            r#"{"filename": "../x.html", "url": "https://pages.test/x.html"}"#,
            r#"{"filename": "a.b.html", "url": "https://pages.test/a.b.html"}"#,
            r#"{"filename": "page.txt", "url": "https://pages.test/page.txt"}"#,
            r#"{"filename": "0123.html", "url": "https://pages.test/a b"}"#,
            r#"{"filename": "0123.html", "url": "http://pages.test/0123.html"}"#,
            "not json",
        ] {
            let dir = tempdir().unwrap();
            let (url, handle) = serve(vec![reply("201 Created", "", body)]);
            let result = signed_in_client(&url, &dir).publish(HTML);
            handle.join().unwrap();
            assert!(
                matches!(result, Err(Error::Server { status: 201, ref message }) if message == NOT_UNDERSTOOD),
                "{body} gave {result:?}"
            );
        }
    }

    #[test]
    fn lists_and_removes_non_html_blobs() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![
            reply(
                "200 OK",
                "",
                r#"[{"filename":"abc.svg"},{"filename":"def.html"}]"#,
            ),
            reply("204 No Content", "", ""),
        ]);
        file_with_session(&dir, &url, "test-session");
        let client = client_for(&url, &dir);
        let blobs = client.list().unwrap();
        assert_eq!(blobs.len(), 2);
        assert_eq!(blobs[0].url, format!("{url}/blob/abc.svg"));
        client.remove(&blobs[0]).unwrap();
        let requests = handle.join().unwrap();
        assert!(requests[0].starts_with("GET /api/v1/priv/blobs "));
        assert!(requests[0].contains("test-session"));
        assert!(requests[1].starts_with("DELETE /api/v1/priv/blobs/abc.svg "));
    }

    #[test]
    fn remove_sends_the_page_name_and_cookie() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("204 No Content", "", "")]);
        let page = Published {
            filename: PAGE.into(),
            url: "https://pages.test/x".into(),
        };

        signed_in_client(&url, &dir).remove(&page).unwrap();

        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with(&format!("DELETE /api/v1/priv/blobs/{PAGE} ")));
        assert!(has_header(
            request,
            &format!("Cookie: auth_token={SESSION}")
        ));
        assert!(has_header(request, &format!("Origin: {url}")));
    }

    #[test]
    fn remove_treats_a_missing_page_as_gone() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("404 Not Found", "", "")]);
        let page = Published {
            filename: PAGE.into(),
            url: "https://pages.test/x".into(),
        };
        let result = signed_in_client(&url, &dir).remove(&page);
        handle.join().unwrap();
        assert!(result.is_ok());
    }

    #[test]
    fn remove_refuses_a_bad_page_name_without_a_request() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![]);
        let page = Published {
            filename: "../../admin.html".into(),
            url: "https://pages.test/x".into(),
        };
        let result = signed_in_client(&url, &dir).remove(&page);
        assert!(matches!(result, Err(Error::Server { .. })));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn missing_session_means_signed_out_without_a_request() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![]);
        let client = client_for(&url, &dir);
        assert!(!client.signed_in());
        assert!(matches!(client.publish(HTML), Err(Error::SignedOut)));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn session_with_unsafe_characters_counts_as_no_session() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![]);
        file_with_session(&dir, &url, "bad;session");
        let client = client_for(&url, &dir);
        assert!(!client.signed_in());
        assert!(matches!(client.publish(HTML), Err(Error::SignedOut)));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn damaged_file_blocks_sign_in_before_any_request() {
        let dir = tempdir().unwrap();
        let path = write_file(&dir, "{ not json");
        let (url, handle) = serve(vec![]);
        let client = Client::new(&url, path.clone());

        let result = client.sign_in(LOGIN);

        assert!(matches!(result, Err(Error::Store(_))));
        assert!(handle.join().unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn damaged_file_is_no_session_and_fails_calls_as_store() {
        let dir = tempdir().unwrap();
        write_file(&dir, "{ not json");
        let (url, handle) = serve(vec![]);
        let client = client_for(&url, &dir);
        assert!(!client.signed_in());
        assert!(matches!(client.publish(HTML), Err(Error::Store(_))));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn secrets_never_appear_in_errors_or_debug_text() {
        let dir = tempdir().unwrap();
        let echo = format!(r#"{{"error": "session {SESSION} refused"}}"#);
        let (url, handle) = serve(vec![reply("500 Internal Server Error", "", &echo)]);
        let client = signed_in_client(&url, &dir);

        let err = client.publish(HTML).unwrap_err();
        handle.join().unwrap();

        let display = err.to_string();
        let debug = format!("{err:?}");
        assert!(!display.contains(SESSION) && !debug.contains(SESSION));
        assert!(display.contains("[hidden]"));

        let environment = Client::from_values(Some(SESSION.into()), None, Some("/h".into()));
        assert!(!format!("{:?}", environment.unwrap()).contains(SESSION));
    }

    #[test]
    fn login_token_is_hidden_when_the_server_echoes_it_in_an_error() {
        let dir = tempdir().unwrap();
        let echo = format!("refused {LOGIN}");
        let (url, handle) = serve(vec![reply("500 Internal Server Error", "", &echo)]);
        let result = client_for(&url, &dir).sign_in(LOGIN);
        handle.join().unwrap();
        let text = format!("{}", result.unwrap_err());
        assert!(!text.contains(LOGIN));
    }

    #[test]
    fn token_debug_text_does_not_show_the_token() {
        assert_eq!(format!("{:?}", Token(SESSION.into())), "Token(…)");
    }
}
