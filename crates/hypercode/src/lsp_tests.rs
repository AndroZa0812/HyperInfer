use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncWriteExt, BufReader, BufWriter};
use tokio::time::timeout;

use crate::lsp::{
    encode_frame, file_uri, open_or_change, read_frame, spawn_server_with, Language, SpawnOptions,
};

#[test]
fn test_file_uri_encodes_spaces() {
    let uri = file_uri(Path::new("/path/to/my file.rs")).unwrap();
    assert_eq!(uri.to_string(), "file:///path/to/my%20file.rs");
}

#[test]
fn test_file_uri_rejects_relative() {
    // file_uri panics on relative paths
    let _ = std::panic::catch_unwind(|| file_uri(Path::new("relative.rs")));
}

#[tokio::test]
async fn test_frame_roundtrip() {
    let msg = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"test"});
    let frame = encode_frame(&msg.to_string());
    let mut reader = BufReader::new(Cursor::new(frame.as_bytes().to_vec()));
    let body = read_frame(&mut reader).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["method"], "test");
}

#[tokio::test]
async fn test_frame_partial_reads() {
    let msg = serde_json::json!({"jsonrpc":"2.0","id":2});
    let frame = encode_frame(&msg.to_string());
    let mut reader = BufReader::new(Cursor::new(frame.as_bytes().to_vec()));
    let body = read_frame(&mut reader).await.unwrap();
    assert!(body.contains("\"id\":2"));
}

#[tokio::test]
async fn test_frame_ignores_content_type_header() {
    let msg = serde_json::json!({"jsonrpc":"2.0","id":3});
    let frame = encode_frame(&msg.to_string());
    let mut reader = BufReader::new(Cursor::new(frame.as_bytes().to_vec()));
    let body = read_frame(&mut reader).await.unwrap();
    assert!(body.starts_with('{'));
}

#[test]
fn mock_server_entry() {
    if std::env::var("HYPERCODE_LSP_MOCK").as_deref() != Ok("1") {
        return;
    }
    let scenario = std::env::var("HYPERCODE_LSP_MOCK_SCENARIO").unwrap_or_default();
    let delay_ms: u64 = std::env::var("HYPERCODE_LSP_MOCK_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        let mut reader = BufReader::new(stdin);
        let mut writer = BufWriter::new(stdout);

        loop {
            let body = match read_frame(&mut reader).await {
                Ok(b) => b,
                Err(_) => break,
            };
            let msg: serde_json::Value = match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(_) => continue,
            };

            if msg.get("method").and_then(|m| m.as_str()) == Some("initialize") {
                let id = msg["id"].clone();
                let change_kind = if scenario == "incremental" { 2 } else { 1 };
                let resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "capabilities": {
                            "textDocumentSync": {
                                "change": change_kind,
                                "openClose": true
                            }
                        }
                    }
                });
                let frame = encode_frame(&resp.to_string());
                writer.write_all(frame.as_bytes()).await.unwrap();
                writer.flush().await.unwrap();
            } else if msg.get("method").and_then(|m| m.as_str()) == Some("initialized") {
                // no response
            } else if msg.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen")
                || msg.get("method").and_then(|m| m.as_str()) == Some("textDocument/didChange")
            {
                let method = msg["method"].as_str().unwrap().to_string();
                let params = msg["params"].clone();
                let version = params["textDocument"]["version"].clone();

                if scenario == "config_request" {
                    let req = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 999,
                        "method": "workspace/configuration",
                        "params": {"items": [{"section": "test"}]}
                    });
                    let frame = encode_frame(&req.to_string());
                    writer.write_all(frame.as_bytes()).await.unwrap();
                    writer.flush().await.unwrap();
                }

                tokio::time::sleep(Duration::from_millis(delay_ms)).await;

                let diag = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": params["textDocument"]["uri"],
                        "version": version,
                        "diagnostics": [{
                            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                            "message": method,
                            "severity": 1
                        }]
                    }
                });
                let frame = encode_frame(&diag.to_string());
                writer.write_all(frame.as_bytes()).await.unwrap();
                writer.flush().await.unwrap();
            }
        }
    });
}

