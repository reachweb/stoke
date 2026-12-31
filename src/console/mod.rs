//! Stoke CLI console commands (`stoke new`, `stoke init`, `stoke dev`, `stoke validate`, `stoke build`, `stoke upgrade`, `stoke mcp`, `stoke ai:status`, `stoke ai:translate`, `stoke ai:alt-text`, `stoke ai:seo-fill`, `stoke skills:sync`, `stoke search:reindex`, `stoke maintenance:prune`, `stoke token:create`, `stoke token:revoke`, `stoke user:create`, `stoke user:role`).

pub mod ai_alt_text;
pub mod ai_seo_fill;
pub mod ai_status;
pub mod ai_translate;
pub mod assets;
pub mod build;
pub mod dev;
pub mod forms;
pub mod git;
pub mod git_cred;
pub mod init;
pub mod mcp;
pub mod new;
pub mod prune;
pub mod reindex;
pub mod serve;
pub mod skills;
pub mod token;
pub mod token_revoke;
pub mod update_check;
pub mod upgrade;
pub mod user;
pub mod user_role;
pub mod validate;
pub(crate) mod workspace_db;

pub use ai_alt_text::{AiAltTextCliItem, AiAltTextCliReport, AiAltTextCommand};
pub use ai_seo_fill::{AiSeoFillCliItem, AiSeoFillCliReport, AiSeoFillCommand};
pub use ai_status::AiStatusCommand;
pub use ai_translate::{AiTranslateCliItem, AiTranslateCliReport, AiTranslateCommand};
pub use assets::{AssetsSyncCliReport, AssetsSyncCommand, run_assets_sync_at};
pub use build::{BuildCommand, BuildCommandReport, MediaImageRenderer, run_static_build};
pub use dev::{DevCommand, FrontendPm, FrontendRunner, has_package_dev_script, resolve_frontend_runner};
pub use forms::{FormExportFormat, FormListCliRow, FormsExportCommand, FormsListCommand, FormsPruneCommand};
pub use git::{
    GitPushCommand, GitStatusCliReport, GitStatusCommand, GitSyncCliReport, GitSyncCommand,
};
pub use git_cred::{GIT_CRED_SUBCOMMAND, is_git_cred_invocation};
pub use init::InitCommand;
pub use mcp::{
    McpCommand, build_mcp_server_for_workspace, build_mcp_server_for_workspace_with_options,
    build_mcp_server_from_state, build_mcp_server_from_state_with_options, init_stderr_tracing,
    is_mcp_stdio_invocation,
};
pub use new::NewCommand;
pub use prune::{
    MaintenancePruneCommand, MaintenancePruneReport, PruneRetentionConfig, PruneTableSummary,
};
pub use reindex::{SearchReindexCommand, SearchReindexReport, SemanticReindexSummary};
pub use serve::ServeCommand;
pub use skills::SkillsSyncCommand;
pub use token::TokenCreateCommand;
pub use token_revoke::TokenRevokeCommand;
pub use update_check::{
    NO_UPDATE_NOTIFIER_ENV, UpdateCheckGuard, UpdateCheckMode, UpdateNoticeContext,
};
pub use upgrade::{UpgradeCommand, UpgradeReport};
pub use user::UserCreateCommand;
pub use user_role::UserRoleCommand;
pub use validate::{ValidateCommand, ValidateCommandReport, run_workspace_validation};

use std::io::IsTerminal as _;

use laravel::console::{Console, clap};

/// Canonical CLI version banner displayed by `stoke --version`, `stoke -V`, `stoke help`, and `stoke list`.
pub const STOKE_VERSION_BANNER: &str = concat!("Stoke ", env!("CARGO_PKG_VERSION"));

/// Renders a clap `StyledStr` preserving ANSI color only on interactive TTYs without `NO_COLOR`.
fn format_help_text(help: &clap::builder::StyledStr) -> String {
    let rendered = if std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        help.ansi().to_string()
    } else {
        help.to_string()
    };
    rendered.trim_end_matches('\n').to_owned()
}

fn branded_commands_definition() -> clap::Command {
    laravel::console::commands()
        .display_name("Stoke")
        .version(env!("CARGO_PKG_VERSION"))
}

/// Replaces `laravel-rust`'s built-in `list` command so the top banner displays `Stoke <version>`.
#[derive(Debug, Clone, clap::Parser)]
#[command(name = "list", about = "List the available commands")]
pub struct ListCommand;

