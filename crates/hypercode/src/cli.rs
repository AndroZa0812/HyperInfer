//! Terminal UI, CLI argument parsing, interactive approval prompt, and REPL loop for `hypercode`.

use std::io::IsTerminal;

use crate::a2a::A2aServer;
use crate::acp::{spawn_stdio_writer, AcpDispatcher, StdioInbound};
use crate::agent::{
    Agent, AgentConfig, AgentError, AgentEvent, ApprovalHandler, ApprovalMode, EventSink,
};
use crate::commands::{execute_repl_command, parse_repl_command, ReplCommand};
use crate::config::{
    build_client_from_effective, resolve_effective_config, validate_endpoint_url,
    CliConfigOverrides, ConfigStore,
};
use crate::context::WorkspaceContext;
use crate::mcp::{McpFileConfig, McpManager};
use crate::output_filter::OutputFilterConfig;
use crate::recipe::RecipePlan;
use crate::sandbox::{HostRunner, OpenShellRunner};
use crate::tool::{ToolContext, ToolRegistry};
use crate::SessionStore;
use async_trait::async_trait;
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::ToolCall;
use std::collections::HashMap;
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

/// Gateway login command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub gateway_url: String,
    pub api_key: String,
}

/// Self-update command (`hypercode update`, alias `self-update`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommand {
    pub check: bool,
    pub version: Option<String>,
    pub yes: bool,
}

/// `hypercode run --recipe <path|name> [--param key=value]...`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommand {
    pub recipe: String,
    pub params: HashMap<String, String>,
}

/// Error type for the CLI entrypoint, so the binary can choose an exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// Bad arguments or invalid recipe: exit code 2.
    Usage(String),
    /// Agent/runtime failure: exit code 1.
    Runtime(String),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Usage(message) | CliError::Runtime(message) => write!(f, "{message}"),
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        CliError::Runtime(message)
    }
}

impl From<crate::recipe::RecipeError> for CliError {
    fn from(err: crate::recipe::RecipeError) -> Self {
        CliError::Usage(err.to_string())
    }
}

/// Parse an approval mode string (same mapping as the `--approval` flag).
fn parse_approval_mode_str(s: &str) -> Option<ApprovalMode> {
    match s {
        "auto" => Some(ApprovalMode::AutoApprove),
        "smart" => Some(ApprovalMode::SmartSandbox),
        "mutations" => Some(ApprovalMode::ApproveMutations),
        "all" => Some(ApprovalMode::ApproveAll),
        "chat" => Some(ApprovalMode::ChatOnly),
        "plan" => Some(ApprovalMode::Plan),
        _ => None,
    }
}

/// Restore approval mode from persisted ui_state JSON.
/// Returns None for AutoApprove (never auto-restored), absent/invalid JSON, or unknown mode.
fn approval_mode_from_ui_state(json: Option<&str>) -> Option<ApprovalMode> {
    let json = json?;
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let mode_str = val.get("approval_mode")?.as_str()?;
    let mode = parse_approval_mode_str(mode_str)?;
    // Safety rule: never auto-restore the most permissive mode.
    if mode == ApprovalMode::AutoApprove {
        return None;
    }
    Some(mode)
}

/// Format a single recent session line for listing.
fn format_recent_session_line(session: &crate::session::PersistedSession) -> String {
    let id_prefix = &session.id[..8.min(session.id.len())];
    let title = if session.title.is_empty() {
        "(untitled)".to_string()
    } else {
        session.title.clone()
    };
    let rel = relative_time_from(session.updated_at);
    format!("  {}  {}  {}  {}", id_prefix, title, session.model, rel)
}

/// Result of the interactive session picker.
enum Picked {
    /// User selected a session.
    Session(String),
    /// User wants a fresh session (Esc/q).
    Fresh,
    /// User aborted the picker (Ctrl-C).
    Abort,
}

/// Interactive session picker for `--resume` with no explicit target.
fn pick_session_interactive(sessions: &[crate::session::PersistedSession]) -> Option<Picked> {
    use crate::session_picker::{PickerAction, SessionPicker};
    use crossterm::event::{read, Event, KeyEventKind};
    use std::io::Write;

    if sessions.is_empty() {
        return None;
    }

    // Build display rows using the shared formatter, truncated to terminal width
    let term_width = crossterm::terminal::size()
        .map(|(w, _)| w as usize)
        .unwrap_or(80);
    // Row prefix is "│   " (3 chars) + marker; leave margin for that
    let row_width = term_width.saturating_sub(6);
    let rows: Vec<String> = sessions
        .iter()
        .map(|s| {
            let line = format_recent_session_line(s);
            if line.chars().count() > row_width {
                let mut out: String = line.chars().take(row_width.saturating_sub(1)).collect();
                out.push('…');
                out
            } else {
                line
            }
        })
        .collect();

    let mut picker = SessionPicker::new(rows);
    let _raw = crate::tui::RawModeGuard::enter().ok()?;

    let mut last_frame_lines = 0;

    fn erase_frame(lines: usize) {
        if lines == 0 {
            return;
        }
        // Move cursor up to the start of the previous frame and clear each line
        write!(std::io::stderr(), "\r\x1b[{}A", lines).ok();
        for _ in 0..lines {
            write!(std::io::stderr(), "\r\x1b[0K\n").ok();
        }
        // Move back up to the first cleared line
        write!(std::io::stderr(), "\r\x1b[{}A", lines).ok();
    }

    let mut dirty = true;

    loop {
        if dirty {
            // Erase previous frame before repainting
            erase_frame(last_frame_lines);

            let rendered = picker.render("Resume session — newest first", 10);
            // Convert \n to \r\n for raw mode
            let rendered = rendered.replace('\n', "\r\n");
            write!(std::io::stderr(), "{}", rendered).ok();
            std::io::stderr().flush().ok();

            // Count lines in the rendered frame for next erase
            last_frame_lines = rendered.matches('\n').count();
            dirty = false;
        }

        let event = match read() {
            Ok(e) => e,
            Err(_) => {
                // Read error → fresh session
                erase_frame(last_frame_lines);
                return Some(Picked::Fresh);
            }
        };

        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                match picker.handle_key(key) {
                    PickerAction::Select(i) => {
                        erase_frame(last_frame_lines);
                        return Some(Picked::Session(sessions[i].id.clone()));
                    }
                    PickerAction::Fresh => {
                        erase_frame(last_frame_lines);
                        return Some(Picked::Fresh);
                    }
                    PickerAction::Abort => {
                        erase_frame(last_frame_lines);
                        return Some(Picked::Abort);
                    }
                    PickerAction::Redraw => {
                        dirty = true;
                    }
                    PickerAction::Continue => {
                        // No repaint — just wait for next input
                    }
                }
            }
            Event::Resize(_, _) => {
                dirty = true;
            }
            _ => {}
        }
    }
}

