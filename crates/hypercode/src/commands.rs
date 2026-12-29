//! Centralized slash command system for HyperCode.
//!
//! Provides command metadata, parsing, filtering, autocomplete, and execution
//! shared across CLI, TUI, and web interfaces.

use crate::agent::{Agent, ApprovalMode};
use crate::checkpoint::CheckpointScope;
use crate::cli::{run_config_command, run_recipe_plan, ConfigCommand};
use crate::config::ConfigStore;
use crate::mcp::{McpFileConfig, McpManager};
use std::path::PathBuf;
use std::sync::Arc;

/// Metadata for a single slash command.
#[derive(Debug, Clone)]
pub struct SlashCommandSpec {
    /// Primary command name (without leading slash).
    pub name: &'static str,
    /// Alternative names (without leading slashes).
    pub aliases: &'static [&'static str],
    /// Short description shown in help and autocomplete.
    pub description: &'static str,
    /// Usage template with placeholders.
    pub usage: &'static str,
}

/// Registry of all slash commands.
pub static SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "help",
        aliases: &["h", "?"],
        description: "Show available slash commands",
        usage: "/help",
    },
    SlashCommandSpec {
        name: "rewind",
        aliases: &["undo"],
        description: "List or restore checkpoints (undo changes)",
        usage: "/rewind [list|<turn>|<scope>|<turn> <scope>]",
    },
    SlashCommandSpec {
        name: "fork",
        aliases: &[],
        description: "Fork conversation at a checkpoint",
        usage: "/fork [<turn>]",
    },
    SlashCommandSpec {
        name: "model",
        aliases: &[],
        description: "Show or switch models (architect, editor, compaction)",
        usage: "/model [role|list|refresh|<N>] [name]",
    },
    SlashCommandSpec {
        name: "compact",
        aliases: &[],
        description: "Summarize older conversation turns",
        usage: "/compact",
    },
    SlashCommandSpec {
        name: "tokens",
        aliases: &["status"],
        description: "Show token usage, cost, and context utilization",
        usage: "/tokens",
    },
    SlashCommandSpec {
        name: "config",
        aliases: &[],
        description: "Manage configuration (list, set, unset, path)",
        usage: "/config [list|set <key> <value>|unset <key>|path]",
    },
    SlashCommandSpec {
        name: "reset",
        aliases: &["clear"],
        description: "Clear conversation history",
        usage: "/reset",
    },
    SlashCommandSpec {
        name: "quit",
        aliases: &["exit", "q"],
        description: "Exit HyperCode",
        usage: "/quit",
    },
    SlashCommandSpec {
        name: "approval",
        aliases: &["approve"],
        description: "Show or set approval mode",
        usage: "/approval [auto|smart|mutations|all|chat|plan]",
    },
    SlashCommandSpec {
        name: "mode",
        aliases: &[],
        description: "Cycle or set agent mode (build/plan/chat)",
        usage: "/mode [build|plan|chat]",
    },
    SlashCommandSpec {
        name: "mcp",
        aliases: &[],
        description: "Manage MCP servers and deferred tool discovery",
        usage: "/mcp [list|add|remove|load|unload|status|reload|enable|disable|tools|inspect|catalog-mode]",
    },
    SlashCommandSpec {
        name: "resume",
        aliases: &[],
        description: "List or resume a saved session by title, keyword, index, or ID",
        usage: "/resume [title|keywords|N|id|latest]",
    },
    SlashCommandSpec {
        name: "init",
        aliases: &[],
        description: "Inspect workspace and generate/update AGENTS.md",
        usage: "/init [--force]",
    },
    SlashCommandSpec {
        name: "providers",
        aliases: &[],
        description: "List connected providers and presets",
        usage: "/providers",
    },
    SlashCommandSpec {
        name: "hooks",
        aliases: &[],
        description: "Show loaded lifecycle hooks",
        usage: "/hooks",
    },
    SlashCommandSpec {
        name: "worktree",
        aliases: &["wt"],
        description: "Inspect or manage git worktree isolation",
        usage: "/worktree [status|diff|cleanup]",
    },
    SlashCommandSpec {
        name: "workflow",
        aliases: &["wf"],
        description: "List or render .hypercode/workflows/*.toml templates",
        usage: "/workflow [list|<name> key=value ...]",
    },
    SlashCommandSpec {
        name: "update",
        aliases: &["self-update"],
        description: "Check for and install HyperCode updates",
        usage: "/update [--check|--version <ver>|--yes]",
    },
    SlashCommandSpec {
        name: "skills",
        aliases: &[],
        description: "List available skills (built-in, user, project) or load one",
        usage: "/skills [name|diff|approve|reject]",
    },
    SlashCommandSpec {
        name: "recipe",
        aliases: &[],
        description: "List or run .hypercode/recipes/*.yaml recipes",
        usage: "/recipe [list|<name> key=value ...]",
    },
    SlashCommandSpec {
        name: "docs",
        aliases: &["conventions"],
        description: "Show bundled .hypercode/ conventions reference docs or load a skill",
        usage: "/docs [skill-name]",
    },
    SlashCommandSpec {
        name: "memory",
        aliases: &[],
        description: "Manage persistent memory (search, add, show, clear, stats, setup)",
        usage: "/memory [show|search|add|clear|reindex|stats|setup|help] [args]",
    },
];

/// Subcommand actions for the /skills command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillsAction {
    Diff,
    Approve,
    Reject,
}

/// Parsed REPL slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplCommand {
    Help,
    Compact,
    Tokens,
    Reset,
    Quit,
    Status,
    Clear,
    Model {
        role: Option<String>,
        model: Option<String>,
        index: Option<usize>,
    },
    Approval {
        mode: Option<ApprovalMode>,
    },
    Mode {
        mode: Option<ApprovalMode>,
    },
    Config(ConfigCommand),
    Mcp(crate::mcp::McpSubcommand),
    Resume {
        target: Option<String>,
    },
    Init {
        force: bool,
    },
    Providers,
    Hooks,
    Rewind {
        list: bool,
        turn: Option<usize>,
        scope: CheckpointScope,
    },
    Fork {
        turn: Option<usize>,
    },
    Worktree {
        action: Option<String>,
    },
    Workflow {
        name: Option<String>,
        args: Vec<String>,
    },
    Recipe {
        name: Option<String>,
        args: Vec<String>,
    },
    Docs {
        topic: Option<String>,
    },
    Skills {
        action: Option<SkillsAction>,
        name: Option<String>,
    },
    Update {
        check: bool,
        version: Option<String>,
        yes: bool,
    },
    Memory {
        subcommand: String,
        args: Vec<String>,
    },
}

/// Parse a user input line if it starts with `/`.
pub fn parse_repl_command(input: &str) -> Option<Result<ReplCommand, String>> {
    ReplCommand::parse(input)
}

