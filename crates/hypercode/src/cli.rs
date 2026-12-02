//! Terminal UI, CLI argument parsing, interactive approval prompt, and REPL loop for `hypercode`.

use crate::a2a::A2aServer;
use crate::agent::{
    Agent, AgentConfig, AgentError, AgentEvent, ApprovalHandler, ApprovalMode, EventSink,
};
use crate::config::{
    build_client_from_effective, resolve_effective_config, CliConfigOverrides, ConfigStore,
};
use crate::context::WorkspaceContext;
use crate::output_filter::OutputFilterConfig;
use crate::sandbox::{HostRunner, OpenShellRunner};
use crate::tool::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::ToolCall;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Configuration subcommand variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigCommand {
    List,
    Set { key: String, value: String },
    Unset { key: String },
    Path,
}

/// Parsed command-line options for the `hypercode` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    pub model: Option<String>,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub prompt: Option<String>,
    pub workspace: PathBuf,
    pub approval_mode: ApprovalMode,
    pub approval_mode_explicit: bool,
    pub openshell_sandbox: Option<String>,
    pub local_url: Option<String>,
    pub max_steps: usize,
    pub a2a_port: Option<u16>,
    pub a2a_stdio: bool,
    pub web_port: Option<u16>,
    pub web_token: Option<String>,
    pub web_no_open: bool,
    pub show_help: bool,
    pub use_rtk: bool,
    pub config_command: Option<ConfigCommand>,
    pub models: bool,
    pub models_provider: Option<String>,
    pub models_search: Option<String>,
}

impl Default for CliOptions {
    fn default() -> Self {
        let use_rtk = std::env::var("HYPERCODE_USE_RTK")
            .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true"))
            .unwrap_or(false);
        Self {
            model: None,
            editor_model: std::env::var("HYPERCODE_EDITOR_MODEL").ok(),
            compaction_model: std::env::var("HYPERCODE_COMPACTION_MODEL").ok(),
            prompt: None,
            workspace: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            approval_mode: ApprovalMode::SmartSandbox,
            approval_mode_explicit: false,
            openshell_sandbox: std::env::var("HYPERCODE_OPENSHELL_SANDBOX").ok(),
            local_url: std::env::var("HYPERCODE_LOCAL_URL").ok(),
            max_steps: 50,
            a2a_port: None,
            a2a_stdio: false,
            web_port: None,
            web_token: std::env::var("HYPERCODE_WEB_TOKEN").ok(),
            web_no_open: false,
            show_help: false,
            use_rtk,
            config_command: None,
            models: false,
            models_provider: None,
            models_search: None,
        }
    }
}

impl CliOptions {
    /// Parse CLI arguments from an iterator of strings (excluding `argv[0]`).
    pub fn parse_from<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut opts = Self::default();
        let mut iter = args.into_iter().map(Into::into);

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    opts.show_help = true;
                }
                "-m" | "--model" | "--architect-model" => {
                    opts.model = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --model".to_string())?,
                    );
                }
                "--editor-model" => {
                    opts.editor_model = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --editor-model".to_string())?,
                    );
                }
                "--compaction-model" => {
                    opts.compaction_model = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --compaction-model".to_string())?,
                    );
                }
                "-p" | "--prompt" => {
                    opts.prompt = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --prompt".to_string())?,
                    );
                }
                "-w" | "--workspace" => {
                    let path = iter
                        .next()
                        .ok_or_else(|| "Missing value for --workspace".to_string())?;
                    opts.workspace = PathBuf::from(path);
                }
                "--approval" => {
                    let val = iter
                        .next()
                        .ok_or_else(|| "Missing value for --approval".to_string())?;
                    opts.approval_mode = match val.as_str() {
                        "auto" => ApprovalMode::AutoApprove,
                        "smart" => ApprovalMode::SmartSandbox,
                        "mutations" => ApprovalMode::ApproveMutations,
                        "all" => ApprovalMode::ApproveAll,
                        "chat" => ApprovalMode::ChatOnly,
                        other => {
                            let msg = format!("Unknown --approval mode '{}'", other);
                            return Err(msg);
                        }
                    };
                    opts.approval_mode_explicit = true;
                }
                "--openshell" => {
                    opts.openshell_sandbox = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --openshell".to_string())?,
                    );
                }
                "--local-url" => {
                    opts.local_url = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --local-url".to_string())?,
                    );
                }
                "--max-steps" => {
                    let raw = iter
                        .next()
                        .ok_or_else(|| "Missing value for --max-steps".to_string())?;
                    opts.max_steps = raw
                        .parse::<usize>()
                        .map_err(|_| format!("Invalid --max-steps value: '{}'", raw))?;
                }
                "--a2a-port" => {
                    let raw = iter
                        .next()
                        .ok_or_else(|| "Missing value for --a2a-port".to_string())?;
                    opts.a2a_port = Some(
                        raw.parse::<u16>()
                            .map_err(|_| format!("Invalid --a2a-port value: '{}'", raw))?,
                    );
                }
                "--a2a-stdio" => {
                    opts.a2a_stdio = true;
                }
                "web" | "serve" if opts.web_port.is_none() && opts.prompt.is_none() => {
                    opts.web_port = Some(3200);
                }
                "--web-port" | "--port" => {
                    let raw = iter
                        .next()
                        .ok_or_else(|| "Missing value for --port".to_string())?;
                    opts.web_port = Some(
                        raw.parse::<u16>()
                            .map_err(|_| format!("Invalid --port value: '{}'", raw))?,
                    );
                }
                "--token" => {
                    opts.web_token = Some(
                        iter.next()
                            .ok_or_else(|| "Missing value for --token".to_string())?,
                    );
                }
                "--no-open" => {
                    opts.web_no_open = true;
                }
                "--use-rtk" => {
                    opts.use_rtk = true;
                }
                other if other.starts_with('-') => {
                    return Err(format!("Unknown flag: '{}'. Use --help for usage.", other));
                }
                "config" if opts.prompt.is_none() && opts.config_command.is_none() => {
                    // Parse config subcommand
                    let sub = iter.next();
                    match sub.as_deref() {
                        None | Some("list") => {
                            opts.config_command = Some(ConfigCommand::List);
                        }
                        Some("set") => {
                            let key = iter
                                .next()
                                .ok_or_else(|| "Missing key for 'config set'".to_string())?;
                            let value = iter
                                .next()
                                .ok_or_else(|| "Missing value for 'config set'".to_string())?;
                            opts.config_command = Some(ConfigCommand::Set { key, value });
                        }
                        Some("unset") => {
                            let key = iter
                                .next()
                                .ok_or_else(|| "Missing key for 'config unset'".to_string())?;
                            opts.config_command = Some(ConfigCommand::Unset { key });
                        }
                        Some("path") => {
                            opts.config_command = Some(ConfigCommand::Path);
                        }
                        Some(other) => {
                            return Err(format!(
                                "Unknown config subcommand '{}'. Use: list, set, unset, path",
                                other
                            ));
                        }
                    }
                }
                "models" if opts.prompt.is_none() => {
                    opts.models = true;
                    // Parse optional --provider and --search flags
                    while let Some(flag) = iter.next() {
                        match flag.as_str() {
                            "--provider" => {
                                opts.models_provider =
                                    Some(iter.next().ok_or_else(|| {
                                        "Missing value for --provider".to_string()
                                    })?);
                            }
                            "--search" => {
                                opts.models_search = Some(
                                    iter.next()
                                        .ok_or_else(|| "Missing value for --search".to_string())?,
                                );
                            }
                            other => {
                                return Err(format!(
                                    "Unknown flag for 'models' subcommand: '{}'",
                                    other
                                ));
                            }
                        }
                    }
                }
                positional => {
                    // Treat trailing positional argument as single-shot prompt if `-p` wasn't set
                    if opts.prompt.is_none() {
                        opts.prompt = Some(positional.to_string());
                    } else {
                        return Err(format!("Unexpected positional argument: '{}'", positional));
                    }
                }
            }
        }

        Ok(opts)
    }

    /// Return the CLI help text.
    pub fn help_text() -> &'static str {
        "\
HyperCode — Provider-agnostic coding agent harness built on HyperInfer

