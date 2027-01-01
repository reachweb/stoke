//! Pre-boot CLI argument validation, typo suggestions, error formatting, and process-level
//! verbosity/daemon state.
//!
//! Runs before `.env`, `config/stoke.yaml`, or `StokeCoreProvider` are loaded so invalid
//! commands, typos, unknown flags, `-q`/`-v` conflicts, and `--help` always produce clean CLI
//! output in any directory instead of failing inside framework provider boot.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use laravel::console::{Verbosity, clap};

/// Canonical CLI version banner displayed by `stoke --version`, `stoke -V`, `stoke help`, and `stoke list`.
pub const STOKE_VERSION_BANNER: &str = concat!("Stoke ", env!("CARGO_PKG_VERSION"));

/// How a running CLI process reports unhandled `5xx` errors through `log_reported_server_error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliDaemonMode {
    /// One-off CLI command: suppress server-error tracing spam by default and show structured
    /// diagnostics under `-v` / `-vv` / `-vvv`.
    OneOff,
    /// Long-running server/worker whose framework runner sets `laravel::foundation::host()` once
    /// ready (`serve`, `queue:work`). Pre-bind failures stay concise CLI errors; live requests,
    /// jobs, and out-of-context background tasks emit structured `stoke::errors` logs.
    HostTracked,
    /// Long-running daemon that does not set `laravel::foundation::host()` (`reverb:start`,
    /// `schedule:work`, `mcp`). Always emits structured `stoke::errors` logs once
    /// `StokeCoreProvider::boot` succeeds.
    BootTracked,
}

/// Validated CLI invocation returned by [`preflight_cli_invocation`] so `src/main.rs` can reuse
/// clap's canonical subcommand and flag resolution without re-scanning raw `argv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliInvocation {
    /// Canonical subcommand name resolved by clap (aliases like `stoke:build` normalized to `build`).
    pub subcommand: String,
    /// Effective verbosity parsed from `-q`/`-v`/`-vv`/`-vvv`/`--verbose`.
    pub verbosity: Verbosity,
    /// Whether an explicit workspace `--path` / `--root` override was supplied on a workspace-aware command.
    pub has_explicit_workspace_path: bool,
    /// Whether `stdout` must carry exclusively machine-readable JSON / JSON-RPC (`mcp`, `--json`,
    /// or `forms:export` without `-o`/`--output`).
    pub requires_pure_stdout: bool,
    /// Whether this invocation is a long-running daemon/server process.
    pub daemon_mode: CliDaemonMode,
}

impl CliInvocation {
    /// Returns `true` when this command must tolerate missing or malformed `./config/stoke.yaml`
    /// at process bootstrap.
    #[must_use]
    pub fn is_config_tolerant(&self) -> bool {
        is_config_tolerant_subcommand(&self.subcommand)
    }

    /// Returns `true` when this command does not serve HTTP traffic or require `APP_KEY`.
    #[must_use]
    pub fn is_keyless(&self) -> bool {
        is_keyless_subcommand(&self.subcommand)
    }

    /// Returns `true` when this command is a read-only diagnostic command that can inspect live
    /// workspace status without `APP_KEY`.
    #[must_use]
    pub fn is_readonly_diagnostic(&self) -> bool {
        is_readonly_diagnostic_subcommand(&self.subcommand)
    }
}

/// Outcome of pre-boot CLI argument validation performed before loading `.env`, `config/stoke.yaml`,
/// or `StokeCoreProvider`.
#[derive(Debug, Clone)]
pub enum CliPreflightOutcome {
    /// Arguments parsed cleanly; proceed with application startup and execution.
    Continue(CliInvocation),
    /// Preflight already printed help, version, or a clean usage error; exit with `code`.
    Exit {
        code: ExitCode,
        check_for_updates: bool,
    },
}

static CLI_PROCESS_ACTIVE: AtomicBool = AtomicBool::new(false);
static CLI_PROCESS_VERBOSITY: AtomicU8 = AtomicU8::new(1);
static CLI_DAEMON_MODE: AtomicU8 = AtomicU8::new(0);
static CLI_DAEMON_BOOTED: AtomicBool = AtomicBool::new(false);
static CLI_UNHANDLED_ERROR_REPORTED: AtomicBool = AtomicBool::new(false);
static CLI_ERROR_DETAILS: Mutex<Option<String>> = Mutex::new(None);

const DAEMON_MODE_ONE_OFF: u8 = 0;
const DAEMON_MODE_HOST_TRACKED: u8 = 1;
const DAEMON_MODE_BOOT_TRACKED: u8 = 2;

fn encode_verbosity(verbosity: Verbosity) -> u8 {
    match verbosity {
        Verbosity::Quiet => 0,
        Verbosity::Normal => 1,
        Verbosity::Verbose => 2,
        Verbosity::VeryVerbose => 3,
        Verbosity::Debug => 4,
    }
}

fn decode_verbosity(raw: u8) -> Verbosity {
    match raw {
        0 => Verbosity::Quiet,
        1 => Verbosity::Normal,
        2 => Verbosity::Verbose,
        3 => Verbosity::VeryVerbose,
        _ => Verbosity::Debug,
    }
}

fn encode_daemon_mode(mode: CliDaemonMode) -> u8 {
    match mode {
        CliDaemonMode::OneOff => DAEMON_MODE_ONE_OFF,
        CliDaemonMode::HostTracked => DAEMON_MODE_HOST_TRACKED,
        CliDaemonMode::BootTracked => DAEMON_MODE_BOOT_TRACKED,
    }
}