impl ReplCommand {
    /// Parse a slash command string into a ReplCommand variant.
    ///
    /// Returns `None` if the input is not a slash command (doesn't start with `/`).
    /// Returns `Some(Ok(cmd))` if parsing succeeded, `Some(Err(msg))` if the command
    /// is unknown or has invalid arguments.
    pub fn parse(input: &str) -> Option<Result<ReplCommand, String>> {
        let trimmed = input.trim();
        if !trimmed.starts_with('/') {
            return None;
        }

        let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
        let cmd_name = parts[0].trim_start_matches('/').to_lowercase();
        let args = if parts.len() > 1 {
            Some(parts[1].trim())
        } else {
            None
        };

        let cmd = match cmd_name.as_str() {
            "help" | "h" | "?" => ReplCommand::Help,
            "quit" | "q" | "exit" => ReplCommand::Quit,
            "status" | "s" => ReplCommand::Status,
            "model" | "m" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() == 1 {
                    ReplCommand::Model {
                        role: None,
                        model: None,
                        index: None,
                    }
                } else if parts.len() == 2 {
                    let arg = parts[1];
                    if let Ok(n) = arg.parse::<usize>() {
                        ReplCommand::Model {
                            role: None,
                            model: None,
                            index: Some(n),
                        }
                    } else {
                        ReplCommand::Model {
                            role: None,
                            model: Some(arg.to_string()),
                            index: None,
                        }
                    }
                } else if parts.len() == 3 {
                    ReplCommand::Model {
                        role: Some(parts[1].to_string()),
                        model: Some(parts[2].to_string()),
                        index: None,
                    }
                } else {
                    return Some(Err("Usage: /model [role] [name]".to_string()));
                }
            }
            "config" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                match parts.get(1) {
                    None | Some(&"list") => ReplCommand::Config(ConfigCommand::List),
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
                        ReplCommand::Config(ConfigCommand::Set { key, value })
                    }
                    Some(&"unset") => {
                        let key = match parts.get(2) {
                            Some(k) => k.to_string(),
                            None => {
                                return Some(Err("Missing key for '/config unset'".to_string()))
                            }
                        };
                        ReplCommand::Config(ConfigCommand::Unset { key })
                    }
                    Some(&"path") => ReplCommand::Config(ConfigCommand::Path),
                    Some(other) => {
                        return Some(Err(format!(
                            "Unknown config subcommand '{}'. Use: list, set, unset, path",
                            other
                        )));
                    }
                }
            }
            "approval" | "approve" | "a" => {
                if let Some(mode) = args {
                    match ApprovalMode::parse_str(mode) {
                        Some(m) => ReplCommand::Approval { mode: Some(m) },
                        None => return Some(Err(format!("Invalid approval mode: {}", mode))),
                    }
                } else {
                    ReplCommand::Approval { mode: None }
                }
            }
            "mode" => {
                if let Some(mode) = args {
                    match ApprovalMode::parse_str(mode) {
                        Some(m) => ReplCommand::Mode { mode: Some(m) },
                        None => return Some(Err(format!("Invalid mode: {}", mode))),
                    }
                } else {
                    ReplCommand::Mode { mode: None }
                }
            }
            "clear" | "c" => ReplCommand::Clear,
            "compact" | "k" => ReplCommand::Compact,
            "tokens" | "t" => ReplCommand::Tokens,
            "reset" | "r" => ReplCommand::Reset,
            "mcp" => match crate::mcp::parse_mcp_subcommand(args) {
                Ok(sub) => ReplCommand::Mcp(sub),
                Err(e) => return Some(Err(e)),
            },
            "resume" => {
                let target = args.map(|s| s.to_string());
                ReplCommand::Resume { target }
            }
            "init" => {
                let force = args == Some("--force");
                ReplCommand::Init { force }
            }
            "providers" => ReplCommand::Providers,
            "hooks" => ReplCommand::Hooks,
            "rewind" | "undo" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() == 1 {
                    if cmd_name == "rewind" {
                        ReplCommand::Rewind {
                            list: true,
                            turn: None,
                            scope: CheckpointScope::Both,
                        }
                    } else {
                        ReplCommand::Rewind {
                            list: false,
                            turn: None,
                            scope: CheckpointScope::Both,
                        }
                    }
                } else if parts.len() == 2 {
                    let arg = parts[1];
                    if arg == "list" {
                        ReplCommand::Rewind {
                            list: true,
                            turn: None,
                            scope: CheckpointScope::Both,
                        }
                    } else if let Ok(n) = arg.parse::<usize>() {
                        ReplCommand::Rewind {
                            list: false,
                            turn: Some(n),
                            scope: CheckpointScope::Both,
                        }
                    } else {
                        match CheckpointScope::parse_str(arg) {
                            Some(scope) => ReplCommand::Rewind {
                                list: false,
                                turn: None,
                                scope,
                            },
                            None => {
                                return Some(Err(format!(
                                    "Invalid rewind argument: {}. Use: list, <turn>, or <scope> (files|conversation|both)",
                                    arg
                                )));
                            }
                        }
                    }
                } else if parts.len() == 3 {
                    let turn_arg = parts[1];
                    let scope_arg = parts[2];
                    if let Ok(n) = turn_arg.parse::<usize>() {
                        match CheckpointScope::parse_str(scope_arg) {
                            Some(scope) => ReplCommand::Rewind {
                                list: false,
                                turn: Some(n),
                                scope,
                            },
                            None => {
                                return Some(Err(format!(
                                    "Invalid scope: {}. Use: files, conversation, or both",
                                    scope_arg
                                )));
                            }
                        }
                    } else {
                        return Some(Err(
                            "Usage: /rewind [list|<turn>|<scope>|<turn> <scope>]".to_string()
                        ));
                    }
                } else {
                    return Some(Err(
                        "Usage: /rewind [list|<turn>|<scope>|<turn> <scope>]".to_string()
                    ));
                }
            }
            "fork" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() == 1 {
                    ReplCommand::Fork { turn: None }
                } else if parts.len() == 2 {
                    match parts[1].parse::<usize>() {
                        Ok(n) => ReplCommand::Fork { turn: Some(n) },
                        Err(_) => {
                            return Some(Err(format!(
                                "Invalid fork turn: {}. Must be a number.",
                                parts[1]
                            )));
                        }
                    }
                } else {
                    return Some(Err("Usage: /fork [<turn>]".to_string()));
                }
            }
            "worktree" | "wt" => {
                let action = parts.get(1).map(|s| s.to_string());
                ReplCommand::Worktree { action }
            }
            "workflow" | "wf" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                let name = parts.get(1).map(|s| s.to_string());
                let args = parts.iter().skip(2).map(|s| s.to_string()).collect();
                ReplCommand::Workflow { name, args }
            }
            "recipe" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                let name = parts.get(1).map(|s| s.to_string());
                let args = parts.iter().skip(2).map(|s| s.to_string()).collect();
                ReplCommand::Recipe { name, args }
            }
            "docs" | "conventions" => {
                let topic = parts.get(1).map(|s| s.to_string());
                ReplCommand::Docs { topic }
            }
            "skills" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                let action = match parts.get(1) {
                    Some(s) if *s == "diff" => Some(SkillsAction::Diff),
                    Some(s) if *s == "approve" => Some(SkillsAction::Approve),
                    Some(s) if *s == "reject" => Some(SkillsAction::Reject),
                    _ => None,
                };
                let name = match action {
                    Some(_) => parts.get(2).map(|s| s.to_string()),
                    None => parts.get(1).map(|s| s.to_string()),
                };
                ReplCommand::Skills { action, name }
            }
            "update" | "self-update" => {
                let toks: Vec<&str> = trimmed.split_whitespace().collect();
                let mut check = false;
                let mut version: Option<String> = None;
                let mut yes = false;
                let mut k = 1;
                while k < toks.len() {
                    match toks[k] {
                        "--check" => check = true,
                        "--yes" => yes = true,
                        "--version" => {
                            k += 1;
                            if k >= toks.len() {
                                return Some(Err("Missing value for --version".to_string()));
                            }
                            version = Some(toks[k].to_string());
                        }
                        other => {
                            return Some(Err(format!(
                                "Unknown flag '{}' for /update. Use --check, --version <ver>, and --yes.",
                                other
                            )))
                        }
                    }
                    k += 1;
                }
                ReplCommand::Update {
                    check,
                    version,
                    yes,
                }
            }
            "memory" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                let subcommand = parts.get(1).map(|s| s.to_string()).unwrap_or_default();
                let args = parts.iter().skip(2).map(|s| s.to_string()).collect();
                ReplCommand::Memory { subcommand, args }
            }
            _ => return Some(Err(format!("Unknown command: /{}", cmd_name))),
        };

        Some(Ok(cmd))
    }
}

/// Filter commands by prefix for autocomplete.
pub fn filter_commands(prefix: &str) -> Vec<&'static SlashCommandSpec> {
    let prefix = prefix.trim_start_matches('/').to_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|s| s.name.starts_with(&prefix) || s.aliases.iter().any(|a| a.starts_with(&prefix)))
        .collect()
}

/// Get command spec by name or alias.
pub fn find_command(name: &str) -> Option<&'static SlashCommandSpec> {
    let name = name.trim_start_matches('/').to_lowercase();
    SLASH_COMMANDS
        .iter()
        .find(|s| s.name == name || s.aliases.iter().any(|a| *a == name))
}

/// Generate help text for all commands.
pub fn generate_help() -> String {
    let mut help = "Available slash commands:\n".to_string();
    for spec in SLASH_COMMANDS {
        help.push_str(&format!(
            "  {:<12} {}\n",
            format!("/{}", spec.name),
            spec.description
        ));
    }
    help
}

