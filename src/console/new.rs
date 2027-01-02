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
use stoke_core::scaffold::{
    ScaffoldDeployTarget, ScaffoldFrontend, ScaffoldOptions, ScaffoldPreset,
    init_workspace_with_deploy,
};

use crate::console::user::{
    resolve_user_email, resolve_user_name, resolve_user_password, validate_password,
    validate_user_email, validate_user_name,
};
use crate::console::validate::run_workspace_validation;
use crate::console::workspace_db::{ScopedDatabaseConnection, external_workspace_connection_name};
use crate::models::{AuditLog, User};

/// Interactive CLI command creating a new Stoke CMS project in a target directory.
#[derive(Clone, clap::Parser)]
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

    /// Deployment target scaffolding (`laravel-cloud` by default, or `none` to omit cloud helpers).
    #[arg(long, value_name = "TARGET")]
    pub deploy: Option<String>,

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

impl fmt::Debug for NewCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCommand")
            .field("name", &self.name)
            .field("site_name", &self.site_name)
            .field("preset", &self.preset)
            .field("frontend", &self.frontend)
            .field("deploy", &self.deploy)
            .field("no_admin", &self.no_admin)
            .field("admin_name", &self.admin_name)
            .field("admin_email", &self.admin_email)
            .field(
                "admin_password",
                &self.admin_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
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

struct ValidatedNewFlags {
    raw_dir: Option<String>,
    site_name: Option<String>,
    preset: Option<ScaffoldPreset>,
    frontend: ScaffoldFrontend,
    deploy: ScaffoldDeployTarget,
    no_admin: bool,
    admin_name: Option<String>,
    admin_email: Option<String>,
    admin_password: Option<String>,
}

impl ValidatedNewFlags {
    /// Parses and validates all explicitly passed CLI flags up front before prompting or touching
    /// the filesystem.
    fn parse(cmd: NewCommand) -> Result<Self, String> {
        let frontend: ScaffoldFrontend = cmd.frontend.parse()?;
        let deploy: ScaffoldDeployTarget = match cmd.deploy.as_deref() {
            Some(raw) => raw.parse()?,
            None => ScaffoldDeployTarget::default(),
        };
        let preset = match cmd.preset {
            Some(raw) => Some(raw.parse::<ScaffoldPreset>()?),
            None => None,
        };
        let site_name = match cmd.site_name {
            Some(raw) => Some(validate_site_name(&raw)?),
            None => None,
        };
        let admin_name = match cmd.admin_name {
            Some(raw) => Some(validate_user_name(&raw)?),
            None => None,
        };
        let admin_email = match cmd.admin_email {
            Some(raw) => Some(validate_user_email(&raw)?),
            None => None,
        };
        let admin_password = match cmd.admin_password {
            Some(pw) => {
                validate_password(&pw)?;
                Some(pw)
            }
            None => None,
        };
        let raw_dir = match cmd.name {
            Some(raw) => {
                validate_dir_input(&raw)?;
                Some(raw.trim().to_owned())
            }
            None => None,
        };

        Ok(Self {
            raw_dir,
            site_name,
            preset,
            frontend,
            deploy,
            no_admin: cmd.no_admin,
            admin_name,
            admin_email,
            admin_password,
        })
    }

    fn has_explicit_admin_flag(&self) -> bool {
        self.admin_name.is_some() || self.admin_email.is_some() || self.admin_password.is_some()
    }
}

struct NewProjectPlan {
    raw_dir: String,
    target_dir: PathBuf,
    site_name: String,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
    deploy: ScaffoldDeployTarget,
    admin: Option<AdminDraft>,
}

struct CreatedAdmin {
    id: i64,
    name: String,
    email: String,
}

#[laravel::console::command]
impl NewCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let flags = match ValidatedNewFlags::parse(self) {
            Ok(flags) => flags,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let cwd = std::env::current_dir().map_err(|err| {
            std::io::Error::other(format!("failed to determine current directory: {err}"))
        })?;

        let Some(plan) = collect_project_plan(console, flags, &cwd).await? else {
            return Ok(1);
        };

        create_project(console, &plan).await
    }
}

