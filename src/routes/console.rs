//! Console command registrations (`init`, `dev`, `validate`, `build`, `mcp`, `search:reindex`, `maintenance:prune`, `token:create`, `token:revoke`, `skills:sync`, `user:create`, `user:role`, `stoke:*`).

use laravel::console::Commands;

use crate::console::{
    BuildCommand, DevCommand, InitCommand, MaintenancePruneCommand, McpCommand,
    SearchReindexCommand, SkillsSyncCommand, TokenCreateCommand, TokenRevokeCommand,
    UserCreateCommand, UserRoleCommand, ValidateCommand,
};

/// Registers Stoke CLI console commands with the `laravel-rust` command registry.
pub fn register(commands: &mut Commands) {
    commands.add::<InitCommand>();
    commands.add::<DevCommand>();
    commands.add::<ValidateCommand>();
    commands.add::<BuildCommand>();
    commands.add::<McpCommand>();
    commands.add::<SearchReindexCommand>();
    commands.add::<MaintenancePruneCommand>();
    commands.add::<TokenCreateCommand>();
    commands.add::<TokenRevokeCommand>();
    commands.add::<SkillsSyncCommand>();
    commands.add::<UserCreateCommand>();
    commands.add::<UserRoleCommand>();
}
