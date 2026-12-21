//! Talks to a Kamio account: auth, published pages, and Links bookmarks.
//!
//! Every page published is public: anyone with its address can read it. A private file
//! is not a page: see [`Client::put_private`]. All calls wait for the network, so they
//! must not run on the main thread.

pub mod factory;
mod links;
mod private;
mod store;

pub use links::{LinkRow, Table};
pub use private::{Audience, LinksFile};
pub use store::{SessionMeta, User};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{ffi::OsString, fmt, io::Read, path::PathBuf, time::Duration};
use ureq::{
    Body,
    http::{Method, Request, Response},
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// The default service pages go to.
pub const SERVER: &str = "https://kamio.ink";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const QUICK_TIMEOUT: Duration = Duration::from_secs(30);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(300);
const REPLY_LIMIT: u64 = 64 * 1024;
const LIST_LIMIT: u64 = 16 * 1024 * 1024;
const MESSAGE_CHARS: usize = 200;
const NOT_UNDERSTOOD: &str = "the reply was not understood";

/// A connection to one Kamio server with the session kept on this computer.
///
/// The session is shared with the `kamio` command via `client.json`, or
/// `$KAMIO_TOKEN` for the default server. It is re-read on every call.
#[derive(Clone, Debug)]
pub struct Client {
    server: String,
    /// `$KAMIO_TOKEN`, set only for [`SERVER`]. It wins over the file.
    given: Option<Token>,
    store: PathBuf,
}

#[derive(Clone)]
struct Token(String);

/// A pending PKCE browser sign-in request. Keep `verifier` in memory only.
#[derive(Clone)]
pub struct ConnectRequest {
    pub url: String,
    pub state: String,
    pub verifier: String,
}

impl fmt::Debug for ConnectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectRequest")
            .field("url", &self.url)
            .field("state", &self.state)
            .field("verifier", &"…")
            .finish()
    }
}

/// A page that is now public.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub filename: String,
    pub url: String,
}

