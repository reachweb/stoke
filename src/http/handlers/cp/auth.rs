//! Control Panel Authentication, First-Run Setup & Site Switcher Handlers (`T4.3`).
//!
//! - `GET /cp/login` (`show_login`) — redirects to `/cp/setup` when zero users exist
//! - `POST /cp/login` (`login`) — rate-limited (`5 attempts / 15 minutes`), constant-message credential validation
//! - `POST /cp/logout` (`logout`) — clears session, invalidates remember tokens, clears Inertia history
//! - `GET /cp/setup` (`show_setup`) & `POST /cp/setup` (`store_setup`) — fail-closed first-run super-admin creation
//! - `POST /cp/site` (`switch_site`) — validated multi-site switcher stored in session

use laravel::auth::Auth;
use laravel::container::Inject;
use laravel::db;
use laravel::hash::Password;
use laravel::http::{IntoResponse, Redirect, Response};
use laravel::inertia::{Inertia, props};
use laravel::model::create;
use laravel::rate_limit::{self, Limit};
use laravel::session::Session;
use laravel::time::ToSpan;
use laravel::validation::{Valid, ValidRequest, invalid};

use crate::compat::inertia::render_cp;
use crate::http::handlers::cp::shared::{ACTIVE_SITE_SESSION_KEY, resolve_stoke_config};
use crate::http::handlers::cp::workflows::execute_observed_transaction;
use crate::http::middleware::require_permission::{
    CP_INTENDED_SESSION_KEY, sanitize_cp_intended_url,
};
use crate::models::User;
use crate::state::AppState;

/// Maximum failed login attempts allowed per `(email, ip)` within [`LOGIN_LOCKOUT_MINUTES`].
const LOGIN_MAX_ATTEMPTS: u32 = 5;

/// Brute-force lockout window in minutes (matches Paraframe `frame:z4z0csskqi`).
const LOGIN_LOCKOUT_MINUTES: i64 = 15;

/// Validated CP sign-in payload (`POST /cp/login`).
#[laravel::input]
#[validate(anyone)]
pub struct LoginInput {
    #[transform(lowercase)]
    #[validate(required, email)]
    pub email: String,
    #[validate(required)]
    pub password: Password,
    #[serde(default)]
    pub remember: bool,
}

/// Validated first-run admin setup payload (`POST /cp/setup`).
#[laravel::input]
#[validate(anyone)]
pub struct SetupInput {
    #[validate(required, max_length(255))]
    pub name: String,
    #[transform(lowercase)]
    #[validate(required, email, unique(User::email))]
    pub email: String,
    #[validate(required, min_length(12), confirmed)]
    pub password: Password,
}

/// Validated site switcher payload (`POST /cp/site`).
#[laravel::input]
#[validate(authenticated)]
pub struct SwitchSiteInput {
    #[validate(required, max_length(64))]
    pub site: String,
}

fn cp_url(cp_prefix: &str, suffix: &str) -> String {
    let base = cp_prefix.trim_end_matches('/');
    if suffix.is_empty() || suffix == "/" {
        if base.is_empty() {
            "/".to_owned()
        } else {
            base.to_owned()
        }
    } else {
        format!("{base}/{}", suffix.trim_start_matches('/'))
    }
}

/// `GET /cp/login` — renders `Auth/Login`, or redirects to `/cp/setup` when zero users exist.
pub async fn show_login() -> laravel::Result<Response> {
    let has_users = User::query().exists().await?;
    if !has_users {
        let config = resolve_stoke_config().await;
        return Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "setup")).into_response());
    }

    Ok(render_cp("Auth/Login", props! {}).into_response())
}

