//! Integration tests for `stoke upgrade` (binary self-update + site workspace upgrade).

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use app::console::upgrade::backup::BackupStatus;
use app::console::upgrade::binary::{
    BinaryUpgradeOptions, BinaryUpgradeStatus, check_or_update_binary, reexec_site_upgrade,
};
use app::console::upgrade::migrations::MigrationsStatus;
use app::console::upgrade::{
    EMBEDDED_MIGRATIONS, LockfileUpgradeStatus, SearchUpgradeStatus, UpgradeReport,
};
use app::console::{VersionReport, VersionSyncStatus};
use stoke_core::lockfile::{LOCKFILE_FILENAME, StokeLockfile};
use flate2::Compression;
use flate2::write::GzEncoder;
use laravel::Application;
use laravel::testing::prelude::*;
use rusqlite::Connection as SqliteConnection;
use sha2::{Digest as _, Sha256};
use stoke_core::scaffold::skills::EMBEDDED_SKILLS;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

fn build_cli_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://localhost:8000"),
        ])
        .create()
}

fn build_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    for &(name, typeflag, data) in entries {
        let mut header = [0u8; 512];
        let name_b = name.as_bytes();
        assert!(name_b.len() <= 100);
        header[..name_b.len()].copy_from_slice(name_b);
        header[100..108].copy_from_slice(b"0000755\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = typeflag;
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let cksum_oct = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_oct.as_bytes());

        tar_bytes.extend_from_slice(&header);
        tar_bytes.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            tar_bytes.resize(tar_bytes.len() + (512 - rem), 0);
        }
    }
    tar_bytes.resize(tar_bytes.len() + 1024, 0);

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&tar_bytes).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

struct MockReleaseFixture {
    tag: String,
    target: String,
    tarball_bytes: Vec<u8>,
    checksums_body: Option<String>,
    override_tarball_url: Option<String>,
    redirect_tarball_to: Option<String>,
}

async fn spawn_mock_github_server(fixture: Arc<MockReleaseFixture>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}");
    let base_for_task = base_url.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let fixture = Arc::clone(&fixture);
            let base = base_for_task.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let asset_name = format!("stoke-{}-{}.tar.gz", fixture.tag, fixture.target);
                let tarball_path = format!("/download/{asset_name}");

                let (status, extra_headers, content_type, body): (&str, String, &str, Vec<u8>) = if path
                    == "/repos/reachweb/stoke/releases/latest"
                    || path == format!("/repos/reachweb/stoke/releases/tags/{}", fixture.tag)
                {
                    let dl_url = fixture
                        .override_tarball_url
                        .clone()
                        .unwrap_or_else(|| format!("{base}{tarball_path}"));
                    let mut assets = vec![serde_json::json!({
                        "name": asset_name,
                        "browser_download_url": dl_url,
                    })];
                    if fixture.checksums_body.is_some() {
                        assets.push(serde_json::json!({
                            "name": "SHA256SUMS.txt",
                            "browser_download_url": format!("{base}/download/SHA256SUMS.txt"),
                        }));
                    }
                    let json = serde_json::json!({
                        "tag_name": fixture.tag,
                        "draft": false,
                        "prerelease": false,
                        "html_url": format!("https://github.com/reachweb/stoke/releases/tag/{}", fixture.tag),
                        "assets": assets,
                    });
                    (
                        "200 OK",
                        String::new(),
                        "application/json",
                        serde_json::to_vec(&json).unwrap(),
                    )
                } else if path == "/download/SHA256SUMS.txt" {
                    if let Some(ref sums) = fixture.checksums_body {
                        ("200 OK", String::new(), "text/plain", sums.as_bytes().to_vec())
                    } else {
                        ("404 Not Found", String::new(), "text/plain", b"not found".to_vec())
                    }
                } else if path == tarball_path {
                    if let Some(ref redirect_target) = fixture.redirect_tarball_to {
                        (
                            "302 Found",
                            format!("Location: {redirect_target}\r\n"),
                            "text/plain",
                            Vec::new(),
                        )
                    } else {
                        (
                            "200 OK",
                            String::new(),
                            "application/gzip",
                            fixture.tarball_bytes.clone(),
                        )
                    }
                } else {
                    ("404 Not Found", String::new(), "text/plain", b"not found".to_vec())
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\n{extra_headers}Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    base_url
}

#[tokio::test]
async fn stoke_upgrade_site_only_dry_run_apply_and_idempotency_end_to_end() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());

    let workspace = TempDir::new().expect("workspace");
    let init_cmd = format!(
        "init --name \"Fieldnotes Upgrade\" --preset editorial --path {}",
        workspace.path().display()
    );
    app.command(&init_cmd).await.assert_successful();

    // Seed an existing pre-migration SQLite DB so backup + migration paths both run.
    let sqlite_path = workspace.path().join("storage/stoke.sqlite");
    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    {
        let conn = SqliteConnection::open(&sqlite_path).expect("seed sqlite");
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch(
            "CREATE TABLE legacy_notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
             INSERT INTO legacy_notes (body) VALUES ('keep-me');",
        )
        .unwrap();
    }

    // Introduce skill drift, a custom user skill, and editable scaffold drift.
    let stale_skill_rel = EMBEDDED_SKILLS[0].rel_path;
    fs::write(workspace.path().join(stale_skill_rel), "# stale skill\n").unwrap();
    let custom_skill = workspace.path().join(".agents/skills/my-custom/SKILL.md");
    fs::create_dir_all(custom_skill.parent().unwrap()).unwrap();
    fs::write(
        &custom_skill,
        "---\nname: my-custom\ndescription: User skill\n---\n",
    )
    .unwrap();
    fs::write(workspace.path().join("AGENTS.md"), "# Custom Site Agents\n").unwrap();
    fs::remove_file(workspace.path().join("herd.yml")).unwrap();

    // 1. `--dry-run` previews all pending work without modifying disk or DB.
    let dry_cmd = format!(
        "upgrade --site-only --dry-run --json --path {}",
        workspace.path().display()
    );
    let dry_res = app.command(&dry_cmd).await;
    dry_res.assert_successful();
    let dry_report: UpgradeReport =
        serde_json::from_str(dry_res.output()).expect("valid dry-run JSON");
    assert!(dry_report.ok);
    assert!(dry_report.dry_run);
    assert!(dry_report.updates_available);
    assert_eq!(dry_report.binary.status, BinaryUpgradeStatus::Skipped);
    assert_eq!(
        dry_report.backup.as_ref().unwrap().status,
        BackupStatus::WouldCreate
    );
    let dry_mig = dry_report.migrations.as_ref().unwrap();
    assert_eq!(dry_mig.status, MigrationsStatus::Pending);
    assert_eq!(dry_mig.pending.len(), EMBEDDED_MIGRATIONS.len());
    assert_eq!(
        dry_report.skills.as_ref().unwrap().updated,
        vec![stale_skill_rel.to_owned()]
    );
    assert_eq!(
        dry_report.scaffold.as_ref().unwrap().drifted,
        vec!["AGENTS.md".to_owned()]
    );
    assert_eq!(
        dry_report.scaffold.as_ref().unwrap().missing,
        vec!["herd.yml".to_owned()]
    );
    assert_eq!(
        dry_report.search.as_ref().unwrap().status,
        SearchUpgradeStatus::WouldRebuild
    );
    assert!(dry_report.validation.as_ref().unwrap().valid);

    // Confirm dry-run did NOT mutate disk or DB.
    assert!(!workspace.path().join("storage/backups").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join(stale_skill_rel)).unwrap(),
        "# stale skill\n"
    );
    assert!(!workspace.path().join("herd.yml").exists());

    // 2. `--check` exits 1 when updates are pending.
    let check_cmd = format!(
        "upgrade --site-only --check --json --path {}",
        workspace.path().display()
    );
    let check_res = app.command(&check_cmd).await;
    check_res.assert_exit_code(1);
    let check_report: UpgradeReport =
        serde_json::from_str(check_res.output()).expect("valid check JSON");
    assert!(!check_report.ok);
    assert!(check_report.updates_available);

    // 3. Real `stoke upgrade --site-only` backs up SQLite, migrates, syncs skills, reindexes, validates.
    let apply_cmd = format!(
        "upgrade --site-only --json --path {}",
        workspace.path().display()
    );
    let apply_res = app.command(&apply_cmd).await;
    apply_res.assert_successful();
    let apply_report: UpgradeReport =
        serde_json::from_str(apply_res.output()).expect("valid apply JSON");
    assert!(apply_report.ok);
    assert!(!apply_report.dry_run);

    let backup = apply_report.backup.as_ref().unwrap();
    assert_eq!(backup.status, BackupStatus::Created);
    let backup_abs = workspace.path().join(backup.path.as_ref().unwrap());
    assert!(backup_abs.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&backup_abs).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // Verify backup captured the pre-migration data.
    {
        let bak_conn = SqliteConnection::open(&backup_abs).expect("open backup");
        let saved: String = bak_conn
            .query_row("SELECT body FROM legacy_notes LIMIT 1", [], |r| r.get(0))
            .expect("read legacy row from backup");
        assert_eq!(saved, "keep-me");
    }

    let mig = apply_report.migrations.as_ref().unwrap();
    assert_eq!(mig.status, MigrationsStatus::Migrated);
    assert_eq!(mig.applied_now.len(), EMBEDDED_MIGRATIONS.len());
    assert!(mig.pending.is_empty());

    // Skills synced, custom skill preserved.
    assert_eq!(
        fs::read_to_string(workspace.path().join(stale_skill_rel)).unwrap(),
        EMBEDDED_SKILLS[0].content
    );
    assert!(custom_skill.is_file());

    // Editable scaffold files preserved by default.
    assert_eq!(
        fs::read_to_string(workspace.path().join("AGENTS.md")).unwrap(),
        "# Custom Site Agents\n"
    );
    assert!(!workspace.path().join("herd.yml").exists());

    // Search index rebuilt in workspace's operational DB.
    let search = apply_report.search.as_ref().unwrap();
    assert_eq!(search.status, SearchUpgradeStatus::Rebuilt);
    assert!(search.sql_fts_synced);
    assert!(search.indexed_entries >= 4);
    {
        let ws_conn = SqliteConnection::open(&sqlite_path).expect("open migrated db");
        let fts_count: i64 = ws_conn
            .query_row("SELECT COUNT(*) FROM content_fts", [], |r| r.get(0))
            .expect("count content_fts");
        assert!(fts_count >= 4, "expected synced FTS rows, got {fts_count}");
    }

    assert!(apply_report.validation.as_ref().unwrap().valid);

    // 4. Second run is idempotent: no new backup, migrations up to date, `--check` exits 0.
    let backups_before = fs::read_dir(workspace.path().join("storage/backups"))
        .unwrap()
        .count();
    let second_res = app.command(&apply_cmd).await;
    second_res.assert_successful();
    let second_report: UpgradeReport =
        serde_json::from_str(second_res.output()).expect("valid second JSON");
    assert!(second_report.ok);
    assert_eq!(
        second_report.backup.as_ref().unwrap().status,
        BackupStatus::Skipped
    );
    assert_eq!(
        second_report.migrations.as_ref().unwrap().status,
        MigrationsStatus::UpToDate
    );
    assert!(!second_report.skills.as_ref().unwrap().has_changes());
    assert_eq!(
        fs::read_dir(workspace.path().join("storage/backups"))
            .unwrap()
            .count(),
        backups_before
    );

    let clean_check_res = app.command(&check_cmd).await;
    clean_check_res.assert_successful();
    let clean_check: UpgradeReport =
        serde_json::from_str(clean_check_res.output()).expect("valid clean check JSON");
    assert!(clean_check.ok);
    assert!(!clean_check.updates_available);
}