USAGE:
    hypercode [OPTIONS] [PROMPT]
    hypercode config list|set|unset|path
    hypercode models [--provider <NAME>] [--search <TERM>]

OPTIONS:
    -m, --model <MODEL>          Architect model name (e.g., gpt-4o, claude-3-5-sonnet-20241022,
                                 gemini-2.5-pro, antigravity/gemini-2.5-pro, qwen2.5-coder)
    -p, --prompt <PROMPT>        Run a single-shot task and exit
    -w, --workspace <PATH>       Workspace root directory (default: current directory)
        --approval <MODE>        Approval mode: smart (default), mutations, all, auto, chat
        --openshell <NAME>       Run bash commands inside an NVIDIA OpenShell sandbox
        --local-url <URL>        OpenAI-compatible local endpoint (e.g. http://localhost:11434)
        --max-steps <N>          Max ReAct tool-calling iterations per turn (default: 50)
        --a2a-port <PORT>        Start an A2A HTTP/SSE JSON-RPC server on 127.0.0.1:<PORT>
        --a2a-stdio              Start an A2A JSON-RPC 2.0 server over stdin/stdout
        --use-rtk                Wrap bash commands with rtk (requires rtk on PATH)
    -h, --help                   Show this help message

CONFIG SUBCOMMANDS:
    hypercode config list        List all settings and provider keys (redacted)
    hypercode config set <key> <value>   Set a config value
    hypercode config unset <key>         Remove a config value
    hypercode config path          Show config file paths

MODELS SUBCOMMAND:
    hypercode models             Discover and list all available models
    hypercode models --provider <NAME>  Filter by provider (openai, anthropic, gemini)
    hypercode models --search <TERM>    Search models by name or ID

ENVIRONMENT VARIABLES:
    OPENAI_API_KEY               API key for OpenAI models (gpt-*)
    ANTHROPIC_API_KEY            API key for Anthropic models (claude-*)
    GEMINI_API_KEY               API key for Google Gemini models (gemini-*)
    ANTIGRAVITY_API_KEY          API key for Antigravity models (antigravity/*)
    HYPERCODE_LOCAL_URL          Base URL for local Ollama / vLLM / LM Studio server
    HYPERCODE_OPENSHELL_SANDBOX  Default OpenShell sandbox name
    HYPERCODE_USE_RTK            Enable rtk wrapping (1 or true)
    HYPERCODE_EDITOR_MODEL       Default editor model
    HYPERCODE_COMPACTION_MODEL   Default compaction model

REPL COMMANDS:
    /compact                     Summarize older conversation turns to free context tokens
    /tokens                      Show current message count, estimated tokens, and config
    /model                       Show current model configuration
    /model <name>                Set the architect model
    /model editor <name>         Set the editor model
    /model compaction <name>     Set the compaction model
    /config list|set|unset|path  Manage configuration
    /reset                       Clear conversation history (keeps system prompt)
    /help                        Show available REPL slash commands
    /quit, /exit                 Exit HyperCode"
    }
}

/// Interactive REPL slash commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplCommand {
    Help,
    Compact,
    Tokens,
    Reset,
    Quit,
    Model {
        role: Option<String>,
        model: Option<String>,
        index: Option<usize>,
    },
    Config(ConfigCommand),
}

impl ReplCommand {
    /// Parse a user input line if it starts with `/`.
    pub fn parse(input: &str) -> Option<Result<Self, String>> {
        let trimmed = input.trim();
        if !trimmed.starts_with('/') {
            return None;
        }
        let cmd = trimmed.split_whitespace().next().unwrap_or("");
        match cmd {
            "/help" | "/h" | "/?" => Some(Ok(Self::Help)),
            "/compact" => Some(Ok(Self::Compact)),
            "/tokens" | "/status" => Some(Ok(Self::Tokens)),
            "/reset" | "/clear" => Some(Ok(Self::Reset)),
            "/quit" | "/exit" | "/q" => Some(Ok(Self::Quit)),
            "/model" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() == 1 {
                    Some(Ok(Self::Model {
                        role: None,
                        model: None,
                        index: None,
                    }))
                } else if parts.len() == 2 {
                    let arg = parts[1];
                    if let Ok(n) = arg.parse::<usize>() {
                        Some(Ok(Self::Model {
                            role: None,
                            model: None,
                            index: Some(n),
                        }))
                    } else {
                        Some(Ok(Self::Model {
                            role: None,
                            model: Some(arg.to_string()),
                            index: None,
                        }))
                    }
                } else if parts.len() == 3 {
                    Some(Ok(Self::Model {
                        role: Some(parts[1].to_string()),
                        model: Some(parts[2].to_string()),
                        index: None,
                    }))
                } else {
                    Some(Err("Usage: /model [role] [name]".to_string()))
                }
            }
            "/config" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                match parts.get(1) {
                    None | Some(&"list") => Some(Ok(Self::Config(ConfigCommand::List))),
                    Some(&"set") => {
                        let key = match parts.get(2) {
                            Some(k) => k.to_string(),
                            None => return Some(Err("Missing key for '/config set'".to_string())),
                        };
                        let value = match parts.get(3) {
                            Some(v) => v.to_string(),
                            None => {
                                return Some(Err("Missing value for '/config set'".to_string()))
                            }
                        };
                        Some(Ok(Self::Config(ConfigCommand::Set { key, value })))
                    }
                    Some(&"unset") => {
                        let key = match parts.get(2) {
                            Some(k) => k.to_string(),
                            None => {
                                return Some(Err("Missing key for '/config unset'".to_string()))
                            }
                        };
                        Some(Ok(Self::Config(ConfigCommand::Unset { key })))
                    }
                    Some(&"path") => Some(Ok(Self::Config(ConfigCommand::Path))),
                    Some(other) => Some(Err(format!(
                        "Unknown config subcommand '{}'. Use: list, set, unset, path",
                        other
                    ))),
                }
            }
            other => Some(Err(format!(
                "Unknown slash command '{}'. Type /help for available commands.",
                other
            ))),
        }
    }
}

const MAX_DIFF_PREVIEW_LINES: usize = 30;

/// Format a human-readable preview of a tool call (including a unified diff for `edit_file`).
pub fn format_tool_call_preview(call: &ToolCall) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(&call.arguments) {
        Ok(v) => v,
        Err(_) => return format!("{}({})", call.name, call.arguments),
    };

    match call.name.as_str() {
        "edit_file" => {
            let path = parsed
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>");
            let target = parsed.get("target").and_then(|v| v.as_str()).unwrap_or("");
            let replacement = parsed
                .get("replacement")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let mut out = format!("edit_file `{}`:\n", path);
            let target_lines: Vec<&str> = target.lines().collect();
            for line in target_lines.iter().take(MAX_DIFF_PREVIEW_LINES) {
                out.push_str(&format!("  \x1b[31m- {}\x1b[0m\n", line));
            }
            if target_lines.len() > MAX_DIFF_PREVIEW_LINES {
                out.push_str(&format!(
                    "  \x1b[90m... (+{} more removed lines)\x1b[0m\n",
                    target_lines.len() - MAX_DIFF_PREVIEW_LINES
                ));
            }
            let replacement_lines: Vec<&str> = replacement.lines().collect();
            for line in replacement_lines.iter().take(MAX_DIFF_PREVIEW_LINES) {
                out.push_str(&format!("  \x1b[32m+ {}\x1b[0m\n", line));
            }
            if replacement_lines.len() > MAX_DIFF_PREVIEW_LINES {
                out.push_str(&format!(
                    "  \x1b[90m... (+{} more added lines)\x1b[0m\n",
                    replacement_lines.len() - MAX_DIFF_PREVIEW_LINES
                ));
            }
            out.trim_end().to_string()
        }
        "write_file" => {
            let path = parsed
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>");
            let content = parsed.get("content").and_then(|v| v.as_str()).unwrap_or("");
            format!(
                "write_file `{}` ({} lines, {} bytes)",
                path,
                content.lines().count(),
                content.len()
            )
        }
        "bash" => {
            let cmd = parsed
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("<empty>");
            let bypass = parsed
                .get("bypass_sandbox")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if bypass {
                format!("bash [UNSANDBOXED]: `{}`", cmd)
            } else {
                format!("bash: `{}`", cmd)
            }
        }
        _ => format!("{}({})", call.name, call.arguments),
    }
}

/// Terminal `EventSink` that prints live agent progress to stdout.
#[derive(Clone)]
pub struct TerminalEventSink {
    streamed_any: Arc<std::sync::atomic::AtomicBool>,
}

impl TerminalEventSink {
    pub fn new() -> Self {
        Self {
            streamed_any: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn take_streamed(&self) -> bool {
        self.streamed_any
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

impl Default for TerminalEventSink {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSink for TerminalEventSink {
    fn on_event(&self, event: &AgentEvent) {
        match event {
            AgentEvent::TurnStarted { .. } => {}
            AgentEvent::StepStarted { step } => {
                println!("\x1b[90m── Step {} ──\x1b[0m", step);
            }
            AgentEvent::AssistantDelta { text } => {
                print!("{}", text);
                let _ = io::stdout().flush();
                self.streamed_any
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            AgentEvent::AssistantResponse {
                content,
                tool_calls,
            } => {
                if !tool_calls.is_empty() {
                    if self.streamed_any.load(std::sync::atomic::Ordering::SeqCst) {
                        if !content.is_empty() {
                            println!();
                        }
                    } else if !content.trim().is_empty() {
                        println!("\x1b[36m●\x1b[0m {}", content);
                    }
                }
                for call in tool_calls {
                    println!(
                        "\x1b[33m⚙ Tool Call:\x1b[0m {}",
                        format_tool_call_preview(call)
                    );
                }
            }
            AgentEvent::ToolApprovalChecked {
                tool_call,
                reason,
                approved,
            } => {
                if *approved {
                    println!(
                        "  \x1b[32m✓ Approved\x1b[0m `{}` ({})",
                        tool_call.name, reason
                    );
                } else {
                    println!(
                        "  \x1b[31m✗ Denied\x1b[0m `{}` ({})",
                        tool_call.name, reason
                    );
                }
            }
            AgentEvent::ToolExecuted { tool_call, output } => {
                let first_line = output.content.lines().next().unwrap_or("");
                let total_lines = output.content.lines().count();
                if output.is_error {
                    println!(
                        "  \x1b[31m✗ {} failed:\x1b[0m {}",
                        tool_call.name, first_line
                    );
                } else if total_lines > 1 {
                    println!(
                        "  \x1b[32m✓ {}\x1b[0m → {} (+{} more lines)",
                        tool_call.name,
                        first_line,
                        total_lines - 1
                    );
                } else {
                    println!("  \x1b[32m✓ {}\x1b[0m → {}", tool_call.name, first_line);
                }
            }
            AgentEvent::ContextCompacted {
                tokens_before,
                tokens_after,
            } => {
                println!(
                    "\x1b[35m⚡ Context compacted:\x1b[0m ~{} tokens → ~{} tokens",
                    tokens_before, tokens_after
                );
            }
            AgentEvent::TurnCompleted {
                steps_taken,
                total_usage,
                ..
            } => {
                if self.streamed_any.load(std::sync::atomic::Ordering::SeqCst) {
                    println!();
                }
                println!(
                    "\x1b[90m[Turn finished: {} step(s), {} in / {} out tokens]\x1b[0m",
                    steps_taken, total_usage.input_tokens, total_usage.output_tokens
                );
            }
        }
    }
}

/// Interactive terminal `ApprovalHandler` that prompts the user with `[y/N]` on stdin.
pub struct TerminalApprovalHandler;

#[async_trait]
impl ApprovalHandler for TerminalApprovalHandler {
    async fn approve(&self, call: &ToolCall, reason: &str) -> bool {
        println!("\n\x1b[33;1m⚠ Approval Required\x1b[0m ({})", reason);
        println!("  {}", format_tool_call_preview(call));
        print!("\x1b[1mAllow this tool call? [y/N]: \x1b[0m");
        let _ = io::stdout().flush();

        tokio::task::spawn_blocking(|| {
            let stdin = io::stdin();
            let mut line = String::new();
            if stdin.lock().read_line(&mut line).is_ok() {
                matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
            } else {
                false
            }
        })
        .await
        .unwrap_or(false)
    }
}

/// Format a redacted config view for display (never shows raw secrets).
pub fn format_redacted_config(view: &crate::config::RedactedConfigView) -> String {
    let mut out = String::new();
    out.push_str("Settings:\n");
    out.push_str(&format!("  default_model = {:?}\n", view.default_model));
    out.push_str(&format!("  editor_model = {:?}\n", view.editor_model));
    out.push_str(&format!(
        "  compaction_model = {:?}\n",
        view.compaction_model
    ));
    out.push_str(&format!("  approval_mode = {}\n", view.approval_mode));
    out.push_str(&format!("  local_url = {:?}\n", view.local_url));
    out.push_str(&format!("  gateway_url = {:?}\n", view.gateway_url));
    out.push_str(&format!("  custom_base_url = {:?}\n", view.custom_base_url));
    out.push_str("\nProviders:\n");
    let providers = [
        ("openai", &view.providers.openai),
        ("anthropic", &view.providers.anthropic),
        ("gemini", &view.providers.gemini),
        ("antigravity", &view.providers.antigravity),
        ("local", &view.providers.local),
        ("gateway", &view.providers.gateway),
        ("custom", &view.providers.custom),
    ];
    for (name, info) in &providers {
        if info.configured {
            let key_display = if info.masked_key.is_some() {
                "[redacted]"
            } else {
                "(none)"
            };
            out.push_str(&format!(
                "  {} = configured (source: {}, key: {})\n",
                name, info.source, key_display
            ));
        } else {
            out.push_str(&format!("  {} = not configured\n", name));
        }
    }
    out
}

/// Execute a config subcommand and return the output string.
pub fn run_config_command(store: &ConfigStore, cmd: &ConfigCommand) -> Result<String, String> {
    match cmd {
        ConfigCommand::List => {
            let view = store.redacted_view()?;
            Ok(format_redacted_config(&view))
        }
        ConfigCommand::Set { key, value } => {
            store.set_key(key, value)?;
            if ConfigStore::is_secret_key(key) {
                Ok(format!("Set {} = [redacted]", key))
            } else {
                Ok(format!("Set {} = {}", key, value))
            }
        }
        ConfigCommand::Unset { key } => {
            store.unset_key(key)?;
            Ok(format!("Unset {}", key))
        }
        ConfigCommand::Path => Ok(format!(
            "Settings: {}\nCredentials: {}",
            store.config_path().display(),
            store.credentials_path().display()
        )),
    }
}

/// Build a standalone `HyperInferClient` and select the default model from environment variables
/// and `CliOptions`.
pub async fn build_client_and_model(
    opts: &CliOptions,
) -> Result<(Arc<HyperInferClient>, String), String> {
    let store =
        ConfigStore::default_location().unwrap_or_else(|_| ConfigStore::new(PathBuf::from(".")));
    let persisted = store.load().unwrap_or_default();

    let cli_overrides = CliConfigOverrides {
        model: opts.model.clone(),
        editor_model: opts.editor_model.clone(),
        compaction_model: opts.compaction_model.clone(),
        approval_mode: if opts.approval_mode_explicit {
            Some(opts.approval_mode)
        } else {
            None
        },
        local_url: opts.local_url.clone(),
    };

    let eff = resolve_effective_config(&persisted, &cli_overrides, |key| std::env::var(key).ok())?;

    build_client_from_effective(&eff).await
}

/// Process a single REPL input line (slash commands or agent turn).
/// Returns `false` when the user requests to exit (`/quit`).
#[allow(clippy::too_many_arguments)]
async fn process_repl_input(
    agent: &mut Agent,
    event_sink: &TerminalEventSink,
    sandbox_label: &str,
    trimmed: &str,
    viewport: Option<&mut crate::tui::TuiViewport>,
    eff: &crate::config::EffectiveRuntimeConfig,
    model_cache: &crate::models::ModelDiscoveryCache,
    last_discovered: &mut Vec<crate::models::DiscoveredModelInfo>,
) -> bool {
    if let Some(cmd_res) = ReplCommand::parse(trimmed) {
        match cmd_res {
            Ok(ReplCommand::Help) => {
                let help = "Available commands:\n  \
                     /model     Show or switch Architect, Editor, and Compaction models\n  \
                     /compact   Summarize older conversation turns\n  \
                     /tokens    Show message count, token/cost breakdown, and config\n  \
                     /config    Manage configuration (list, set, unset, path)\n  \
                     /reset     Clear conversation history\n  \
                     /quit      Exit HyperCode";
                println!("{}", help);
                if let Some(vp) = viewport {
                    vp.push_transcript(help);
                }
            }
            Ok(ReplCommand::Model {
                role,
                model: target,
                index,
            }) => {
                let msg = match (role.as_deref(), target, index) {
                    (None, None, None) => {
                        // /model — show current + discover and list
                        let resp = model_cache.get_or_discover(eff, None, false).await;
                        *last_discovered = resp.models.clone();
                        let current = format!(
                            "Architect (primary): {}\nEditor:              {}\nCompaction:          {} (effective: {})\n\n",
                            agent.model(),
                            agent.editor_model().unwrap_or("<same as primary>"),
                            agent.compaction_model().unwrap_or("<auto>"),
                            agent
                                .compaction_model()
                                .or(agent.editor_model())
                                .unwrap_or(agent.model()),
                        );
                        let listed = crate::models::format_discovered_models_numbered(
                            &resp.models,
                            Some(agent.model()),
                        );
                        format!("{}\n{}", current, listed)
                    }
                    (None, Some(ref name), None) if name == "list" => {
                        // /model list — discover (cached) and list
                        let resp = model_cache.get_or_discover(eff, None, false).await;
                        *last_discovered = resp.models.clone();
                        crate::models::format_discovered_models_numbered(
                            &resp.models,
                            Some(agent.model()),
                        )
                    }
                    (None, Some(ref name), None) if name == "refresh" => {
                        // /model refresh — force refresh and list
                        let resp = model_cache.get_or_discover(eff, None, true).await;
                        *last_discovered = resp.models.clone();
                        crate::models::format_discovered_models_numbered(
                            &resp.models,
                            Some(agent.model()),
                        )
                    }
                    (None, None, Some(n)) => {
                        // /model <N> — select by index
                        if last_discovered.is_empty() {
                            let resp = model_cache.get_or_discover(eff, None, false).await;
                            *last_discovered = resp.models;
                        }
                        if n >= 1 && n <= last_discovered.len() {
                            let selected = &last_discovered[n - 1];
                            agent.set_model(selected.id.clone());
                            format!(
                                "Primary (Architect) model switched to '{}' ({}).",
                                selected.id, selected.provider
                            )
                        } else {
                            let err = format!(
                                "Invalid model index {}. Available: 1-{}",
                                n,
                                last_discovered.len()
                            );
                            eprintln!("\x1b[31m{}\x1b[0m", err);
                            if let Some(vp) = viewport {
                                vp.push_transcript(err);
                            }
                            return true;
                        }
                    }
                    (None, Some(new_model), None) => {
                        // /model <name> — switch by name
                        agent.set_model(new_model.clone());
                        format!("Primary (Architect) model switched to '{}'.", new_model)
                    }
                    (Some("editor"), Some(new_model), None) => {
                        if matches!(
                            new_model.to_ascii_lowercase().as_str(),
                            "none" | "off" | "clear"
                        ) {
                            agent.set_editor_model(None);
                            "Editor model cleared (will use primary model).".to_string()
                        } else {
                            agent.set_editor_model(Some(new_model.clone()));
                            format!("Editor model set to '{}'.", new_model)
                        }
                    }
                    (Some("compaction"), Some(new_model), None) => {
                        if matches!(
                            new_model.to_ascii_lowercase().as_str(),
                            "none" | "off" | "clear"
                        ) {
                            agent.set_compaction_model(None);
                            "Compaction model cleared (will fall back to editor/primary)."
                                .to_string()
                        } else {
                            agent.set_compaction_model(Some(new_model.clone()));
                            format!("Compaction model set to '{}'.", new_model)
                        }
                    }
                    (Some(other), _, _) => {
                        let err = format!(
                            "Unknown /model role '{}'. Use /model [editor|compaction] <name>.",
                            other
                        );
                        eprintln!("\x1b[31m{}\x1b[0m", err);
                        if let Some(vp) = viewport {
                            vp.push_transcript(err);
                        }
                        return true;
                    }
                    (None, Some(_), Some(_)) => {
                        // Should not happen given parser, but handle gracefully
                        let err =
                            "Invalid /model syntax. Use /model [name|N] or /model [role] <name>."
                                .to_string();
                        eprintln!("\x1b[31m{}\x1b[0m", err);
                        if let Some(vp) = viewport {
                            vp.push_transcript(err);
                        }
                        return true;
                    }
                };
                println!("{}", msg);
                if let Some(vp) = viewport {
                    vp.push_transcript(msg);
                }
            }
            Ok(ReplCommand::Config(cmd)) => {
                let store = ConfigStore::default_location()
                    .unwrap_or_else(|_| ConfigStore::new(PathBuf::from(".")));
                match run_config_command(&store, &cmd) {
                    Ok(out) => {
                        println!("{}", out);
                        if let Some(vp) = viewport {
                            vp.push_transcript(out);
                        }
                    }
                    Err(e) => {
                        eprintln!("\x1b[31m{}\x1b[0m", e);
                        if let Some(vp) = viewport {
                            vp.push_transcript(e);
                        }
                    }
                }
            }
            Ok(ReplCommand::Compact) => match agent.compact().await {
                Ok(true) => {
                    let msg = format!(
                        "Compaction complete (~{} tokens remaining).",
                        agent.estimated_tokens()
                    );
                    println!("{}", msg);
                    if let Some(vp) = viewport {
                        vp.push_transcript(msg);
                    }
                }
                Ok(false) => {
                    let msg = "History is already compact; nothing to summarize.";
                    println!("{}", msg);
                    if let Some(vp) = viewport {
                        vp.push_transcript(msg);
                    }
                }
                Err(e) => {
                    eprintln!("\x1b[31mCompaction failed:\x1b[0m {}", e);
                    if let Some(vp) = viewport {
                        vp.push_transcript(format!("Compaction failed: {}", e));
                    }
                }
            },
            Ok(ReplCommand::Tokens) => {
                let active_model = agent.model().to_string();
                let ta = agent.token_accounting();
                let fs = agent.filter_stats();
                let ctx_pct = ta.context_utilization_pct(&active_model, agent.history());
                let cost = ta.total_cost_usd(&active_model);
                let mut summary = format!(
                    "Messages: {} | Estimated tokens: ~{} | Model: {} | Sandbox: {}\n\
                     Input: {} | Output: {} | Cache read: {} | Cache write: {}\n\
                     Context: {:.1}% used | Est. cost: ${:.4}",
                    agent.history().len(),
                    agent.estimated_tokens(),
                    active_model,
                    sandbox_label,
                    ta.input_tokens,
                    ta.output_tokens,
                    ta.cache_read_tokens,
                    ta.cache_creation_tokens,
                    ctx_pct,
                    cost,
                );
                if ta.per_model.len() > 1 {
                    summary.push_str("\nPer-model breakdown:");
                    for (m, u) in &ta.per_model {
                        let m_cost = crate::context::TokenAccounting::model_cost_usd(m, u);
                        summary.push_str(&format!(
                            "\n  - {}: {} req(s), {} in / {} out (${:.4})",
                            m, u.requests, u.input_tokens, u.output_tokens, m_cost
                        ));
                    }
                }
                summary.push_str(&format!(
                    "\n| Filter savings: ~{} tokens ({} cmds)",
                    fs.total_tokens_saved, fs.commands_filtered
                ));
                println!("{}", summary);
                if let Some(vp) = viewport {
                    vp.push_transcript(summary);
                }
            }
            Ok(ReplCommand::Reset) => {
                agent.reset_history();
                let msg = "Conversation history reset.";
                println!("{}", msg);
                if let Some(vp) = viewport {
                    vp.clear_transcript();
                    vp.push_transcript(msg);
                }
            }
            Ok(ReplCommand::Quit) => {
                return false;
            }
            Err(msg) => {
                eprintln!("\x1b[31m{}\x1b[0m", msg);
                if let Some(vp) = viewport {
                    vp.push_transcript(msg);
                }
            }
        }
        return true;
    }

    let cancel = CancellationToken::new();
    let ctrl_c_handle = tokio::spawn({
        let cancel_inner = cancel.clone();
        async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel_inner.cancel();
            }
        }
    });

    let turn_res = agent.run_turn_with_cancel(trimmed, cancel).await;
    ctrl_c_handle.abort();

    match turn_res {
        Ok(outcome) => {
            if !event_sink.take_streamed() && !outcome.final_response.trim().is_empty() {
                println!(
                    "\n\x1b[1;36mAssistant:\x1b[0m\n{}\n",
                    outcome.final_response
                );
            }
            if !outcome.final_response.trim().is_empty() {
                if let Some(vp) = viewport {
                    vp.push_transcript(format!("Assistant:\n{}", outcome.final_response));
                }
            }
        }
        Err(AgentError::Cancelled) => {
            event_sink.take_streamed();
            println!("\n[Turn canceled]\n");
            if let Some(vp) = viewport {
                vp.push_transcript("[Turn canceled]");
            }
        }
        Err(e) => {
            event_sink.take_streamed();
            eprintln!("\n\x1b[31;1mError:\x1b[0m {}\n", e);
            if let Some(vp) = viewport {
                vp.push_transcript(format!("Error: {}", e));
            }
        }
    }
    true
}

/// Entrypoint for running the `hypercode` CLI (single-shot or interactive REPL).
pub async fn run_cli(opts: CliOptions) -> Result<(), String> {
    if opts.show_help {
        println!("{}", CliOptions::help_text());
        return Ok(());
    }

    // Handle config subcommand before building any LLM client
    if let Some(ref cmd) = opts.config_command {
        let store = ConfigStore::default_location()?;
        let out = run_config_command(&store, cmd)?;
        println!("{}", out);
        return Ok(());
    }

    // Load persisted config and resolve effective runtime config
    let store =
        ConfigStore::default_location().unwrap_or_else(|_| ConfigStore::new(PathBuf::from(".")));
    let persisted = store.load().unwrap_or_default();

    let cli_overrides = CliConfigOverrides {
        model: opts.model.clone(),
        editor_model: opts.editor_model.clone(),
        compaction_model: opts.compaction_model.clone(),
        approval_mode: if opts.approval_mode_explicit {
            Some(opts.approval_mode)
        } else {
            None
        },
        local_url: opts.local_url.clone(),
    };

    // Handle models discovery subcommand
    if opts.models {
        let output = crate::models::handle_models_command(
            opts.models_provider,
            opts.models_search,
            Some(&cli_overrides),
        )
        .await?;
        println!("{}", output);
        return Ok(());
    }

    let eff = resolve_effective_config(&persisted, &cli_overrides, |key| std::env::var(key).ok())?;

    let (client, model) = build_client_and_model(&opts).await?;
    let ws_context = WorkspaceContext::discover(&opts.workspace);

    let mut tool_ctx = ToolContext::new(&ws_context.workspace_root);
    tool_ctx = tool_ctx.with_output_filter_config(OutputFilterConfig {
        use_rtk: opts.use_rtk,
        ..Default::default()
    });
    let sandbox_label = if let Some(ref sb_name) = opts.openshell_sandbox {
        tool_ctx = tool_ctx.with_command_runner(OpenShellRunner::new(sb_name.clone()));
        format!("NVIDIA OpenShell ({})", sb_name)
    } else {
        tool_ctx = tool_ctx.with_command_runner(HostRunner);
        "Host (secret-env stripped)".to_string()
    };

    let agent_config = AgentConfig {
        model: model.clone(),
        editor_model: eff.editor_model.clone(),
        compaction_model: eff.compaction_model.clone(),
        max_steps: opts.max_steps,
        approval_mode: eff.approval_mode,
        ..Default::default()
    };

    if opts.a2a_stdio {
        let server = A2aServer::new(
            "stdio://hypercode",
            agent_config,
            client,
            ToolRegistry::with_default_coding_tools(),
            tool_ctx,
            ws_context,
        );
        return server.serve_stdio().await;
    }

    if let Some(port) = opts.web_port {
        let auth_token = opts
            .web_token
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(crate::web::generate_auth_token);
        let url = format!("http://127.0.0.1:{}/?token={}", port, auth_token);
        println!("HyperCode Web UI listening on http://127.0.0.1:{}", port);
        println!("Open with auth token: {}", url);
        let server = crate::web::WebServer::new(
            crate::web::WebServerConfig {
                auth_token,
                sandbox_label: sandbox_label.clone(),
            },
            agent_config,
            client,
            ToolRegistry::with_default_coding_tools(),
            tool_ctx,
            ws_context,
        )
        .with_cli_overrides(cli_overrides);
        return server.serve_localhost(port).await;
    }

    if let Some(port) = opts.a2a_port {
        let bind_addr = format!("127.0.0.1:{}", port);
        let url = format!("http://{}", bind_addr);
        println!(
            "HyperCode A2A server listening on {} (AgentCard: {}/.well-known/agent.json)",
            url, url
        );
        let server = A2aServer::new(
            url,
            agent_config,
            client,
            ToolRegistry::with_default_coding_tools(),
            tool_ctx,
            ws_context,
        );
        return server.serve_http(&bind_addr).await;
    }

    let event_sink = TerminalEventSink::new();
    let model_cache = crate::models::ModelDiscoveryCache::default();
    let mut last_discovered = Vec::new();
    let mut agent = Agent::new(
        agent_config,
        client,
        ToolRegistry::with_default_coding_tools(),
        tool_ctx,
    )
    .with_discovered_context(&ws_context)
    .with_approval_handler(TerminalApprovalHandler)
    .with_event_sink(event_sink.clone());

    // Single-shot mode (`hypercode -p "..."`)
    if let Some(prompt) = opts.prompt {
        let outcome = agent
            .run_turn(prompt)
            .await
            .map_err(|e| format!("Agent error: {}", e))?;
        if !event_sink.take_streamed() {
            println!("\n{}", outcome.final_response);
        }
        return Ok(());
    }

    // Interactive REPL mode
    let term_size = crate::tui::current_terminal_size();
    let banner = crate::tui::render_banner(
        "HyperCode — Provider-Agnostic Coding Agent Harness",
        term_size.cols,
    );
    println!("{}", banner);
    println!("  Model:        \x1b[1m{}\x1b[0m", model);
    println!(
        "  Workspace:    \x1b[1m{}\x1b[0m",
        ws_context.workspace_root.display()
    );
    println!("  Sandbox:      \x1b[1m{}\x1b[0m", sandbox_label);
    println!("  Approval:     \x1b[1m{:?}\x1b[0m", opts.approval_mode);
    if !ws_context.instruction_files.is_empty() {
        let names: Vec<&str> = ws_context
            .instruction_files
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        println!("  Instructions: \x1b[32m{}\x1b[0m", names.join(", "));
    }
    println!("  Type \x1b[1m/help\x1b[0m for commands or \x1b[1m/quit\x1b[0m to exit.\n");

    let interactive = crate::tui::is_interactive_tty();

    if interactive {
        // Interactive TTY: use TuiViewport with resize detection
        let mut viewport = crate::tui::TuiViewport::new(
            "HyperCode — Provider-Agnostic Coding Agent Harness",
            term_size,
        );
        viewport.status_bar = format!(
            "Model: {} | Workspace: {} | Sandbox: {}",
            model,
            ws_context.workspace_root.display(),
            sandbox_label
        );

        loop {
            match crate::tui::read_interactive_line(&mut viewport) {
                Ok(Some(input)) => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    viewport.push_transcript(format!("hypercode> {}", trimmed));
                    if !process_repl_input(
                        &mut agent,
                        &event_sink,
                        &sandbox_label,
                        trimmed,
                        Some(&mut viewport),
                        &eff,
                        &model_cache,
                        &mut last_discovered,
                    )
                    .await
                    {
                        break;
                    }
                }
                Ok(None) => {
                    // EOF (Ctrl-D)
                    break;
                }
                Err(e) => {
                    eprintln!("\x1b[31mTUI error:\x1b[0m {}", e);
                    break;
                }
            }
        }
    } else {
        // Non-TTY (piped): use simple read_line
        let stdin = io::stdin();
        loop {
            print!("\x1b[1;32mhypercode>\x1b[0m ");
            let _ = io::stdout().flush();

            let mut input = String::new();
            let bytes = stdin
                .lock()
                .read_line(&mut input)
                .map_err(|e| format!("Failed to read stdin: {}", e))?;
            if bytes == 0 {
                // EOF (Ctrl-D)
                println!();
                break;
            }

            let trimmed = input.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !process_repl_input(
                &mut agent,
                &event_sink,
                &sandbox_label,
                trimmed,
                None,
                &eff,
                &model_cache,
                &mut last_discovered,
            )
            .await
            {
                break;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderSecretStatus, RedactedProviders};
    use std::fs;
    use std::path::PathBuf;

    fn make_test_store() -> (ConfigStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "hypercode_cli_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        (ConfigStore::new(dir.clone()), dir)
    }

    fn make_redacted_view(masked: Option<String>) -> crate::config::RedactedConfigView {
        crate::config::RedactedConfigView {
            default_model: "gpt-4".to_string(),
            editor_model: None,
            compaction_model: None,
            approval_mode: "auto".to_string(),
            local_url: "http://localhost:8080".to_string(),
            gateway_url: "https://gateway.example.com".to_string(),
            custom_base_url: None,
            providers: RedactedProviders {
                openai: ProviderSecretStatus {
                    configured: true,
                    source: "file".to_string(),
                    masked_key: masked,
                },
                anthropic: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
                gemini: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
                antigravity: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
                local: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
                gateway: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
                custom: ProviderSecretStatus {
                    configured: false,
                    source: "none".to_string(),
                    masked_key: None,
                },
            },
        }
    }

    #[test]
    fn test_format_redacted_config_with_masked_key() {
        let view = make_redacted_view(Some("sk-abc...defg".to_string()));
        let output = format_redacted_config(&view);
        assert!(output.contains("[redacted]"));
        assert!(!output.contains("sk-abc"));
        assert!(!output.contains("defg"));
        assert!(!output.contains("sk-abc...defg"));
    }

    #[test]
    fn test_format_redacted_config_without_masked_key() {
        let view = make_redacted_view(None);
        let output = format_redacted_config(&view);
        assert!(output.contains("(none)"));
    }

    #[test]
    fn test_run_config_command_set_secret_key() {
        let (store, dir) = make_test_store();
        let result = run_config_command(
            &store,
            &ConfigCommand::Set {
                key: "openai_api_key".to_string(),
                value: "sk-secret-12345".to_string(),
            },
        );
        fs::remove_dir_all(&dir).ok();
        let output = result.unwrap();
        assert_eq!(output, "Set openai_api_key = [redacted]");
        assert!(!output.contains("sk-secret"));
        assert!(!output.contains("12345"));
    }

    #[test]
    fn test_run_config_command_set_non_secret_key() {
        let (store, dir) = make_test_store();
        let result = run_config_command(
            &store,
            &ConfigCommand::Set {
                key: "default_model".to_string(),
                value: "gpt-4-turbo".to_string(),
            },
        );
        fs::remove_dir_all(&dir).ok();
        let output = result.unwrap();
        assert_eq!(output, "Set default_model = gpt-4-turbo");
    }

    #[test]
    fn test_run_config_command_list_after_set_secret() {
        let (store, dir) = make_test_store();
        run_config_command(
            &store,
            &ConfigCommand::Set {
                key: "openai_api_key".to_string(),
                value: "sk-list-test-999".to_string(),
            },
        )
        .unwrap();
        let result = run_config_command(&store, &ConfigCommand::List);
        fs::remove_dir_all(&dir).ok();
        let output = result.unwrap();
        assert!(output.contains("[redacted]"));
        assert!(!output.contains("sk-list-test"));
        assert!(!output.contains("999"));
    }
}
