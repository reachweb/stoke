//! Hidden `stoke __git-cred` fast-path Git credential helper (`T9.2`, `R9.1 §3.3`).
//!
//! Invoked directly from `src/main.rs` before Laravel boots, before `.env` is loaded, and before
//! any tracing subscriber attaches — guaranteeing sub-millisecond startup and strict `stdout`
//! purity (only `username=...\npassword=...\n` when protocol, host, and repository path match).

use std::ffi::OsStr;
use std::io;
use std::process::ExitCode;

/// Hidden subcommand token passed by `stoke-git`'s ephemeral `-c credential.helper=...` flag.
pub const GIT_CRED_SUBCOMMAND: &str = "__git-cred";

/// Returns `true` when process CLI arguments invoke `stoke __git-cred ...`.
#[must_use]
pub fn is_git_cred_invocation<I, T>(args: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: AsRef<OsStr>,
{
    args.into_iter()
        .nth(1)
        .and_then(|arg| arg.as_ref().to_str().map(str::to_owned))
        .as_deref()
        == Some(GIT_CRED_SUBCOMMAND)
}

/// Executes the `gitcredentials(7)` helper directly against process `stdin`/`stdout`.
pub fn run_from_process_args() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out_lock = stdout.lock();

    match stoke_git::run_credential_helper_cli(&args, stdin.lock(), &mut out_lock) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_hidden_git_cred_subcommand_only_at_argv_1() {
        assert!(is_git_cred_invocation([
            "stoke",
            "__git-cred",
            "--token-file",
            "/tmp/cred",
            "get",
        ]));
        assert!(!is_git_cred_invocation(["stoke", "serve"]));
        assert!(!is_git_cred_invocation(["stoke", "git:push", "__git-cred"]));
        assert!(!is_git_cred_invocation(["stoke"]));
    }
}