#[laravel::console::command]
impl ListCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut definition = branded_commands_definition();
        console.line(format_help_text(&definition.render_help()));
        Ok(0)
    }
}

/// Replaces `laravel-rust`'s built-in `help` command so the top banner displays `Stoke <version>`.
#[derive(Debug, Clone, clap::Parser)]
#[command(name = "help", about = "Display help for a command")]
pub struct HelpCommand {
    /// The command to describe; omit it to list all commands.
    pub command: Option<String>,
}

#[laravel::console::command]
impl HelpCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut definition = branded_commands_definition();
        let Some(name) = self.command else {
            console.line(format_help_text(&definition.render_help()));
            return Ok(0);
        };

        if let Some(command) = definition.find_subcommand_mut(&name) {
            console.line(format_help_text(&command.render_long_help()));
            Ok(0)
        } else {
            console.error(format!("unknown command `{name}`"));
            Ok(2)
        }
    }
}

/// Returns `true` for safe no-value global CLI flags (`-q`, `--quiet`, `-n`, `--no-interaction`,
/// `--verbose`, and short `-v`/`-q`/`-n` clusters) that may precede a subcommand without taking
/// a positional value argument.
fn is_safe_no_value_global_flag(arg: &str) -> bool {
    matches!(arg, "-q" | "--quiet" | "-n" | "--no-interaction" | "--verbose")
        || arg.strip_prefix('-').is_some_and(|flags| {
            !flags.is_empty() && flags.chars().all(|c| matches!(c, 'v' | 'q' | 'n'))
        })
}

/// Returns `true` when CLI arguments ask for top-level `stoke --version` / `stoke -V`
/// (ignoring leading global verbosity/interaction flags, stopping at `--` or any subcommand).
#[must_use]
pub fn is_top_level_version_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            return false;
        }
        if matches!(arg, "-V" | "--version") {
            return true;
        }
        if is_safe_no_value_global_flag(arg) {
            continue;
        }
        return false;
    }
    false
}

/// Returns `true` when CLI arguments are a bare `stoke` invocation (no subcommand, only safe
/// no-value global flags) or explicitly ask for top-level `stoke --help` / `stoke -h` before
/// any subcommand or `--`.
///
/// Handled directly in `src/main.rs` so running bare `stoke` outside a configured site (where
/// no `.env` exists and `APP_ENV` defaults to `production`) prints the branded `Stoke <version>`
/// command list instead of falling into `laravel-rust`'s `default_to_serve` boot path, and
/// `stoke --help` displays the Stoke banner rather than `Laravel for Rust`.
#[must_use]
pub fn is_top_level_help_or_bare_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            return false;
        }
        if matches!(arg, "-h" | "--help") {
            return true;
        }
        if is_safe_no_value_global_flag(arg) {
            continue;
        }
        return false;
    }
    true
}

/// Renders the branded top-level `Stoke <version>` command list without loading `.env`,
/// `config/stoke.yaml`, or `StokeCoreProvider` (so it always succeeds in any directory).
///
/// # Errors
///
/// Returns an error if the lightweight Tokio runtime or command registry cannot be initialized.
pub fn render_top_level_help(program: Option<&std::ffi::OsStr>) -> Result<String, String> {
    let bin_name = program
        .and_then(|p| std::path::Path::new(p).file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("stoke")
        .to_owned();

    let app = laravel::Application::configure()
        .replace_env(laravel::config::Env::from_iter([("APP_ENV", "local")]))
        .with_commands(|commands, _| {
            crate::routes::console::register(commands);
        })
        .try_create()
        .map_err(|err| err.to_string())?;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to start help runtime: {err}"))?;

    Ok(rt.block_on(app.scope(async || {
        let mut definition = branded_commands_definition().bin_name(bin_name);
        format_help_text(&definition.render_help())
    })))
}

/// Computes a deterministic 16-hex-character isolation lock identifier for a filesystem target
/// path, resolving relative paths against the current working directory, lexically collapsing `.`
/// and `..` components, stripping trailing slashes, and canonicalizing the longest existing
/// ancestor so aliases like `dist`, `./dist/`, `foo/../dist`, and `/private/tmp/...` vs `/tmp/...`
/// always share the exact same isolation lock key.
#[must_use]
pub(crate) fn normalized_lock_id(path: &std::path::Path) -> String {
    use std::path::{Component, PathBuf};

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    // Lexically normalize `.` and `..` before walking existing ancestors so non-existent
    // intermediate segments like `a/b/../dist` resolve cleanly without stopping `file_name()`.
    let mut cleaned = PathBuf::new();
    for comp in absolute.components() {
        match comp {
            Component::Prefix(prefix) => cleaned.push(prefix.as_os_str()),
            Component::RootDir => cleaned.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(cleaned.components().next_back(), Some(Component::Normal(_))) {
                    cleaned.pop();
                }
            }
            Component::Normal(seg) => cleaned.push(seg),
        }
    }

    // Walk up until we find an existing ancestor that can be canonicalized, keeping trailing
    // non-existent components normalized cleanly.
    let mut existing = cleaned;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(std::ffi::OsStr::to_os_string) else {
            break;
        };
        let Some(parent) = existing.parent().map(std::path::Path::to_path_buf) else {
            break;
        };
        if parent.as_os_str().is_empty() {
            tail.push(name);
            existing = PathBuf::from(".");
            break;
        }
        tail.push(name);
        existing = parent;
    }

    let base = std::fs::canonicalize(&existing).unwrap_or(existing);
    let mut normalized = PathBuf::new();
    for comp in base.components() {
        if !matches!(comp, Component::CurDir) {
            normalized.push(comp.as_os_str());
        }
    }
    for segment in tail.into_iter().rev() {
        if segment != "." {
            normalized.push(segment);
        }
    }

    let digest = blake3::hash(normalized.to_string_lossy().as_bytes()).to_hex();
    digest[..16].to_owned()
}