/// Execute a parsed REPL command against an agent.
/// Returns (output_message, should_exit).
pub async fn execute_repl_command(
    agent: &mut Agent,
    cmd: ReplCommand,
    sandbox_label: &str,
) -> (String, bool) {
    match cmd {
        ReplCommand::Help => (generate_help(), false),
        ReplCommand::Compact => match agent.compact().await {
            Ok(true) => (
                format!(
                    "Compaction complete (~{} tokens remaining).",
                    agent.estimated_tokens()
                ),
                false,
            ),
            Ok(false) => (
                "History is already compact; nothing to summarize.".to_string(),
                false,
            ),
            Err(e) => (format!("Compaction failed: {}", e), false),
        },
        ReplCommand::Tokens => {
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
            (summary, false)
        }
        ReplCommand::Reset => {
            agent.reset_history();
            ("Conversation history reset.".to_string(), false)
        }
        ReplCommand::Quit => ("Goodbye!".to_string(), true),
        ReplCommand::Model { role, model, index } => {
            let msg = match (role.as_deref(), model, index) {
                (None, None, None) => format!(
                    "Architect (primary): {}\nEditor:              {}\nCompaction:          {} (effective: {})",
                    agent.model(),
                    agent.editor_model().unwrap_or("<same as primary>"),
                    agent.compaction_model().unwrap_or("<auto>"),
                    agent
                        .compaction_model()
                        .or(agent.editor_model())
                        .unwrap_or(agent.model()),
                ),
                (None, Some(new_model), None) => {
                    agent.set_model(new_model.clone());
                    format!("Primary (Architect) model switched to '{}'.", new_model)
                }
                (None, None, Some(n)) => {
                    format!(
                        "Model selection by index ({}) requires model discovery; use /model <name> or the model selector.",
                        n
                    )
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
                (Some(other), _, _) => format!(
                    "Unknown /model role '{}'. Use /model [editor|compaction] <name>.",
                    other
                ),
                (None, Some(_), Some(_)) => {
                    "Invalid /model syntax. Use /model [name|N] or /model [role] <name>.".to_string()
                }
            };
            (msg, false)
        }
        ReplCommand::Config(cmd) => {
            let store = ConfigStore::default_location()
                .unwrap_or_else(|_| ConfigStore::new(PathBuf::from(".")));
            match run_config_command(&store, &cmd) {
                Ok(out) => (out, false),
                Err(e) => (e, false),
            }
        }
        ReplCommand::Approval { mode } => {
            let msg = match mode {
                None => format!("Current approval mode: {}", agent.approval_mode().as_str()),
                Some(new_mode) => {
                    agent.set_approval_mode(new_mode);
                    format!("Approval mode set to: {}", new_mode.as_str())
                }
            };
            (msg, false)
        }
        ReplCommand::Mode { mode } => {
            let msg = match mode {
                None => {
                    let current = agent.approval_mode();
                    let next = current.cycle();
                    agent.set_approval_mode(next);
                    format!("Mode: {} → {}", current.label(), next.label())
                }
                Some(new_mode) => {
                    agent.set_approval_mode(new_mode);
                    format!("Mode set to: {}", new_mode.label())
                }
            };
            (msg, false)
        }
        ReplCommand::Status => {
            let msg = format!(
                "Model: {} | Approval: {} | Messages: {}",
                agent.model(),
                agent.approval_mode().as_str(),
                agent.history().len()
            );
            (msg, false)
        }
        ReplCommand::Clear => {
            agent.reset_history();
            ("Conversation cleared.".to_string(), false)
        }
        ReplCommand::Mcp(sub) => {
            let result = crate::mcp::execute_mcp_subcommand(agent, sub).await;
            (result, false)
        }
        ReplCommand::Resume { target } => {
            let (msg, _) = execute_resume(agent, target);
            (msg, false)
        }
        ReplCommand::Init { force } => {
            let msg =
                match crate::init::generate_project_instructions(agent.workspace_root(), force) {
                    Ok(result) => {
                        let status = if result.created { "created" } else { "updated" };
                        let stacks = if result.detected_stacks.is_empty() {
                            "none".to_string()
                        } else {
                            result.detected_stacks.join(", ")
                        };
                        let cmds = result.commands.join("; ");
                        format!(
                            "AGENTS.md {} at {}\nStacks: {}\nCommands: {}",
                            status,
                            result.path.display(),
                            stacks,
                            cmds
                        )
                    }
                    Err(e) => format!("Failed to generate AGENTS.md: {}", e),
                };
            (msg, false)
        }
        ReplCommand::Providers => {
            // Listing is safe everywhere (adds are a CLI concern — they
            // prompt on stdin).
            match crate::providers::run_providers_command(crate::providers::ProvidersCommand::List)
                .await
            {
                Ok(out) => (out, false),
                Err(e) => (format!("Failed to list providers: {e}"), false),
            }
        }
        ReplCommand::Hooks => match agent.hook_runner() {
            Some(runner) if !runner.hooks().is_empty() => {
                let mut lines = vec!["Loaded lifecycle hooks:".to_string()];
                for h in runner.hooks() {
                    let matcher = match &h.matcher {
                        Some(m) => {
                            let parts: Vec<String> = vec![
                                m.tool.clone().unwrap_or_default(),
                                m.path.clone().unwrap_or_default(),
                            ]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect();
                            if parts.is_empty() {
                                String::new()
                            } else {
                                format!(" (matches: {})", parts.join(", "))
                            }
                        }
                        None => String::new(),
                    };
                    let status = if h.enabled { "enabled" } else { "disabled" };
                    lines.push(format!(
                        "  [{}] {} - {}{} [timeout: {}ms] [{}]",
                        h.event.as_str(),
                        h.name.as_deref().unwrap_or("(unnamed)"),
                        h.command,
                        matcher,
                        h.timeout_ms,
                        status
                    ));
                }
                (lines.join("\n"), false)
            }
            _ => ("No lifecycle hooks configured.".to_string(), false),
        },
        ReplCommand::Rewind { list: true, .. } => {
            let list = agent.checkpoints().format_list();
            if list.is_empty() {
                ("No checkpoints available.".to_string(), false)
            } else {
                (list, false)
            }
        }
        ReplCommand::Rewind {
            list: false,
            turn,
            scope,
        } => match agent.rewind(turn, scope) {
            Ok(result) => {
                let mut msg = format!(
                    "Rewound to turn {} ({} messages).",
                    result.target_turn, result.new_history_len
                );
                if !result.restored_files.is_empty() {
                    msg.push_str(&format!(
                        " Restored {} file(s).",
                        result.restored_files.len()
                    ));
                }
                if !result.removed_files.is_empty() {
                    msg.push_str(&format!(" Removed {} file(s).", result.removed_files.len()));
                }
                (msg, false)
            }
            Err(e) => (format!("Rewind failed: {}", e), false),
        },
        ReplCommand::Fork { turn } => {
            let forked_turn = turn.unwrap_or_else(|| agent.turn_counter());
            match agent.fork_history_at_turn(Some(forked_turn)) {
                Ok((hist, _)) => {
                    let new_id = uuid::Uuid::new_v4().to_string();
                    agent.set_history(hist);
                    agent.set_turn_counter(forked_turn);
                    agent.checkpoints_mut().set_session_id(new_id.clone());
                    agent.checkpoints_mut().truncate_from(forked_turn + 1);
                    (
                        format!(
                            "Forked conversation at turn {} (session: {}).",
                            forked_turn,
                            &new_id[..8]
                        ),
                        false,
                    )
                }
                Err(e) => (format!("Fork failed: {}", e), false),
            }
        }
        ReplCommand::Worktree { action } => {
            let action = action.as_deref().unwrap_or("status");
            let root = agent.workspace_root();
            let branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
            match action {
                "status" => {
                    let status = run_git(root, &["status", "--short"]);
                    let diff = run_git(root, &["diff", "--stat"]);
                    (
                        format!(
                            "Branch: {}\n\nStatus:\n{}\n\nDiff:\n{}",
                            branch,
                            if status.is_empty() {
                                "(clean)"
                            } else {
                                &status
                            },
                            if diff.is_empty() {
                                "(no changes)"
                            } else {
                                &diff
                            }
                        ),
                        false,
                    )
                }
                "diff" => {
                    let diff = run_git(root, &["diff", "--stat"]);
                    (
                        format!(
                            "Branch: {}\n\nDiff:\n{}",
                            branch,
                            if diff.is_empty() {
                                "(no changes)"
                            } else {
                                &diff
                            }
                        ),
                        false,
                    )
                }
                "cleanup" => {
                    if branch.starts_with("hypercode/") {
                        (
                            format!(
                                "On worktree branch '{}'. Run `git worktree remove {}` and `git branch -d {}` to clean up.",
                                branch, root.display(), branch
                            ),
                            false,
                        )
                    } else {
                        (
                            format!(
                                "On branch '{}'. Not a worktree branch — nothing to clean up.",
                                branch
                            ),
                            false,
                        )
                    }
                }
                other => (
                    format!(
                        "Unknown worktree action: {}. Use: status, diff, cleanup",
                        other
                    ),
                    false,
                ),
            }
        }
        ReplCommand::Workflow { name, args } => {
            let root = agent.workspace_root();
            let result = match name.as_deref() {
                None | Some("list") => {
                    let wfs = crate::workflows::discover_workflows(root);
                    if wfs.is_empty() {
                        "No workflows found in .hypercode/workflows/".to_string()
                    } else {
                        let mut out = "Available workflows:\n".to_string();
                        for wf in wfs {
                            out.push_str(&format!("- {} — {}\n", wf.name, wf.description));
                            if !wf.params.is_empty() {
                                out.push_str(&format!(
                                    "  Params: {}\n",
                                    wf.params
                                        .iter()
                                        .map(|p| p.name.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ));
                            }
                        }
                        out
                    }
                }
                Some(wf_name) => match crate::workflows::find_workflow(root, wf_name) {
                    Some(wf) => {
                        let param_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                        let params = crate::workflows::parse_key_value_args(&param_refs);
                        match crate::workflows::render_workflow(&wf, &params) {
                            Ok(rendered) => rendered,
                            Err(e) => format!("Error rendering workflow '{}': {}", wf_name, e),
                        }
                    }
                    None => format!("Workflow '{}' not found", wf_name),
                },
            };
            (result, false)
        }
        ReplCommand::Recipe { name, args } => {
            let root = agent.workspace_root().to_path_buf();
            let result = match name.as_deref() {
                None | Some("list") => {
                    crate::recipe::format_recipe_list(&crate::recipe::discover_recipes(&root))
                }
                Some(recipe_name) => {
                    let param_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                    let params = crate::recipe::parse_key_value_args(&param_refs);

                    let outcome = async {
                        let path = crate::recipe::resolve_recipe_path(&root, recipe_name)
                            .map_err(|e| e.to_string())?;
                        let recipe =
                            crate::recipe::load_recipe_file(&path).map_err(|e| e.to_string())?;
                        let plan = crate::recipe::build_plan(&recipe, &params, &root)
                            .map_err(|e| e.to_string())?;

                        if plan.mcp_servers.is_empty() {
                            let responses = run_recipe_plan(agent, &plan).await?;
                            return Ok::<_, String>((plan.title, responses.len()));
                        }

                        let manager = Arc::new(McpManager::with_config(
                            &root,
                            McpFileConfig {
                                catalog_mode: agent.mcp_manager().is_catalog_mode().await,
                                servers: plan.mcp_servers.clone(),
                            },
                        ));
                        for server in &plan.mcp_server_names {
                            if let Err(e) = manager.connect_server(server).await {
                                for connected in &plan.mcp_server_names {
                                    let _ = manager.disconnect_server(connected).await;
                                }
                                return Err(e);
                            }
                        }

                        let original = agent.set_mcp_manager(manager);
                        agent.sync_mcp_tools().await;
                        let responses = run_recipe_plan(agent, &plan).await;
                        let recipe_manager = agent.set_mcp_manager(original);
                        for server in &plan.mcp_server_names {
                            let _ = recipe_manager.disconnect_server(server).await;
                        }
                        agent.sync_mcp_tools().await;
                        Ok((plan.title.clone(), responses?.len()))
                    }
                    .await;

                    match outcome {
                        Ok((title, stages)) => {
                            format!("Ran recipe '{}' ({} stages).", title, stages)
                        }
                        Err(e) => format!("Error running recipe '{}': {}", recipe_name, e),
                    }
                }
            };
            (result, false)
        }
        ReplCommand::Docs { topic } => {
            let result = match topic.as_deref() {
                None | Some("conventions") | Some("hypercode-conventions") => {
                    crate::conventions::HYPERCODE_CONVENTIONS_DOCS.to_string()
                }
                Some(name) => {
                    let root = agent.workspace_root();
                    match crate::conventions::load_skill(root, name) {
                        Some(skill) => skill.body,
                        None => {
                            let available =
                                crate::conventions::HypercodeConventions::discover(root).skills;
                            if available.is_empty() {
                                format!("Skill '{}' not found. No custom skills available.", name)
                            } else {
                                format!(
                                    "Skill '{}' not found. Available skills: {}",
                                    name,
                                    available
                                        .iter()
                                        .map(|s| s.name.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            }
                        }
                    }
                }
            };
            (result, false)
        }
        ReplCommand::Skills { action, name } => {
            let root = agent.workspace_root();
            let result = match action {
                Some(SkillsAction::Diff) => match name.as_deref() {
                    Some(skill_id) => {
                        match crate::skills_staging::diff_staged_skill(root, skill_id) {
                            Ok(diff) => diff,
                            Err(e) => format!("Error diffing staged skill '{}': {}", skill_id, e),
                        }
                    }
                    None => "Usage: /skills diff <skill-id>".to_string(),
                },
                Some(SkillsAction::Approve) => match name.as_deref() {
                    Some(skill_id) => {
                        match crate::skills_staging::approve_staged_skill(root, skill_id) {
                            Ok(msg) => msg,
                            Err(e) => format!("Error approving skill '{}': {}", skill_id, e),
                        }
                    }
                    None => "Usage: /skills approve <skill-id>".to_string(),
                },
                Some(SkillsAction::Reject) => match name.as_deref() {
                    Some(skill_id) => {
                        match crate::skills_staging::reject_staged_skill(root, skill_id) {
                            Ok(msg) => msg,
                            Err(e) => format!("Error rejecting skill '{}': {}", skill_id, e),
                        }
                    }
                    None => "Usage: /skills reject <skill-id>".to_string(),
                },
                None => match name.as_deref() {
                    None => {
                        let listings = crate::conventions::list_skills(root);
                        let mut out = String::from("Skills:\n");
                        for listing in &listings {
                            let source = match listing.source {
                                crate::conventions::SkillSource::Project => "[project]",
                                crate::conventions::SkillSource::User => "[user]",
                                crate::conventions::SkillSource::Builtin => "[built-in]",
                            };
                            let desc = if listing.skill.description.is_empty() {
                                String::new()
                            } else {
                                format!(" — {}", listing.skill.description)
                            };
                            out.push_str(&format!("  {} {}{}\n", source, listing.skill.name, desc));
                        }
                        if listings.is_empty() {
                            out.push_str("  (none)\n");
                        }
                        // Show pending skills footer
                        match crate::skills_staging::list_staged_skills(root) {
                            Ok(pending) if !pending.is_empty() => {
                                out.push_str(&format!(
                                    "\nPending (staged) skills: {} (use /skills diff <id> to review)",
                                    pending.join(", ")
                                ));
                            }
                            _ => {}
                        }
                        out.push_str("\nUse /skills <name> to load a skill (Tab completes names).");
                        out
                    }
                    Some(skill_name) => match crate::conventions::load_skill(root, skill_name) {
                        Some(skill) => skill.body,
                        None => {
                            let available: Vec<String> = crate::conventions::list_skills(root)
                                .into_iter()
                                .map(|l| l.skill.name)
                                .collect();
                            if available.is_empty() {
                                format!("Skill '{}' not found. No skills available.", skill_name)
                            } else {
                                format!(
                                    "Skill '{}' not found. Available skills: {}",
                                    skill_name,
                                    available.join(", ")
                                )
                            }
                        }
                    },
                },
            };
            (result, false)
        }
        ReplCommand::Update {
            check,
            version,
            yes,
        } => {
            // Generic (non-TUI) path: the TUI intercepts /update earlier for
            // an interactive y/N prompt; web/scripted callers reach this arm.
            let opts = crate::updater::UpdateOptions {
                check_only: check,
                version: version.clone(),
                yes,
                ..Default::default()
            };
            let result = if check {
                match crate::updater::check_for_update(&opts.api_base).await {
                    Ok(outcome) => {
                        if outcome.update_available {
                            format!(
                                "Update available: {} → {}. Run /update --yes to install.",
                                outcome.current, outcome.latest
                            )
                        } else {
                            format!(
                                "hypercode {} is up to date (latest: {}).",
                                outcome.current, outcome.latest
                            )
                        }
                    }
                    Err(e) => format!("Update check failed: {e}"),
                }
            } else if yes {
                match std::env::current_exe() {
                    Ok(exe) => {
                        let mut progress = Vec::new();
                        let res = crate::updater::perform_update(&opts, &exe, &mut |s| {
                            progress.push(s.to_string())
                        })
                        .await;
                        match res {
                            Ok(msg) => format!("{}\n{}", progress.join("\n"), msg),
                            Err(e) => format!("Update failed: {e}"),
                        }
                    }
                    Err(e) => format!("Cannot locate the current binary: {e}"),
                }
            } else {
                "Update requires confirmation: re-run with /update --yes \
                 (or run `hypercode update` interactively)."
                    .to_string()
            };
            (result, false)
        }
        ReplCommand::Memory { subcommand, args } => {
            let store = match agent.memory_store() {
                Some(s) => s.clone(),
                None => return ("Memory is disabled or unavailable.".to_string(), false),
            };
            let result = execute_memory_command(&store, &subcommand, &args).await;
            (result, false)
        }
    }
}

async fn execute_memory_command(
    store: &Arc<dyn crate::memory::MemoryStore>,
    subcommand: &str,
    args: &[String],
) -> String {
    match subcommand {
        "" | "help" => memory_help(),
        "show" => memory_show(store, args).await,
        "search" => memory_search(store, args).await,
        "add" => memory_add(store, args).await,
        "clear" => memory_clear(store, args).await,
        "reindex" => memory_reindex(store).await,
        "stats" => memory_stats(store).await,
        "setup" => memory_setup(),
        other => format!("Unknown memory subcommand: {}. Use /memory help.", other),
    }
}

fn memory_help() -> String {
    "Memory commands:\n\
     /memory show [scope] [--history]    List memories (scope: user|repo|team)\n\
     /memory search <query> [scope]      Search memories\n\
     /memory add <fact> [--scope user|repo|team] [--tags a,b]  Add a memory\n\
     /memory clear <scope> [--yes] [--history]  Clear memories (requires --yes)\n\
     /memory reindex                     Reindex memories for search\n\
     /memory stats                       Show memory statistics\n\
     /memory setup                       Show current memory configuration\n\
     /memory help                        Show this help"
        .to_string()
}

async fn memory_show(store: &Arc<dyn crate::memory::MemoryStore>, args: &[String]) -> String {
    let scope = parse_memory_scope_arg(args);
    let include_expired = args.iter().any(|a| a == "--history");
    let limit = 20;

    match store.list(scope, include_expired, limit).await {
        Ok(records) if records.is_empty() => {
            let scope_str = scope.map(|s| s.as_str()).unwrap_or("all");
            format!("No memories in scope '{}'.", scope_str)
        }
        Ok(records) => {
            let mut out = format!("Memories ({}):\n\n", records.len());
            for record in &records {
                let id_prefix = &record.id[..8.min(record.id.len())];
                let tags = if record.tags.is_empty() {
                    String::new()
                } else {
                    format!(" [tags: {}]", record.tags.join(", "))
                };
                out.push_str(&format!(
                    "[{}] scope={} status={} created={}\n  {}{}\n",
                    id_prefix,
                    record.scope,
                    record.status,
                    record.created_at.format("%Y-%m-%d %H:%M"),
                    truncate(&record.content, 150),
                    tags
                ));
            }
            out
        }
        Err(e) => format!("Failed to list memories: {}", e),
    }
}

async fn memory_search(store: &Arc<dyn crate::memory::MemoryStore>, args: &[String]) -> String {
    if args.is_empty() {
        return "Usage: /memory search <query> [scope]".to_string();
    }
    let scope = args
        .last()
        .filter(|_| args.len() > 1)
        .and_then(|arg| crate::memory::MemoryScope::parse_str(arg).ok());
    let query_end = args.len() - usize::from(scope.is_some());
    let query = args[..query_end].join(" ");

    match store.search(&query, scope, 8).await {
        Ok(hits) if hits.is_empty() => format!("No memories found matching '{}'.", query),
        Ok(hits) => {
            let mut out = format!("Found {} memory(ies) matching '{}':\n\n", hits.len(), query);
            for (i, hit) in hits.iter().enumerate() {
                let id_prefix = &hit.record.id[..8.min(hit.record.id.len())];
                let tags = if hit.record.tags.is_empty() {
                    String::new()
                } else {
                    format!(" [tags: {}]", hit.record.tags.join(", "))
                };
                out.push_str(&format!(
                    "{}. [{}] scope={} score={:.3}{}\n   {}\n",
                    i + 1,
                    id_prefix,
                    hit.record.scope,
                    hit.score,
                    tags,
                    truncate(&hit.record.content, 150)
                ));
            }
            out
        }
        Err(e) => format!("Memory search failed: {}", e),
    }
}

async fn memory_add(store: &Arc<dyn crate::memory::MemoryStore>, args: &[String]) -> String {
    if args.is_empty() {
        return "Usage: /memory add <fact> [--scope user|repo|team] [--tags a,b]".to_string();
    }

    let mut content = String::new();
    let mut scope = crate::memory::MemoryScope::Repo;
    let mut tags = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--scope" => {
                i += 1;
                if i < args.len() {
                    if let Ok(s) = crate::memory::MemoryScope::parse_str(&args[i]) {
                        scope = s;
                    }
                }
            }
            "--tags" => {
                i += 1;
                if i < args.len() {
                    tags = args[i]
                        .split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect();
                }
            }
            other => {
                if content.is_empty() {
                    content = other.to_string();
                } else {
                    content.push(' ');
                    content.push_str(other);
                }
            }
        }
        i += 1;
    }

    if content.is_empty() {
        return "Memory content is empty.".to_string();
    }

    let draft = crate::memory::MemoryDraft {
        content,
        scope,
        tags,
        supersedes: None,
    };

    match store.save(draft).await {
        Ok(record) => {
            let id_prefix = &record.id[..8.min(record.id.len())];
            format!("Memory saved: [{}] scope={}", id_prefix, record.scope)
        }
        Err(e) => format!("Failed to save memory: {}", e),
    }
}

async fn memory_clear(store: &Arc<dyn crate::memory::MemoryStore>, args: &[String]) -> String {
    if args.is_empty() {
        return "Usage: /memory clear <scope> [--yes] [--history]".to_string();
    }

    let scope_str = &args[0];
    let has_yes = args.iter().any(|a| a == "--yes");
    let purge_history = args.iter().any(|a| a == "--history");

    let scope = match crate::memory::MemoryScope::parse_str(scope_str) {
        Ok(s) => s,
        Err(_) => return format!("Invalid scope '{}'. Use: user, repo, team.", scope_str),
    };

    if !has_yes {
        return format!(
            "Refusing to clear scope '{}' without --yes. Use /memory clear {} --yes{} to confirm.",
            scope,
            scope,
            if purge_history { " --history" } else { "" }
        );
    }

    match store.clear(scope, purge_history).await {
        Ok(count) => {
            if purge_history {
                format!(
                    "Purged {} expired memory(ies) from scope '{}'.",
                    count, scope
                )
            } else {
                format!("Cleared {} memory(ies) from scope '{}'.", count, scope)
            }
        }
        Err(e) => format!("Failed to clear memories: {}", e),
    }
}

async fn memory_reindex(store: &Arc<dyn crate::memory::MemoryStore>) -> String {
    match store.reindex().await {
        Ok((reindexed, failed)) => {
            format!(
                "Reindex complete: {} reindexed, {} failed.",
                reindexed, failed
            )
        }
        Err(e) => format!("Reindex failed: {}", e),
    }
}

async fn memory_stats(store: &Arc<dyn crate::memory::MemoryStore>) -> String {
    match store.stats().await {
        Ok(stats) => {
            let mut out = "Memory statistics:\n\n".to_string();
            for (scope, scope_stats) in &stats.per_scope {
                out.push_str(&format!(
                    "  {}: {} current, {} expired, {} pending\n",
                    scope, scope_stats.current, scope_stats.expired, scope_stats.pending
                ));
            }
            out.push_str(&format!("  Embedded: {}\n", stats.embedded));
            out.push_str(&format!("  DB size: {} bytes\n", stats.db_size_bytes));
            if let Some(err) = &stats.last_embedding_error {
                out.push_str(&format!("  Last embedding error: {}\n", err));
            }
            out
        }
        Err(e) => format!("Failed to get memory stats: {}", e),
    }
}

fn memory_setup() -> String {
    let settings = ConfigStore::default_location()
        .map(|store| store.load_settings())
        .unwrap_or_default();
    let m = &settings.memory;

    let mut out = "Memory configuration:\n\n".to_string();
    out.push_str(&format!("  enabled:          {}\n", m.enabled));
    out.push_str(&format!("  write_approval:   {}\n", m.write_approval));
    out.push_str(&format!("  tier0_token_cap:  {}\n", m.tier0_token_cap));
    out.push_str(&format!(
        "  embedding_model:  {}\n",
        m.embedding_model.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "  embedding_dimensions: {}\n",
        m.embedding_dimensions
            .map_or("(none)".to_string(), |d| d.to_string())
    ));
    out.push_str(&format!(
        "  embedding_max_tokens: {}\n",
        m.embedding_max_tokens
            .map_or("(none)".to_string(), |t| t.to_string())
    ));
    out.push_str(&format!("  remote_enabled:   {}\n", m.remote_enabled));
    out.push_str(&format!("  remote_scopes:    {}\n", m.remote_scopes));
    out.push_str(&format!(
        "  repo_id:          {}\n",
        m.repo_id.as_deref().unwrap_or("(auto-detect)")
    ));

    out.push_str("\nCustomize with:\n");
    out.push_str("  /config set memory.enabled true|false\n");
    out.push_str("  /config set memory.write_approval true|false\n");
    out.push_str("  /config set memory.embedding_model <model-id>\n");
    out.push_str("  /config set memory.embedding_dimensions <n>\n");
    out.push_str("  /config set memory.remote_enabled true|false\n");
    out.push_str("  /config set memory.remote_scopes repo,team\n");
    out.push_str("  /config set memory.repo_id <owner/repo>\n");
    out.push_str(
        "\nNote: Run /memory reindex after changing embedding_model or embedding_dimensions.\n",
    );

    out
}

fn parse_memory_scope_arg(args: &[String]) -> Option<crate::memory::MemoryScope> {
    args.first()
        .and_then(|s| crate::memory::MemoryScope::parse_str(s).ok())
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut cut = max;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…", &s[..cut])
    }
}

