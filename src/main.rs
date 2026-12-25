use std::process::ExitCode;

fn main() -> ExitCode {
    if app::console::is_top_level_version_invocation(std::env::args_os()) {
        println!("{}", app::console::STOKE_VERSION_BANNER);
        return ExitCode::SUCCESS;
    }

    if app::console::is_mcp_stdio_invocation(std::env::args_os())
        || app::console::is_json_output_cli_invocation(std::env::args_os())
    {
        // Install a stderr-only tracing subscriber BEFORE `Application::run()` calls
        // `init_logging()`, preventing `.env` `LOG_CHANNEL=stdout` from corrupting
        // stdio JSON-RPC frames or `--json` command output on stdout.
        app::console::init_stderr_tracing();
    }

    app::app::configure().run()
}
