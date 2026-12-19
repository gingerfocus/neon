//! Runs the real binary and speaks to it through pipes.

use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

use neon_vault::{NotePath, Vault};
use serde_json::{Value, json};

/// Runs the binary with `args`, writes `input`, closes stdin and waits. Closing
/// stdin first means the server always reaches end of input, so no test can hang.
fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_neon-mcp"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // The server may already have exited, for a bad vault; that is not an error here.
    let _ = stdin.write_all(input);
    drop(stdin);
    child.wait_with_output().unwrap()
}

/// Every stdout line, each parsed as JSON. Panics if one is not JSON.
fn replies(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("stdout holds only JSON"))
        .collect()
}

/// Runs the server on a fresh vault with `lines` as input.
fn exchange(lines: &[Value]) -> (Vec<Value>, Output) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let output = run(&["--vault", folder], input.as_bytes());
    assert!(output.status.success(), "{:?}", output.status);
    (replies(&output), output)
}

fn modern(method: &str, id: u64, params: Value) -> Value {
    let mut params = params.as_object().cloned().unwrap_or_default();
    params.insert(
        "_meta".into(),
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }),
    );
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

#[test]
fn serves_legacy_and_modern_clients_in_order() {
    let (replies, _) = exchange(&[
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}}),
        modern("server/discover", 2, json!({})),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        modern("tools/list", 4, json!({})),
    ]);
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(
        replies[1]["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(replies[1]["result"]["resultType"], "complete");
    assert_eq!(replies[2]["id"], 3);
    assert!(replies[2]["result"].get("ttlMs").is_none());
    assert_eq!(replies[3]["id"], 4);
    assert_eq!(replies[3]["result"]["cacheScope"], "public");
    assert_eq!(replies[3]["result"]["tools"].as_array().unwrap().len(), 6);
}

#[test]
fn a_malformed_line_does_not_stop_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    let output = run(
        &["--vault", folder],
        b"{not json\n\xff\xfe\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n",
    );
    assert!(output.status.success());
    let replies = replies(&output);
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[0]["id"], Value::Null);
    assert_eq!(replies[1]["error"]["code"], -32700);
    assert_eq!(replies[2]["id"], 9);
    assert_eq!(replies[2]["result"], json!({}));
}

#[test]
fn notifications_and_blank_lines_get_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    let output = run(
        &["--vault", folder],
        b"\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n\
          {\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n",
    );
    assert!(output.status.success());
    let replies = replies(&output);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["id"], 5);
}

#[test]
fn search_reads_the_vault_named_on_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(dir.path()).unwrap();
    vault
        .create(&NotePath::new("Orbits.md").unwrap(), "the moon\n")
        .unwrap();
    let input = format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "search", "arguments": {"query": "moon"}}})
    );
    let output = run(&["--vault", dir.path().to_str().unwrap()], input.as_bytes());
    let reply = &replies(&output)[0];
    assert_eq!(reply["result"]["isError"], false);
    assert_eq!(
        reply["result"]["content"][0]["text"],
        "Orbits.md:1: the moon"
    );
}

#[test]
fn help_and_version_print_to_stdout_and_exit_zero() {
    for flag in ["--help", "--version"] {
        let output = run(&[flag], b"");
        assert!(output.status.success(), "{flag}");
        assert!(!output.stdout.is_empty(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn an_unknown_argument_exits_2_with_a_message_on_stderr() {
    let output = run(&["--frobnicate"], b"");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--frobnicate"));
}

#[test]
fn a_vault_that_cannot_be_opened_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-folder");
    std::fs::write(&file, "").unwrap();
    let output = run(&["--vault", file.to_str().unwrap()], b"");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