/// Loads a standalone [`crate::state::AppState`] for an explicit CLI `--path <DIR>` workspace
/// override, validating directory existence and reading `<DIR>/.env` + `<DIR>/config/stoke.yaml`
/// with process env overrides and workspace signing key resolution (matching `mcp.rs` & `reindex.rs`).
pub(crate) fn load_cli_workspace_state(
    dir: &std::path::Path,
) -> Result<crate::state::AppState, String> {
    if !dir.is_dir() {
        return Err(format!(
            "workspace directory '{}' does not exist or is not a directory",
            dir.display()
        ));
    }
    let dotenv = workspace_db::parse_dotenv_file(&dir.join(".env"));
    let config_path = dir.join("config/stoke.yaml");
    let config = stoke_core::config::StokeConfig::load_from_file_or_default_with_env(
        &config_path,
        |key| std::env::var(key).ok().or_else(|| dotenv.get(key).cloned()),
    )
    .map_err(|err| format!("invalid Stoke config: {err}"))?;
    let signing_key = workspace_db::resolve_workspace_signing_key(&dotenv);
    let asset_url = workspace_db::resolve_workspace_asset_url(&dotenv);
    let state = crate::state::AppState::try_from_config_with_options(
        dir,
        config,
        signing_key,
        crate::state::AppStateOptions::default().with_asset_url(asset_url),
    )?;
    let dotenv_for_reload = std::sync::Arc::new(dotenv);
    state
        .content_store
        .set_config_env_lookup(std::sync::Arc::new(move |key| {
            std::env::var(key)
                .ok()
                .or_else(|| dotenv_for_reload.get(key).cloned())
        }));
    Ok(state)
}

/// Returns `true` when CLI arguments explicitly invoke help/version output or an offline Stoke
/// command that does not serve HTTP requests (`init`, `validate`, `build`, `mcp`, `skills:sync`,
/// `key:generate`, `lang:publish`, `route:list`, `help`, `list`).
///
/// Used by `StokeCoreProvider::boot` so release binaries (`APP_ENV=production` by default when no
/// `.env` exists yet) can run `stoke --help`, `stoke init`, `stoke key:generate`,
/// `stoke lang:publish`, `stoke route:list`, `stoke validate`, `stoke build --static`,
/// `stoke mcp`, and `stoke skills:sync` cleanly before an `APP_KEY` is configured, while
/// `stoke serve`, `stoke reverb:start`, `stoke queue:work`, and test/HTTP runtimes remain strictly
/// fail-closed.
#[must_use]
pub fn is_keyless_cli_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut first_command: Option<String> = None;
    let mut saw_unknown_leading_flag = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            break;
        }
        // Help / version flags anywhere before `--` exit before serving HTTP traffic.
        if matches!(arg, "-h" | "--help" | "-V" | "--version") {
            return true;
        }
        if first_command.is_none() && !saw_unknown_leading_flag {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                // Unknown leading flags may consume a following argument (e.g.
                // `--config route:list serve`), so fail closed on subcommand detection.
                saw_unknown_leading_flag = true;
                continue;
            }
            first_command = Some(arg.to_owned());
        }
    }

    matches!(
        first_command.as_deref(),
        Some(
            "help"
                | "list"
                | "new"
                | "stoke:new"
                | "init"
                | "stoke:init"
                | "dev"
                | "stoke:dev"
                | "validate"
                | "stoke:validate"
                | "build"
                | "stoke:build"
                | "assets:sync"
                | "stoke:assets:sync"
                | "mcp"
                | "stoke:mcp"
                | "skills:sync"
                | "stoke:skills:sync"
                | "upgrade"
                | "stoke:upgrade"
                | "key:generate"
                | "lang:publish"
                | "route:list"
        )
    )
}