#[tokio::test]
async fn stoke_upgrade_sync_scaffold_refreshes_companion_files_without_touching_env_or_content() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());

    let workspace = TempDir::new().expect("workspace");
    let init_cmd = format!(
        "init --name \"Scaffold Sync\" --preset minimal --path {}",
        workspace.path().display()
    );
    app.command(&init_cmd).await.assert_successful();

    let original_env = fs::read_to_string(workspace.path().join(".env")).unwrap();
    let original_cfg = fs::read_to_string(workspace.path().join("config/stoke.yaml")).unwrap();
    let home_md_path = workspace.path().join("content/collections/home/home.md");
    let original_home = fs::read_to_string(&home_md_path).unwrap();

    fs::write(workspace.path().join("AGENTS.md"), "# Outdated\n").unwrap();
    fs::remove_file(workspace.path().join("herd.yml")).unwrap();

    let cmd = format!(
        "upgrade --site-only --sync-scaffold --skip-migrations --skip-reindex --json --path {}",
        workspace.path().display()
    );
    let res = app.command(&cmd).await;
    res.assert_successful();

    let report: UpgradeReport = serde_json::from_str(res.output()).expect("valid JSON");
    assert!(report.ok);
    let scaffold = report.scaffold.as_ref().unwrap();
    assert!(scaffold.sync_requested);
    assert_eq!(scaffold.updated, vec!["AGENTS.md".to_owned()]);
    assert_eq!(scaffold.created, vec!["herd.yml".to_owned()]);

    assert!(
        fs::read_to_string(workspace.path().join("AGENTS.md"))
            .unwrap()
            .contains("stoke upgrade")
    );
    assert!(workspace.path().join("herd.yml").is_file());
    assert_eq!(
        fs::read_to_string(workspace.path().join(".env")).unwrap(),
        original_env
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("config/stoke.yaml")).unwrap(),
        original_cfg
    );
    assert_eq!(fs::read_to_string(&home_md_path).unwrap(), original_home);
}

#[tokio::test]
async fn stoke_upgrade_warns_on_dirty_git_repo_and_compatibility_advisories() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());

    let workspace = TempDir::new().expect("workspace");
    let init_cmd = format!(
        "init --name \"Advisory Site\" --preset minimal --path {}",
        workspace.path().display()
    );
    app.command(&init_cmd).await.assert_successful();

    // Initialize a real Git repo so `gix` inspects dirty state cleanly.
    let git_init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(workspace.path())
        .status()
        .expect("run git init");
    assert!(git_init.success());

    // Add stale CP override, custom shell, and `.env` advisory triggers.
    fs::create_dir_all(workspace.path().join("public/vendor/stoke-cp")).unwrap();
    fs::write(
        workspace.path().join("public/vendor/stoke-cp/manifest.json"),
        r#"{"resources/js/app.tsx":{"file":"assets/stale.js"}}"#,
    )
    .unwrap();
    fs::create_dir_all(workspace.path().join("resources/views")).unwrap();
    fs::write(
        workspace.path().join("resources/views/app.html"),
        "<!doctype html><html></html>",
    )
    .unwrap();
    fs::write(
        workspace.path().join(".env"),
        "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAPP_URL=https://advisory.test\nBROADCAST_CONNECTION=reverb\nREVERB_APP_ALLOWED_ORIGINS=*\n",
    )
    .unwrap();

    let cmd = format!(
        "upgrade --site-only --skip-migrations --skip-reindex --json --path {}",
        workspace.path().display()
    );
    let res = app.command(&cmd).await;
    res.assert_successful();
    let report: UpgradeReport = serde_json::from_str(res.output()).expect("valid JSON");
    assert!(report.ok);

    let git = report.git.as_ref().unwrap();
    assert!(git.is_repo);
    assert!(git.dirty);
    assert!(git.changed_count > 0);

    let codes: Vec<&str> = report.advisories.iter().map(|a| a.code.as_str()).collect();
    assert!(codes.contains(&"stale_cp_override"), "codes: {codes:?}");
    assert!(
        codes.contains(&"custom_cp_shell_override"),
        "codes: {codes:?}"
    );
    assert!(codes.contains(&"missing_app_locale"), "codes: {codes:?}");
    assert!(
        codes.contains(&"https_without_trusted_proxies"),
        "codes: {codes:?}"
    );
    assert!(codes.contains(&"reverb_wildcard_origin"), "codes: {codes:?}");
}

#[tokio::test]
async fn stoke_upgrade_rejects_non_workspace_directory_cleanly() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let empty_dir = TempDir::new().expect("empty dir");

    let cmd = format!(
        "upgrade --site-only --json --path {}",
        empty_dir.path().display()
    );
    let res = app.command(&cmd).await;
    res.assert_exit_code(1);

    let report: UpgradeReport = serde_json::from_str(res.output()).expect("valid error JSON");
    assert!(!report.ok);
    assert!(
        report
            .error
            .as_deref()
            .unwrap_or("")
            .contains("does not look like a Stoke CMS workspace")
    );
}

