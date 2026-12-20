//! Talks to a Kamio account: auth, published pages, and Links bookmarks.
//!
//! Every page published is public: anyone with its address can read it. All calls
//! wait for the network, so they must not run on the main thread.

mod links;
mod store;

pub use links::{CachedLinks, FetchAll, FetchTable, LinkRow, Table, TableSummary};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{ffi::OsString, fmt, io::Read, path::PathBuf, time::Duration};
use ureq::{
    Body,
    http::Response,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// The default service pages go to.
pub const SERVER: &str = "https://kamio.ink";
/// Where the user finds a login token on the default server.
pub const ACCOUNT_PAGE: &str = "https://kamio.ink/account";
/// Deep link redirect URI accepted by Kamio's PKCE connect flow.
pub const NEON_AUTH_REDIRECT: &str = "neon://auth/callback";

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

/// Account details returned by Kamio auth and `whoami`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub admin: bool,
    pub paid: bool,
}

/// Cached session metadata stored alongside `servers` in `client.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub expires_at: Option<u64>,
    pub user: Option<User>,
}

/// A pending PKCE browser sign-in request. Keep `verifier` in memory only.
#[derive(Clone)]
pub struct ConnectRequest {
    pub url: String,
    pub state: String,
    pub verifier: String,
    pub redirect: String,
}

impl fmt::Debug for ConnectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectRequest")
            .field("url", &self.url)
            .field("state", &self.state)
            .field("verifier", &"…")
            .field("redirect", &self.redirect)
            .finish()
    }
}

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
    /// The login token or connect code was refused.
    BadToken,
    /// The resource was not found.
    NotFound(String),
    /// Optimistic concurrency conflict or ambiguous match.
    Conflict(String),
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

/// Validates and normalizes a Kamio server origin (no trailing `/`).
/// Allows `https://` hosts and loopback `http://127.0.0.1` / `http://localhost` / `http://[::1]`.
pub fn normalize_server(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let ok = !trimmed.is_empty()
        && trimmed.bytes().all(|b| b.is_ascii_graphic())
        && (trimmed.starts_with("https://") || is_loopback_http(trimmed))
        && !trimmed.split_once("://").is_none_or(|(_, rest)| {
            rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('#')
        });
    if ok {
        Ok(trimmed.to_string())
    } else {
        Err(Error::Server {
            status: 0,
            message: "server address must be https:// or http://localhost".into(),
        })
    }
}

fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    rest == "127.0.0.1"
        || rest.starts_with("127.0.0.1:")
        || rest == "localhost"
        || rest.starts_with("localhost:")
        || rest == "[::1]"
        || rest.starts_with("[::1]:")
}

fn is_allowed_redirect(redirect: &str) -> bool {
    if redirect == NEON_AUTH_REDIRECT {
        return true;
    }
    let Some(rest) = redirect.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port, path)) = rest.split_once('/') else {
        return false;
    };
    path == "callback" && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

impl Client {
    /// The user's client using `$KAMIO_SERVER` (or [`SERVER`]), `$KAMIO_TOKEN`,
    /// and the shared `client.json`. `None` if the home folder is unknown.
    pub fn from_environment() -> Option<Self> {
        let server = std::env::var("KAMIO_SERVER")
            .ok()
            .and_then(|raw| normalize_server(&raw).ok())
            .unwrap_or_else(|| SERVER.to_string());
        Self::from_values(
            &server,
            std::env::var("KAMIO_TOKEN").ok(),
            std::env::var_os("XDG_STATE_HOME"),
            std::env::home_dir(),
        )
    }