/// Returns `true` when CLI arguments invoke a Stoke command that accepts a `--path` / `--root`
/// workspace override AND explicitly supply that flag before `--`, so preflight/boot checks on
/// `cwd/config/stoke.yaml` (and CWD `APP_KEY`) do not block targeting another healthy workspace.
#[must_use]
pub fn has_explicit_workspace_path_arg<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut first_command: Option<String> = None;
    let mut saw_unknown_leading_flag = false;
    let mut has_path_flag = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            continue;
        };
        if arg == "--" {
            break;
        }
        if first_command.is_none() && !saw_unknown_leading_flag {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                saw_unknown_leading_flag = true;
                continue;
            }
            first_command = Some(arg.to_owned());
            continue;
        }
        if matches!(arg, "--path" | "--root")
            || arg.starts_with("--path=")
            || arg.starts_with("--root=")
        {
            has_path_flag = true;
        }
    }

    has_path_flag
        && matches!(
            first_command.as_deref(),
            Some(
                "init"
                    | "stoke:init"
                    | "dev"
                    | "stoke:dev"
                    | "validate"
                    | "stoke:validate"
                    | "build"
                    | "stoke:build"
                    | "assets:sync"
                    | "stoke:assets:sync"
                    | "mcp"
                    | "stoke:mcp"
                    | "forms:list"
                    | "stoke:forms:list"
                    | "forms:export"
                    | "stoke:forms:export"
                    | "forms:prune"
                    | "stoke:forms:prune"
                    | "upgrade"
                    | "stoke:upgrade"
                    | "skills:sync"
                    | "stoke:skills:sync"
                    | "git:status"
                    | "stoke:git:status"
                    | "git:sync"
                    | "stoke:git:sync"
                    | "git:push"
                    | "stoke:git:push"
                    | "search:reindex"
                    | "stoke:search:reindex"
                    | "ai:status"
                    | "stoke:ai:status"
                    | "ai:translate"
                    | "stoke:ai:translate"
                    | "ai:alt-text"
                    | "stoke:ai:alt-text"
                    | "ai:seo-fill"
                    | "stoke:ai:seo-fill"
            )
        )
}

/// Returns `true` when CLI arguments invoke a command that must tolerate a missing, malformed, or
/// version-incompatible `cwd/config/stoke.yaml` at process bootstrap (`help`, `list`, `init`,
/// `validate`, `build`, `mcp`, `upgrade`, `skills:sync`, `key:generate`, or `--help`/`--version`),
/// deferring any target workspace config diagnostics to the command handler itself so
/// `--binary-only`, `--path <OTHER_DIR>`, `--json`, and `stoke mcp` stdout purity never break.
#[must_use]
pub fn is_config_tolerant_cli_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut first_command: Option<String> = None;
    let mut saw_unknown_leading_flag = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            break;
        }
        if matches!(arg, "-h" | "--help" | "-V" | "--version") {
            return true;
        }
        if first_command.is_none() && !saw_unknown_leading_flag {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                saw_unknown_leading_flag = true;
                continue;
            }
            first_command = Some(arg.to_owned());
        }
    }

    matches!(
        first_command.as_deref(),
        Some(
            "help"
                | "list"
                | "new"
                | "stoke:new"
                | "init"
                | "stoke:init"
                | "validate"
                | "stoke:validate"
                | "build"
                | "stoke:build"
                | "assets:sync"
                | "stoke:assets:sync"
                | "mcp"
                | "stoke:mcp"
                | "upgrade"
                | "stoke:upgrade"
                | "skills:sync"
                | "stoke:skills:sync"
                | "key:generate"
        )
    )
}

