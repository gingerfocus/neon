//! Serves the same JSON-RPC over MCP's Streamable HTTP transport, on loopback only.
//!
//! Every reply is one JSON body: the server has nothing to stream and keeps no
//! session, so it answers `POST /mcp` and refuses the optional `GET` and `DELETE`.
//!
//! A request passes these checks in order, and the vault is not touched before the
//! last: `Host` and `Origin`, the path, the token, the method, the body's type and
//! size, and the headers that must agree with the body.

use std::{
    convert::Infallible,
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use neon_vault::Vault;
use serde_json::Value;
use subtle::ConstantTimeEq as _;
use tokio::{net::TcpListener, sync::Semaphore};

use crate::rpc;

const PATH: &str = "/mcp";
/// The largest message taken. A published document travels inside one.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// How long a client may take to send its headers, and then its body.
const READ_TIME: Duration = Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 128;
/// Calls that run at once; the rest wait. Each reads the disk or asks Kamio.
const MAX_CALLS: usize = 16;

const VERSION: &str = "mcp-protocol-version";
const METHOD: &str = "mcp-method";
const NAME: &str = "mcp-name";

type Reply = Response<Full<Bytes>>;

pub struct Server {
    pub find: fn() -> Result<Vault, String>,
    pub token: String,
    /// Names other than this computer's own that a request may be addressed to.
    pub hosts: Vec<String>,
}

/// Serves until the process ends. `ready` gets the address once it is bound.
pub fn serve(server: Server, port: u16, ready: impl FnOnce(SocketAddr)) -> io::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(MAX_CALLS)
        .enable_all()
        .build()?
        .block_on(async {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
            ready(listener.local_addr()?);
            accept(listener, Arc::new(server)).await
        })
}

async fn accept(listener: TcpListener, server: Arc<Server>) -> io::Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let slot = slots.clone().acquire_owned().await;
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // A client that left at once, or no file handles for now.
            Err(error) => {
                eprintln!("neon-mcp: could not accept a connection: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let server = server.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let service = service_fn(move |request| {
                let server = server.clone();
                async move { Ok::<_, Infallible>(server.answer(request).await) }
            });
            // An error here is a client that broke off or sent no HTTP.
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(READ_TIME)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

impl Server {
    async fn answer(&self, request: Request<Incoming>) -> Reply {
        let mut reply = match self.admit(&request) {
            Err(refusal) => refusal,
            Ok(()) => match body(request).await {
                Err(refusal) => refusal,
                Ok((headers, body)) => {
                    let find = self.find;
                    tokio::task::spawn_blocking(move || exchange(&find, &headers, &body))
                        .await
                        .unwrap_or_else(|_| {
                            text(StatusCode::INTERNAL_SERVER_ERROR, "The call failed.")
                        })
                }
            },
        };
        // Replies hold private notes.
        reply
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        reply
    }

    /// Everything that can be refused without reading the body.
    fn admit(&self, request: &Request<Incoming>) -> Result<(), Reply> {
        let headers = request.headers();
        if !self.addressed_here(headers) {
            return Err(text(
                StatusCode::FORBIDDEN,
                "This Host or Origin is not allowed. Name the host with --allow-host.",
            ));
        }
        // Before the token, so a client that looks for OAuth metadata learns there is none.
        if request.uri().path() != PATH {
            return Err(text(StatusCode::NOT_FOUND, "The server is at /mcp."));
        }
        if !self.authorized(headers) {
            let mut refusal = text(StatusCode::UNAUTHORIZED, "A valid bearer token is needed.");
            refusal
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return Err(refusal);
        }
        if request.method() != Method::POST {
            let mut refusal = text(StatusCode::METHOD_NOT_ALLOWED, "Only POST is served.");
            refusal
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("POST"));
            return Err(refusal);
        }
        let json = only(headers, header::CONTENT_TYPE.as_str())
            .and_then(|kind| kind.split(';').next())
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"));
        if !json {
            return Err(text(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The body must be application/json.",
            ));
        }
        Ok(())
    }

    /// Guards against DNS rebinding, where a web page's own name is made to lead
    /// here: the `Host` must be a name we know. A browser also sends an `Origin`,
    /// which must be that same host, so no other page can call.
    fn addressed_here(&self, headers: &HeaderMap) -> bool {
        let Some(host) = only(headers, header::HOST.as_str()) else {
            return false;
        };
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        let known = ["127.0.0.1", "localhost"]
            .into_iter()
            .chain(self.hosts.iter().map(String::as_str))
            .any(|known| known.eq_ignore_ascii_case(name));
        let same_origin = !headers.contains_key(header::ORIGIN)
            || only(headers, header::ORIGIN.as_str())
                .and_then(|origin| {
                    origin
                        .strip_prefix("https://")
                        .or_else(|| origin.strip_prefix("http://"))
                })
                .is_some_and(|origin| origin.eq_ignore_ascii_case(host));
        known && same_origin
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        only(headers, header::AUTHORIZATION.as_str())
            .and_then(|value| value.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && bool::from(token.trim().as_bytes().ct_eq(self.token.as_bytes()))
            })
    }
}

