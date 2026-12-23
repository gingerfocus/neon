//! The JSON-RPC layer: it reads one message and says what to answer.
//!
//! Two protocol eras are served. A request that carries the modern `_meta`
//! protocol version is stateless and must say which version and capabilities it
//! uses. Any other request is answered in the legacy style.

use neon_vault::Vault;
use serde_json::{Map, Value, json};

use crate::tools;

/// The stateless protocol version.
pub const MODERN: &str = "2026-07-28";
/// Legacy versions this server speaks, newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";
const TTL_MS: u64 = 3_600_000;
const CACHE_SCOPE: &str = "public";

/// Finds the vault, or says why there is none. It is asked at each tool call, so
/// the server follows the user to another vault.
pub type Find<'a> = dyn Fn() -> Result<Vault, String> + 'a;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

pub const INSTRUCTIONS: &str = "Neon keeps the owner's notes as Markdown files that link to each other with [[Note name]]. \
Search and read the existing notes on a subject before you write, so your work builds on them. \
Link to existing notes with [[Note name]] or [[Note name|shown text]] instead of repeating what they say. \
Publish a finished document, not a draft: it goes to the owner's inbox, with a private copy on their Kamio account if they are signed in, and the owner decides where it is filed. \
To change work you published, update that asset rather than publishing a second version.";

/// A JSON-RPC error, sent in place of a result.
struct Failure {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl Failure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

fn invalid_params(message: impl Into<String>) -> Failure {
    Failure::new(INVALID_PARAMS, message)
}

fn method_not_found(method: &str) -> Failure {
    Failure::new(METHOD_NOT_FOUND, format!("Method not found: {method}"))
}

fn unsupported(requested: &str) -> Failure {
    Failure {
        code: UNSUPPORTED_VERSION,
        message: "Unsupported protocol version".into(),
        data: Some(json!({"supported": [MODERN], "requested": requested})),
    }
}

/// Whether any client may name this protocol version.
pub fn speaks(version: &str) -> bool {
    version == MODERN || LEGACY.contains(&version)
}

/// What a message of the stateless protocol gives as its version. `None` is a
/// message in the legacy style.
pub fn modern_version(message: &Value) -> Option<&Value> {
    message.get("params")?.get("_meta")?.get(META_VERSION)
}

pub fn unsupported_version(id: &Value, requested: &str) -> Value {
    error_reply(id, unsupported(requested))
}

pub fn header_mismatch(id: &Value, header: &str) -> Value {
    let message = format!("Header mismatch: {header} is missing or differs from the body");
    error_reply(id, Failure::new(HEADER_MISMATCH, message))
}

pub fn missing_meta(id: &Value) -> Value {
    let message = "_meta needs protocolVersion and clientCapabilities";
    error_reply(id, invalid_params(message))
}

/// The reply to one line of input, or `None` when the line gets no reply.
pub fn handle(vault: &Find, line: &[u8]) -> Option<Value> {
    if line.trim_ascii().is_empty() {
        return None;
    }
    let Ok(message) = serde_json::from_slice::<Value>(line) else {
        return Some(error_reply(
            &Value::Null,
            Failure::new(PARSE_ERROR, "Parse error"),
        ));
    };
    let Value::Object(message) = message else {
        let failure = Failure::new(INVALID_REQUEST, "Invalid Request: expected one JSON object");
        return Some(error_reply(&Value::Null, failure));
    };
    if !message.contains_key("method")
        && (message.contains_key("result") || message.contains_key("error"))
    {
        return None;
    }
    let id = match message.get("id") {
        None => None,
        Some(id) if id.is_string() || id.is_i64() || id.is_u64() => Some(id.clone()),
        Some(_) => {
            let failure = Failure::new(
                INVALID_REQUEST,
                "Invalid Request: id must be a string or an integer",
            );
            return Some(error_reply(&Value::Null, failure));
        }
    };
    // A notification gets no reply, so nothing that needs one may run for it. The
    // server keeps no state that a notification could change.
    let id = id?;
    Some(match request(vault, &message) {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(failure) => error_reply(&id, failure),
    })
}

fn request(vault: &Find, message: &Map<String, Value>) -> Result<Value, Failure> {
    if message.get("jsonrpc") != Some(&json!("2.0")) {
        return Err(Failure::new(
            INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(INVALID_REQUEST, "Invalid Request: method must be a string"))?;
    let empty = Map::new();
    let params = match message.get("params") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(params)) => params,
        Some(_) => return Err(invalid_params("params must be an object")),
    };
    let meta = params
        .get("_meta")
        .filter(|meta| meta.get(META_VERSION).is_some());
    match meta {
        Some(meta) => modern(vault, method, params, meta),
        None => legacy(vault, method, params),
    }
}

fn modern(
    vault: &Find,
    method: &str,
    params: &Map<String, Value>,
    meta: &Value,
) -> Result<Value, Failure> {
    let requested = meta
        .get(META_VERSION)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params("_meta protocolVersion must be a string"))?;
    if !meta.get(META_CAPABILITIES).is_some_and(Value::is_object) {
        return Err(invalid_params("_meta clientCapabilities must be an object"));
    }
    if requested != MODERN {
        return Err(unsupported(requested));
    }
    let result = match method {
        "server/discover" => json!({
            "supportedVersions": [MODERN],
            "capabilities": {"tools": {}},
            "instructions": INSTRUCTIONS,
            "ttlMs": TTL_MS,
            "cacheScope": CACHE_SCOPE,
        }),
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": tools::definitions(),
            "ttlMs": TTL_MS,
            "cacheScope": CACHE_SCOPE,
        }),
        "tools/call" => call_tool(vault, params)?,
        _ => return Err(method_not_found(method)),
    };
    Ok(complete(result))
}

