//! Inertia.js v3 compatibility adapter for Stoke's Control Panel.
//!
//! Isolates CP handlers from `laravel::inertia` / `inertia-laravel-rust` 0.1.x API churn:
//! - Converts CMS validation diagnostics into Inertia [`ValidationErrors`] or
//!   [`laravel::validation::InvalidInput`] with normalized dot-notation field paths
//!   (e.g., `data.blocks[1].cta_url` -> `data.blocks.1.cta_url`).
//! - Wraps Inertia page rendering and redirect-back-with-errors responses.
//! - Wraps Reverb live-prop binding ([`live_on_private`] and [`live_on_event`]).

use laravel::broadcast::{Broadcast, Channel};
use laravel::inertia::{self, HttpResponse, Inertia, IntoProps, Page, Prop, ValidationErrors};
use laravel::validation::InvalidInput;
use serde::{Deserialize, Serialize};

/// Normalized field validation diagnostic convertible from CMS Blueprint validation errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldError {
    /// Field path in dot or bracket notation (e.g. `slug` or `data.blocks[1].cta_url`).
    pub field_path: String,
    /// Human-readable validation message shown next to the field.
    pub message: String,
}

impl FieldError {
    /// Create a new field validation diagnostic.
    #[must_use]
    pub fn new(field_path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field_path: field_path.into(),
            message: message.into(),
        }
    }
}

/// Normalize bracketed array indices and keys in a field path into dot notation for Inertia error
/// bags.
///
/// Examples:
/// - `data.blocks[1].cta_url` -> `data.blocks.1.cta_url`
/// - `blocks[0][2].label` -> `blocks.0.2.label`
/// - `blocks[0]label` -> `blocks.0.label`
/// - `blocks['cta']` -> `blocks.cta`
/// - `[0].title` -> `0.title`
/// - `slug` -> `slug`
#[must_use]
pub fn normalize_field_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let mut rest = path.trim();

    while !rest.is_empty() {
        rest = rest.trim_start_matches(['.', ']']);
        if rest.is_empty() {
            break;
        }

        if let Some(after_open) = rest.strip_prefix('[') {
            let (inner, remaining) = match after_open.find(']') {
                Some(end) => (&after_open[..end], &after_open[end + 1..]),
                None => (after_open, ""),
            };
            let inner = strip_surrounding_quotes(inner.trim()).trim();
            if !inner.is_empty() {
                segments.push(inner);
            }
            rest = remaining;
        } else {
            let end = rest.find(['.', '[', ']']).unwrap_or(rest.len());
            let seg = rest[..end].trim();
            if !seg.is_empty() {
                segments.push(seg);
            }
            rest = &rest[end..];
        }
    }

    segments.join(".")
}

fn strip_surrounding_quotes(segment: &str) -> &str {
    segment
        .strip_prefix('\'')
        .and_then(|inner| inner.strip_suffix('\''))
        .or_else(|| {
            segment
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
        })
        .unwrap_or(segment)
}

/// Convert CMS validation diagnostics into Inertia's [`ValidationErrors`] using dot-notation keys.
#[must_use]
pub fn to_inertia_errors(diagnostics: &[FieldError]) -> ValidationErrors {
    let mut errors = ValidationErrors::new();
    for diagnostic in diagnostics {
        let dot_path = normalize_field_path(&diagnostic.field_path);
        if dot_path.is_empty() {
            continue;
        }
        errors.add(dot_path, &diagnostic.message);
    }
    errors
}

/// Convert CMS validation diagnostics into [`InvalidInput`].
///
/// Returning `Err(to_invalid_input(...).into())` from a handler automatically flashes errors to
/// Inertia's `errors` prop on `web` routes and renders a `422 Unprocessable Content` JSON payload
/// on API/JSON requests.
#[must_use]
pub fn to_invalid_input(diagnostics: &[FieldError], form: Option<&str>) -> InvalidInput {
    let mut errors = InvalidInput::new();
    for diagnostic in diagnostics {
        let dot_path = normalize_field_path(&diagnostic.field_path);
        if dot_path.is_empty() {
            continue;
        }
        errors.add(dot_path, &diagnostic.message);
    }
    match form {
        Some(name) => errors.for_form(name),
        None => errors,
    }
}

/// Render an Inertia Control Panel page component with the given props.
///
/// Note: Never pass a prop named `head` (or `head.*`) — `laravel::inertia` reserves `head` for
/// document head management and fails the render with `PropError`.
pub fn render_cp(component: &'static str, props: impl IntoProps) -> Page {
    inertia::render(component, props)
}

/// Redirect back with CMS Blueprint validation errors flashed into Inertia's error bag.
#[must_use]
pub fn back_with_field_errors(inertia: &Inertia, diagnostics: &[FieldError]) -> HttpResponse {
    inertia.back_with_errors(to_inertia_errors(diagnostics))
}

/// Attach a Reverb private-channel live-reload listener to an existing [`Prop`].
///
/// Isolates `Channel::private` + `inertia::on_channel::<E>` so CP handlers never bind directly
/// to 0.1.x live-prop listener signatures.
pub fn live_on_private<E: Broadcast>(prop: Prop, channel_name: &str) -> laravel::Result<Prop> {
    let channel = Channel::private(channel_name)?;
    Ok(prop.live(inertia::on_channel::<E>(channel)))
}

/// Attach two Reverb private-channel live-reload listeners to an existing [`Prop`] with a
/// configurable throttle duration in milliseconds (defaulting to `500ms` when `None`).
pub fn live_on_private_pair<E1: Broadcast, E2: Broadcast>(
    prop: Prop,
    channel_name: &str,
    throttle_ms: Option<u64>,
) -> laravel::Result<Prop> {
    let ch1 = Channel::private(channel_name)?;
    let ch2 = Channel::private(channel_name)?;
    let mut listeners = inertia::on_channel::<E1>(ch1);
    listeners.extend(inertia::on_channel::<E2>(ch2));
    let mut live_prop = prop.live(listeners);
    if let Some(ms) = throttle_ms {
        live_prop = live_prop.throttle(std::time::Duration::from_millis(ms));
    }
    Ok(live_prop)
}

/// Attach Reverb live-reload listeners derived from a concrete broadcast event instance.
///
/// Uses all channels returned by `event.broadcast_on()` and the event's `broadcast_as()` name.
pub fn live_on_event<E: Broadcast>(prop: Prop, event: &E) -> laravel::Result<Prop> {
    let listeners = inertia::on(event)?;
    Ok(prop.live(listeners))
}
