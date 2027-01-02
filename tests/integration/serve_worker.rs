//! Integration tests for Wave 4 (`T12.8`, `T12.9`) — `stoke serve --worker` flag/env
//! resolution, non-recursion guards, `sync`/`discard` queue skipping, coordinated graceful
//! shutdown of supervised children, and cloud/embedded worker diagnostics.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use app::console::supervisor::{
    ChildLogMode, ChildSupervisor, RestartPolicy, SupervisedChildSpec, SupervisorStopReason,
};
use app::console::{
    DEFAULT_WORKER_QUEUES, ENV_EMBEDDED_SCHEDULER, ENV_EMBEDDED_WORKER, ENV_WORKER_QUEUES,
    NO_UPDATE_NOTIFIER_ENV, ServeCommand,
};
use laravel::console::clap::Parser as _;

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

#[test]
fn serve_worker_cli_flags_and_env_precedence_resolve_cleanly() {
    // 1. Default `stoke serve` enables neither worker nor scheduler.
    let bare = ServeCommand::try_parse_from(["serve"]).expect("parse bare serve");
    let bare_plan = bare.resolve_worker_plan(env_map(&[]), "database");
    assert!(!bare_plan.worker_requested);
    assert!(!bare_plan.spawn_queue_worker);
    assert!(!bare_plan.spawn_scheduler);
    assert_eq!(bare_plan.worker_queues, DEFAULT_WORKER_QUEUES);
    assert!(bare_plan.skipped_queue_connection.is_none());

    // 2. `stoke serve --worker` enables BOTH queue worker and scheduler with default queues.
    let with_flag = ServeCommand::try_parse_from(["serve", "--worker"]).expect("parse --worker");
    let flag_plan = with_flag.resolve_worker_plan(env_map(&[]), "database");
    assert!(flag_plan.worker_requested);
    assert!(flag_plan.spawn_queue_worker);
    assert!(flag_plan.spawn_scheduler);
    assert_eq!(flag_plan.worker_queues, DEFAULT_WORKER_QUEUES);

    // 3. `STOKE_EMBEDDED_WORKER=true` + `STOKE_WORKER_QUEUES=default,git` + `--no-scheduler`.
    let no_sched =
        ServeCommand::try_parse_from(["serve", "--no-scheduler"]).expect("parse --no-scheduler");
    let env_plan = no_sched.resolve_worker_plan(
        env_map(&[
            (ENV_EMBEDDED_WORKER, "true"),
            (ENV_WORKER_QUEUES, "default,git"),
        ]),
        "cloud",
    );
    assert!(env_plan.worker_requested);
    assert!(env_plan.spawn_queue_worker);
    assert!(!env_plan.spawn_scheduler);
    assert_eq!(env_plan.worker_queues, "default,git");
    assert!(env_plan.skipped_queue_connection.is_none());

    // 4. Explicit CLI `--worker-queues` overrides `STOKE_WORKER_QUEUES` env var.
    let cli_override = ServeCommand::try_parse_from([
        "serve",
        "--worker",
        "--worker-queues",
        "git,webhooks",
    ])
    .expect("parse --worker-queues");
    let override_plan = cli_override.resolve_worker_plan(
        env_map(&[
            (ENV_WORKER_QUEUES, "default"),
            (ENV_EMBEDDED_SCHEDULER, "0"),
        ]),
        "redis",
    );
    assert!(override_plan.spawn_queue_worker);
    assert!(!override_plan.spawn_scheduler);
    assert_eq!(override_plan.worker_queues, "git,webhooks");

    // 5. `--scheduler` alone (without `--worker`) spawns only the scheduler.
    let sched_only =
        ServeCommand::try_parse_from(["serve", "--scheduler"]).expect("parse --scheduler");
    let sched_plan = sched_only.resolve_worker_plan(env_map(&[]), "database");
    assert!(!sched_plan.worker_requested);
    assert!(!sched_plan.spawn_queue_worker);
    assert!(sched_plan.spawn_scheduler);

    // 6. `--scheduler` and `--no-scheduler` conflict cleanly in clap.
    assert!(ServeCommand::try_parse_from(["serve", "--scheduler", "--no-scheduler"]).is_err());
}