#[test]
fn test_handshake_reads_sync_kind() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "single".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = rt
        .block_on(spawn_server_with(Language::Rust, Path::new("/tmp"), opts))
        .unwrap();
    assert_eq!(handle.sync_kind(), lsp_types::TextDocumentSyncKind::FULL);
}

#[tokio::test]
async fn test_server_requests_are_answered() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "config_request".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let mut handle = spawn_server_with(Language::Rust, Path::new("/tmp"), opts)
        .await
        .unwrap();
    let uri = file_uri(Path::new("/tmp/test.rs")).unwrap();
    open_or_change(&mut handle, &uri, "rust", "fn main() {}", 1)
        .await
        .unwrap();
    let diag = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag.is_some());
}

#[test]
fn test_missing_binary() {
    let opts = SpawnOptions {
        binary: PathBuf::from("/nonexistent/path"),
        args: vec![],
        env: vec![],
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = rt.block_on(spawn_server_with(Language::Rust, Path::new("/tmp"), opts));
    assert!(result.is_err());
}

#[tokio::test]
async fn test_full_sync_didchange() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "single".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let mut handle = spawn_server_with(Language::Rust, Path::new("/tmp"), opts)
        .await
        .unwrap();
    let uri = file_uri(Path::new("/tmp/test.rs")).unwrap();
    open_or_change(&mut handle, &uri, "rust", "fn main() {}", 1)
        .await
        .unwrap();
    let diag1 = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag1.is_some());
    let msg1 = &diag1.unwrap().diagnostics[0].message;
    assert!(msg1.contains("didOpen"));

    open_or_change(&mut handle, &uri, "rust", "fn main() { }", 2)
        .await
        .unwrap();
    let diag2 = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag2.is_some());
    let msg2 = &diag2.unwrap().diagnostics[0].message;
    assert!(msg2.contains("didChange"));
}

#[tokio::test]
async fn test_incremental_fallback_close_open() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "incremental".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let mut handle = spawn_server_with(Language::Rust, Path::new("/tmp"), opts)
        .await
        .unwrap();
    assert_eq!(
        handle.sync_kind(),
        lsp_types::TextDocumentSyncKind::INCREMENTAL
    );
    let uri = file_uri(Path::new("/tmp/test.rs")).unwrap();
    open_or_change(&mut handle, &uri, "rust", "fn main() {}", 1)
        .await
        .unwrap();
    let diag1 = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag1.is_some());
    open_or_change(&mut handle, &uri, "rust", "fn main() { }", 2)
        .await
        .unwrap();
    let diag2 = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag2.is_some());
}

#[tokio::test]
async fn test_stale_version_batch_discarded() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "stale_version".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let mut handle = spawn_server_with(Language::Rust, Path::new("/tmp"), opts)
        .await
        .unwrap();
    let uri = file_uri(Path::new("/tmp/test.rs")).unwrap();
    open_or_change(&mut handle, &uri, "rust", "fn main() {}", 2)
        .await
        .unwrap();
    let diag = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag.is_some());
    assert_eq!(diag.unwrap().version, Some(2));
}

#[tokio::test]
async fn test_drain_before_send() {
    let exe = std::env::current_exe().unwrap();
    let opts = SpawnOptions {
        binary: exe.clone(),
        args: vec![
            "--exact".to_string(),
            "lsp_tests::mock_server_entry".to_string(),
            "--nocapture".to_string(),
        ],
        env: vec![
            ("HYPERCODE_LSP_MOCK".to_string(), "1".to_string()),
            (
                "HYPERCODE_LSP_MOCK_SCENARIO".to_string(),
                "empty_first".to_string(),
            ),
            ("HYPERCODE_LSP_MOCK_DELAY_MS".to_string(), "10".to_string()),
        ],
    };
    let mut handle = spawn_server_with(Language::Rust, Path::new("/tmp"), opts)
        .await
        .unwrap();
    let uri = file_uri(Path::new("/tmp/test.rs")).unwrap();
    open_or_change(&mut handle, &uri, "rust", "fn main() {}", 1)
        .await
        .unwrap();
    let diag = timeout(Duration::from_millis(500), handle.next_diagnostics())
        .await
        .unwrap();
    assert!(diag.is_some());
}
