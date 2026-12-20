//! Console command registrations (`init`, `dev`, `validate`, `build`, `mcp`, `token:create`, `skills:sync`, `user:create`, `stoke:*`).

use laravel::console::Commands;

use crate::console::{
    BuildCommand, DevCommand, InitCommand, McpCommand, SkillsSyncCommand, TokenCreateCommand,
    UserCreateCommand, ValidateCommand,
};

/// Registers Stoke CLI console commands with the `laravel-rust` command registry.
pub fn register(commands: &mut Commands) {
    commands.add::<InitCommand>();
    commands.add::<DevCommand>();
    commands.add::<ValidateCommand>();
    commands.add::<BuildCommand>();
    commands.add::<McpCommand>();
    commands.add::<TokenCreateCommand>();
    commands.add::<SkillsSyncCommand>();
    commands.add::<UserCreateCommand>();
}
