//! Control Panel Authentication & First-Run Setup Handlers (`T4.3`).
//!
//! - `GET /cp/login` (`show_login`) — redirects to `/cp/setup` when zero users exist
//! - `POST /cp/login` (`login`) — rate-limited (`5 attempts / 15 minutes`), constant-message credential validation
//! - `POST /cp/logout` (`logout`) — clears session, invalidates remember tokens (and other DB sessions on `all_devices`), clears Inertia history
//! - `GET /cp/setup` (`show_setup`) & `POST /cp/setup` (`store_setup`) — fail-closed first-run super-admin creation

use laravel::auth::Auth;
use laravel::auth::events::{LoginFailed, LoginThrottled, Registered};
use laravel::cache;
use laravel::config::session::Driver as SessionDriver;
use laravel::db;
use laravel::event;
use laravel::hash::Password;
use laravel::http::header::{CACHE_CONTROL, PRAGMA};
use laravel::http::{IntoResponse, Middleware, Next, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::model::create;
use laravel::rate_limit::{self, Limit};
use laravel::session::Session;
use laravel::str::Str as _;
use laravel::time::ToSpan;
use laravel::validation::{Valid, ValidRequest, invalid};

use crate::app::is_inertia_request;
use crate::compat::inertia::render_cp;
use crate::http::errors::cp_json_error;
use crate::http::handlers::cp::shared::resolve_stoke_config;
use crate::http::handlers::cp::workflows::execute_observed_transaction;
use crate::http::middleware::require_permission::{
    CP_INTENDED_SESSION_KEY, sanitize_cp_intended_url,
};
use crate::models::User;

/// Maximum failed login attempts allowed per `(email, ip_network)` (IPv4 exact / IPv6 `/64`)
/// within [`LOGIN_LOCKOUT_MINUTES`].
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

/// Fail-closed guard for first-run `/cp/setup` routes (`R7.1` Wave 5).
///
/// Runs BEFORE `Valid<SetupInput>` so once any user exists in the database:
/// - Precognition and JSON API probes immediately receive `403 Forbidden` (preventing email
///   enumeration via `SetupInput`'s `unique(User::email)` rule).
/// - Browser / Inertia requests redirect cleanly to `{cp_prefix}/login`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpSetupGuard;

impl Middleware for CpSetupGuard {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if !User::query().exists().await? {
            return Ok(next.run(request).await);
        }

        let is_inertia = is_inertia_request(&request);
        if request.is_precognitive()
            || ((request.wants_json() || request.expects_json()) && !is_inertia)
        {
            return Ok(cp_json_error(
                StatusCode::FORBIDDEN,
                "setup_closed",
                "Initial administrator setup is already complete.",
            ));
        }

        let config = resolve_stoke_config().await;
        Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "login")).into_response())
    }
}

