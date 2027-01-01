//! Console command registrations (`new`, `init`, `dev`, `validate`, `build`, `upgrade`, `mcp`, `forms:list`, `forms:export`, `forms:prune`, `git:status`, `git:sync`, `git:push`, `ai:status`, `ai:translate`, `ai:alt-text`, `ai:seo-fill`, `search:reindex`, `maintenance:prune`, `token:create`, `token:revoke`, `skills:sync`, `user:create`, `user:role`, `stoke:*`).

use laravel::console::Commands;

use crate::console::{
    AiAltTextCommand, AiSeoFillCommand, AiStatusCommand, AiTranslateCommand, AssetsSyncCommand,
    BuildCommand, DevCommand, FormsExportCommand, FormsListCommand, FormsPruneCommand,
    GitPushCommand, GitStatusCommand, GitSyncCommand, HelpCommand, InitCommand, ListCommand,
    MaintenancePruneCommand, McpCommand, NewCommand, SearchReindexCommand, ServeCommand,
    SkillsSyncCommand, TokenCreateCommand, TokenRevokeCommand, UpgradeCommand, UserCreateCommand,
    UserRoleCommand, ValidateCommand, VersionCommand,
};

/// Registers Stoke CLI console commands with the `laravel-rust` command registry.
pub fn register(commands: &mut Commands) {
    commands.add::<HelpCommand>();
    commands.add::<ListCommand>();
    commands.add::<NewCommand>();
    commands.add::<InitCommand>();
    commands.add::<ServeCommand>();
    commands.add::<DevCommand>();
    commands.add::<ValidateCommand>();
    commands.add::<VersionCommand>();
    commands.add::<BuildCommand>();
    commands.add::<AssetsSyncCommand>();
    commands.add::<UpgradeCommand>();
    commands.add::<McpCommand>();
    commands.add::<FormsListCommand>();
    commands.add::<FormsExportCommand>();
    commands.add::<FormsPruneCommand>();
    commands.add::<GitStatusCommand>();
    commands.add::<GitSyncCommand>();
    commands.add::<GitPushCommand>();
    commands.add::<AiStatusCommand>();
    commands.add::<AiTranslateCommand>();
    commands.add::<AiAltTextCommand>();
    commands.add::<AiSeoFillCommand>();
    commands.add::<SearchReindexCommand>();
    commands.add::<MaintenancePruneCommand>();
    commands.add::<TokenCreateCommand>();
    commands.add::<TokenRevokeCommand>();
    commands.add::<SkillsSyncCommand>();
    commands.add::<UserCreateCommand>();
    commands.add::<UserRoleCommand>();
}
