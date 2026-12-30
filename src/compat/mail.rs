//! Compatibility adapter isolating Stoke's Mail / SMTP transport setup from `laravel::mail`
//! internals (`T11.4`, `R11.1 §1`).
//!
//! - Configures the `"smtp"` custom mailer in `Config::mail` via `configure_stoke_mail`.
//! - Registers Stoke's pure-Rust `lettre` (`tokio1-rustls` + `aws-lc-rs`, zero OpenSSL) SMTP
//!   driver factory via `register_stoke_mail_drivers`.
//! - Exposes a secret-free [`MailHealthSummary`] for the Control Panel Connect tab.

use std::fmt;
use std::time::Duration;

use laravel::config::mail::{CustomMailer, MailerConfig};
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use serde::{Deserialize, Serialize};

use crate::services::mail_smtp::LettreSmtpTransport;

/// Default SMTP STARTTLS submission port (RFC 6409).
pub const DEFAULT_SMTP_STARTTLS_PORT: u16 = 587;
/// Default implicit TLS (SMTPS) port (RFC 8314).
pub const DEFAULT_SMTP_TLS_PORT: u16 = 465;
/// Default plaintext local dev relay port (e.g. Mailpit / Mailhog).
pub const DEFAULT_SMTP_PLAIN_PORT: u16 = 1025;
/// Default SMTP connection + command timeout in seconds.
pub const DEFAULT_SMTP_TIMEOUT_SECS: u64 = 15;
/// Hard ceiling for SMTP connection + command timeout in seconds.
pub const MAX_SMTP_TIMEOUT_SECS: u64 = 60;

/// Supported TLS modes for Stoke's custom `lettre` SMTP transport (`MAIL_ENCRYPTION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpEncryption {
    /// Required STARTTLS upgrade (`AsyncSmtpTransport::starttls_relay`; fails closed if server does not upgrade).
    #[default]
    StartTls,
    /// Implicit TLS wrapper (`AsyncSmtpTransport::relay`, typically port 465).
    Tls,
    /// Unencrypted TCP (`builder_dangerous`), intended only for local dev tools (Mailpit/Mailhog) or private relays.
    None,
}

impl SmtpEncryption {
    /// Parses `MAIL_ENCRYPTION` (`starttls` | `tls` | `smtps` | `none` | `plain`).
    #[must_use]
    pub fn from_env_str(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("tls" | "smtps" | "ssl") => Self::Tls,
            Some("none" | "plain" | "off" | "false") => Self::None,
            _ => Self::StartTls,
        }
    }

    /// Default port matching this encryption mode.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::StartTls => DEFAULT_SMTP_STARTTLS_PORT,
            Self::Tls => DEFAULT_SMTP_TLS_PORT,
            Self::None => DEFAULT_SMTP_PLAIN_PORT,
        }
    }
}

/// Typed SMTP mailer settings persisted on `MailerConfig::Custom("smtp")`.
///
/// Never prints `password` in [`Debug`] output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpMailerSettings {
    pub host: Option<String>,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub encryption: SmtpEncryption,
    pub timeout_secs: u64,
}

impl fmt::Debug for SmtpMailerSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpMailerSettings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("encryption", &self.encryption)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

impl Default for SmtpMailerSettings {
    fn default() -> Self {
        Self {
            host: None,
            port: DEFAULT_SMTP_STARTTLS_PORT,
            username: None,
            password: None,
            encryption: SmtpEncryption::StartTls,
            timeout_secs: DEFAULT_SMTP_TIMEOUT_SECS,
        }
    }
}

impl SmtpMailerSettings {
    /// Reads SMTP settings from `.env` (`MAIL_HOST`, `MAIL_PORT`, `MAIL_USERNAME`,
    /// `MAIL_PASSWORD`, `MAIL_ENCRYPTION`, `MAIL_TIMEOUT_SECS`).
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let host = env
            .get::<String>("MAIL_HOST")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let encryption = SmtpEncryption::from_env_str(
            env.get::<String>("MAIL_ENCRYPTION").as_deref(),
        );
        let port = env
            .get::<u16>("MAIL_PORT")
            .filter(|&p| p > 0)
            .unwrap_or_else(|| encryption.default_port());
        let username = env
            .get::<String>("MAIL_USERNAME")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let password = env
            .get::<String>("MAIL_PASSWORD")
            .filter(|s| !s.is_empty());
        let timeout_secs = env
            .get::<u64>("MAIL_TIMEOUT_SECS")
            .unwrap_or(DEFAULT_SMTP_TIMEOUT_SECS)
            .clamp(1, MAX_SMTP_TIMEOUT_SECS);