/// Returns `true` when CLI arguments explicitly invoke a read-only diagnostic command
/// (`ai:status`) that does not serve HTTP traffic or sign media URLs, so it can inspect
/// configuration/status cleanly even when `APP_KEY` is not yet configured (while still
/// keeping production `CACHE_STORE` / database configuration intact for live diagnostics).
#[must_use]
pub fn is_readonly_diagnostic_cli_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            return false;
        }
        if arg.starts_with('-') {
            if is_safe_no_value_global_flag(arg) {
                continue;
            }
            return false;
        }
        return matches!(
            arg,
            "ai:status" | "stoke:ai:status" | "git:status" | "stoke:git:status"
        );
    }
    false
}

/// Returns `true` when CLI arguments invoke a mutating `stoke upgrade` (not `--dry-run`,
/// `--check`, `--binary-only`, or help/version output).
#[must_use]
pub fn is_mutating_upgrade_cli_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut subcommand: Option<String> = None;
    let mut non_mutating_flag = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            break;
        }
        if matches!(arg, "-h" | "--help" | "-V")
            || (arg == "--version" && subcommand.is_none())
        {
            return false;
        }
        if subcommand.is_none() {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                return false;
            }
            subcommand = Some(arg.to_owned());
            continue;
        }
        if matches!(arg, "--dry-run" | "--check" | "--binary-only") {
            non_mutating_flag = true;
        }
    }

    matches!(subcommand.as_deref(), Some("upgrade" | "stoke:upgrade")) && !non_mutating_flag
}

/// Returns `true` when CLI arguments invoke a JSON-emitting Stoke console command with `--json`
/// enabled (before `--` and without `-h`/`--help`/`-V` or global `--version`).
///
/// Used in `src/main.rs` before `laravel::Application::run()` so a `stderr`-only `tracing`
/// subscriber is installed ahead of `Application::init_logging()`, ensuring `LOG_CHANNEL=stdout`
/// cannot corrupt machine-readable JSON output on `stdout`.
#[must_use]
pub fn is_json_output_cli_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut subcommand: Option<String> = None;
    let mut has_json = false;
    let mut has_output = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return false;
        };
        if arg == "--" {
            break;
        }
        // Only treat `--version` as a global version-exit flag before a subcommand; subcommands
        // such as `stoke upgrade --version v0.4.0 --json` accept `--version` as a value option.
        if matches!(arg, "-h" | "--help" | "-V")
            || (arg == "--version" && subcommand.is_none())
        {
            return false;
        }
        if subcommand.is_none() {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                return false;
            }
            subcommand = Some(arg.to_owned());
            continue;
        }
        if arg == "--json" {
            has_json = true;
        }
        if matches!(arg, "-o" | "--output") || arg.starts_with("--output=") || arg.starts_with("-o=") {
            has_output = true;
        }
    }

    if matches!(subcommand.as_deref(), Some("forms:export" | "stoke:forms:export")) && !has_output {
        return true;
    }

    has_json
        && matches!(
            subcommand.as_deref(),
            Some(
                "ai:alt-text"
                    | "stoke:ai:alt-text"
                    | "ai:seo-fill"
                    | "stoke:ai:seo-fill"
                    | "ai:status"
                    | "stoke:ai:status"
                    | "ai:translate"
                    | "stoke:ai:translate"
                    | "build"
                    | "stoke:build"
                    | "assets:sync"
                    | "stoke:assets:sync"
                    | "forms:list"
                    | "stoke:forms:list"
                    | "forms:prune"
                    | "stoke:forms:prune"
                    | "git:push"
                    | "stoke:git:push"
                    | "git:status"
                    | "stoke:git:status"
                    | "git:sync"
                    | "stoke:git:sync"
                    | "maintenance:prune"
                    | "stoke:maintenance:prune"
                    | "search:reindex"
                    | "stoke:search:reindex"
                    | "token:create"
                    | "stoke:token:create"
                    | "token:revoke"
                    | "stoke:token:revoke"
                    | "upgrade"
                    | "stoke:upgrade"
                    | "user:create"
                    | "stoke:user:create"
                    | "user:role"
                    | "stoke:user:role"
                    | "validate"
                    | "stoke:validate"
                    | "route:list"
            )
        )
}

/// Returns `true` when CLI arguments explicitly invoke `stoke serve` (excluding `--help`/`-V`).
///
/// Used by `StokeCoreProvider::boot` to start the live `ContentWatcher` and `TemplateWatcher`
/// only for long-running web server processes (never during tests or short-lived CLI commands).
#[must_use]
pub fn is_serve_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut first_subcommand: Option<String> = None;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            continue;
        };
        if arg == "--" {
            break;
        }
        if matches!(arg, "-h" | "--help" | "-V" | "--version") {
            return false;
        }
        if first_subcommand.is_none() && !arg.starts_with('-') {
            first_subcommand = Some(arg.to_owned());
        }
    }

    matches!(first_subcommand.as_deref(), Some("serve"))
}

