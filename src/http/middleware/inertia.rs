//! Inertia.js v3 middleware for the Stoke Control Panel (`/cp/*`).
//!
//! Scoped exclusively to Control Panel routes inside the `web` middleware group so
//! public site delivery and `/mcp` remain zero-Inertia and zero-session.

use laravel::config::app::Environment;
use laravel::http::Request;
use laravel::inertia::{self, Props, RootPage};
use laravel::view::Html;

pub use crate::http::handlers::cp::shared::SharedBrand;
use crate::http::handlers::cp::shared::build_shared_props;

/// Default Stoke Ink light-mode RGB (`#1B1B1F`). When `brand.accent_hex` matches this value,
/// we omit inline CSS overrides so `resources/css/app.css`'s calibrated light (`#1B1B1F` Ink +
/// `#FF5A4D` Coral) and dark (`#F5F5F6` Bone + `#FF6F62` Coral) tokens remain active.
const DEFAULT_ACCENT_RGB: (u8, u8, u8) = (27, 27, 31);

/// Strictly parses a `#RGB` or `#RRGGBB` CSS hex color into `(r, g, b)` bytes.
///
/// Rejects every other input (whitespace-only, named colors, CSS functions, `;`, `}`, `<`, etc.)
/// so downstream CSS generation is mathematically immune to CSS/HTML injection.
#[must_use]
pub fn parse_strict_hex_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            Some((r * 17, g * 17, b * 17))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b))
        }
        _ => None,
    }
}

