//! LSP diagnostics feedback loop.
//!
//! Spawns language servers, manages the JSON-RPC stdio protocol, and collects
//! publishDiagnostics notifications into a bounded-window push collection.
//!
//! Protocol details:
//! - JSON-RPC 2.0 over stdio with Content-Length framing
//! - Full text document sync (didChange with full content)
//! - Incremental fallback (didClose + didOpen) for servers that require it
//! - Stale-batch hygiene: discard diagnostic batches with version < current

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use lsp_types::{
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    InitializeParams, InitializedParams, PublishDiagnosticsParams, TextDocumentIdentifier,
    TextDocumentItem, TextDocumentSyncKind, VersionedTextDocumentIdentifier,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{timeout, Duration};

/// Supported languages for LSP diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    TypeScript,
    Go,
}

/// Resolve the language and LSP language ID for a file path.
pub fn language_for_path(path: &Path) -> Option<(Language, &'static str)> {
    let ext = path.extension()?.to_str()?;
    match ext {
        "rs" => Some((Language::Rust, "rust")),
        "py" => Some((Language::Python, "python")),
        "ts" => Some((Language::TypeScript, "typescript")),
        "tsx" => Some((Language::TypeScript, "typescriptreact")),
        "js" => Some((Language::TypeScript, "javascript")),
        "jsx" => Some((Language::TypeScript, "javascriptreact")),
        "go" => Some((Language::Go, "go")),
        _ => None,
    }
}

/// Get the LSP language ID string for a language.
pub fn language_id_for_path(path: &Path) -> Option<&'static str> {
    language_for_path(path).map(|(_, id)| id)
}

/// Convert a file path to a file:// URI string.
pub fn file_uri(path: &Path) -> Option<lsp_types::Uri> {
    let url = url::Url::from_file_path(path).ok()?;
    let uri_str = url.to_string();
    lsp_types::Uri::from_str(&uri_str).ok()
}

/// Encode a JSON-RPC message with Content-Length framing.
pub fn encode_frame(body: &str) -> String {
    let body_bytes = body.as_bytes();
    let len = body_bytes.len();
    format!("Content-Length: {len}\r\n\r\n{body}")
}

/// Parse the Content-Length header from a JSON-RPC frame header.
fn parse_content_length(header: &str) -> Option<usize> {
    for line in header.lines() {
        let line = line.trim();
        if line.to_lowercase().starts_with("content-length:") {
            let value = line.split_once(':')?.1.trim().parse::<usize>().ok()?;
            return Some(value);
        }
    }
    None
}

/// Read a single JSON-RPC frame from the reader.
///
/// Reads the header lines until an empty line, parses Content-Length,
/// then reads exactly that many bytes for the body.
pub async fn read_frame<R: tokio::io::AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<String, std::io::Error> {
    let mut header = String::new();
    loop {
        let mut line = String::new();
        let bytes_read = reader.read_line(&mut line).await?;
        if bytes_read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected EOF while reading header",
            ));
        }
        if line == "\r\n" || line == "\n" {
            // Blank line: end of headers only if we actually have a
            // Content-Length. Stray blank lines (harness noise, keepalive
            // newlines) are skipped instead of aborting the frame.
            if parse_content_length(&header).is_some() {
                break;
            }
            continue;
        }
        header.push_str(&line);
    }

    let content_length = parse_content_length(&header).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing or invalid Content-Length header",
        )
    })?;

    let mut body = vec![0u8; content_length];
    let mut total_read = 0;
    while total_read < content_length {
        let read = reader.read(&mut body[total_read..]).await?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected EOF while reading body",
            ));
        }
        total_read += read;
    }

    String::from_utf8(body).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid UTF-8: {e}"),
        )
    })
}

/// Find the LSP server binary for a language by probing PATH.
pub fn find_binary(language: Language) -> Option<PathBuf> {
    let binary_name = match language {
        Language::Rust => "rust-analyzer",
        Language::Python => "pyright-langserver",
        Language::TypeScript => "typescript-language-server",
        Language::Go => "gopls",
    };

    let path_env = std::env::var("PATH").ok()?;
    let separator = if cfg!(windows) { ';' } else { ':' };

    for dir in path_env.split(separator) {
        let candidate = Path::new(dir).join(binary_name);
        if candidate.exists() {
            return Some(candidate);
        }
    }

    None
}