fn decode_daemon_mode(raw: u8) -> CliDaemonMode {
    match raw {
        DAEMON_MODE_HOST_TRACKED => CliDaemonMode::HostTracked,
        DAEMON_MODE_BOOT_TRACKED => CliDaemonMode::BootTracked,
        _ => CliDaemonMode::OneOff,
    }
}

/// Initializes process-global CLI state from the validated [`CliInvocation`].
///
/// Intended strictly for `src/main.rs` process bootstrap; library callers and integration tests
/// should not invoke this so `log_reported_server_error` preserves standard server/test logging.
pub fn configure_cli_process_state(invocation: &CliInvocation) {
    CLI_PROCESS_ACTIVE.store(true, Ordering::Release);
    CLI_PROCESS_VERBOSITY.store(encode_verbosity(invocation.verbosity), Ordering::Release);
    CLI_DAEMON_MODE.store(encode_daemon_mode(invocation.daemon_mode), Ordering::Release);
    CLI_DAEMON_BOOTED.store(false, Ordering::Release);
    CLI_UNHANDLED_ERROR_REPORTED.store(false, Ordering::Release);
    let mut guard = CLI_ERROR_DETAILS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

/// Returns `true` when running inside the compiled `stoke` CLI binary (as opposed to library
/// callers or integration tests that instantiate `Application` directly).
#[must_use]
pub fn is_cli_process() -> bool {
    CLI_PROCESS_ACTIVE.load(Ordering::Acquire)
}

/// Returns the parsed CLI verbosity level for the current process (`Verbosity::Normal` by default).
#[must_use]
pub fn cli_process_verbosity() -> Verbosity {
    decode_verbosity(CLI_PROCESS_VERBOSITY.load(Ordering::Acquire))
}

/// Marks `StokeCoreProvider::boot` as completed for the active CLI process so long-running daemons
/// (`reverb:start`, `schedule:work`, `mcp`) and out-of-context tasks inside `serve`/`queue:work`
/// always emit structured `stoke::errors` logs after boot succeeds.
pub fn mark_cli_daemon_booted() {
    if is_cli_process() && decode_daemon_mode(CLI_DAEMON_MODE.load(Ordering::Acquire)) != CliDaemonMode::OneOff {
        CLI_DAEMON_BOOTED.store(true, Ordering::Release);
    }
}

/// Pure decision helper used by `log_reported_server_error` to distinguish active server/daemon
/// contexts (which must always emit structured `stoke::errors` logs) from one-off CLI commands
/// and pre-bind startup failures.
#[must_use]
pub(crate) fn should_log_structured_server_error_for(
    is_cli: bool,
    daemon_mode: CliDaemonMode,
    daemon_booted: bool,
    has_context: bool,
    has_host: bool,
) -> bool {
    if !is_cli || has_host {
        return true;
    }
    match daemon_mode {
        CliDaemonMode::OneOff => false,
        CliDaemonMode::BootTracked => daemon_booted,
        CliDaemonMode::HostTracked => daemon_booted && !has_context,
    }
}

/// Returns `true` when `log_reported_server_error` should emit a structured `tracing::error!`
/// event rather than deferring to concise CLI error formatting.
#[must_use]
pub fn should_log_structured_server_error(has_context: bool, has_host: bool) -> bool {
    should_log_structured_server_error_for(
        is_cli_process(),
        decode_daemon_mode(CLI_DAEMON_MODE.load(Ordering::Acquire)),
        CLI_DAEMON_BOOTED.load(Ordering::Acquire),
        has_context,
        has_host,
    )
}

/// Records that an unhandled CLI error occurred during the current invocation (so `src/main.rs`
/// can print a concise `-v` hint after the error line without polluting commands that exit
/// cleanly on their own).
pub fn mark_cli_unhandled_error_reported() {
    CLI_UNHANDLED_ERROR_REPORTED.store(true, Ordering::Release);
}

/// Consumes and returns whether an unhandled CLI error was reported during this invocation.
#[must_use]
pub fn take_cli_unhandled_error_reported() -> bool {
    CLI_UNHANDLED_ERROR_REPORTED.swap(false, Ordering::AcqRel)
}

/// Stores formatted verbose CLI error diagnostics to be printed cleanly *after* the primary
/// command error headline when `Application::run()` returns a non-zero exit code.
pub fn record_cli_error_details(details: String) {
    let mut guard = CLI_ERROR_DETAILS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = Some(details);
}

/// Consumes any deferred verbose CLI error details recorded during `Application::run()`.
#[must_use]
pub fn take_cli_error_details() -> Option<String> {
    let mut guard = CLI_ERROR_DETAILS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.take()
}

fn stderr_supports_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    std::env::var_os("FORCE_COLOR")
        .map_or_else(|| std::io::stderr().is_terminal(), |v| v != "0")
}

/// Prints a formatted CLI error block to `stderr`, styling the `error:` / `hint:` / `details:`
/// labels only on interactive terminals without `NO_COLOR`.
pub fn print_cli_error_block(message: &str, hint: Option<&str>, details: Option<&str>) {
    let color = stderr_supports_color();
    let mut stderr = std::io::stderr().lock();
    if color {
        let _ = writeln!(stderr, "\x1b[1;31merror:\x1b[0m {message}");
    } else {
        let _ = writeln!(stderr, "error: {message}");
    }
    if let Some(hint) = hint
        && !hint.trim().is_empty()
    {
        if color {
            let _ = writeln!(stderr, "\x1b[1;36mhint:\x1b[0m {hint}");
        } else {
            let _ = writeln!(stderr, "hint: {hint}");
        }
    }
    if let Some(details) = details
        && !details.trim().is_empty()
    {
        if color {
            let _ = writeln!(stderr, "\x1b[2m{details}\x1b[0m");
        } else {
            let _ = writeln!(stderr, "{details}");
        }
    }
}

