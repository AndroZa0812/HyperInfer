//! Parsing for the `/mcp` slash command subcommands.

/// Parsed subcommand for the `/mcp` slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpSubcommand {
    /// `/mcp list` — list configured servers
    List,
    /// `/mcp tools [server]` — list tools, optionally filtered by server
    Tools { name: Option<String> },
    /// `/mcp add <name> <transport-json>` — add a new server
    Add {
        name: String,
        transport_json: String,
    },
    /// `/mcp remove <name>` — remove a server
    Remove { name: String },
    /// `/mcp enable <name>` — enable a server
    Enable { name: String },
    /// `/mcp disable <name>` — disable a server
    Disable { name: String },
    /// `/mcp connect <name>` — connect to a server
    Connect { name: String },
    /// `/mcp disconnect <name>` — disconnect from a server
    Disconnect { name: String },
    /// `/mcp reload [name]` — reload tools (all or specific server)
    Reload { name: Option<String> },
    /// `/mcp catalog-mode [on|off]` — toggle catalog mode
    CatalogMode { enabled: Option<bool> },
    /// `/mcp inspect <name>` — show server details
    Inspect { name: String },
}

/// Parse the argument string of a `/mcp` command into a subcommand.
///
/// Returns an error string if the subcommand is unrecognized or malformed.
pub fn parse_mcp_subcommand(args: Option<&str>) -> Result<McpSubcommand, String> {
    let args = args.unwrap_or("").trim();

    if args.is_empty() {
        return Ok(McpSubcommand::List);
    }

    let parts: Vec<&str> = args.split_whitespace().collect();
    let sub = parts[0];

    match sub {
        "list" => Ok(McpSubcommand::List),
        // `status` is an alias: with a server name it inspects that server,
        // without one it lists all servers.
        "status" => match parts.get(1) {
            Some(name) => Ok(McpSubcommand::Inspect {
                name: name.to_string(),
            }),
            None => Ok(McpSubcommand::List),
        },
        "tools" => {
            let name = parts.get(1).map(|s| s.to_string());
            Ok(McpSubcommand::Tools { name })
        }
        "add" => {
            if parts.len() < 3 {
                return Err("Usage: /mcp add <name> <transport-json>".to_string());
            }
            let name = parts[1].to_string();
            let transport_json = parts[2..].join(" ");
            Ok(McpSubcommand::Add {
                name,
                transport_json,
            })
        }
        "remove" => {
            if parts.len() < 2 {
                return Err("Usage: /mcp remove <name>".to_string());
            }
            Ok(McpSubcommand::Remove {
                name: parts[1].to_string(),
            })
        }
        "enable" => {
            if parts.len() < 2 {
                return Err("Usage: /mcp enable <name>".to_string());
            }
            Ok(McpSubcommand::Enable {
                name: parts[1].to_string(),
            })
        }
        "disable" => {
            if parts.len() < 2 {
                return Err("Usage: /mcp disable <name>".to_string());
            }
            Ok(McpSubcommand::Disable {
                name: parts[1].to_string(),
            })
        }
        "connect" | "load" => {
            if parts.len() < 2 {
                return Err(format!("Usage: /mcp {} <name>", sub));
            }
            Ok(McpSubcommand::Connect {
                name: parts[1].to_string(),
            })
        }
        "disconnect" | "unload" => {
            if parts.len() < 2 {
                return Err(format!("Usage: /mcp {} <name>", sub));
            }
            Ok(McpSubcommand::Disconnect {
                name: parts[1].to_string(),
            })
        }
        "reload" => {
            let name = parts.get(1).map(|s| s.to_string());
            Ok(McpSubcommand::Reload { name })
        }
        "catalog-mode" => {
            let enabled = match parts.get(1) {
                Some(&"on") => Some(true),
                Some(&"off") => Some(false),
                Some(other) => {
                    return Err(format!(
                        "Invalid catalog-mode value '{}', use 'on' or 'off'",
                        other
                    ))
                }
                None => None,
            };
            Ok(McpSubcommand::CatalogMode { enabled })
        }
        "inspect" => {
            if parts.len() < 2 {
                return Err("Usage: /mcp inspect <name>".to_string());
            }
            Ok(McpSubcommand::Inspect {
                name: parts[1].to_string(),
            })
        }
        other => Err(format!("Unknown /mcp subcommand: '{}'", other)),
    }
}