#[tokio::test]
async fn stoke_upgrade_no_backup_migrates_without_creating_backup_directory() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("workspace");

    let init_cmd = format!(
        "init --name \"No Backup Site\" --preset minimal --path {}",
        workspace.path().display()
    );
    app.command(&init_cmd).await.assert_successful();

    // Pre-create an empty SQLite file so backup would normally run unless `--no-backup` is passed.
    let sqlite_path = workspace.path().join("storage/stoke.sqlite");
    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    let _ = SqliteConnection::open(&sqlite_path).expect("create sqlite");

    let cmd = format!(
        "upgrade --site-only --no-backup --json --path {}",
        workspace.path().display()
    );
    let res = app.command(&cmd).await;
    res.assert_successful();
    let report: UpgradeReport = serde_json::from_str(res.output()).expect("valid JSON");
    assert!(report.ok);
    assert_eq!(report.backup.as_ref().unwrap().status, BackupStatus::Skipped);
    assert_eq!(
        report.migrations.as_ref().unwrap().status,
        MigrationsStatus::Migrated
    );
    assert!(!workspace.path().join("storage/backups").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn stoke_binary_upgrade_json_output_stays_pure_even_without_app_key_and_with_stdout_logs() {
    let workspace = TempDir::new().expect("workspace");
    let stoke_bin = env!("CARGO_BIN_EXE_stoke");

    let init = std::process::Command::new(stoke_bin)
        .args(["init", "--name", "Subprocess Upgrade", "--preset", "minimal"])
        .current_dir(workspace.path())
        .env_remove("APP_KEY")
        .output()
        .expect("run stoke init");
    assert!(
        init.status.success(),
        "stoke init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // Strip APP_KEY from `.env` and set APP_ENV=production + LOG_CHANNEL=stdout to prove
    // `stoke upgrade` works keyless and keeps stdout 100% valid JSON.
    fs::write(
        workspace.path().join(".env"),
        "APP_ENV=production\nLOG_CHANNEL=stdout\nDB_CONNECTION=sqlite\nDB_DATABASE=storage/stoke.sqlite\n",
    )
    .unwrap();

    let out = std::process::Command::new(stoke_bin)
        .args(["upgrade", "--site-only", "--dry-run", "--json"])
        .current_dir(workspace.path())
        .env_remove("APP_KEY")
        .output()
        .expect("run stoke upgrade");
    assert!(
        out.status.success(),
        "stoke upgrade --dry-run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let report: UpgradeReport = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("expected pure JSON on stdout, got parse error {err}:\n{stdout}")
    });
    assert!(report.ok);
    assert!(report.dry_run);
    assert!(
        report
            .advisories
            .iter()
            .any(|a| a.code == "missing_app_key")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stoke_binary_upgrade_tolerates_broken_cwd_config_and_syncs_fts_without_dotenv() {
    let stoke_bin = env!("CARGO_BIN_EXE_stoke");

    // 1. Broken `config/stoke.yaml` in `cwd` must NOT panic: emits valid JSON error for `cwd`,
    //    and succeeds cleanly when `--path` targets a healthy site!
    let broken_dir = TempDir::new().expect("broken dir");
    fs::create_dir_all(broken_dir.path().join("config")).unwrap();
    fs::write(
        broken_dir.path().join("config/stoke.yaml"),
        "brand:\n  name: Broken\nlegacy_unknown_field: true\n",
    )
    .unwrap();

    let broken_out = std::process::Command::new(stoke_bin)
        .args(["upgrade", "--site-only", "--json"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke upgrade in broken dir");
    assert_eq!(broken_out.status.code(), Some(1));
    let broken_stdout = String::from_utf8(broken_out.stdout).expect("utf8 stdout");
    let broken_report: UpgradeReport = serde_json::from_str(&broken_stdout).unwrap_or_else(|e| {
        panic!("expected structured JSON error instead of panic ({e}):\n{broken_stdout}")
    });
    assert!(!broken_report.ok);
    assert!(
        broken_report
            .error
            .as_deref()
            .unwrap_or("")
            .contains("invalid Stoke config")
    );

    // 2. Site with `storage/stoke.sqlite` on disk and NO `.env` file must migrate AND sync
    //    `content_fts` (even when launched from a broken `cwd` or from inside the site itself).
    let site_dir = TempDir::new().expect("site dir");
    let init = std::process::Command::new(stoke_bin)
        .args(["init", "--name", "No Dotenv Site", "--preset", "minimal"])
        .current_dir(site_dir.path())
        .output()
        .expect("init site");
    assert!(init.status.success());
    fs::remove_file(site_dir.path().join(".env")).unwrap();
    let sqlite_path = site_dir.path().join("storage/stoke.sqlite");
    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    let _ = SqliteConnection::open(&sqlite_path).expect("create sqlite");

    // Run from inside `site_dir` (same workspace, no `.env`, `storage/stoke.sqlite` exists).
    let no_env_out = std::process::Command::new(stoke_bin)
        .args(["upgrade", "--site-only", "--json"])
        .current_dir(site_dir.path())
        .env_remove("DATABASE_URL")
        .env_remove("DB_CONNECTION")
        .env_remove("DB_DATABASE")
        .output()
        .expect("run stoke upgrade without .env");
    assert!(
        no_env_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&no_env_out.stdout),
        String::from_utf8_lossy(&no_env_out.stderr)
    );
    let no_env_report: UpgradeReport =
        serde_json::from_str(&String::from_utf8(no_env_out.stdout).unwrap()).expect("valid JSON");
    assert!(no_env_report.ok);
    assert_eq!(
        no_env_report.migrations.as_ref().unwrap().status,
        MigrationsStatus::Migrated
    );
    assert!(
        no_env_report.search.as_ref().unwrap().sql_fts_synced,
        "expected content_fts to sync when storage/stoke.sqlite exists without .env"
    );

    // Also verify running from `broken_dir` with `--path <site_dir>` succeeds without panicking.
    let cross_out = std::process::Command::new(stoke_bin)
        .args([
            "upgrade",
            "--site-only",
            "--dry-run",
            "--json",
            "--path",
            &site_dir.path().to_string_lossy(),
        ])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke upgrade --path from broken cwd");
    assert!(
        cross_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&cross_out.stdout),
        String::from_utf8_lossy(&cross_out.stderr)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn binary_self_update_verifies_sha256_smoke_tests_replaces_and_reexecs() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new().expect("temp dir");
    let exe_path = dir.path().join("stoke");
    fs::write(&exe_path, "#!/bin/sh\necho Stoke 0.3.0\n").unwrap();
    fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();

    let marker_path = dir.path().join("reexec_marker.txt");
    // Pre-swap `--version` smoke check MUST run with cleared env (e.g. `PATH` / secrets absent).
    let new_binary_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  if [ -n \"$APP_KEY\" ] || [ -n \"$GITHUB_TOKEN\" ] || [ -n \"$HOME\" ]; then\n    echo \"LEAKED_ENV\" >&2\n    exit 9\n  fi\n  echo \"Stoke 9.9.9\"\n  exit 0\nfi\nprintf '%s|%s|%s' \"$STOKE_UPGRADE_REEXEC_FROM\" \"$STOKE_UPGRADE_REEXEC_TO\" \"$*\" > \"{}\"\nexit 0\n",
        marker_path.display()
    );

    let target = "aarch64-apple-darwin";
    let tag = "v9.9.9";
    let asset_name = format!("stoke-{tag}-{target}.tar.gz");
    let tarball = build_tar_gz(&[(
        &format!("stoke-{tag}-{target}/stoke"),
        b'0',
        new_binary_script.as_bytes(),
    )]);
    let digest = hex::encode(Sha256::digest(&tarball));
    let checksums = format!("{digest}  {asset_name}\n");

    let api_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: tarball,
        checksums_body: Some(checksums),
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;

    // 1. Dry-run detects update without modifying binary.
    let dry_opts = BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: true,
        allow_downgrade: false,
        api_base: api_base.clone(),
        executable_path: exe_path.clone(),
    };
    let dry = check_or_update_binary(&dry_opts)
        .await
        .expect("dry-run check");
    assert_eq!(dry.report.status, BinaryUpgradeStatus::UpdateAvailable);
    assert!(!dry.should_reexec);
    assert!(fs::read_to_string(&exe_path).unwrap().contains("0.3.0"));

    // 2. Up-to-date check performs no download.
    let up_to_date = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "9.9.9".to_owned(),
        dry_run: false,
        ..dry_opts.clone()
    })
    .await
    .expect("up-to-date");
    assert_eq!(up_to_date.report.status, BinaryUpgradeStatus::UpToDate);
    assert!(!up_to_date.should_reexec);

    // 3. Real upgrade verifies checksum, runs `--version` smoke test, swaps binary, and re-execs.
    let updated = check_or_update_binary(&BinaryUpgradeOptions {
        dry_run: false,
        ..dry_opts
    })
    .await
    .expect("real binary upgrade");
    assert_eq!(updated.report.status, BinaryUpgradeStatus::Updated);
    assert!(updated.should_reexec);
    assert_eq!(updated.report.sha256.as_deref(), Some(digest.as_str()));
    assert!(fs::read_to_string(&exe_path).unwrap().contains("9.9.9"));

    let code = reexec_site_upgrade(&exe_path, &["--json".to_owned()], &updated.report)
        .await
        .expect("re-exec succeeds");
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(&marker_path).unwrap(),
        "0.3.0|9.9.9|upgrade --site-only --json"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn binary_self_update_fails_closed_on_bad_checksum_missing_manifest_and_smoke_mismatch() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new().expect("temp dir");
    let exe_path = dir.path().join("stoke");
    let original_bytes = "#!/bin/sh\necho Stoke 0.3.0\n";
    fs::write(&exe_path, original_bytes).unwrap();
    fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();

    let target = "aarch64-apple-darwin";
    let tag = "v9.9.9";
    let asset_name = format!("stoke-{tag}-{target}.tar.gz");
    let good_tarball = build_tar_gz(&[(
        &format!("stoke-{tag}-{target}/stoke"),
        b'0',
        b"#!/bin/sh\necho Stoke 9.9.9\n",
    )]);

    // 1. Tampered SHA256SUMS.txt fails closed.
    let bad_sum_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: good_tarball.clone(),
        checksums_body: Some(format!("{}  {asset_name}\n", "0".repeat(64))),
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;
    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: bad_sum_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("corrupt checksum must fail");
    assert!(err.contains("SHA-256 checksum mismatch"), "err: {err}");
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    // 2. Missing SHA256SUMS.txt asset fails closed.
    let no_sums_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: good_tarball.clone(),
        checksums_body: None,
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;
    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: no_sums_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("missing checksums must fail");
    assert!(err.contains("SHA256SUMS.txt"), "err: {err}");
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    // 3. Valid checksum, but extracted binary reports a substring-spoofed version (`19.9.9`
    //    contains `9.9.9`) -> fails strict pre-swap smoke test.
    let wrong_ver_tarball = build_tar_gz(&[(
        &format!("stoke-{tag}-{target}/stoke"),
        b'0',
        b"#!/bin/sh\necho Stoke 19.9.9\n",
    )]);
    let wrong_digest = hex::encode(Sha256::digest(&wrong_ver_tarball));
    let wrong_ver_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: wrong_ver_tarball,
        checksums_body: Some(format!("{wrong_digest}  {asset_name}\n")),
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;
    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: wrong_ver_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("substring version spoof must fail smoke check");
    assert!(err.contains("did not match expected version"), "err: {err}");
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    // 4. Untrusted third-party HTTPS download host fails closed.
    let good_digest = hex::encode(Sha256::digest(&good_tarball));
    let untrusted_host_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: good_tarball.clone(),
        checksums_body: Some(format!("{good_digest}  {asset_name}\n")),
        override_tarball_url: Some(format!("https://evil.example.com/{asset_name}")),
        redirect_tarball_to: None,
    }))
    .await;
    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: untrusted_host_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("untrusted asset host must fail closed");
    assert!(err.contains("untrusted release asset URL"), "err: {err}");
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    // 5. Redirect to untrusted third-party HTTPS host fails closed.
    let bad_redirect_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: good_tarball,
        checksums_body: Some(format!("{good_digest}  {asset_name}\n")),
        override_tarball_url: None,
        redirect_tarball_to: Some("https://evil.example.com/payload.tar.gz".to_owned()),
    }))
    .await;
    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: None,
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: bad_redirect_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("redirect to untrusted host must fail closed");
    assert!(
        err.contains("redirect") || err.contains("untrusted") || err.contains("failed to download"),
        "err: {err}"
    );
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    // 6. Downgrading via `--version` without `--binary-only` (`allow_downgrade: false`) fails
    //    fast before replacing the binary, while `allow_downgrade: true` succeeds without re-exec.
    let old_tag = "v0.2.0";
    let old_asset = format!("stoke-{old_tag}-{target}.tar.gz");
    let old_tarball = build_tar_gz(&[(
        &format!("stoke-{old_tag}-{target}/stoke"),
        b'0',
        b"#!/bin/sh\necho Stoke 0.2.0\n",
    )]);
    let old_digest = hex::encode(Sha256::digest(&old_tarball));
    let downgrade_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: old_tag.to_owned(),
        target: target.to_owned(),
        tarball_bytes: old_tarball,
        checksums_body: Some(format!("{old_digest}  {old_asset}\n")),
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;

    let err = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: Some("0.2.0".to_owned()),
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: false,
        api_base: downgrade_base.clone(),
        executable_path: exe_path.clone(),
    })
    .await
    .expect_err("downgrade without --binary-only must be refused");
    assert!(err.contains("--binary-only"), "err: {err}");
    assert_eq!(fs::read_to_string(&exe_path).unwrap(), original_bytes);

    let downgraded = check_or_update_binary(&BinaryUpgradeOptions {
        current_version: "0.3.0".to_owned(),
        target: target.to_owned(),
        requested_version: Some("0.2.0".to_owned()),
        include_prerelease: false,
        dry_run: false,
        allow_downgrade: true,
        api_base: downgrade_base,
        executable_path: exe_path.clone(),
    })
    .await
    .expect("downgrade with --binary-only must succeed");
    assert_eq!(downgraded.report.status, BinaryUpgradeStatus::Updated);
    assert!(!downgraded.should_reexec);
    assert!(fs::read_to_string(&exe_path).unwrap().contains("0.2.0"));
}