/// Error types for LSP server spawning.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    #[error("binary not found for language")]
    BinaryNotFound,
    #[error("failed to spawn process: {0}")]
    SpawnFailed(std::io::Error),
    #[error("handshake timeout")]
    HandshakeTimeout,
    #[error("handshake failed: {0}")]
    HandshakeFailed(String),
}

/// Handle to a running LSP server.
pub struct ServerHandle {
    /// Kept alive so kill_on_drop tears the server down with the handle.
    #[allow(dead_code)]
    child: Child,
    writer: Arc<tokio::sync::Mutex<tokio::io::BufWriter<tokio::process::ChildStdin>>>,
    #[allow(dead_code)] // aborted implicitly at drop; a later wave may join it
    reader_task: tokio::task::JoinHandle<()>,
    sync_kind: TextDocumentSyncKind,
    request_id: AtomicI32,
    /// Channel to send JSON-RPC requests and receive responses.
    #[allow(dead_code)] // response plumbing lands in a later wave
    request_tx: mpsc::Sender<serde_json::Value>,
    /// Channel to receive JSON-RPC responses.
    response_rx: watch::Receiver<Option<serde_json::Value>>,
    /// Channel to receive publishDiagnostics notifications.
    diagnostics_rx: mpsc::Receiver<PublishDiagnosticsParams>,
    /// Current document versions for stale-batch hygiene.
    versions: Arc<tokio::sync::Mutex<HashMap<lsp_types::Uri, i32>>>,
}

impl ServerHandle {
    /// Get the text document sync kind declared by the server.
    pub fn sync_kind(&self) -> lsp_types::TextDocumentSyncKind {
        self.sync_kind
    }

