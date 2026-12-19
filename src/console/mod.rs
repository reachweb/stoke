//! Stoke CLI console commands (`stoke init`, `stoke validate`, `stoke build`, `stoke mcp`, `stoke skills:sync`, `stoke token:create`, `stoke user:create`).

pub mod build;
pub mod init;
pub mod mcp;
pub mod skills;
pub mod token;
pub mod user;
pub mod validate;

pub use build::{BuildCommand, BuildCommandReport, MediaImageRenderer, run_static_build};
pub use init::InitCommand;
pub use mcp::{
    McpCommand, build_mcp_server_for_workspace, build_mcp_server_from_state, init_stderr_tracing,
    is_mcp_stdio_invocation,
};
pub use skills::SkillsSyncCommand;
pub use token::TokenCreateCommand;
pub use user::UserCreateCommand;
pub use validate::{ValidateCommand, ValidateCommandReport, run_workspace_validation};