fn legacy(vault: &Find, method: &str, params: &Map<String, Value>) -> Result<Value, Failure> {
    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = requested
                .filter(|version| LEGACY.contains(version))
                .unwrap_or(LEGACY[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools::definitions()})),
        "tools/call" => call_tool(vault, params),
        "server/discover" => Err(invalid_params(
            "server/discover needs _meta with protocolVersion and clientCapabilities",
        )),
        _ => Err(method_not_found(method)),
    }
}

fn call_tool(vault: &Find, params: &Map<String, Value>) -> Result<Value, Failure> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params("tools/call needs the tool's name"))?;
    let empty = Map::new();
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return Err(invalid_params("arguments must be an object")),
    };
    let result = if crate::kamio::is_kamio_only(name) {
        return Ok(tools::call_kamio_only(name, arguments));
    } else {
        let vault = match vault() {
            Ok(vault) => vault,
            Err(message) => return Ok(tools::failed(&message)),
        };
        tools::call(&vault, name, arguments)
    };
    result.ok_or_else(|| invalid_params(format!("Unknown tool: {name}")))
}

fn server_info() -> Value {
    json!({"name": "neon", "version": env!("CARGO_PKG_VERSION")})
}

/// Adds the fields every modern result carries.
fn complete(mut result: Value) -> Value {
    if let Value::Object(fields) = &mut result {
        fields.insert("resultType".into(), json!("complete"));
        fields.insert("_meta".into(), json!({META_SERVER: server_info()}));
    }
    result
}

