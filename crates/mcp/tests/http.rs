//! Runs the real binary with `--http` and speaks to it over TCP.

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use neon_vault::{NotePath, Vault};
use serde_json::{Value, json};
use tempfile::TempDir;

const NAME: &str = "mac.example.ts.net";
const MODERN: &str = "2026-07-28";

/// A running server with a vault of its own. It stops when this drops.
struct Server {
    child: Child,
    address: String,
    token: String,
    vault: Vault,
    /// All the server says on stderr before it is ready.
    greeting: String,
    _home: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn settings_folder(home: &Path) -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Neon")
    } else {
        home.join(".config/neon")
    }
}

fn start() -> Server {
    let home = tempfile::tempdir().unwrap();
    let vault = Vault::open(home.path().join("Notes")).unwrap();
    vault
        .create(&NotePath::new("Orbits.md").unwrap(), "the moon\n")
        .unwrap();
    let folder = settings_folder(home.path());
    std::fs::create_dir_all(&folder).unwrap();
    let settings = json!({"vault": home.path().join("Notes")});
    std::fs::write(folder.join("settings.json"), settings.to_string()).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_neon-mcp"))
        .args(["--http", "0", "--allow-host", NAME])
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("KAMIO_TOKEN")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let serving = lines.next().unwrap().unwrap();
    let greeting = format!("{serving}\n{}", lines.next().unwrap().unwrap());
    let address = serving
        .strip_prefix("neon-mcp: serving http://")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .expect(&serving)
        .to_owned();
    let token = std::fs::read_to_string(folder.join("mcp-token")).unwrap();
    Server {
        child,
        address,
        token: token.trim().to_owned(),
        vault,
        greeting,
        _home: home,
    }
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect(&self.body)
    }

    fn code(&self) -> i64 {
        self.json()["error"]["code"].as_i64().expect(&self.body)
    }
}

impl Server {
    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream
    }

    /// Sends exactly these headers and this body, and reads until the server closes.
    fn raw(&self, first: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        let mut stream = self.connect();
        let mut head = format!("{first} HTTP/1.1\r\nConnection: close\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        stream.write_all(format!("{head}\r\n").as_bytes()).unwrap();
        // The server may refuse, and close, before it has read it all.
        let _ = stream.write_all(body);
        read_reply(stream)
    }

    /// A good request, apart from `changed` headers: a value replaces the usual
    /// one, or adds one, and `None` leaves it out.
    fn send(&self, first: &str, changed: &[(&str, Option<&str>)], body: &[u8]) -> Reply {
        let authorization = format!("Bearer {}", self.token);
        let length = body.len().to_string();
        let mut headers = vec![
            ("Host", self.address.as_str()),
            ("Authorization", &authorization),
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Content-Length", &length),
        ];
        for (name, value) in changed {
            headers.retain(|(usual, _)| usual != name);
            headers.extend(value.map(|value| (*name, value)));
        }
        self.raw(first, &headers, body)
    }

    fn post(&self, changed: &[(&str, Option<&str>)], message: &Value) -> Reply {
        self.send("POST /mcp", changed, message.to_string().as_bytes())
    }
}

fn read_reply(mut stream: TcpStream) -> Reply {
    let mut bytes = Vec::new();
    // A refused upload can end in a reset after the reply.
    let _ = stream.read_to_end(&mut bytes);
    let text = String::from_utf8(bytes).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("a whole reply");
    Reply {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        head: head.to_ascii_lowercase(),
        body: body.to_owned(),
    }
}

fn call(tool: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}})
}

fn search() -> Value {
    call("search", json!({"query": "moon"}))
}

fn modern(mut message: Value) -> Value {
    message["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    message
}

#[test]
fn a_legacy_client_starts_and_calls_a_tool() {
    let server = start();
    let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}}});
    let reply = server.post(&[], &hello);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["result"]["protocolVersion"], "2025-11-25");
    assert!(!reply.head.contains("mcp-session-id"));

    let version = [("MCP-Protocol-Version", Some("2025-11-25"))];
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let reply = server.post(&version, &ready);
    assert_eq!((reply.status, reply.body.as_str()), (202, ""));

    let reply = server.post(&version, &search());
    assert_eq!(reply.status, 200);
    assert!(reply.head.contains("content-type: application/json"));
    assert!(reply.head.contains("cache-control: no-store"));
    let text = &reply.json()["result"]["content"][0]["text"];
    assert_eq!(text, "Orbits.md:1: the moon");

    // An unknown method is an ordinary answer to an older client.
    let unknown = json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list"});
    let reply = server.post(&version, &unknown);
    assert_eq!((reply.status, reply.code()), (200, -32601));
}