/// `GET /cp/csrf` — Lightweight non-cacheable `204 No Content` endpoint inside `routing.web`
/// whose `PreventRequestForgery` middleware refreshes the `XSRF-TOKEN` cookie for frontend
/// CSRF-expiry recovery without triggering auth redirects or database queries.
pub async fn csrf_cookie() -> Response {
    Response::new(StatusCode::NO_CONTENT)
        .with_header(CACHE_CONTROL, "private, no-store, max-age=0")
        .with_header(PRAGMA, "no-cache")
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

/// `POST /cp/login` — rate-limited session login with remaining-attempt lockout feedback
/// and `laravel::auth::events` audit dispatching.
///
/// Atomically consumes a rate-limit slot via `rate_limit::attempt` BEFORE password verification
/// (preventing concurrent brute-force TOCTOU bursts past the 5-attempt cap) while preserving the
/// Paraframe `frame:z4z0csskqi` remaining-attempts countdown on the `password` field and emitting
/// `LoginThrottled`, `LoginFailed`, and `LoggedIn` events.
///
/// Note (`laravel-rust v0.6.0+`): `auth.validate(...)` also enforces Laravel's built-in 5/minute
/// per-(login, IP network) throttle and clears it on success. Stoke's stricter 5/15-minute guard
/// runs first so locked accounts always receive the Paraframe 15-minute countdown message on
/// `password` while both limits clear together upon successful sign-in.
pub async fn login(
    auth: Auth<User>,
    session: Session,
    login: ValidRequest<LoginInput>,
) -> laravel::Result<Redirect> {
    let limit = Limit::per(LOGIN_MAX_ATTEMPTS, LOGIN_LOCKOUT_MINUTES.minutes());
    let client_ip = login.request().ip();
    let client_network = login.request().ip_network();
    let normalized_login = login.email.trim().ascii().to_lowercase();
    let key = format!("cp:login:{normalized_login}|{client_network}");
    let lockout_key = format!("cp:login:locked:{normalized_login}|{client_network}");
    let now_epoch = laravel::now().timestamp().as_second();

    // Enforce a true full `LOGIN_LOCKOUT_MINUTES` lockout once all 5 attempts are exhausted
    // (avoiding GCRA's 1-token-per-3-minute trickle refill after lockout begins).
    match cache::get::<i64>(&lockout_key).await {
        Ok(Some(unlock_epoch)) => {
            if unlock_epoch > now_epoch {
                let max_lockout_secs = u64::try_from(LOGIN_LOCKOUT_MINUTES * 60).unwrap_or(900);
                let remaining_secs = u64::try_from(unlock_epoch.saturating_sub(now_epoch))
                    .unwrap_or(max_lockout_secs)
                    .clamp(1, max_lockout_secs);
                let retry_after = std::time::Duration::from_secs(remaining_secs);
                if let Err(err) = event::dispatch(LoginThrottled {
                    login: login.email.clone(),
                    ip: client_ip,
                    retry_after: retry_after.into(),
                })
                .await
                {
                    tracing::warn!(
                        target: "stoke::auth",
                        error = %err,
                        "failed to dispatch LoginThrottled event"
                    );
                }

                let retry_mins = remaining_secs.div_ceil(60).max(1);
                invalid!(
                    password => laravel::lang::choice!(
                        retry_mins,
                        "Too many failed sign-in attempts. Try again in :count minute.",
                        "Too many failed sign-in attempts. Try again in :count minutes.",
                    )
                );
            }
            if let Err(err) = cache::forget(&lockout_key).await {
                tracing::warn!(
                    target: "stoke::auth",
                    error = %err,
                    "failed to clear expired login lockout cache entry"
                );
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                target: "stoke::auth",
                error = %err,
                "failed to read login lockout cache entry"
            );
        }
    }

    let quota = match rate_limit::attempt(&key, limit).await? {
        Ok(quota) => quota,
        Err(too_many) => {
            if let Err(err) = event::dispatch(LoginThrottled {
                login: login.email.clone(),
                ip: client_ip,
                retry_after: too_many.retry_after(),
            })
            .await
            {
                tracing::warn!(
                    target: "stoke::auth",
                    error = %err,
                    "failed to dispatch LoginThrottled event"
                );
            }

            let retry_mins = too_many.retry_after().as_secs().div_ceil(60).max(1);
            invalid!(
                password => laravel::lang::choice!(
                    retry_mins,
                    "Too many failed sign-in attempts. Try again in :count minute.",
                    "Too many failed sign-in attempts. Try again in :count minutes.",
                )
            );
        }
    };

    let Some(user) = auth.validate(&login.email, &login.password).await? else {
        // Pass `user: None` to preserve constant-time non-enumeration on failed logins.
        if let Err(err) = event::dispatch(LoginFailed::<User> {
            user: None,
            login: login.email.clone(),
        })
        .await
        {
            tracing::warn!(
                target: "stoke::auth",
                error = %err,
                "failed to dispatch LoginFailed event"
            );
        }

        let remaining = quota.remaining();
        let message = if remaining > 0 {
            laravel::lang::choice!(
                remaining,
                "That email and password don't match. :count attempt left before a :minutes-minute lockout.",
                "That email and password don't match. :count attempts left before a :minutes-minute lockout.",
                minutes = LOGIN_LOCKOUT_MINUTES,
            )
        } else {
            let unlock_epoch = now_epoch.saturating_add(LOGIN_LOCKOUT_MINUTES * 60);
            if let Err(err) = cache::put(
                &lockout_key,
                &unlock_epoch,
                LOGIN_LOCKOUT_MINUTES.minutes(),
            )
            .await
            {
                tracing::warn!(
                    target: "stoke::auth",
                    error = %err,
                    "failed to persist login lockout cache entry"
                );
            }
            laravel::lang::choice!(
                LOGIN_LOCKOUT_MINUTES,
                "That email and password don't match. Sign-in is locked for :count minute.",
                "That email and password don't match. Sign-in is locked for :count minutes.",
            )
        };
        invalid!(password => message);
    };

    rate_limit::clear(&key).await?;
    if let Err(err) = cache::forget(&lockout_key).await {
        tracing::warn!(
            target: "stoke::auth",
            error = %err,
            "failed to clear login lockout cache entry after successful login"
        );
    }
    auth.login(&user).remember(login.remember).await?;

    let config = resolve_stoke_config().await;
    let target = session
        .pull::<String>(CP_INTENDED_SESSION_KEY)
        .and_then(|raw| sanitize_cp_intended_url(&raw, &config.brand.cp_prefix))
        .unwrap_or_else(|| cp_url(&config.brand.cp_prefix, ""));

    Ok(Redirect::to(target))
}

fn is_truthy_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

async fn requested_all_devices_logout(request: &mut Request) -> bool {
    if request.uri().query().is_some_and(|raw| {
        url::form_urlencoded::parse(raw.as_bytes())
            .any(|(k, v)| matches!(k.as_ref(), "all_devices" | "allDevices") && is_truthy_flag(&v))
    }) {
        return true;
    }

    if request.load_input().await.is_err() {
        return false;
    }
    let Some(bytes) = request.content() else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }

    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes)
        && let Some(obj) = value.as_object()
    {
        for key in ["all_devices", "allDevices"] {
            if let Some(flag) = obj.get(key) {
                match flag {
                    serde_json::Value::Bool(true) => return true,
                    serde_json::Value::Number(n) if n.as_i64() == Some(1) => return true,
                    serde_json::Value::String(s) if is_truthy_flag(s) => return true,
                    _ => {}
                }
            }
        }
        return false;
    }

    url::form_urlencoded::parse(bytes)
        .any(|(k, v)| matches!(k.as_ref(), "all_devices" | "allDevices") && is_truthy_flag(&v))
}