async fn collect_project_plan(
    console: &mut Console,
    flags: ValidatedNewFlags,
    cwd: &Path,
) -> laravel::Result<Option<NewProjectPlan>> {
    let has_explicit_admin_flag = flags.has_explicit_admin_flag();

    // 1. Resolve and verify the target folder BEFORE asking remaining questions so non-empty
    //    directories abort immediately.
    let Some((raw_dir, target_dir)) = resolve_and_validate_target_dir(console, flags.raw_dir, cwd)
        .await?
    else {
        return Ok(None);
    };

    // 2. Ask for the website display name.
    let site_name = match flags.site_name {
        Some(name) => name,
        None => {
            let default_name = derive_default_site_name(&target_dir);
            console
                .ask("What is the name of your website?")
                .default(default_name)
                .required(true)
                .validate(|value: &String| validate_site_name(value).map(|_| ()))
                .await?
                .trim()
                .to_owned()
        }
    };

    // 3. Explain each preset and ask the user to choose one (before admin setup).
    let preset = match flags.preset {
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

    // 4. Optionally collect admin account credentials.
    let wants_admin = if flags.no_admin {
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

    let admin = if wants_admin {
        let Some(draft) = collect_admin_draft(
            console,
            flags.admin_name,
            flags.admin_email,
            flags.admin_password,
        )
        .await?
        else {
            return Ok(None);
        };
        Some(draft)
    } else {
        None
    };

    Ok(Some(NewProjectPlan {
        raw_dir,
        target_dir,
        site_name,
        preset,
        frontend: flags.frontend,
        deploy: flags.deploy,
        admin,
    }))
}

async fn resolve_and_validate_target_dir(
    console: &mut Console,
    explicit_dir: Option<String>,
    cwd: &Path,
) -> laravel::Result<Option<(String, PathBuf)>> {
    let raw_dir = match explicit_dir {
        Some(raw) => raw,
        None => {
            let cwd_for_validator = cwd.to_path_buf();
            match console
                .ask("Project directory")
                .placeholder("my-stoke-site")
                .required(true)
                .validate(move |value: &String| {
                    validate_dir_input(value)?;
                    let resolved = resolve_target_path(&cwd_for_validator, value.trim());
                    validate_and_normalize_target_directory(&resolved).map(|_| ())
                })
                .await
            {
                Ok(raw) => raw.trim().to_owned(),
                Err(PromptError::NonInteractive(_)) => {
                    console.error("Missing project directory name. Run `stoke new <name>`.");
                    return Ok(None);
                }
                Err(err) => return Err(err.into()),
            }
        }
    };

    let resolved = resolve_target_path(cwd, &raw_dir);
    match validate_and_normalize_target_directory(&resolved) {
        Ok((normalized, _)) => Ok(Some((raw_dir, normalized))),
        Err(err) => {
            console.error(err);
            Ok(None)
        }
    }
}

async fn collect_admin_draft(
    console: &mut Console,
    explicit_name: Option<String>,
    explicit_email: Option<String>,
    explicit_password: Option<String>,
) -> laravel::Result<Option<AdminDraft>> {
    let Some(name) = resolve_user_name(
        console,
        explicit_name,
        "Admin name",
        "Missing '--admin-name' in non-interactive mode (or pass '--no-admin').",
    )
    .await?
    else {
        return Ok(None);
    };

    let Some(email) = resolve_user_email(
        console,
        explicit_email,
        "Admin email",
        "Missing '--admin-email' in non-interactive mode (or pass '--no-admin').",
    )
    .await?
    else {
        return Ok(None);
    };

    let Some(password) = resolve_user_password(
        console,
        explicit_password,
        "Admin password",
        "Missing '--admin-password' in non-interactive mode (or pass '--no-admin').",
    )
    .await?
    else {
        return Ok(None);
    };

    Ok(Some(AdminDraft {
        name,
        email,
        password,
    }))
}

async fn create_project(console: &mut Console, plan: &NewProjectPlan) -> laravel::Result<u8> {
    // 1. Re-check target folder right before creating/writing and create missing leaf atomically
    //    via `create_dir` so concurrent directory creation cannot slip past the emptiness guard.
    let (target_dir, dir_state) = match prepare_target_directory(&plan.target_dir, console) {
        Ok(res) => res,
        Err(err) => {
            console.error(err);
            return Ok(1);
        }
    };
    let _ = dir_state;

    // 2. Scaffold starter workspace files, skills, and local `.env`.
    console.step(format!(
        "Scaffolding '{}' (preset: {}, frontend: {})...",
        plan.site_name, plan.preset, plan.frontend
    ));
    let options = ScaffoldOptions {
        name: plan.site_name.clone(),
        preset: plan.preset,
        frontend: plan.frontend,
        force: false,
    };
    let report = match init_workspace_with_deploy(&target_dir, &options, plan.deploy) {
        Ok(r) => r,
        Err(err) => {
            console.error(format!("stoke new failed while scaffolding: {err}"));
            return Ok(1);
        }
    };

    // 3. Run SQLite migrations and optionally create the initial super-admin account.
    if plan.admin.is_some() {
        console.step("Running database migrations and creating admin account...");
    } else {
        console.step("Running database migrations...");
    }

    let created_admin = match setup_workspace_database(&target_dir, plan.admin.as_ref()).await {
        Ok(admin) => admin,
        Err(err) => {
            console.error(format!("stoke new failed during database setup: {err}"));
            return Ok(1);
        }
    };

    // 4. Validate the newly created workspace.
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
        plan.site_name,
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

    if plan.frontend == ScaffoldFrontend::Vite {
        crate::console::init::warn_if_unsupported_node_for_vite(console);
    }

    let next_steps = format_next_steps(
        &plan.raw_dir,
        plan.frontend,
        plan.deploy,
        created_admin.is_some(),
    );
    console.note("Next steps", next_steps);

    Ok(0)
}

fn prepare_target_directory(
    target_dir: &Path,
    console: &mut Console,
) -> Result<(PathBuf, TargetDirState), String> {
    let (normalized, dir_state) = validate_and_normalize_target_directory(target_dir)?;

    if dir_state == TargetDirState::WillCreate {
        console.step(format!("Creating directory {}...", normalized.display()));
        create_new_target_dir(&normalized)?;
    }

    Ok((normalized, dir_state))
}

fn create_new_target_dir(normalized: &Path) -> Result<(), String> {
    if let Some(parent) = normalized.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            format!(
                "Failed to create parent directory '{}': {err}",
                parent.display()
            )
        })?;
    }

    // Use atomic leaf `create_dir` (not `create_dir_all`) so a concurrent creation or symlink swap
    // at `normalized` fails closed with `AlreadyExists` instead of writing into unexpected contents.
    match std::fs::create_dir(normalized) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Err(format!(
            "Directory '{}' was created concurrently before scaffolding began. Aborting to avoid modifying unexpected contents.",
            normalized.display()
        )),
        Err(err) => Err(format!(
            "Failed to create directory '{}': {err}",
            normalized.display()
        )),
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