fn run_git(root: &std::path::Path, args: &[&str]) -> String {
    match std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if output.status.success() {
                stdout
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if stderr.is_empty() {
                    stdout
                } else {
                    stderr
                }
            }
        }
        Err(e) => format!("git error: {}", e),
    }
}

/// Format a clean, terminal-safe single-line display title (stripping control
/// characters and collapsing whitespace).
fn sanitize_display_title(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let single_line: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = single_line.chars().count();
    if char_count > 72 {
        let prefix: String = single_line.chars().take(71).collect();
        format!("{}…", prefix)
    } else {
        single_line
    }
}

/// Format a clean single-line display title for a saved session.
pub(crate) fn session_display_title(s: &crate::session::SessionListEntry) -> String {
    let raw_title = s.title.trim();
    let raw_preview = s.prompt_preview.trim();
    let chosen = if !raw_title.is_empty()
        && !raw_title.eq_ignore_ascii_case("untitled")
        && !raw_title.eq_ignore_ascii_case("new session")
    {
        raw_title
    } else if !raw_preview.is_empty() {
        raw_preview
    } else if !raw_title.is_empty() {
        raw_title
    } else {
        "(untitled session)"
    };
    let clean = sanitize_display_title(chosen);
    if clean.is_empty() {
        "(untitled session)".to_string()
    } else {
        clean
    }
}

