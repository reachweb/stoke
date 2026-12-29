use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    if app::console::is_git_cred_invocation(std::env::args_os()) {
        return app::console::git_cred::run_from_process_args();
    }

    if app::console::is_top_level_version_invocation(std::env::args_os()) {
        println!("{}", app::console::STOKE_VERSION_BANNER);
        return ExitCode::SUCCESS;
    }

    if app::console::is_top_level_help_or_bare_invocation(std::env::args_os()) {
        let update_check = app::console::UpdateCheckGuard::start_from_process_args();
        let program = std::env::args_os().next();
        let code = match app::console::render_top_level_help(program.as_deref()) {
            Ok(help) => {
                let mut stdout = std::io::stdout().lock();
                match writeln!(stdout, "{help}") {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::from(141),
                    Err(err) => {
                        eprintln!("{err}");
                        ExitCode::FAILURE
                    }
                }
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
        update_check.finish_and_print(code);
        return code;
    }

    if app::console::is_mcp_stdio_invocation(std::env::args_os())
        || app::console::is_json_output_cli_invocation(std::env::args_os())
    {
        // Install a stderr-only tracing subscriber BEFORE `Application::run()` calls
        // `init_logging()`, preventing `.env` `LOG_CHANNEL=stdout` from corrupting
        // stdio JSON-RPC frames or `--json` command output on stdout.
        app::console::init_stderr_tracing();
    }

    if !app::console::is_config_tolerant_cli_invocation(std::env::args_os())
        && !app::console::has_explicit_workspace_path_arg(std::env::args_os())
        && let Some(err) = app::app::preflight_cwd_config_error()
    {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }

    let update_check = app::console::UpdateCheckGuard::start_from_process_args();
    let exit_code = app::app::configure().run();
    update_check.finish_and_print(exit_code);
    exit_code
}