/// Validates and normalizes `target_dir` by walking components from root:
/// - Rejects `..` traversal through non-existent segments (e.g. `ghost/..`) so paths cannot escape
///   the non-empty guard into an existing parent directory.
/// - Inspects every existing component with `symlink_metadata` before following symlinks, catching
///   broken symlinks and non-directory files at both ancestor and leaf positions (including paths
///   with trailing slashes such as `broken-link/`).
/// - Requires an existing target directory (or symlink to a directory) to be strictly empty.
fn validate_and_normalize_target_directory(
    target_dir: &Path,
) -> Result<(PathBuf, TargetDirState), String> {
    let components: Vec<Component<'_>> = target_dir.components().collect();
    let mut cursor = PathBuf::new();
    let mut missing_started = false;

    for (idx, comp) in components.iter().enumerate() {
        let is_last = components[idx + 1..]
            .iter()
            .all(|next| matches!(next, Component::CurDir));

        match comp {
            Component::Prefix(prefix) => cursor.push(prefix.as_os_str()),
            Component::RootDir => cursor.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if missing_started {
                    return Err(format!(
                        "Cannot resolve target path '{}': cannot traverse '..' through non-existent directory '{}'.",
                        target_dir.display(),
                        cursor.display()
                    ));
                }
                let resolved = resolve_existing_dir_for_parent_traversal(&cursor, target_dir)?;
                cursor = resolved;
                cursor.pop();
            }
            Component::Normal(seg) => {
                cursor.push(seg);
                if !missing_started {
                    match std::fs::symlink_metadata(&cursor) {
                        Ok(sym_meta) => {
                            if sym_meta.file_type().is_symlink() {
                                match std::fs::metadata(&cursor) {
                                    Ok(meta) if meta.is_dir() => {}
                                    Ok(_) => {
                                        return Err(non_directory_error(
                                            target_dir, &cursor, is_last,
                                        ));
                                    }
                                    Err(err) if err.kind() == ErrorKind::NotFound => {
                                        return Err(broken_symlink_error(
                                            target_dir, &cursor, is_last,
                                        ));
                                    }
                                    Err(err) => {
                                        return Err(format!(
                                            "Cannot inspect path '{}': {err}",
                                            cursor.display()
                                        ));
                                    }
                                }
                            } else if !sym_meta.is_dir() {
                                return Err(non_directory_error(target_dir, &cursor, is_last));
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            missing_started = true;
                        }
                        Err(err) if err.kind() == ErrorKind::NotADirectory => {
                            return Err(format!(
                                "Cannot create directory '{}': a parent path is not a directory.",
                                target_dir.display()
                            ));
                        }
                        Err(err) => {
                            return Err(format!(
                                "Cannot inspect path '{}': {err}",
                                cursor.display()
                            ));
                        }
                    }
                }
            }
        }
    }

    if cursor.as_os_str().is_empty() {
        return Err("Project directory path must not be empty.".to_owned());
    }

    if missing_started {
        Ok((cursor, TargetDirState::WillCreate))
    } else {
        ensure_dir_is_empty(&cursor)?;
        Ok((cursor, TargetDirState::ExistingEmpty))
    }
}