/// Prints a single muted hint line to `stderr` (for example, pointing to `-v` after an unhandled
/// CLI error).
pub fn print_cli_muted_hint(message: &str) {
    let mut stderr = std::io::stderr().lock();
    if stderr_supports_color() {
        let _ = writeln!(stderr, "\x1b[2m{message}\x1b[0m");
    } else {
        let _ = writeln!(stderr, "{message}");
    }
}

/// Renders a clap `StyledStr` preserving ANSI color only on interactive TTYs without `NO_COLOR`.
pub(crate) fn format_help_text(help: &clap::builder::StyledStr) -> String {
    let rendered = if std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        help.ansi().to_string()
    } else {
        help.to_string()
    };
    rendered.trim_end_matches('\n').to_owned()
}

pub(crate) fn branded_commands_definition() -> clap::Command {
    laravel::console::commands()
        .display_name("Stoke")
        .version(env!("CARGO_PKG_VERSION"))
}

/// Parses a short flag cluster composed strictly of global no-value flags (`-v`, `-q`, `-n`).
pub(crate) fn parse_short_global_flag_cluster(arg: &str) -> Option<&str> {
    let flags = arg.strip_prefix('-')?;
    if flags.is_empty() || flags.starts_with('-') {
        return None;
    }
    flags
        .chars()
        .all(|c| matches!(c, 'v' | 'q' | 'n'))
        .then_some(flags)
}

/// Returns `true` for safe no-value global CLI flags (`-q`, `--quiet`, `-n`, `--no-interaction`,
/// `--verbose`, and short `-v`/`-q`/`-n` clusters) that may precede a subcommand without taking
/// a positional value argument.
#[must_use]
pub(crate) fn is_safe_no_value_global_flag(arg: &str) -> bool {
    matches!(arg, "-q" | "--quiet" | "-n" | "--no-interaction" | "--verbose")
        || parse_short_global_flag_cluster(arg).is_some()
}

/// Canonical command classification helpers shared between clap-parsed [`CliInvocation`] and the
/// raw-argv predicates used inside `StokeCoreProvider::boot`.
#[must_use]
pub(crate) fn is_keyless_subcommand(name: &str) -> bool {
    matches!(
        name,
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
            | "version"
            | "stoke:version"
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
}

#[must_use]
pub(crate) fn is_workspace_path_subcommand(name: &str) -> bool {
    matches!(
        name,
        "init"
            | "stoke:init"
            | "dev"
            | "stoke:dev"
            | "validate"
            | "stoke:validate"
            | "version"
            | "stoke:version"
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
}

#[must_use]
pub(crate) fn is_config_tolerant_subcommand(name: &str) -> bool {
    matches!(
        name,
        "help"
            | "list"
            | "new"
            | "stoke:new"
            | "init"
            | "stoke:init"
            | "validate"
            | "stoke:validate"
            | "version"
            | "stoke:version"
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
}

#[must_use]
pub(crate) fn is_readonly_diagnostic_subcommand(name: &str) -> bool {
    matches!(
        name,
        "ai:status" | "stoke:ai:status" | "git:status" | "stoke:git:status"
    )
}

#[must_use]
pub(crate) fn daemon_mode_for_subcommand(name: &str) -> CliDaemonMode {
    match name {
        "serve" | "queue:work" => CliDaemonMode::HostTracked,
        "reverb:start" | "schedule:work" | "mcp" | "stoke:mcp" => CliDaemonMode::BootTracked,
        _ => CliDaemonMode::OneOff,
    }
}

/// Returns `true` when leading global flags before any subcommand or `--` combine both `-q`/`--quiet`
/// and `-v`/`--verbose`.
#[must_use]
pub fn has_leading_quiet_verbose_conflict<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<std::ffi::OsStr>,
{
    let mut quiet = false;
    let mut verbose = false;
    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            break;
        };
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        if matches!(arg, "-q" | "--quiet") {
            quiet = true;
        } else if arg == "--verbose" {
            verbose = true;
        } else if let Some(flags) = parse_short_global_flag_cluster(arg) {
            if flags.contains('q') {
                quiet = true;
            }
            if flags.contains('v') {
                verbose = true;
            }
        } else {
            break;
        }
    }
    quiet && verbose
}

/// Computes the Levenshtein edit distance between two UTF-8 strings.
fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }

    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];

    for (i, &ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b_chars.len()]
}

/// Returns the closest visible command name (or visible alias) to `input` if within a conservative
/// edit-distance threshold so typos like `serv` or `valdiate` get helpful suggestions without
/// suggesting unrelated commands for arbitrary words like `something`.
pub(crate) fn suggest_similar_command(
    definition: &clap::Command,
    input: &str,
) -> Option<String> {
    let query = input.trim().to_ascii_lowercase();
    if query.is_empty() {
        return None;
    }

    let max_dist = match query.chars().count() {
        0..=3 => 1,
        4..=6 => 2,
        _ => 3,
    };

    let mut best: Option<(usize, String)> = None;
    for sub in definition.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let candidates = std::iter::once(sub.get_name()).chain(sub.get_visible_aliases());
        for candidate in candidates {
            let lower = candidate.to_ascii_lowercase();
            let dist = levenshtein_distance(&query, &lower);
            let longer = query.chars().count().max(lower.chars().count());
            if dist == 0 || dist > max_dist || dist * 2 > longer {
                continue;
            }
            let replace = match &best {
                None => true,
                Some((best_dist, best_name)) => {
                    dist < *best_dist || (dist == *best_dist && candidate < best_name.as_str())
                }
            };
            if replace {
                best = Some((dist, candidate.to_owned()));
            }
        }
    }

    best.map(|(_, name)| name)
}