#[test]
fn a_modern_client_calls_a_tool_and_its_headers_must_agree() {
    let server = start();
    let message = modern(search());
    let good = [
        ("MCP-Protocol-Version", Some(MODERN)),
        ("Mcp-Method", Some("tools/call")),
        ("Mcp-Name", Some("search")),
    ];
    let reply = server.post(&good, &message);
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["resultType"], "complete");

    let mut encoded = good;
    encoded[2].1 = Some("=?base64?c2VhcmNo?=");
    assert_eq!(server.post(&encoded, &message).status, 200);

    for at in 0..good.len() {
        for value in [None, Some("other")] {
            let mut bad = good;
            bad[at].1 = value;
            let reply = server.post(&bad, &message);
            assert_eq!((reply.status, reply.code()), (400, -32020), "{bad:?}");
            assert_eq!(reply.json()["id"], 1);
        }
    }

    let unknown = modern(json!({"jsonrpc": "2.0", "id": 1, "method": "nope"}));
    let mut headers = good;
    headers[1].1 = Some("nope");
    let reply = server.post(&headers, &unknown);
    assert_eq!((reply.status, reply.code()), (404, -32601));
}

#[test]
fn a_version_in_the_header_must_be_one_that_is_served() {
    let server = start();
    let reply = server.post(&[("MCP-Protocol-Version", Some("1999-01-01"))], &search());
    assert_eq!((reply.status, reply.code()), (400, -32022));
    // The stateless version needs its `_meta` in the body.
    let reply = server.post(&[("MCP-Protocol-Version", Some(MODERN))], &search());
    assert_eq!((reply.status, reply.code()), (400, -32602));
}

#[test]
fn missing_or_wrong_credentials_are_refused() {
    let server = start();
    let publish = call(
        "publish",
        json!({"title": "A", "body": "b", "agent": "Claude"}),
    );
    let longer = format!("Bearer {}0", server.token);
    let shorter = format!("Bearer {}", &server.token[1..]);
    let basic = format!("Basic {}", server.token);
    for value in [
        None,
        Some(""),
        Some("Bearer"),
        Some("Bearer "),
        Some("Bearer wrong"),
        Some(longer.as_str()),
        Some(shorter.as_str()),
        Some(basic.as_str()),
        Some(server.token.as_str()),
    ] {
        let reply = server.post(&[("Authorization", value)], &publish);
        assert_eq!(reply.status, 401);
        assert!(reply.head.contains("www-authenticate: bearer"));
        assert!(!reply.body.contains(&server.token));
    }
    assert!(server.vault.inbox().unwrap().is_empty());
}

#[test]
fn the_token_is_not_printed() {
    let server = start();
    assert!(server.greeting.contains("mcp-token"));
    assert!(!server.greeting.contains(&server.token));
}

#[test]
fn only_known_hosts_and_the_same_origin_are_served() {
    let server = start();
    let port = server.address.rsplit_once(':').unwrap().1;
    let local = format!("localhost:{port}");
    for host in [&server.address, &local, NAME, "Mac.Example.ts.net:8443"] {
        let reply = server.post(&[("Host", Some(host))], &search());
        assert_eq!(reply.status, 200, "{host}");
    }
    for host in [
        None,
        Some(""),
        Some("evil.example"),
        Some("mac.example.ts.net.evil.example"),
        Some("evil.example:8737"),
        Some("127.0.0.1@evil.example"),
        Some("0.0.0.0"),
    ] {
        let reply = server.post(&[("Host", host)], &search());
        // hyper itself may refuse a name it cannot read.
        assert!(matches!(reply.status, 400 | 403), "{host:?}");
    }

    let from = |origin| server.post(&[("Host", Some(NAME)), ("Origin", Some(origin))], &search());
    assert_eq!(from("https://mac.example.ts.net").status, 200);
    for origin in [
        "https://evil.example",
        "http://localhost:3000",
        "https://mac.example.ts.net:3000",
        "https://mac.example.ts.net.evil.example",
        "null",
        "",
    ] {
        assert_eq!(from(origin).status, 403, "{origin}");
    }
}

#[test]
fn a_repeated_header_is_refused() {
    let server = start();
    let authorization = format!("Bearer {}", server.token);
    let good = [
        ("Host", server.address.as_str()),
        ("Authorization", &authorization),
    ];
    for (extra, status) in [
        (("Host", "evil.example"), 403),
        (("Authorization", "Bearer wrong"), 401),
    ] {
        let headers = [good[0], good[1], extra];
        assert_eq!(server.raw("POST /mcp", &headers, b"").status, status);
    }
}

