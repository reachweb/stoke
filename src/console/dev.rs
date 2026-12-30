//! `stoke dev [--host 127.0.0.1] [--port 8000] [--reverb] [--no-frontend] [--pm auto|vp|npm|pnpm|bun]`
//! unified local development supervisor.
//!
//! Runs `stoke serve` concurrently alongside the workspace's Vite+ (`vp dev` / `npm run dev`)
//! frontend dev server (and optional `stoke reverb:start` WebSocket server) in a single terminal
//! with prefixed log streams and graceful Ctrl-C shutdown.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::time::Duration;

use laravel::Enum as _;
use laravel::console::{Console, clap};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// Supported package/toolchain runners for the workspace frontend dev script.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, laravel::Enum,
)]
#[serde(rename_all = "lowercase")]
pub enum FrontendPm {
    /// Auto-detect (`node_modules/.bin/vp` -> `pnpm` -> `bun` -> `npm`).
    #[default]
    Auto,
    /// Vite+ (`vp dev`).
    Vp,
    /// npm (`npm run dev`).
    Npm,
    /// pnpm (`pnpm run dev`).
    Pnpm,
    /// Bun (`bun run dev`).
    Bun,
}

impl fmt::Display for FrontendPm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Vp => f.write_str("vp"),
            Self::Npm => f.write_str("npm"),
            Self::Pnpm => f.write_str("pnpm"),
            Self::Bun => f.write_str("bun"),
        }
    }
}

impl FromStr for FrontendPm {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "vp" | "vite-plus" | "vite+" => Ok(Self::Vp),
            "npm" => Ok(Self::Npm),
            "pnpm" => Ok(Self::Pnpm),
            "bun" => Ok(Self::Bun),
            other => {
                let expected = Self::VARIANTS
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "invalid package manager '{other}': expected one of {expected}"
                ))
            }
        }
    }
}

/// Resolved command specification for starting the workspace frontend dev server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendRunner {
    /// Executable path or command name.
    pub program: PathBuf,
    /// CLI arguments passed to `program`.
    pub args: Vec<String>,
    /// Short log prefix label (e.g. `"vite+"`).
    pub label: &'static str,
}

impl FrontendRunner {
    /// Formats a human-readable command summary for startup logging.
    #[must_use]
    pub fn display_command(&self) -> String {
        if self.args.is_empty() {
            self.program.display().to_string()
        } else {
            format!("{} {}", self.program.display(), self.args.join(" "))
        }
    }
}

/// CLI command starting Stoke's HTTP server and public Vite+ frontend dev server together.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "dev",
    alias = "stoke:dev",
    about = "Run the Stoke HTTP server and Vite+ frontend dev server together with live HMR"
)]
pub struct DevCommand {
    /// Bind address passed to `stoke serve`.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Port passed to `stoke serve`.
    #[arg(long, default_value_t = 8000)]
    pub port: u16,

    /// Also start the local Laravel Reverb WebSocket server (`stoke reverb:start`).
    #[arg(long)]
    pub reverb: bool,

    /// Also start a local queue worker (`stoke queue:work --queue=default,workflows,webhooks,mail,ai,git`).
    #[arg(long)]
    pub worker: bool,

    /// Skip starting the workspace frontend dev server (`vp dev` / `npm run dev`).
    #[arg(long)]
    pub no_frontend: bool,

    /// Package/toolchain runner for the frontend dev script (auto, vp, npm, pnpm, bun).
    #[arg(long, default_value = "auto")]
    pub pm: String,