/// Counts total `-v` / `--verbose` occurrences and detects `-q` / `--quiet` across the validated
/// CLI invocation (stopping at `--` and inspecting standalone flags and short `v`/`q`/`n`
/// clusters), mirroring `laravel-rust-console`'s additive verbosity across root + subcommand
/// without mutating clap's already-built argument table.
fn count_cli_verbosity_flags(args: &[OsString]) -> (bool, u8) {
    let mut quiet = false;
    let mut verbose = 0u8;
    for raw in args.iter().skip(1) {
        let Some(arg) = raw.to_str() else {
            continue;
        };
        if arg == "--" {
            break;
        }
        if matches!(arg, "-q" | "--quiet") {
            quiet = true;
        } else if arg == "--verbose" {
            verbose = verbose.saturating_add(1);
        } else if let Some(flags) = parse_short_global_flag_cluster(arg) {
            for ch in flags.chars() {
                if ch == 'q' {
                    quiet = true;
                } else if ch == 'v' {
                    verbose = verbose.saturating_add(1);
                }
            }
        }
    }
    (quiet, verbose)
}

fn verbosity_from_validated_args(matches: &clap::ArgMatches, args: &[OsString]) -> Verbosity {
    let (arg_quiet, arg_verbose) = count_cli_verbosity_flags(args);
    let quiet = matches.get_flag("quiet") || arg_quiet;
    if quiet {
        Verbosity::Quiet
    } else {
        let clap_verbose = matches
            .get_count("verbose")
            .max(matches.subcommand().map_or(0, |(_, sub)| sub.get_count("verbose")));
        match arg_verbose.max(clap_verbose) {
            0 => Verbosity::Normal,
            1 => Verbosity::Verbose,
            2 => Verbosity::VeryVerbose,
            _ => Verbosity::Debug,
        }
    }
}

