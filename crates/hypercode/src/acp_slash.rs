//! ACP slash-command interception and skill expansion.

use crate::agent::Agent;
use crate::commands::{execute_repl_command, parse_repl_command};
use std::path::Path;

/// Outcome of inspecting a prompt that starts with `/` in ACP `session/prompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpSlashAction {
    /// Command executed locally; stream `output` and end turn without calling the LLM.
    Executed {
        output: String,
        config_changed: bool,
    },
    /// Prompt matched a discovered skill; send the expanded prompt to the LLM.
    ExpandedPrompt(String),
    /// Not a handled slash command or skill; pass prompt verbatim to the LLM.
    NotHandled,
}

/// Extract `(cmd_token, rest_args)` from a prompt starting with `/`.
fn split_slash(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim();
    let without_slash = trimmed.strip_prefix('/')?;
    if without_slash.is_empty() {
        return None;
    }
    match without_slash.split_once(char::is_whitespace) {
        Some((cmd, rest)) => Some((cmd, rest.trim())),
        None => Some((without_slash, "")),
    }
}

/// Expand `/<skill-name> [args]` or `/$<skill-name> [args]` into a prompt using
/// `conventions::load_skill` (which enforces path traversal and symlink safety).
pub(crate) fn expand_skill_prompt(cwd: &Path, input: &str) -> Option<String> {
    let (raw_cmd, args) = split_slash(input)?;
    let skill_name = raw_cmd.strip_prefix('$').unwrap_or(raw_cmd);
    if skill_name.is_empty() {
        return None;
    }
    let skill = crate::conventions::load_skill(cwd, skill_name)?;
    let expanded = if args.is_empty() {
        format!(
            "Follow the '{}' skill instructions below:\n\n{}",
            skill.name, skill.body
        )
    } else {
        format!(
            "Follow the '{}' skill instructions below:\n\n{}\n\nUser request:\n{}",
            skill.name, skill.body, args
        )
    };
    Some(expanded)
}

/// Execute supported ACP slash commands locally against `agent`, or expand a
/// matching skill into a prompt for the LLM.
pub(crate) async fn handle_acp_slash_command(
    agent: &mut Agent,
    cwd: &Path,
    input: &str,
) -> AcpSlashAction {
    let Some((raw_cmd, _)) = split_slash(input) else {
        return AcpSlashAction::NotHandled;
    };
    let lower = raw_cmd.to_ascii_lowercase();
    let is_supported_builtin = matches!(
        lower.as_str(),
        "help"
            | "h"
            | "?"
            | "status"
            | "s"
            | "tokens"
            | "t"
            | "compact"
            | "k"
            | "clear"
            | "c"
            | "reset"
            | "r"
            | "mcp"
            | "skills"
            | "model"
            | "m"
            | "mode"
            | "approval"
            | "approve"
            | "a"
    );

    if is_supported_builtin {
        match parse_repl_command(input) {
            Some(Ok(cmd)) => {
                let model_before = agent.model().to_string();
                let mode_before = agent.approval_mode();
                let (output, _) = execute_repl_command(agent, cmd, "acp").await;
                let config_changed =
                    agent.model() != model_before || agent.approval_mode() != mode_before;
                return AcpSlashAction::Executed {
                    output,
                    config_changed,
                };
            }
            Some(Err(err)) => {
                return AcpSlashAction::Executed {
                    output: err,
                    config_changed: false,
                };
            }
            None => {}
        }
    }

    if let Some(expanded) = expand_skill_prompt(cwd, input) {
        return AcpSlashAction::ExpandedPrompt(expanded);
    }

    AcpSlashAction::NotHandled
}
