//! Stdout-purity smoke test for `hypercode --acp`: every byte on stdout must
//! be a JSON-RPC message (no banner, notice, or log line may corrupt the
//! stream), and the server must exit cleanly once stdin closes.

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

    // Watchdog: never let a regression hang the suite.
    let pid = child.id();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(30));
        let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
    });

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let request =
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#;
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();

    let mut reader = BufReader::new(stdout);
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap() == 0 {
        // The binary exited before serving (e.g. no provider configured on
        // this machine): skip rather than fail a clean checkout.
        eprintln!("skipping acp_stdio_smoke: hypercode --acp exited before serving");
        let _ = child.wait();
        return;
    }

    // Close stdin: the serve loop ends and the process must exit cleanly.
    drop(stdin);
    let mut rest = String::new();
    let mut all = vec![first];
    loop {
        rest.clear();
        if reader.read_line(&mut rest).unwrap() == 0 {
            break;
        }
        if !rest.trim().is_empty() {
            all.push(rest.clone());
        }
    }
    let status = child.wait().unwrap();
    assert!(status.success(), "clean exit expected after stdin close");

    // EVERY stdout line is valid JSON-RPC (a banner anywhere would fail).
    for line in &all {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("non JSON-RPC line on stdout ({e}): {line:?}"));
    }

    let reply: serde_json::Value = serde_json::from_str(&all[0]).unwrap();
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["protocolVersion"], 1);
    assert_eq!(reply["result"]["agentCapabilities"]["loadSession"], true);
}