/// Rewrites clap's pre-built `"app <subcommand>"` usage prefix (baked when
/// `laravel::console::commands()` calls `definition.build()`) to `"{bin_name} <subcommand>"`
/// across the entire `Usage:` paragraph (including multi-line usage continuations) while
/// preserving ANSI styling.
pub(crate) fn rebrand_subcommand_usage(
    text: String,
    bin_name: &str,
    subcommand_name: &str,
) -> String {
    if bin_name == "app" {
        return text;
    }
    let needle = format!("app {subcommand_name}");
    let replacement = format!("{bin_name} {subcommand_name}");
    let mut in_usage_block = false;
    text.lines()
        .map(|line| {
            if line.contains("Usage:") {
                in_usage_block = true;
            } else if line.trim().is_empty() {
                in_usage_block = false;
            }
            if in_usage_block && line.contains(&needle) {
                line.replacen(&needle, &replacement, 1)
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns the deepest valid subcommand named by `arguments`, stopping at `--`, any unknown
/// leading flag, or an unknown first positional command (so `stoke bogus serve` keeps root usage
/// instead of descending into `serve`).
fn invoked_subcommand<'a>(
    mut command: &'a mut clap::Command,
    arguments: &[OsString],
) -> (&'a mut clap::Command, bool) {
    let mut descended = false;
    for raw in arguments.iter().skip(1) {
        let Some(arg) = raw.to_str() else {
            break;
        };
        if arg == "--" {
            break;
        }
        if !descended {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                break;
            }
            if command.find_subcommand(arg).is_some() {
                command = command
                    .find_subcommand_mut(arg)
                    .expect("the subcommand was just found");
                descended = true;
                continue;
            }
            break;
        }
        if command.find_subcommand(arg).is_some() {
            command = command
                .find_subcommand_mut(arg)
                .expect("the subcommand was just found");
        }
    }
    (command, descended)
}

fn strip_arg_placeholder(argument: &str) -> String {
    match argument.strip_prefix('-') {
        Some(_) => argument
            .split([' ', '='])
            .next()
            .unwrap_or(argument)
            .trim_end_matches("...")
            .to_owned(),
        None => format!("<{}>", argument.trim_matches(['[', ']', '<', '>', '.'])),
    }
}

fn format_clap_parse_error(
    error: &clap::Error,
    definition: &mut clap::Command,
    arguments: &[OsString],
) -> String {
    use clap::error::{ContextKind as Ctx, ContextValue as Val, ErrorKind as Kind};

    let str_ctx = |kind| match error.get(kind) {
        Some(Val::String(value)) => Some(value.as_str()),
        _ => None,
    };
    let arg_ctx = |kind| str_ctx(kind).map(strip_arg_placeholder);
    let num_ctx = |kind| match error.get(kind) {
        Some(Val::Number(value)) => Some(*value),
        _ => None,
    };
    let choices_ctx = |kind, label: &str| match error.get(kind) {
        Some(Val::Strings(values)) if !values.is_empty() => {
            format!("\n{label}: {}", values.join(", "))
        }
        _ => String::new(),
    };

    let headline = match error.kind() {
        Kind::InvalidSubcommand => {
            let invalid = str_ctx(Ctx::InvalidSubcommand).unwrap_or("unknown");
            let suggestion = str_ctx(Ctx::SuggestedSubcommand)
                .map(ToOwned::to_owned)
                .or_else(|| suggest_similar_command(definition, invalid));
            match suggestion {
                Some(did_you_mean) => {
                    format!("unknown command `{invalid}` (did you mean `{did_you_mean}`?)")
                }
                None => format!("unknown command `{invalid}`"),
            }
        }
        Kind::UnknownArgument => {
            let arg = str_ctx(Ctx::InvalidArg).unwrap_or("unknown");
            format!("unexpected argument `{arg}`")
        }
        Kind::MissingRequiredArgument => match error.get(Ctx::InvalidArg) {
            Some(Val::Strings(args)) if args.len() == 1 => {
                format!(
                    "missing required argument `{}`",
                    strip_arg_placeholder(&args[0])
                )
            }
            Some(Val::Strings(args)) if !args.is_empty() => format!(
                "missing required arguments:\n  {}",
                args.iter()
                    .map(|a| strip_arg_placeholder(a))
                    .collect::<Vec<_>>()
                    .join("\n  ")
            ),
            _ => "missing required argument".to_owned(),
        },
        Kind::MissingSubcommand | Kind::DisplayHelpOnMissingArgumentOrSubcommand => {
            let bin_name = definition.get_bin_name().unwrap_or("stoke");
            if let Some(cmd) = str_ctx(Ctx::InvalidSubcommand)
                && cmd != bin_name
                && cmd != definition.get_name()
            {
                format!(
                    "command `{cmd}` requires a subcommand{}",
                    choices_ctx(Ctx::ValidSubcommand, "Available commands")
                )
            } else {
                "a command is required".to_owned()
            }
        }
        Kind::NoEquals => {
            let arg = arg_ctx(Ctx::InvalidArg).unwrap_or_else(|| "argument".to_owned());
            format!("argument `{arg}` requires a value using `=`")
        }
        Kind::InvalidValue | Kind::ValueValidation => {
            let arg = arg_ctx(Ctx::InvalidArg).unwrap_or_else(|| "argument".to_owned());
            let val = str_ctx(Ctx::InvalidValue).unwrap_or("");
            let mut msg = if val.is_empty() && error.kind() == Kind::InvalidValue {
                format!("argument `{arg}` requires a value")
            } else {
                format!("invalid value `{val}` for `{arg}`")
            };
            msg.push_str(&choices_ctx(Ctx::ValidValue, "Valid values"));
            if error.kind() == Kind::ValueValidation
                && let Some(source) = std::error::Error::source(error)
            {
                msg.push('\n');
                msg.push_str(&source.to_string());
            }
            msg
        }
        Kind::TooManyValues => {
            let val = str_ctx(Ctx::InvalidValue).unwrap_or("");
            let arg = arg_ctx(Ctx::InvalidArg).unwrap_or_else(|| "argument".to_owned());
            format!("unexpected value `{val}` for `{arg}`; no more values were expected")
        }
        Kind::TooFewValues | Kind::WrongNumberOfValues => {
            let arg = arg_ctx(Ctx::InvalidArg).unwrap_or_else(|| "argument".to_owned());
            let (expected, prefix) = if error.kind() == Kind::TooFewValues {
                (num_ctx(Ctx::MinValues).unwrap_or(1), "at least ")
            } else {
                (num_ctx(Ctx::ExpectedNumValues).unwrap_or(1), "")
            };
            let actual = num_ctx(Ctx::ActualNumValues).unwrap_or(0);
            let unit = if expected == 1 { "value" } else { "values" };
            format!("argument `{arg}` requires {prefix}{expected} {unit}; received {actual}")
        }
        Kind::ArgumentConflict => {
            let subject = if let Some(arg) = arg_ctx(Ctx::InvalidArg) {
                format!("argument `{arg}`")
            } else if let Some(cmd) = str_ctx(Ctx::InvalidSubcommand) {
                format!("command `{cmd}`")
            } else {
                "conflicting arguments".to_owned()
            };
            match error.get(Ctx::PriorArg) {
                Some(Val::String(prior)) if Some(prior.as_str()) == str_ctx(Ctx::InvalidArg) => {
                    format!("{subject} can't be used multiple times")
                }
                Some(Val::String(prior)) => {
                    format!("{subject} can't be used with `{}`", strip_arg_placeholder(prior))
                }
                Some(Val::Strings(prior)) => {
                    format!("{subject} can't be used with:\n  {}", prior.join("\n  "))
                }
                _ => format!("{subject} can't be used with the other specified arguments"),
            }
        }
        Kind::InvalidUtf8 => "an argument contains invalid UTF-8".to_owned(),
        _ => {
            let raw = error.to_string();
            raw.strip_prefix("error: ")
                .unwrap_or(&raw)
                .split("\n\n")
                .next()
                .unwrap_or("invalid command arguments")
                .to_owned()
        }
    };

    definition.build();
    let bin_name = definition.get_bin_name().unwrap_or("stoke").to_owned();
    let (target, descended) = invoked_subcommand(definition, arguments);
    let sub_name = target.get_name().to_owned();
    let mut usage = target.render_usage().to_string();
    if descended {
        usage = rebrand_subcommand_usage(usage, &bin_name, &sub_name);
    }
    let usage = usage.trim();

    if usage.is_empty() {
        format!("{headline}\n\nFor more information, try `--help`.")
    } else {
        format!("{headline}\n\n{usage}\n\nFor more information, try `--help`.")
    }
}

fn write_stdout_line(text: &str) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    match writeln!(stdout, "{text}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::from(141),
        Err(err) => {
            print_cli_error_block(&err.to_string(), None, None);
            ExitCode::FAILURE
        }
    }
}

fn with_lightweight_commands_definition<R>(
    program: Option<&std::ffi::OsStr>,
    f: impl FnOnce(clap::Command) -> R,
) -> Result<R, String> {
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

    // No I/O or timer drivers are needed to inspect the registered clap command tree.
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|err| format!("failed to start CLI parser runtime: {err}"))?;

    Ok(rt.block_on(app.scope(async || {
        let definition = branded_commands_definition().bin_name(bin_name);
        f(definition)
    })))
}