/// Format a relative time string from a UTC datetime.
fn relative_time_from(dt: chrono::DateTime<chrono::Utc>) -> String {
    let now = chrono::Utc::now();
    let diff = now.signed_duration_since(dt);
    let secs = diff.num_seconds().max(0);
    if secs < 60 {
        format!("{}s ago", secs)
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

/// Parsed command-line options for the `hypercode` binary.
#[derive(Debug, Clone, PartialEq)]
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
    pub a2a_bind: String,
    pub a2a_token: Option<String>,
    pub a2a_stdio: bool,
    pub acp: bool,
    pub web_port: Option<u16>,
    pub web_token: Option<String>,
    pub web_no_open: bool,
    pub show_help: bool,
    pub show_version: bool,
    pub use_rtk: bool,
    pub config_command: Option<ConfigCommand>,
    pub models: bool,
    pub models_provider: Option<String>,
    pub models_search: Option<String>,
    pub login_command: Option<LoginCommand>,
    pub update_command: Option<UpdateCommand>,
    pub providers_command: Option<crate::providers::ProvidersCommand>,
    pub resume: Option<String>,
    pub worktree: Option<String>,
    pub max_cost_usd: Option<f64>,
    pub run_command: Option<RunCommand>,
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
            a2a_bind: "127.0.0.1".to_string(),
            a2a_token: std::env::var("HYPERCODE_A2A_TOKEN").ok(),
            a2a_stdio: false,
            acp: false,
            web_port: None,
            web_token: std::env::var("HYPERCODE_WEB_TOKEN").ok(),
            web_no_open: false,
            show_help: false,
            show_version: false,
            use_rtk,
            config_command: None,
            models: false,
            models_provider: None,
            models_search: None,
            login_command: None,
            update_command: None,
            providers_command: None,
            resume: None,
            worktree: None,
            max_cost_usd: None,
            run_command: None,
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
        let args: Vec<String> = args.into_iter().map(Into::into).collect();
        let mut i = 0;
        let mut run_mode = false;
        let mut run_recipe: Option<String> = None;
        let mut run_params: HashMap<String, String> = HashMap::new();

        while i < args.len() {
            let arg = &args[i];
            let next_is_run_flag = args
                .get(i + 1)
                .map(|next| {
                    next == "--recipe"
                        || next.starts_with("--recipe=")
                        || next == "--param"
                        || next.starts_with("--param=")
                })
                .unwrap_or(false);
            match arg.as_str() {
                "-h" | "--help" => {
                    opts.show_help = true;
                }
                "-V" | "--version" => {
                    opts.show_version = true;
                }
                "-m" | "--model" | "--architect-model" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --model".to_string());
                    }
                    opts.model = Some(args[i].clone());
                }
                "--editor-model" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --editor-model".to_string());
                    }
                    opts.editor_model = Some(args[i].clone());
                }
                "--compaction-model" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --compaction-model".to_string());
                    }
                    opts.compaction_model = Some(args[i].clone());
                }
                "-p" | "--prompt" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --prompt".to_string());
                    }
                    opts.prompt = Some(args[i].clone());
                }
                "-w" | "--workspace" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --workspace".to_string());
                    }
                    opts.workspace = PathBuf::from(&args[i]);
                }
                "--approval" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --approval".to_string());
                    }
                    let val = &args[i];
                    opts.approval_mode = match val.as_str() {
                        "auto" => ApprovalMode::AutoApprove,
                        "smart" => ApprovalMode::SmartSandbox,
                        "mutations" => ApprovalMode::ApproveMutations,
                        "all" => ApprovalMode::ApproveAll,
                        "chat" => ApprovalMode::ChatOnly,
                        "plan" => ApprovalMode::Plan,
                        other => {
                            let msg = format!("Unknown --approval mode '{}'", other);
                            return Err(msg);
                        }
                    };
                    opts.approval_mode_explicit = true;
                }
                "--openshell" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --openshell".to_string());
                    }
                    opts.openshell_sandbox = Some(args[i].clone());
                }
                "--local-url" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --local-url".to_string());
                    }
                    opts.local_url = Some(args[i].clone());
                }
                "--max-steps" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --max-steps".to_string());
                    }
                    let raw = &args[i];
                    opts.max_steps = raw
                        .parse::<usize>()
                        .map_err(|_| format!("Invalid --max-steps value: '{}'", raw))?;
                }
                "--a2a-port" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --a2a-port".to_string());
                    }
                    let raw = &args[i];
                    opts.a2a_port = Some(
                        raw.parse::<u16>()
                            .map_err(|_| format!("Invalid --a2a-port value: '{}'", raw))?,
                    );
                }
                "--a2a-bind" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --a2a-bind".to_string());
                    }
                    opts.a2a_bind = args[i].clone();
                }
                "--a2a-token" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --a2a-token".to_string());
                    }
                    opts.a2a_token = Some(args[i].clone());
                }
                "--a2a-stdio" => {
                    opts.a2a_stdio = true;
                }
                "--acp" => {
                    opts.acp = true;
                }
                "run"
                    if opts.prompt.is_none()
                        && opts.run_command.is_none()
                        && !run_mode
                        && next_is_run_flag =>
                {
                    run_mode = true;
                }
                "web" | "serve" if opts.web_port.is_none() && opts.prompt.is_none() => {
                    opts.web_port = Some(3200);
                }
                "--web-port" | "--port" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --port".to_string());
                    }
                    let raw = &args[i];
                    opts.web_port = Some(
                        raw.parse::<u16>()
                            .map_err(|_| format!("Invalid --port value: '{}'", raw))?,
                    );
                }
                "--token" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --token".to_string());
                    }
                    opts.web_token = Some(args[i].clone());
                }
                "--no-open" => {
                    opts.web_no_open = true;
                }
                "--use-rtk" => {
                    opts.use_rtk = true;
                }
                "--resume" => {
                    if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                        i += 1;
                        opts.resume = Some(args[i].clone());
                    } else {
                        opts.resume = Some("latest".to_string());
                    }
                }
                "--worktree" => {
                    // Optional value: if next arg exists and doesn't start with '-', use it
                    i += 1;
                    if i < args.len() && !args[i].starts_with('-') {
                        let val = &args[i];
                        // Validate worktree name
                        if let Err(e) = crate::worktree::validate_worktree_name(val) {
                            return Err(format!("Invalid worktree name '{}': {}", val, e));
                        }
                        opts.worktree = Some(val.clone());
                    } else {
                        // No next arg or next arg starts with '-', generate default name
                        let default_name =
                            format!("wt-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                        opts.worktree = Some(default_name);
                        if i < args.len() {
                            // Don't increment i, process the flag in next iteration
                            i -= 1;
                        }
                    }
                }
                "--max-cost-usd" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --max-cost-usd".to_string());
                    }
                    let raw = &args[i];
                    let val: f64 = raw
                        .parse()
                        .map_err(|_| format!("Invalid --max-cost-usd value: '{}'", raw))?;
                    if val.is_nan() || val.is_infinite() {
                        return Err(format!(
                            "Invalid --max-cost-usd value: '{}' (must be finite)",
                            raw
                        ));
                    }
                    if val < 0.0 {
                        return Err(format!(
                            "Invalid --max-cost-usd value: '{}' (must be non-negative)",
                            raw
                        ));
                    }
                    opts.max_cost_usd = Some(val);
                }
                "--recipe" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --recipe".to_string());
                    }
                    if !run_mode {
                        return Err(
                            "--recipe requires the 'run' subcommand: hypercode run --recipe <path>"
                                .to_string(),
                        );
                    }
                    run_recipe = Some(args[i].clone());
                }
                "--param" => {
                    i += 1;
                    if i >= args.len() {
                        return Err("Missing value for --param".to_string());
                    }
                    if !run_mode {
                        return Err("--param requires the 'run' subcommand".to_string());
                    }
                    let raw = &args[i];
                    let (key, value) = raw
                        .split_once('=')
                        .ok_or_else(|| format!("Invalid --param '{}': expected key=value", raw))?;
                    if key.is_empty() {
                        return Err(format!("Invalid --param '{}': empty key", raw));
                    }
                    run_params.insert(key.to_string(), value.to_string());
                }
                other if other.starts_with("--recipe=") => {
                    if !run_mode {
                        return Err(
                            "--recipe requires the 'run' subcommand: hypercode run --recipe <path>"
                                .to_string(),
                        );
                    }
                    run_recipe = Some(other["--recipe=".len()..].to_string());
                }
                other if other.starts_with("--param=") => {
                    if !run_mode {
                        return Err("--param requires the 'run' subcommand".to_string());
                    }
                    let raw = &other["--param=".len()..];
                    let (key, value) = raw
                        .split_once('=')
                        .ok_or_else(|| format!("Invalid --param '{}': expected key=value", raw))?;
                    if key.is_empty() {
                        return Err(format!("Invalid --param '{}': empty key", raw));
                    }
                    run_params.insert(key.to_string(), value.to_string());
                }
                other if other.starts_with('-') => {
                    return Err(format!("Unknown flag: '{}'. Use --help for usage.", other));
                }
                "config" if opts.prompt.is_none() && opts.config_command.is_none() => {
                    // Parse config subcommand
                    i += 1;
                    let sub = if i < args.len() { Some(&args[i]) } else { None };
                    match sub.map(|s| s.as_str()) {
                        None | Some("list") => {
                            opts.config_command = Some(ConfigCommand::List);
                        }
                        Some("set") => {
                            i += 1;
                            if i >= args.len() {
                                return Err("Missing key for 'config set'".to_string());
                            }
                            let key = args[i].clone();
                            i += 1;
                            if i >= args.len() {
                                return Err("Missing value for 'config set'".to_string());
                            }
                            let value = args[i].clone();
                            opts.config_command = Some(ConfigCommand::Set { key, value });
                        }
                        Some("unset") => {
                            i += 1;
                            if i >= args.len() {
                                return Err("Missing key for 'config unset'".to_string());
                            }
                            let key = args[i].clone();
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
                    while i + 1 < args.len() {
                        i += 1;
                        match args[i].as_str() {
                            "--provider" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --provider".to_string());
                                }
                                opts.models_provider = Some(args[i].clone());
                            }
                            "--search" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --search".to_string());
                                }
                                opts.models_search = Some(args[i].clone());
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
                "login" if opts.prompt.is_none() && opts.login_command.is_none() => {
                    // Parse login subcommand: login --gateway <url> --key <vkey>
                    let mut gateway_url = None;
                    let mut api_key = None;
                    while i + 1 < args.len() {
                        i += 1;
                        match args[i].as_str() {
                            "--gateway" | "--url" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --gateway".to_string());
                                }
                                gateway_url = Some(args[i].clone());
                            }
                            "--key" | "--api-key" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --key".to_string());
                                }
                                api_key = Some(args[i].clone());
                            }
                            other if other.starts_with('-') => {
                                return Err(format!(
                                    "Unknown flag '{}' after 'login'. Use --gateway and --key.",
                                    other
                                ));
                            }
                            _ => break,
                        }
                    }
                    let url = gateway_url.ok_or_else(|| {
                        "Missing --gateway <url> for 'login'. Usage: hypercode login --gateway <url> --key <vkey>".to_string()
                    })?;
                    let key = api_key.ok_or_else(|| {
                        "Missing --key <vkey> for 'login'. Usage: hypercode login --gateway <url> --key <vkey>".to_string()
                    })?;
                    opts.login_command = Some(LoginCommand {
                        gateway_url: url,
                        api_key: key,
                    });
                }
                "update" | "self-update"
                    if opts.prompt.is_none()
                        && opts.update_command.is_none()
                        && opts.login_command.is_none() =>
                {
                    // Parse self-update subcommand:
                    // update [--check] [--version <ver>] [--yes]
                    let mut check = false;
                    let mut version: Option<String> = None;
                    let mut yes = false;
                    while i + 1 < args.len() {
                        i += 1;
                        match args[i].as_str() {
                            "--check" => check = true,
                            "--yes" => yes = true,
                            "--version" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --version".to_string());
                                }
                                version = Some(args[i].clone());
                            }
                            other if other.starts_with('-') => {
                                return Err(format!(
                                    "Unknown flag '{}' after 'update'. Use --check, --version <ver>, and --yes.",
                                    other
                                ));
                            }
                            other => {
                                return Err(format!(
                                    "Unexpected argument '{}' after 'update'. Usage: hypercode update [--check|--version <ver>|--yes]",
                                    other
                                ));
                            }
                        }
                    }
                    opts.update_command = Some(UpdateCommand {
                        check,
                        version,
                        yes,
                    });
                }
                "providers" if opts.prompt.is_none() && opts.providers_command.is_none() => {
                    // providers [list|add <preset>|use <name>|remove <name>]
                    // [add flags: --url --name --key --no-probe]
                    let mut verb = "list".to_string();
                    let mut target: Option<String> = None;
                    let mut url = None;
                    let mut name = None;
                    let mut key = None;
                    let mut no_probe = false;
                    while i + 1 < args.len() {
                        i += 1;
                        let arg = args[i].clone();
                        match arg.as_str() {
                            "list" => verb = "list".to_string(),
                            "add" | "use" | "remove" => {
                                let which = arg.as_str();
                                verb = which.to_string();
                                if i + 1 < args.len() {
                                    i += 1;
                                    target = Some(args[i].clone());
                                } else if which != "add" {
                                    return Err(format!("'{}' requires a name.", which));
                                }
                                // Interactive `add` with no preset is valid.
                            }
                            "--url" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --url".to_string());
                                }
                                url = Some(args[i].clone());
                            }
                            "--name" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --name".to_string());
                                }
                                name = Some(args[i].clone());
                            }
                            "--key" => {
                                i += 1;
                                if i >= args.len() {
                                    return Err("Missing value for --key".to_string());
                                }
                                key = Some(args[i].clone());
                            }
                            "--no-probe" => no_probe = true,
                            other => {
                                return Err(format!(
                                    "Unknown argument '{}' after 'providers'. Usage: hypercode \
                                     providers [list|add <preset>|use <name>|remove <name>]",
                                    other
                                ));
                            }
                        }
                    }
                    if (verb == "use" || verb == "remove") && target.is_none() {
                        return Err(format!("'{}' requires a name.", verb));
                    }
                    opts.providers_command = Some(match verb.as_str() {
                        "add" => crate::providers::ProvidersCommand::Add {
                            preset: target,
                            name,
                            url,
                            key,
                            no_probe,
                        },
                        "use" => crate::providers::ProvidersCommand::Use {
                            name: target.expect("checked above"),
                        },
                        "remove" => crate::providers::ProvidersCommand::Remove {
                            name: target.expect("checked above"),
                        },
                        _ => crate::providers::ProvidersCommand::List,
                    });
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
            i += 1;
        }

        if run_mode {
            let recipe = run_recipe.ok_or_else(|| "Missing --recipe for 'run'".to_string())?;
            opts.run_command = Some(RunCommand {
                recipe,
                params: run_params,
            });
        }
        if opts.run_command.is_some() {
            if opts.prompt.is_some() {
                return Err("--recipe cannot be combined with -p/--prompt".to_string());
            }
            if opts.resume.is_some() {
                return Err("--recipe cannot be combined with --resume".to_string());
            }
            if opts.web_port.is_some() {
                return Err("--recipe cannot be combined with web/serve".to_string());
            }
            if opts.a2a_port.is_some() || opts.a2a_stdio {
                return Err("--recipe cannot be combined with A2A modes".to_string());
            }
            if opts.acp {
                return Err("--recipe cannot be combined with --acp".to_string());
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
    hypercode run --recipe <PATH|NAME> [--param KEY=VALUE]...
    hypercode providers [list|add <preset>|use <name>|remove <name>]
    hypercode config list|set|unset|path
    hypercode models [--provider <NAME>] [--search <TERM>]
    hypercode login --gateway <url> --key <vkey>
    hypercode update [--check|--version <ver>|--yes]

OPTIONS:
    -m, --model <MODEL>          Architect model name (e.g., gpt-4o, claude-3-5-sonnet-20241022,
                                 gemini-2.5-pro, antigravity/gemini-2.5-pro, qwen2.5-coder)
    -p, --prompt <PROMPT>        Run a single-shot task and exit
        --recipe <PATH|NAME>    Run a YAML recipe headlessly (requires 'run')
        --param <KEY=VALUE>     Recipe parameter (repeatable)
    -w, --workspace <PATH>       Workspace root directory (default: current directory)
        --approval <MODE>        Approval mode: smart (default), mutations, all, auto, chat
        --openshell <NAME>       Run bash commands inside an NVIDIA OpenShell sandbox
        --local-url <URL>        OpenAI-compatible local endpoint (e.g. http://localhost:11434)
        --max-steps <N>          Max ReAct tool-calling iterations per turn (default: 50)
        --a2a-port <PORT>        Start an A2A HTTP/SSE JSON-RPC server on 127.0.0.1:<PORT>
        --a2a-bind <ADDR>      Bind address for A2A server (default: 127.0.0.1)
        --a2a-token <TOKEN>    Bearer token for A2A auth (or set HYPERCODE_A2A_TOKEN)
        --a2a-stdio              Start an A2A JSON-RPC 2.0 server over stdin/stdout
        --acp                    Start an ACP JSON-RPC 2.0 server over stdin/stdout
        --use-rtk                Wrap bash commands with rtk (requires rtk on PATH)
        --resume [id]            Resume a previous session (default: latest)
        --worktree [NAME]        Create isolated git worktree (default: auto-generated name)
        --max-cost-usd <USD>     Maximum total cost in USD before stopping
    -h, --help                   Show this help message
    -V, --version                Print version information and exit

CONFIG SUBCOMMANDS:
    hypercode config list        List all settings and provider keys (redacted)
    hypercode config set <key> <value>   Set a config value
    hypercode config unset <key>         Remove a config value
    hypercode config path          Show config file paths

MODELS SUBCOMMAND:
    hypercode models             Discover and list all available models
    hypercode models --provider <NAME>  Filter by provider (openai, anthropic, gemini)
    hypercode models --search <TERM>    Search models by name or ID

GATEWAY LOGIN:
    hypercode login --gateway <url> --key <vkey>
        Authenticate to a HyperInfer Gateway and persist credentials.
        --gateway / --url   Gateway base URL (e.g., https://gateway.example.com)
        --key / --api-key   Virtual API key (vk_...)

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
    HYPERCODE_A2A_TOKEN          Bearer token for A2A HTTP server authentication
    HYPERCODE_NO_UPDATE_CHECK    Disable the automatic update check (1 or true)

REPL COMMANDS:
    /compact                     Summarize older conversation turns to free context tokens
    /tokens                      Show current message count, estimated tokens, and config
    /model                       Show current model configuration
    /model <name>                Set the architect model
    /model editor <name>         Set the editor model
    /model compaction <name>     Set the compaction model
    /config list|set|unset|path  Manage configuration
    /providers                  List connected providers and presets
    /reset                       Clear conversation history (keeps system prompt)
    /skills [name]               List available skills or load one
    /update [--check|--version <ver>|--yes]
                                 Check for and install HyperCode updates
    /help                        Show available REPL slash commands
    /quit, /exit                 Exit HyperCode"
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
        "read_file" => {
            let path = parsed
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>");
            let start = parsed.get("start_line").and_then(|v| v.as_i64());
            let end = parsed.get("end_line").and_then(|v| v.as_i64());
            match (start, end) {
                (Some(s), Some(e)) => format!("read_file `{}` (lines {}-{})", path, s, e),
                (Some(s), None) => format!("read_file `{}` (from line {})", path, s),
                _ => format!("read_file `{}`", path),
            }
        }
        "grep" => {
            let pattern = parsed
                .get("pattern")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>");
            let path = parsed.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            format!("grep `{}` in `{}`", pattern, path)
        }
        "list_files" => {
            let path = parsed.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            format!("list_files `{}`", path)
        }
        _ => format!("{}({})", call.name, call.arguments),
    }
}

/// Terminal `EventSink` that prints live agent progress to stdout.
#[derive(Clone)]
pub struct TerminalEventSink {
    streamed_any: Arc<std::sync::atomic::AtomicBool>,
    activity: Arc<std::sync::Mutex<crate::tui::LiveActivityState>>,
}

impl TerminalEventSink {
    pub fn new() -> Self {
        Self {
            streamed_any: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            activity: Arc::new(std::sync::Mutex::new(crate::tui::LiveActivityState::new())),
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
            AgentEvent::PhaseChanged { phase, detail } => {
                let mut state = self.activity.lock().unwrap();
                state.set_phase(*phase, detail.clone());
                if *phase != crate::agent::AgentPhase::Idle {
                    println!("\x1b[90m{}\x1b[0m", state.format_status_line());
                }
            }
            AgentEvent::ToolStarted { tool_call, target } => {
                if target.is_empty() {
                    println!("\x1b[36m▸ Running {}...\x1b[0m", tool_call.name);
                } else {
                    println!(
                        "\x1b[36m▸ Running {} ({})...\x1b[0m",
                        tool_call.name, target
                    );
                }
            }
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
                        let formatted = crate::tui::render_markdown_for_terminal(
                            content,
                            crate::tui::current_terminal_size().cols,
                        );
                        println!("\x1b[36m●\x1b[0m {}", formatted);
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
            AgentEvent::CostLimitExceeded {
                current_cost_usd,
                max_cost_usd,
            } => {
                println!(
                    "\x1b[33m⚠ Cost limit reached: ${:.4} / ${:.4}\x1b[0m",
                    current_cost_usd, max_cost_usd
                );
            }
            AgentEvent::VerificationGatesCompleted {
                results,
                all_passed,
            } => {
                if *all_passed {
                    println!(
                        "\x1b[32m✓ All {} verification gate(s) passed\x1b[0m",
                        results.len()
                    );
                } else {
                    let failed = results.iter().filter(|g| !g.passed).count();
                    println!(
                        "\x1b[31m✗ {} of {} verification gate(s) failed\x1b[0m",
                        failed,
                        results.len()
                    );
                }
            }
            AgentEvent::SteerApplied { text } => {
                println!("\x1b[90m↪ steering: {}\x1b[0m", text);
            }
            AgentEvent::SteerDiscarded { count } => {
                println!("\x1b[90m↪ {} steering message(s) discarded\x1b[0m", count);
            }
            AgentEvent::SubagentStarted {
                role,
                profile,
                model,
                ..
            } => {
                println!(
                    "\x1b[90m🤖 Subagent started: {} ({:?}, {})\x1b[0m",
                    role, profile, model
                );
            }
            AgentEvent::SubagentCompleted {
                role,
                profile: _,
                steps_taken,
                is_error,
                ..
            } => {
                let status = if *is_error { "failed" } else { "completed" };
                println!(
                    "\x1b[90m🤖 Subagent {} {}: {} steps\x1b[0m",
                    role, status, steps_taken
                );
            }
            AgentEvent::PlanUpdated {
                explanation,
                steps,
                plan_revision,
            } => {
                let plan = crate::plan::PlanState {
                    explanation: explanation.clone(),
                    steps: steps.clone(),
                    plan_revision: *plan_revision,
                };
                for line in format_cli_plan_lines(&plan) {
                    println!("{}", line);
                }
            }
        }
    }
}

/// Format a plan snapshot for CLI/terminal output with all untrusted text
/// sanitized against ANSI escape injection and embedded newlines.
fn format_cli_plan_lines(plan: &crate::plan::PlanState) -> Vec<String> {
    let mut lines = Vec::with_capacity(plan.steps.len() + 2);
    lines.push(format!(
        "\x1b[36m📋 Plan ({}/{}):\x1b[0m",
        plan.completed_count(),
        plan.total_count()
    ));
    if let Some(expl) = plan.explanation.as_deref() {
        let safe_expl = crate::plan::sanitize_terminal_text(expl);
        if !safe_expl.trim().is_empty() {
            lines.push(format!("  {}", safe_expl));
        }
    }
    for step in &plan.steps {
        lines.push(format!(
            "  {} {}",
            step.status.icon(),
            crate::plan::sanitize_terminal_text(&step.content)
        ));
    }
    lines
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

/// Ask the UI loop a yes/no question over the update channel and await
/// the answer; a closed channel or dropped responder denies. Used for
/// the `/update` confirmation in TUI mode (spec §5).
pub async fn confirm_via_channel(
    tx: &tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>,
    prompt: String,
) -> bool {
    let (respond_to, rx) = tokio::sync::oneshot::channel();
    let sent = tx.send(crate::tui::UiUpdate::ApprovalRequest(
        crate::tui::ApprovalRequest {
            kind: crate::tui::ApprovalRequestKind::Confirm,
            preview: prompt,
            reason: String::new(),
            respond_to,
        },
    ));
    if sent.is_err() {
        return false;
    }
    rx.await.unwrap_or(false)
}

/// Decide the `/update` proceed gate. With a UI channel present the
/// question goes through the approval bridge and `stdin_confirm` is
/// **never** called (both outcomes); without a channel, non-interactive
/// refuses and interactive falls back to `stdin_confirm` (which prints
/// its own prompt lines, ignoring `prompt`).
async fn confirm_update(
    ui_tx: Option<&tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>>,
    prompt: &str,
    version: &str,
    interactive_tty: bool,
    stdin_confirm: &mut (dyn FnMut(&str) -> Result<bool, String> + Send),
) -> Result<bool, String> {
    if let Some(tx) = ui_tx {
        return Ok(confirm_via_channel(tx, prompt.to_string()).await);
    }
    if !interactive_tty {
        return Err(format!(
            "hypercode update: refusing to update non-interactively without --yes (would install {}). Re-run with --yes.",
            version
        ));
    }
    stdin_confirm(prompt)
}

/// `EventSink` bridge for the unified TUI loop: forwards `AgentEvent`
/// clones to the UI loop over the update channel (`AgentEvent: Clone`
/// verified, so no `TranscriptOp` translation layer is needed). Tracks
/// streamed deltas exactly like `TerminalEventSink`.
#[derive(Clone)]
pub struct ChannelEventSink {
    tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>,
    streamed_any: Arc<std::sync::atomic::AtomicBool>,
}

impl ChannelEventSink {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>) -> Self {
        Self {
            tx,
            streamed_any: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn take_streamed(&self) -> bool {
        self.streamed_any
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

impl EventSink for ChannelEventSink {
    fn on_event(&self, event: &AgentEvent) {
        if matches!(event, AgentEvent::AssistantDelta { .. }) {
            self.streamed_any
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = self.tx.send(crate::tui::UiUpdate::Agent(event.clone()));
    }
}

/// `ApprovalHandler` bridge for the unified TUI loop: sends the request
/// to the UI loop and awaits the oneshot answer. Channel closed or the
/// UI dropped the responder (turn cancelled) resolves to deny.
pub struct ChannelApprovalHandler {
    tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>,
}

impl ChannelApprovalHandler {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl ApprovalHandler for ChannelApprovalHandler {
    async fn approve(&self, call: &ToolCall, reason: &str) -> bool {
        let (respond_to, rx) = tokio::sync::oneshot::channel();
        let sent = self.tx.send(crate::tui::UiUpdate::ApprovalRequest(
            crate::tui::ApprovalRequest {
                kind: crate::tui::ApprovalRequestKind::Approval,
                preview: format_tool_call_preview(call),
                reason: reason.to_string(),
                respond_to,
            },
        ));
        if sent.is_err() {
            return false;
        }
        rx.await.unwrap_or(false)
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
    out.push_str("\nEndpoints:\n");
    if view.endpoints.is_empty() {
        out.push_str("  (none)\n");
    }
    for endpoint in &view.endpoints {
        let star = if view
            .default_endpoint
            .as_deref()
            .map(|d| d.eq_ignore_ascii_case(&endpoint.name))
            .unwrap_or(false)
        {
            " ★"
        } else {
            ""
        };
        let key_display = if endpoint.api_key_configured {
            endpoint.masked_key.as_deref().unwrap_or("[redacted]")
        } else {
            "—"
        };
        out.push_str(&format!(
            "  {} [{}] {} key: {}{}\n",
            endpoint.name, endpoint.kind, endpoint.base_url, key_display, star
        ));
    }
    out
}

/// Execute a gateway login subcommand and return the output string.
pub async fn run_login_command(store: &ConfigStore, cmd: &LoginCommand) -> Result<String, String> {
    // Validate gateway URL
    validate_endpoint_url(&cmd.gateway_url)?;

    // Validate API key
    if cmd.api_key.trim().is_empty() {
        return Err("API key must not be empty".to_string());
    }

    // Persist credentials
    store.set_key("gateway_url", &cmd.gateway_url)?;
    store.set_key("gateway_api_key", &cmd.api_key)?;

    // Probe the gateway
    let client = crate::gateway::GatewayClient::new(&cmd.gateway_url, Some(cmd.api_key.clone()))?;
    let probe = client.probe().await;

    let connected = probe.connected;
    let model_count = probe.models.len();
    let pii_active = probe.pii_redaction_active;
    let dashboard = probe.fleet_dashboard_url.clone();

    let mut out = String::new();
    out.push_str("Gateway login successful.\n");
    out.push_str(&format!("  Gateway: {}\n", cmd.gateway_url));
    out.push_str("  API Key: [redacted]\n");
    out.push_str(&format!("  Connected: {}\n", connected));
    out.push_str(&format!("  Models: {}\n", model_count));
    out.push_str(&format!("  PII Redaction: {}\n", pii_active));
    if let Some(url) = dashboard {
        out.push_str(&format!("  Dashboard: {}\n", url));
    }
    if !connected {
        if let Some(ref err) = probe.error {
            out.push_str(&format!("  Error: {}\n", err));
        }
    }
    Ok(out)
}

/// Execute the self-update subcommand and return the output string
/// (stdin confirmation; non-TUI behavior).
pub async fn run_update_command(cmd: &UpdateCommand) -> Result<String, String> {
    run_update_command_with_output(cmd, None).await
}

/// Like `run_update_command`, but when `ui_tx` is present (unified TUI
/// loop) the `[y/N]` confirmation and progress steps go over the UI
/// channel instead of stdin/stderr (spec §5).
pub async fn run_update_command_with_output(
    cmd: &UpdateCommand,
    ui_tx: Option<&tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>>,
) -> Result<String, String> {
    let opts = crate::updater::UpdateOptions {
        check_only: cmd.check,
        version: cmd.version.clone(),
        yes: cmd.yes,
        ..Default::default()
    };

    if cmd.check {
        let outcome = crate::updater::check_for_update(&opts.api_base)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(if outcome.update_available {
            format!(
                "hypercode {} → {}: update available. Run `hypercode update` to install.",
                outcome.current, outcome.latest
            )
        } else {
            format!(
                "hypercode {} is up to date (latest: {}).",
                outcome.current, outcome.latest
            )
        });
    }

    let resolved = crate::updater::resolve_update(&opts)
        .await
        .map_err(|e| e.to_string())?;

    // Confirmation gate: `--yes` skips; non-interactive without `--yes`
    // refuses rather than silently replacing the binary. In TUI mode the
    // same question goes through the approval bridge (confirm kind) and
    // stdin is never consulted (the UI loop owns it).
    if !cmd.yes {
        let prompt = format!(
            "Update hypercode {} → {} ({})? Proceed?",
            crate::updater::current_version(),
            resolved.version,
            resolved.target
        );
        let mut stdin_confirm = |_prompt: &str| -> Result<bool, String> {
            eprintln!(
                "Update hypercode {} → {} ({})?",
                crate::updater::current_version(),
                resolved.version,
                resolved.target
            );
            eprint!("Proceed? [y/N] ");
            std::io::stderr().flush().ok();
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| format!("failed to read confirmation: {e}"))?;
            let answer = line.trim().to_ascii_lowercase();
            Ok(answer == "y" || answer == "yes")
        };
        let proceed = confirm_update(
            ui_tx,
            &prompt,
            &resolved.version,
            crate::tui::is_interactive_tty(),
            &mut stdin_confirm,
        )
        .await?;
        if !proceed {
            return Ok("Update cancelled.".to_string());
        }
    }

    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = crate::updater::perform_update(&opts, &current_exe, &mut |step| {
        if let Some(tx) = ui_tx {
            let _ = tx.send(crate::tui::UiUpdate::System(step.to_string()));
        } else {
            eprintln!("\x1b[90m{}\x1b[0m", step);
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(out)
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

/// Output routing for `process_repl_input`: `Terminal` preserves the
/// historic println behavior for non-TUI paths; `Channel` sends
/// `UiUpdate`s to the UI loop and never prints. The agent's own events
/// already ride the channel sink in `Channel` mode, so command/turn-final
/// text that the terminal path prints is either a `UiUpdate` here or
/// carried by the forwarded `AgentEvent`s.
enum ReplOutput<'a> {
    Terminal {
        sink: &'a TerminalEventSink,
    },
    Channel {
        tx: &'a tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>,
        sink: &'a ChannelEventSink,
        cancel_slot: &'a Arc<std::sync::Mutex<Option<CancellationToken>>>,
    },
}

impl ReplOutput<'_> {
    fn channel_tx(&self) -> Option<&tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>> {
        match self {
            ReplOutput::Channel { tx, .. } => Some(tx),
            ReplOutput::Terminal { .. } => None,
        }
    }

    fn system(&mut self, msg: &str) {
        match self {
            ReplOutput::Terminal { .. } => println!("{}", msg),
            ReplOutput::Channel { tx, .. } => {
                let _ = tx.send(crate::tui::UiUpdate::System(msg.to_string()));
            }
        }
    }

    fn error(&mut self, msg: &str) {
        match self {
            ReplOutput::Terminal { .. } => eprintln!("\x1b[31m{}\x1b[0m", msg),
            ReplOutput::Channel { tx, .. } => {
                let _ = tx.send(crate::tui::UiUpdate::Error(msg.to_string()));
            }
        }
    }

    /// `/reset`/`/clear`: clear history, then show `msg`.
    fn reset_transcript(&mut self, msg: &str) {
        match self {
            ReplOutput::Terminal { .. } => println!("{}", msg),
            ReplOutput::Channel { tx, .. } => {
                let _ = tx.send(crate::tui::UiUpdate::ClearTranscript);
                let _ = tx.send(crate::tui::UiUpdate::System(msg.to_string()));
            }
        }
    }

    fn assistant_outcome(&mut self, final_response: &str) {
        match self {
            ReplOutput::Terminal { sink } => {
                if !sink.take_streamed() && !final_response.trim().is_empty() {
                    println!("\n\x1b[1;36mAssistant:\x1b[0m\n{}\n", final_response);
                }
            }
            ReplOutput::Channel { sink, .. } => {
                // Events (AssistantResponse/TurnCompleted) already carry
                // the final text; just reset the streamed flag.
                sink.take_streamed();
            }
        }
    }

    fn turn_cancelled(&mut self) {
        match self {
            ReplOutput::Terminal { sink } => {
                sink.take_streamed();
                println!("\n[Turn canceled]\n");
            }
            ReplOutput::Channel { tx, sink, .. } => {
                sink.take_streamed();
                let _ = tx.send(crate::tui::UiUpdate::System("[Turn canceled]".to_string()));
            }
        }
    }

    fn turn_error(&mut self, e: &AgentError) {
        match self {
            ReplOutput::Terminal { sink } => {
                sink.take_streamed();
                eprintln!("\n\x1b[31;1mError:\x1b[0m {}\n", e);
            }
            ReplOutput::Channel { tx, sink, .. } => {
                sink.take_streamed();
                let _ = tx.send(crate::tui::UiUpdate::Error(format!("Error: {}", e)));
            }
        }
    }
}

/// Owned state of the unified-loop agent task (spec §1).
struct AgentTaskArgs {
    cmd_rx: tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiCmd>,
    update_tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiUpdate>,
    channel_sink: ChannelEventSink,
    agent: Agent,
    sandbox_label: String,
    eff: crate::config::EffectiveRuntimeConfig,
    model_cache: crate::models::ModelDiscoveryCache,
    last_discovered: Vec<crate::models::DiscoveredModelInfo>,
    steer_queue: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    mode_slot: Arc<std::sync::Mutex<ApprovalMode>>,
    cancel_slot: Arc<std::sync::Mutex<Option<CancellationToken>>>,
    subagent_completion_rx: Arc<
        tokio::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<crate::subagent_registry::SubagentCompletion>,
        >,
    >,
}

fn cancel_slot_token(slot: &Arc<std::sync::Mutex<Option<CancellationToken>>>) {
    if let Some(token) = slot.lock().unwrap().as_ref() {
        token.cancel();
    }
}

/// Run the blocking crossterm UI loop off the async runtime:
/// `run_tui_loop` blocks in `event::poll`, so calling it directly from
/// `run_cli` would pin a runtime worker thread (starving the agent task
/// on current-thread/single-core runtimes). The owned loop state moves
/// into the blocking closure; raw-mode/enhancement guards drop inside
/// it, channels close identically when it returns, and a join error
/// (panic) surfaces as an ordinary `io` error.
async fn run_tui_loop_blocking(
    viewport: crate::tui::TuiViewport,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<crate::tui::UiCmd>,
    update_rx: tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let mut viewport = viewport;
        crate::tui::run_tui_loop(&mut viewport, cmd_tx, update_rx)
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))?
}

/// Agent task: owns the agent and runs prompts sequentially (the command
/// channel is the prompt queue). While a prompt runs, a `select!` still
/// receives commands: steers go straight to the steer queue, mode changes
/// write the slot (visible at the next step boundary), cancels fire the
/// turn token, and further prompts are stashed in `pending`. Channel
/// close cancels the current token and exits.
async fn run_agent_task(mut args: AgentTaskArgs) {
    use crate::tui::{UiCmd, UiUpdate};

    // Non-blocking background update check, surfaced on the status line.
    if crate::updater::update_check_enabled(&|key| std::env::var(key).ok()) {
        let tx = args.update_tx.clone();
        tokio::spawn(async move {
            if let Some(outcome) =
                crate::updater::check_with_cache(crate::updater::DEFAULT_API_BASE).await
            {
                if outcome.update_available {
                    let _ = tx.send(UiUpdate::UpdateNotice(format!(
                        "update available: v{} — run /update or hypercode update",
                        outcome.latest
                    )));
                }
            }
        });
    }

    const MAX_CONSECUTIVE_REACTIVE_TURNS: usize = 8;
    let mut pending: std::collections::VecDeque<UiCmd> = std::collections::VecDeque::new();
    let mut subagent_rx_open = true;
    let mut consecutive_reactive_turns: usize = 0;
    loop {
        let cmd = match pending.pop_front() {
            Some(cmd) => {
                consecutive_reactive_turns = 0;
                Some(cmd)
            }
            None => {
                // Idle: wait for either a user command or a subagent completion.
                // Lock the subagent completion receiver before the select so the
                // guard lives long enough for the recv() future.
                let mut sub_rx = args.subagent_completion_rx.lock().await;
                tokio::select! {
                    biased;
                    maybe_cmd = args.cmd_rx.recv() => {
                        drop(sub_rx);
                        consecutive_reactive_turns = 0;
                        maybe_cmd
                    }
                    maybe_completion = sub_rx.recv(), if subagent_rx_open => {
                        let Some(first) = maybe_completion else {
                            subagent_rx_open = false;
                            drop(sub_rx);
                            continue;
                        };
                        // Subagent completed while idle — drain any others that
                        // arrived simultaneously, then trigger a reactive turn.
                        let mut completions = vec![first];
                        while let Ok(c) = sub_rx.try_recv() {
                            completions.push(c);
                        }
                        drop(sub_rx);
                        let messages: Vec<String> = completions
                            .iter()
                            .map(crate::subagent_registry::format_completion_message)
                            .collect();
                        let combined = messages.join("\n\n");
                        if consecutive_reactive_turns >= MAX_CONSECUTIVE_REACTIVE_TURNS {
                            // Defer results to the next user turn via steer_queue so
                            // the model still sees them without starting another auto turn.
                            if let Ok(mut q) = args.steer_queue.lock() {
                                q.push_back(combined.clone());
                            }
                            let notice = format!(
                                "Background subagent results arrived ({} completion(s)), but the reactive follow-up limit ({}) was reached. Deferred to your next prompt.\n{}",
                                completions.len(),
                                MAX_CONSECUTIVE_REACTIVE_TURNS,
                                combined
                            );
                            let _ = args.update_tx.send(UiUpdate::System(notice));
                            continue;
                        }
                        consecutive_reactive_turns += 1;
                        let notice = format!(
                            "Background subagent results arrived ({} completion(s)). Processing...",
                            completions.len()
                        );
                        let _ = args.update_tx.send(UiUpdate::System(notice));
                        if !run_one_prompt(&mut args, vec![combined], &mut pending).await {
                            break;
                        }
                        continue;
                    }
                }
            }
        };
        let Some(cmd) = cmd else {
            cancel_slot_token(&args.cancel_slot);
            break;
        };
        match cmd {
            // Idle steer is a normal submission (spec §7; the UI loop
            // also converts, this is the defensive half).
            UiCmd::Prompt(text) | UiCmd::Steer(text) => {
                if text.starts_with('/') {
                    // Slash commands always run solo (parsing/routing).
                    if !run_one_prompt(&mut args, vec![text], &mut pending).await {
                        break;
                    }
                } else {
                    // Batch consecutive plain prompts that are already
                    // queued: introduced together as one turn, not one
                    // by one. Stops at the first slash command or any
                    // non-prompt command (left buffered for next round).
                    let mut batch = vec![text];
                    loop {
                        match pending.pop_front() {
                            Some(UiCmd::Prompt(next)) if !next.starts_with('/') => {
                                batch.push(next);
                            }
                            Some(other) => {
                                pending.push_front(other);
                                break;
                            }
                            None => match args.cmd_rx.try_recv() {
                                Ok(UiCmd::Prompt(next)) if !next.starts_with('/') => {
                                    batch.push(next);
                                }
                                Ok(other) => {
                                    pending.push_front(other);
                                    break;
                                }
                                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                                    break;
                                }
                            },
                        }
                    }
                    if !run_one_prompt(&mut args, batch, &mut pending).await {
                        break;
                    }
                }
            }
            UiCmd::CancelTurn => {
                // Idle: nothing to cancel.
            }
            UiCmd::SetApprovalMode(mode) => {
                args.agent.set_approval_mode(mode);
                args.agent.persist_ui_state();
                let _ = args.update_tx.send(UiUpdate::ApprovalModeChanged(mode));
            }
            UiCmd::Shutdown => break,
            UiCmd::PromoteQueuedToSteer => {
                // Idle: nothing to promote (turn already finished).
            }
        }
    }
}

/// Run one prompt to completion, servicing steer/mode/cancel commands
/// mid-turn via `select!`. Returns `false` when the task should exit
/// (`/quit` executed, shutdown, or the UI channel closed).
async fn run_one_prompt(
    args: &mut AgentTaskArgs,
    prompts: Vec<String>,
    pending: &mut std::collections::VecDeque<crate::tui::UiCmd>,
) -> bool {
    use crate::tui::{UiCmd, UiUpdate};

    // One PromptStarted per batched prompt (flips each queued entry and
    // decrements the queued count); the turn itself sees one combined
    // user message joining them in order.
    for prompt in &prompts {
        let _ = args.update_tx.send(UiUpdate::PromptStarted(prompt.clone()));
    }
    let text = prompts.join("\n\n");
    let mut shutdown = false;
    // The turn future borrows `args.agent` mutably; keep it (and the
    // output handle borrowing other fields) inside this scope so the
    // borrows end before the echo code below reads `args.agent` again.
    let cont = {
        let mut output = ReplOutput::Channel {
            tx: &args.update_tx,
            sink: &args.channel_sink,
            cancel_slot: &args.cancel_slot,
        };
        let fut = process_repl_input(
            &mut args.agent,
            &mut output,
            &args.sandbox_label,
            &text,
            &args.eff,
            &args.model_cache,
            &mut args.last_discovered,
        );
        tokio::pin!(fut);

        let mut completed: Option<bool> = None;
        loop {
            tokio::select! {
                res = &mut fut => {
                    completed = Some(res);
                    break;
                }
                maybe_cmd = args.cmd_rx.recv() => {
                    match maybe_cmd {
                        None => {
                            cancel_slot_token(&args.cancel_slot);
                            shutdown = true;
                            break;
                        }
                        Some(UiCmd::Steer(steer_text)) => {
                            args.steer_queue.lock().unwrap().push_back(steer_text);
                        }
                        Some(UiCmd::CancelTurn) => {
                            cancel_slot_token(&args.cancel_slot);
                        }
                        Some(UiCmd::SetApprovalMode(mode)) => {
                            *args.mode_slot.lock().unwrap() = mode;
                            let _ = args.update_tx.send(UiUpdate::ApprovalModeChanged(mode));
                        }
                        Some(UiCmd::Shutdown) => {
                            cancel_slot_token(&args.cancel_slot);
                            shutdown = true;
                            break;
                        }
                        Some(UiCmd::PromoteQueuedToSteer) => {
                            if let Some(pos) =
                                pending.iter().position(|c| matches!(c, UiCmd::Prompt(_)))
                            {
                                let cmd = pending.remove(pos).unwrap();
                                if let UiCmd::Prompt(text) = cmd {
                                    args.steer_queue
                                        .lock()
                                        .unwrap()
                                        .push_back(text);
                                }
                            }
                        }
                        Some(cmd @ UiCmd::Prompt(_)) => {
                            pending.push_back(cmd);
                        }
                    }
                }
            }
        }
        // On shutdown the token was cancelled above; drain the turn so
        // its final events/cleanup complete before the task exits.
        match completed {
            Some(res) => res,
            None => (&mut fut).await,
        }
    };

    // Mode + active model echo (covers /approval, /mode, /model, /resume) and
    // model discovery refresh for completion, mirroring the old loop tail.
    let _ = args
        .update_tx
        .send(UiUpdate::ApprovalModeChanged(args.agent.approval_mode()));
    let _ = args
        .update_tx
        .send(UiUpdate::ModelChanged(args.agent.model().to_string()));
    // Persist the current approval mode to the session store.
    args.agent.persist_ui_state();
    if !args.last_discovered.is_empty() {
        let mut models: Vec<String> = args.last_discovered.iter().map(|m| m.id.clone()).collect();
        models.push(args.agent.model().to_string());
        let _ = args.update_tx.send(UiUpdate::ModelsUpdated(models));
    }

    let should_exit = !cont || shutdown;
    let _ = args.update_tx.send(UiUpdate::TurnFinished { should_exit });
    !should_exit
}

/// Process a single REPL input line (slash commands or agent turn).
/// Returns `false` when the user requests to exit (`/quit`).
#[allow(clippy::too_many_arguments)]
async fn process_repl_input(
    agent: &mut Agent,
    output: &mut ReplOutput<'_>,
    sandbox_label: &str,
    trimmed: &str,
    eff: &crate::config::EffectiveRuntimeConfig,
    model_cache: &crate::models::ModelDiscoveryCache,
    last_discovered: &mut Vec<crate::models::DiscoveredModelInfo>,
) -> bool {
    if let Some(cmd_res) = parse_repl_command(trimmed) {
        match cmd_res {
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
                            output.error(&err);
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
                        output.error(&err);
                        return true;
                    }
                    (None, Some(_), Some(_)) => {
                        // Should not happen given parser, but handle gracefully
                        let err =
                            "Invalid /model syntax. Use /model [name|N] or /model [role] <name>."
                                .to_string();
                        output.error(&err);
                        return true;
                    }
                };
                output.system(&msg);
            }
            Ok(cmd @ (ReplCommand::Reset | ReplCommand::Clear)) => {
                let (msg, _) = execute_repl_command(agent, cmd, sandbox_label).await;
                output.reset_transcript(&msg);
            }
            Ok(ReplCommand::Update {
                check,
                version,
                yes,
            }) => {
                // TUI path: reuse the CLI update flow, which prompts y/N
                // unless --yes is passed. Progress prints below the input.
                let cmd = crate::cli::UpdateCommand {
                    check,
                    version,
                    yes,
                };
                match crate::cli::run_update_command_with_output(&cmd, output.channel_tx()).await {
                    Ok(out) => output.system(&out),
                    Err(err) => output.error(&err),
                }
            }
            Ok(ReplCommand::Execute) => {
                if agent.approval_mode() == ApprovalMode::ChatOnly {
                    output.error(
                        "Cannot run /execute from Chat mode; switch to Plan or Build mode first.",
                    );
                    return true;
                }
                let Some(plan) = agent.plan_state().filter(|p| !p.is_empty()) else {
                    output.error(
                        "No active plan to execute. Create a plan first (e.g. in Plan mode).",
                    );
                    return true;
                };
                if agent.approval_mode() == ApprovalMode::Plan {
                    let target = agent.previous_build_mode();
                    agent.set_approval_mode(target);
                    agent.persist_ui_state();
                    if let Some(tx) = output.channel_tx() {
                        let _ = tx.send(crate::tui::UiUpdate::ApprovalModeChanged(target));
                    }
                }
                output.system(&format!(
                    "Executing plan in {} mode ({}) ({}/{} completed)...",
                    agent.approval_mode().label(),
                    agent.approval_mode().as_str(),
                    plan.completed_count(),
                    plan.total_count()
                ));
                let exec_prompt = plan.format_for_execution_prompt();
                let (cancel, ctrl_c_handle) = match output {
                    ReplOutput::Channel { cancel_slot, .. } => {
                        let token = CancellationToken::new();
                        *cancel_slot.lock().unwrap() = Some(token.clone());
                        (token, None)
                    }
                    ReplOutput::Terminal { .. } => {
                        let token = CancellationToken::new();
                        let handle = tokio::spawn({
                            let cancel_inner = token.clone();
                            async move {
                                if tokio::signal::ctrl_c().await.is_ok() {
                                    cancel_inner.cancel();
                                }
                            }
                        });
                        (token, Some(handle))
                    }
                };
                let turn_res = agent.run_turn_with_cancel(exec_prompt, cancel).await;
                if let Some(handle) = ctrl_c_handle {
                    handle.abort();
                }
                if let ReplOutput::Channel { cancel_slot, .. } = output {
                    *cancel_slot.lock().unwrap() = None;
                }
                match turn_res {
                    Ok(outcome) => output.assistant_outcome(&outcome.final_response),
                    Err(AgentError::Cancelled) => output.turn_cancelled(),
                    Err(e) => output.turn_error(&e),
                }
                return true;
            }
            Ok(cmd) => {
                let (msg, should_exit) = execute_repl_command(agent, cmd, sandbox_label).await;
                if should_exit {
                    return false;
                }
                output.system(&msg);
            }
            Err(msg) => {
                output.error(&msg);
            }
        }
        return true;
    }

    // Channel (TUI) mode: publish the token in the shared slot so the
    // agent task can cancel it on UiCmd::CancelTurn, and skip the SIGINT
    // handler (raw mode delivers Ctrl-C as a key). Terminal mode keeps
    // the historic ctrl_c handler.
    let (cancel, ctrl_c_handle) = match output {
        ReplOutput::Channel { cancel_slot, .. } => {
            let token = CancellationToken::new();
            *cancel_slot.lock().unwrap() = Some(token.clone());
            (token, None)
        }
        ReplOutput::Terminal { .. } => {
            let token = CancellationToken::new();
            let handle = tokio::spawn({
                let cancel_inner = token.clone();
                async move {
                    if tokio::signal::ctrl_c().await.is_ok() {
                        cancel_inner.cancel();
                    }
                }
            });
            (token, Some(handle))
        }
    };

    let turn_res = agent.run_turn_with_cancel(trimmed, cancel).await;
    if let Some(handle) = ctrl_c_handle {
        handle.abort();
    }
    if let ReplOutput::Channel { cancel_slot, .. } = output {
        *cancel_slot.lock().unwrap() = None;
    }

    match turn_res {
        Ok(outcome) => output.assistant_outcome(&outcome.final_response),
        Err(AgentError::Cancelled) => output.turn_cancelled(),
        Err(e) => output.turn_error(&e),
    }
    true
}

/// Entrypoint for running the `hypercode` CLI (single-shot or interactive REPL).
/// Explicit CLI flags win over recipe stage settings.
pub fn apply_cli_precedence(plan: &mut RecipePlan, model_explicit: bool, approval_explicit: bool) {
    if model_explicit {
        for stage in &mut plan.stages {
            stage.model = None;
        }
    }
    if approval_explicit {
        for stage in &mut plan.stages {
            stage.approval_mode = None;
        }
    }
}

/// Run every stage of a plan in order, restoring the agent's model and
/// approval mode afterwards even on failure.
pub async fn run_recipe_plan(agent: &mut Agent, plan: &RecipePlan) -> Result<Vec<String>, String> {
    let original_model = agent.model().to_string();
    let original_approval = agent.approval_mode();
    let mut responses = Vec::new();
    let mut result = Ok(());

    for stage in &plan.stages {
        agent.set_model(
            stage
                .model
                .clone()
                .unwrap_or_else(|| original_model.clone()),
        );
        let approval = match &stage.approval_mode {
            Some(mode) => match ApprovalMode::parse_str(mode) {
                Some(mode) => mode,
                None => {
                    result = Err(format!(
                        "unknown approval mode '{}' in recipe '{}'",
                        mode, stage.recipe_title
                    ));
                    break;
                }
            },
            None => original_approval,
        };
        agent.set_approval_mode(approval);

        match agent.run_turn(stage.instructions.clone()).await {
            Ok(outcome) => responses.push(outcome.final_response),
            Err(err) => {
                result = Err(format!(
                    "recipe stage '{}' failed: {}",
                    stage.recipe_title, err
                ));
                break;
            }
        }
    }

    agent.set_model(original_model);
    agent.set_approval_mode(original_approval);
    result.map(|_| responses)
}

pub async fn run_cli(opts: CliOptions) -> Result<(), CliError> {
    if opts.show_help {
        println!("{}", CliOptions::help_text());
        return Ok(());
    }

    if opts.show_version {
        println!("hypercode {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    // Handle config subcommand before building any LLM client
    if let Some(ref cmd) = opts.config_command {
        let store = ConfigStore::default_location()?;
        let out = run_config_command(&store, cmd)?;
        println!("{}", out);
        return Ok(());
    }

    // Handle login subcommand before building any LLM client
    if let Some(ref cmd) = opts.login_command {
        let store = ConfigStore::default_location()?;
        let out = run_login_command(&store, cmd).await?;
        println!("{}", out);
        return Ok(());
    }

    // Handle self-update subcommand before building any LLM client
    if let Some(ref cmd) = opts.update_command {
        let out = run_update_command(cmd).await?;
        println!("{}", out);
        return Ok(());
    }

    // Handle providers subcommand before building any LLM client
    if let Some(ref cmd) = opts.providers_command {
        let out = crate::providers::run_providers_command(cmd.clone()).await?;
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

    // Resolve the workspace: worktree isolation and recipe paths both depend
    // on the effective workspace root.
    let (tool_ctx, workspace_path) = if let Some(ref wt_name) = opts.worktree {
        let wt = crate::worktree::WorktreeManager::create(&opts.workspace, wt_name)
            .map_err(|e| format!("Failed to create worktree '{}': {}", wt_name, e))?;
        let wt_path = wt.worktree_path();
        let branch = wt.info().branch.clone();
        let base_tool_ctx = ToolContext::new(&opts.workspace);
        let tool_ctx = wt.confined_tool_context(&base_tool_ctx);
        eprintln!("Worktree: {} (branch: {})", wt_path.display(), branch);
        (tool_ctx, wt_path.to_path_buf())
    } else {
        let base_tool_ctx = ToolContext::new(&opts.workspace);
        (base_tool_ctx, opts.workspace.clone())
    };

    // Resolve a recipe (if any) before building the client so its model and
    // approval settings can participate in this run.
    let mut recipe_plan: Option<RecipePlan> = None;
    if let Some(run) = &opts.run_command {
        let recipe_path = crate::recipe::resolve_recipe_path(&workspace_path, &run.recipe)?;
        let root = crate::recipe::load_recipe_file(&recipe_path)?;
        let mut plan = crate::recipe::build_plan(&root, &run.params, &workspace_path)?;
        apply_cli_precedence(&mut plan, opts.model.is_some(), opts.approval_mode_explicit);
        recipe_plan = Some(plan);
    }

    let eff = resolve_effective_config(&persisted, &cli_overrides, |key| std::env::var(key).ok())?;

    let (client, mut model) = build_client_and_model(&opts).await?;

    let mut ws_context = WorkspaceContext::discover(&workspace_path);
    if persisted.settings.memory.enabled {
        ws_context.memory_files = crate::memory::tier0::Tier0Memory::load(
            &workspace_path,
            persisted.settings.memory.tier0_token_cap,
        )
        .files;
    }

    let tool_ctx = tool_ctx.with_output_filter_config(OutputFilterConfig {
        use_rtk: opts.use_rtk,
        ..Default::default()
    });
    // LSP diagnostics loop: warm servers on first touch, feed diagnostics
    // into edit/write results; HYPERCODE_NO_LSP=1 disables it entirely.
    let lsp_manager = if crate::lsp::LspManager::enabled() {
        Some(std::sync::Arc::new(crate::lsp::LspManager::new(
            &ws_context.workspace_root,
        )))
    } else {
        None
    };

    let (tool_ctx, sandbox_label) = if let Some(ref sb_name) = opts.openshell_sandbox {
        (
            tool_ctx.with_command_runner(OpenShellRunner::new(sb_name.clone())),
            format!("NVIDIA OpenShell ({})", sb_name),
        )
    } else {
        (
            tool_ctx.with_command_runner(HostRunner),
            "Host (secret-env stripped)".to_string(),
        )
    };
    // Thread the manager into every tool call's context (the context is
    // cloned per call, so this one attach reaches edit/write/read).
    let tool_ctx = if let Some(manager) = &lsp_manager {
        tool_ctx.with_lsp(manager.clone())
    } else {
        tool_ctx
    };

    let loaded_settings = ConfigStore::default_location()
        .map(|store| store.load_settings())
        .unwrap_or_default();

    // Resolve optional remote memory gateway from endpoints
    let remote_gateway = eff
        .endpoints
        .iter()
        .filter(|ep| ep.kind == "gateway" && !ep.base_url.is_empty())
        .find_map(|ep| {
            ep.api_key
                .as_ref()
                .filter(|k| !k.is_empty())
                .map(|k| (ep.base_url.clone(), k.clone()))
        });

    // Initialize memory runtime (best-effort)
    let memory_runtime = crate::memory::runtime::MemoryRuntime::init_with_remote(
        &workspace_path,
        &loaded_settings,
        Some((client.clone(), "hypercode".to_string())),
        remote_gateway,
    );

    let agent_config = AgentConfig {
        model: model.clone(),
        editor_model: eff.editor_model.clone(),
        compaction_model: eff.compaction_model.clone(),
        max_steps: opts.max_steps,
        approval_mode: eff.approval_mode,
        compaction: loaded_settings.compaction,
        max_cost_usd: opts.max_cost_usd,
        subagents: loaded_settings.subagents,
        ..Default::default()
    };

    if opts.a2a_stdio {
        let server = A2aServer::new(
            "stdio://hypercode",
            agent_config,
            client,
            ToolRegistry::with_default_agent_tools(),
            tool_ctx,
            ws_context,
        );
        return server.serve_stdio().await.map_err(CliError::from);
    }

    if opts.acp {
        let agent_config = agent_config.clone();
        let client = client.clone();
        let acp_tool_ctx = tool_ctx.clone();
        let acp_root = ws_context.workspace_root.clone();
        let factory_root = acp_root.clone();
        let factory_config = agent_config.clone();
        let factory = Arc::new(move |cwd: PathBuf| {
            // Keep the CLI's configured context (sandbox runner, LSP, output
            // filters) and only re-root it at the (confined) session cwd.
            let mut child_ctx = acp_tool_ctx.clone();
            child_ctx.workspace_root = cwd.clone();
            child_ctx.sandbox_policy =
                crate::sandbox::SandboxPolicy::restricted_for_workspace(&cwd);
            child_ctx.protected_paths = vec![cwd.join(".git"), cwd.join(".hypercode")];
            if cwd != factory_root {
                // A worktree session must not drive the main workspace's LSP.
                child_ctx.lsp = None;
            }
            let ws = WorkspaceContext::discover(&cwd);
            Agent::new(
                factory_config.clone(),
                client.clone(),
                ToolRegistry::with_default_agent_tools(),
                child_ctx,
            )
            .with_discovered_context(&ws)
        });
        let store = SessionStore::open_default().ok().map(Arc::new);
        let default_endpoint_name =
            crate::config::pick_default_endpoint(&eff.endpoints, eff.default_endpoint.as_deref())
                .map(|ep| ep.name.clone());
        let mut model_options: Vec<crate::acp::AcpModelOption> = Vec::new();
        // Best-effort parallel model discovery with a per-source 3s timeout so
        // ACP v2 clients (e.g. T3 Code) receive provider-labeled models from
        // every healthy endpoint and route non-default endpoints accurately.
        if let Ok(discovered) = crate::models::discover_models_from_config_with_timeout(
            &eff,
            std::time::Duration::from_secs(3),
        )
        .await
        {
            for m in discovered {
                if m.id.is_empty() || m.id.to_ascii_lowercase().contains("embedding") {
                    continue;
                }
                let is_named_endpoint = eff
                    .endpoints
                    .iter()
                    .any(|ep| ep.name.eq_ignore_ascii_case(&m.provider));
                let is_default_endpoint = default_endpoint_name
                    .as_deref()
                    .map(|d| d.eq_ignore_ascii_case(&m.provider))
                    .unwrap_or(false);
                let already_qualified =
                    m.id.split_once('/')
                        .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case(&m.provider));
                let needs_prefix = !m.provider.is_empty()
                    && !already_qualified
                    && ((is_named_endpoint && !is_default_endpoint)
                        || m.provider.eq_ignore_ascii_case("antigravity"));
                let value = if needs_prefix {
                    format!("{}/{}", m.provider, m.id)
                } else {
                    m.id.clone()
                };
                if model_options.iter().any(|x| x.value == value) {
                    continue;
                }
                let name = if m.provider.is_empty() {
                    m.id.clone()
                } else {
                    format!("{} ({})", m.id, m.provider)
                };
                let description = (!m.provider.is_empty()).then_some(m.provider);
                model_options.push(crate::acp::AcpModelOption {
                    value,
                    name,
                    description,
                });
            }
        }
        // Keep the active default model first (preserving its provider label if
        // discovered), and ensure configured editor/compaction models are listed.
        if let Some(pos) = model_options
            .iter()
            .position(|x| x.value == agent_config.model)
        {
            let active = model_options.remove(pos);
            model_options.insert(0, active);
        } else if !agent_config.model.is_empty() {
            model_options.insert(
                0,
                crate::acp::AcpModelOption::plain(agent_config.model.clone()),
            );
        }
        for m in [&agent_config.editor_model, &agent_config.compaction_model]
            .into_iter()
            .flatten()
        {
            if !m.is_empty() && !model_options.iter().any(|x| x.value == *m) {
                model_options.push(crate::acp::AcpModelOption::plain(m.clone()));
            }
        }
        let dispatcher = AcpDispatcher::new(factory, store, ws_context.workspace_root.clone())
            .with_model_options(model_options)
            .with_require_initialize(true);
        let mut inbound = StdioInbound::new();
        let (outbound, writer) = spawn_stdio_writer();
        dispatcher.serve(&mut inbound, outbound).await;
        // Sessions hold sink/handler clones of the outbound sender: the
        // dispatcher must be dropped or the writer never sees the channel
        // close and this await would hang.
        drop(dispatcher);
        let _ = writer.await;
        return Ok(());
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
            ToolRegistry::with_default_agent_tools(),
            tool_ctx,
            ws_context,
        )
        .with_cli_overrides(cli_overrides);
        let server = match crate::session::SessionStore::open_default() {
            Ok(store) => server.with_session_store(std::sync::Arc::new(store)),
            Err(e) => {
                eprintln!("Warning: web sessions will not persist: {e}");
                server
            }
        };
        return server.serve_localhost(port).await.map_err(CliError::from);
    }

    if let Some(port) = opts.a2a_port {
        let ip = crate::a2a::validate_a2a_bind_and_auth(&opts.a2a_bind, opts.a2a_token.as_deref())?;
        let socket_addr = std::net::SocketAddr::new(ip, port);
        let bind_addr = socket_addr.to_string();
        let url = format!("http://{}", bind_addr);
        let auth_enabled = opts
            .a2a_token
            .as_deref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
        let auth_status = if auth_enabled {
            "bearer"
        } else {
            "disabled (loopback only)"
        };
        println!(
            "HyperCode A2A server listening on {} (auth: {}, AgentCard: {}/.well-known/agent.json)",
            url, auth_status, url
        );
        let server = A2aServer::new_with_config(
            url,
            agent_config,
            client,
            ToolRegistry::with_default_agent_tools(),
            tool_ctx,
            ws_context,
            crate::a2a::A2aServerConfig {
                bearer_token: opts.a2a_token,
                ..Default::default()
            },
        );
        let result = server.serve_http(&bind_addr).await;
        if let Some(manager) = &lsp_manager {
            manager.shutdown().await;
        }
        return result.map_err(CliError::from);
    }

    let event_sink = TerminalEventSink::new();
    let model_cache = crate::models::ModelDiscoveryCache::default();
    let mut last_discovered = Vec::new();
    let mut agent = Agent::new(
        agent_config,
        client,
        ToolRegistry::with_default_agent_tools(),
        tool_ctx,
    )
    .with_discovered_context(&ws_context)
    .with_approval_handler(TerminalApprovalHandler);

    // Attach memory store if initialized
    if let Some(mem) = memory_runtime {
        agent = agent.with_memory_store(mem.store, mem.write_approval);
    }
    agent = if recipe_plan.is_some() {
        agent.with_event_sink(crate::agent::NoopEventSink)
    } else {
        agent.with_event_sink(event_sink.clone())
    };

    // Honor `enabled && auto_load` servers from mcp.json. Best-effort: a
    // failing server prints a warning and never blocks startup.
    if recipe_plan.is_none() {
        let mcp = agent.mcp_manager().clone();
        let is_interactive =
            opts.prompt.is_none() && !opts.a2a_stdio && opts.a2a_port.is_none() && !opts.acp;

        if is_interactive {
            // Interactive TUI/REPL: spawn each auto_load server in its own
            // background task so the TUI renders immediately. Tools sync
            // automatically before the first turn via the dirty flag.
            let names = mcp.auto_load_server_names().await;
            for name in names {
                let mcp = mcp.clone();
                tokio::spawn(async move {
                    match mcp.connect_server(&name).await {
                        Ok(_) => tracing::info!("MCP server '{}' connected", name),
                        Err(e) => tracing::warn!("MCP server '{}' auto_load failed: {}", name, e),
                    }
                });
            }
        } else {
            // Headless single-shot (-p) mode: await all connections so tools
            // are ready before the prompt runs.
            let results = mcp.connect_auto_load().await;
            for (name, result) in &results {
                if let Err(e) = result {
                    eprintln!("Warning: MCP server '{}' auto_load failed: {}", name, e);
                }
            }
            if !results.is_empty() {
                agent.sync_mcp_tools().await;
            }
        }
    }

    // Session store: best-effort open, attach to agent
    let store = match crate::session::SessionStore::open_default() {
        Ok(s) => Some(std::sync::Arc::new(s)),
        Err(e) => {
            eprintln!("Warning: could not open session store: {}", e);
            None
        }
    };

    let mut restored_history: Option<Vec<hyperinfer_core::ChatMessage>> = None;
    let mut resumed = false;
    if let Some(ref target) = opts.resume {
        if let Some(ref store) = store {
            let ws = agent.workspace_root().to_string_lossy().to_string();

            // If target is "latest" (the default when --resume is given without an arg),
            // and we're on an interactive TTY with workspace sessions, show the picker.
            // Skip the picker for scripted (-p) or web/daemon modes.
            let effective_target = if target == "latest"
                && crate::tui::is_interactive_tty()
                && opts.prompt.is_none()
                && std::io::stderr().is_terminal()
            {
                match store.list_workspace_sessions(&ws, 10) {
                    Ok(sessions) if !sessions.is_empty() => {
                        match pick_session_interactive(&sessions) {
                            Some(Picked::Session(id)) => Some(id),
                            Some(Picked::Fresh) => {
                                // User chose fresh session — skip resume entirely
                                eprintln!("Starting fresh session (no resume).");
                                None
                            }
                            Some(Picked::Abort) => {
                                // Ctrl-C: exit cleanly before any session/agent work
                                return Ok(());
                            }
                            None => {
                                // Picker failed — fall back to latest
                                Some(target.clone())
                            }
                        }
                    }
                    _ => Some(target.clone()),
                }
            } else {
                Some(target.clone())
            };

            let session = if let Some(et) = &effective_target {
                match store.find_by_prefix(et, Some(&ws)) {
                    Ok(Some(s)) => Some(s),
                    Ok(None) => match store.find_by_prefix(et, None) {
                        Ok(Some(s)) => Some(s),
                        Ok(None) => {
                            eprintln!("No session found matching '{}'", et);
                            // List recent sessions for this workspace
                            if let Ok(recent) = store.list_workspace_sessions(&ws, 5) {
                                if !recent.is_empty() {
                                    eprintln!("Recent sessions for this workspace:");
                                    for s in &recent {
                                        eprintln!("{}", format_recent_session_line(s));
                                    }
                                }
                            }
                            // If the user explicitly passed an id/prefix (not the "latest" default),
                            // return an error so they can read the list in their shell.
                            if et != "latest" {
                                return Err(CliError::Runtime(format!(
                                    "No session found matching '{}'. Recent sessions for this workspace are listed above; re-run hypercode --resume <prefix>.",
                                    et
                                )));
                            }
                            None
                        }
                        Err(e) => {
                            eprintln!("Failed to find session: {}", e);
                            None
                        }
                    },
                    Err(e) => {
                        eprintln!("Failed to find session: {}", e);
                        None
                    }
                }
            } else {
                None
            };
            if let Some(session) = session {
                match agent.resume_from_store(store, &session.id) {
                    Ok(step) => {
                        agent.set_session_store(Some(store.clone()), Some(session.id.clone()));
                        let id_prefix = &session.id[..8.min(session.id.len())];
                        // Restore model if set in session (only if user didn't pass --model)
                        if !session.model.is_empty() && opts.model.is_none() {
                            agent.set_model(&session.model);
                            model = session.model.clone();
                            eprintln!(
                                "Resumed session {} (step {}, {} messages, model: {})",
                                id_prefix,
                                step,
                                agent.history().len(),
                                session.model
                            );
                        } else {
                            eprintln!(
                                "Resumed session {} (step {}, {} messages)",
                                id_prefix,
                                step,
                                agent.history().len()
                            );
                        }
                        // Restore approval mode from ui_state_json (never AutoApprove),
                        // but only if the user didn't explicitly pass --approval-mode
                        if !opts.approval_mode_explicit {
                            if let Some(mode) =
                                approval_mode_from_ui_state(session.ui_state_json.as_deref())
                            {
                                agent.set_approval_mode(mode);
                            }
                        }
                        // Keep history for TUI rebuild
                        restored_history = Some(agent.history().to_vec());
                        resumed = true;
                    }
                    Err(e) => {
                        eprintln!("Failed to resume session: {}", e);
                        agent.set_session_store(
                            Some(store.clone()),
                            Some(uuid::Uuid::new_v4().to_string()),
                        );
                    }
                }
            } else {
                agent
                    .set_session_store(Some(store.clone()), Some(uuid::Uuid::new_v4().to_string()));
            }
        }
    } else if let Some(ref store) = store {
        let new_id = uuid::Uuid::new_v4().to_string();
        agent.set_session_store(Some(store.clone()), Some(new_id));
    }

    // Recipe mode (`hypercode run --recipe ...`): headless stage execution.
    if let Some(plan) = recipe_plan {
        let result = async {
            if !plan.mcp_servers.is_empty() {
                let catalog_mode = agent.mcp_manager().is_catalog_mode().await;
                let manager = std::sync::Arc::new(McpManager::with_config(
                    &workspace_path,
                    McpFileConfig {
                        catalog_mode,
                        servers: plan.mcp_servers.clone(),
                    },
                ));
                for name in &plan.mcp_server_names {
                    manager.connect_server(name).await?;
                }
                agent.set_mcp_manager(manager);
                agent.sync_mcp_tools().await;
            }
            run_recipe_plan(&mut agent, &plan).await
        }
        .await;
        if let Some(manager) = &lsp_manager {
            manager.shutdown().await;
        }
        let responses = result.map_err(CliError::Runtime)?;
        for response in responses {
            println!("{}", response);
        }
        return Ok(());
    }

    // Single-shot mode (`hypercode -p "..."`)
    if let Some(prompt) = opts.prompt {
        let outcome = agent.run_turn(prompt).await;
        if let Some(manager) = &lsp_manager {
            manager.shutdown().await;
        }
        let outcome = outcome.map_err(|e| format!("Agent error: {}", e))?;
        if !event_sink.take_streamed() {
            println!("\n{}", outcome.final_response);
        }
        return Ok(());
    }

    // Interactive REPL mode
    let term_size = crate::tui::current_terminal_size();
    let interactive = crate::tui::is_interactive_tty();

    if interactive {
        // Interactive TTY: use TuiViewport with resize detection
        let mut viewport = crate::tui::TuiViewport::new(
            "HyperCode — Provider-Agnostic Coding Agent Harness",
            term_size,
        )
        .with_subagent_registry(agent.subagent_registry().clone());
        viewport.set_approval_mode(agent.approval_mode());
        // Rebuild transcript and live plan from restored session if resuming
        if resumed {
            if let Some(history) = &restored_history {
                viewport.rebuild_transcript_from_history(history);
            }
            viewport.set_plan_state(agent.plan_state());
        }
        // Banner animation only for new sessions (resumed opens at final frame)
        if !resumed && crate::tui::animation_enabled(&|k| std::env::var(k).ok(), true) {
            viewport.start_banner_animation();
        }
        viewport.status_bar = format!(
            "Model: {} | Workspace: {} | Sandbox: {}",
            model,
            ws_context.workspace_root.display(),
            sandbox_label
        );
        viewport.set_completion_context(crate::completions::CompletionContext {
            workspace_root: Some(ws_context.workspace_root.clone()),
            models: vec![model.clone()],
            mcp_servers: Vec::new(),
            skills: crate::conventions::list_skills(&ws_context.workspace_root)
                .into_iter()
                .map(|l| l.skill.name)
                .collect(),
            max_results: 20,
        });

        // Unified loop (spec §1): the agent moves into a background task
        // behind channels; this task owns the terminal for the session.
        // The background update check runs inside the agent task and its
        // notice arrives as UiUpdate::UpdateNotice.
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<crate::tui::UiCmd>();
        let (update_tx, update_rx) = tokio::sync::mpsc::unbounded_channel::<crate::tui::UiUpdate>();
        let channel_sink = ChannelEventSink::new(update_tx.clone());
        let steer_queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let mode_slot = Arc::new(std::sync::Mutex::new(agent.approval_mode()));
        let cancel_slot: Arc<std::sync::Mutex<Option<CancellationToken>>> =
            Arc::new(std::sync::Mutex::new(None));
        agent.set_event_sink(channel_sink.clone());
        agent.set_approval_handler(ChannelApprovalHandler::new(update_tx.clone()));
        // Enable async subagent completions for the interactive TUI loop.
        let subagent_completion_rx = agent.enable_async_subagents();
        let agent = agent
            .with_steer_queue(steer_queue.clone())
            .with_approval_mode_slot(mode_slot.clone());
        let task_args = AgentTaskArgs {
            cmd_rx,
            update_tx: update_tx.clone(),
            channel_sink,
            agent,
            sandbox_label: sandbox_label.clone(),
            eff: eff.clone(),
            model_cache,
            last_discovered,
            steer_queue,
            mode_slot,
            cancel_slot,
            subagent_completion_rx,
        };
        let subagent_reg = task_args.agent.subagent_registry().clone();
        let agent_handle = tokio::spawn(run_agent_task(task_args));

        if let Err(e) = run_tui_loop_blocking(viewport, cmd_tx, update_rx).await {
            eprintln!("\x1b[31mTUI error:\x1b[0m {}", e);
        }
        // cmd_tx dropped with the blocking loop's return: the agent task
        // sees the channel close, cancels any current token, and exits.
        // If it doesn't exit within 5s, abort and await it before snapshotting
        // background worker handles so no new worker can be registered after.
        let mut agent_handle = agent_handle;
        if tokio::time::timeout(std::time::Duration::from_secs(5), &mut agent_handle)
            .await
            .is_err()
        {
            agent_handle.abort();
            let _ = agent_handle.await;
        }
        // Clean up any orphaned background subagent tasks on TUI exit and await
        // settlement (e.g. worktree cleanup) with a bounded timeout.
        let bg_handles = if let Ok(mut reg) = subagent_reg.write() {
            let cancelled = reg.cancel_all_running();
            if cancelled > 0 {
                tracing::info!(
                    "Cancelled {} background subagent task(s) on exit.",
                    cancelled
                );
            }
            reg.take_task_handles()
        } else {
            Vec::new()
        };
        if !bg_handles.is_empty() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                futures::future::join_all(bg_handles),
            )
            .await;
        }
    } else {
        // Non-TTY (piped): print banner and startup info, then use simple read_line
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
            let mut output = ReplOutput::Terminal { sink: &event_sink };
            if !process_repl_input(
                &mut agent,
                &mut output,
                &sandbox_label,
                trimmed,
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

    if let Some(manager) = &lsp_manager {
        manager.shutdown().await;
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
            endpoints: Vec::new(),
            default_endpoint: None,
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
    fn test_format_redacted_config_lists_endpoints() {
        let mut view = make_redacted_view(None);
        view.endpoints = vec![
            crate::config::EndpointStatus {
                name: "nim".to_string(),
                base_url: "https://integrate.api.nvidia.com/v1".to_string(),
                kind: "custom".to_string(),
                api_key_configured: true,
                masked_key: Some("nvap...cret".to_string()),
            },
            crate::config::EndpointStatus {
                name: "ollama".to_string(),
                base_url: "http://127.0.0.1:11434".to_string(),
                kind: "local".to_string(),
                api_key_configured: false,
                masked_key: None,
            },
        ];
        view.default_endpoint = Some("nim".to_string());

        let output = format_redacted_config(&view);
        assert!(output.contains("Endpoints:"), "{output}");
        assert!(
            output.contains("nim [custom] https://integrate.api.nvidia.com/v1"),
            "{output}"
        );
        assert!(output.contains("nvap...cret"), "{output}");
        assert!(output.contains("★"), "{output}");
        assert!(
            output.contains("ollama [local] http://127.0.0.1:11434 key: —"),
            "{output}"
        );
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

    #[test]
    fn test_cli_a2a_bind_and_token_flags() {
        let result = crate::a2a::validate_a2a_bind_and_auth("0.0.0.0", None);
        assert!(result.is_err());

        let result = crate::a2a::validate_a2a_bind_and_auth("127.0.0.1", None);
        assert!(result.is_ok());

        let result = crate::a2a::validate_a2a_bind_and_auth("0.0.0.0", Some("my-token"));
        assert!(result.is_ok());

        // Test CLI flag parsing
        let opts = CliOptions::parse_from([
            "--a2a-port",
            "41241",
            "--a2a-bind",
            "0.0.0.0",
            "--a2a-token",
            "tok123",
        ])
        .unwrap();
        assert_eq!(opts.a2a_port, Some(41241));
        assert_eq!(opts.a2a_bind, "0.0.0.0");
        assert_eq!(opts.a2a_token, Some("tok123".to_string()));

        // Test default a2a_bind
        let opts_default = CliOptions::parse_from(["--a2a-port", "41241"]).unwrap();
        assert_eq!(opts_default.a2a_bind, "127.0.0.1");
    }

    #[test]
    fn test_parse_resume_default() {
        let opts = CliOptions::parse_from(["--resume"]).unwrap();
        assert_eq!(opts.resume, Some("latest".to_string()));
    }

    #[test]
    fn test_parse_resume_with_id() {
        let opts = CliOptions::parse_from(["--resume", "abc123"]).unwrap();
        assert_eq!(opts.resume, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_version_flag() {
        let opts = CliOptions::parse_from(["--version"]).unwrap();
        assert!(opts.show_version);
        let opts_short = CliOptions::parse_from(["-V"]).unwrap();
        assert!(opts_short.show_version);
        let opts_update = CliOptions::parse_from(["update", "--version", "0.3.0"]).unwrap();
        assert!(!opts_update.show_version);
        assert_eq!(
            opts_update.update_command.unwrap().version.as_deref(),
            Some("0.3.0")
        );
    }

    #[test]
    fn test_parse_update_command() {
        let opts = CliOptions::parse_from(["update"]).unwrap();
        assert_eq!(
            opts.update_command,
            Some(UpdateCommand {
                check: false,
                version: None,
                yes: false
            })
        );

        let opts = CliOptions::parse_from(["update", "--check"]).unwrap();
        assert_eq!(
            opts.update_command,
            Some(UpdateCommand {
                check: true,
                version: None,
                yes: false
            })
        );

        let opts = CliOptions::parse_from(["update", "--version", "0.3.0", "--yes"]).unwrap();
        assert_eq!(
            opts.update_command,
            Some(UpdateCommand {
                check: false,
                version: Some("0.3.0".to_string()),
                yes: true
            })
        );

        // self-update alias
        let opts = CliOptions::parse_from(["self-update", "--yes"]).unwrap();
        assert_eq!(
            opts.update_command,
            Some(UpdateCommand {
                check: false,
                version: None,
                yes: true
            })
        );
    }

    #[test]
    fn test_parse_update_command_errors() {
        assert!(CliOptions::parse_from(["update", "--version"]).is_err());
        assert!(CliOptions::parse_from(["update", "--dry"]).is_err());
        // unknown positional after update
        assert!(CliOptions::parse_from(["update", "banana"]).is_err());
    }

    fn bridge_tool_call() -> ToolCall {
        ToolCall {
            id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: "{\"command\": \"ls\"}".to_string(),
        }
    }

    #[tokio::test]
    async fn test_channel_approval_handler_denies_when_receiver_dropped() {
        use crate::tui::UiUpdate;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        drop(rx);
        let handler = ChannelApprovalHandler::new(tx);
        let approved = handler.approve(&bridge_tool_call(), "needs approval").await;
        assert!(!approved, "closed channel must deny, never hang");
    }

    #[tokio::test]
    async fn test_channel_approval_handler_roundtrip() {
        use crate::tui::{ApprovalRequestKind, UiUpdate};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let handler = ChannelApprovalHandler::new(tx);
        let call = bridge_tool_call();
        let task = tokio::spawn(async move { handler.approve(&call, "needs approval").await });

        let update = rx.recv().await.expect("approval request sent to UI");
        let respond_to = match update {
            UiUpdate::ApprovalRequest(req) => {
                assert_eq!(req.kind, ApprovalRequestKind::Approval);
                assert!(req.preview.contains("bash"), "preview: {}", req.preview);
                assert_eq!(req.reason, "needs approval");
                req.respond_to
            }
            other => panic!("expected ApprovalRequest, got {:?}", other),
        };
        respond_to.send(true).expect("handler awaiting answer");
        assert!(task.await.unwrap(), "UI approved => approve() true");
    }

    #[test]
    fn test_event_bridge_maps_delta_and_finalize() {
        use crate::agent::AgentEvent;
        use crate::tui::UiUpdate;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let sink = ChannelEventSink::new(tx);
        sink.on_event(&AgentEvent::AssistantDelta {
            text: "hel".to_string(),
        });
        sink.on_event(&AgentEvent::AssistantDelta {
            text: "lo".to_string(),
        });
        sink.on_event(&AgentEvent::AssistantResponse {
            content: "hello".to_string(),
            tool_calls: Vec::new(),
        });

        let first = rx.try_recv().expect("delta forwarded");
        assert!(
            matches!(first, UiUpdate::Agent(AgentEvent::AssistantDelta { text }) if text == "hel")
        );
        let second = rx.try_recv().expect("delta forwarded");
        assert!(
            matches!(second, UiUpdate::Agent(AgentEvent::AssistantDelta { text }) if text == "lo")
        );
        let third = rx.try_recv().expect("finalize forwarded");
        assert!(matches!(
            third,
            UiUpdate::Agent(AgentEvent::AssistantResponse { ref content, ref tool_calls })
            if content == "hello" && tool_calls.is_empty()
        ));
        assert!(rx.try_recv().is_err(), "no extra updates");
        assert!(sink.take_streamed(), "deltas mark streamed");
        assert!(!sink.take_streamed(), "take_streamed resets");
    }

    #[tokio::test]
    async fn test_confirm_via_channel_roundtrip_and_deny_on_drop() {
        use crate::tui::{ApprovalRequestKind, UiUpdate};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let tx2 = tx.clone();
        let task =
            tokio::spawn(async move { confirm_via_channel(&tx2, "Proceed?".to_string()).await });
        let update = rx.recv().await.expect("confirm request sent");
        match update {
            UiUpdate::ApprovalRequest(req) => {
                assert_eq!(req.kind, ApprovalRequestKind::Confirm);
                assert_eq!(req.preview, "Proceed?");
                req.respond_to.send(false).expect("awaiting answer");
            }
            other => panic!("expected confirm request, got {:?}", other),
        }
        assert!(!task.await.unwrap(), "UI denied => confirm false");

        // Closed UI channel denies instead of hanging.
        let (tx3, rx3) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        drop(rx3);
        assert!(!confirm_via_channel(&tx3, "Proceed?".to_string()).await);
    }

    #[tokio::test]
    async fn test_confirm_update_channel_branch_never_reads_stdin() {
        use crate::tui::UiUpdate;
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn counting_stdin(counter: Arc<AtomicUsize>) -> impl FnMut(&str) -> Result<bool, String> {
            move |_prompt| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            }
        }

        // Channel present + UI approves: stdin closure must not run.
        let reads = Arc::new(AtomicUsize::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let mut stdin_confirm = counting_stdin(reads.clone());
        let approve_task = tokio::spawn(async move {
            confirm_update(
                Some(&tx),
                "Update hypercode 1 → 2 (x)? Proceed?",
                "2",
                true,
                &mut stdin_confirm,
            )
            .await
        });
        match rx.recv().await.expect("confirm request sent") {
            UiUpdate::ApprovalRequest(req) => {
                req.respond_to.send(true).expect("awaiting answer");
            }
            other => panic!("expected ApprovalRequest, got {other:?}"),
        }
        assert!(approve_task.await.unwrap().unwrap());
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "stdin consulted despite ui_tx"
        );

        // Channel present + UI denies: still no stdin.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let mut stdin_confirm = counting_stdin(reads.clone());
        let deny_task = tokio::spawn(async move {
            confirm_update(
                Some(&tx),
                "Update hypercode 1 → 2 (x)? Proceed?",
                "2",
                true,
                &mut stdin_confirm,
            )
            .await
        });
        match rx.recv().await.expect("confirm request sent") {
            UiUpdate::ApprovalRequest(req) => {
                req.respond_to.send(false).expect("awaiting answer");
            }
            other => panic!("expected ApprovalRequest, got {other:?}"),
        }
        assert!(!deny_task.await.unwrap().unwrap());
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "stdin consulted despite ui_tx"
        );

        // No channel + non-interactive: refusal, still no stdin read.
        let mut stdin_confirm = counting_stdin(reads.clone());
        let refused = confirm_update(None, "prompt", "2", false, &mut stdin_confirm).await;
        assert!(
            refused.is_err(),
            "non-interactive without --yes must refuse"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);

        // No channel + interactive: stdin consulted exactly once.
        let mut stdin_confirm = counting_stdin(reads.clone());
        let proceeded = confirm_update(None, "prompt", "2", true, &mut stdin_confirm).await;
        assert!(proceeded.unwrap());
        assert_eq!(reads.load(Ordering::SeqCst), 1, "stdin path reads once");
    }

    #[test]
    fn test_repl_output_channel_routes_updates() {
        use crate::tui::UiUpdate;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let sink = ChannelEventSink::new(tx.clone());
        let cancel_slot = Arc::new(std::sync::Mutex::new(None));
        let mut out = ReplOutput::Channel {
            tx: &tx,
            sink: &sink,
            cancel_slot: &cancel_slot,
        };
        out.system("hello");
        out.error("bad");
        out.reset_transcript("fresh");
        assert!(matches!(rx.try_recv(), Ok(UiUpdate::System(s)) if s == "hello"));
        assert!(matches!(rx.try_recv(), Ok(UiUpdate::Error(s)) if s == "bad"));
        assert!(matches!(rx.try_recv(), Ok(UiUpdate::ClearTranscript)));
        assert!(matches!(rx.try_recv(), Ok(UiUpdate::System(s)) if s == "fresh"));

        // Cancelled/error outcomes route as updates and reset streamed.
        use crate::agent::EventSink as _;
        ChannelEventSink::new(tx.clone()).on_event(&AgentEvent::AssistantDelta {
            text: "x".to_string(),
        });
        let mut out2 = ReplOutput::Channel {
            tx: &tx,
            sink: &sink,
            cancel_slot: &cancel_slot,
        };
        out2.turn_cancelled();
        // Drain the delta forwarded by the throwaway sink above.
        let _ = rx.try_recv();
        assert!(matches!(rx.try_recv(), Ok(UiUpdate::System(s)) if s == "[Turn canceled]"));
        assert!(out2.channel_tx().is_some());
    }

    // --- unified-loop agent task ---

    struct DoneBackend;

    #[async_trait]
    impl crate::agent::ChatBackend for DoneBackend {
        async fn chat(
            &self,
            _key: &str,
            _request: hyperinfer_core::ChatRequest,
        ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
            Ok(hyperinfer_core::ChatResponse {
                id: "done-1".to_string(),
                model: "mock".to_string(),
                choices: vec![hyperinfer_core::Choice {
                    index: 0,
                    message: hyperinfer_core::ChatMessage {
                        role: hyperinfer_core::MessageRole::Assistant,
                        content: "done".to_string(),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        content_parts: None,
                    },
                    finish_reason: Some("stop".to_string()),
                }],
                usage: hyperinfer_core::Usage::default(),
            })
        }
    }

    #[tokio::test]
    async fn test_run_tui_loop_blocking_returns_and_closes_cmd_channel() {
        use crate::tui::{TerminalSize, TuiViewport, UiCmd, UiUpdate};
        // Attached to a real terminal the loop would enable raw mode and
        // draw a frame; only exercise it headless (raw-mode entry fails
        // fast, which still proves the return/channel-close wiring).
        if crate::tui::is_interactive_tty() {
            return;
        }
        let viewport = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        let (update_tx, update_rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        drop(update_tx);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_tui_loop_blocking(viewport, cmd_tx, update_rx),
        )
        .await
        .expect("blocking UI loop must return, not hang");
        // Without a TTY, raw-mode entry fails (Err); with one, the
        // disconnected update channel ends the loop (Ok). Either way the
        // owned `cmd_tx` drops with the blocking closure, closing the
        // channel the agent task observes.
        let _ = result;
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "cmd channel must close when the blocking loop exits"
        );
    }

    fn spawn_test_agent_task() -> (
        tokio::sync::mpsc::UnboundedSender<crate::tui::UiCmd>,
        tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx, handle, _queue) = spawn_test_agent_task_with_backend(Arc::new(DoneBackend));
        (tx, rx, handle)
    }

    type AgentTaskTestHandles = (
        tokio::sync::mpsc::UnboundedSender<crate::tui::UiCmd>,
        tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    );

    fn spawn_test_agent_task_with_backend(
        backend: Arc<dyn crate::agent::ChatBackend>,
    ) -> AgentTaskTestHandles {
        use crate::tui::{UiCmd, UiUpdate};
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        let (upd_tx, upd_rx) = tokio::sync::mpsc::unbounded_channel::<UiUpdate>();
        let channel_sink = ChannelEventSink::new(upd_tx.clone());
        let steer_queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let mode_slot = Arc::new(std::sync::Mutex::new(ApprovalMode::SmartSandbox));
        let cancel_slot = Arc::new(std::sync::Mutex::new(None));
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_approval_handler(ChannelApprovalHandler::new(upd_tx.clone()))
        .with_event_sink(channel_sink.clone())
        .with_steer_queue(steer_queue.clone())
        .with_approval_mode_slot(mode_slot.clone());
        let subagent_completion_rx = agent.enable_async_subagents();
        let handle = tokio::spawn(run_agent_task(AgentTaskArgs {
            cmd_rx,
            update_tx: upd_tx,
            channel_sink,
            agent,
            sandbox_label: "test".to_string(),
            eff: crate::config::EffectiveRuntimeConfig::default(),
            model_cache: crate::models::ModelDiscoveryCache::default(),
            last_discovered: Vec::new(),
            steer_queue: steer_queue.clone(),
            mode_slot,
            cancel_slot,
            subagent_completion_rx,
        }));
        (cmd_tx, upd_rx, handle, steer_queue)
    }

    async fn collect_until_turn_finished(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
    ) -> (Vec<String>, bool) {
        use crate::tui::UiUpdate;
        let mut prompts = Vec::new();
        loop {
            let update = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .expect("update within timeout")
                .expect("update channel open");
            match update {
                UiUpdate::PromptStarted(p) => prompts.push(p),
                UiUpdate::TurnFinished { should_exit } => return (prompts, should_exit),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn test_agent_task_prompt_and_quit() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle) = spawn_test_agent_task();
        cmd_tx.send(UiCmd::Prompt("hello".to_string())).unwrap();
        let (prompts, should_exit) = collect_until_turn_finished(&mut upd_rx).await;
        assert_eq!(prompts, vec!["hello".to_string()]);
        assert!(!should_exit);

        cmd_tx.send(UiCmd::Prompt("/quit".to_string())).unwrap();
        let (prompts, should_exit) = collect_until_turn_finished(&mut upd_rx).await;
        assert_eq!(prompts, vec!["/quit".to_string()]);
        assert!(should_exit, "/quit finishes with should_exit");
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits after /quit")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_idle_steer_treated_as_prompt() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle) = spawn_test_agent_task();
        cmd_tx
            .send(UiCmd::Steer("focus tests".to_string()))
            .unwrap();
        let (prompts, should_exit) = collect_until_turn_finished(&mut upd_rx).await;
        assert_eq!(prompts, vec!["focus tests".to_string()]);
        assert!(!should_exit);
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_set_approval_mode_echo() {
        use crate::agent::ApprovalMode as AM;
        use crate::tui::{UiCmd, UiUpdate};
        let (cmd_tx, mut upd_rx, handle) = spawn_test_agent_task();
        cmd_tx.send(UiCmd::SetApprovalMode(AM::Plan)).unwrap();
        let update = tokio::time::timeout(std::time::Duration::from_secs(10), upd_rx.recv())
            .await
            .expect("echo within timeout")
            .expect("update channel open");
        assert!(
            matches!(update, UiUpdate::ApprovalModeChanged(AM::Plan)),
            "expected mode echo, got {update:?}"
        );
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    // --- agent task mid-turn command servicing (gated backend) ---

    /// Backend whose `chat_stream` blocks on a semaphore gate until the
    /// test releases it, so the agent task's mid-turn `select!` arms
    /// (steer/cancel/shutdown/prompt-stash) are genuinely polled with the
    /// turn future pending. `entered` gains a permit per call.
    struct GatedBackend {
        entered: Arc<tokio::sync::Semaphore>,
        gate: Arc<tokio::sync::Semaphore>,
        requests: Arc<std::sync::Mutex<Vec<Vec<hyperinfer_core::ChatMessage>>>>,
    }

    impl GatedBackend {
        fn new() -> Self {
            Self {
                entered: Arc::new(tokio::sync::Semaphore::new(0)),
                gate: Arc::new(tokio::sync::Semaphore::new(0)),
                requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl crate::agent::ChatBackend for GatedBackend {
        async fn chat(
            &self,
            _key: &str,
            _request: hyperinfer_core::ChatRequest,
        ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
            Err(hyperinfer_core::HyperInferError::Config(
                std::io::Error::other("chat() not implemented in GatedBackend"),
            ))
        }

        async fn chat_stream(
            &self,
            _key: &str,
            request: hyperinfer_core::ChatRequest,
        ) -> Result<crate::agent::ChatStream, hyperinfer_core::HyperInferError> {
            self.requests.lock().unwrap().push(request.messages.clone());
            self.entered.add_permits(1);
            // Owned permit + forget: dropping a plain SemaphorePermit
            // would return the permit and ungate the next call.
            if let Ok(permit) = self.gate.clone().acquire_owned().await {
                permit.forget();
            }
            let chunk = hyperinfer_core::ChatChunk {
                id: "gated-1".to_string(),
                model: "mock".to_string(),
                delta: "done".to_string(),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            };
            Ok(Box::pin(futures::stream::once(async move { Ok(chunk) })))
        }
    }

    async fn wait_entered(entered: &Arc<tokio::sync::Semaphore>) {
        // forget() so the consumed permit is not returned on drop.
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            entered.clone().acquire_owned(),
        )
        .await
        .expect("backend entered within timeout")
        .expect("entered semaphore closed");
        permit.forget();
    }

    async fn collect_prompts_and_finishes(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
        want_finishes: usize,
    ) -> (Vec<String>, Vec<bool>) {
        use crate::tui::UiUpdate;
        let mut prompts = Vec::new();
        let mut finishes = Vec::new();
        while finishes.len() < want_finishes {
            let update = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .expect("update within timeout")
                .expect("update channel open");
            match update {
                UiUpdate::PromptStarted(p) => prompts.push(p),
                UiUpdate::TurnFinished { should_exit } => finishes.push(should_exit),
                _ => {}
            }
        }
        (prompts, finishes)
    }

    type GatedAgentTaskHandles = (
        tokio::sync::mpsc::UnboundedSender<crate::tui::UiCmd>,
        tokio::sync::mpsc::UnboundedReceiver<crate::tui::UiUpdate>,
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
        Arc<GatedBackend>,
    );

    fn spawn_gated_agent_task() -> GatedAgentTaskHandles {
        let backend = Arc::new(GatedBackend::new());
        let (tx, rx, handle, queue) = spawn_test_agent_task_with_backend(
            backend.clone() as Arc<dyn crate::agent::ChatBackend>
        );
        (tx, rx, handle, queue, backend)
    }

    #[tokio::test]
    async fn test_agent_task_queued_prompt_and_steer_during_blocked_turn() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, steer_queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await; // turn 1 in flight, gated

        // Mid-turn commands: steer must land in the queue, prompt stashes.
        cmd_tx
            .send(UiCmd::Steer("focus tests".to_string()))
            .unwrap();
        cmd_tx.send(UiCmd::Prompt("second".to_string())).unwrap();
        // Wait until the select! arm has consumed the steer (deterministic
        // sync point instead of a sleep-and-hope).
        for _ in 0..200 {
            if !steer_queue.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            steer_queue.lock().unwrap().front().map(|s| s.as_str()),
            Some("focus tests"),
            "steer serviced mid-turn into the steer queue"
        );

        backend.gate.add_permits(1); // release call 1 -> steer extends the turn
        wait_entered(&backend.entered).await; // call 2 (extended turn)
        {
            let requests = backend.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(
                requests[1].iter().any(|m| {
                    m.role == hyperinfer_core::MessageRole::User && m.content == "focus tests"
                }),
                "extended turn's request history contains the steer"
            );
        }
        backend.gate.add_permits(1); // release call 2 -> turn 1 finishes
        wait_entered(&backend.entered).await; // call 3 = queued prompt auto-starts
        backend.gate.add_permits(1); // release call 3

        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 2).await;
        assert_eq!(prompts, vec!["first".to_string(), "second".to_string()]);
        assert_eq!(finishes, vec![false, false]);
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_promote_queued_prompt_to_steer() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, steer_queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await; // turn 1 in flight, gated

        // Queue a prompt, then promote it to a steer
        cmd_tx.send(UiCmd::Prompt("second".to_string())).unwrap();
        cmd_tx.send(UiCmd::PromoteQueuedToSteer).unwrap();

        // Wait for the promote to be processed (steer_queue should contain "second")
        for _ in 0..200 {
            if !steer_queue.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            steer_queue.lock().unwrap().front().map(|s| s.as_str()),
            Some("second"),
            "promoted prompt should be in steer queue"
        );

        backend.gate.add_permits(1); // release call 1 -> steer extends the turn
        wait_entered(&backend.entered).await; // call 2 (extended turn)
        {
            let requests = backend.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(
                requests[1].iter().any(|m| {
                    m.role == hyperinfer_core::MessageRole::User && m.content == "second"
                }),
                "extended turn's request history contains the promoted prompt"
            );
        }
        backend.gate.add_permits(1); // release call 2 -> turn 1 finishes

        // No queued prompt should auto-start (it was promoted)
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        {
            let requests = backend.requests.lock().unwrap();
            assert_eq!(requests.len(), 2, "no third call should have started");
        }

        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 1).await;
        assert_eq!(prompts, vec!["first".to_string()]);
        assert_eq!(finishes, vec![false]);
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_batches_queued_plain_prompts_into_one_turn() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, _queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await;
        cmd_tx.send(UiCmd::Prompt("alpha".to_string())).unwrap();
        cmd_tx.send(UiCmd::Prompt("beta".to_string())).unwrap();

        backend.gate.add_permits(1); // release call 1 -> turn 1 finishes
        wait_entered(&backend.entered).await; // call 2 = batched turn
        {
            let requests = backend.requests.lock().unwrap();
            assert_eq!(
                requests.len(),
                2,
                "queued plain prompts must be introduced together as ONE turn"
            );
            assert!(
                requests[1].iter().any(|m| {
                    m.role == hyperinfer_core::MessageRole::User
                        && m.content.contains("alpha")
                        && m.content.contains("beta")
                }),
                "batched turn's user message must contain both queued prompts"
            );
        }
        backend.gate.add_permits(1); // release call 2
        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 2).await;
        assert_eq!(
            prompts,
            vec!["first".to_string(), "alpha".to_string(), "beta".to_string()],
            "each batched prompt still gets its own PromptStarted"
        );
        assert_eq!(finishes, vec![false, false]);
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_batch_stops_before_slash_command() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, _queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await;
        cmd_tx.send(UiCmd::Prompt("alpha".to_string())).unwrap();
        cmd_tx.send(UiCmd::Prompt("/quit".to_string())).unwrap();
        cmd_tx.send(UiCmd::Prompt("beta".to_string())).unwrap();

        backend.gate.add_permits(1); // release call 1
        wait_entered(&backend.entered).await; // call 2 = alpha batch (solo: slash stops batch)
        backend.gate.add_permits(1); // release call 2 -> alpha turn ends, /quit executes
        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 3).await;
        assert_eq!(
            prompts,
            vec![
                "first".to_string(),
                "alpha".to_string(),
                "/quit".to_string()
            ]
        );
        assert_eq!(
            finishes,
            vec![false, false, true],
            "/quit exits after batch"
        );
        assert_eq!(
            backend.requests.lock().unwrap().len(),
            2,
            "beta queued behind /quit must never reach the backend"
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on /quit")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_cancel_during_blocked_turn_keeps_queue() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, _queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await;
        cmd_tx.send(UiCmd::Prompt("second".to_string())).unwrap();

        // Cancel the blocked turn WITHOUT releasing the gate: the agent
        // races the token against chat_stream, so the turn unwinds and
        // the queued prompt auto-starts (enters the gated backend again).
        cmd_tx.send(UiCmd::CancelTurn).unwrap();
        wait_entered(&backend.entered).await; // call 2 = queued prompt started
        assert_eq!(
            backend.requests.lock().unwrap().len(),
            2,
            "queued prompt ran after cancel"
        );

        backend.gate.add_permits(1); // release call 2
        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 2).await;
        assert_eq!(prompts, vec!["first".to_string(), "second".to_string()]);
        assert_eq!(finishes, vec![false, false], "cancel keeps queue, no exit");
        cmd_tx.send(UiCmd::Shutdown).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
    }

    #[tokio::test]
    async fn test_agent_task_shutdown_during_blocked_turn_exits_without_queued() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, _queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await;
        cmd_tx.send(UiCmd::Prompt("second".to_string())).unwrap();
        cmd_tx.send(UiCmd::Shutdown).unwrap();

        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 1).await;
        assert_eq!(
            prompts,
            vec!["first".to_string()],
            "queued prompt never started"
        );
        assert_eq!(finishes, vec![true], "shutdown finishes with should_exit");
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits on shutdown")
            .expect("agent task panicked");
        assert_eq!(
            backend.requests.lock().unwrap().len(),
            1,
            "backend never called for the discarded queued prompt"
        );
    }

    #[tokio::test]
    async fn test_agent_task_queued_quit_during_blocked_turn_exits_and_discards_behind() {
        use crate::tui::UiCmd;
        let (cmd_tx, mut upd_rx, handle, _queue, backend) = spawn_gated_agent_task();
        cmd_tx.send(UiCmd::Prompt("first".to_string())).unwrap();
        wait_entered(&backend.entered).await; // turn 1 in flight, gated

        // Queue /quit behind the blocked turn, plus a prompt behind /quit.
        cmd_tx.send(UiCmd::Prompt("/quit".to_string())).unwrap();
        cmd_tx
            .send(UiCmd::Prompt("behind quit".to_string()))
            .unwrap();
        backend.gate.add_permits(1); // release the in-flight turn only

        // /quit executes after turn 1 (FIFO): PromptStarted("/quit") then
        // TurnFinished{should_exit:true}; the prompt behind /quit is
        // discarded without ever starting.
        let (prompts, finishes) = collect_prompts_and_finishes(&mut upd_rx, 2).await;
        assert_eq!(
            prompts,
            vec!["first".to_string(), "/quit".to_string()],
            "prompt behind /quit never started"
        );
        assert_eq!(
            finishes,
            vec![false, true],
            "/quit finishes with should_exit"
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("agent task exits after queued /quit")
            .expect("agent task panicked");
        assert_eq!(
            backend.requests.lock().unwrap().len(),
            1,
            "backend never called for /quit or the prompt behind it"
        );
    }

    #[test]
    fn test_approval_mode_from_ui_state_valid() {
        let json = r#"{"approval_mode":"smart"}"#;
        let mode = approval_mode_from_ui_state(Some(json));
        assert_eq!(mode, Some(ApprovalMode::SmartSandbox));

        let json = r#"{"approval_mode":"all"}"#;
        let mode = approval_mode_from_ui_state(Some(json));
        assert_eq!(mode, Some(ApprovalMode::ApproveAll));

        let json = r#"{"approval_mode":"plan"}"#;
        let mode = approval_mode_from_ui_state(Some(json));
        assert_eq!(mode, Some(ApprovalMode::Plan));
    }

    #[test]
    fn test_approval_mode_from_ui_state_auto_approve_returns_none() {
        let json = r#"{"approval_mode":"auto"}"#;
        let mode = approval_mode_from_ui_state(Some(json));
        assert_eq!(mode, None, "AutoApprove should never be auto-restored");
    }

    #[test]
    fn test_approval_mode_from_ui_state_invalid() {
        assert_eq!(approval_mode_from_ui_state(None), None);
        assert_eq!(approval_mode_from_ui_state(Some("")), None);
        assert_eq!(approval_mode_from_ui_state(Some("garbage")), None);
        assert_eq!(
            approval_mode_from_ui_state(Some(r#"{"other":"field"}"#)),
            None
        );
        assert_eq!(
            approval_mode_from_ui_state(Some(r#"{"approval_mode":"unknown"}"#)),
            None
        );
    }

    #[test]
    fn test_format_recent_session_line() {
        let session = crate::session::PersistedSession {
            id: "12345678-1234-1234-1234-123456789abc".to_string(),
            title: "My Session".to_string(),
            model: "gpt-4".to_string(),
            workspace: "/tmp/ws".to_string(),
            status: crate::session::SessionStatus::Active,
            pending_approval: None,
            ui_state_json: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let line = format_recent_session_line(&session);
        assert!(line.starts_with("  12345678"));
        assert!(line.contains("My Session"));
        assert!(line.contains("gpt-4"));
        assert!(line.contains("ago"));
    }

    #[test]
    fn test_relative_time_from() {
        let now = chrono::Utc::now();
        let recent = relative_time_from(now);
        assert!(recent.ends_with("ago"));

        let minute_ago = now - chrono::Duration::minutes(5);
        let rel = relative_time_from(minute_ago);
        assert!(rel.contains("m ago"));

        let hour_ago = now - chrono::Duration::hours(3);
        let rel = relative_time_from(hour_ago);
        assert!(rel.contains("h ago"));

        let day_ago = now - chrono::Duration::days(2);
        let rel = relative_time_from(day_ago);
        assert!(rel.contains("d ago"));
    }

    #[test]
    fn test_parse_run_recipe() {
        let opts =
            CliOptions::parse_from(["run", "--recipe", "x.yaml", "--param", "a=1", "--param=b=2"])
                .unwrap();
        let run = opts.run_command.unwrap();
        assert_eq!(run.recipe, "x.yaml");
        assert_eq!(run.params["a"], "1");
        assert_eq!(run.params["b"], "2");
    }

    #[test]
    fn test_parse_run_recipe_equals_and_param_first() {
        let opts = CliOptions::parse_from(["run", "--recipe=x.yaml", "--param=a=1"]).unwrap();
        let run = opts.run_command.unwrap();
        assert_eq!(run.recipe, "x.yaml");
        assert_eq!(run.params["a"], "1");

        let opts = CliOptions::parse_from(["run", "--param", "a=1", "--recipe", "x.yaml"]).unwrap();
        assert_eq!(opts.run_command.unwrap().recipe, "x.yaml");
    }

    #[test]
    fn test_run_without_recipe_is_still_a_prompt() {
        let opts = CliOptions::parse_from(["run"]).unwrap();
        assert_eq!(opts.prompt.as_deref(), Some("run"));
        assert!(opts.run_command.is_none());
    }

    #[test]
    fn test_recipe_requires_run_subcommand() {
        assert!(CliOptions::parse_from(["--recipe", "x.yaml"]).is_err());
    }

    #[test]
    fn test_run_recipe_conflicts_with_prompt_and_resume() {
        assert!(CliOptions::parse_from(["run", "--recipe", "x.yaml", "-p", "hi"]).is_err());
        assert!(CliOptions::parse_from(["run", "--recipe", "x.yaml", "--resume"]).is_err());
    }

    #[test]
    fn test_run_recipe_rejects_web_and_a2a() {
        assert!(CliOptions::parse_from(["run", "--recipe", "x.yaml", "web"]).is_err());
        assert!(
            CliOptions::parse_from(["run", "--recipe", "x.yaml", "--a2a-port", "9000"]).is_err()
        );
        assert!(CliOptions::parse_from(["run", "--recipe", "x.yaml", "--acp"]).is_err());
    }

    #[test]
    fn test_usage_and_runtime_map_to_distinct_exit_codes() {
        let code = |e: &CliError| match e {
            CliError::Usage(_) => 2,
            CliError::Runtime(_) => 1,
        };
        assert_eq!(code(&CliError::Usage("bad".into())), 2);
        assert_eq!(code(&CliError::Runtime("boom".into())), 1);
        assert!(matches!(
            CliError::from("boom".to_string()),
            CliError::Runtime(_)
        ));
    }

    #[test]
    fn test_recipe_validation_maps_to_usage() {
        let err: CliError = crate::recipe::RecipeError::NotFound("x".into()).into();
        assert!(matches!(err, CliError::Usage(_)));
    }

    #[test]
    fn test_cli_flags_override_recipe_stage_settings() {
        let stage = || crate::recipe::RecipeStage {
            recipe_title: "a".into(),
            source_path: None,
            instructions: "x".into(),
            model: Some("m".into()),
            approval_mode: Some("all".into()),
        };
        let mut plan = RecipePlan {
            title: "p".into(),
            stages: vec![stage()],
            mcp_servers: vec![],
            mcp_server_names: vec![],
        };

        apply_cli_precedence(&mut plan, true, false);
        assert!(plan.stages[0].model.is_none());
        assert_eq!(plan.stages[0].approval_mode.as_deref(), Some("all"));

        let mut plan = RecipePlan {
            title: "p".into(),
            stages: vec![stage()],
            mcp_servers: vec![],
            mcp_server_names: vec![],
        };
        apply_cli_precedence(&mut plan, false, true);
        assert_eq!(plan.stages[0].model.as_deref(), Some("m"));
        assert!(plan.stages[0].approval_mode.is_none());
    }

    struct ScriptedBackend {
        requests: Arc<std::sync::Mutex<Vec<hyperinfer_core::ChatRequest>>>,
    }

    #[async_trait::async_trait]
    impl crate::agent::ChatBackend for ScriptedBackend {
        async fn chat(
            &self,
            _key: &str,
            _req: hyperinfer_core::ChatRequest,
        ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
            Err(hyperinfer_core::HyperInferError::Config(
                std::io::Error::other("unused"),
            ))
        }

        async fn chat_stream(
            &self,
            _key: &str,
            req: hyperinfer_core::ChatRequest,
        ) -> Result<crate::agent::ChatStream, hyperinfer_core::HyperInferError> {
            self.requests.lock().unwrap().push(req);
            let chunk = hyperinfer_core::ChatChunk {
                id: "c".into(),
                model: "mock".into(),
                delta: "done".into(),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            };
            Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
        }
    }

    #[tokio::test]
    async fn test_run_recipe_plan_orders_stages_and_restores_settings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let backend = Arc::new(ScriptedBackend {
            requests: requests.clone(),
        });
        let mut agent = Agent::new(
            AgentConfig {
                model: "base".into(),
                approval_mode: ApprovalMode::SmartSandbox,
                ..Default::default()
            },
            backend,
            ToolRegistry::new(),
            ToolContext::new(tmp.path()),
        );
        let plan = RecipePlan {
            title: "p".into(),
            stages: vec![
                crate::recipe::RecipeStage {
                    recipe_title: "a".into(),
                    source_path: None,
                    instructions: "stage one".into(),
                    model: Some("m1".into()),
                    approval_mode: Some("all".into()),
                },
                crate::recipe::RecipeStage {
                    recipe_title: "b".into(),
                    source_path: None,
                    instructions: "stage two".into(),
                    model: None,
                    approval_mode: None,
                },
            ],
            mcp_servers: vec![],
            mcp_server_names: vec![],
        };

        let responses = run_recipe_plan(&mut agent, &plan).await.unwrap();
        assert_eq!(responses, vec!["done", "done"]);
        assert_eq!(agent.model(), "base");
        assert_eq!(agent.approval_mode(), ApprovalMode::SmartSandbox);

        let recorded = requests.lock().unwrap();
        let prompts: Vec<&str> = recorded
            .iter()
            .map(|req| req.messages.last().unwrap().content.as_str())
            .collect();
        let models: Vec<&str> = recorded.iter().map(|req| req.model.as_str()).collect();
        assert_eq!(prompts, vec!["stage one", "stage two"]);
        assert_eq!(models, vec!["m1", "base"]);
    }

    #[test]
    fn test_cli_plan_renderer_sanitizes_ansi_and_newlines() {
        use crate::plan::{PlanPriority, PlanState, PlanStep, PlanStepStatus};

        let plan = PlanState {
            explanation: Some("\x1b[31mExpl\x1b[0m\nsecond".to_string()),
            steps: vec![PlanStep {
                content: "\x1b[31mRun cmd\x1b[0m\nfake line\r\n\x1b]0;osc\x07ok".to_string(),
                status: PlanStepStatus::Pending,
                priority: PlanPriority::Medium,
            }],
            plan_revision: 1,
        };
        let lines = format_cli_plan_lines(&plan);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "  Expl second");
        assert_eq!(lines[2], "  [ ] Run cmd fake line ok");
        for line in &lines[1..] {
            assert!(!line.contains('\x1b'));
            assert!(!line.contains('\n'));
            assert!(!line.contains('\r'));
        }
    }
}