/// `POST /cp/logout` — logs out the user from the current device (or all devices when
/// `all_devices=1`/`true` is passed in the query string or POST JSON/form body), revokes other
/// stored database sessions when `all_devices=true`, regenerates session/CSRF tokens, and clears
/// Inertia history.
pub async fn logout(
    auth: Auth<User>,
    session: Session,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Redirect> {
    if requested_all_devices_logout(&mut request).await {
        let user_id = auth.user().await?.map(|user| user.id);
        let current_session_id = session.id();
        auth.logout().await?;

        if let Some(uid) = user_id {
            let session_cfg = &laravel::config().session;
            if session_cfg.driver == SessionDriver::Database {
                let delete_others = async move {
                    db::query!(
                        "DELETE FROM sessions WHERE user_id = {uid} AND id != {current_session_id}"
                    )
                    .delete()
                    .await
                };
                let res = if let Some(ref conn_name) = session_cfg.connection {
                    db::manager()
                        .using_connection(conn_name, delete_others)
                        .await
                } else {
                    delete_others.await
                };
                if let Err(err) = res {
                    tracing::warn!(
                        target: "stoke::auth",
                        user_id = uid,
                        error = %err,
                        "failed to revoke other stored database sessions during all-devices logout"
                    );
                }
            }
        }
    } else {
        auth.logout_current_device().await?;
    }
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

    if let Err(err) = event::dispatch(Registered { user: user.clone() }).await {
        tracing::warn!(
            target: "stoke::auth",
            error = %err,
            "failed to dispatch Registered event"
        );
    }
    auth.login(&user).await?;
    inertia.flash(
        "success",
        format!("Welcome to {}, {}!", config.brand.name, user.name),
    );

    Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "")))
}