/// The value of a header sent exactly once, if it is plain text.
fn only<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()
}

async fn body(request: Request<Incoming>) -> Result<(HeaderMap, Bytes), Reply> {
    let (parts, body) = request.into_parts();
    let too_large = || {
        text(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The body is over the limit of 8 MiB.",
        )
    };
    // A declared length is refused before any of it is read.
    if hyper::body::Body::size_hint(&body).lower() > MAX_BODY as u64 {
        return Err(too_large());
    }
    match tokio::time::timeout(READ_TIME, Limited::new(body, MAX_BODY).collect()).await {
        Ok(Ok(body)) => Ok((parts.headers, body.to_bytes())),
        Ok(Err(error)) if error.is::<LengthLimitError>() => Err(too_large()),
        Ok(Err(_)) => Err(text(StatusCode::BAD_REQUEST, "The body could not be read.")),
        Err(_) => Err(text(
            StatusCode::REQUEST_TIMEOUT,
            "The body took too long to arrive.",
        )),
    }
}

/// Answers one JSON-RPC message with the status the transport asks for.
fn exchange(find: &rpc::Find, headers: &HeaderMap, body: &[u8]) -> Reply {
    if body.trim_ascii().is_empty() {
        return text(StatusCode::BAD_REQUEST, "The body is empty.");
    }
    let message = serde_json::from_slice(body).unwrap_or(Value::Null);
    if let Err(refusal) = agree(headers, &message) {
        return json(StatusCode::BAD_REQUEST, &refusal);
    }
    match rpc::handle(find, body) {
        None => {
            let mut accepted = Response::new(Full::default());
            *accepted.status_mut() = StatusCode::ACCEPTED;
            accepted
        }
        Some(reply) => json(status(&message, &reply), &reply),
    }
}

/// Checks the headers that repeat what the body says. Only the stateless protocol
/// has rules for them, except that any version named must be one we speak.
fn agree(headers: &HeaderMap, message: &Value) -> Result<(), Value> {
    let id = &message["id"];
    let sent = headers
        .contains_key(VERSION)
        .then(|| only(headers, VERSION).unwrap_or_default());
    let Some(version) = rpc::modern_version(message) else {
        return match sent {
            Some(sent) if !rpc::speaks(sent) => Err(rpc::unsupported_version(id, sent)),
            // Without `_meta` the body is not a request of this version. A
            // notification has no answer to get wrong.
            Some(sent) if sent == rpc::MODERN && !id.is_null() => Err(rpc::missing_meta(id)),
            _ => Ok(()),
        };
    };
    let mut wrong = None;
    if sent.is_none() || sent != version.as_str() {
        wrong = Some("MCP-Protocol-Version");
    } else if only(headers, METHOD) != message["method"].as_str() {
        wrong = Some("Mcp-Method");
    } else if message["method"] == "tools/call"
        && only(headers, NAME).and_then(decoded).as_deref() != message["params"]["name"].as_str()
    {
        wrong = Some("Mcp-Name");
    }
    wrong.map_or(Ok(()), |header| Err(rpc::header_mismatch(id, header)))
}

/// A header value, which is in Base64 between marks when it is not plain ASCII.
fn decoded(value: &str) -> Option<String> {
    match value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    {
        None => Some(value.to_owned()),
        Some(text) => String::from_utf8(BASE64_STANDARD.decode(text).ok()?).ok(),
    }
}

/// The stateless protocol gives errors a status of their own. An older client may
/// take one for a broken connection, so it gets 200 with the error in the body,
/// unless its message could not be understood at all.
fn status(message: &Value, reply: &Value) -> StatusCode {
    let Some(code) = reply["error"]["code"].as_i64() else {
        return StatusCode::OK;
    };
    if rpc::modern_version(message).is_some() {
        if code == rpc::METHOD_NOT_FOUND {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        }
    } else if reply["id"].is_null() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    }
}

fn json(status: StatusCode, value: &Value) -> Reply {
    response(status, "application/json", value.to_string())
}

fn text(status: StatusCode, message: &str) -> Reply {
    response(status, "text/plain; charset=utf-8", format!("{message}\n"))
}

fn response(status: StatusCode, kind: &'static str, body: String) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    response
}
