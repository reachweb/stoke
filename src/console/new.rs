//! `stoke new [NAME] [--site-name <NAME>] [--preset minimal|editorial|agency] [--frontend vite|none]`
//! interactive project creator command.
//!
//! Guides the user through creating a brand-new Stoke CMS project in a fresh directory:
//! 1. Validates the target folder (creates it if missing, uses it if empty, aborts if non-empty
//!    or not a directory).
//! 2. Prompts for the website display name (defaulting to a humanized version of the folder name).
//! 3. Explains each starter preset (`minimal`, `editorial`, `agency`) and prompts for selection.
//! 4. Asks whether to create an initial super-admin account and, if accepted, prompts for name,
//!    email, and masked password.
//! 5. Scaffolds the workspace, runs operational SQLite migrations, creates the admin user (when
//!    requested), runs `stoke validate`, and prints next steps.

use std::fmt;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};
use laravel::console::{Choice, Console, PromptError, clap};
use laravel::db;
use laravel::model::create;
use stoke_core::scaffold::{ScaffoldFrontend, ScaffoldOptions, ScaffoldPreset, init_workspace};

use crate::console::user::{is_valid_email, validate_password, validate_user_name};
use crate::console::validate::run_workspace_validation;
use crate::console::workspace_db::{ScopedDatabaseConnection, external_workspace_connection_name};
use crate::models::{AuditLog, User};

/// Interactive CLI command creating a new Stoke CMS project in a target directory.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "new",
    alias = "stoke:new",
    about = "Create a new Stoke CMS project interactively in a fresh directory"
)]
pub struct NewCommand {
    /// Target directory name or path (created if missing, used if empty, aborted if non-empty).
    pub name: Option<String>,

    /// Website display name written into config/stoke.yaml, globals, homepage, and AGENTS.md.
    #[arg(long)]
    pub site_name: Option<String>,

    /// Starter preset (minimal, editorial, or agency).
    #[arg(long)]
    pub preset: Option<String>,

    /// Public frontend toolchain (vite for Vite+ + Tailwind CSS v4 + vanilla JS, or none for static CSS).
    #[arg(long, default_value = "vite")]
    pub frontend: String,

    /// Skip creating an initial admin account without prompting.
    #[arg(
        long,
        conflicts_with_all = ["admin_name", "admin_email", "admin_password"]
    )]
    pub no_admin: bool,

    /// Initial super-admin display name (implies creating an admin account).
    #[arg(long)]
    pub admin_name: Option<String>,

    /// Initial super-admin email address (implies creating an admin account).
    #[arg(long)]
    pub admin_email: Option<String>,

    /// Initial super-admin password (minimum 12 characters; omit to enter via masked prompt).
    #[arg(long)]
    pub admin_password: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetDirState {
    WillCreate,
    ExistingEmpty,
}

#[derive(Clone)]
struct AdminDraft {
    name: String,
    email: String,
    password: String,
}

impl fmt::Debug for AdminDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminDraft")
            .field("name", &self.name)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

struct CreatedAdmin {
    id: i64,
    name: String,
    email: String,
}