        Self {
            host,
            port,
            username,
            password,
            encryption,
            timeout_secs,
        }
    }

    /// Returns the effective connection + command timeout duration.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    /// Returns `true` when `MAIL_HOST` is configured.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.host.as_deref().is_some_and(|h| !h.trim().is_empty())
    }
}

/// Secret-free mailer health summary exposed to the Control Panel Connect tab (`F6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailHealthSummary {
    pub default_mailer: String,
    pub driver: String,
    pub configured: bool,
    pub from_address: String,
    pub from_name: Option<String>,
    pub queue_name: String,
    pub available_mailers: Vec<String>,
}

/// Registers Stoke's custom `"smtp"` mailer in `config.mail` from the loaded environment.
///
/// Called inside `StokeCoreProvider::config` so `MAIL_MAILER=smtp` is always valid at boot even
/// when `MAIL_HOST` is omitted in local dev (the transport fails cleanly on first send if unset).
pub fn configure_stoke_mail(config: &mut Config, env: &Env) {
    let smtp_settings = SmtpMailerSettings::from_env(env);
    config.mail.add_mailer(
        "smtp",
        MailerConfig::custom("smtp").settings(smtp_settings),
    );
}

/// Registers Stoke's custom `"smtp"` mail transport factory with `laravel::mail`.
///
/// Called inside `Application::configure().with_services(...)`.
pub fn register_stoke_mail_drivers(app: &mut Registrar) {
    app.mail().extend("smtp", |_container, definition| async move {
        let settings = definition.settings::<SmtpMailerSettings>()?.clone();
        LettreSmtpTransport::from_settings(settings)
    });
}

/// Computes a secret-free [`MailHealthSummary`] from the booted Laravel [`Config`].
#[must_use]
pub fn mail_health_summary(config: &Config) -> MailHealthSummary {
    let mail = &config.mail;
    let default_mailer = mail.default.clone();
    let (driver, configured) = match mail.mailers.get(&default_mailer) {
        Some(MailerConfig::Log) => ("log".to_owned(), true),
        Some(MailerConfig::Resend(resend)) => (
            "resend".to_owned(),
            !resend.key.trim().is_empty(),
        ),
        Some(MailerConfig::Ses(ses)) => (
            "ses".to_owned(),
            ses.region.as_deref().is_some_and(|r| !r.trim().is_empty()),
        ),
        Some(MailerConfig::Failover(failover)) => (
            "failover".to_owned(),
            !failover.mailers.is_empty(),
        ),
        Some(MailerConfig::Custom(CustomMailer { driver, settings })) => {
            let is_cfg = if driver.eq_ignore_ascii_case("smtp") {
                laravel::config::DriverSettings::downcast::<SmtpMailerSettings>(
                    settings.as_ref(),
                    "mailer `smtp`",
                )
                .is_ok_and(SmtpMailerSettings::is_configured)
            } else {
                true
            };
            (driver.clone(), is_cfg)
        }
        Some(_) => ("custom".to_owned(), true),
        None => ("unknown".to_owned(), false),
    };

    let available_mailers = mail.mailers.keys().cloned().collect();

    MailHealthSummary {
        default_mailer,
        driver,
        configured,
        from_address: mail.from.email().to_owned(),
        from_name: mail.from.name().map(str::to_owned),
        queue_name: mail
            .queue
            .clone()
            .unwrap_or_else(|| "mail".to_owned()),
        available_mailers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smtp_encryption_defaults_and_debug_redacts_password() {
        assert_eq!(SmtpEncryption::from_env_str(None), SmtpEncryption::StartTls);
        assert_eq!(
            SmtpEncryption::from_env_str(Some("smtps")),
            SmtpEncryption::Tls
        );
        assert_eq!(
            SmtpEncryption::from_env_str(Some("none")),
            SmtpEncryption::None
        );

        let settings = SmtpMailerSettings {
            host: Some("smtp.example.com".to_owned()),
            port: 587,
            username: Some("postmaster".to_owned()),
            password: Some("super-secret-smtp-pass".to_owned()),
            encryption: SmtpEncryption::StartTls,
            timeout_secs: 15,
        };
        let dbg = format!("{settings:?}");
        assert!(!dbg.contains("super-secret-smtp-pass"));
        assert!(dbg.contains("[REDACTED]"));
    }
}
