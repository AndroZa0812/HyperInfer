//! Stdout-purity smoke test for `hypercode --acp`: every byte on stdout must be
//! a JSON-RPC message (no banner, notice, or log line may corrupt the stream).

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn acp_stdio_smoke() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hypercode"))
        .arg("--acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn hypercode --acp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let request =
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#;
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();

    // Every stdout line must be valid JSON-RPC: a leading banner would be the
    // first line and fail this parse, which is exactly the regression we pin.
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let reply: serde_json::Value =
        serde_json::from_str(&line).expect("stdout must carry only JSON-RPC");
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["protocolVersion"], 1);
    assert_eq!(reply["result"]["agentCapabilities"]["loadSession"], true);

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}
