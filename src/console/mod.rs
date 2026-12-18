//! Stoke CLI console commands (`stoke validate`, `stoke mcp`, etc.).

pub mod mcp;
pub mod token;
pub mod validate;

pub use mcp::{
    McpCommand, build_mcp_server_for_workspace, build_mcp_server_from_state, init_stderr_tracing,
    is_mcp_stdio_invocation,
};
pub use token::TokenCreateCommand;
pub use validate::{ValidateCommand, ValidateCommandReport, run_workspace_validation};
