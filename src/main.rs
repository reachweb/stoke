use std::ffi::OsString;
use std::process::ExitCode;

use laravel::console::Verbosity;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();

    if app::console::is_git_cred_invocation(&args) {
        return app::console::git_cred::run_from_process_args();
    }

    let has_qv_conflict = app::console::has_leading_quiet_verbose_conflict(&args);

    if app::console::is_top_level_version_invocation(&args) && !has_qv_conflict {
        println!("{}", app::console::STOKE_VERSION_BANNER);
        return ExitCode::SUCCESS;
    }

    let start_help_update_check =
        app::console::is_top_level_help_or_bare_invocation(&args) && !has_qv_conflict;
    let help_update_check =
        start_help_update_check.then(app::console::UpdateCheckGuard::start_from_process_args);

    let verbosity = match app::console::preflight_cli_invocation(args.clone()) {
        app::console::CliPreflightOutcome::Continue { verbosity } => verbosity,
        app::console::CliPreflightOutcome::Exit {
            code,
            check_for_updates,
        } => {
            if check_for_updates {
                if let Some(guard) = help_update_check {
                    guard.finish_and_print(code);
                } else {
                    let guard = app::console::UpdateCheckGuard::start_from_process_args();
                    guard.finish_and_print(code);
                }
            }
            return code;
        }
    };

    app::console::set_cli_process_verbosity(verbosity);

    let is_mcp = app::console::is_mcp_stdio_invocation(&args);
    let is_json = app::console::is_json_output_cli_invocation(&args);
    if is_mcp || is_json {
        // Install a stderr-only tracing subscriber BEFORE `Application::run()` calls
        // `init_logging()`, preventing `.env` `LOG_CHANNEL=stdout` from corrupting
        // stdio JSON-RPC frames or `--json` command output on stdout.
        app::console::init_stderr_tracing();
    }

    let has_explicit_path = app::console::has_explicit_workspace_path_arg(&args);
    if !app::console::is_config_tolerant_cli_invocation(&args)
        && !has_explicit_path
        && let Some(err) = app::app::preflight_cwd_config_error()
    {
        let details = (verbosity >= Verbosity::Verbose).then(|| {
            let cwd = std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| ".".to_owned());
            format!("Details:\n  cwd: {cwd}\n  config: config/stoke.yaml")
        });
        app::console::print_cli_error_block(&err, None, details.as_deref());
        return ExitCode::FAILURE;
    }

    if !app::console::is_keyless_cli_invocation(&args)
        && !app::console::is_readonly_diagnostic_cli_invocation(&args)
        && !has_explicit_path
        && let Some(preflight_err) = app::app::preflight_cwd_signing_key_error()
    {
        let hint = (verbosity != Verbosity::Quiet)
            .then_some(preflight_err.hint.as_deref())
            .flatten();
        let details = (verbosity >= Verbosity::Verbose).then_some(preflight_err.details.as_str());
        app::console::print_cli_error_block(&preflight_err.message, hint, details);
        return ExitCode::FAILURE;
    }

    let update_check = app::console::UpdateCheckGuard::start_from_process_args();
    let exit_code = app::app::configure().run();

    if exit_code != ExitCode::SUCCESS {
        if let Some(details) = app::console::take_cli_error_details() {
            eprintln!("\n{details}");
        } else if app::console::take_cli_unhandled_error_reported()
            && verbosity == Verbosity::Normal
            && !is_mcp
            && !is_json
        {
            app::console::print_cli_muted_hint(
                "Run with -v for full error details (or -vv for backtraces).",
            );
        }
    }

    update_check.finish_and_print(exit_code);
    exit_code
}