fn srgb_channel_to_linear(channel: u8) -> f64 {
    let normalized = f64::from(channel) / 255.0;
    if normalized <= 0.03928 {
        normalized / 12.92
    } else {
        ((normalized + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    0.2126 * srgb_channel_to_linear(r)
        + 0.7152 * srgb_channel_to_linear(g)
        + 0.0722 * srgb_channel_to_linear(b)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_channel(channel: u8, factor: f64) -> u8 {
    (f64::from(channel) * factor).round().clamp(0.0, 255.0) as u8
}

/// Builds a server-side first-byte CSS custom property override block for a custom white-label
/// `brand.accent_hex`, validated strictly via [`parse_strict_hex_rgb`].
///
/// Returns `None` if `accent_hex` is invalid or matches the default Stoke Ink (`#1B1B1F`).
/// Every byte emitted in the returned CSS is formatted exclusively from parsed `u8` RGB channels.
#[must_use]
pub fn build_brand_accent_css(accent_hex: &str) -> Option<String> {
    let (r, g, b) = parse_strict_hex_rgb(accent_hex)?;
    if (r, g, b) == DEFAULT_ACCENT_RGB {
        return None;
    }

    let hr = scale_channel(r, 0.85);
    let hg = scale_channel(g, 0.85);
    let hb = scale_channel(b, 0.85);

    let lum = relative_luminance(r, g, b);
    let white_contrast = (1.0 + 0.05) / (lum + 0.05);
    let dark_contrast = (lum + 0.05) / (0.0041 + 0.05);
    let on_accent = if white_contrast >= dark_contrast {
        "#FFFFFF"
    } else {
        "#0D0D0F"
    };

    Some(format!(
        ":root,.dark{{\
         --accent-primary:#{r:02X}{g:02X}{b:02X};\
         --accent-primary-hover:#{hr:02X}{hg:02X}{hb:02X};\
         --accent-soft:rgb({r} {g} {b} / 0.12);\
         --border-accent-soft:rgb({r} {g} {b} / 0.35);\
         --bg-row-selected:rgb({r} {g} {b} / 0.08);\
         --border-focus:#{r:02X}{g:02X}{b:02X};\
         --fg-on-accent:{on_accent};\
         --signal:#{r:02X}{g:02X}{b:02X};\
         --signal-strong:#{r:02X}{g:02X}{b:02X};\
         --fg-on-signal:{on_accent};\
         }}"
    ))
}

/// Handles Inertia v3 requests for the Stoke Control Panel.
///
/// - Renders `resources/views/app.html` as the root document on initial visits, injecting a
///   CSP-nonce-protected `<style id="stoke-brand-accent">` when a custom `brand.accent_hex` is set.
/// - Resolves isolated Control Panel Vite tags and asset versioning strictly from
///   `public/vendor/stoke-cp/` (local HMR `hot`, on-disk manifest, or binary-embedded fallback)
///   so site developers completely own `public/build/` and `public/hot`.
/// - Shares Control Panel `brand` (`name`, `accentHex`, `cpPrefix`) resolved from
///   [`StokeConfig`] / [`AppState`] without using the reserved `head` prop name.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        let accent_hex = page
            .page()
            .props
            .get("brand")
            .and_then(|brand| brand.get("accentHex"))
            .and_then(serde_json::Value::as_str);

        let app_cfg = &laravel::config().app;
        let base_path = &app_cfg.base_path;
        let is_local = app_cfg.env == Environment::Local;
        let has_local_view = base_path.join("resources/views/app.html").is_file();

        let view_name = if has_local_view { "app" } else { "stoke::app" };
        let mut view = page.view(view_name);
        if let Some(css) = accent_hex.and_then(build_brand_accent_css) {
            view = view.with_html("brand_accent_css", Html::raw(css));
        }
        if let Some(tags) = crate::embedded_cp::render_cp_vite_tags(
            base_path,
            is_local,
            &["resources/css/app.css", "resources/js/app.tsx"],
            laravel::view::csp_nonce().as_deref(),
        ) {
            view = view.with_html("cp_vite_tags", Html::raw(tags));
        }
        view.render()
    }

    /// Computes Control Panel Inertia asset version strictly from Stoke's isolated CP Vite build
    /// (`public/vendor/stoke-cp/` or binary-embedded manifest), never reading the user's site
    /// `public/build/manifest.json`.
    fn version(&self) -> Option<String> {
        let app_cfg = &laravel::config().app;
        crate::embedded_cp::cp_manifest_version(
            &app_cfg.base_path,
            app_cfg.env == Environment::Local,
        )
    }

    fn configure(&self, config: inertia::Config) -> inertia::Config {
        config.encrypt_history(true)
    }

    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        build_shared_props(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::{build_brand_accent_css, parse_strict_hex_rgb};

    #[test]
    fn parse_strict_hex_rgb_accepts_valid_3_and_6_digit_hex_and_rejects_injections() {
        assert_eq!(parse_strict_hex_rgb("#1B1B1F"), Some((27, 27, 31)));
        assert_eq!(parse_strict_hex_rgb(" #0f766e "), Some((15, 118, 110)));
        assert_eq!(parse_strict_hex_rgb("#abc"), Some((170, 187, 204)));

        // CSS / HTML injection attempts must be strictly rejected.
        for malicious in [
            "",
            "red",
            "#12345",
            "#1234567",
            "#1B1B1F; } </style><script>alert(1)</script>",
            "expression(alert(1))",
            "rgb(27, 27, 31)",
            "#GGGGGG",
            "#123\n}",
        ] {
            assert_eq!(
                parse_strict_hex_rgb(malicious),
                None,
                "expected `{malicious}` to be rejected"
            );
            assert_eq!(build_brand_accent_css(malicious), None);
        }
    }

    #[test]
    fn build_brand_accent_css_skips_default_and_formats_custom_colors_safely() {
        assert_eq!(build_brand_accent_css("#1B1B1F"), None);
        assert_eq!(build_brand_accent_css("#1b1b1f"), None);

        let dark_accent_css = build_brand_accent_css("#0F766E").expect("custom accent CSS");
        assert!(dark_accent_css.contains("--accent-primary:#0F766E;"));
        assert!(dark_accent_css.contains("--border-focus:#0F766E;"));
        assert!(dark_accent_css.contains("--fg-on-accent:#FFFFFF;"));
        assert!(dark_accent_css.contains("--signal:#0F766E;"));
        assert!(dark_accent_css.contains("--signal-strong:#0F766E;"));
        assert!(dark_accent_css.contains("--fg-on-signal:#FFFFFF;"));
        assert!(dark_accent_css.contains("--border-accent-soft:rgb(15 118 110 / 0.35);"));
        assert!(dark_accent_css.contains("--bg-row-selected:rgb(15 118 110 / 0.08);"));
        assert!(!dark_accent_css.contains('<'));

        let bright_accent_css = build_brand_accent_css("#FBBF24").expect("bright accent CSS");
        assert!(bright_accent_css.contains("--accent-primary:#FBBF24;"));
        assert!(bright_accent_css.contains("--fg-on-accent:#0D0D0F;"));
        assert!(bright_accent_css.contains("--fg-on-signal:#0D0D0F;"));
    }
}
