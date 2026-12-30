//! Read-only Laravel session cookie authentication inspection for `require_login: true` forms
//! without starting a session or emitting `Set-Cookie` headers to anonymous visitors.

use laravel::config::session::Driver as SessionDriver;
use laravel::db::{self, col};
use laravel::http::Request;
use serde_json::Value as JsonValue;
use subtle::ConstantTimeEq as _;

use crate::http::handlers::forms::current_utc;
use crate::http::handlers::http_utils::percent_decode_utf8;
use crate::models::User;
use crate::services::form_spam::extract_raw_cookie;

/// Read-only lookup of an authenticated user ID from an existing encrypted Laravel session cookie.
///
/// - Verifies `laravel-rust`'s `HMAC-SHA1(key, cookie_name || "v2")|` cookie-name binding prefix.
/// - Decodes percent-encoded cookie bytes without mangling literal `+` into spaces.
/// - Enforces session expiration on BOTH `SessionDriver::Database` (`last_activity >= cutoff`)
///   AND `SessionDriver::Cookie` (`payload["expires"] > now`).
pub(crate) async fn resolve_authenticated_user_id_readonly(request: &Request) -> Option<i64> {
    let config = laravel::config();
    let cookie_name = config.session.cookie.as_str();
    let raw_cookie = extract_raw_cookie(request.headers(), cookie_name)?;
    let decoded_cookie = percent_decode_utf8(&raw_cookie).unwrap_or(raw_cookie);

    let encrypter = request.encrypter().ok()?;
    let decrypted = encrypter.decrypt_string(&decoded_cookie).ok()?;
    let (prefix_hex, value) = decrypted.split_once('|')?;
    let expected_match = encrypter.keys().any(|key| {
        let expected = laravel_cookie_prefix_hex(cookie_name, key);
        bool::from(prefix_hex.as_bytes().ct_eq(expected.as_bytes()))
    });
    if !expected_match {
        return None;
    }

    match config.session.driver {
        SessionDriver::Database => {
            if value.is_empty()
                || value.len() > 128
                || !value.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return None;
            }
            let lifetime_secs = config.session.lifetime.as_secs();
            let cutoff = laravel::now().timestamp() - std::time::Duration::from_secs(lifetime_secs);
            let uid: Option<i64> = db::table(config.session.table.as_str())
                .filter(col("id").eq(value) & col("last_activity").ge(cutoff))
                .value("user_id")
                .await
                .ok()
                .flatten();
            let uid = uid?;
            let exists = User::query().filter(User::id.eq(uid)).exists().await.ok()?;
            exists.then_some(uid)
        }
        SessionDriver::Cookie => {
            let payload: JsonValue = serde_json::from_str(value).ok()?;
            // Enforce `laravel-rust-http` `CookiePayload.expires > now` (fail closed if missing/expired).
            let expires = payload.get("expires").and_then(JsonValue::as_u64)?;
            let now_secs = u64::try_from(current_utc().timestamp()).ok()?;
            if expires <= now_secs {
                return None;
            }
            let data = payload.get("data")?;
            let uid = data
                .get("_auth")
                .and_then(|a| a.get("web"))
                .and_then(|w| w.get("id"))
                .or_else(|| data.get("_auth.web.id"))
                .and_then(JsonValue::as_i64)?;
            let exists = User::query().filter(User::id.eq(uid)).exists().await.ok()?;
            exists.then_some(uid)
        }
        _ => None,
    }
}

/// Computes `hex(HMAC-SHA1(key, cookie_name || "v2"))` matching `laravel-rust-http`'s
/// `EncryptCookies` cookie-name binding prefix.
pub(crate) fn laravel_cookie_prefix_hex(cookie_name: &str, key: &[u8]) -> String {
    let mut msg = Vec::with_capacity(cookie_name.len() + 2);
    msg.extend_from_slice(cookie_name.as_bytes());
    msg.extend_from_slice(b"v2");
    hex::encode(hmac_sha1(key, &msg))
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        key_block[..20].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1_digest(&inner);

    let mut outer = [0u8; 84];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha1_matches_rfc_2202_test_vector_2() {
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(hex::encode(mac), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn cookie_prefix_binds_cookie_name_distinctly() {
        let key = [7u8; 32];
        let sess = laravel_cookie_prefix_hex("laravel_session", &key);
        let other = laravel_cookie_prefix_hex("xsrf_token", &key);
        assert_eq!(sess.len(), 40);
        assert_ne!(sess, other);
    }
}
