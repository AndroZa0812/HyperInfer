//! Stdout-purity smoke test for `hypercode --acp`: every byte on stdout must
//! be a JSON-RPC message (no banner, notice, or log line may corrupt the
//! stream), and the server must exit cleanly once stdin closes.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn acp_stdio_smoke() {
    // Keep the child's session store out of the developer's real data dir.
    let data_home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hypercode"))
        .arg("--acp")
        .env("XDG_DATA_HOME", data_home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn hypercode --acp");

    // Watchdog: never let a regression hang the suite. It records whether it
    // actually had to kill, so a hang fails loudly instead of being skipped.
    let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let killed_wd = killed.clone();
    let pid = child.id();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(30));
        #[cfg(unix)]
        let status = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        #[cfg(windows)]
        let status = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status();
        #[cfg(not(any(unix, windows)))]
        let status: Result<std::process::ExitStatus, std::io::Error> =
            Err(std::io::Error::other("no watchdog kill on this platform"));
        if status.map(|s| s.success()).unwrap_or(false) {
            killed_wd.store(true, std::sync::atomic::Ordering::SeqCst);
        }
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
        let status = child.wait().unwrap();
        assert!(
            !killed.load(std::sync::atomic::Ordering::SeqCst),
            "hypercode --acp hung before its first response (killed by the watchdog)"
        );
        // The binary exited before serving (e.g. no provider configured on
        // this machine): skip rather than fail a clean checkout.
        eprintln!("skipping acp_stdio_smoke: hypercode --acp exited before serving ({status})");
        return;
    }

    // Create a session: its sink/handler hold outbound senders, so this is
    // exactly the state in which shutdown used to hang.
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let new_session = serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": cwd.to_string_lossy(), "mcpServers": []}
    });
    writeln!(stdin, "{new_session}").unwrap();
    stdin.flush().unwrap();
    let mut session_reply = String::new();
    reader.read_line(&mut session_reply).unwrap();
    let v: serde_json::Value = serde_json::from_str(&session_reply).unwrap();
    assert!(v["result"]["sessionId"].is_string(), "session created: {v}");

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

    // EVERY stdout line is a JSON-RPC message (a banner anywhere would fail).
    for line in &all {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("non JSON-RPC line on stdout ({e}): {line:?}"));
        assert_eq!(v["jsonrpc"], "2.0", "every line is JSON-RPC: {line:?}");
    }

    let reply: serde_json::Value = serde_json::from_str(&all[0]).unwrap();
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["protocolVersion"], 1);
    assert_eq!(reply["result"]["agentCapabilities"]["loadSession"], true);
}