fn cli_arg_supplied(matches: &clap::ArgMatches, id: &str) -> bool {
    matches.ids().any(|present| present == id)
        && matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine)
}

fn build_cli_invocation(
    subcommand: &str,
    sub_matches: &clap::ArgMatches,
    root_matches: &clap::ArgMatches,
    args: &[OsString],
) -> CliInvocation {
    let verbosity = verbosity_from_validated_args(root_matches, args);
    let has_explicit_workspace_path = is_workspace_path_subcommand(subcommand)
        && (cli_arg_supplied(sub_matches, "path") || cli_arg_supplied(sub_matches, "root"));
    let has_json_flag = sub_matches
        .try_get_one::<bool>("json")
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false);
    let forms_export_to_stdout =
        subcommand == "forms:export" && !cli_arg_supplied(sub_matches, "output");
    let requires_pure_stdout = subcommand == "mcp" || has_json_flag || forms_export_to_stdout;

    CliInvocation {
        subcommand: subcommand.to_owned(),
        verbosity,
        has_explicit_workspace_path,
        requires_pure_stdout,
        daemon_mode: daemon_mode_for_subcommand(subcommand),
    }
}

/// Pre-validates CLI subcommands, flags, and help/list requests against Stoke's full command
/// registry **before** loading `.env`, `config/stoke.yaml`, or booting `StokeCoreProvider`.
///
/// Guarantees that unknown commands (e.g. `stoke something`), typos (`stoke serv`), unknown
/// top-level or subcommand flags, conflicting `-q`/`-v` options, and `--help` always produce a
/// crisp CLI response in any directory instead of failing inside framework provider boot.
pub fn preflight_cli_invocation(args: Vec<OsString>) -> CliPreflightOutcome {
    let program = args.first().cloned();
    let is_bare_or_top_help = super::is_top_level_help_or_bare_invocation(&args);
    let has_conflict = has_leading_quiet_verbose_conflict(&args);

    match with_lightweight_commands_definition(program.as_deref(), |mut definition| {
        if has_conflict {
            definition.build();
            let usage = definition.render_usage().to_string();
            let msg = format!(
                "argument `--quiet` can't be used with `--verbose`\n\n{}\n\nFor more information, try `--help`.",
                usage.trim()
            );
            print_cli_error_block(&msg, None, None);
            return CliPreflightOutcome::Exit {
                code: ExitCode::from(2),
                check_for_updates: false,
            };
        }

        if is_bare_or_top_help {
            let help = format_help_text(&definition.render_help());
            let code = write_stdout_line(&help);
            return CliPreflightOutcome::Exit {
                code,
                check_for_updates: true,
            };
        }

        let mut parser = definition.clone();
        match parser.try_get_matches_from_mut(&args) {
            Ok(matches) => {
                let (arg_quiet, arg_verbose) = count_cli_verbosity_flags(&args);
                let has_any_quiet = matches.get_flag("quiet") || arg_quiet;
                let has_any_verbose = arg_verbose > 0
                    || matches.get_count("verbose") > 0
                    || matches
                        .subcommand()
                        .is_some_and(|(_, sub)| sub.get_count("verbose") > 0);
                if has_any_quiet && has_any_verbose {
                    definition.build();
                    let bin_name = definition.get_bin_name().unwrap_or("stoke").to_owned();
                    let (target, descended) = invoked_subcommand(&mut definition, &args);
                    let sub_name = target.get_name().to_owned();
                    let mut usage = target.render_usage().to_string();
                    if descended {
                        usage = rebrand_subcommand_usage(usage, &bin_name, &sub_name);
                    }
                    let msg = format!(
                        "argument `--quiet` can't be used with `--verbose`\n\n{}\n\nFor more information, try `--help`.",
                        usage.trim()
                    );
                    print_cli_error_block(&msg, None, None);
                    return CliPreflightOutcome::Exit {
                        code: ExitCode::from(2),
                        check_for_updates: false,
                    };
                }

                match matches.subcommand() {
                    Some(("list", _)) => {
                        let help = format_help_text(&definition.render_help());
                        let code = write_stdout_line(&help);
                        CliPreflightOutcome::Exit {
                            code,
                            check_for_updates: true,
                        }
                    }
                    Some(("help", sub_matches)) => {
                        let Some(name) = sub_matches.get_one::<String>("command") else {
                            let help = format_help_text(&definition.render_help());
                            let code = write_stdout_line(&help);
                            return CliPreflightOutcome::Exit {
                                code,
                                check_for_updates: true,
                            };
                        };
                        definition.build();
                        let bin_name = definition.get_bin_name().unwrap_or("stoke").to_owned();
                        if let Some(sub) = definition.find_subcommand_mut(name) {
                            let sub_name = sub.get_name().to_owned();
                            let help = rebrand_subcommand_usage(
                                format_help_text(&sub.render_long_help()),
                                &bin_name,
                                &sub_name,
                            );
                            let code = write_stdout_line(&help);
                            CliPreflightOutcome::Exit {
                                code,
                                check_for_updates: false,
                            }
                        } else {
                            let msg = match suggest_similar_command(&definition, name) {
                                Some(suggestion) => format!(
                                    "unknown command `{name}` (did you mean `{suggestion}`?)"
                                ),
                                None => format!("unknown command `{name}`"),
                            };
                            print_cli_error_block(&msg, None, None);
                            CliPreflightOutcome::Exit {
                                code: ExitCode::from(2),
                                check_for_updates: false,
                            }
                        }
                    }
                    Some((subcommand, sub_matches)) => CliPreflightOutcome::Continue(
                        build_cli_invocation(subcommand, sub_matches, &matches, &args),
                    ),
                    None => {
                        let help = format_help_text(&definition.render_help());
                        let code = write_stdout_line(&help);
                        CliPreflightOutcome::Exit {
                            code,
                            check_for_updates: true,
                        }
                    }
                }
            }
            Err(err) => match err.kind() {
                clap::error::ErrorKind::DisplayHelp => {
                    definition.build();
                    let bin_name = definition.get_bin_name().unwrap_or("stoke").to_owned();
                    let (target, descended) = invoked_subcommand(&mut definition, &args);
                    let sub_name = target.get_name().to_owned();
                    let help = if descended {
                        rebrand_subcommand_usage(
                            format_help_text(&target.render_long_help()),
                            &bin_name,
                            &sub_name,
                        )
                    } else {
                        format_help_text(&target.render_help())
                    };
                    let code = write_stdout_line(&help);
                    CliPreflightOutcome::Exit {
                        code,
                        check_for_updates: !descended,
                    }
                }
                clap::error::ErrorKind::DisplayVersion => {
                    let code = write_stdout_line(STOKE_VERSION_BANNER);
                    CliPreflightOutcome::Exit {
                        code,
                        check_for_updates: false,
                    }
                }
                _ => {
                    let msg = format_clap_parse_error(&err, &mut definition, &args);
                    print_cli_error_block(&msg, None, None);
                    CliPreflightOutcome::Exit {
                        code: ExitCode::from(2),
                        check_for_updates: false,
                    }
                }
            },
        }
    }) {
        Ok(outcome) => outcome,
        Err(err) => {
            print_cli_error_block(&err, None, None);
            CliPreflightOutcome::Exit {
                code: ExitCode::FAILURE,
                check_for_updates: false,
            }
        }
    }
}