    /// Optional workspace directory override (defaults to the current working directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

/// Returns `true` when `<root>/package.json` defines a non-empty `"scripts"."dev"` entry.
#[must_use]
pub fn has_package_dev_script(root: &Path) -> bool {
    let pkg_path = root.join("package.json");
    let Ok(raw) = std::fs::read_to_string(&pkg_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    parsed
        .get("scripts")
        .and_then(|s| s.get("dev"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cmd| !cmd.trim().is_empty())
}

/// Resolves the frontend dev runner for `root` given `pm`, or `None` if `package.json` has no `dev` script.
#[must_use]
pub fn resolve_frontend_runner(root: &Path, pm: FrontendPm) -> Option<FrontendRunner> {
    if !has_package_dev_script(root) {
        return None;
    }

    let local_vp = local_bin_path(root, "vp");
    match pm {
        FrontendPm::Vp => Some(FrontendRunner {
            program: if local_vp.is_file() {
                local_vp
            } else {
                PathBuf::from("vp")
            },
            args: vec!["dev".to_owned()],
            label: "vite+",
        }),
        FrontendPm::Npm => Some(FrontendRunner {
            program: PathBuf::from("npm"),
            args: vec!["run".to_owned(), "dev".to_owned()],
            label: "vite+",
        }),
        FrontendPm::Pnpm => Some(FrontendRunner {
            program: PathBuf::from("pnpm"),
            args: vec!["run".to_owned(), "dev".to_owned()],
            label: "vite+",
        }),
        FrontendPm::Bun => Some(FrontendRunner {
            program: PathBuf::from("bun"),
            args: vec!["run".to_owned(), "dev".to_owned()],
            label: "vite+",
        }),
        FrontendPm::Auto => {
            if local_vp.is_file() {
                Some(FrontendRunner {
                    program: local_vp,
                    args: vec!["dev".to_owned()],
                    label: "vite+",
                })
            } else if root.join("pnpm-lock.yaml").is_file() {
                Some(FrontendRunner {
                    program: PathBuf::from("pnpm"),
                    args: vec!["run".to_owned(), "dev".to_owned()],
                    label: "vite+",
                })
            } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
                Some(FrontendRunner {
                    program: PathBuf::from("bun"),
                    args: vec!["run".to_owned(), "dev".to_owned()],
                    label: "vite+",
                })
            } else {
                Some(FrontendRunner {
                    program: PathBuf::from("npm"),
                    args: vec!["run".to_owned(), "dev".to_owned()],
                    label: "vite+",
                })
            }
        }
    }
}

fn local_bin_path(root: &Path, name: &str) -> PathBuf {
    #[cfg(windows)]
    let bin_name = format!("{name}.cmd");
    #[cfg(not(windows))]
    let bin_name = name.to_owned();

    root.join("node_modules/.bin").join(bin_name)
}

#[laravel::console::command]
impl DevCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let pm: FrontendPm = match self.pm.parse() {
            Ok(pm) => pm,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let workspace_root = match self.path {
            Some(dir) => dir,
            None => std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?,
        };
        if !workspace_root.is_dir() {
            console.error(format!(
                "Workspace directory '{}' does not exist.",
                workspace_root.display()
            ));
            return Ok(1);
        }

        let current_exe = std::env::current_exe().map_err(|err| {
            std::io::Error::other(format!("failed to locate current stoke executable: {err}"))
        })?;

        let mut log_tasks: Vec<JoinHandle<()>> = Vec::new();
        let mut aux_children: Vec<(&'static str, Child)> = Vec::new();
        let hot_file_path = workspace_root.join("public/hot");
        let pre_existing_hot = hot_file_path.exists();
        let mut spawned_frontend = false;

        // 1. Spawn `stoke serve --host <host> --port <port>`.
        console.info(format!(
            "Starting Stoke dev server on http://{}:{} (workspace: {})",
            self.host,
            self.port,
            workspace_root.display()
        ));
        let mut serve_cmd = Command::new(&current_exe);
        serve_cmd
            .current_dir(&workspace_root)
            .args(["serve", "--host", &self.host, "--port", &self.port.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_child_process_group(&mut serve_cmd);
        let mut serve_child = match serve_cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                console.error(format!("Failed to start `stoke serve`: {err}"));
                return Ok(1);
            }
        };
        attach_prefixed_logs(&mut serve_child, "stoke", &mut log_tasks);

        // 2. Optionally spawn `stoke reverb:start`.
        if self.reverb {
            console.info("Starting local Reverb WebSocket server (`stoke reverb:start`)...");
            let mut reverb_cmd = Command::new(&current_exe);
            reverb_cmd
                .current_dir(&workspace_root)
                .arg("reverb:start")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            configure_child_process_group(&mut reverb_cmd);
            match reverb_cmd.spawn() {
                Ok(mut child) => {
                    attach_prefixed_logs(&mut child, "reverb", &mut log_tasks);
                    aux_children.push(("reverb", child));
                }
                Err(err) => {
                    console.warn(format!("Could not start `stoke reverb:start`: {err}"));
                }
            }
        }

        // 2b. Optionally spawn `stoke queue:work --queue=default,workflows,webhooks,mail,ai,git`.
        if self.worker {
            console.info(
                "Starting local queue worker (`stoke queue:work --queue=default,workflows,webhooks,mail,ai,git`)...",
            );
            let mut worker_cmd = Command::new(&current_exe);
            worker_cmd
                .current_dir(&workspace_root)
                .args(["queue:work", "--queue=default,workflows,webhooks,mail,ai,git"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            configure_child_process_group(&mut worker_cmd);
            match worker_cmd.spawn() {
                Ok(mut child) => {
                    attach_prefixed_logs(&mut child, "worker", &mut log_tasks);
                    aux_children.push(("worker", child));
                }
                Err(err) => {
                    console.warn(format!("Could not start `stoke queue:work`: {err}"));
                }
            }
        }

        // 3. Optionally spawn the workspace frontend dev server (`vp dev` / `npm run dev`).
        if !self.no_frontend {
            if let Some(runner) = resolve_frontend_runner(&workspace_root, pm) {
                if !workspace_root.join("node_modules").is_dir() && pm == FrontendPm::Auto {
                    console.warn(
                        "node_modules/ not found — run `npm install` to enable Vite+ + Tailwind CSS v4 HMR. Serving prebuilt starter bundle for now.",
                    );
                } else {
                    console.info(format!(
                        "Starting frontend dev server (`{}`)...",
                        runner.display_command()
                    ));
                    let mut fe_cmd = Command::new(&runner.program);
                    fe_cmd
                        .current_dir(&workspace_root)
                        .args(&runner.args)
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .kill_on_drop(true);
                    configure_child_process_group(&mut fe_cmd);
                    match fe_cmd.spawn() {
                        Ok(mut child) => {
                            spawned_frontend = true;
                            attach_prefixed_logs(&mut child, runner.label, &mut log_tasks);
                            aux_children.push((runner.label, child));
                        }
                        Err(err) => {
                            console.warn(format!(
                                "Failed to spawn `{}` ({err}). Continuing with `stoke serve` only.",
                                runner.display_command()
                            ));
                        }
                    }
                }
            } else {
                console.info(
                    "No package.json `dev` script detected; running `stoke serve` only.",
                );
            }
        }

        // 4. Wait for SIGINT/SIGTERM or `stoke serve` termination, then shut down sibling processes cleanly.
        let exit_code = tokio::select! {
            signal_result = wait_for_shutdown_signal() => {
                if let Err(err) = signal_result {
                    console.warn(format!("Signal handler error: {err}"));
                } else {
                    console.info("Shutting down Stoke dev processes...");
                }
                0u8
            }
            status = serve_child.wait() => {
                match status {
                    Ok(code) if code.success() => 0u8,
                    Ok(code) => {
                        console.error(format!("`stoke serve` exited with status {code}."));
                        u8::try_from(code.code().unwrap_or(1).clamp(1, 255)).unwrap_or(1)
                    }
                    Err(err) => {
                        console.error(format!("Error waiting for `stoke serve`: {err}"));
                        1u8
                    }
                }
            }
        };

        shutdown_child(&mut serve_child).await;
        for (_, child) in &mut aux_children {
            shutdown_child(child).await;
        }
        if spawned_frontend && !pre_existing_hot {
            remove_stale_hot_file(&hot_file_path);
        }
        for handle in log_tasks {
            handle.abort();
        }

        Ok(exit_code)
    }
}

fn attach_prefixed_logs(
    child: &mut Child,
    label: &'static str,
    tasks: &mut Vec<JoinHandle<()>>,
) {
    if let Some(stdout) = child.stdout.take() {
        tasks.push(spawn_stream_forwarder(stdout, label, false));
    }
    if let Some(stderr) = child.stderr.take() {
        tasks.push(spawn_stream_forwarder(stderr, label, true));
    }
}

fn spawn_stream_forwarder<R>(reader: R, label: &'static str, is_stderr: bool) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if is_stderr {
                eprintln!("[{label}] {line}");
            } else {
                println!("[{label}] {line}");
            }
        }
    })
}