#[tokio::test]
async fn validate_fails_on_invalid_config_and_upgrade_propagates_dotenv_placeholders_and_json_version() {
    use stoke_core::scaffold::{ScaffoldFrontend, ScaffoldOptions, ScaffoldPreset, init_workspace};

    let stoke_bin = env!("CARGO_BIN_EXE_stoke");

    // 1. P1 #1: `stoke validate --json` (without `--path`) MUST fail (`exit 1`, `valid: false`)
    //    when `config/stoke.yaml` has schema/unknown-field/type errors (never silently succeed
    //    against fallback `StokeConfig::default()`).
    let broken_ws = TempDir::new().expect("broken workspace");
    init_workspace(
        broken_ws.path(),
        &ScaffoldOptions {
            name: "Broken Config Site".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::None,
            force: false,
        },
    )
    .expect("init broken workspace");
    fs::write(
        broken_ws.path().join("config/stoke.yaml"),
        "brand:\n  name: Broken\nunknown_invalid_top_level_key: true\n",
    )
    .expect("write invalid stoke.yaml");

    let val_out = std::process::Command::new(stoke_bin)
        .current_dir(broken_ws.path())
        .args(["validate", "--json"])
        .env("LOG_CHANNEL", "stdout")
        .output()
        .expect("run stoke validate --json");
    assert!(
        !val_out.status.success(),
        "stoke validate must exit non-zero on invalid config/stoke.yaml; stdout={}",
        String::from_utf8_lossy(&val_out.stdout)
    );
    let val_json: serde_json::Value = serde_json::from_slice(&val_out.stdout)
        .expect("stoke validate --json must emit valid JSON on invalid config");
    assert_eq!(val_json["valid"], serde_json::Value::Bool(false));

    // 2. P1 #5 & P1 #9: `stoke init` `.gitignore` ignores `/storage/backups/`, and `stoke upgrade`
    //    Steps 2, 7 (search reindex), and 8 (validate) succeed when `config/stoke.yaml` uses a
    //    required `${CUSTOM_BRAND_TITLE}` placeholder defined only in `<workspace>/.env`.
    let env_ws = TempDir::new().expect("env workspace");
    init_workspace(
        env_ws.path(),
        &ScaffoldOptions {
            name: "Env Placeholder Site".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::None,
            force: false,
        },
    )
    .expect("init env workspace");

    let gitignore = fs::read_to_string(env_ws.path().join(".gitignore")).expect("read .gitignore");
    assert!(
        gitignore.contains("/storage/backups/"),
        "starter .gitignore must exclude /storage/backups/: {gitignore}"
    );

    let cfg_path = env_ws.path().join("config/stoke.yaml");
    let updated_cfg = fs::read_to_string(&cfg_path)
        .unwrap()
        .replace("Env Placeholder Site", "${CUSTOM_BRAND_TITLE}");
    fs::write(&cfg_path, updated_cfg).unwrap();

    let env_path = env_ws.path().join(".env");
    let mut env_contents = fs::read_to_string(&env_path).unwrap();
    env_contents.push_str("\nCUSTOM_BRAND_TITLE=Env Resolved Journal\n");
    fs::write(&env_path, env_contents).unwrap();

    // Run from a separate cwd so process env does NOT contain CUSTOM_BRAND_TITLE.
    let runner_cwd = TempDir::new().expect("runner cwd");
    let upg_out = std::process::Command::new(stoke_bin)
        .current_dir(runner_cwd.path())
        .args([
            "upgrade",
            "--site-only",
            "--json",
            "--path",
            env_ws.path().to_str().unwrap(),
        ])
        .env_remove("CUSTOM_BRAND_TITLE")
        .env("LOG_CHANNEL", "stdout")
        .output()
        .expect("run stoke upgrade --site-only --json");
    let stdout_str = String::from_utf8_lossy(&upg_out.stdout);
    let stderr_str = String::from_utf8_lossy(&upg_out.stderr);
    assert!(
        upg_out.status.success(),
        "stoke upgrade with .env placeholder must succeed; stdout={stdout_str}\nstderr={stderr_str}"
    );
    let upg_report: UpgradeReport = serde_json::from_str(&stdout_str)
        .expect("upgrade --json output must be pure JSON");
    assert!(upg_report.ok);
    assert!(upg_report.validation.as_ref().unwrap().valid);

    // 3. P1 #8: `stoke upgrade --binary-only --dry-run --version v9.9.9 --json` with
    //    `LOG_CHANNEL=stdout` must still emit pure JSON on stdout.
    let target = app::console::upgrade::BUILD_TARGET;
    let fake_tar = build_tar_gz(&[(
        &format!("stoke-v9.9.9-{target}/stoke"),
        b'0',
        b"#!/bin/sh\necho Stoke 9.9.9\n",
    )]);
    let fake_digest = hex::encode(Sha256::digest(&fake_tar));
    let asset_name = format!("stoke-v9.9.9-{target}.tar.gz");
    let mock_base = spawn_mock_github_server(Arc::new(MockReleaseFixture {
        tag: "v9.9.9".to_owned(),
        target: target.to_owned(),
        tarball_bytes: fake_tar,
        checksums_body: Some(format!("{fake_digest}  {asset_name}\n")),
        override_tarball_url: None,
        redirect_tarball_to: None,
    }))
    .await;

    let ver_json_out = tokio::process::Command::new(stoke_bin)
        .current_dir(runner_cwd.path())
        .args([
            "upgrade",
            "--binary-only",
            "--dry-run",
            "--version",
            "v9.9.9",
            "--json",
        ])
        .env("STOKE_RELEASE_API_BASE", &mock_base)
        .env("LOG_CHANNEL", "stdout")
        .env("RUST_LOG", "info")
        .output()
        .await
        .expect("run stoke upgrade --version --json");
    let ver_stdout = String::from_utf8_lossy(&ver_json_out.stdout);
    let ver_stderr = String::from_utf8_lossy(&ver_json_out.stderr);
    assert!(
        ver_json_out.status.success(),
        "upgrade --version --json must succeed; stdout={ver_stdout}\nstderr={ver_stderr}"
    );
    let ver_report: UpgradeReport = serde_json::from_str(&ver_stdout)
        .expect("upgrade --version --json must emit pure JSON even with LOG_CHANNEL=stdout");
    assert_eq!(ver_report.binary.status, BinaryUpgradeStatus::UpdateAvailable);
    assert_eq!(ver_report.binary.target_version.as_deref(), Some("9.9.9"));
}