    /// A client for a specific server origin using the shared `client.json`
    /// and optional `$KAMIO_TOKEN` (used only when matching default or explicit server).
    pub fn for_server(server: &str) -> Option<Self> {
        let normalized = normalize_server(server).ok()?;
        Self::from_values(
            &normalized,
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

    /// This client's server origin without a trailing `/`.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// This server's account page where login tokens can be copied.
    pub fn account_page(&self) -> String {
        self.url("/account")
    }

    /// Whether a session is kept. The server may still refuse it.
    pub fn signed_in(&self) -> bool {
        matches!(self.session(), Ok(Some(_)))
    }

    /// Returns the active session token (for wiring the live Kamio WebView cookie).
    pub fn session_token(&self) -> Result<Option<String>> {
        Ok(self.session().map_err(|e| self.stored(e))?.map(|t| t.0))
    }

    /// Returns cached expiry and user metadata for this server, if present.
    pub fn session_meta(&self) -> Option<SessionMeta> {
        store::Document::load(&self.store).ok()?.meta(&self.server)
    }

    /// Exchanges a login token for a session and keeps only the session (and metadata).
    pub fn sign_in(&self, login_token: &str) -> Result<SessionMeta> {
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
        let (session, meta) =
            parse_auth_reply(&reply).ok_or_else(|| not_understood(reply.status))?;
        let has_meta = meta.expires_at.is_some() || meta.user.is_some();
        document
            .with_session(&self.server, &session.0, has_meta.then_some(&meta))
            .save(&self.store)
            .map_err(|e| self.stored(e))?;
        Ok(meta)
    }

    /// Prepares a PKCE browser sign-in request targeting `redirect`
    /// (`neon://auth/callback` or `http://127.0.0.1:<port>/callback`).
    pub fn connect_request(&self, client_name: &str, redirect: &str) -> Result<ConnectRequest> {
        if !is_allowed_redirect(redirect) {
            return Err(Error::Server {
                status: 0,
                message: "redirect address is not allowed".into(),
            });
        }
        let mut verifier_bytes = [0u8; 32];
        let mut state_bytes = [0u8; 24];
        getrandom::fill(&mut verifier_bytes).map_err(|e| Error::Server {
            status: 0,
            message: format!("could not generate random verifier: {e}"),
        })?;
        getrandom::fill(&mut state_bytes).map_err(|e| Error::Server {
            status: 0,
            message: format!("could not generate random state: {e}"),
        })?;
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let url = format!(
            "{}/api/v1/auth/connect?client={}&challenge={}&state={}&redirect={}",
            self.server,
            encode_query(client_name),
            encode_query(&challenge),
            encode_query(&state),
            encode_query(redirect),
        );
        Ok(ConnectRequest {
            url,
            state,
            verifier,
            redirect: redirect.to_string(),
        })
    }

    /// Exchanges a single-use PKCE `code` + `verifier` for a Kamio session.
    pub fn connect_exchange(&self, code: &str, verifier: &str) -> Result<SessionMeta> {
        let code = code.trim();
        let verifier = verifier.trim();
        if code.is_empty() || verifier.is_empty() {
            return Err(Error::BadToken);
        }
        let document = store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        let body = json!({ "code": code, "verifier": verifier }).to_string();
        let response = agent(QUICK_TIMEOUT)
            .post(self.url("/api/v1/auth/connect/exchange"))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        if !reply.is_success() {
            return Err(login_failure(&reply, &[code, verifier]));
        }
        let (session, meta) =
            parse_auth_reply(&reply).ok_or_else(|| not_understood(reply.status))?;
        let has_meta = meta.expires_at.is_some() || meta.user.is_some();
        document
            .with_session(&self.server, &session.0, has_meta.then_some(&meta))
            .save(&self.store)
            .map_err(|e| self.stored(e))?;
        Ok(meta)
    }

    /// Fetches the authenticated user's profile and updates cached metadata.
    pub fn whoami(&self) -> Result<User> {
        let session = self.signed_in_session()?;
        let response = agent(QUICK_TIMEOUT)
            .get(self.url("/api/v1/priv/whoami"))
            .header("Authorization", bearer_header(&session))
            .call()
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        let fail = || not_understood(reply.status);
        let value: Value = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
        let user = value
            .get("user")
            .and_then(store::user_from_value)
            .or_else(|| store::user_from_value(&value))
            .ok_or_else(fail)?;
        if self.given.is_none()
            && let Ok(doc) = store::Document::load(&self.store)
        {
            let mut meta = doc.meta(&self.server).unwrap_or_default();
            meta.user = Some(user.clone());
            let _ = doc.with_meta(&self.server, &meta).save(&self.store);
        }
        Ok(user)
    }

    /// Revokes the session on Kamio (best effort) and removes it locally.
    pub fn sign_out(&self) -> Result<()> {
        if let Ok(Some(session)) = self.session() {
            let _ = agent(QUICK_TIMEOUT)
                .post(self.url("/api/v1/auth/logout"))
                .header("Authorization", bearer_header(&session))
                .header("Origin", self.server.as_str())
                .send_empty();
        }
        let document = store::Document::load(&self.store).map_err(|e| self.stored(e))?;
        document
            .without_session(&self.server)
            .save(&self.store)
            .map_err(|e| self.stored(e))
    }

    /// Makes a web page public. The same page always gets the same address, so
    /// publishing it twice is harmless.
    pub fn publish(&self, html: &str) -> Result<Published> {
        let session = self.signed_in_session()?;
        let response = agent(PUBLISH_TIMEOUT)
            .post(self.url("/api/v1/priv/blobs?ext=html"))
            .header("Authorization", bearer_header(&session))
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
            .header("Authorization", bearer_header(&session))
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
            .header("Authorization", bearer_header(&session))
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
        server: &str,
        given: Option<String>,
        xdg_state: Option<OsString>,
        home: Option<PathBuf>,
    ) -> Option<Self> {
        // The spec's state folder is used only when it is absolute.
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
    etag: Option<String>,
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
        let etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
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
            etag,
            body,
        })
    }

    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn parse_auth_reply(reply: &Reply) -> Option<(Token, SessionMeta)> {
    let parsed = serde_json::from_slice::<Value>(&reply.body).ok();
    let json_token = parsed
        .as_ref()
        .and_then(|v| v.get("session_token"))
        .and_then(Value::as_str)
        .and_then(Token::usable);
    let session = json_token.or_else(|| session_cookie(&reply.cookies))?;
    let meta = match parsed.as_ref() {
        Some(value) => SessionMeta {
            expires_at: value.get("expires_at").and_then(Value::as_u64),
            user: value
                .get("user")
                .and_then(store::user_from_value)
                .or_else(|| {
                    value.get("id").and_then(Value::as_str).map(|id| User {
                        id: id.to_string(),
                        ..User::default()
                    })
                }),
        },
        None => SessionMeta::default(),
    };
    Some((session, meta))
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

/// The login token is refused by 400, 401 and 403; other errors are general.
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

fn bearer_header(session: &Token) -> String {
    format!("Bearer {}", session.0)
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

    fn signed_in_client(server: &str, dir: &TempDir) -> Client {
        file_with_session(dir, server, SESSION);
        client_for(server, dir)
    }

    fn has_header(request: &str, line: &str) -> bool {
        request.lines().any(|sent| sent.eq_ignore_ascii_case(line))
    }

    #[test]
    fn normalize_server_accepts_https_and_loopback_http() {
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
        assert!(normalize_server("http://example.com").is_err());
        assert!(normalize_server("https://kamio.ink/api").is_err());
        assert!(normalize_server("javascript:alert(1)").is_err());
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
    fn sign_in_prefers_json_session_token_and_saves_meta() {
        let dir = tempdir().unwrap();
        let body = format!(
            r#"{{"id":"u1","token":"{LOGIN}","session_token":"json-sess","expires_at":1768794000,"user":{{"id":"u1","name":"Ada","email":"ada@example.com","admin":false,"paid":true}}}}"#
        );
        let (url, handle) = serve(vec![reply(
            "200 OK",
            "Set-Cookie: auth_token=cookie-sess; Path=/\r\n",
            &body,
        )]);
        let client = client_for(&url, &dir);

        let meta = client.sign_in(LOGIN).unwrap();
        handle.join().unwrap();

        let saved: Value =
            serde_json::from_str(&fs::read_to_string(&client.store).unwrap()).unwrap();
        assert_eq!(saved["servers"][url.as_str()], "json-sess");
        assert_eq!(saved["meta"][url.as_str()]["expires_at"], 1_768_794_000);
        assert_eq!(meta.user.unwrap().email.as_deref(), Some("ada@example.com"));
        assert!(!fs::read_to_string(&client.store).unwrap().contains(LOGIN));
    }

    #[test]
    fn sign_in_falls_back_to_set_cookie_for_older_servers() {
        let dir = tempdir().unwrap();
        let body = format!(r#"{{"id":"u1","token":"{LOGIN}"}}"#);
        let (url, handle) = serve(vec![reply(
            "200 OK",
            &format!("Set-Cookie: auth_token={SESSION}; Path=/; HttpOnly\r\n"),
            &body,
        )]);
        let client = client_for(&url, &dir);

        client.sign_in(LOGIN).unwrap();
        handle.join().unwrap();
        assert_eq!(client.session_token().unwrap().as_deref(), Some(SESSION));
    }

    #[test]
    fn pkce_connect_request_and_exchange() {
        let dir = tempdir().unwrap();
        let body = r#"{"id":"u2","session_token":"pkce-sess","expires_at":1770000000,"user":{"id":"u2","name":"Lin","email":null,"admin":true,"paid":false}}"#;
        let (url, handle) = serve(vec![reply("200 OK", "", body)]);
        let client = client_for(&url, &dir);

        let req = client.connect_request("neon", NEON_AUTH_REDIRECT).unwrap();
        assert!(req.url.starts_with(&format!("{url}/api/v1/auth/connect?")));
        assert!(req.url.contains("redirect=neon%3A%2F%2Fauth%2Fcallback"));
        assert_eq!(req.verifier.len(), 43);

        let meta = client.connect_exchange("code-123", &req.verifier).unwrap();
        let sent = &handle.join().unwrap()[0];
        assert!(sent.starts_with("POST /api/v1/auth/connect/exchange "));
        assert!(sent.contains(&req.verifier));
        assert_eq!(meta.expires_at, Some(1_770_000_000));
        assert_eq!(
            client.session_token().unwrap().as_deref(),
            Some("pkce-sess")
        );
    }

    #[test]
    fn whoami_and_sign_out() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![
            reply(
                "200 OK",
                "",
                r#"{"id":"u1","name":"Ada","email":"a@b.c","admin":false,"paid":true}"#,
            ),
            reply("200 OK", "", ""),
        ]);
        let client = signed_in_client(&url, &dir);

        let user = client.whoami().unwrap();
        assert_eq!(user.id, "u1");
        assert!(user.paid);
        assert_eq!(client.session_meta().unwrap().user, Some(user));

        client.sign_out().unwrap();
        assert!(!client.signed_in());
        let requests = handle.join().unwrap();
        assert!(requests[0].starts_with("GET /api/v1/priv/whoami "));
        assert!(has_header(
            &requests[0],
            &format!("Authorization: Bearer {SESSION}")
        ));
        assert!(requests[1].starts_with("POST /api/v1/auth/logout "));
        assert!(has_header(
            &requests[1],
            &format!("Authorization: Bearer {SESSION}")
        ));
    }

    #[test]
    fn publish_sends_bearer_origin_and_the_page() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply("201 Created", "", PUBLISHED)]);
        let client = signed_in_client(&url, &dir);