fn configure_child_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        // Put each supervised child (and any wrapper grandchildren such as `npm run dev` -> `vp dev`)
        // in its own process group so graceful SIGTERM and fallback SIGKILL reach the entire tree.
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => res,
            _ = sigterm.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

#[cfg(unix)]
fn signal_child_process_group(child: &Child, sig: i32) {
    let Some(pid) = child.id() else {
        return;
    };
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    // Strictly require positive PGID so `-pgid` can never target 0 (self group) or -1 (all procs).
    if pgid <= 0 {
        return;
    }
    // SAFETY: `kill(-pgid, sig)` signals the dedicated process group created via `process_group(0)`.
    unsafe {
        let _ = libc::kill(-pgid, sig);
    }
}

async fn shutdown_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }

    // Deliver graceful termination to the child process group first so `laravel-vite-plugin`
    // can clean up `public/hot` and sibling servers can close cleanly before force-killing.
    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGTERM);

    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_ok()
    {
        return;
    }

    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGKILL);

    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Removes a stale `public/hot` file left behind after a force-killed frontend dev server.
/// Strictly refuses to touch symlinks or directories.
fn remove_stale_hot_file(hot_path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(hot_path)
        && meta.file_type().is_file()
    {
        let _ = std::fs::remove_file(hot_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn frontend_pm_parses_all_supported_variants() {
        for &variant in FrontendPm::VARIANTS {
            let label = variant.to_string();
            assert_eq!(label.parse::<FrontendPm>().unwrap(), variant);
        }
        assert_eq!("vite-plus".parse::<FrontendPm>().unwrap(), FrontendPm::Vp);
        let err = "yarn-invalid".parse::<FrontendPm>().unwrap_err();
        for &variant in FrontendPm::VARIANTS {
            assert!(err.contains(&variant.to_string()), "error '{err}' should mention {variant}");
        }
    }

    #[test]
    fn resolve_frontend_runner_detects_vp_pnpm_bun_and_npm() {
        let dir = TempDir::new().unwrap();
        assert!(resolve_frontend_runner(dir.path(), FrontendPm::Auto).is_none());

        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vp dev"}}"#,
        )
        .unwrap();

        // Defaults to npm when no lockfile or local vp bin is installed yet.
        let npm = resolve_frontend_runner(dir.path(), FrontendPm::Auto).unwrap();
        assert_eq!(npm.program, PathBuf::from("npm"));
        assert_eq!(npm.args, vec!["run", "dev"]);

        // Detects bun.lock
        fs::write(dir.path().join("bun.lock"), "").unwrap();
        let bun = resolve_frontend_runner(dir.path(), FrontendPm::Auto).unwrap();
        assert_eq!(bun.program, PathBuf::from("bun"));

        // Detects pnpm-lock.yaml ahead of bun.lock
        fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        let pnpm = resolve_frontend_runner(dir.path(), FrontendPm::Auto).unwrap();
        assert_eq!(pnpm.program, PathBuf::from("pnpm"));

        // Prefers installed local `node_modules/.bin/vp` when present.
        let local_vp = local_bin_path(dir.path(), "vp");
        fs::create_dir_all(local_vp.parent().unwrap()).unwrap();
        fs::write(&local_vp, "#!/bin/sh\n").unwrap();
        let vp = resolve_frontend_runner(dir.path(), FrontendPm::Auto).unwrap();
        assert_eq!(vp.program, local_vp);
        assert_eq!(vp.args, vec!["dev"]);
    }

    #[test]
    fn remove_stale_hot_file_deletes_regular_file_and_ignores_symlinks() {
        let dir = TempDir::new().unwrap();
        let hot = dir.path().join("hot");
        fs::write(&hot, "http://127.0.0.1:5173\n").unwrap();
        remove_stale_hot_file(&hot);
        assert!(!hot.exists(), "regular stale hot file should be removed");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target = dir.path().join("important.txt");
            fs::write(&target, "keep").unwrap();
            let sym_hot = dir.path().join("sym-hot");
            symlink(&target, &sym_hot).unwrap();
            remove_stale_hot_file(&sym_hot);
            assert!(
                fs::symlink_metadata(&sym_hot).is_ok(),
                "symlinked hot file must not be removed"
            );
            assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_child_sends_sigterm_to_process_group_promptly() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "trap 'exit 0' TERM; sleep 30 & wait $!"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        configure_child_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn test shell");

        // Give the shell a brief moment to install its TERM trap.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = std::time::Instant::now();
        shutdown_child(&mut child).await;
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "shutdown_child should terminate via SIGTERM before the 2s SIGKILL fallback"
        );
    }
}