fn resolve_existing_dir_for_parent_traversal(
    cursor: &Path,
    target_dir: &Path,
) -> Result<PathBuf, String> {
    match std::fs::symlink_metadata(cursor) {
        Ok(sym_meta) if sym_meta.file_type().is_symlink() => match std::fs::metadata(cursor) {
            Ok(meta) if meta.is_dir() => std::fs::canonicalize(cursor)
                .map_err(|err| format!("Cannot resolve path '{}': {err}", cursor.display())),
            Ok(_) => Err(non_directory_error(target_dir, cursor, false)),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                Err(broken_symlink_error(target_dir, cursor, false))
            }
            Err(err) => Err(format!("Cannot inspect path '{}': {err}", cursor.display())),
        },
        Ok(sym_meta) if sym_meta.is_dir() => std::fs::canonicalize(cursor)
            .map_err(|err| format!("Cannot resolve path '{}': {err}", cursor.display())),
        Ok(_) => Err(non_directory_error(target_dir, cursor, false)),
        Err(err) => Err(format!("Cannot inspect path '{}': {err}", cursor.display())),
    }
}

fn non_directory_error(target_dir: &Path, offending: &Path, is_last: bool) -> String {
    if is_last {
        format!(
            "Target path '{}' already exists and is not a directory.",
            target_dir.display()
        )
    } else {
        format!(
            "Cannot create directory '{}': '{}' is not a directory.",
            target_dir.display(),
            offending.display()
        )
    }
}