        let page = client.publish(HTML).unwrap();

        let request = &handle.join().unwrap()[0];
        assert!(request.starts_with("POST /api/v1/priv/blobs?ext=html "));
        assert!(has_header(
            request,
            &format!("Authorization: Bearer {SESSION}")
        ));
        assert!(has_header(request, &format!("Origin: {url}")));
        assert!(request.ends_with(HTML));
        assert_eq!(page.filename, PAGE);
    }

    #[test]
    fn links_all_etag_and_row_crud() {
        let dir = tempdir().unwrap();
        // Single-table responses omit `id`, and tv_channel / duration are integers.
        let single_table_json = r#"{"name":"Reading","count":1,"revision":2,"published":false,"tv_channel":4,"rows":[{"title":"Docs","target":"https://example.com","duration":95,"tags":["ref"],"unavailable":false,"created":100}]}"#;
        let all_json = r#"[{"id":"t1","name":"Reading","count":1,"revision":2,"published":false,"tv_channel":4,"rows":[{"title":"Docs","target":"https://example.com","duration":95,"tags":["ref"],"unavailable":false,"created":100}]}]"#;
        let (url, handle) = serve(vec![
            reply("200 OK", "ETag: \"abc\"\r\n", all_json),
            reply("304 Not Modified", "", ""),
            reply("200 OK", "", single_table_json),
            reply("200 OK", "", single_table_json),
            reply("200 OK", "", single_table_json),
            reply("409 Conflict", "", r#"{"error":"stale revision"}"#),
        ]);
        let client = signed_in_client(&url, &dir);

        let FetchAll::Updated { tables, etag } = client.links_all(None).unwrap() else {
            panic!("expected updated");
        };
        assert_eq!(etag.as_deref(), Some("\"abc\""));
        assert_eq!(tables[0].meta.tv_channel, Some(4));
        assert_eq!(tables[0].rows[0].title, "Docs");
        assert_eq!(tables[0].rows[0].duration, 95);
        client.save_links_cache(&tables, etag.as_deref()).unwrap();
        assert_eq!(client.load_links_cache().unwrap().tables, tables);

        assert_eq!(
            client.links_all(etag.as_deref()).unwrap(),
            FetchAll::NotModified
        );

        let row = LinkRow {
            title: "Docs".into(),
            target: "https://example.com".into(),
            duration: 95,
            tags: vec!["ref".into()],
            created: 100,
            ..LinkRow::default()
        };
        let added = client.links_add_row("t1", &row, Some(1), true).unwrap();
        assert_eq!(added.meta.id, "t1");
        assert_eq!(added.meta.revision, 2);
        assert_eq!(added.meta.tv_channel, Some(4));
        assert_eq!(added.rows[0].duration, 95);
        assert_eq!(
            client
                .links_patch_row("t1", "https://example.com", Some(100), &row, Some(2))
                .unwrap()
                .meta
                .id,
            "t1"
        );
        assert_eq!(
            client
                .links_delete_row("t1", "https://example.com", Some(100), Some(2))
                .unwrap()
                .meta
                .id,
            "t1"
        );
        assert!(matches!(
            client.links_add_row("t1", &row, Some(1), false),
            Err(Error::Conflict(_))
        ));

        let reqs = handle.join().unwrap();
        assert!(has_header(&reqs[1], "If-None-Match: \"abc\""));
        assert!(reqs[2].starts_with("POST /api/v1/priv/links/tables/t1/rows "));
        assert!(reqs[2].contains("\"duration\":95"), "{}", reqs[2]);
        assert!(reqs[3].starts_with("PATCH /api/v1/priv/links/tables/t1/rows "));
        assert!(reqs[4].starts_with("DELETE /api/v1/priv/links/tables/t1/rows "));
    }

    #[test]
    fn links_add_row_falls_back_on_405() {
        let dir = tempdir().unwrap();
        let initial = r#"{"name":"R","count":0,"revision":1,"published":false,"rows":[]}"#;
        let after = r#"{"name":"R","count":1,"revision":2,"published":false,"rows":[{"title":"A","target":"https://a.test","duration":0,"tags":[],"unavailable":false,"created":1}]}"#;
        let (url, handle) = serve(vec![
            reply("405 Method Not Allowed", "", ""),
            reply("200 OK", "", initial),
            reply("200 OK", "", after),
        ]);
        let client = signed_in_client(&url, &dir);
        let row = LinkRow {
            title: "A".into(),
            target: "https://a.test".into(),
            created: 1,
            ..LinkRow::default()
        };
        let updated = client.links_add_row("t1", &row, Some(1), false).unwrap();
        assert_eq!(updated.meta.id, "t1");
        assert_eq!(updated.rows.len(), 1);
        let reqs = handle.join().unwrap();
        assert!(reqs[1].starts_with("GET /api/v1/priv/links/tables/t1 "));
        assert!(reqs[2].starts_with("PUT /api/v1/priv/links/tables/t1 "));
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
    fn login_token_is_hidden_when_the_server_echoes_it_in_an_error() {
        let dir = tempdir().unwrap();
        let (url, handle) = serve(vec![reply(
            "500 Internal Server Error",
            "",
            &format!(r#"{{"error": "bad {LOGIN}"}}"#),
        )]);
        let result = client_for(&url, &dir).sign_in(LOGIN);
        handle.join().unwrap();
        let err = result.unwrap_err().to_string();
        assert!(!err.contains(LOGIN), "{err}");
        assert!(err.contains("[hidden]"), "{err}");
    }
}