#[derive(Debug)]
pub enum Error {
    SignedOut,
    BadToken,
    Invalid(&'static str),
    NotFound(String),
    Conflict(String),
    TooLarge,
    QuotaFull,
    Busy,
    Offline(String),
    Store(String),
    Server { status: u16, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
struct AuthReply {
    session_token: String,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    user: Option<User>,
}

/// Validates and normalizes a Kamio server origin (no trailing `/`).
/// Allows `https://` hosts and loopback `http://127.0.0.1` / `http://localhost`.
pub fn normalize_server(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let ok = !trimmed.is_empty()
        && trimmed.bytes().all(|b| b.is_ascii_graphic())
        && (trimmed.starts_with("https://") || is_loopback_http(trimmed))
        && trimmed.split_once("://").is_some_and(|(_, rest)| {
            !rest.is_empty() && !rest.contains('/') && !rest.contains('?') && !rest.contains('#')
        });
    ok.then(|| trimmed.to_string()).ok_or(Error::Invalid(
        "server address must be https:// or http://localhost",
    ))
}

/// Returns true iff `url` shares the exact scheme+authority of `origin`.
pub fn same_origin(url: &str, origin: &str) -> bool {
    let origin = origin.trim_end_matches('/');
    url == origin
        || url.strip_prefix(origin).is_some_and(|rest| {
            rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
        })
}

fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    rest == "127.0.0.1"
        || rest.starts_with("127.0.0.1:")
        || rest == "localhost"
        || rest.starts_with("localhost:")
}

impl Client {
    /// A client for `server` (or [`SERVER`] if `None`).
    /// `$KAMIO_TOKEN` is honored only for [`SERVER`].
    pub fn for_server(server: Option<&str>) -> Option<Self> {
        let normalized = match server {
            Some(raw) => normalize_server(raw).ok()?,
            None => SERVER.to_string(),
        };
        let given = (normalized == SERVER)
            .then(|| std::env::var("KAMIO_TOKEN").ok())
            .flatten();
        Self::from_values(
            &normalized,
            given,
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

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn account_page(&self) -> String {
        self.url("/account")
    }

    pub fn signed_in(&self) -> bool {
        matches!(self.session(), Ok(Some(_)))
    }

    pub fn session_token(&self) -> Result<Option<String>> {
        Ok(self.session().map_err(|e| self.stored(e))?.map(|t| t.0))
    }

    pub fn session_meta(&self) -> Option<SessionMeta> {
        store::Document::load(&self.store).ok()?.meta(&self.server)
    }

    /// Exchanges a login token for a session and keeps only the session + metadata.
    pub fn sign_in(&self, login_token: &str) -> Result<SessionMeta> {
        let login = login_token.trim();
        if login.is_empty() {
            return Err(Error::BadToken);
        }
        // Check before the network call so a damaged file is never overwritten.
        store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        let body = json!({ "token": login }).to_string();
        let reply = self.send_raw(
            "POST",
            "/api/v1/auth/login",
            None,
            Some(("application/json", &body)),
            QUICK_TIMEOUT,
            REPLY_LIMIT,
        )?;
        if !reply.is_success() {
            return Err(login_failure(&reply, &[login]));
        }
        self.save_auth_reply(&reply)
    }

    /// Prepares a PKCE browser sign-in request redirecting to `neon://auth/callback`.
    pub fn connect_request(&self) -> Result<ConnectRequest> {
        let mut verifier_bytes = [0u8; 32];
        let mut state_bytes = [0u8; 24];
        getrandom::fill(&mut verifier_bytes).map_err(|_| Error::Invalid("random source failed"))?;
        getrandom::fill(&mut state_bytes).map_err(|_| Error::Invalid("random source failed"))?;
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let url = format!(
            "{}/api/v1/auth/connect?challenge={}&state={}",
            self.server,
            encode_query(&challenge),
            encode_query(&state),
        );
        Ok(ConnectRequest {
            url,
            state,
            verifier,
        })
    }

    /// Exchanges a single-use PKCE `code` + `verifier` for a Kamio session.
    pub fn connect_exchange(&self, code: &str, verifier: &str) -> Result<SessionMeta> {
        let (code, verifier) = (code.trim(), verifier.trim());
        if code.is_empty() || verifier.is_empty() {
            return Err(Error::BadToken);
        }
        store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        let body = json!({ "code": code, "verifier": verifier }).to_string();
        let reply = self.send_raw(
            "POST",
            "/api/v1/auth/connect/exchange",
            None,
            Some(("application/json", &body)),
            QUICK_TIMEOUT,
            REPLY_LIMIT,
        )?;
        if !reply.is_success() {
            return Err(login_failure(&reply, &[code, verifier]));
        }
        self.save_auth_reply(&reply)
    }

    /// Reads the authenticated account state from Kamio without mutating `client.json`.
    pub fn whoami(&self) -> Result<User> {
        let reply = self.authed(
            "GET",
            "/api/v1/priv/whoami",
            None,
            QUICK_TIMEOUT,
            REPLY_LIMIT,
        )?;
        serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))
    }

    /// Revokes the session on Kamio (best effort) and removes it locally.
    pub fn sign_out(&self) -> Result<()> {
        if let Ok(Some(session)) = self.session() {
            let _ = self.send_raw(
                "POST",
                "/api/v1/auth/logout",
                Some(&session),
                None,
                QUICK_TIMEOUT,
                REPLY_LIMIT,
            );
        }
        let document = store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        document
            .without_session(&self.server)
            .save(&self.store)
            .map_err(|e| self.stored(e))
    }

    /// Makes a web page public. The same page always gets the same address.
    pub fn publish(&self, html: &str) -> Result<Published> {
        let reply = self.authed(
            "POST",
            "/api/v1/priv/blobs?ext=html",
            Some(("text/html; charset=utf-8", html)),
            PUBLISH_TIMEOUT,
            REPLY_LIMIT,
        )?;
        self.published(&reply)
    }

    /// All static uploads belonging to this session, newest first.
    pub fn list(&self) -> Result<Vec<Published>> {
        let reply = self.authed("GET", "/api/v1/priv/blobs", None, QUICK_TIMEOUT, LIST_LIMIT)?;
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

    /// Takes a page down again. Refuses if `page.url` belongs to another server.
    pub fn remove(&self, page: &Published) -> Result<()> {
        if !valid_filename(&page.filename) {
            return Err(Error::Invalid("the page name is not valid"));
        }
        if !page.url.is_empty() && !same_origin(&page.url, &self.server) {
            return Err(Error::Invalid(
                "this page belongs to a different Kamio server",
            ));
        }
        let path = format!("/api/v1/priv/blobs/{}", page.filename);
        match self.authed("DELETE", &path, None, QUICK_TIMEOUT, REPLY_LIMIT) {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn save_auth_reply(&self, reply: &Reply) -> Result<SessionMeta> {
        let auth: AuthReply =
            serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))?;
        let session =
            Token::usable(&auth.session_token).ok_or_else(|| not_understood(reply.status))?;
        let meta = SessionMeta {
            expires_at: auth.expires_at,
            user: auth.user,
        };
        // Reload immediately before saving to avoid clobbering concurrent CLI writes.
        let document = store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        document
            .with_session(&self.server, &session.0, &meta)
            .save(&self.store)
            .map_err(|e| self.stored(e))?;
        Ok(meta)
    }

    pub(crate) fn authed_json(&self, method: &str, path: &str, body: &str) -> Result<Reply> {
        self.authed(
            method,
            path,
            Some(("application/json", body)),
            QUICK_TIMEOUT,
            LIST_LIMIT,
        )
    }

    pub(crate) fn authed(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &str)>,
        timeout: Duration,
        limit: u64,
    ) -> Result<Reply> {
        let body = body.map(|(kind, text)| (kind, text.as_bytes()));
        self.authed_bytes(method, path, body, timeout, limit)
    }

    pub(crate) fn authed_bytes(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
        limit: u64,
    ) -> Result<Reply> {
        let session = self.signed_in_session()?;
        let reply = self.send_bytes(method, path, Some(&session), body, timeout, limit)?;
        if reply.is_success() {
            Ok(reply)
        } else {
            Err(failure(&reply, &[session.0.as_str()]))
        }
    }

    fn send_raw(
        &self,
        method: &str,
        path: &str,
        session: Option<&Token>,
        body: Option<(&str, &str)>,
        timeout: Duration,
        limit: u64,
    ) -> Result<Reply> {
        let body = body.map(|(kind, text)| (kind, text.as_bytes()));
        self.send_bytes(method, path, session, body, timeout, limit)
    }

    fn send_bytes(
        &self,
        method: &str,
        path: &str,
        session: Option<&Token>,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
        limit: u64,
    ) -> Result<Reply> {
        let parsed_method: Method = method.parse().map_err(|_| Error::Invalid("bad method"))?;
        let mut builder = Request::builder().method(parsed_method).uri(self.url(path));
        if let Some(session) = session {
            builder = builder.header("Authorization", format!("Bearer {}", session.0));
        }
        let payload = match body {
            Some((content_type, text)) => {
                builder = builder.header("Content-Type", content_type);
                text.to_vec()
            }
            None => Vec::new(),
        };
        let req = builder
            .body(payload)
            .map_err(|e| Error::Offline(e.to_string()))?;
        let response = agent(timeout).run(req).map_err(offline)?;
        Reply::limited(response, limit)
    }

    fn from_values(
        server: &str,
        given: Option<String>,
        xdg_state: Option<OsString>,
        home: Option<PathBuf>,
    ) -> Option<Self> {
        let state = xdg_state
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home.map(|home| home.join(".local/state")))?;
        let mut client = Self::new(server, state.join("kamio").join("client.json"));
        client.given = given
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| Token(text.to_string()));
        Some(client)
    }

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

