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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

        // Wait for a response with the matching id, but never forever: an
        // unresponsive server must not hang the caller (e.g. CLI exit).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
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
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("no response to request {id} within 2s"));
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

    // initialize hardcodes id 0; internal requests start above it.
    let request_id = AtomicI32::new(1);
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
    // Drain queued diagnostics synchronously before sending: anything in the
    // queue predates this sync, so it can only be stale.
    while server.diagnostics_rx.try_recv().is_ok() {}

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

/// Collect diagnostics with a quiet period and hard cap.
/// Returns None if no batch arrived (not checked).
pub async fn collect_diagnostics(
    server: &mut ServerHandle,
    uri: &lsp_types::Uri,
) -> Option<Vec<lsp_types::Diagnostic>> {
    let quiet = Duration::from_millis(300);
    let cap = Duration::from_millis(1500);
    let start = tokio::time::Instant::now();
    let mut last_batch: Option<Vec<lsp_types::Diagnostic>> = None;
    let mut last_batch_time = start;

    loop {
        let elapsed = start.elapsed();
        if elapsed >= cap {
            break;
        }
        let remaining = cap - elapsed;
        let wait = if last_batch.is_some() {
            let quiet_remaining = last_batch_time.elapsed();
            if quiet_remaining >= quiet {
                break;
            }
            quiet - quiet_remaining
        } else {
            remaining
        };
        let timeout_dur = wait.min(remaining);
        match tokio::time::timeout(timeout_dur, server.next_diagnostics()).await {
            Ok(Some(params)) => {
                // Only batches for the edited document count; a batch for
                // another file must not reset this window's quiet period.
                if params.uri != *uri {
                    continue;
                }
                last_batch = Some(params.diagnostics);
                last_batch_time = tokio::time::Instant::now();
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }

    last_batch
}

/// Format diagnostics for display.
pub fn format_diagnostics(
    server_name: &str,
    path: &Path,
    diags: &[lsp_types::Diagnostic],
) -> String {
    // Filter to ERROR and WARNING only
    let filtered: Vec<&lsp_types::Diagnostic> = diags
        .iter()
        .filter(|d| {
            matches!(
                d.severity,
                Some(lsp_types::DiagnosticSeverity::ERROR)
                    | Some(lsp_types::DiagnosticSeverity::WARNING)
            )
        })
        .collect();

    if filtered.is_empty() {
        return format!("lsp ({}): clean", server_name);
    }

    // Sort by severity (error first), then line
    let mut sorted = filtered.clone();
    sorted.sort_by(|a, b| {
        let sev_a = a.severity.unwrap_or(lsp_types::DiagnosticSeverity::HINT);
        let sev_b = b.severity.unwrap_or(lsp_types::DiagnosticSeverity::HINT);
        sev_a
            .cmp(&sev_b)
            .then_with(|| a.range.start.line.cmp(&b.range.start.line))
    });

    let error_count = sorted
        .iter()
        .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
        .count();
    let warning_count = sorted
        .iter()
        .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::WARNING))
        .count();

    let mut lines = vec![format!(
        "lsp ({}): {} errors, {} warnings",
        server_name, error_count, warning_count
    )];

    let display = sorted.iter().take(10);
    for d in display {
        let sev = match d.severity {
            Some(lsp_types::DiagnosticSeverity::ERROR) => "error",
            Some(lsp_types::DiagnosticSeverity::WARNING) => "warning",
            _ => "info",
        };
        let line = d.range.start.line + 1; // protocol is 0-based; display 1-based
        lines.push(format!(
            "  {}: {} ({}:{})",
            sev,
            d.message,
            path.display(),
            line
        ));
    }

    if sorted.len() > 10 {
        lines.push(format!("  …and {} more", sorted.len() - 10));
    }

    lines.join("\n")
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

// LspManager facade

#[derive(Clone)]
enum ServerState {
    Warming,
    Ready(Arc<tokio::sync::Mutex<ServerHandle>>),
    Failed,
}

/// Pinned server command per language. stdio is the default transport for
/// rust-analyzer and gopls; pyright and typescript-language-server require
/// the explicit --stdio flag.
fn default_command(lang: Language) -> (String, Vec<String>, Vec<(String, String)>) {
    match lang {
        Language::Rust => ("rust-analyzer".to_string(), vec![], vec![]),
        Language::Python => (
            "pyright-langserver".to_string(),
            vec!["--stdio".to_string()],
            vec![],
        ),
        Language::TypeScript => (
            "typescript-language-server".to_string(),
            vec!["--stdio".to_string()],
            vec![],
        ),
        Language::Go => ("gopls".to_string(), vec![], vec![]),
    }
}

/// Per-session LSP manager that lazily spawns language servers.
/// Per-instance mock server injection for tests: argv plus child-only env.
#[cfg(test)]
type TestCommand = (Vec<String>, Vec<(String, String)>);

pub struct LspManager {
    workspace_root: PathBuf,
    servers: Arc<std::sync::Mutex<HashMap<Language, ServerState>>>,
    enabled: bool,
    /// Test injection: per-language argv overrides
    #[cfg(test)]
    test_commands: Arc<std::sync::Mutex<HashMap<Language, TestCommand>>>,
}

impl LspManager {
    /// Create a new LspManager for the given workspace root.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            servers: Arc::new(std::sync::Mutex::new(HashMap::new())),
            // Env is checked by the caller via enabled(); reading it here would
            // race parallel tests that flip HYPERCODE_NO_LSP.
            enabled: true,
            #[cfg(test)]
            test_commands: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    /// Check if LSP is enabled (not disabled by HYPERCODE_NO_LSP=1).
    pub fn enabled() -> bool {
        std::env::var("HYPERCODE_NO_LSP")
            .map(|v| v != "1")
            .unwrap_or(true)
    }

    /// Touch a file: spawn server if needed, never waits, never errors.
    pub async fn touch(&self, path: &Path) {
        if !self.enabled {
            return;
        }
        let (lang, _lang_id) = match language_for_path(path) {
            Some(x) => x,
            None => return,
        };
        // Non-blocking: ensure_server only kicks a background handshake off.
        let _ = self.ensure_server(lang);
    }

    /// Get diagnostics for an edit. Returns None if not checked.
    pub async fn diagnostics_for_edit(&self, path: &Path, new_text: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let (lang, lang_id) = match language_for_path(path) {
            Some(x) => x,
            None => return None,
        };
        let uri = match file_uri(path) {
            Some(u) => u,
            None => return None,
        };

        // Ensure server is ready
        let handle = match self.ensure_server(lang) {
            Some(h) => h,
            None => return None,
        };

        let mut server = handle.lock().await;

        // Open or change the document. Versions must advance monotonically:
        // the stale-batch filter discards v < current, so a repeated version
        // would let an old batch through (LSP forbids regressions too).
        let version = server.get_version(&uri).await + 1;
        if open_or_change(&mut server, &uri, lang_id, new_text, version)
            .await
            .is_err()
        {
            // The server is dead mid-session: settle the state now so later
            // edits are silent immediately instead of retrying a dead handle.
            if let Ok(mut servers) = self.servers.lock() {
                servers.insert(lang, ServerState::Failed);
            }
            return None;
        }

        // Collect diagnostics
        let diags = match collect_diagnostics(&mut server, &uri).await {
            Some(d) => d,
            None => return None,
        };

        // Format and return
        let name = match lang {
            Language::Rust => "rust-analyzer",
            Language::Python => "pyright",
            Language::TypeScript => "tsserver",
            Language::Go => "gopls",
        };
        Some(format_diagnostics(name, path, &diags))
    }

    /// Test-only: wait until a language's server is Ready (or failed).
    #[cfg(test)]
    pub async fn wait_until_ready(&self, lang: Language, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            {
                let servers = self.servers.lock().unwrap();
                match servers.get(&lang) {
                    Some(ServerState::Ready(_)) => return true,
                    Some(ServerState::Failed) => return false,
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// Shutdown all servers gracefully.
    pub async fn shutdown(&self) {
        // Snapshot the ready handles, then release the map guard BEFORE any
        // await (a std MutexGuard must never be held across an await point).
        let handles: Vec<Arc<tokio::sync::Mutex<ServerHandle>>> = {
            let servers = self.servers.lock().unwrap();
            servers
                .values()
                .filter_map(|state| match state {
                    ServerState::Ready(handle) => Some(handle.clone()),
                    _ => None,
                })
                .collect()
        };
        for handle in handles {
            let server = handle.lock().await;
            let _ = server.request("shutdown", serde_json::Value::Null).await;
            let _ = server.notify("exit", serde_json::Value::Null).await;
        }
        // A post-shutdown edit must see Failed (silence), not a dead server.
        if let Ok(mut servers) = self.servers.lock() {
            for state in servers.values_mut() {
                if matches!(state, ServerState::Ready(_) | ServerState::Warming) {
                    *state = ServerState::Failed;
                }
            }
        }
    }

    fn ensure_server(&self, lang: Language) -> Option<Arc<tokio::sync::Mutex<ServerHandle>>> {
        // One atomic lock-check-insert: concurrent touches cannot double-spawn.
        {
            let mut servers = self.servers.lock().unwrap();
            match servers.get(&lang) {
                Some(ServerState::Ready(handle)) => return Some(handle.clone()),
                // Warming: in flight. Failed: cached for the session (no retry storms).
                Some(ServerState::Warming) | Some(ServerState::Failed) => return None,
                _ => {
                    servers.insert(lang, ServerState::Warming);
                }
            }
        }

        // Build the command without touching the network or the child.
        #[cfg(test)]
        let (binary, args, env) = {
            let cmds = self.test_commands.lock().unwrap();
            if let Some((argv, child_env)) = cmds.get(&lang) {
                (argv[0].clone(), argv[1..].to_vec(), child_env.clone())
            } else {
                default_command(lang)
            }
        };
        #[cfg(not(test))]
        let (binary, args, env) = default_command(lang);

        let opts = SpawnOptions {
            binary: binary.into(),
            args,
            env,
        };

        // Spawn the handshake in the background: the caller never waits for it.
        if tokio::runtime::Handle::try_current().is_err() {
            // No runtime to spawn on: fail closed rather than leave Warming set.
            if let Ok(mut state) = self.servers.lock() {
                state.insert(lang, ServerState::Failed);
            }
            return None;
        }
        let servers = self.servers.clone();
        let workspace_root = self.workspace_root.clone();
        tokio::spawn(async move {
            // If this task is cancelled or panics mid-handshake, the language
            // must not stay "warming" forever: the guard records Failed.
            struct WarmingGuard {
                servers: Arc<std::sync::Mutex<HashMap<Language, ServerState>>>,
                lang: Language,
                settled: bool,
            }
            impl Drop for WarmingGuard {
                fn drop(&mut self) {
                    if !self.settled {
                        if let Ok(mut s) = self.servers.lock() {
                            s.insert(self.lang, ServerState::Failed);
                        }
                    }
                }
            }
            let mut guard = WarmingGuard {
                servers: servers.clone(),
                lang,
                settled: false,
            };
            match spawn_server_with(lang, &workspace_root, opts).await {
                Ok(server) => {
                    if let Ok(mut s) = servers.lock() {
                        // Only count if nobody settled the state meanwhile
                        // (shutdown marks entries Failed).
                        if matches!(s.get(&lang), Some(ServerState::Warming)) {
                            s.insert(
                                lang,
                                ServerState::Ready(Arc::new(tokio::sync::Mutex::new(server))),
                            );
                        }
                    }
                }
                Err(_) => {
                    if let Ok(mut s) = servers.lock() {
                        s.insert(lang, ServerState::Failed);
                    }
                }
            }
            guard.settled = true;
        });
        None
    }
}

#[cfg(test)]
impl LspManager {
    /// Test builder: override server command for a language.
    pub fn with_server_command(
        self,
        lang: Language,
        argv: Vec<String>,
        child_env: Vec<(String, String)>,
    ) -> Self {
        self.test_commands
            .lock()
            .unwrap()
            .insert(lang, (argv, child_env));
        self
    }

    /// Test builder: override enabled state.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}