#[cfg(unix)]
#[tokio::test]
async fn unknown_config_key_reports_clean_error_without_panic_across_cli_commands() {
    let stoke_bin = env!("CARGO_BIN_EXE_stoke");
    let broken_dir = TempDir::new().expect("broken dir");
    fs::create_dir_all(broken_dir.path().join("config")).unwrap();
    fs::write(
        broken_dir.path().join("config/stoke.yaml"),
        "brand:\n  name: Future Site\ngit:\n  enabled: false\n  future_key: true\n",
    )
    .unwrap();
    fs::write(
        broken_dir.path().join(".env"),
        "APP_ENV=local\nAPP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nDB_CONNECTION=sqlite\nDB_DATABASE=storage/stoke.sqlite\nLOG_CHANNEL=stdout\n",
    )
    .unwrap();

    let assert_clean_unknown_key_error = |label: &str, out: &std::process::Output| {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{label}: expected non-zero exit code, got {:?}\nstdout={stdout}\nstderr={stderr}",
            out.status.code()
        );
        assert!(
            !stderr.contains("panicked at") && !stderr.contains("RUST_BACKTRACE"),
            "{label}: must not panic or print RUST_BACKTRACE\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(
            !stdout.contains("panicked at") && !stdout.contains("RUST_BACKTRACE"),
            "{label}: stdout must not contain panic text\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stderr.contains("config/stoke.yaml"),
            "{label}: stderr must name config/stoke.yaml\nstderr={stderr}"
        );
        assert!(
            stderr.contains("git.future_key"),
            "{label}: stderr must name git.future_key\nstderr={stderr}"
        );
        assert!(
            stderr.to_ascii_lowercase().contains("newer"),
            "{label}: stderr must mention newer Stoke version\nstderr={stderr}"
        );
        assert!(
            stderr.contains("stoke upgrade --binary-only"),
            "{label}: stderr must suggest `stoke upgrade --binary-only`\nstderr={stderr}"
        );
    };

    // 1. `stoke mcp` — ZERO non-JSON-RPC bytes on stdout, clean error on stderr.
    let mcp_out = std::process::Command::new(stoke_bin)
        .args(["mcp"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke mcp");
    assert_clean_unknown_key_error("stoke mcp", &mcp_out);
    assert!(
        mcp_out.stdout.is_empty(),
        "stoke mcp must never write anything to stdout on startup error, got: {:?}",
        String::from_utf8_lossy(&mcp_out.stdout)
    );

    // 2. `stoke build --static --out dist` (human stderr + --json stdout).
    let build_out = std::process::Command::new(stoke_bin)
        .args(["build", "--static", "--out", "dist"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke build");
    assert_clean_unknown_key_error("stoke build --static", &build_out);

    let build_json_out = std::process::Command::new(stoke_bin)
        .args(["build", "--static", "--out", "dist", "--json"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke build --json");
    assert!(!build_json_out.status.success());
    let build_json_stdout = String::from_utf8_lossy(&build_json_out.stdout);
    let build_report: app::console::BuildCommandReport =
        serde_json::from_str(&build_json_stdout).unwrap_or_else(|err| {
            panic!("stoke build --json must emit valid JSON ({err}):\n{build_json_stdout}")
        });
    assert!(!build_report.ok);
    let build_err = build_report.error.as_deref().unwrap_or("");
    assert!(build_err.contains("config/stoke.yaml"), "got: {build_err}");
    assert!(build_err.contains("git.future_key"), "got: {build_err}");
    assert!(
        build_err.contains("stoke upgrade --binary-only"),
        "got: {build_err}"
    );

    // 3. `stoke migrate --force`
    let migrate_out = std::process::Command::new(stoke_bin)
        .args(["migrate", "--force"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke migrate --force");
    assert_clean_unknown_key_error("stoke migrate --force", &migrate_out);

    // 4. `stoke serve` (fails before binding a port, no panic).
    let serve_out = std::process::Command::new(stoke_bin)
        .args(["serve", "--port", "0"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke serve");
    assert_clean_unknown_key_error("stoke serve", &serve_out);

    // 5. `stoke upgrade --site-only` (and `--json`) includes the `--binary-only` hint.
    let upgrade_out = std::process::Command::new(stoke_bin)
        .args(["upgrade", "--site-only"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke upgrade --site-only");
    assert_clean_unknown_key_error("stoke upgrade --site-only", &upgrade_out);

    let upgrade_json_out = std::process::Command::new(stoke_bin)
        .args(["upgrade", "--site-only", "--json"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke upgrade --site-only --json");
    assert!(!upgrade_json_out.status.success());
    let upg_report: UpgradeReport =
        serde_json::from_slice(&upgrade_json_out.stdout).expect("valid upgrade json");
    let upg_err = upg_report.error.as_deref().unwrap_or("");
    assert!(upg_err.contains("config/stoke.yaml"), "got: {upg_err}");
    assert!(upg_err.contains("git.future_key"), "got: {upg_err}");
    assert!(
        upg_err.contains("stoke upgrade --binary-only"),
        "got: {upg_err}"
    );

    // 6. `stoke validate` reports cleanly with key and hint.
    let validate_out = std::process::Command::new(stoke_bin)
        .args(["validate", "--json"])
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke validate --json");
    assert_eq!(validate_out.status.code(), Some(1));
    let val_report: app::console::ValidateCommandReport =
        serde_json::from_slice(&validate_out.stdout).expect("valid validate json");
    assert!(!val_report.valid);
    assert!(val_report.diagnostics.iter().any(|d| {
        d.file == "config/stoke.yaml"
            && d.message.contains("git.future_key")
            && d.fix_hint.contains("stoke upgrade --binary-only")
    }));

    // 7. `stoke build --static --path <healthy_dir>` works even when invoked from `broken_dir`.
    let healthy_dir = TempDir::new().expect("healthy dir");
    let init = std::process::Command::new(stoke_bin)
        .args(["init", "--name", "Healthy", "--preset", "minimal", "--frontend", "none"])
        .current_dir(healthy_dir.path())
        .output()
        .expect("init healthy dir");
    assert!(init.status.success());

    let cross_build = std::process::Command::new(stoke_bin)
        .args([
            "build",
            "--static",
            "--out",
            "dist",
            "--path",
            healthy_dir.path().to_str().unwrap(),
        ])
        .current_dir(broken_dir.path())
        .output()
        .expect("run cross-dir stoke build");
    assert!(
        cross_build.status.success(),
        "stoke build --path <healthy> should succeed from broken cwd; stdout={} stderr={}",
        String::from_utf8_lossy(&cross_build.stdout),
        String::from_utf8_lossy(&cross_build.stderr)
    );

    // 8. `stoke git:status --path <healthy_dir> --json` ALSO succeeds from `broken_dir` because
    //    `StokeCoreProvider::boot()` honors `has_explicit_workspace_path_arg`.
    let cross_git_status = std::process::Command::new(stoke_bin)
        .args([
            "git:status",
            "--json",
            "--path",
            healthy_dir.path().to_str().unwrap(),
        ])
        .current_dir(broken_dir.path())
        .output()
        .expect("run cross-dir stoke git:status");
    assert!(
        cross_git_status.status.success(),
        "stoke git:status --path <healthy> must succeed from broken cwd; stdout={} stderr={}",
        String::from_utf8_lossy(&cross_git_status.stdout),
        String::from_utf8_lossy(&cross_git_status.stderr)
    );

    // 9. `has_explicit_workspace_path_arg` only matches commands that accept workspace `--path`,
    //    not unrelated Laravel commands like `migrate --path`.
    assert!(app::console::has_explicit_workspace_path_arg([
        "stoke",
        "git:status",
        "--path",
        "/tmp/other",
    ]));
    assert!(!app::console::has_explicit_workspace_path_arg([
        "stoke",
        "migrate",
        "--path",
        "database/migrations",
    ]));

    // 10. Configs using `${ENV_VAR:-default}` inside enum fields must NOT be rejected by raw
    //     preflight before `.env` loads.
    let placeholder_dir = TempDir::new().expect("placeholder dir");
    let init_ph = std::process::Command::new(stoke_bin)
        .args(["init", "--name", "Placeholders", "--preset", "minimal", "--frontend", "none"])
        .current_dir(placeholder_dir.path())
        .output()
        .expect("init placeholder dir");
    assert!(init_ph.status.success());
    let ph_cfg = placeholder_dir.path().join("config/stoke.yaml");
    let existing = fs::read_to_string(&ph_cfg).unwrap();
    let updated = existing.replacen(
        "git:\n",
        "git:\n  push_mode: \"${TEST_PUSH_MODE:-direct}\"\n  auth:\n    method: \"${TEST_AUTH_METHOD:-none}\"\n",
        1,
    );
    assert_ne!(existing, updated, "expected scaffolded config/stoke.yaml to contain git:");
    fs::write(&ph_cfg, updated).unwrap();
    let ph_status = std::process::Command::new(stoke_bin)
        .args(["git:status", "--json"])
        .current_dir(placeholder_dir.path())
        .output()
        .expect("run git:status on enum placeholder config");
    assert!(
        ph_status.status.success(),
        "valid enum placeholder config must pass preflight; stdout={} stderr={}",
        String::from_utf8_lossy(&ph_status.stdout),
        String::from_utf8_lossy(&ph_status.stderr)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cli_update_notifier_prints_non_blocking_cached_notice_only_on_interactive_ttys() {
    use std::io::Read as _;
    use std::os::fd::{FromRawFd as _, OwnedFd};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    /// Runs `stoke` with `stdout` piped and `stderr` attached to a real Unix PTY so
    /// `std::io::stderr().is_terminal()` is genuinely `true` inside the child process.
    fn run_with_pty_stderr(
        bin: &str,
        cwd: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> (std::process::ExitStatus, String, String) {
        let mut master_raw: libc::c_int = -1;
        let mut slave_raw: libc::c_int = -1;
        // SAFETY: passing valid pointers for master/slave fds and null optional termios/winsize.
        let rc = unsafe {
            libc::openpty(
                &mut master_raw,
                &mut slave_raw,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());

        // SAFETY: `openpty` returned valid newly opened file descriptors.
        let mut master = unsafe { std::fs::File::from_raw_fd(master_raw) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

        let mut cmd = std::process::Command::new(bin);
        cmd.current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(slave));

        // Clear ambient CI / opt-out markers so the test behaves identically in GitHub Actions.
        for var in [
            "CI",
            "CONTINUOUS_INTEGRATION",
            "GITHUB_ACTIONS",
            "GITLAB_CI",
            "BUILDKITE",
            "CIRCLECI",
            "JENKINS_URL",
            "TF_BUILD",
            "STOKE_NO_UPDATE_NOTIFIER",
            "APP_ENV",
            "APP_KEY",
        ] {
            cmd.env_remove(var);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().expect("spawn stoke under PTY");
        // Drop the parent's `Stdio` slave fd (already moved into `cmd`) so `master` sees EOF when
        // the child exits.
        drop(cmd);

        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let stdout_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        });

        let mut pty_bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match master.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => pty_bytes.extend_from_slice(&chunk[..n]),
                // Linux PTYs return EIO once the slave end closes.
                Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => panic!("failed reading PTY master: {err}"),
            }
        }

        let status = child.wait().expect("wait stoke child");
        let stdout = stdout_handle.join().expect("join stdout reader");
        let stderr = String::from_utf8_lossy(&pty_bytes).into_owned();
        (status, stdout, stderr)
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        let body = r#"{"tag_name":"v99.9.9","draft":false,"prerelease":false}"#;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 2048];
            let _ = socket.read(&mut req_buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let api_base = format!("http://127.0.0.1:{}", addr.port());
    let stoke_bin = env!("CARGO_BIN_EXE_stoke");
    let xdg_dir = TempDir::new().expect("xdg cache dir");
    let cwd = TempDir::new().expect("cwd");
    let non_tty_site = TempDir::new().expect("non-tty site");
    let pty_site = TempDir::new().expect("pty site");
    let expected_header = format!(
        "Update available: Stoke v{} -> v99.9.9",
        env!("CARGO_PKG_VERSION")
    );

    // 1. Non-TTY piped `stoke init` makes ZERO network requests and emits NO update notice.
    let non_tty = tokio::process::Command::new(stoke_bin)
        .current_dir(cwd.path())
        .args([
            "init",
            "--name",
            "Piped Site",
            "--preset",
            "minimal",
            "--frontend",
            "none",
            "--path",
            non_tty_site.path().to_str().unwrap(),
        ])
        .env("XDG_CACHE_HOME", xdg_dir.path())
        .env("STOKE_RELEASE_API_BASE", &api_base)
        .env("NO_COLOR", "1")
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("STOKE_NO_UPDATE_NOTIFIER")
        .output()
        .await
        .expect("run non-tty stoke init");
    assert!(non_tty.status.success());
    assert_eq!(hits.load(Ordering::SeqCst), 0, "non-TTY must never hit API");
    assert!(!String::from_utf8_lossy(&non_tty.stderr).contains("Update available:"));
    assert!(!xdg_dir.path().join("stoke/update-check.json").exists());

    // 2. Interactive PTY `stoke init` runs non-blockingly, succeeds, warms cache, and prints notice.
    let bin_owned = stoke_bin.to_owned();
    let cwd_owned = cwd.path().to_path_buf();
    let xdg_owned = xdg_dir.path().to_path_buf();
    let pty_site_owned = pty_site.path().to_path_buf();
    let api_owned = api_base.clone();
    let (init_status, _init_stdout, init_stderr) = tokio::task::spawn_blocking(move || {
        let pty_site_str = pty_site_owned.to_str().unwrap().to_owned();
        let xdg_str = xdg_owned.to_str().unwrap().to_owned();
        run_with_pty_stderr(
            &bin_owned,
            &cwd_owned,
            &[
                "init",
                "--name",
                "PTY Site",
                "--preset",
                "minimal",
                "--frontend",
                "none",
                "--path",
                &pty_site_str,
            ],
            &[
                ("XDG_CACHE_HOME", &xdg_str),
                ("STOKE_RELEASE_API_BASE", &api_owned),
                ("NO_COLOR", "1"),
            ],
        )
    })
    .await
    .expect("join pty init");

    assert!(
        init_status.success(),
        "PTY stoke init must succeed; stderr={init_stderr}"
    );
    assert!(pty_site.path().join("config/stoke.yaml").is_file());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "first interactive run should check releases API once"
    );
    assert!(
        init_stderr.contains(&expected_header),
        "expected update notice on PTY stderr, got:\n{init_stderr}"
    );
    assert!(
        init_stderr.contains("new site directory"),
        "expected init-specific upgrade hint on PTY stderr, got:\n{init_stderr}"
    );
    assert!(xdg_dir.path().join("stoke/update-check.json").is_file());

    // 3. Subsequent interactive PTY `stoke --help` uses warm cache (0 extra hits) and prints notice.
    let bin_owned = stoke_bin.to_owned();
    let cwd_owned = cwd.path().to_path_buf();
    let xdg_owned = xdg_dir.path().to_path_buf();
    let api_owned = api_base.clone();
    let (help_status, help_stdout, help_stderr) = tokio::task::spawn_blocking(move || {
        let xdg_str = xdg_owned.to_str().unwrap().to_owned();
        run_with_pty_stderr(
            &bin_owned,
            &cwd_owned,
            &["--help"],
            &[
                ("XDG_CACHE_HOME", &xdg_str),
                ("STOKE_RELEASE_API_BASE", &api_owned),
                ("NO_COLOR", "1"),
            ],
        )
    })
    .await
    .expect("join pty help");
    assert!(help_status.success());
    assert!(help_stdout.contains("Usage: stoke [OPTIONS] <COMMAND>"));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "cached run must not hit releases API again"
    );
    assert!(
        help_stderr.contains(&expected_header),
        "expected cached notice on PTY --help stderr, got:\n{help_stderr}"
    );

    // 4. `STOKE_NO_UPDATE_NOTIFIER=1`, `CI=true`, and `--json` suppress notice even on a PTY.
    for (extra_args, extra_env) in [
        (vec!["--help"], Some(("STOKE_NO_UPDATE_NOTIFIER", "1"))),
        (vec!["--help"], Some(("CI", "true"))),
        (
            vec!["validate", "--json", "--path", pty_site.path().to_str().unwrap()],
            None,
        ),
    ] {
        let bin_owned = stoke_bin.to_owned();
        let cwd_owned = cwd.path().to_path_buf();
        let xdg_owned = xdg_dir.path().to_path_buf();
        let api_owned = api_base.clone();
        let owned_args: Vec<String> = extra_args.into_iter().map(str::to_owned).collect();
        let owned_env = extra_env.map(|(k, v)| (k.to_owned(), v.to_owned()));
        let (st, out, err) = tokio::task::spawn_blocking(move || {
            let xdg_str = xdg_owned.to_str().unwrap().to_owned();
            let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
            let mut envs = vec![
                ("XDG_CACHE_HOME", xdg_str.as_str()),
                ("STOKE_RELEASE_API_BASE", api_owned.as_str()),
                ("NO_COLOR", "1"),
            ];
            if let Some((ref k, ref v)) = owned_env {
                envs.push((k.as_str(), v.as_str()));
            }
            run_with_pty_stderr(&bin_owned, &cwd_owned, &arg_refs, &envs)
        })
        .await
        .expect("join suppressed pty run");

        assert!(st.success(), "suppressed command failed: err={err}");
        assert!(
            !err.contains("Update available:"),
            "update notice must be suppressed, got stderr:\n{err}"
        );
        if out.trim_start().starts_with('{') {
            let parsed: serde_json::Value =
                serde_json::from_str(&out).expect("validate --json must stay pure JSON");
            assert_eq!(parsed["valid"], serde_json::Value::Bool(true));
        }
    }

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn stoke_lock_lifecycle_version_command_upgrade_and_validate_end_to_end() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let current = env!("CARGO_PKG_VERSION");

    // 1. Fresh `stoke init` creates `stoke.lock` matching the running binary, passes
    //    `stoke version --check --json`, and keeps `--force` non-destructive to locked addons.
    let workspace = TempDir::new().expect("workspace");
    app.command(&format!(
        "init --name \"Lockfile Site\" --preset minimal --path {}",
        workspace.path().display()
    ))
    .await
    .assert_successful();

    let lock_path = workspace.path().join(LOCKFILE_FILENAME);
    assert!(lock_path.is_file(), "stoke init must create stoke.lock");

    let ver_res = app
        .command(&format!(
            "version --check --json --path {}",
            workspace.path().display()
        ))
        .await;
    ver_res.assert_successful();
    let ver_report: VersionReport =
        serde_json::from_str(ver_res.output()).expect("valid version JSON");
    assert!(ver_report.ok);
    assert_eq!(ver_report.binary_version, current);
    assert_eq!(ver_report.site_version.as_deref(), Some(current));
    assert_eq!(ver_report.status, VersionSyncStatus::Matches);
    assert!(ver_report.addons.is_empty());

    // 2. Legacy workspace missing `stoke.lock`: `stoke version --check` fails,
    //    `stoke upgrade --dry-run` reports `would_create`, and `stoke upgrade --site-only` creates it.
    fs::remove_file(&lock_path).unwrap();

    let missing_ver = app
        .command(&format!(
            "version --check --json --path {}",
            workspace.path().display()
        ))
        .await;
    missing_ver.assert_exit_code(1);
    let missing_report: VersionReport =
        serde_json::from_str(missing_ver.output()).expect("missing lockfile JSON");
    assert!(!missing_report.ok);
    assert_eq!(missing_report.status, VersionSyncStatus::MissingLockfile);

    let dry_missing = app
        .command(&format!(
            "upgrade --site-only --dry-run --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    dry_missing.assert_successful();
    let dry_missing_report: UpgradeReport =
        serde_json::from_str(dry_missing.output()).expect("dry-run missing lockfile JSON");
    assert!(dry_missing_report.updates_available);
    assert_eq!(
        dry_missing_report.lockfile.as_ref().unwrap().status,
        LockfileUpgradeStatus::WouldCreate
    );
    assert!(!lock_path.exists(), "dry-run must not write stoke.lock");

    let apply_create = app
        .command(&format!(
            "upgrade --site-only --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    apply_create.assert_successful();
    let apply_create_report: UpgradeReport =
        serde_json::from_str(apply_create.output()).expect("create lockfile JSON");
    assert_eq!(
        apply_create_report.lockfile.as_ref().unwrap().status,
        LockfileUpgradeStatus::Created
    );
    assert!(lock_path.is_file());

    // 3. Site on an older Stoke version with forward-compatible locked addons & extensions:
    //    - `stoke version --check` exits 1 (`site_older` + incompatible addon)
    //    - `stoke validate --strict` emits lockfile warnings
    //    - `stoke init --force` preserves addons while refreshing stoke.version
    //    - `stoke upgrade --site-only` advances stoke.version, preserves addons/extra verbatim,
    //      and emits `addon_stoke_version_incompatible` + `lockfile_constraint_mismatch` advisories.
    let older_lock_yaml = r#"lockfile_version: 1
stoke:
  version: 0.4.0
  constraint: "^0.3"
  future_stoke_meta: kept
addons:
  reachweb/easy-forms:
    version: 1.0.0
    constraint: "^1.0"
    stoke: ">=0.4.0, <1.0.0"
    source:
      type: git
      url: https://github.com/reachweb/easy-forms.git
      reference: v1.0.0
      commit: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b
    install_mode: mounted
    frontend:
      npm: "@reachweb/easy-forms"
      css: "@reachweb/easy-forms/forms.css"
    files:
      - templates/vendor/easy-forms/form.html
    future_addon_flag: true
  reachweb/stoke-filters:
    version: 2.0.0
    stoke: ">=9.0.0"
    source:
      type: npm
      package: "@reachweb/stoke-filters"
future_section:
  keep: yes-as-string
"#;
    fs::write(&lock_path, older_lock_yaml).unwrap();

    // `stoke version --check --json` reports site_older + both addons + 1 incompatible addon.
    let older_ver = app
        .command(&format!(
            "version --check --json --path {}",
            workspace.path().display()
        ))
        .await;
    older_ver.assert_exit_code(1);
    let older_ver_report: VersionReport =
        serde_json::from_str(older_ver.output()).expect("older version JSON");
    assert_eq!(
        older_ver_report.status,
        VersionSyncStatus::SiteOlder,
        "unexpected version report: {older_ver_report:?}"
    );
    assert_eq!(older_ver_report.site_version.as_deref(), Some("0.4.0"));
    assert_eq!(older_ver_report.constraint_satisfied, Some(false));
    assert_eq!(older_ver_report.addons.len(), 2);
    assert_eq!(older_ver_report.incompatible_addons.len(), 1);
    assert_eq!(
        older_ver_report.incompatible_addons[0].addon,
        "reachweb/stoke-filters"
    );

    // `stoke validate --strict --json` catches the older lockfile + constraint + incompatible addon.
    let val_strict = app
        .command(&format!(
            "validate --strict --skip-links --json --path {}",
            workspace.path().display()
        ))
        .await;
    val_strict.assert_exit_code(1);
    let val_json: serde_json::Value =
        serde_json::from_str(val_strict.output()).expect("validate JSON");
    let rules: Vec<&str> = val_json["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["rule"].as_str())
        .collect();
    assert!(rules.contains(&"lockfile_site_older"), "rules: {rules:?}");
    assert!(
        rules.contains(&"lockfile_constraint_mismatch"),
        "rules: {rules:?}"
    );
    assert!(
        rules.contains(&"lockfile_addon_incompatible"),
        "rules: {rules:?}"
    );

    // `stoke upgrade --site-only` advances stoke.version while preserving addons & extra fields.
    let upgrade_res = app
        .command(&format!(
            "upgrade --site-only --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    upgrade_res.assert_successful();
    let upgrade_report: UpgradeReport =
        serde_json::from_str(upgrade_res.output()).expect("upgrade lockfile JSON");
    let lock_rep = upgrade_report.lockfile.as_ref().unwrap();
    assert_eq!(lock_rep.status, LockfileUpgradeStatus::Updated);
    assert_eq!(lock_rep.previous_version.as_deref(), Some("0.4.0"));
    assert_eq!(lock_rep.target_version, current);
    assert_eq!(lock_rep.addon_count, 2);
    assert_eq!(lock_rep.incompatible_addons.len(), 1);
    let adv_codes: Vec<&str> = upgrade_report
        .advisories
        .iter()
        .map(|a| a.code.as_str())
        .collect();
    assert!(
        adv_codes.contains(&"lockfile_constraint_mismatch"),
        "adv_codes: {adv_codes:?}"
    );
    assert!(
        adv_codes.contains(&"addon_stoke_version_incompatible"),
        "adv_codes: {adv_codes:?}"
    );

    let reloaded = StokeLockfile::load_from_workspace(workspace.path())
        .expect("reload stoke.lock")
        .expect("stoke.lock exists");
    assert_eq!(reloaded.stoke.version, current);
    assert_eq!(reloaded.stoke.constraint.as_deref(), Some("^0.3"));
    assert_eq!(
        reloaded.stoke.extra.get("future_stoke_meta"),
        Some(&serde_json::json!("kept"))
    );
    assert_eq!(
        reloaded.extra.get("future_section"),
        Some(&serde_json::json!({ "keep": "yes-as-string" }))
    );
    assert_eq!(reloaded.addons.len(), 2);
    assert_eq!(
        reloaded.addons["reachweb/easy-forms"]
            .extra
            .get("future_addon_flag"),
        Some(&serde_json::json!(true))
    );

    // `stoke init --force` also preserves locked addons and extra fields.
    app.command(&format!(
        "init --name \"Lockfile Site\" --preset minimal --force --path {}",
        workspace.path().display()
    ))
    .await
    .assert_successful();
    let after_force = StokeLockfile::load_from_workspace(workspace.path())
        .expect("reload after init --force")
        .expect("stoke.lock exists");
    assert_eq!(after_force.addons.len(), 2);
    assert_eq!(after_force.extra, reloaded.extra);

    // 4. Site pinned to a NEWER Stoke version (`9.9.9`): `stoke upgrade --site-only` fails closed
    //    without downgrading `stoke.lock` or creating backups/mutations.
    let newer_lock = StokeLockfile::for_version("9.9.9").unwrap();
    newer_lock.write_to_workspace(workspace.path()).unwrap();

    let blocked = app
        .command(&format!(
            "upgrade --site-only --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    blocked.assert_exit_code(1);
    let blocked_report: UpgradeReport =
        serde_json::from_str(blocked.output()).expect("blocked upgrade JSON");
    assert!(!blocked_report.ok);
    assert!(
        blocked_report
            .error
            .as_deref()
            .unwrap_or("")
            .contains("newer than the installed binary"),
        "expected newer-site guard error, got: {:?}",
        blocked_report.error
    );
    let still_newer = StokeLockfile::load_from_workspace(workspace.path())
        .unwrap()
        .unwrap();
    assert_eq!(still_newer.stoke.version, "9.9.9");

    // 5. Unsupported future `lockfile_version: 2`: fails closed in `version`, `validate`, `upgrade`,
    //    and `init --force` (never clobbering the v2 lockfile).
    let v2_lock_yaml = "lockfile_version: 2\nstoke:\n  version: 2.0.0\n";
    fs::write(&lock_path, v2_lock_yaml).unwrap();
    let v2_ver = app
        .command(&format!(
            "version --json --path {}",
            workspace.path().display()
        ))
        .await;
    v2_ver.assert_exit_code(1);
    let v2_ver_report: VersionReport = serde_json::from_str(v2_ver.output()).unwrap();
    assert_eq!(v2_ver_report.status, VersionSyncStatus::InvalidLockfile);
    assert!(
        v2_ver_report
            .error
            .as_deref()
            .unwrap_or("")
            .contains("stoke upgrade --binary-only")
    );

    let v2_upg = app
        .command(&format!(
            "upgrade --site-only --json --path {}",
            workspace.path().display()
        ))
        .await;
    v2_upg.assert_exit_code(1);

    let v2_init_force = app
        .command(&format!(
            "init --name \"Lockfile Site\" --preset minimal --force --path {}",
            workspace.path().display()
        ))
        .await;
    v2_init_force.assert_exit_code(1);
    assert_eq!(
        fs::read_to_string(&lock_path).unwrap(),
        v2_lock_yaml,
        "init --force must not overwrite future lockfile_version"
    );

    let v2_val = app
        .command(&format!(
            "validate --skip-links --json --path {}",
            workspace.path().display()
        ))
        .await;
    v2_val.assert_exit_code(1);
    let v2_val_json: serde_json::Value = serde_json::from_str(v2_val.output()).unwrap();
    assert_eq!(v2_val_json["valid"], serde_json::Value::Bool(false));

    // 5b. Clean site with an older `stoke.lock`: `--site-only --dry-run --strict` succeeds
    //     (reconciling the pending `lockfile_site_older` warning), while `--check --strict`
    //     still exits 1 because `updates_available` is true.
    StokeLockfile::for_version("0.4.0")
        .unwrap()
        .write_to_workspace(workspace.path())
        .unwrap();
    let dry_strict = app
        .command(&format!(
            "upgrade --site-only --dry-run --strict --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    dry_strict.assert_successful();
    let dry_strict_report: UpgradeReport =
        serde_json::from_str(dry_strict.output()).expect("dry-run strict JSON");
    assert!(dry_strict_report.ok);
    assert!(dry_strict_report.updates_available);
    assert_eq!(
        dry_strict_report.lockfile.as_ref().unwrap().status,
        LockfileUpgradeStatus::WouldUpdate
    );
    assert!(dry_strict_report.validation.as_ref().unwrap().valid);

    let check_strict = app
        .command(&format!(
            "upgrade --site-only --check --strict --skip-migrations --skip-reindex --json --path {}",
            workspace.path().display()
        ))
        .await;
    check_strict.assert_exit_code(1);
    let check_strict_report: UpgradeReport =
        serde_json::from_str(check_strict.output()).expect("check strict JSON");
    assert!(!check_strict_report.ok);
    assert!(check_strict_report.updates_available);

    // 6. `.gitignore` accidentally ignoring `stoke.lock` triggers `lockfile_gitignored` advisory.
    StokeLockfile::for_current_version()
        .write_to_workspace(workspace.path())
        .unwrap();
    let git_init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(workspace.path())
        .status();
    if git_init.is_ok_and(|s| s.success()) {
        let mut gi = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
        gi.push_str("\nstoke.lock\n");
        fs::write(workspace.path().join(".gitignore"), gi).unwrap();

        let gi_res = app
            .command(&format!(
                "upgrade --site-only --dry-run --skip-migrations --skip-reindex --json --path {}",
                workspace.path().display()
            ))
            .await;
        gi_res.assert_successful();
        let gi_report: UpgradeReport = serde_json::from_str(gi_res.output()).unwrap();
        assert!(
            gi_report
                .advisories
                .iter()
                .any(|a| a.code == "lockfile_gitignored"),
            "expected lockfile_gitignored advisory, got: {:?}",
            gi_report.advisories
        );
    }
}

#[tokio::test]
async fn stoke_version_cli_binary_works_keyless_with_pure_json_stdout() {
    let bin = env!("CARGO_BIN_EXE_stoke");
    let workspace = TempDir::new().expect("workspace");

    // Initialize workspace via the compiled binary.
    let init = std::process::Command::new(bin)
        .args([
            "init",
            "--name",
            "Binary Version Site",
            "--path",
            workspace.path().to_str().unwrap(),
        ])
        .env_remove("APP_KEY")
        .env("STOKE_NO_UPDATE_NOTIFIER", "1")
        .output()
        .expect("run stoke init");
    assert!(
        init.status.success(),
        "stoke init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // `stoke version --check --json` works keyless even with `LOG_CHANNEL=stdout` and emits pure JSON.
    let ver = std::process::Command::new(bin)
        .args([
            "version",
            "--check",
            "--json",
            "--path",
            workspace.path().to_str().unwrap(),
        ])
        .env_remove("APP_KEY")
        .env("LOG_CHANNEL", "stdout")
        .env("STOKE_NO_UPDATE_NOTIFIER", "1")
        .output()
        .expect("run stoke version --check --json");
    assert!(
        ver.status.success(),
        "stoke version failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ver.stdout),
        String::from_utf8_lossy(&ver.stderr)
    );
    let parsed: VersionReport = serde_json::from_str(&String::from_utf8_lossy(&ver.stdout))
        .expect("stoke version --json must emit pure JSON");
    assert!(parsed.ok);
    assert_eq!(parsed.status, VersionSyncStatus::Matches);
    assert_eq!(parsed.site_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
}