    fn valid_url(&self, url: &str) -> bool {
        (url.starts_with("https://") || url.starts_with(&self.server))
            && url.bytes().all(|byte| byte.is_ascii_graphic())
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .tls_config(tls)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(timeout))
            .build(),
    )
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    fn limited(mut response: Response<Body>, limit: u64) -> Result<Self> {
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(limit)
            .read_to_end(&mut body)
            .map_err(|e| Error::Offline(e.to_string()))?;
        Ok(Self { status, body })
    }

    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn encode_query(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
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

fn login_failure(reply: &Reply, secrets: &[&str]) -> Error {
    match reply.status {
        400 | 401 | 403 => Error::BadToken,
        _ => failure(reply, secrets),
    }
}

fn failure(reply: &Reply, secrets: &[&str]) -> Error {
    let message = message_of(&reply.body, secrets);
    match reply.status {
        401 => Error::SignedOut,
        404 => Error::NotFound(message),
        409 => Error::Conflict(message),
        413 => Error::TooLarge,
        507 => Error::QuotaFull,
        429 => Error::Busy,
        status => Error::Server { status, message },
    }
}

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

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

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
            Error::Invalid(msg) => f.write_str(msg),
            Error::NotFound(msg) if msg.is_empty() => f.write_str("not found on Kamio"),
            Error::NotFound(msg) => write!(f, "not found on Kamio: {msg}"),
            Error::Conflict(msg) if msg.is_empty() => {
                f.write_str("it changed on Kamio; refresh and try again")
            }
            Error::Conflict(msg) => write!(f, "conflict on Kamio: {msg}"),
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
        write_file(
            dir,
            &format!(r#"{{"servers": {{"{server}": "{session}"}}}}"#),
        )
    }

    fn login_reply(session: &str) -> String {
        reply(
            "200 OK",
            "",
            &format!(
                r#"{{"session_token":"{session}","expires_at":1768794000,"user":{{"id":"u1","name":"Ada","email":"ada@example.com","admin":false,"paid":true}}}}"#
            ),
        )
    }

    fn signed_in_client(server: &str, dir: &TempDir) -> Client {
        file_with_session(dir, server, SESSION);
        client_for(server, dir)
    }

    fn has_header(request: &str, line: &str) -> bool {
        request.lines().any(|sent| sent.eq_ignore_ascii_case(line))
    }

    #[test]
    fn trailing_slash_is_removed_from_the_server() {
        assert_eq!(
            Client::new("http://127.0.0.1:9/", PathBuf::from("x")).server,
            "http://127.0.0.1:9"
        );
    }

    #[test]
    fn normalize_server_and_same_origin() {
        assert_eq!(
            normalize_server(" https://kamio.ink/ ").unwrap(),
            "https://kamio.ink"
        );
        assert_eq!(
            normalize_server("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_server("http://localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        for bad in [
            "http://[::1]:8080",
            "http://example.com",
            "https://kamio.ink/api",
            "javascript:alert(1)",
        ] {
            assert!(normalize_server(bad).is_err(), "{bad}");
        }
        assert!(same_origin("https://kamio.ink/links", "https://kamio.ink"));
        assert!(!same_origin(
            "https://kamio.ink.evil/x",
            "https://kamio.ink"
        ));
    }

    #[test]
    fn environment_store_prefers_an_absolute_state_folder() {
        let client = Client::from_values(SERVER, None, Some("/xdg".into()), Some("/home/u".into()));
        assert_eq!(
            client.unwrap().store,
            PathBuf::from("/xdg/kamio/client.json")
        );
    }

    #[test]
    fn environment_store_uses_home_when_state_folder_is_relative() {
        let client = Client::from_values(
            SERVER,
            None,
            Some("relative".into()),
            Some("/home/u".into()),
        );
        assert_eq!(
            client.unwrap().store,
            PathBuf::from("/home/u/.local/state/kamio/client.json")
        );
    }

    #[test]
    fn environment_store_is_unknown_without_a_home_folder() {
        assert!(Client::from_values(SERVER, None, None, None).is_none());
    }

    #[test]
    fn blank_environment_token_is_no_token() {
        let client =
            Client::from_values(SERVER, Some("  \n".into()), None, Some("/h".into())).unwrap();
        assert!(client.given.is_none());
    }

    #[test]
    fn environment_token_wins_over_the_file_and_sends_bearer() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("201 Created", "", PUBLISHED)]);
        file_with_session(&dir, &url, "file-session");
        let mut client = client_for(&url, &dir);
        client.given = Some(Token("env-session".into()));
        client.publish(HTML).unwrap();
        let requests = handle.join().unwrap();
        assert!(has_header(
            &requests[0],
            "Authorization: Bearer env-session"
        ));
    }

    #[test]
    fn sign_in_sends_the_login_token_and_saves_meta() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply(SESSION)]);
        let client = client_for(&url, &dir);
        let meta = client.sign_in(&format!("  {LOGIN}  ")).unwrap();
        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with("POST /api/v1/auth/login "));
        assert!(request.ends_with(&format!(r#"{{"token":"{LOGIN}"}}"#)));
        let saved = fs::read_to_string(&client.store).unwrap();
        assert!(saved.contains(SESSION) && !saved.contains(LOGIN));
        assert_eq!(meta.expires_at, Some(1_768_794_000));
        assert_eq!(meta.user.unwrap().email.as_deref(), Some("ada@example.com"));
        assert!(client.signed_in());
    }

    #[test]
    fn sign_in_keeps_other_servers_and_unknown_keys() {
        let dir = tempdir().unwrap();
        let path = write_file(
            &dir,
            r#"{"servers": {"https://other.example": "keep-me", "http://old": "old"}, "extra": {"n": 1}}"#,
        );
        let (url, handle) = serve(vec![login_reply(SESSION)]);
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
        let (url, handle) = serve(vec![login_reply(SESSION)]);
        let client = client_for(&url, &dir);
        client.sign_in(LOGIN).unwrap();
        handle.join().unwrap();
        assert_eq!(
            fs::metadata(&client.store).unwrap().permissions().mode() & 0o777,
            0o600
        );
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
        assert!(matches!(
            client_for(&url, &dir).sign_in("   "),
            Err(Error::BadToken)
        ));
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn login_without_json_session_token_is_not_understood() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("200 OK", "Set-Cookie: auth_token=s\r\n", "{}")]);
        let result = client_for(&url, &dir).sign_in(LOGIN);
        handle.join().unwrap();
        assert!(
            matches!(result, Err(Error::Server { status: 200, ref message }) if message == NOT_UNDERSTOOD)
        );
        assert!(!client_for(&url, &dir).signed_in());
    }

    #[test]
    fn pkce_connect_request_and_exchange() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![login_reply("pkce-sess")]);
        let client = client_for(&url, &dir);
        let req = client.connect_request().unwrap();
        assert!(
            req.url
                .starts_with(&format!("{url}/api/v1/auth/connect?challenge="))
        );
        assert!(req.url.contains("&state="));
        assert!(!req.url.contains("redirect="));
        assert_eq!(req.verifier.len(), 43);
        let meta = client.connect_exchange("code-123", &req.verifier).unwrap();
        let sent = &handle.join().unwrap()[0];
        assert!(sent.starts_with("POST /api/v1/auth/connect/exchange "));
        assert!(sent.contains(&req.verifier));
        assert_eq!(meta.expires_at, Some(1_768_794_000));
        assert_eq!(
            client.session_token().unwrap().as_deref(),
            Some("pkce-sess")
        );
    }

    #[test]
    fn whoami_is_read_only_and_sign_out_clears_session() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![
            login_reply(SESSION),
            reply("200 OK", "", r#"{"id":"u1","admin":false,"paid":true}"#),
            reply("200 OK", "", ""),
        ]);
        let client = client_for(&url, &dir);
        client.sign_in(LOGIN).unwrap();
        let user = client.whoami().unwrap();
        assert_eq!(user.id, "u1");
        assert!(user.paid);
        // Cached name/email from sign_in must NOT be erased by whoami.
        assert_eq!(
            client
                .session_meta()
                .unwrap()
                .user
                .unwrap()
                .email
                .as_deref(),
            Some("ada@example.com")
        );
        client.sign_out().unwrap();
        assert!(!client.signed_in());
        let reqs = handle.join().unwrap();
        assert!(reqs[1].starts_with("GET /api/v1/priv/whoami "));
        assert!(reqs[2].starts_with("POST /api/v1/auth/logout "));
    }

    #[test]
    fn publish_sends_bearer_and_the_page() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("201 Created", "", PUBLISHED)]);
        let page = signed_in_client(&url, &dir).publish(HTML).unwrap();
        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with("POST /api/v1/priv/blobs?ext=html "));
        assert!(has_header(
            request,
            &format!("Authorization: Bearer {SESSION}")
        ));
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
        for (status, expected) in [
            ("401 Unauthorized", "Err(SignedOut)"),
            ("413 Payload Too Large", "Err(TooLarge)"),
            ("507 Insufficient Storage", "Err(QuotaFull)"),
            ("429 Too Many Requests", "Err(Busy)"),
        ] {
            let dir = tempdir().unwrap();
            let (url, handle) = serve(vec![reply(status, "", "")]);
            let result = signed_in_client(&url, &dir).publish(HTML);
            handle.join().unwrap();
            assert_eq!(format!("{result:?}"), expected, "{status}");
        }
    }

    #[test]
    fn server_errors_carry_json_message_or_first_200_chars() {
        let dir = tempdir().unwrap();
        let long = "x".repeat(250);
        let (url, handle) = serve(vec![
            reply("500 Internal Server Error", "", r#"{"error": "boom"}"#),
            reply("502 Bad Gateway", "", &long),
        ]);
        let client = signed_in_client(&url, &dir);
        assert!(
            matches!(client.publish(HTML), Err(Error::Server { status: 500, ref message }) if message == "boom")
        );
        assert!(
            matches!(client.publish(HTML), Err(Error::Server { status: 502, ref message }) if message.len() == MESSAGE_CHARS)
        );
        handle.join().unwrap();
    }

    #[test]
    fn redirects_are_not_followed_and_no_credentials_are_sent_on() {
        let dir = tempdir().unwrap();
        let (target, target_listener) = quiet_server();
        let (url, handle) = serve(vec![reply(
            "307 Temporary Redirect",
            &format!("Location: {target}\r\n"),
            "",
        )]);
        let result = signed_in_client(&url, &dir).publish(HTML);
        handle.join().unwrap();
        assert!(matches!(result, Err(Error::Server { status: 307, .. })));
        assert!(!contacted(&target_listener));
    }

    #[test]
    fn unreachable_server_is_offline() {
        let dir = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(matches!(
            signed_in_client(&url, &dir).publish(HTML),
            Err(Error::Offline(_))
        ));
    }

    #[test]
    fn publish_reply_with_a_bad_page_name_is_not_understood() {
        let dir = tempdir().unwrap();
        let bad = r#"{"filename": "../evil.html", "url": "https://pages.test/x.html"}"#;
        let (url, handle) = serve(vec![reply("201 Created", "", bad)]);
        let result = signed_in_client(&url, &dir).publish(HTML);
        handle.join().unwrap();
        assert!(
            matches!(result, Err(Error::Server { status: 201, ref message }) if message == NOT_UNDERSTOOD)
        );
    }

    #[test]
    fn lists_and_removes_blobs_and_handles_missing_and_cross_origin() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![
            reply("200 OK", "", r#"[{"filename":"a.pdf"}]"#),
            reply("204 No Content", "", ""),
            reply("404 Not Found", "", ""),
        ]);
        let client = signed_in_client(&url, &dir);
        let listed = client.list().unwrap();
        assert_eq!(listed[0].filename, "a.pdf");
        client.remove(&listed[0]).unwrap();
        client
            .remove(&Published {
                filename: "b.html".into(),
                url: format!("{url}/blob/b.html"),
            })
            .unwrap();
        let other = Published {
            filename: "c.html".into(),
            url: "https://other.example/blob/c.html".into(),
        };
        assert!(matches!(client.remove(&other), Err(Error::Invalid(_))));
        assert!(matches!(
            client.remove(&Published {
                filename: "../bad".into(),
                url: String::new()
            }),
            Err(Error::Invalid(_))
        ));
        let reqs = handle.join().unwrap();
        assert!(reqs[1].starts_with("DELETE /api/v1/priv/blobs/a.pdf "));
        assert!(has_header(
            &reqs[1],
            &format!("Authorization: Bearer {SESSION}")
        ));
    }

    #[test]
    fn private_files_are_uploaded_listed_and_deleted_through_links() {
        let dir = tempdir().unwrap();
        let file = r#"{"id":"file:a-1","name":"A b.md","size":1,"content_type":"text/plain","share":null,"public_path":null}"#;
        let (url, handle) = serve(vec![
            reply("200 OK", "", file),
            reply(
                "200 OK",
                "",
                r#"[{"id":"file:a","name":"a","share":null},
                    {"id":"file:b","name":"b","share":"x","public_path":"/blob/b"},
                    {"id":"file:c","name":"c","share":null,"visibility":"private"},
                    {"id":"file:d","name":"d","share":null,"visibility":"organization"},
                    {"id":"file:e","name":"e","share":null,"visibility":"friends"}]"#,
            ),
            reply("204 No Content", "", ""),
            reply("404 Not Found", "", ""),
            reply("409 Conflict", "", r#"{"error":"linked"}"#),
        ]);
        let client = signed_in_client(&url, &dir);
        let file = client.put_private("A b.md", "text").unwrap();
        assert_eq!(file.id, "file:a-1");
        let audiences: Vec<_> = client
            .links_files()
            .unwrap()
            .iter()
            .map(LinksFile::audience)
            .collect();
        assert_eq!(
            audiences,
            [
                Audience::Owner,
                Audience::Public,
                Audience::Owner,
                Audience::Organization,
                Audience::Unknown
            ]
        );
        client.remove_private(&file.id).unwrap();
        client.remove_private(&file.id).unwrap();
        assert!(matches!(
            client.remove_private(&file.id),
            Err(Error::Conflict(_))
        ));
        assert!(client.remove_private("file:../blobs").is_err());
        let reqs = handle.join().unwrap();
        assert!(reqs[0].starts_with("PUT /api/v1/priv/links/blobs?name=A%20b%2Emd "));
        assert!(has_header(
            &reqs[0],
            &format!("Authorization: Bearer {SESSION}")
        ));
        assert!(reqs[0].ends_with("\r\n\r\ntext"));
        assert!(reqs[2].starts_with("DELETE /api/v1/priv/links/blobs/file%3Aa-1 "));
    }

    #[test]
    fn an_upload_that_is_not_private_is_deleted_and_refused() {
        let dir = tempdir().unwrap();
        let shared = r#"{"id":"file:a","name":"a","share":"x","public_path":"/blob/a"}"#;
        let (url, handle) = serve(vec![
            reply("200 OK", "", shared),
            reply("204 No Content", "", ""),
            reply("200 OK", "", shared),
            reply("500 Internal Server Error", "", ""),
        ]);
        let client = signed_in_client(&url, &dir);
        let refused = client.put_private("a", "text").unwrap_err().to_string();
        assert!(refused.contains("Neon deleted it"), "{refused}");
        let left = client.put_private("a", "text").unwrap_err().to_string();
        assert!(
            left.contains("file:a is not private, and deleting it failed"),
            "{left}"
        );
        let reqs = handle.join().unwrap();
        assert!(reqs[1].starts_with("DELETE /api/v1/priv/links/blobs/file%3Aa "));
    }

    #[test]
    fn missing_or_unsafe_session_means_signed_out_without_a_request() {
        let dir = tempdir().unwrap();
        let (url, listener) = quiet_server();
        assert!(matches!(
            client_for(&url, &dir).publish(HTML),
            Err(Error::SignedOut)
        ));
        file_with_session(&dir, &url, "bad;token");
        assert!(matches!(
            client_for(&url, &dir).publish(HTML),
            Err(Error::SignedOut)
        ));
        assert!(!contacted(&listener));
    }

    #[test]
    fn damaged_file_blocks_sign_in_and_calls_as_store_error() {
        let dir = tempdir().unwrap();
        write_file(&dir, "{broken");
        let (url, listener) = quiet_server();
        let client = client_for(&url, &dir);
        assert!(matches!(client.sign_in(LOGIN), Err(Error::Store(_))));
        assert!(matches!(client.publish(HTML), Err(Error::Store(_))));
        assert!(!contacted(&listener));
    }

    #[test]
    fn secrets_never_appear_in_errors_or_debug_text() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![
            reply(
                "500 Internal Server Error",
                "",
                &format!(r#"{{"error": "bad {SESSION}"}}"#),
            ),
            reply(
                "500 Internal Server Error",
                "",
                &format!(r#"{{"error": "bad {LOGIN}"}}"#),
            ),
        ]);
        let client = signed_in_client(&url, &dir);
        let e1 = client.publish(HTML).unwrap_err().to_string();
        let e2 = client.sign_in(LOGIN).unwrap_err().to_string();
        handle.join().unwrap();
        assert!(!e1.contains(SESSION) && e1.contains("[hidden]"));
        assert!(!e2.contains(LOGIN) && e2.contains("[hidden]"));
        assert!(!format!("{:?}", Token(SESSION.into())).contains(SESSION));
    }

    #[test]
    fn links_all_create_add_delete_and_conflict() {
        let dir = tempdir().unwrap();
        let all = r#"[{"id":"t1","name":"Reading","revision":1,"rows":[{"title":"Docs","target":"https://example.com","tags":["ref"],"created":100}]}]"#;
        let single = r#"{"name":"Reading","revision":2,"rows":[{"title":"Docs","target":"https://example.com","tags":["ref"],"created":100}]}"#;
        let (url, handle) = serve(vec![
            reply("200 OK", "", all),
            reply(
                "200 OK",
                "",
                r#"{"id":"t2","name":"New","revision":1,"rows":[]}"#,
            ),
            reply("200 OK", "", single),
            reply("200 OK", "", single),
            reply("409 Conflict", "", r#"{"error":"stale"}"#),
            reply("204 No Content", "", ""),
        ]);
        let client = signed_in_client(&url, &dir);
        let tables = client.links_all().unwrap();
        assert_eq!(tables[0].id, "t1");
        assert_eq!(tables[0].rows[0].title, "Docs");
        assert_eq!(client.links_create_table("New").unwrap().id, "t2");
        let row = LinkRow {
            title: "Docs".into(),
            target: "https://example.com".into(),
            tags: vec!["ref".into()],
            created: 100,
            ..LinkRow::default()
        };
        let added = client.links_add_row("t1", &row, true).unwrap();
        assert_eq!(added.id, "t1");
        assert_eq!(added.revision, 2);
        assert_eq!(
            client
                .links_delete_row("t1", "https://example.com", Some(100))
                .unwrap()
                .id,
            "t1"
        );
        assert!(matches!(
            client.links_add_row("t1", &row, false),
            Err(Error::Conflict(_))
        ));
        client.links_delete_table("t1", 2).unwrap();
        let reqs = handle.join().unwrap();
        assert!(reqs[2].starts_with("POST /api/v1/priv/links/tables/t1/rows "));
        assert!(reqs[3].starts_with("DELETE /api/v1/priv/links/tables/t1/rows "));
        assert!(reqs[5].starts_with("DELETE /api/v1/priv/links/tables/t1 "));
        assert!(reqs[5].contains(r#""revision":2"#));
    }
}
