//! Runs the real binary and speaks to it through pipes.

use std::{
    io::{BufRead as _, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

use neon_vault::{NotePath, Vault};
use serde_json::{Value, json};

/// The binary as it runs for a user with this home folder.
fn server(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_neon-mcp"));
    command
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        // Where the account of whoever runs the tests would be found.
        .env_remove("XDG_STATE_HOME")
        .env_remove("KAMIO_TOKEN");
    command
}

/// Saves `vault` as the app does when the user chooses it.
fn choose(home: &Path, vault: &Path) {
    let folder = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Neon")
    } else {
        home.join(".config/neon")
    };
    std::fs::create_dir_all(&folder).unwrap();
    let settings = json!({"vim": true, "vault": vault});
    std::fs::write(folder.join("settings.json"), settings.to_string()).unwrap();
}

/// Runs the binary with `args`, writes `input`, closes stdin and waits. Closing
/// stdin first means the server always reaches end of input, so no test can hang.
fn run(home: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = server(home)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // The server may already have exited, for a bad argument; that is not an error here.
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

/// Runs the server for a user who has not chosen a vault, with `lines` as input.
fn exchange(lines: &[Value]) -> (Vec<Value>, Output) {
    let dir = tempfile::tempdir().unwrap();
    let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let output = run(dir.path(), &[], input.as_bytes());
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
    assert_eq!(replies[3]["result"]["tools"].as_array().unwrap().len(), 15);
}

#[test]
fn a_malformed_line_does_not_stop_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[],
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
    let output = run(
        dir.path(),
        &[],
        b"\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n\
          {\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n",
    );
    assert!(output.status.success());
    let replies = replies(&output);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["id"], 5);
}

/// What `search` for "moon" answers, and whether it is an error.
fn search(home: &Path) -> (String, bool) {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "search", "arguments": {"query": "moon"}}});
    let output = run(home, &[], format!("{call}\n").as_bytes());
    let result = replies(&output)[0]["result"].clone();
    let text = result["content"][0]["text"].as_str().unwrap().to_owned();
    (text, result["isError"] == true)
}

#[test]
fn it_serves_the_vault_saved_by_the_app_and_never_makes_one() {
    let home = tempfile::tempdir().unwrap();
    let (text, failed) = search(home.path());
    assert!(failed && text.contains("No vault is chosen"), "{text}");

    let folder = home.path().join("Notes");
    choose(home.path(), &folder);
    let (text, failed) = search(home.path());
    assert!(failed && text.contains("not there now"), "{text}");
    assert!(!folder.exists() && !home.path().join("Neon").exists());

    let vault = Vault::open(&folder).unwrap();
    vault
        .create(&NotePath::new("Orbits.md").unwrap(), "the moon\n")
        .unwrap();
    assert_eq!(
        search(home.path()),
        ("Orbits.md:1: the moon".to_owned(), false)
    );
}

#[test]
fn publish_without_an_account_saves_the_note_and_says_it_is_only_here() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("Notes");
    let vault = Vault::open(&folder).unwrap();
    choose(home.path(), &folder);
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "publish", "arguments":
            {"title": "Report", "body": "Done.", "agent": "Claude"}}});
    let output = run(home.path(), &[], format!("{call}\n").as_bytes());
    let result = replies(&output)[0]["result"].clone();
    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("saved only on this computer"), "{text}");
    assert!(text.contains("not signed in to Kamio"), "{text}");
    assert_eq!(vault.inbox().unwrap().len(), 1);
}

#[test]
fn a_running_server_follows_the_user_to_another_vault() {
    let home = tempfile::tempdir().unwrap();
    let mut child = server(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for name in ["One", "Two"] {
        let folder = home.path().join(name);
        let vault = Vault::open(&folder).unwrap();
        let note = NotePath::new(format!("{name}.md")).unwrap();
        vault.create(&note, "the moon\n").unwrap();
        choose(home.path(), &folder);
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "search", "arguments": {"query": "moon"}}});
        writeln!(stdin, "{call}").unwrap();
        let reply = lines.next().unwrap().unwrap();
        assert!(reply.contains(&format!("{name}.md:1")), "{reply}");
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn help_and_version_print_to_stdout_and_exit_zero() {
    for flag in ["--help", "--version"] {
        let output = run(Path::new("/"), &[flag], b"");
        assert!(output.status.success(), "{flag}");
        assert!(!output.stdout.is_empty(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn an_unknown_argument_exits_2_with_a_message_on_stderr() {
    for argument in ["--frobnicate", "--vault"] {
        let output = run(Path::new("/"), &[argument, "x"], b"");
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(argument));
    }
}