    /// Send a JSON-RPC request and wait for the response.
    #[allow(dead_code)] // response plumbing lands in a later wave
    async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.request_id.fetch_add(1, Ordering::SeqCst);
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        let mut writer = self.writer.lock().await;
        let frame = encode_frame(&request.to_string());
        writer
            .write_all(frame.as_bytes())
            .await
            .map_err(|e| format!("write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("flush failed: {e}"))?;

        // Wait for response with matching id
        loop {
            let response = self.response_rx.borrow().clone();
            if let Some(resp) = response {
                if resp.get("id").and_then(|v| v.as_i64()) == Some(id as i64) {
                    if let Some(error) = resp.get("error") {
                        return Err(format!("JSON-RPC error: {error}"));
                    }
                    return Ok(resp["result"].clone());
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Send a JSON-RPC notification (no response expected).
    async fn notify(&self, method: &str, params: serde_json::Value) -> Result<(), String> {
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });

        let mut writer = self.writer.lock().await;
        let frame = encode_frame(&notification.to_string());
        writer
            .write_all(frame.as_bytes())
            .await
            .map_err(|e| format!("write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("flush failed: {e}"))?;
        Ok(())
    }

    /// Get the next diagnostics notification.
    pub async fn next_diagnostics(&mut self) -> Option<PublishDiagnosticsParams> {
        self.diagnostics_rx.recv().await
    }

    /// Set the current version for a document.
    pub async fn set_version(&self, uri: &lsp_types::Uri, version: i32) {
        let mut versions = self.versions.lock().await;
        versions.insert(uri.clone(), version);
    }

    /// Get the current version for a document.
    pub async fn get_version(&self, uri: &lsp_types::Uri) -> i32 {
        let versions = self.versions.lock().await;
        versions.get(uri).copied().unwrap_or(0)
    }
}

/// Spawn an LSP server and complete the initialize handshake.
pub async fn spawn_server(
    language: Language,
    workspace_root: &Path,
) -> Result<ServerHandle, SpawnError> {
    let binary = find_binary(language).ok_or(SpawnError::BinaryNotFound)?;
    let args: Vec<String> = match language {
        Language::Python | Language::TypeScript => vec!["--stdio".to_string()],
        Language::Rust | Language::Go => vec![],
    };
    spawn_server_with(
        language,
        workspace_root,
        SpawnOptions {
            binary,
            args,
            env: vec![],
        },
    )
    .await
}

/// Options for spawning an LSP server with custom binary and arguments.
pub struct SpawnOptions {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Spawn an LSP server with custom options.
pub async fn spawn_server_with(
    _language: Language,
    workspace_root: &Path,
    opts: SpawnOptions,
) -> Result<ServerHandle, SpawnError> {
    let mut cmd = Command::new(&opts.binary);
    cmd.args(&opts.args);
    cmd.envs(opts.env);
    cmd.current_dir(workspace_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(SpawnError::SpawnFailed)?;
    let stdin = child.stdin.take().ok_or(SpawnError::BinaryNotFound)?;
    let stdout = child.stdout.take().ok_or(SpawnError::BinaryNotFound)?;

    let writer = Arc::new(tokio::sync::Mutex::new(tokio::io::BufWriter::new(stdin)));
    let reader = BufReader::new(stdout);

    let request_id = AtomicI32::new(0);
    let (request_tx, _request_rx) = mpsc::channel::<serde_json::Value>(64);
    let (response_tx, mut response_rx) = watch::channel::<Option<serde_json::Value>>(None);
    let response_tx_clone = response_tx.clone();
    let (diagnostics_tx, diagnostics_rx) = mpsc::channel::<PublishDiagnosticsParams>(64);
    let versions = Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    #[allow(deprecated)]
    // root_uri kept for broad server compatibility; workspace_folders is the modern alternative
    let initialize_params = InitializeParams {
        process_id: Some(std::process::id() as u32),
        root_uri: file_uri(workspace_root),
        capabilities: lsp_types::ClientCapabilities::default(),
        ..Default::default()
    };

    let init_request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": initialize_params
    });

    {
        let mut w = writer.lock().await;
        let frame = encode_frame(&init_request.to_string());
        w.write_all(frame.as_bytes())
            .await
            .map_err(|e| SpawnError::HandshakeFailed(e.to_string()))?;
        w.flush()
            .await
            .map_err(|e| SpawnError::HandshakeFailed(e.to_string()))?;
    }

    let reader_writer = writer.clone();
    let reader_versions = versions.clone();
    let reader_task = tokio::spawn(async move {
        let mut reader = reader;
        #[allow(clippy::while_let_loop)] // the match keeps the Err(_) => break arm explicit
        loop {
            match read_frame(&mut reader).await {
                Ok(body) => {
                    let msg: serde_json::Value = match serde_json::from_str(&body) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    if msg.get("id").is_some() && msg.get("method").is_none() {
                        let _ = response_tx_clone.send_replace(Some(msg));
                        continue;
                    }

                    if let Some(method) = msg.get("method").and_then(|v| v.as_str()) {
                        if method == "textDocument/publishDiagnostics" {
                            if let Ok(params) = serde_json::from_value::<PublishDiagnosticsParams>(
                                msg["params"].clone(),
                            ) {
                                if let Some(v) = params.version {
                                    let current = {
                                        let vers = reader_versions.lock().await;
                                        vers.get(&params.uri).copied().unwrap_or(0)
                                    };
                                    if v < current {
                                        continue;
                                    }
                                }
                                let _ = diagnostics_tx.send(params).await;
                            }
                        }
                    }

                    if msg.get("id").is_some() && msg.get("method").is_some() {
                        let id = msg["id"].clone();
                        let method = msg["method"].as_str().unwrap_or("");

                        let result = if method == "workspace/configuration" {
                            let items = msg["params"]["items"]
                                .as_array()
                                .map(|arr| arr.len())
                                .unwrap_or(0);
                            let nulls: Vec<serde_json::Value> =
                                (0..items).map(|_| serde_json::Value::Null).collect();
                            serde_json::json!(nulls)
                        } else {
                            serde_json::Value::Null
                        };

                        let response = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": result
                        });

                        let frame = encode_frame(&response.to_string());
                        let mut w = reader_writer.lock().await;
                        let _ = w.write_all(frame.as_bytes()).await;
                        let _ = w.flush().await;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let init_response = timeout(Duration::from_secs(10), async {
        loop {
            let response = response_rx.borrow().clone();
            if let Some(resp) = response {
                if resp.get("id").and_then(|v| v.as_i64()) == Some(0) {
                    return resp;
                }
            }
            let _ = response_rx.changed().await;
        }
    })
    .await
    .map_err(|_| SpawnError::HandshakeTimeout)?;

    let sync_kind = init_response
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .and_then(|c| c.get("textDocumentSync"))
        .map(|sync| {
            if sync.is_object() {
                sync.get("change").and_then(|v| v.as_u64()).unwrap_or(1)
            } else {
                sync.as_u64().unwrap_or(1)
            }
        })
        .map(|k| match k {
            1 => TextDocumentSyncKind::FULL,
            2 => TextDocumentSyncKind::INCREMENTAL,
            _ => TextDocumentSyncKind::FULL,
        })
        .unwrap_or(TextDocumentSyncKind::FULL);

    let initialized = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialized",
        "params": InitializedParams {}
    });
    {
        let mut w = writer.lock().await;
        let frame = encode_frame(&initialized.to_string());
        w.write_all(frame.as_bytes())
            .await
            .map_err(|e| SpawnError::HandshakeFailed(e.to_string()))?;
        w.flush()
            .await
            .map_err(|e| SpawnError::HandshakeFailed(e.to_string()))?;
    }

    Ok(ServerHandle {
        child,
        writer,
        reader_task,
        sync_kind,
        request_id,
        request_tx,
        response_rx,
        diagnostics_rx,
        versions,
    })
}

/// Open or change a document in the LSP server.
///
/// Takes `&mut ServerHandle` because it drains stale diagnostics from the
/// channel before sending the new sync notification.
pub async fn open_or_change(
    server: &mut ServerHandle,
    uri: &lsp_types::Uri,
    language_id: &str,
    text: &str,
    version: i32,
) -> Result<(), String> {
    // Drain stale diagnostics for this URI before sending
    loop {
        match tokio::time::timeout(Duration::from_millis(1), server.diagnostics_rx.recv()).await {
            Ok(Some(params)) if params.uri == *uri => {
                // Discard stale batch
                continue;
            }
            _ => break,
        }
    }

    // Check if this is the first sync for this URI (versions map doubles as opened-set)
    let already_opened = {
        let vers = server.versions.lock().await;
        vers.contains_key(uri)
    };

    server.set_version(uri, version).await;

    if server.sync_kind == TextDocumentSyncKind::FULL {
        if already_opened {
            // Full sync: send didChange with full content
            let params = DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version,
                },
                content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: text.to_string(),
                }],
            };
            server
                .notify(
                    "textDocument/didChange",
                    serde_json::to_value(params).unwrap(),
                )
                .await
        } else {
            // First sync: send didOpen
            let open_params = DidOpenTextDocumentParams {
                text_document: TextDocumentItem::new(
                    uri.clone(),
                    language_id.to_string(),
                    version,
                    text.to_string(),
                ),
            };
            server
                .notify(
                    "textDocument/didOpen",
                    serde_json::to_value(open_params).unwrap(),
                )
                .await
        }
    } else {
        // Incremental fallback: didClose + didOpen
        let close_params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
        };
        server
            .notify(
                "textDocument/didClose",
                serde_json::to_value(close_params).unwrap(),
            )
            .await?;

        let open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem::new(
                uri.clone(),
                language_id.to_string(),
                version,
                text.to_string(),
            ),
        };
        server
            .notify(
                "textDocument/didOpen",
                serde_json::to_value(open_params).unwrap(),
            )
            .await
    }
}

/// Close a document in the LSP server.
pub async fn close_document(server: &ServerHandle, uri: &lsp_types::Uri) -> Result<(), String> {
    let params = DidCloseTextDocumentParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
    };
    server
        .notify(
            "textDocument/didClose",
            serde_json::to_value(params).unwrap(),
        )
        .await
}