#[laravel::console::command]
impl NewCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        // 1. Validate explicit CLI flags up front before prompting or touching the filesystem.
        let frontend: ScaffoldFrontend = match self.frontend.parse() {
            Ok(f) => f,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let explicit_preset: Option<ScaffoldPreset> = match self.preset {
            Some(raw) => match raw.parse() {
                Ok(p) => Some(p),
                Err(err) => {
                    console.error(err);
                    return Ok(1);
                }
            },
            None => None,
        };

        let explicit_site_name = match self.site_name {
            Some(raw) => match validate_site_name(&raw) {
                Ok(clean) => Some(clean),
                Err(err) => {
                    console.error(err);
                    return Ok(1);
                }
            },
            None => None,
        };

        let explicit_admin_name = match self.admin_name {
            Some(raw) => match validate_user_name(&raw) {
                Ok(clean) => Some(clean),
                Err(err) => {
                    console.error(err);
                    return Ok(1);
                }
            },
            None => None,
        };

        let explicit_admin_email = match self.admin_email {
            Some(raw) => {
                let normalized = raw.trim().to_ascii_lowercase();
                if !is_valid_email(&normalized) {
                    console.error(format!("Invalid email address '{normalized}'."));
                    return Ok(1);
                }
                Some(normalized)
            }
            None => None,
        };

        let explicit_admin_password = match self.admin_password {
            Some(pw) => {
                if let Err(err) = validate_password(&pw) {
                    console.error(err);
                    return Ok(1);
                }
                Some(pw)
            }
            None => None,
        };

        let cwd = std::env::current_dir().map_err(|err| {
            std::io::Error::other(format!("failed to determine current directory: {err}"))
        })?;

        // 2. Resolve and verify the target folder BEFORE asking remaining questions so non-empty
        //    directories abort immediately.
        let raw_dir = match self.name {
            Some(raw) => {
                if let Err(err) = validate_dir_input(&raw) {
                    console.error(err);
                    return Ok(1);
                }
                raw.trim().to_owned()
            }
            None => {
                let cwd_for_validator = cwd.clone();
                match console
                    .ask("Project directory")
                    .placeholder("my-stoke-site")
                    .required(true)
                    .validate(move |value: &String| {
                        validate_dir_input(value)?;
                        let resolved = resolve_target_path(&cwd_for_validator, value.trim());
                        validate_target_directory(&resolved).map(|_| ())
                    })
                    .await
                {
                    Ok(raw) => raw.trim().to_owned(),
                    Err(PromptError::NonInteractive(_)) => {
                        console.error(
                            "Missing project directory name. Run `stoke new <name>`.",
                        );
                        return Ok(1);
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        };

        let target_dir = resolve_target_path(&cwd, &raw_dir);
        if let Err(err) = validate_target_directory(&target_dir) {
            console.error(err);
            return Ok(1);
        }

        // 3. Ask for the website display name.
        let site_name = match explicit_site_name {
            Some(name) => name,
            None => {
                let default_name = derive_default_site_name(&target_dir);
                match console
                    .ask("What is the name of your website?")
                    .default(default_name)
                    .required(true)
                    .validate(|value: &String| validate_site_name(value).map(|_| ()))
                    .await
                {
                    Ok(answer) => answer.trim().to_owned(),
                    Err(err) => return Err(err.into()),
                }
            }
        };

        // 4. Explain each preset and ask the user to choose one (before admin setup).
        let preset = match explicit_preset {
            Some(p) => p,
            None => {
                console.note("Starter presets", format_preset_overview());
                let choices: Vec<Choice<ScaffoldPreset>> = ScaffoldPreset::ALL
                    .into_iter()
                    .map(|p| Choice::new(p, p.title()).hint(p.description()))
                    .collect();
                console
                    .choice("Which starter preset would you like to use?", choices)
                    .default(ScaffoldPreset::Minimal)
                    .await?
            }
        };

        // 5. Optionally collect admin account credentials.
        let has_explicit_admin_flag = explicit_admin_name.is_some()
            || explicit_admin_email.is_some()
            || explicit_admin_password.is_some();

        let wants_admin = if self.no_admin {
            false
        } else if has_explicit_admin_flag {
            true
        } else {
            let default_yes = console.is_interactive();
            console
                .confirm("Would you like to create an admin account?")
                .default(default_yes)
                .await?
        };

        let admin_draft = if wants_admin {
            let admin_name = match explicit_admin_name {
                Some(name) => name,
                None => match console
                    .ask("Admin name")
                    .placeholder("Ada Lovelace")
                    .required(true)
                    .validate(|value: &String| validate_user_name(value).map(|_| ()))
                    .await
                {
                    Ok(raw) => raw.trim().to_owned(),
                    Err(PromptError::NonInteractive(_)) => {
                        console.error(
                            "Missing '--admin-name' in non-interactive mode (or pass '--no-admin').",
                        );
                        return Ok(1);
                    }
                    Err(err) => return Err(err.into()),
                },
            };

            let admin_email = match explicit_admin_email {
                Some(email) => email,
                None => match console
                    .ask("Admin email")
                    .placeholder("admin@example.com")
                    .required(true)
                    .validate(|value: &String| {
                        let normalized = value.trim().to_ascii_lowercase();
                        if is_valid_email(&normalized) {
                            Ok(())
                        } else {
                            Err("Enter a valid email address (e.g. admin@example.com).")
                        }
                    })
                    .await
                {
                    Ok(raw) => raw.trim().to_ascii_lowercase(),
                    Err(PromptError::NonInteractive(_)) => {
                        console.error(
                            "Missing '--admin-email' in non-interactive mode (or pass '--no-admin').",
                        );
                        return Ok(1);
                    }
                    Err(err) => return Err(err.into()),
                },
            };

            let admin_password = match explicit_admin_password {
                Some(pw) => pw,
                None => match console
                    .password("Admin password")
                    .required(true)
                    .validate(|value: &String| validate_password(value))
                    .await
                {
                    Ok(pw) => pw,
                    Err(PromptError::NonInteractive(_)) => {
                        console.error(
                            "Missing '--admin-password' in non-interactive mode (or pass '--no-admin').",
                        );
                        return Ok(1);
                    }
                    Err(err) => return Err(err.into()),
                },
            };

            Some(AdminDraft {
                name: admin_name,
                email: admin_email,
                password: admin_password,
            })
        } else {
            None
        };

        // 6. Re-check target folder right before creating/writing to guard against TOCTOU races.
        let dir_state = match validate_target_directory(&target_dir) {
            Ok(state) => state,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        if dir_state == TargetDirState::WillCreate {
            console.step(format!("Creating directory {}...", target_dir.display()));
            if let Err(err) = std::fs::create_dir_all(&target_dir) {
                console.error(format!(
                    "Failed to create directory '{}': {err}",
                    target_dir.display()
                ));
                return Ok(1);
            }
        }

        // 7. Scaffold starter workspace files, skills, and local `.env`.
        console.step(format!(
            "Scaffolding '{}' (preset: {}, frontend: {})...",
            site_name, preset, frontend
        ));
        let options = ScaffoldOptions {
            name: site_name.clone(),
            preset,
            frontend,
            force: false,
        };
        let report = match init_workspace(&target_dir, &options) {
            Ok(r) => r,
            Err(err) => {
                console.error(format!("stoke new failed while scaffolding: {err}"));
                return Ok(1);
            }
        };

        // 8. Run SQLite migrations and optionally create the initial super-admin account.
        if admin_draft.is_some() {
            console.step("Running database migrations and creating admin account...");
        } else {
            console.step("Running database migrations...");
        }

        let created_admin = match setup_workspace_database(&target_dir, admin_draft.as_ref()).await
        {
            Ok(admin) => admin,
            Err(err) => {
                console.error(format!("stoke new failed during database setup: {err}"));
                return Ok(1);
            }
        };

        // 9. Validate the newly created workspace.
        let validation = run_workspace_validation(&target_dir, false, false).await;
        if !validation.valid {
            console.error(format!(
                "Automatic stoke validate FAILED ({} errors, {} warnings):",
                validation.error_count, validation.warning_count
            ));
            for diag in &validation.diagnostics {
                console.error(format!(
                    "  [{:?}] {} ({}): {}",
                    diag.severity, diag.file, diag.rule, diag.message
                ));
            }
            return Ok(1);
        }

        console.success(format!(
            "Created Stoke project '{}' at {} ({} files, {} routes validated).",
            site_name,
            target_dir.display(),
            report.created.len(),
            validation.checked_routes
        ));

        if let Some(admin) = &created_admin {
            console.info(format!(
                "Created super-admin account '{}' <{}> (id={}).",
                admin.name, admin.email, admin.id
            ));
        }

        let next_steps = format_next_steps(&raw_dir, frontend, created_admin.is_some());
        console.note("Next steps", next_steps);

        Ok(0)
    }
}

fn validate_dir_input(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Project directory name must not be empty.".to_owned());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Project directory name must not contain control characters.".to_owned());
    }
    Ok(())
}

fn validate_site_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Website name must not be empty.".to_owned());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Website name must not contain control characters.".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn resolve_target_path(cwd: &Path, raw_dir: &str) -> PathBuf {
    let path = Path::new(raw_dir);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn validate_target_directory(target_dir: &Path) -> Result<TargetDirState, String> {
    match std::fs::symlink_metadata(target_dir) {
        Ok(sym_meta) => {
            if sym_meta.file_type().is_symlink() {
                match std::fs::metadata(target_dir) {
                    Ok(meta) if meta.is_dir() => ensure_dir_is_empty(target_dir),
                    Ok(_) => Err(format!(
                        "Target path '{}' already exists and is not a directory.",
                        target_dir.display()
                    )),
                    Err(err) if err.kind() == ErrorKind::NotFound => Err(format!(
                        "Target path '{}' already exists as a broken symlink.",
                        target_dir.display()
                    )),
                    Err(err) => Err(format!(
                        "Cannot inspect target path '{}': {err}",
                        target_dir.display()
                    )),
                }
            } else if sym_meta.is_dir() {
                ensure_dir_is_empty(target_dir)
            } else {
                Err(format!(
                    "Target path '{}' already exists and is not a directory.",
                    target_dir.display()
                ))
            }
        }
        Err(err) if err.kind() == ErrorKind::NotADirectory => Err(format!(
            "Cannot create directory '{}': a parent path is not a directory.",
            target_dir.display()
        )),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            // Walk ancestors to catch non-directory parents (e.g. `existing_file/sub`) up front.
            let mut ancestor = target_dir.parent();
            while let Some(dir) = ancestor {
                if dir.as_os_str().is_empty() {
                    break;
                }
                match std::fs::metadata(dir) {
                    Ok(meta) => {
                        if !meta.is_dir() {
                            return Err(format!(
                                "Cannot create directory '{}': '{}' is not a directory.",
                                target_dir.display(),
                                dir.display()
                            ));
                        }
                        break;
                    }
                    Err(parent_err) if parent_err.kind() == ErrorKind::NotFound => {
                        ancestor = dir.parent();
                    }
                    Err(parent_err) => {
                        return Err(format!(
                            "Cannot inspect parent directory '{}': {parent_err}",
                            dir.display()
                        ));
                    }
                }
            }
            Ok(TargetDirState::WillCreate)
        }
        Err(err) => Err(format!(
            "Cannot inspect target path '{}': {err}",
            target_dir.display()
        )),
    }
}

fn ensure_dir_is_empty(dir: &Path) -> Result<TargetDirState, String> {
    let mut entries = std::fs::read_dir(dir)
        .map_err(|err| format!("Cannot read directory '{}': {err}", dir.display()))?;
    match entries.next() {
        Some(Ok(_)) => Err(format!(
            "Directory '{}' is not empty. Choose a different folder or empty it first.",
            dir.display()
        )),
        Some(Err(err)) => Err(format!("Cannot read directory '{}': {err}", dir.display())),
        None => Ok(TargetDirState::ExistingEmpty),
    }
}

fn format_preset_overview() -> String {
    ScaffoldPreset::ALL
        .into_iter()
        .map(|preset| format!("{:<9} — {}", preset.title(), preset.description()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn derive_default_site_name(target_dir: &Path) -> String {
    let cleaned = lexically_clean_path(target_dir);
    let raw_leaf = cleaned
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    humanize_site_name(raw_leaf)
}

fn lexically_clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn humanize_site_name(folder_name: &str) -> String {
    let words: Vec<String> = folder_name
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|word| {
            let has_uppercase = word.chars().any(char::is_uppercase);
            if has_uppercase {
                word.to_owned()
            } else {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) => {
                        let mut titled = first.to_uppercase().to_string();
                        titled.push_str(chars.as_str());
                        titled
                    }
                    None => String::new(),
                }
            }
        })
        .collect();

    if words.is_empty() {
        "My Stoke Site".to_owned()
    } else {
        words.join(" ")
    }
}

fn format_next_steps(raw_dir: &str, frontend: ScaffoldFrontend, has_admin: bool) -> String {
    let mut lines = Vec::new();
    if !is_current_dir_token(raw_dir) {
        lines.push(format!("cd {}", shell_quote_path(raw_dir)));
    }
    lines.push("stoke serve".to_owned());
    if frontend == ScaffoldFrontend::Vite {
        lines.push(
            "# Or for live Vite+ + Tailwind CSS v4 HMR: npm install && stoke dev".to_owned(),
        );
    }
    if has_admin {
        lines.push(
            "Open http://127.0.0.1:8000 for your site, or http://127.0.0.1:8000/cp to sign in."
                .to_owned(),
        );
    } else {
        lines.push(
            "Open http://127.0.0.1:8000/cp (or run `stoke user:create --super`) to create an admin account later."
                .to_owned(),
        );
    }
    lines.join("\n")
}

fn is_current_dir_token(raw: &str) -> bool {
    matches!(raw.trim(), "." | "./")
}

fn shell_quote_path(raw: &str) -> String {
    let safe_bare = !raw.is_empty()
        && raw.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | '+' | '@' | ':')
        });
    if safe_bare {
        raw.to_owned()
    } else {
        format!("'{}'", raw.replace('\'', "'\\''"))
    }
}

