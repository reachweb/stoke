//! Pure-Rust TLS SMTP transport (`lettre` + `tokio1-rustls` + `aws-lc-rs`, zero OpenSSL)
//! registered under `laravel::mail` driver name `"smtp"` (`T11.4`, `R11.1 §1.2`).

use lettre::address::{Address as LettreAddress, Envelope as LettreEnvelope};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use laravel::mail::{Email, SentMessage, Transport};
use laravel::queue::Refused;

use crate::compat::mail::{SmtpEncryption, SmtpMailerSettings};

/// `laravel::mail::Transport` implementation backed by `lettre::AsyncSmtpTransport<Tokio1Executor>`.
///
/// Uses `Email::to_mime()` so RFC 5322 headers, `multipart/alternative` HTML+text bodies,
/// attachments, and BCC envelope secrecy match `laravel::mail` identically.
pub struct LettreSmtpTransport {
    transport: AsyncSmtpTransport<Tokio1Executor>,
}

impl LettreSmtpTransport {
    /// Builds a pooled pure-Rust SMTP transport from [`SmtpMailerSettings`].
    ///
    /// Fails cleanly when `MAIL_HOST` is missing or TLS/relay setup is invalid.
    pub fn from_settings(settings: SmtpMailerSettings) -> laravel::Result<Self> {
        let host = settings
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                laravel::Error::new(
                    500,
                    Refused::new("SMTP mailer is not configured: set MAIL_HOST in .env"),
                )
            })?;

        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }

        let mut builder = match settings.encryption {
            SmtpEncryption::StartTls => {
                let tls_params = TlsParameters::new(host.to_owned()).map_err(|err| {
                    laravel::Error::new(
                        500,
                        Refused::new(format!("SMTP STARTTLS configuration error: {err}")),
                    )
                })?;
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                    .port(settings.port)
                    .tls(Tls::Required(tls_params))
            }
            SmtpEncryption::Tls => {
                let tls_params = TlsParameters::new(host.to_owned()).map_err(|err| {
                    laravel::Error::new(
                        500,
                        Refused::new(format!("SMTP TLS configuration error: {err}")),
                    )
                })?;
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                    .port(settings.port)
                    .tls(Tls::Wrapper(tls_params))
            }
            SmtpEncryption::None => {
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                    .port(settings.port)
                    .tls(Tls::None)
            }
        }
        .timeout(Some(settings.timeout()));

        if let (Some(username), Some(password)) = (settings.username, settings.password) {
            builder = builder.credentials(Credentials::new(username, password));
        }

        Ok(Self {
            transport: builder.build(),
        })
    }
}

/// Converts a `laravel::mail::Email`'s `From` and all `To` + `Cc` + `Bcc` recipients into a
/// validated `lettre` SMTP [`LettreEnvelope`].
///
/// BCC recipients are included in the SMTP `RCPT TO` envelope while omitted from the MIME bytes
/// produced by [`Email::to_mime`].
pub fn build_smtp_envelope(email: &Email) -> laravel::Result<LettreEnvelope> {
    let from = email.from().email().parse::<LettreAddress>().map_err(|err| {
        laravel::Error::new(
            422,
            Refused::new(format!(
                "invalid SMTP sender address '{}': {err}",
                email.from().email()
            )),
        )
    })?;

    let mut recipients =
        Vec::with_capacity(email.to().len() + email.cc().len() + email.bcc().len());
    for addr in email
        .to()
        .iter()
        .chain(email.cc().iter())
        .chain(email.bcc().iter())
    {
        let parsed = addr.email().parse::<LettreAddress>().map_err(|err| {
            laravel::Error::new(
                422,
                Refused::new(format!(
                    "invalid SMTP recipient address '{}': {err}",
                    addr.email()
                )),
            )
        })?;
        recipients.push(parsed);
    }

    LettreEnvelope::new(Some(from), recipients).map_err(|err| {
        laravel::Error::new(
            422,
            Refused::new(format!("invalid SMTP envelope: {err}")),
        )
    })
}

impl Transport for LettreSmtpTransport {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        let envelope = build_smtp_envelope(email)?;
        let mime = email.to_mime().await?;

        match self.transport.send_raw(&envelope, &mime).await {
            Ok(response) => {
                let provider_id = response
                    .message()
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| email.id().to_owned());
                Ok(SentMessage::new(provider_id))
            }
            Err(err) => {
                if err.is_permanent() {
                    // Permanent 5xx SMTP rejections must not burn queue retries.
                    Err(laravel::Error::new(
                        502,
                        Refused::new(format!("SMTP server rejected message permanently: {err}")),
                    ))
                } else {
                    Err(laravel::Error::new(
                        503,
                        std::io::Error::other(format!("transient SMTP delivery error: {err}")),
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_host_fails_closed_with_descriptive_error() {
        let err = LettreSmtpTransport::from_settings(SmtpMailerSettings::default())
            .err()
            .expect("missing MAIL_HOST must fail");
        assert!(err.to_string().contains("MAIL_HOST"));
    }

    #[test]
    fn builds_transport_for_all_three_encryption_modes() {
        for mode in [
            SmtpEncryption::StartTls,
            SmtpEncryption::Tls,
            SmtpEncryption::None,
        ] {
            let settings = SmtpMailerSettings {
                host: Some("smtp.example.com".to_owned()),
                port: mode.default_port(),
                username: Some("user".to_owned()),
                password: Some("pass".to_owned()),
                encryption: mode,
                timeout_secs: 10,
            };
            assert!(LettreSmtpTransport::from_settings(settings).is_ok());
        }
    }
}
