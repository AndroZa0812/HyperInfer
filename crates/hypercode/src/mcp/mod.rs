//! MCP (Model Context Protocol) integration for HyperCode.

pub mod bridge;
pub mod call_tool;
pub mod client;
pub mod client_ops;
pub mod command_exec;
pub mod command_parse;
pub mod config;
pub mod config_ops;
pub mod discover;
pub mod jsonrpc;
pub mod load_skill;
pub mod proxy;
pub mod tools;

#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod tests;

pub use client::McpManager;
pub use client_ops::ServerRuntime;
pub use command_exec::*;
pub use command_parse::*;
pub use config::*;
pub use jsonrpc::{http_jsonrpc, stdio_jsonrpc_session};
pub use tools::{format_call_result, parse_tools_result, McpToolInfo};