#[cfg(test)]
mod tests {
    use super::{
        is_config_tolerant_cli_invocation, is_json_output_cli_invocation,
        is_keyless_cli_invocation, is_readonly_diagnostic_cli_invocation, is_serve_invocation,
        is_top_level_help_or_bare_invocation, is_top_level_version_invocation,
    };

    #[test]
    fn top_level_version_invocation_matches_root_version_flags_only() {
        assert!(is_top_level_version_invocation(["stoke", "--version"]));
        assert!(is_top_level_version_invocation(["stoke", "-V"]));
        assert!(is_top_level_version_invocation(["stoke", "-q", "--version"]));
        assert!(is_top_level_version_invocation(["stoke", "-vv", "-V"]));

        assert!(!is_top_level_version_invocation(["stoke"]));
        assert!(!is_top_level_version_invocation(["stoke", "serve"]));
        assert!(!is_top_level_version_invocation(["stoke", "mcp", "--version"]));
        assert!(!is_top_level_version_invocation(["stoke", "--", "--version"]));
    }

    #[test]
    fn top_level_help_or_bare_invocation_matches_bare_and_root_help_only() {
        assert!(is_top_level_help_or_bare_invocation(["stoke"]));
        assert!(is_top_level_help_or_bare_invocation(["stoke", "-h"]));
        assert!(is_top_level_help_or_bare_invocation(["stoke", "--help"]));
        assert!(is_top_level_help_or_bare_invocation(["stoke", "-q"]));
        assert!(is_top_level_help_or_bare_invocation(["stoke", "-vv", "-n", "--help"]));
        assert!(is_top_level_help_or_bare_invocation(["stoke", "-h", "-V"]));

        assert!(!is_top_level_help_or_bare_invocation(["stoke", "-V"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "--version"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "serve"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "serve", "--help"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "init", "-h"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "list"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "help", "serve"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "--port", "8000"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "--"]));
        assert!(!is_top_level_help_or_bare_invocation(["stoke", "--", "--help"]));
    }

