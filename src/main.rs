use std::process::ExitCode;

fn main() -> ExitCode {
    if app::console::is_mcp_stdio_invocation(std::env::args_os()) {
        // Install a stderr-only tracing subscriber BEFORE `Application::run()` calls
        // `init_logging()`, preventing `.env` `LOG_CHANNEL=stdout` from corrupting
        // newline-delimited JSON-RPC frames on stdout.
        app::console::init_stderr_tracing();
    }

    app::app::configure().run()
}
