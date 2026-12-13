//! MCP pure cores: JSON-RPC shaping, tool mapping, plugin message handling,
//! and the native `browsermcp` MCP server (no Node/`npx` child process).

#![forbid(unsafe_code)]

pub mod browsermcp;
pub mod cowork_registry;
pub mod cowork_tools;
pub mod plugin_message;