    #[test]
    fn keyless_cli_detection_allows_offline_commands_and_fails_closed_for_runtime_servers() {
        assert!(is_keyless_cli_invocation(["stoke", "--help"]));
        assert!(is_keyless_cli_invocation(["stoke", "-V"]));
        assert!(is_keyless_cli_invocation(["stoke", "serve", "--help"]));
        assert!(is_keyless_cli_invocation(["stoke", "new", "my-site"]));
        assert!(is_keyless_cli_invocation(["stoke", "stoke:new", "my-site"]));
        assert!(is_keyless_cli_invocation(["stoke", "init", "--preset", "editorial"]));
        assert!(is_keyless_cli_invocation(["stoke", "dev", "--port", "8000"]));
        assert!(is_keyless_cli_invocation(["stoke", "validate", "--strict"]));
        assert!(is_keyless_cli_invocation(["stoke", "build", "--static", "--out", "dist"]));
        assert!(is_keyless_cli_invocation(["stoke", "mcp", "--draft-only"]));
        assert!(is_keyless_cli_invocation(["stoke", "skills:sync", "--check"]));
        assert!(is_keyless_cli_invocation(["stoke", "upgrade", "--dry-run"]));
        assert!(is_keyless_cli_invocation(["stoke", "stoke:upgrade", "--site-only"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "new", "my-site"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "stoke:new"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "upgrade", "--binary-only"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "validate", "--json"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "build", "--static", "--out", "dist"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "mcp"]));
        assert!(is_config_tolerant_cli_invocation(["stoke", "-q", "stoke:upgrade"]));
        assert!(!is_config_tolerant_cli_invocation(["stoke", "serve"]));
        assert!(!is_config_tolerant_cli_invocation(["stoke", "migrate", "--force"]));
        assert!(!is_config_tolerant_cli_invocation(["stoke", "queue:work"]));
        assert!(is_keyless_cli_invocation(["stoke", "key:generate"]));
        assert!(is_keyless_cli_invocation(["stoke", "lang:publish", "es"]));
        assert!(is_keyless_cli_invocation(["stoke", "route:list"]));

        // Runtime servers and bare invocations (including integration test binaries) must stay fail-closed.
        assert!(!is_keyless_cli_invocation(["stoke"]));
        assert!(!is_keyless_cli_invocation(["stoke", "serve"]));
        assert!(!is_keyless_cli_invocation(["stoke", "serve", "--port", "8000"]));
        assert!(!is_keyless_cli_invocation(["stoke", "reverb:start"]));
        assert!(!is_keyless_cli_invocation(["stoke", "queue:work"]));
        assert!(!is_keyless_cli_invocation(["stoke", "token:create", "--name", "ci"]));
        assert!(!is_keyless_cli_invocation(["stoke", "user:create", "--name", "Admin"]));
        // Leading flags with values matching keyless command names must fail closed.
        assert!(!is_keyless_cli_invocation(["stoke", "--config", "route:list", "serve"]));
        assert!(!is_keyless_cli_invocation(["stoke", "--env", "init", "serve"]));

        // Leading safe no-value global flags (-q, --quiet, -n, --no-interaction, -v clusters, --verbose)
        // are skipped cleanly while unknown flags still fail closed.
        assert!(is_keyless_cli_invocation(["stoke", "-q", "validate", "--strict"]));
        assert!(is_keyless_cli_invocation(["stoke", "--quiet", "init"]));
        assert!(is_keyless_cli_invocation(["stoke", "-vv", "-n", "mcp", "--draft-only"]));
        assert!(is_keyless_cli_invocation(["stoke", "--no-interaction", "--verbose", "build"]));
        assert!(!is_keyless_cli_invocation(["stoke", "-q", "serve"]));
        assert!(!is_keyless_cli_invocation(["stoke", "--unknown-flag", "init"]));
        assert!(!is_keyless_cli_invocation(["stoke", "--", "init"]));

        // Read-only diagnostic CLI commands (e.g. `ai:status`) work without APP_KEY while
        // keeping `CACHE_STORE` intact for live database/Redis diagnostics.
        assert!(is_readonly_diagnostic_cli_invocation(["stoke", "ai:status"]));
        assert!(is_readonly_diagnostic_cli_invocation(["stoke", "git:status"]));
        assert!(is_readonly_diagnostic_cli_invocation([
            "stoke",
            "stoke:git:status",
            "--json"
        ]));
        assert!(is_readonly_diagnostic_cli_invocation(["stoke", "ai:status", "--json"]));
        assert!(is_readonly_diagnostic_cli_invocation(["stoke", "stoke:ai:status"]));
        assert!(is_readonly_diagnostic_cli_invocation(["stoke", "-q", "ai:status", "--json"]));
        assert!(is_readonly_diagnostic_cli_invocation([
            "stoke",
            "-vv",
            "--no-interaction",
            "stoke:ai:status"
        ]));
        assert!(is_readonly_diagnostic_cli_invocation([
            "stoke",
            "--quiet",
            "--verbose",
            "ai:status"
        ]));
        assert!(!is_readonly_diagnostic_cli_invocation(["stoke", "serve"]));
        assert!(!is_readonly_diagnostic_cli_invocation(["stoke", "-q", "serve"]));
        assert!(!is_readonly_diagnostic_cli_invocation(["stoke", "--config", "ai:status", "serve"]));
        assert!(!is_readonly_diagnostic_cli_invocation(["stoke", "--", "ai:status"]));
    }