async fn setup_workspace_database(
    target_root: &Path,
    admin: Option<&AdminDraft>,
) -> Result<Option<CreatedAdmin>, String> {
    let storage_dir = target_root.join("storage");
    std::fs::create_dir_all(&storage_dir).map_err(|err| {
        format!(
            "failed to create storage directory '{}': {err}",
            storage_dir.display()
        )
    })?;

    let canonical_storage =
        std::fs::canonicalize(&storage_dir).unwrap_or_else(|_| storage_dir.clone());
    let db_file = canonical_storage.join("stoke.sqlite");

    // Pre-create the empty SQLite file with owner-only permissions (0600) and `O_NOFOLLOW`
    // before opening the SQLite pool so there is no umask exposure window and symlinks fail closed.
    {
        let mut open_opts = std::fs::OpenOptions::new();
        open_opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            open_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        open_opts.open(&db_file).map_err(|err| {
            format!(
                "failed to create SQLite database file '{}': {err}",
                db_file.display()
            )
        })?;
    }

    let opts = SqliteOptions::new()
        .filename(&db_file)
        .create_if_missing(false);
    let conn_cfg = DbConnectionConfig::sqlite(opts);
    let conn_name = external_workspace_connection_name("stoke_new", target_root);
    let scoped = ScopedDatabaseConnection::register(conn_name, conn_cfg);

    let admin_owned = admin.cloned();
    let created = db::using_connection(scoped.name(), async move {
        db::migrate()
            .await
            .map_err(|err| format!("failed to run database migrations: {err}"))?;

        let Some(admin_input) = admin_owned else {
            return Ok::<Option<CreatedAdmin>, String>(None);
        };

        let name_for_tx = admin_input.name.clone();
        let email_for_tx = admin_input.email.clone();
        let password_for_tx = admin_input.password.clone();

        let user = db::transaction(async move |_tx| {
            create!(User {
                name: name_for_tx,
                email: &email_for_tx,
                password: password_for_tx.as_str(),
                is_super_admin: true,
            })
            .await
        })
        .await
        .map_err(|err| format!("failed to create admin user: {err}"))?;

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: None,
            transport: Some("cli".to_owned()),
            action: "cli.user.create",
            target_path: Some(format!("users/{}", user.id)),
            diff_summary: Some(format!(
                "Created super-admin user '{}' <{}> during stoke new (id={})",
                user.name, user.email, user.id
            )),
            before_hash: None,
            after_hash: None,
            outcome: "ok",
            duration_ms: None,
        })
        .await;

        Ok(Some(CreatedAdmin {
            id: user.id,
            name: user.name,
            email: user.email,
        }))
    })
    .await?;

    // Drop the scoped connection guard before returning so the pool is retired cleanly.
    drop(scoped);

    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn humanize_site_name_formats_folder_names_cleanly() {
        assert_eq!(humanize_site_name("fieldnotes-journal"), "Fieldnotes Journal");
        assert_eq!(humanize_site_name("my_blog_2026"), "My Blog 2026");
        assert_eq!(humanize_site_name("AcmeCMS"), "AcmeCMS");
        assert_eq!(humanize_site_name("  hello--world__site "), "Hello World Site");
        assert_eq!(humanize_site_name("---"), "My Stoke Site");
        assert_eq!(humanize_site_name(""), "My Stoke Site");
    }

    #[test]
    fn derive_default_site_name_resolves_dot_and_parent_segments() {
        assert_eq!(
            derive_default_site_name(Path::new("/tmp/fieldnotes-blog/.")),
            "Fieldnotes Blog"
        );
        assert_eq!(
            derive_default_site_name(Path::new("/tmp/a/../northstar_studio")),
            "Northstar Studio"
        );
    }

    #[test]
    fn validate_target_directory_handles_missing_empty_nonempty_and_file_paths() {
        let root = TempDir::new().expect("temp dir");

        // 1. Non-existent directory -> WillCreate.
        let missing = root.path().join("fresh-site");
        assert_eq!(
            validate_target_directory(&missing).expect("missing dir is valid"),
            TargetDirState::WillCreate
        );

        // 2. Existing empty directory -> ExistingEmpty.
        let empty = root.path().join("empty-site");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(
            validate_target_directory(&empty).expect("empty dir is valid"),
            TargetDirState::ExistingEmpty
        );

        // 3. Existing directory with a regular file -> error.
        let non_empty = root.path().join("non-empty-site");
        std::fs::create_dir(&non_empty).unwrap();
        std::fs::write(non_empty.join("README.md"), "# Existing\n").unwrap();
        let err = validate_target_directory(&non_empty).expect_err("non-empty dir must abort");
        assert!(err.contains("not empty"), "got: {err}");

        // 4. Existing directory with only a hidden dotfile -> error.
        let dotfile_dir = root.path().join("dotfile-site");
        std::fs::create_dir(&dotfile_dir).unwrap();
        std::fs::write(dotfile_dir.join(".env"), "APP_ENV=local\n").unwrap();
        assert!(validate_target_directory(&dotfile_dir).is_err());

        // 5. Existing regular file at target path -> error.
        let file_path = root.path().join("file-not-dir");
        std::fs::write(&file_path, "hello").unwrap();
        let file_err = validate_target_directory(&file_path).expect_err("file path must abort");
        assert!(file_err.contains("not a directory"), "got: {file_err}");

        // 6. Non-directory ancestor -> error.
        let under_file = file_path.join("child");
        let ancestor_err =
            validate_target_directory(&under_file).expect_err("file ancestor must abort");
        assert!(ancestor_err.contains("not a directory"), "got: {ancestor_err}");

        // 7. Broken symlink -> error (Unix).
        #[cfg(unix)]
        {
            let broken = root.path().join("broken-link");
            std::os::unix::fs::symlink(root.path().join("does-not-exist"), &broken).unwrap();
            let sym_err =
                validate_target_directory(&broken).expect_err("broken symlink must abort");
            assert!(sym_err.contains("broken symlink"), "got: {sym_err}");
        }
    }

    #[test]
    fn preset_overview_includes_all_three_presets_and_descriptions() {
        let overview = format_preset_overview();
        for preset in ScaffoldPreset::ALL {
            assert!(overview.contains(preset.title()));
            assert!(overview.contains(preset.description()));
        }
    }

    #[test]
    fn next_steps_quotes_paths_with_spaces_and_omits_cd_for_dot() {
        let with_spaces = format_next_steps("my site", ScaffoldFrontend::Vite, true);
        assert!(with_spaces.contains("cd 'my site'"));
        assert!(with_spaces.contains("stoke serve"));
        assert!(with_spaces.contains("http://127.0.0.1:8000/cp"));

        let dot = format_next_steps(".", ScaffoldFrontend::None, false);
        assert!(!dot.contains("cd "));
        assert!(dot.contains("stoke user:create --super"));
    }

    #[test]
    fn admin_draft_debug_redacts_password() {
        let draft = AdminDraft {
            name: "Ada".to_owned(),
            email: "ada@example.com".to_owned(),
            password: "SuperSecretPassword2026!".to_owned(),
        };
        let rendered = format!("{draft:?}");
        assert!(!rendered.contains("SuperSecretPassword2026!"));
        assert!(rendered.contains("[REDACTED]"));
    }
}