/// Renders the branded top-level `Stoke <version>` command list without loading `.env`,
/// `config/stoke.yaml`, or `StokeCoreProvider` (so it always succeeds in any directory).
///
/// # Errors
///
/// Returns an error if the lightweight Tokio runtime or command registry cannot be initialized.
pub fn render_top_level_help(program: Option<&std::ffi::OsStr>) -> Result<String, String> {
    with_lightweight_commands_definition(program, |mut definition| {
        format_help_text(&definition.render_help())
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn cli_typo_suggestions_and_verbosity_helpers_handle_common_cases() {
        let cmd = clap::Command::new("stoke")
            .subcommand(clap::Command::new("serve"))
            .subcommand(clap::Command::new("validate"))
            .subcommand(clap::Command::new("migrate"))
            .subcommand(clap::Command::new("ai:status"))
            .subcommand(clap::Command::new("hidden-internal").hide(true));

        assert_eq!(
            suggest_similar_command(&cmd, "serv").as_deref(),
            Some("serve")
        );
        assert_eq!(
            suggest_similar_command(&cmd, "valdiate").as_deref(),
            Some("validate")
        );
        assert_eq!(
            suggest_similar_command(&cmd, "ai:stauts").as_deref(),
            Some("ai:status")
        );
        assert_eq!(suggest_similar_command(&cmd, "something"), None);
        assert_eq!(suggest_similar_command(&cmd, "hidden-interna"), None);

        assert!(has_leading_quiet_verbose_conflict([
            "stoke", "-q", "-v", "serve"
        ]));
        assert!(has_leading_quiet_verbose_conflict([
            "stoke", "-qv", "--version"
        ]));
        assert!(!has_leading_quiet_verbose_conflict([
            "stoke", "-q", "serve"
        ]));
        assert!(!has_leading_quiet_verbose_conflict([
            "stoke", "-vv", "serve"
        ]));

        let to_os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            count_cli_verbosity_flags(&to_os(&["stoke", "serve"])),
            (false, 0)
        );
        assert_eq!(
            count_cli_verbosity_flags(&to_os(&["stoke", "-v", "serve", "-v"])),
            (false, 2)
        );
        assert_eq!(
            count_cli_verbosity_flags(&to_os(&["stoke", "serve", "--verbose"])),
            (false, 1)
        );
        assert_eq!(
            count_cli_verbosity_flags(&to_os(&["stoke", "-q", "serve", "--", "-v"])),
            (true, 0)
        );
        assert_eq!(
            count_cli_verbosity_flags(&to_os(&["stoke", "-q", "serve", "-v"])),
            (true, 1)
        );
    }

    #[test]
    fn invoked_subcommand_stops_at_unknown_first_command_and_rebrands_multiline_usage() {
        let to_os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        let mut cmd = clap::Command::new("stoke")
            .subcommand(clap::Command::new("serve"))
            .subcommand(clap::Command::new("build"));

        // Unknown first positional token must NOT skip ahead to match `serve`.
        let (target, descended) = invoked_subcommand(&mut cmd, &to_os(&["stoke", "bogus", "serve"]));
        assert!(!descended);
        assert_eq!(target.get_name(), "stoke");

        // Valid subcommand after safe global flag still descends.
        let (target, descended) =
            invoked_subcommand(&mut cmd, &to_os(&["stoke", "-v", "serve", "--bogus"]));
        assert!(descended);
        assert_eq!(target.get_name(), "serve");

        // Multi-line usage continuations are rebranded throughout the Usage block without
        // touching body paragraphs below it.
        let multiline = "Serve the application\n\nUsage: app serve [OPTIONS]\n       app serve --port <PORT>\n\nDescription mentions app serve as prose.";
        let rebranded = rebrand_subcommand_usage(multiline.to_owned(), "stoke", "serve");
        assert_eq!(
            rebranded,
            "Serve the application\n\nUsage: stoke serve [OPTIONS]\n       stoke serve --port <PORT>\n\nDescription mentions app serve as prose."
        );
    }

    #[test]
    fn structured_server_error_logging_decision_handles_daemons_tasks_and_one_off_cli() {
        // Non-CLI (library / integration tests) always logs.
        assert!(should_log_structured_server_error_for(
            false,
            CliDaemonMode::OneOff,
            false,
            true,
            false
        ));

        // Any active host (`serve` / `queue:work` / `with_ticks`) always logs.
        assert!(should_log_structured_server_error_for(
            true,
            CliDaemonMode::HostTracked,
            true,
            true,
            true
        ));

        // `serve` / `queue:work` pre-bind failure (inside command context, host not set yet)
        // stays concise CLI error.
        assert!(!should_log_structured_server_error_for(
            true,
            CliDaemonMode::HostTracked,
            true,
            true,
            false
        ));

        // `serve` / `queue:work` out-of-context spawned task after boot always logs.
        assert!(should_log_structured_server_error_for(
            true,
            CliDaemonMode::HostTracked,
            true,
            false,
            false
        ));

        // `reverb:start` / `schedule:work` / `mcp` fail concisely before boot, and always log
        // once booted (even without `foundation::host()`).
        assert!(!should_log_structured_server_error_for(
            true,
            CliDaemonMode::BootTracked,
            false,
            true,
            false
        ));
        assert!(should_log_structured_server_error_for(
            true,
            CliDaemonMode::BootTracked,
            true,
            true,
            false
        ));

        // One-off CLI commands (`migrate:status`, `build`, etc.) use concise CLI error flow.
        assert!(!should_log_structured_server_error_for(
            true,
            CliDaemonMode::OneOff,
            false,
            true,
            false
        ));
    }

    #[test]
    fn workspace_path_subcommand_excludes_reverb_route_prefix_path_option() {
        assert!(is_workspace_path_subcommand("build"));
        assert!(is_workspace_path_subcommand("forms:export"));
        assert!(!is_workspace_path_subcommand("reverb:start"));
        assert!(!is_workspace_path_subcommand("serve"));
    }

    #[test]
    fn preflight_cli_invocation_builds_invocations_without_panicking_on_optional_arg_ids() {
        let to_os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();

        let CliPreflightOutcome::Continue(init_inv) =
            preflight_cli_invocation(to_os(&["stoke", "init", "--name", "Demo", "--preset", "minimal"]))
        else {
            panic!("expected Continue for stoke init");
        };
        assert_eq!(init_inv.subcommand, "init");
        assert!(!init_inv.has_explicit_workspace_path);
        assert!(!init_inv.requires_pure_stdout);
        assert_eq!(init_inv.daemon_mode, CliDaemonMode::OneOff);

        let CliPreflightOutcome::Continue(mcp_inv) =
            preflight_cli_invocation(to_os(&["stoke", "mcp"]))
        else {
            panic!("expected Continue for stoke mcp");
        };
        assert_eq!(mcp_inv.subcommand, "mcp");
        assert!(!mcp_inv.has_explicit_workspace_path);
        assert!(mcp_inv.requires_pure_stdout);
        assert_eq!(mcp_inv.daemon_mode, CliDaemonMode::BootTracked);

        let CliPreflightOutcome::Continue(export_stdout) =
            preflight_cli_invocation(to_os(&["stoke", "forms:export", "contact"]))
        else {
            panic!("expected Continue for forms:export to stdout");
        };
        assert!(export_stdout.requires_pure_stdout);

        let CliPreflightOutcome::Continue(export_file) = preflight_cli_invocation(to_os(&[
            "stoke",
            "forms:export",
            "contact",
            "-o",
            "out.csv",
            "--root",
            "/tmp/site",
        ])) else {
            panic!("expected Continue for forms:export to file");
        };
        assert!(!export_file.requires_pure_stdout);
        assert!(export_file.has_explicit_workspace_path);

        let CliPreflightOutcome::Continue(reverb_inv) =
            preflight_cli_invocation(to_os(&["stoke", "reverb:start", "--path", "/ws"]))
        else {
            panic!("expected Continue for reverb:start --path /ws");
        };
        assert_eq!(reverb_inv.subcommand, "reverb:start");
        assert!(!reverb_inv.has_explicit_workspace_path);
        assert_eq!(reverb_inv.daemon_mode, CliDaemonMode::BootTracked);
    }
}
