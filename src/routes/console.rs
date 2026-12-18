//! Console command registrations (`validate`, `mcp`, `stoke:*`).

use laravel::console::Commands;

use crate::console::{McpCommand, TokenCreateCommand, ValidateCommand};

/// Registers Stoke CLI console commands with the `laravel-rust` command registry.
pub fn register(commands: &mut Commands) {
    commands.add::<ValidateCommand>();
    commands.add::<McpCommand>();
    commands.add::<TokenCreateCommand>();
}