fn broken_symlink_error(target_dir: &Path, offending: &Path, is_last: bool) -> String {
    if is_last {
        format!(
            "Target path '{}' already exists as a broken symlink.",
            target_dir.display()
        )
    } else {
        format!(
            "Cannot create directory '{}': '{}' is a broken symlink.",
            target_dir.display(),
            offending.display()
        )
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

fn format_next_steps(
    raw_dir: &str,
    frontend: ScaffoldFrontend,
    deploy: ScaffoldDeployTarget,
    has_admin: bool,
) -> String {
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
    if deploy == ScaffoldDeployTarget::LaravelCloud {
        let build_cmd = match frontend {
            ScaffoldFrontend::Vite => "npm ci && npm run build:cloud",
            ScaffoldFrontend::None => "npm run build:cloud",
        };
        lines.push(format!(
            "# Laravel Cloud: Build `{build_cmd}`, Deploy `./bin/stoke migrate --force`, Start `./bin/stoke serve --worker` (see docs/LARAVEL_CLOUD.md)"
        ));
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

        // Commit both the super-admin record and its non-unique AuditLog row inside one
        // `db::transaction(...)` so they stay atomic and lost-connection retries cannot
        // duplicate audit rows.
        let user = db::transaction(async move |_tx| {
            let user = create!(User {
                name: name_for_tx,
                email: &email_for_tx,
                password: password_for_tx.as_str(),
                is_super_admin: true,
            })
            .await?;

            create!(AuditLog {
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
            .await?;

            Ok::<_, laravel::Error>(user)
        })
        .await
        .map_err(|err| format!("failed to create admin user: {err}"))?;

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
    fn validate_target_directory_handles_missing_empty_nonempty_traversal_and_symlinks() {
        let root = TempDir::new().expect("temp dir");

        // 1. Non-existent directory -> WillCreate.
        let missing = root.path().join("fresh-site");
        let (norm_missing, state_missing) =
            validate_and_normalize_target_directory(&missing).expect("missing dir is valid");
        assert_eq!(state_missing, TargetDirState::WillCreate);
        assert_eq!(norm_missing, missing);

        // 2. Existing empty directory -> ExistingEmpty.
        let empty = root.path().join("empty-site");
        std::fs::create_dir(&empty).unwrap();
        let (_, state_empty) =
            validate_and_normalize_target_directory(&empty).expect("empty dir is valid");
        assert_eq!(state_empty, TargetDirState::ExistingEmpty);

        // 3. Existing directory with a regular file -> error.
        let non_empty = root.path().join("non-empty-site");
        std::fs::create_dir(&non_empty).unwrap();
        std::fs::write(non_empty.join("README.md"), "# Existing\n").unwrap();
        let err = validate_and_normalize_target_directory(&non_empty)
            .expect_err("non-empty dir must abort");
        assert!(err.contains("not empty"), "got: {err}");

        // 4. Existing directory with only a hidden dotfile -> error.
        let dotfile_dir = root.path().join("dotfile-site");
        std::fs::create_dir(&dotfile_dir).unwrap();
        std::fs::write(dotfile_dir.join(".env"), "APP_ENV=local\n").unwrap();
        assert!(validate_and_normalize_target_directory(&dotfile_dir).is_err());

        // 5. Existing regular file at target path -> error.
        let file_path = root.path().join("file-not-dir");
        std::fs::write(&file_path, "hello").unwrap();
        let file_err = validate_and_normalize_target_directory(&file_path)
            .expect_err("file path must abort");
        assert!(file_err.contains("not a directory"), "got: {file_err}");

        // 6. Non-directory ancestor -> error.
        let under_file = file_path.join("child");
        let ancestor_err = validate_and_normalize_target_directory(&under_file)
            .expect_err("file ancestor must abort");
        assert!(ancestor_err.contains("not a directory"), "got: {ancestor_err}");

        // 7. `..` through a non-existent segment (`ghost/..`) must abort instead of escaping
        //    into the non-empty parent directory.
        let ghost_parent = non_empty.join("ghost").join("..");
        let ghost_err = validate_and_normalize_target_directory(&ghost_parent)
            .expect_err("ghost/.. must abort");
        assert!(ghost_err.contains("non-existent"), "got: {ghost_err}");
        assert!(!non_empty.join("ghost").exists());

        // 8. `..` through an existing directory resolves to its parent and enforces emptiness.
        let existing_sub = non_empty.join("sub");
        std::fs::create_dir(&existing_sub).unwrap();
        let via_existing_sub = existing_sub.join("..");
        let sub_err = validate_and_normalize_target_directory(&via_existing_sub)
            .expect_err("sub/.. into non-empty parent must abort");
        assert!(sub_err.contains("not empty"), "got: {sub_err}");

        // 9. Atomic `create_new_target_dir` fails closed if directory already exists (TOCTOU guard).
        let raced_err = create_new_target_dir(&non_empty)
            .expect_err("concurrently created target dir must fail closed");
        assert!(raced_err.contains("created concurrently"), "got: {raced_err}");

        // 10. Broken symlinks at leaf, with trailing slash, and as ancestor -> error (Unix).
        #[cfg(unix)]
        {
            let broken = root.path().join("broken-link");
            std::os::unix::fs::symlink(root.path().join("does-not-exist"), &broken).unwrap();

            let sym_err = validate_and_normalize_target_directory(&broken)
                .expect_err("broken symlink must abort");
            assert!(sym_err.contains("broken symlink"), "got: {sym_err}");

            let broken_trailing = PathBuf::from(format!("{}/", broken.display()));
            let trailing_err = validate_and_normalize_target_directory(&broken_trailing)
                .expect_err("trailing-slash broken symlink must abort");
            assert!(trailing_err.contains("broken symlink"), "got: {trailing_err}");

            let under_broken = broken.join("my-site");
            let broken_ancestor_err = validate_and_normalize_target_directory(&under_broken)
                .expect_err("broken symlink ancestor must abort");
            assert!(
                broken_ancestor_err.contains("broken symlink"),
                "got: {broken_ancestor_err}"
            );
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
        let with_spaces = format_next_steps(
            "my site",
            ScaffoldFrontend::Vite,
            ScaffoldDeployTarget::None,
            true,
        );
        assert!(with_spaces.contains("cd 'my site'"));
        assert!(with_spaces.contains("stoke serve"));
        assert!(with_spaces.contains("http://127.0.0.1:8000/cp"));

        let dot = format_next_steps(
            ".",
            ScaffoldFrontend::None,
            ScaffoldDeployTarget::LaravelCloud,
            false,
        );
        assert!(!dot.contains("cd "));
        assert!(dot.contains("stoke user:create --super"));
        assert!(dot.contains("./bin/stoke serve --worker"));
    }

    #[test]
    fn admin_draft_and_new_command_debug_redact_passwords() {
        let draft = AdminDraft {
            name: "Ada".to_owned(),
            email: "ada@example.com".to_owned(),
            password: "SuperSecretPassword2026!".to_owned(),
        };
        let rendered_draft = format!("{draft:?}");
        assert!(!rendered_draft.contains("SuperSecretPassword2026!"));
        assert!(rendered_draft.contains("[REDACTED]"));

        let cmd = NewCommand {
            name: Some("fieldnotes".to_owned()),
            site_name: Some("Fieldnotes".to_owned()),
            preset: Some("editorial".to_owned()),
            frontend: "vite".to_owned(),
            deploy: Some("laravel-cloud".to_owned()),
            no_admin: false,
            admin_name: Some("Ada".to_owned()),
            admin_email: Some("ada@example.com".to_owned()),
            admin_password: Some("SuperSecretFlagPass2026!".to_owned()),
        };
        let rendered_cmd = format!("{cmd:?}");
        assert!(!rendered_cmd.contains("SuperSecretFlagPass2026!"));
        assert!(rendered_cmd.contains("[REDACTED]"));
    }
}