/// `POST /cp/login` — rate-limited session login with remaining-attempt lockout feedback.
pub async fn login(
    auth: Auth<User>,
    session: Session,
    login: ValidRequest<LoginInput>,
) -> laravel::Result<Redirect> {
    let limit = Limit::per(LOGIN_MAX_ATTEMPTS, LOGIN_LOCKOUT_MINUTES.minutes());
    let key = format!("cp:login:{}|{}", login.email.trim(), login.request().ip());

    if let Err(too_many) = rate_limit::check(&key, limit).await? {
        let retry_mins = too_many.retry_after().as_secs().div_ceil(60).max(1);
        let unit = if retry_mins == 1 { "minute" } else { "minutes" };
        invalid!(
            password => format!(
                "Too many failed sign-in attempts. Try again in {retry_mins} {unit}."
            )
        );
    }

    let Some(user) = auth.validate(&login.email, &login.password).await? else {
        rate_limit::hit(&key, limit).await?;
        let message = match rate_limit::check(&key, limit).await? {
            Ok(quota) if quota.remaining() > 0 => {
                let remaining = quota.remaining();
                let unit = if remaining == 1 { "attempt" } else { "attempts" };
                format!(
                    "That email and password don't match. {remaining} {unit} left before a {LOGIN_LOCKOUT_MINUTES}-minute lockout."
                )
            }
            _ => format!(
                "That email and password don't match. Sign-in is locked for {LOGIN_LOCKOUT_MINUTES} minutes."
            ),
        };
        invalid!(password => message);
    };

    rate_limit::clear(&key).await?;
    auth.login(&user).remember(login.remember).await?;

    let config = resolve_stoke_config().await;
    let target = session
        .pull::<String>(CP_INTENDED_SESSION_KEY)
        .and_then(|raw| sanitize_cp_intended_url(&raw, &config.brand.cp_prefix))
        .unwrap_or_else(|| cp_url(&config.brand.cp_prefix, ""));

    Ok(Redirect::to(target))
}

/// `POST /cp/logout` — logs out the user, regenerates session/CSRF tokens, and clears Inertia history.
pub async fn logout(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    auth.logout().await?;
    inertia.clear_history();

    let config = resolve_stoke_config().await;
    Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "login")))
}

/// `GET /cp/setup` — first-run admin setup (fail-closed redirect to `/cp/login` once any user exists).
pub async fn show_setup() -> laravel::Result<Response> {
    if User::query().exists().await? {
        let config = resolve_stoke_config().await;
        return Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "login")).into_response());
    }

    Ok(render_cp("Auth/Setup", props! {}).into_response())
}

/// `POST /cp/setup` — creates the initial super-admin user strictly when the `users` table is empty.
///
/// Executes the emptiness check and insert inside an explicit database transaction (`BEGIN IMMEDIATE`
/// on SQLite; `LOCK TABLE users IN EXCLUSIVE MODE` on PostgreSQL) and observes commit via
/// [`db::observe_transaction`] before logging the user in or flashing session state.
pub async fn store_setup(
    auth: Auth<User>,
    inertia: Inertia,
    Valid(input): Valid<SetupInput>,
) -> laravel::Result<Redirect> {
    let config = resolve_stoke_config().await;

    let (created_user, tx_outcome) = execute_observed_transaction(async move |tx| {
        if tx.driver() == db::Driver::Postgres {
            tx.query("LOCK TABLE users IN EXCLUSIVE MODE")
                .statement()
                .await?;
        }

        // Fail closed atomically inside the write transaction if any user already exists.
        if User::query().exists().await? {
            return Ok(None);
        }

        let user = create!(User {
            name: input.name.trim(),
            email: &input.email,
            password: &input.password,
            is_super_admin: true,
        })
        .await?;

        Ok(Some(user))
    })
    .await?;

    let committed = tx_outcome == Some(db::TransactionOutcome::Committed);

    let (Some(user), true) = (created_user, committed) else {
        return Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "login")));
    };

    auth.login(&user).await?;
    inertia.flash("success", format!("Welcome to {}, {}!", config.brand.name, user.name));

    Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "")))
}

/// `POST /cp/site` — switches the Control Panel's active site handle in session after validation.
pub async fn switch_site(
    state: Inject<AppState>,
    session: Session,
    Valid(input): Valid<SwitchSiteInput>,
) -> laravel::Result<Redirect> {
    let requested = input.site.trim();
    if !state.config.sites.iter().any(|s| s.handle == requested) {
        invalid!(site => format!("Unknown site handle '{requested}'."));
    }

    session.put(ACTIVE_SITE_SESSION_KEY, requested);
    Ok(Redirect::back())
}
