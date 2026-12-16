//! Console command registrations (`validate`, `stoke:*`).

use laravel::console::Commands;

use crate::console::ValidateCommand;

/// Registers Stoke CLI console commands with the `laravel-rust` command registry.
pub fn register(commands: &mut Commands) {
    commands.add::<ValidateCommand>();
}
