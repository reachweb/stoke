//! Authentication event listeners that record security-relevant Control Panel auth lifecycle
//! transitions into the append-only SQL `audit_logs` table (`R7.1` Wave 3).
//!
//! Listeners never propagate persistence errors back into the authentication flow: failures are
//! logged via `tracing::warn!` so transient database or unmigrated-table conditions never block
//! sign-in, sign-out, or remember-me authentication.

use laravel::auth::events::{
    CurrentDeviceLoggedOut, LoggedIn, LoggedOut, LoginFailed, LoginThrottled, Registered,
};
use laravel::event::{Dispatcher, Event};
use laravel::model::create;
use laravel::rate_limit::{self, Limit};
use laravel::str::Str as _;

use crate::models::{AuditLog, User};

/// Maximum length of an untrusted login identifier persisted into `audit_logs.diff_summary`.
const MAX_AUDIT_LOGIN_CHARS: usize = 160;

/// Registers all Stoke Control Panel authentication audit listeners on `events`.
pub fn register_auth_audit_listeners(events: &mut Dispatcher) {
    events.listen(on_logged_in);
    events.listen(on_login_failed);
    events.listen(on_login_throttled);
    events.listen(on_logged_out);
    events.listen(on_current_device_logged_out);
    events.listen(on_registered);
}

/// Strips control characters and caps length so attacker-supplied login identifiers cannot inject
/// log lines or bloat `audit_logs`.
fn sanitize_login_label(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_AUDIT_LOGIN_CHARS)
        .collect()
}

async fn write_auth_audit(
    actor_id: Option<String>,
    action: &'static str,
    diff_summary: String,
    outcome: &'static str,
) {
    if let Err(err) = laravel::db::transaction(async move |_tx| {
        create!(AuditLog {
            actor_type: "human",
            actor_id: actor_id,
            transport: Some("cp".to_owned()),
            action: action,
            target_path: None,
            diff_summary: Some(diff_summary),
            before_hash: None,
            after_hash: None,
            outcome: outcome,
            duration_ms: None,
        })
        .await
    })
    .await
    {
        tracing::warn!(
            target: "stoke::auth::audit",
            action,
            error = %err,
            "failed to persist authentication audit log entry"
        );
    }
}

async fn on_logged_in(event: Event<LoggedIn<User>>) {
    let email = sanitize_login_label(&event.user.email);
    let summary = if event.remember {
        format!("Signed in ({email}; remember=true)")
    } else {
        format!("Signed in ({email}; remember=false)")
    };
    write_auth_audit(
        Some(event.user.id.to_string()),
        "auth.login",
        summary,
        "ok",
    )
    .await;
}

async fn on_login_failed(event: Event<LoginFailed<User>>) {
    let login = sanitize_login_label(&event.login);
    let actor_id = event.user.as_ref().map(|user| user.id.to_string());
    write_auth_audit(
        actor_id,
        "auth.login_failed",
        format!("Failed sign-in attempt for '{login}'"),
        "denied",
    )
    .await;
}

async fn on_login_throttled(event: Event<LoginThrottled>) {
    let login = sanitize_login_label(&event.login);
    let normalized = event.login.trim().ascii().to_lowercase();
    let network_bucket = crate::http::net::ip_rate_limit_bucket(event.ip);
    let coalesce_key = format!("audit:auth:login_throttled:{normalized}|{network_bucket}");
    let retry_secs = u64::try_from(event.retry_after.as_nanos().div_ceil(1_000_000_000))
        .unwrap_or(60)
        .max(1);

    // Coalesce repeated lockout-burst audit inserts to at most one DB row per minute per
    // `(login, ip_network)` (IPv4 exact / IPv6 `/64`) so unauthenticated flooding or IPv6
    // interface-ID rotation against a locked account cannot amplify database write load,
    // while still recording the exact client `event.ip` in the persisted audit summary.
    match rate_limit::attempt(&coalesce_key, Limit::per_minute(1)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) => {
            tracing::warn!(
                target: "stoke::auth::audit",
                ip = %event.ip,
                retry_secs,
                "coalesced repeated auth.login_throttled audit insert during active lockout burst"
            );
            return;
        }
        Err(err) => {
            tracing::warn!(
                target: "stoke::auth::audit",
                error = %err,
                "failed to check auth.login_throttled audit coalesce bucket; recording best-effort"
            );
        }
    }

    write_auth_audit(
        None,
        "auth.login_throttled",
        format!(
            "Throttled sign-in for '{login}' from {} (retry_after={retry_secs}s)",
            event.ip
        ),
        "throttled",
    )
    .await;
}

async fn on_logged_out(event: Event<LoggedOut<User>>) {
    let email = sanitize_login_label(&event.user.email);
    write_auth_audit(
        Some(event.user.id.to_string()),
        "auth.logout",
        format!("Signed out all devices ({email})"),
        "ok",
    )
    .await;
}

async fn on_current_device_logged_out(event: Event<CurrentDeviceLoggedOut<User>>) {
    let email = sanitize_login_label(&event.user.email);
    write_auth_audit(
        Some(event.user.id.to_string()),
        "auth.logout",
        format!("Signed out current device ({email})"),
        "ok",
    )
    .await;
}

async fn on_registered(event: Event<Registered<User>>) {
    let email = sanitize_login_label(&event.user.email);
    write_auth_audit(
        Some(event.user.id.to_string()),
        "auth.setup_registered",
        format!("Registered initial super-admin account ({email})"),
        "ok",
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::sanitize_login_label;

    #[test]
    fn sanitize_login_label_strips_control_chars_and_bounds_length() {
        assert_eq!(
            sanitize_login_label("  theo@fieldnotes.dev\r\nFAKE: ok\0 "),
            "theo@fieldnotes.devFAKE: ok"
        );
        let long = "a".repeat(500);
        assert_eq!(sanitize_login_label(&long).chars().count(), 160);
    }
}
