//! Stoke CLI console commands (`stoke init`, `stoke validate`, `stoke mcp`, `stoke skills:sync`, `stoke token:create`).

pub mod init;
pub mod mcp;
pub mod skills;
pub mod token;
pub mod user;
pub mod validate;

pub use init::InitCommand;
pub use mcp::{
    McpCommand, build_mcp_server_for_workspace, build_mcp_server_from_state, init_stderr_tracing,
    is_mcp_stdio_invocation,
};
pub use skills::SkillsSyncCommand;
pub use token::TokenCreateCommand;
pub use user::UserCreateCommand;
pub use validate::{ValidateCommand, ValidateCommandReport, run_workspace_validation};