/// List recent sessions for `ws`, falling back to global sessions when the
/// workspace has none yet.
pub(crate) fn list_resumable_sessions(
    store: &crate::session::SessionStore,
    ws: &str,
    limit: usize,
) -> Result<Vec<crate::session::SessionListEntry>, crate::session::SessionError> {
    match store.list_sessions(Some(ws), Some(limit)) {
        Ok(s) if !s.is_empty() => Ok(s),
        _ => store.list_sessions(None, Some(limit)),
    }
}

/// Build `/resume ` completion candidates for a specific workspace only (no
/// global fallback — safe for web completion endpoints).
pub(crate) fn build_workspace_session_completions(
    store: &crate::session::SessionStore,
    ws: &str,
) -> Vec<crate::completions::SessionCompletion> {
    let Ok(sessions) = store.list_sessions(Some(ws), Some(50)) else {
        return Vec::new();
    };
    sessions
        .iter()
        .map(|s| {
            let id_prefix: String = s.id.chars().take(8).collect();
            crate::completions::SessionCompletion {
                title: session_display_title(s),
                meta: format!(
                    "{} · {} · {} msgs",
                    id_prefix,
                    s.updated_at.format("%Y-%m-%d %H:%M"),
                    s.message_count
                ),
                id_prefix,
            }
        })
        .collect()
}

/// Build `/resume ` completion candidates (newest first, labeled by title).
pub(crate) fn build_session_completions(
    store: &crate::session::SessionStore,
    ws: &str,
) -> Vec<crate::completions::SessionCompletion> {
    let Ok(sessions) = list_resumable_sessions(store, ws, 50) else {
        return Vec::new();
    };
    sessions
        .iter()
        .map(|s| {
            let id_prefix: String = s.id.chars().take(8).collect();
            crate::completions::SessionCompletion {
                title: session_display_title(s),
                meta: format!(
                    "{} · {} · {} msgs",
                    id_prefix,
                    s.updated_at.format("%Y-%m-%d %H:%M"),
                    s.message_count
                ),
                id_prefix,
            }
        })
        .collect()
}

fn format_session_list(
    header: &str,
    sessions: &[crate::session::SessionListEntry],
    footer: &str,
    numbered: bool,
) -> String {
    let mut msg = format!("{}\n", header);
    for (idx, s) in sessions.iter().enumerate() {
        let id_prefix: String = s.id.chars().take(8).collect();
        let title = session_display_title(s);
        if numbered {
            msg.push_str(&format!(
                "  {}. {}  [{} · {} · {} msgs]\n",
                idx + 1,
                title,
                id_prefix,
                s.updated_at.format("%Y-%m-%d %H:%M"),
                s.message_count
            ));
        } else {
            msg.push_str(&format!(
                "  - {}  [{} · {} · {} msgs]\n",
                title,
                id_prefix,
                s.updated_at.format("%Y-%m-%d %H:%M"),
                s.message_count
            ));
        }
    }
    msg.push_str(footer);
    msg
}

fn matches_session_keywords(s: &crate::session::SessionListEntry, keywords: &[String]) -> bool {
    let title_lower = s.title.to_lowercase();
    let preview_lower = s.prompt_preview.to_lowercase();
    keywords
        .iter()
        .all(|kw| title_lower.contains(kw) || preview_lower.contains(kw))
}