#[test]
fn serve_worker_skips_queue_work_on_sync_and_discard_and_sets_non_recursion_guards() {
    let cmd = ServeCommand::try_parse_from(["serve", "--worker"]).expect("parse --worker");

    for non_worker_conn in ["sync", "discard"] {
        let plan = cmd.resolve_worker_plan(env_map(&[]), non_worker_conn);
        assert!(plan.worker_requested);
        assert!(
            !plan.spawn_queue_worker,
            "queue:work must be skipped for QUEUE_CONNECTION={non_worker_conn}"
        );
        assert_eq!(
            plan.skipped_queue_connection.as_deref(),
            Some(non_worker_conn)
        );
        // Scheduler still runs cleanly even when QUEUE_CONNECTION=sync.
        assert!(plan.spawn_scheduler);

        let specs = plan.build_child_specs(&PathBuf::from("/usr/local/bin/stoke"), None);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].label, "scheduler");
        assert_eq!(specs[0].args, vec!["schedule:work"]);
    }

    // Verify child specs carry non-recursion + update-notifier suppression env vars.
    let db_plan = cmd.resolve_worker_plan(env_map(&[]), "database");
    let specs = db_plan.build_child_specs(&PathBuf::from("/app/bin/stoke"), None);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].label, "worker");
    assert_eq!(
        specs[0].args,
        vec![
            "queue:work".to_owned(),
            format!("--queue={DEFAULT_WORKER_QUEUES}")
        ]
    );
    assert_eq!(specs[1].label, "scheduler");
    assert_eq!(specs[1].args, vec!["schedule:work".to_owned()]);

    for spec in &specs {
        assert!(
            spec.env
                .contains(&(NO_UPDATE_NOTIFIER_ENV.to_owned(), "1".to_owned())),
            "child `{}` must suppress update notifier",
            spec.label
        );
        assert!(
            spec.env
                .contains(&(ENV_EMBEDDED_WORKER.to_owned(), "0".to_owned())),
            "child `{}` must set STOKE_EMBEDDED_WORKER=0 to prevent recursion",
            spec.label
        );
        assert!(
            spec.env
                .contains(&(ENV_EMBEDDED_SCHEDULER.to_owned(), "0".to_owned())),
            "child `{}` must set STOKE_EMBEDDED_SCHEDULER=0 to prevent recursion",
            spec.label
        );
        assert!(spec.restart.enabled);
    }

    // Verify child's `STOKE_EMBEDDED_WORKER=0` disables embedded workers if parsed by a child `serve`.
    let child_serve = ServeCommand::try_parse_from(["serve"]).expect("parse child serve");
    let child_plan = child_serve.resolve_worker_plan(
        env_map(&[(ENV_EMBEDDED_WORKER, "0"), (ENV_EMBEDDED_SCHEDULER, "0")]),
        "database",
    );
    assert!(!child_plan.worker_requested);
    assert!(!child_plan.spawn_queue_worker);
    assert!(!child_plan.spawn_scheduler);
}

#[cfg(unix)]
#[tokio::test]
async fn coordinated_shutdown_terminates_multiple_supervised_children_concurrently() {
    let mut supervisor = ChildSupervisor::new(Duration::from_secs(3));
    for label in ["worker", "scheduler"] {
        supervisor.spawn(SupervisedChildSpec {
            label,
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".to_owned(),
                "trap 'sleep 0.1; exit 0' TERM; sleep 30 & wait $!".to_owned(),
            ],
            cwd: None,
            env: Vec::new(),
            log_mode: ChildLogMode::Prefixed(label),
            restart: RestartPolicy::daemon(),
        });
    }

    // Allow shells to install TERM traps.
    tokio::time::sleep(Duration::from_millis(80)).await;

    let started = Instant::now();
    let trigger = supervisor.shutdown_handle();
    let _ = trigger.send(true);
    let results = supervisor.shutdown_within(Some(Duration::from_secs(3))).await;
    assert_eq!(
        results,
        vec![
            ("worker", SupervisorStopReason::Shutdown),
            ("scheduler", SupervisorStopReason::Shutdown),
        ]
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "worker and scheduler should drain concurrently via SIGTERM, elapsed={:?}",
        started.elapsed()
    );
}