fn error_reply(id: &Value, failure: Failure) -> Value {
    let mut error = json!({"code": failure.code, "message": failure.message});
    if let Some(data) = failure.data {
        error["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": error})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault_reply(line: &[u8]) -> Option<Value> {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        handle(&|| Ok(vault.clone()), line)
    }

    fn reply(message: &Value) -> Value {
        vault_reply(message.to_string().as_bytes()).expect("a reply")
    }

    fn code(reply: &Value) -> i64 {
        reply["error"]["code"].as_i64().expect("an error code")
    }

    fn modern_request(method: &str, id: u64) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": method,
            "params": {"_meta": {
                META_VERSION: MODERN,
                META_CAPABILITIES: {},
            }},
        })
    }

    #[test]
    fn blank_lines_get_no_reply() {
        assert!(vault_reply(b"").is_none());
        assert!(vault_reply(b"  \t\r ").is_none());
    }

    #[test]
    fn unparsable_line_is_a_parse_error_with_null_id() {
        let reply = vault_reply(b"{not json").unwrap();
        assert_eq!(reply["id"], Value::Null);
        assert_eq!(code(&reply), PARSE_ERROR);
    }

    #[test]
    fn invalid_utf8_is_a_parse_error() {
        let reply = vault_reply(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"\xff\"}").unwrap();
        assert_eq!(code(&reply), PARSE_ERROR);
    }

    #[test]
    fn batches_and_non_objects_are_invalid_requests() {
        for line in [
            "[]",
            "[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]",
            "5",
            "\"ping\"",
        ] {
            let reply = vault_reply(line.as_bytes()).unwrap();
            assert_eq!(reply["id"], Value::Null, "{line}");
            assert_eq!(code(&reply), INVALID_REQUEST, "{line}");
        }
    }

    #[test]
    fn responses_sent_to_the_server_are_ignored() {
        assert!(vault_reply(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(
            vault_reply(br#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"x"}}"#).is_none()
        );
    }

    #[test]
    fn a_tool_call_without_an_id_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let call = json!({"jsonrpc": "2.0", "method": "tools/call", "params": {
            "name": "publish", "arguments": {"title": "A", "body": "b", "agent": "c"},
        }});
        assert!(handle(&|| Ok(vault.clone()), call.to_string().as_bytes()).is_none());
        assert!(vault.list().unwrap().is_empty());
    }

    #[test]
    fn notifications_never_get_a_reply() {
        for line in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"no/such/thing"}"#,
            r#"{"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"nope"}}"#,
        ] {
            assert!(vault_reply(line.as_bytes()).is_none(), "{line}");
        }
    }

    #[test]
    fn ids_must_be_strings_or_integers() {
        for id in [json!(1.5), json!(null), json!([1]), json!(true)] {
            let message = json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
            let reply = reply(&message);
            assert_eq!(reply["id"], Value::Null, "{id}");
            assert_eq!(code(&reply), INVALID_REQUEST, "{id}");
        }
    }

    #[test]
    fn a_request_without_jsonrpc_is_refused_with_its_id() {
        let reply = reply(&json!({"id": 7, "method": "ping"}));
        assert_eq!(reply["id"], 7);
        assert_eq!(code(&reply), INVALID_REQUEST);
    }

    #[test]
    fn unknown_methods_are_not_found() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "nope"}));
        assert_eq!(code(&reply), METHOD_NOT_FOUND);
    }

    #[test]
    fn legacy_initialize_echoes_a_known_version() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2024-11-05"}}));
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(reply["result"]["capabilities"], json!({"tools": {}}));
        assert_eq!(reply["result"]["serverInfo"]["name"], "neon");
        assert!(reply["result"].get("resultType").is_none());
    }

    #[test]
    fn legacy_initialize_answers_an_unknown_version_with_the_newest_legacy() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "1999-01-01"}}));
        assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
    }

    #[test]
    fn legacy_tools_list_has_no_modern_fields() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        assert_eq!(reply["result"]["tools"].as_array().map(Vec::len), Some(15));
        assert!(reply["result"].get("ttlMs").is_none());
        assert!(reply["result"].get("resultType").is_none());
    }

    #[test]
    fn server_discover_without_meta_is_invalid_params() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover"}));
        assert_eq!(code(&reply), INVALID_PARAMS);
    }

    #[test]
    fn modern_discover_describes_the_server() {
        let reply = reply(&modern_request("server/discover", 1));
        let result = &reply["result"];
        assert_eq!(result["supportedVersions"], json!([MODERN]));
        assert_eq!(result["capabilities"], json!({"tools": {}}));
        assert_eq!(result["ttlMs"], 3_600_000);
        assert_eq!(result["cacheScope"], "public");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["_meta"][META_SERVER]["name"], "neon");
    }

    #[test]
    fn modern_tools_list_carries_cache_fields() {
        let reply = reply(&modern_request("tools/list", 1));
        assert_eq!(reply["result"]["ttlMs"], 3_600_000);
        assert_eq!(reply["result"]["cacheScope"], "public");
        assert_eq!(reply["result"]["resultType"], "complete");
    }

    #[test]
    fn modern_request_without_client_capabilities_is_invalid_params() {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "ping",
            "params": {"_meta": {META_VERSION: MODERN}}});
        assert_eq!(code(&reply(&message)), INVALID_PARAMS);
    }

    #[test]
    fn modern_request_with_another_version_is_refused_with_the_supported_list() {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "ping",
            "params": {"_meta": {META_VERSION: "2025-11-25", META_CAPABILITIES: {}}}});
        let reply = reply(&message);
        assert_eq!(code(&reply), UNSUPPORTED_VERSION);
        assert_eq!(reply["error"]["message"], "Unsupported protocol version");
        assert_eq!(
            reply["error"]["data"],
            json!({"supported": [MODERN], "requested": "2025-11-25"})
        );
    }

    #[test]
    fn modern_ping_is_a_complete_empty_result() {
        let reply = reply(&modern_request("ping", 1));
        assert_eq!(reply["result"]["resultType"], "complete");
        assert!(reply["result"].get("ttlMs").is_none());
    }

    #[test]
    fn modern_initialize_is_not_a_method_of_that_era() {
        let reply = reply(&modern_request("initialize", 1));
        assert_eq!(code(&reply), METHOD_NOT_FOUND);
    }

    #[test]
    fn legacy_ping_is_an_empty_result() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
        assert_eq!(reply["result"], json!({}));
    }

    #[test]
    fn calling_an_unknown_tool_is_invalid_params() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "delete_everything"}}));
        assert_eq!(code(&reply), INVALID_PARAMS);
    }

    #[test]
    fn tool_arguments_must_be_an_object() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "search", "arguments": ["moon"]}}));
        assert_eq!(code(&reply), INVALID_PARAMS);
    }

    #[test]
    fn a_failing_tool_call_is_a_result_not_an_error() {
        let reply = reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "search", "arguments": {}}}));
        assert!(reply.get("error").is_none());
        assert_eq!(reply["result"]["isError"], true);
    }

    #[test]
    fn modern_tool_results_are_complete() {
        let mut message = modern_request("tools/call", 1);
        message["params"]["name"] = json!("search");
        message["params"]["arguments"] = json!({"query": "moon"});
        let reply = reply(&message);
        assert_eq!(reply["result"]["resultType"], "complete");
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(reply["result"]["content"][0]["text"], "No notes match.");
    }

    #[test]
    fn a_tool_call_without_a_vault_says_what_to_do() {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "list"}});
        let none = || Err("No vault is chosen yet.".to_owned());
        let reply = handle(&none, line.to_string().as_bytes()).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        let text = &reply["result"]["content"][0]["text"];
        assert_eq!(text, "No vault is chosen yet.");
    }
}