/// Execute `/resume [title|keywords|N|id|latest]`.
/// Returns `(output_message, did_resume)` so TUI callers know when to rebuild
/// the visible transcript from the resumed agent history.
pub(crate) fn execute_resume(agent: &mut Agent, target: Option<String>) -> (String, bool) {
    let store =
        agent.session_store().cloned().map(Ok).unwrap_or_else(|| {
            crate::session::SessionStore::open_default().map(std::sync::Arc::new)
        });
    let store = match store {
        Ok(s) => s,
        Err(e) => return (format!("Failed to open session store: {}", e), false),
    };
    let ws = agent.workspace_root().to_string_lossy().to_string();

    let Some(raw_target) = target
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    else {
        let sessions = match list_resumable_sessions(&store, &ws, 15) {
            Ok(s) => s,
            Err(e) => return (format!("Failed to list sessions: {}", e), false),
        };
        if sessions.is_empty() {
            return ("No saved sessions found.".to_string(), false);
        }
        return (
            format_session_list(
                "Recent sessions:",
                &sessions,
                "Use /resume <title|keywords|N|id|latest> to resume a session.",
                true,
            ),
            false,
        );
    };

    // 1. Resolve session ID via: "latest", short 1-based numeric index (<8 digits),
    // ID prefix (including 8-char all-digit prefixes), or workspace-scoped title/keyword search.
    let resolved: Option<(String, String)> = if raw_target.eq_ignore_ascii_case("latest") {
        match list_resumable_sessions(&store, &ws, 1) {
            Ok(list) => list
                .into_iter()
                .next()
                .map(|s| (s.id.clone(), session_display_title(&s))),
            Err(e) => return (format!("Failed to list sessions: {}", e), false),
        }
    } else if let Some(n) = raw_target
        .parse::<usize>()
        .ok()
        .filter(|_| raw_target.len() < 8)
    {
        let sessions = match list_resumable_sessions(&store, &ws, 100) {
            Ok(s) => s,
            Err(e) => return (format!("Failed to list sessions: {}", e), false),
        };
        if n >= 1 && n <= sessions.len() {
            let s = &sessions[n - 1];
            Some((s.id.clone(), session_display_title(s)))
        } else {
            return (
                format!(
                    "Invalid session index {}. Available: 1-{}",
                    n,
                    sessions.len()
                ),
                false,
            );
        }
    } else if let Ok(Some(s)) = store.find_by_prefix(&raw_target, Some(&ws)) {
        Some((s.id.clone(), sanitize_display_title(&s.title)))
    } else if let Ok(Some(s)) = store.find_by_prefix(&raw_target, None) {
        Some((s.id.clone(), sanitize_display_title(&s.title)))
    } else {
        let sessions = match list_resumable_sessions(&store, &ws, 100) {
            Ok(s) => s,
            Err(e) => return (format!("Failed to list sessions: {}", e), false),
        };
        let keywords: Vec<String> = raw_target
            .split_whitespace()
            .map(|k| k.to_lowercase())
            .collect();
        let matches: Vec<crate::session::SessionListEntry> = sessions
            .into_iter()
            .filter(|s| matches_session_keywords(s, &keywords))
            .collect();
        match matches.len() {
            0 => None,
            1 => {
                let s = &matches[0];
                Some((s.id.clone(), session_display_title(s)))
            }
            _ => {
                let shown = &matches[..matches.len().min(15)];
                return (
                    format_session_list(
                        &format!("Multiple sessions match '{}':", raw_target),
                        shown,
                        "Narrow your keywords or use /resume <id> to pick one.",
                        false,
                    ),
                    false,
                );
            }
        }
    };

    let Some((session_id, display_title)) = resolved else {
        return (
            format!("No session found matching '{}'.", raw_target),
            false,
        );
    };

    match agent.resume_from_store(&store, &session_id) {
        Ok(step) => {
            agent.set_session_store(Some(store), Some(session_id.clone()));
            let id_prefix: String = session_id.chars().take(8).collect();
            let title_part = if display_title.trim().is_empty() {
                String::new()
            } else {
                format!(" — {}", display_title.trim())
            };
            (
                format!(
                    "Resumed session {}{} (step {}, {} messages)",
                    id_prefix,
                    title_part,
                    step,
                    agent.history().len()
                ),
                true,
            )
        }
        Err(e) => (format!("Failed to resume session: {}", e), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_help() {
        assert!(matches!(
            parse_repl_command("/help").unwrap().unwrap(),
            ReplCommand::Help
        ));
        assert!(matches!(
            parse_repl_command("/h").unwrap().unwrap(),
            ReplCommand::Help
        ));
        assert!(matches!(
            parse_repl_command("/?").unwrap().unwrap(),
            ReplCommand::Help
        ));
    }

    #[test]
    fn test_parse_quit() {
        assert!(matches!(
            parse_repl_command("/quit").unwrap().unwrap(),
            ReplCommand::Quit
        ));
        assert!(matches!(
            parse_repl_command("/exit").unwrap().unwrap(),
            ReplCommand::Quit
        ));
        assert!(matches!(
            parse_repl_command("/q").unwrap().unwrap(),
            ReplCommand::Quit
        ));
    }

    #[test]
    fn test_parse_model() {
        assert!(matches!(
            parse_repl_command("/model").unwrap().unwrap(),
            ReplCommand::Model {
                role: None,
                model: None,
                index: None,
            }
        ));
        assert!(matches!(
            parse_repl_command("/model gpt-4o").unwrap().unwrap(),
            ReplCommand::Model {
                role: None,
                model: Some(_),
                index: None,
            }
        ));
        assert!(matches!(
            parse_repl_command("/model 2").unwrap().unwrap(),
            ReplCommand::Model {
                role: None,
                model: None,
                index: Some(2),
            }
        ));
        assert!(matches!(
            parse_repl_command("/model editor claude-sonnet")
                .unwrap()
                .unwrap(),
            ReplCommand::Model {
                role: Some(_),
                model: Some(_),
                index: None,
            }
        ));
    }

    #[test]
    fn test_parse_config() {
        assert_eq!(
            parse_repl_command("/config").unwrap().unwrap(),
            ReplCommand::Config(ConfigCommand::List)
        );
        assert_eq!(
            parse_repl_command("/config path").unwrap().unwrap(),
            ReplCommand::Config(ConfigCommand::Path)
        );
        assert_eq!(
            parse_repl_command("/config set model gpt-4o")
                .unwrap()
                .unwrap(),
            ReplCommand::Config(ConfigCommand::Set {
                key: "model".to_string(),
                value: "gpt-4o".to_string(),
            })
        );
        assert_eq!(
            parse_repl_command("/config unset model").unwrap().unwrap(),
            ReplCommand::Config(ConfigCommand::Unset {
                key: "model".to_string(),
            })
        );
    }

    #[test]
    fn test_parse_approval() {
        assert!(matches!(
            parse_repl_command("/approval").unwrap().unwrap(),
            ReplCommand::Approval { mode: None }
        ));
        assert!(matches!(
            parse_repl_command("/approval auto").unwrap().unwrap(),
            ReplCommand::Approval { mode: Some(_) }
        ));
    }

    #[test]
    fn test_filter_commands() {
        let results = filter_commands("he");
        assert!(!results.is_empty());
        assert!(results.iter().any(|s| s.name == "help"));

        let results = filter_commands("to");
        assert!(results.iter().any(|s| s.name == "tokens"));

        let results = filter_commands("xyz");
        assert!(results.is_empty());
    }

    #[test]
    fn test_find_command() {
        assert!(find_command("help").is_some());
        assert!(find_command("h").is_some());
        assert!(find_command("tokens").is_some());
        assert!(find_command("status").is_some());
        assert!(find_command("unknown").is_none());
    }

    #[test]
    fn test_non_slash_input() {
        assert!(parse_repl_command("hello").is_none());
        assert!(parse_repl_command("  ").is_none());
    }

    #[test]
    fn test_parse_status() {
        assert!(matches!(
            parse_repl_command("/status").unwrap().unwrap(),
            ReplCommand::Status
        ));
        assert!(matches!(
            parse_repl_command("/s").unwrap().unwrap(),
            ReplCommand::Status
        ));
    }

    #[test]
    fn test_parse_clear() {
        assert!(matches!(
            parse_repl_command("/clear").unwrap().unwrap(),
            ReplCommand::Clear
        ));
        assert!(matches!(
            parse_repl_command("/c").unwrap().unwrap(),
            ReplCommand::Clear
        ));
    }

    #[test]
    fn test_parse_compact() {
        assert!(matches!(
            parse_repl_command("/compact").unwrap().unwrap(),
            ReplCommand::Compact
        ));
        assert!(matches!(
            parse_repl_command("/k").unwrap().unwrap(),
            ReplCommand::Compact
        ));
    }

    #[test]
    fn test_parse_tokens() {
        assert!(matches!(
            parse_repl_command("/tokens").unwrap().unwrap(),
            ReplCommand::Tokens
        ));
        assert!(matches!(
            parse_repl_command("/t").unwrap().unwrap(),
            ReplCommand::Tokens
        ));
    }

    #[test]
    fn test_parse_reset() {
        assert!(matches!(
            parse_repl_command("/reset").unwrap().unwrap(),
            ReplCommand::Reset
        ));
        assert!(matches!(
            parse_repl_command("/r").unwrap().unwrap(),
            ReplCommand::Reset
        ));
    }

    #[test]
    fn test_parse_unknown_command() {
        let result = parse_repl_command("/unknown").unwrap();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Unknown command"));
    }

    #[test]
    fn test_parse_approval_invalid_mode() {
        let result = parse_repl_command("/approval invalid").unwrap();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid approval mode"));
    }

    #[test]
    fn test_parse_approval_all_modes() {
        for mode in ["auto", "smart", "mutations", "all", "chat"] {
            let result = parse_repl_command(&format!("/approval {}", mode)).unwrap();
            assert!(result.is_ok(), "Failed to parse approval mode: {}", mode);
        }
    }

    #[test]
    fn test_parse_case_insensitive() {
        assert!(matches!(
            parse_repl_command("/HELP").unwrap().unwrap(),
            ReplCommand::Help
        ));
        assert!(matches!(
            parse_repl_command("/Quit").unwrap().unwrap(),
            ReplCommand::Quit
        ));
        assert!(matches!(
            parse_repl_command("/MODEL").unwrap().unwrap(),
            ReplCommand::Model { .. }
        ));
    }

    #[test]
    fn test_parse_whitespace_handling() {
        assert!(matches!(
            parse_repl_command("  /help  ").unwrap().unwrap(),
            ReplCommand::Help
        ));
        assert!(matches!(
            parse_repl_command("/model  gpt-4o  ").unwrap().unwrap(),
            ReplCommand::Model {
                role: None,
                model: Some(m),
                index: None,
            } if m == "gpt-4o"
        ));
    }

    #[test]
    fn test_command_registry_complete() {
        // Verify all expected commands are registered
        let expected = [
            "help", "quit", "status", "model", "approval", "clear", "compact", "tokens", "reset",
            "config",
        ];
        for name in &expected {
            assert!(
                find_command(name).is_some(),
                "Command '{}' not found in registry",
                name
            );
        }
    }

    #[test]
    fn test_filter_commands_by_alias() {
        let results = filter_commands("h");
        assert!(results.iter().any(|s| s.name == "help"));

        let results = filter_commands("q");
        assert!(results.iter().any(|s| s.name == "quit"));
    }

    #[test]
    fn test_filter_commands_by_description() {
        let results = filter_commands("model");
        assert!(results.iter().any(|s| s.name == "model"));

        let results = filter_commands("approval");
        assert!(results.iter().any(|s| s.name == "approval"));
    }

    #[test]
    fn test_parse_resume() {
        assert!(matches!(
            parse_repl_command("/resume").unwrap().unwrap(),
            ReplCommand::Resume { target: None }
        ));
    }

    #[test]
    fn test_parse_worktree() {
        assert!(matches!(
            parse_repl_command("/worktree").unwrap().unwrap(),
            ReplCommand::Worktree { action: None }
        ));
        assert!(matches!(
            parse_repl_command("/worktree status").unwrap().unwrap(),
            ReplCommand::Worktree { action: Some(a) } if a == "status"
        ));
        assert!(matches!(
            parse_repl_command("/worktree diff").unwrap().unwrap(),
            ReplCommand::Worktree { action: Some(a) } if a == "diff"
        ));
        assert!(matches!(
            parse_repl_command("/worktree cleanup").unwrap().unwrap(),
            ReplCommand::Worktree { action: Some(a) } if a == "cleanup"
        ));
        assert!(matches!(
            parse_repl_command("/wt status").unwrap().unwrap(),
            ReplCommand::Worktree { action: Some(a) } if a == "status"
        ));
    }

    #[test]
    fn test_parse_resume_latest() {
        assert!(matches!(
            parse_repl_command("/resume latest").unwrap().unwrap(),
            ReplCommand::Resume {
                target: Some(t)
            } if t == "latest"
        ));
    }

    #[test]
    fn test_parse_workflow() {
        assert!(matches!(
            parse_repl_command("/workflow").unwrap().unwrap(),
            ReplCommand::Workflow { name: None, args } if args.is_empty()
        ));
        assert!(matches!(
            parse_repl_command("/workflow list").unwrap().unwrap(),
            ReplCommand::Workflow { name: Some(n), args } if n == "list" && args.is_empty()
        ));
        assert!(matches!(
            parse_repl_command("/workflow review file=src/lib.rs").unwrap().unwrap(),
            ReplCommand::Workflow { name: Some(n), args } if n == "review" && args.len() == 1 && args[0] == "file=src/lib.rs"
        ));
        assert!(matches!(
            parse_repl_command("/wf list").unwrap().unwrap(),
            ReplCommand::Workflow { name: Some(n), args } if n == "list" && args.is_empty()
        ));
    }

    #[test]
    fn test_parse_resume_id() {
        assert!(matches!(
            parse_repl_command("/resume abc123").unwrap().unwrap(),
            ReplCommand::Resume {
                target: Some(t)
            } if t == "abc123"
        ));
    }

    #[test]
    fn test_parse_docs() {
        assert!(matches!(
            parse_repl_command("/docs").unwrap().unwrap(),
            ReplCommand::Docs { topic: None }
        ));
        assert!(matches!(
            parse_repl_command("/docs conventions").unwrap().unwrap(),
            ReplCommand::Docs { topic: Some(t) } if t == "conventions"
        ));
        assert!(matches!(
            parse_repl_command("/docs my-skill").unwrap().unwrap(),
            ReplCommand::Docs { topic: Some(t) } if t == "my-skill"
        ));
        assert!(matches!(
            parse_repl_command("/conventions").unwrap().unwrap(),
            ReplCommand::Docs { topic: None }
        ));
    }

    #[test]
    fn test_parse_init() {
        assert!(matches!(
            parse_repl_command("/init").unwrap().unwrap(),
            ReplCommand::Init { force: false }
        ));
    }

    #[test]
    fn test_parse_init_force() {
        assert!(matches!(
            parse_repl_command("/init --force").unwrap().unwrap(),
            ReplCommand::Init { force: true }
        ));
    }

    #[test]
    fn test_parse_rewind_basic() {
        // /rewind with no args defaults to listing checkpoints
        let result = parse_repl_command("/rewind").unwrap().unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: true,
                turn: None,
                scope: CheckpointScope::Both
            }
        ));
    }

    #[test]
    fn test_parse_rewind_list() {
        let result = parse_repl_command("/rewind list").unwrap().unwrap();
        assert!(matches!(result, ReplCommand::Rewind { list: true, .. }));
    }

    #[test]
    fn test_parse_undo_basic() {
        let result = parse_repl_command("/undo").unwrap().unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: false,
                turn: None,
                scope: CheckpointScope::Both
            }
        ));
    }

    #[test]
    fn test_parse_undo_with_turn() {
        let result = parse_repl_command("/undo 2").unwrap().unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: false,
                turn: Some(2),
                scope: CheckpointScope::Both
            }
        ));
    }

    #[test]
    fn test_parse_undo_files_scope() {
        let result = parse_repl_command("/undo files").unwrap().unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: false,
                turn: None,
                scope: CheckpointScope::Files
            }
        ));
    }

    #[test]
    fn test_parse_rewind_with_turn_and_scope() {
        let result = parse_repl_command("/rewind 1 conversation")
            .unwrap()
            .unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: false,
                turn: Some(1),
                scope: CheckpointScope::Conversation
            }
        ));
    }

    #[test]
    fn test_parse_rewind_both_scope() {
        let result = parse_repl_command("/rewind 2 both").unwrap().unwrap();
        assert!(matches!(
            result,
            ReplCommand::Rewind {
                list: false,
                turn: Some(2),
                scope: CheckpointScope::Both
            }
        ));
    }

    #[test]
    fn test_parse_rewind_invalid_scope() {
        let result = parse_repl_command("/rewind 1 invalid").unwrap();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid scope"));
    }

    #[test]
    fn test_parse_rewind_invalid_arg() {
        let result = parse_repl_command("/rewind abc").unwrap();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid rewind argument"));
    }

    #[test]
    fn test_parse_fork_basic() {
        let result = parse_repl_command("/fork").unwrap().unwrap();
        assert!(matches!(result, ReplCommand::Fork { turn: None }));
    }

    #[test]
    fn test_parse_fork_with_turn() {
        let result = parse_repl_command("/fork 1").unwrap().unwrap();
        assert!(matches!(result, ReplCommand::Fork { turn: Some(1) }));
    }

    #[test]
    fn test_parse_fork_invalid_turn() {
        let result = parse_repl_command("/fork abc").unwrap();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid fork turn"));
    }

    #[test]
    fn test_parse_rewind_case_insensitive() {
        assert!(matches!(
            parse_repl_command("/REWIND").unwrap().unwrap(),
            ReplCommand::Rewind { .. }
        ));
        assert!(matches!(
            parse_repl_command("/Undo").unwrap().unwrap(),
            ReplCommand::Rewind { .. }
        ));
        assert!(matches!(
            parse_repl_command("/FORK").unwrap().unwrap(),
            ReplCommand::Fork { .. }
        ));
    }

    #[test]
    fn test_parse_skills() {
        assert!(matches!(
            parse_repl_command("/skills").unwrap().unwrap(),
            ReplCommand::Skills {
                action: None,
                name: None
            }
        ));
        assert!(matches!(
            parse_repl_command("/skills migrate-from-cursor")
                .unwrap()
                .unwrap(),
            ReplCommand::Skills { action: None, name: Some(n) } if n == "migrate-from-cursor"
        ));
    }

    #[test]
    fn test_parse_skills_staging_actions() {
        // /skills diff x
        let parsed = parse_repl_command("/skills diff my-skill")
            .unwrap()
            .unwrap();
        match parsed {
            ReplCommand::Skills { action, name } => {
                assert!(matches!(action, Some(SkillsAction::Diff)));
                assert_eq!(name, Some("my-skill".to_string()));
            }
            other => panic!("Expected Skills, got {:?}", other),
        }
        // /skills approve x
        assert!(matches!(
            parse_repl_command("/skills approve my-skill").unwrap().unwrap(),
            ReplCommand::Skills { action: Some(SkillsAction::Approve), name: Some(n) } if n == "my-skill"
        ));
        // /skills reject x
        assert!(matches!(
            parse_repl_command("/skills reject my-skill").unwrap().unwrap(),
            ReplCommand::Skills { action: Some(SkillsAction::Reject), name: Some(n) } if n == "my-skill"
        ));
        // /skills diff (no id)
        assert!(matches!(
            parse_repl_command("/skills diff").unwrap().unwrap(),
            ReplCommand::Skills {
                action: Some(SkillsAction::Diff),
                name: None
            }
        ));
        // /skills foo (load semantics unchanged)
        assert!(matches!(
            parse_repl_command("/skills foo").unwrap().unwrap(),
            ReplCommand::Skills { action: None, name: Some(n) } if n == "foo"
        ));
        // /skills (listing)
        assert!(matches!(
            parse_repl_command("/skills").unwrap().unwrap(),
            ReplCommand::Skills {
                action: None,
                name: None
            }
        ));
        // /skills diff a b (extra args — second arg becomes name, rest ignored)
        assert!(matches!(
            parse_repl_command("/skills diff a b").unwrap().unwrap(),
            ReplCommand::Skills { action: Some(SkillsAction::Diff), name: Some(n) } if n == "a"
        ));
    }

    struct SkillsDummyBackend;

    #[async_trait::async_trait]
    impl crate::agent::ChatBackend for SkillsDummyBackend {
        async fn chat(
            &self,
            _key: &str,
            request: hyperinfer_core::ChatRequest,
        ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
            Ok(hyperinfer_core::ChatResponse {
                id: "test".to_string(),
                model: request.model,
                choices: vec![],
                usage: hyperinfer_core::Usage::default(),
            })
        }
    }

    #[tokio::test]
    async fn test_execute_skills_listing_and_load() {
        use crate::agent::{Agent, AgentConfig};
        use crate::tool::{ToolContext, ToolRegistry};
        use std::sync::Arc;

        let tmp = tempfile::TempDir::new().unwrap();
        let mut agent = Agent::new(
            AgentConfig::default(),
            Arc::new(SkillsDummyBackend),
            ToolRegistry::new(),
            ToolContext::new(tmp.path()),
        );

        let (listing, exit) = execute_repl_command(
            &mut agent,
            ReplCommand::Skills {
                action: None,
                name: None,
            },
            "test",
        )
        .await;
        assert!(!exit);
        for expected in [
            "[built-in] hypercode-setup",
            "[built-in] migrate-from-claude-code",
            "[built-in] migrate-from-cursor",
            "[built-in] migrate-from-agy-codex",
            "[built-in] create-hypercode-skill",
            "[built-in] hypercode-conventions",
        ] {
            assert!(
                listing.contains(expected),
                "listing missing {}: {}",
                expected,
                listing
            );
        }
        assert!(listing.contains("/skills <name>"));

        let (body, _) = execute_repl_command(
            &mut agent,
            ReplCommand::Skills {
                action: None,
                name: Some("create-hypercode-skill".into()),
            },
            "test",
        )
        .await;
        assert!(body.contains("frontmatter"), "loaded body wrong: {}", body);
    }

    #[test]
    fn test_parse_update() {
        assert!(matches!(
            parse_repl_command("/update").unwrap().unwrap(),
            ReplCommand::Update {
                check: false,
                version: None,
                yes: false
            }
        ));
        assert!(matches!(
            parse_repl_command("/update --check").unwrap().unwrap(),
            ReplCommand::Update {
                check: true,
                version: None,
                yes: false
            }
        ));
        assert!(matches!(
            parse_repl_command("/update --version 0.3.0 --yes").unwrap().unwrap(),
            ReplCommand::Update { check: false, version: Some(v), yes: true } if v == "0.3.0"
        ));
        assert!(matches!(
            parse_repl_command("/self-update --yes").unwrap().unwrap(),
            ReplCommand::Update {
                check: false,
                version: None,
                yes: true
            }
        ));
        // Parse errors surface as Err, not None.
        assert!(parse_repl_command("/update --wat").unwrap().is_err());
        assert!(parse_repl_command("/update --version").unwrap().is_err());
    }

    #[test]
    fn test_parse_providers() {
        assert!(matches!(
            parse_repl_command("/providers").unwrap().unwrap(),
            ReplCommand::Providers
        ));
        // Extra args are ignored, consistent with other no-arg commands
        // (e.g. /hooks).
        assert!(matches!(
            parse_repl_command("/providers extra").unwrap().unwrap(),
            ReplCommand::Providers
        ));
    }

    #[test]
    fn test_command_registry_new_commands() {
        assert!(find_command("worktree").is_some());
        assert!(find_command("wt").is_some());
        assert!(find_command("workflow").is_some());
        assert!(find_command("wf").is_some());
        assert!(find_command("docs").is_some());
        assert!(find_command("conventions").is_some());
        assert!(find_command("skills").is_some());
        assert!(find_command("update").is_some());
        assert!(find_command("self-update").is_some());
        assert!(find_command("providers").is_some());
        assert!(find_command("recipe").is_some());
    }

    #[test]
    fn test_parse_recipe() {
        assert!(matches!(
            parse_repl_command("/recipe").unwrap().unwrap(),
            ReplCommand::Recipe { name: None, .. }
        ));
        assert!(matches!(
            parse_repl_command("/recipe list").unwrap().unwrap(),
            ReplCommand::Recipe { name: Some(ref n), .. } if n == "list"
        ));
        let parsed = parse_repl_command("/recipe pr-review pr=42 focus=all")
            .unwrap()
            .unwrap();
        match parsed {
            ReplCommand::Recipe { name, args } => {
                assert_eq!(name.as_deref(), Some("pr-review"));
                assert_eq!(args, vec!["pr=42".to_string(), "focus=all".to_string()]);
            }
            other => panic!("expected Recipe, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_memory_setup() {
        let parsed = parse_repl_command("/memory setup").unwrap().unwrap();
        match parsed {
            ReplCommand::Memory { subcommand, args } => {
                assert_eq!(subcommand, "setup");
                assert!(args.is_empty());
            }
            other => panic!("expected Memory setup, got {other:?}"),
        }
    }

    #[test]
    fn test_memory_setup_output() {
        let output = memory_setup();
        assert!(output.contains("Memory configuration:"));
        assert!(output.contains("enabled:"));
        assert!(output.contains("write_approval:"));
        assert!(output.contains("tier0_token_cap:"));
        assert!(output.contains("embedding_model:"));
        assert!(output.contains("embedding_dimensions:"));
        assert!(output.contains("embedding_max_tokens:"));
        assert!(output.contains("remote_enabled:"));
        assert!(output.contains("remote_scopes:"));
        assert!(output.contains("repo_id:"));
        assert!(output.contains("/config set memory."));
        assert!(output.contains("/memory reindex"));
    }

    #[test]
    fn test_execute_resume_by_title_keywords_and_index() {
        struct DummyClient;
        #[async_trait::async_trait]
        impl crate::ChatBackend for DummyClient {
            async fn chat(
                &self,
                _key: &str,
                _request: hyperinfer_core::ChatRequest,
            ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError>
            {
                unimplemented!("unused in resume test")
            }

            async fn chat_stream(
                &self,
                _key: &str,
                _request: hyperinfer_core::ChatRequest,
            ) -> Result<crate::ChatStream, hyperinfer_core::HyperInferError> {
                unimplemented!("unused in resume test")
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let store = std::sync::Arc::new(crate::session::SessionStore::in_memory().unwrap());
        let ws = tmp.path().to_string_lossy().to_string();
        let now = chrono::Utc::now();

        let seed =
            |id: &str, title: &str, msgs: Vec<hyperinfer_core::ChatMessage>, offset_secs: i64| {
                let ts = now + chrono::Duration::seconds(offset_secs);
                store
                    .upsert_session(&crate::session::PersistedSession {
                        id: id.to_string(),
                        title: title.to_string(),
                        model: "muse-glimmer-1.5-30b".to_string(),
                        workspace: ws.clone(),
                        status: crate::session::SessionStatus::Active,
                        pending_approval: None,
                        ui_state_json: None,
                        created_at: ts,
                        updated_at: ts,
                    })
                    .unwrap();
                store
                    .append_step(&crate::session::SessionStepRecord {
                        session_id: id.to_string(),
                        step_index: 1,
                        messages: msgs,
                        tool_results: vec![],
                        token_usage: None,
                        pending_approval: None,
                        git_snapshot_ref: None,
                        created_at: ts,
                    })
                    .unwrap();
            };

        seed(
            "aaaa1111-0000-0000-0000-000000000001",
            "Fix ACP MCP auto_load",
            vec![
                hyperinfer_core::ChatMessage::user("Fix ACP MCP auto_load"),
                hyperinfer_core::ChatMessage::assistant("Done fixing ACP."),
            ],
            1,
        );
        seed(
            "bbbb2222-0000-0000-0000-000000000002",
            "Plan mode live checklist",
            vec![
                hyperinfer_core::ChatMessage::user("Plan mode live checklist"),
                hyperinfer_core::ChatMessage::assistant("Checklist ready."),
            ],
            2,
        );
        seed(
            "cccc3333-0000-0000-0000-000000000003",
            "Fix status bar model",
            vec![hyperinfer_core::ChatMessage::user("Fix status bar model")],
            3,
        );

        let client: std::sync::Arc<dyn crate::ChatBackend> = std::sync::Arc::new(DummyClient);
        let mut agent = Agent::new(
            crate::agent::AgentConfig::default(),
            client,
            crate::tool::ToolRegistry::new(),
            crate::tool::ToolContext::new(tmp.path()),
        );
        agent.set_session_store(Some(store.clone()), None);

        // No-arg list shows numbered titles
        let (list_msg, resumed) = execute_resume(&mut agent, None);
        assert!(!resumed);
        assert!(list_msg.contains("1. "));
        assert!(list_msg.contains("Fix ACP MCP auto_load"));

        // Ambiguous keyword ("fix" matches s1 and s3) returns disambiguation list
        let (ambig_msg, resumed) = execute_resume(&mut agent, Some("fix".into()));
        assert!(!resumed);
        assert!(ambig_msg.contains("Multiple sessions match 'fix'"));

        // Multi-word keyword uniquely matches s1 and restores its history
        let (ok_msg, resumed) = execute_resume(&mut agent, Some("acp mcp".into()));
        assert!(resumed, "expected resume to succeed, got: {}", ok_msg);
        assert!(ok_msg.contains("Fix ACP MCP auto_load"));
        assert!(agent
            .history()
            .iter()
            .any(|m| m.content.contains("Done fixing ACP.")));

        // 1-based index resumes the newest session
        let (idx_msg, resumed) = execute_resume(&mut agent, Some("1".into()));
        assert!(
            resumed,
            "expected index resume to succeed, got: {}",
            idx_msg
        );

        // Completions list newest-first with title labels
        let comps = build_session_completions(&store, &ws);
        assert_eq!(comps.len(), 3);
        assert!(comps.iter().any(|c| c.title == "Plan mode live checklist"));
    }
}