#[test]
fn a_malformed_body_is_refused_and_the_server_goes_on() {
    let server = start();
    let send = |body: &[u8]| server.send("POST /mcp", &[], body);
    for (body, code) in [
        (&b"{not json"[..], -32700),
        (b"\xff\xfe", -32700),
        (b"[]", -32600),
        (b"5", -32600),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"ping\"}",
            -32600,
        ),
    ] {
        let reply = send(body);
        assert_eq!((reply.status, reply.code()), (400, code), "{body:?}");
    }
    assert_eq!(send(b"").status, 400);
    assert_eq!(send(b" \r\n").status, 400);
    let plain = [("Content-Type", Some("text/plain"))];
    assert_eq!(server.post(&plain, &search()).status, 415);
    assert_eq!(server.post(&[], &search()).status, 200);
}

#[test]
fn an_oversized_body_is_refused() {
    let server = start();
    // Refused on its declared length, with none of it sent.
    let length = (8 * 1024 * 1024 + 1).to_string();
    let reply = server.send("POST /mcp", &[("Content-Length", Some(&length))], b"");
    assert_eq!(reply.status, 413);

    // In chunks the length is not known until too much has come. No end is sent,
    // so only the limit can bring the reply.
    let mut chunk = b"100000\r\n".to_vec();
    chunk.resize(chunk.len() + 0x10_0000, b' ');
    chunk.extend_from_slice(b"\r\n");
    let chunked = [
        ("Content-Length", None),
        ("Transfer-Encoding", Some("chunked")),
    ];
    let mut body = chunk.repeat(8);
    body.extend_from_slice(b"1\r\n \r\n");
    assert_eq!(server.send("POST /mcp", &chunked, &body).status, 413);

    // A large document under the limit still goes through.
    let text = "moon ".repeat(1024 * 1024);
    let publish = call(
        "publish",
        json!({"title": "Large", "body": text, "agent": "Claude"}),
    );
    let reply = server.post(&[], &publish);
    assert_eq!(reply.json()["result"]["isError"], false);
}

#[test]
fn other_methods_and_paths_are_refused() {
    let server = start();
    for method in ["GET", "DELETE", "OPTIONS", "PUT"] {
        let reply = server.send(&format!("{method} /mcp"), &[], b"");
        assert_eq!(reply.status, 405, "{method}");
        assert!(reply.head.contains("allow: post"));
        assert!(!reply.head.contains("access-control"));
    }
    for path in ["/", "/mcp/x", "/.well-known/oauth-protected-resource"] {
        let first = format!("GET {path}");
        let reply = server.send(&first, &[("Authorization", None)], b"");
        assert_eq!(reply.status, 404, "{path}");
    }
}

#[test]
fn many_clients_are_served_at_once() {
    let server = start();
    // Clients that never finish their request must not hold up the rest.
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nContent-Length: 100\r\n\r\n",
        server.address, server.token
    );
    let stalled: Vec<TcpStream> = (0..20)
        .map(|_| {
            let mut stream = server.connect();
            stream.write_all(head.as_bytes()).unwrap();
            stream
        })
        .collect();

    std::thread::scope(|scope| {
        for client in 0..16 {
            let server = &server;
            scope.spawn(move || {
                for turn in 0..4 {
                    let id = client * 100 + turn;
                    let mut message = call(
                        "publish",
                        json!({"title": "Same title", "body": format!("Body {id}."), "agent": "Claude"}),
                    );
                    message["id"] = json!(id);
                    let reply = server.post(&[], &message).json();
                    assert_eq!(reply["id"], id);
                    assert_eq!(reply["result"]["isError"], false, "{reply}");
                    let reply = server.post(&[], &search()).json();
                    assert_eq!(reply["result"]["isError"], false, "{reply}");
                }
            });
        }
    });
    drop(stalled);
    assert_eq!(server.vault.inbox().unwrap().len(), 64);
}

#[test]
fn one_connection_carries_several_requests() {
    let server = start();
    let body = search().to_string();
    let request = |last: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{last}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            server.address,
            server.token,
            body.len()
        )
    };
    let mut stream = server.connect();
    let both = request("") + &request("Connection: close\r\n");
    stream.write_all(both.as_bytes()).unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert_eq!(text.matches("HTTP/1.1 200 OK").count(), 2);
    assert_eq!(text.matches("Orbits.md:1: the moon").count(), 2);
}