#[test]
fn serve_worker_json_log_mode_inherits_raw_stdio_and_trims_queues() {
    let cmd = ServeCommand::try_parse_from([
        "serve",
        "--worker",
        "--worker-queues",
        " default , git , ",
    ])
    .expect("parse serve");
    let plan = cmd.resolve_worker_plan(env_map(&[]), "database");
    assert_eq!(plan.worker_queues, "default,git");
    let specs =
        plan.build_child_specs_with_log_mode(&PathBuf::from("/app/bin/stoke"), None, true);
    assert_eq!(specs.len(), 2);
    for spec in &specs {
        assert_eq!(
            spec.log_mode,
            ChildLogMode::Inherit,
            "JSON logging must inherit raw child stdio instead of prefixing lines"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_escalates_sigkill_to_process_group_including_sigterm_ignoring_grandchildren() {
    let pid_file = tempfile::NamedTempFile::new().expect("temp pid file");
    let pid_path = pid_file.path().to_path_buf();

    let mut supervisor = ChildSupervisor::new(Duration::from_millis(250));
    supervisor.spawn(SupervisedChildSpec {
        label: "stubborn",
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_owned(),
            format!(
                "trap '' TERM; sleep 30 & echo $! > \"{}\"; wait",
                pid_path.display()
            ),
        ],
        cwd: None,
        env: Vec::new(),
        log_mode: ChildLogMode::Prefixed("stubborn"),
        restart: RestartPolicy::disabled(),
    });

    // Wait for the grandchild `sleep 30` PID to be recorded.
    let mut grandchild_pid: Option<i32> = None;
    for _ in 0..40 {
        if let Ok(raw) = std::fs::read_to_string(&pid_path)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            grandchild_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let grandchild_pid = grandchild_pid.expect("grandchild sleep PID should be written");

    let trigger = supervisor.shutdown_handle();
    let _ = trigger.send(true);
    let results = supervisor.shutdown_within(Some(Duration::from_secs(3))).await;
    assert_eq!(results, vec![("stubborn", SupervisorStopReason::Shutdown)]);

    // Verify the grandchild `sleep 30` in the same process group was terminated by SIGKILL.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
    assert!(
        !alive,
        "grandchild PID {grandchild_pid} must be terminated when process group is killed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn fatal_exit_receiver_notifies_on_circuit_broken_and_slow_crashes_escalate_backoff() {
    let mut supervisor = ChildSupervisor::new(Duration::from_secs(1));
    let mut fatal_rx = supervisor.fatal_exit_receiver();
    supervisor.spawn(SupervisedChildSpec {
        label: "fatal-worker",
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".to_owned(), "exit 7".to_owned()],
        cwd: None,
        env: Vec::new(),
        log_mode: ChildLogMode::Prefixed("fatal-worker"),
        restart: RestartPolicy {
            enabled: true,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(40),
            rapid_crash_window: Duration::from_secs(3),
            max_rapid_crashes: 2,
        },
    });

    let fatal = tokio::time::timeout(
        Duration::from_secs(3),
        app::console::supervisor::wait_for_fatal_exit(&mut fatal_rx),
    )
    .await
    .expect("fatal_exit_receiver must notify when circuit breaker trips");
    assert_eq!(
        fatal,
        ("fatal-worker", SupervisorStopReason::CircuitBroken { rapid_crashes: 2 })
    );
    let _ = supervisor.shutdown().await;
}