    #[test]
    fn load_cli_workspace_state_reads_target_dotenv_overrides() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("config")).expect("create config dir");
        std::fs::write(
            dir.path().join("config/stoke.yaml"),
            "brand:\n  name: YAML Brand\nsites:\n  - handle: en\n    name: English\n    locale: en\n    url_prefix: /\n    url: https://example.test\n    default: true\n",
        )
        .expect("write stoke.yaml");
        std::fs::write(
            dir.path().join(".env"),
            "STOKE_BRAND_NAME=\"Dotenv Workspace Brand\"\nSTOKE_MEDIA_SIGNING_KEY=custom-workspace-signing-key\n",
        )
        .expect("write .env");

        let state = super::load_cli_workspace_state(dir.path()).expect("load cli workspace state");
        assert_eq!(state.config.brand.name, "Dotenv Workspace Brand");
    }

    #[test]
    fn json_output_cli_invocation_routes_json_commands_to_stderr_tracing_only() {
        assert!(is_json_output_cli_invocation(["stoke", "ai:status", "--json"]));
        assert!(is_json_output_cli_invocation(["stoke", "git:status", "--json"]));
        assert!(is_json_output_cli_invocation(["stoke", "git:sync", "--json"]));
        assert!(is_json_output_cli_invocation(["stoke", "git:push", "--json"]));
        assert!(is_json_output_cli_invocation(["stoke", "-q", "stoke:ai:status", "--json"]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "ai:translate",
            "articles",
            "--to",
            "fr",
            "--missing",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "ai:alt-text",
            "--missing",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "ai:seo-fill",
            "--dry-run",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "validate",
            "--strict",
            "--json",
            "--path",
            "/tmp/site"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "maintenance:prune",
            "--dry-run",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "upgrade",
            "--site-only",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "stoke:upgrade",
            "--check",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "upgrade",
            "--version",
            "v0.4.0",
            "--json"
        ]));
        assert!(is_json_output_cli_invocation([
            "stoke",
            "upgrade",
            "--binary-only",
            "--version",
            "v0.4.0",
            "--json"
        ]));

        assert!(!is_json_output_cli_invocation(["stoke", "--version", "--json"]));
        assert!(!is_json_output_cli_invocation(["stoke", "-V", "--json"]));
        assert!(!is_json_output_cli_invocation(["stoke", "ai:status"]));
        assert!(!is_json_output_cli_invocation(["stoke", "ai:status", "--json", "--help"]));
        assert!(!is_json_output_cli_invocation(["stoke", "ai:status", "--", "--json"]));
        assert!(!is_json_output_cli_invocation(["stoke", "serve", "--json"]));
        assert!(!is_json_output_cli_invocation([
            "stoke",
            "--config",
            "ai:status",
            "--json",
            "serve"
        ]));

        assert!(super::is_mutating_upgrade_cli_invocation([
            "stoke", "upgrade"
        ]));
        assert!(super::is_mutating_upgrade_cli_invocation([
            "stoke",
            "upgrade",
            "--site-only",
            "--version",
            "v0.4.0"
        ]));
        assert!(!super::is_mutating_upgrade_cli_invocation([
            "stoke",
            "upgrade",
            "--dry-run"
        ]));
        assert!(!super::is_mutating_upgrade_cli_invocation([
            "stoke",
            "upgrade",
            "--check"
        ]));
        assert!(!super::is_mutating_upgrade_cli_invocation([
            "stoke",
            "upgrade",
            "--binary-only"
        ]));
        assert!(!super::is_mutating_upgrade_cli_invocation([
            "stoke",
            "upgrade",
            "--help"
        ]));
    }

    #[test]
    fn serve_invocation_detection_matches_live_web_server_only() {
        assert!(is_serve_invocation(["stoke", "serve"]));
        assert!(is_serve_invocation(["stoke", "serve", "--host", "127.0.0.1", "--port", "8000"]));
        assert!(!is_serve_invocation(["stoke", "serve", "--help"]));
        assert!(!is_serve_invocation(["stoke", "reverb:start"]));
        assert!(!is_serve_invocation(["stoke", "migrate", "--force"]));
        assert!(!is_serve_invocation(["stoke"]));
    }

    #[test]
    fn normalized_lock_id_collapses_curdir_parent_relative_and_trailing_slashes() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let plain = dir.path().join("dist");
        let with_curdir = dir.path().join("./dist/");
        let with_parent = dir.path().join("missing-sub/../dist");
        let canonical_parent = std::fs::canonicalize(dir.path()).unwrap().join("dist");

        let id_plain = super::normalized_lock_id(&plain);
        assert_eq!(id_plain.len(), 16);
        assert_eq!(id_plain, super::normalized_lock_id(&with_curdir));
        assert_eq!(id_plain, super::normalized_lock_id(&with_parent));
        assert_eq!(id_plain, super::normalized_lock_id(&canonical_parent));

        // Relative non-existent paths with or without leading `./` must match `cwd.join(...)`.
        let unique = format!("nonexistent-stoke-lock-target-{}", std::process::id());
        let rel_bare = std::path::PathBuf::from(&unique);
        let rel_dot = std::path::PathBuf::from(format!("./{unique}/"));
        let abs_cwd = std::env::current_dir().expect("cwd").join(&unique);
        assert_eq!(
            super::normalized_lock_id(&rel_bare),
            super::normalized_lock_id(&rel_dot)
        );
        assert_eq!(
            super::normalized_lock_id(&rel_bare),
            super::normalized_lock_id(&abs_cwd)
        );
    }
}
