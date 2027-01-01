//! CMS-owned MiniJinja [`TemplateEngine`], `SafePath`-validated loader, [`RenderScope`] RAII
//! guard, structured [`ValidationDiagnostic`] mapping, and debounced hot-reload [`TemplateWatcher`]
//! (`T2.2`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::io::ErrorKind as IoErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arc_swap::ArcSwap;
use chrono::{DateTime, Utc};
use minijinja::{
    AutoEscape, Environment, ErrorKind as MiniJinjaErrorKind, UndefinedBehavior, Value,
};
use notify::{EventKind, PathOp, RecommendedWatcher};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use serde::Serialize;

use stoke_core::fs::{SafePath, SafePathError};
use stoke_core::store::ContentGraph;
use stoke_core::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic, truncate_actual,
};

use crate::filters::{DefaultMediaUrlResolver, MediaUrlResolver, register_filters};
use crate::forms::{
    DefaultFormTokenSigner, FormFlashState, FormTokenSigner, register_form_functions,
};
use crate::functions::{DefaultTemplateTranslator, TemplateTranslator, register_functions};
use crate::seo::register_seo_function;
use crate::vite::{SiteViteResolver, register_vite_functions};

/// Default MiniJinja VM recursion limit locked by `R2.1 §4.3`.
pub const DEFAULT_RECURSION_LIMIT: usize = 64;

/// Default MiniJinja VM instruction fuel cap (`R6.1 GAP-3`, `T6.1`) preventing runaway nested
/// loops from exhausting CPU during public SSR, Live Preview, or MCP `render_route_preview`.
pub const DEFAULT_TEMPLATE_FUEL: u64 = 1_000_000;

/// Maximum number of distinct referenced entry IDs recorded during a Live Preview render.
pub const MAX_RECORDED_PREVIEW_ENTRIES: usize = 256;

/// Bounded, thread-safe collector for entry IDs referenced during an authenticated Control Panel
/// Live Preview render (`visual_edit_markers == true`).
///
/// Explicit `{{ stoke_entry(item) }}` markers live in a dedicated priority bucket so large
/// implicit `collection()` queries earlier in a template (for example `collection('articles') | length`)
/// never starve explicit click-through cards out of the [`MAX_RECORDED_PREVIEW_ENTRIES`] budget.
#[derive(Debug, Default)]
pub struct PreviewEntryCollector {
    excluded_entry_id: Option<String>,
    inner: Mutex<PreviewEntryCollectorState>,
}

#[derive(Debug, Default)]
struct PreviewEntryCollectorState {
    explicit: Vec<String>,
    implicit: Vec<String>,
}

impl PreviewEntryCollector {
    /// Creates an empty preview entry collector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a preview entry collector that skips `entry_id` (such as the entry currently
    /// being edited) so self-references never consume capacity.
    #[must_use]
    pub fn with_excluded_entry(entry_id: impl Into<String>) -> Self {
        let id = entry_id.into();
        Self {
            excluded_entry_id: (!id.is_empty()).then_some(id),
            inner: Mutex::new(PreviewEntryCollectorState::default()),
        }
    }

    /// Records an implicitly accessed entry ID (`collection()`, `entry_by_id()`, `entries`, `link`).
    pub fn record_implicit(&self, entry_id: &str) {
        self.record(entry_id, false);
    }

    /// Records an explicitly instrumented `{{ stoke_entry(...) }}` entry ID with priority over
    /// implicit collection queries.
    pub fn record_explicit(&self, entry_id: &str) {
        self.record(entry_id, true);
    }

    fn record(&self, entry_id: &str, explicit: bool) {
        if entry_id.is_empty() || self.excluded_entry_id.as_deref() == Some(entry_id) {
            return;
        }
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if explicit {
            if state.explicit.len() < MAX_RECORDED_PREVIEW_ENTRIES
                && !state.explicit.iter().any(|id| id == entry_id)
            {
                state.explicit.push(entry_id.to_owned());
            }
        } else if state.implicit.len() < MAX_RECORDED_PREVIEW_ENTRIES
            && !state.implicit.iter().any(|id| id == entry_id)
            && !state.explicit.iter().any(|id| id == entry_id)
        {
            state.implicit.push(entry_id.to_owned());
        }
    }

    /// Returns deduplicated entry IDs (explicit `stoke_entry()` markers first, then remaining
    /// implicit references), bounded to [`MAX_RECORDED_PREVIEW_ENTRIES`].
    #[must_use]
    pub fn snapshot_ids(&self) -> Vec<String> {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::with_capacity(
            (state.explicit.len() + state.implicit.len()).min(MAX_RECORDED_PREVIEW_ENTRIES),
        );
        for id in &state.explicit {
            if out.len() >= MAX_RECORDED_PREVIEW_ENTRIES {
                break;
            }
            out.push(id.clone());
        }
        for id in &state.implicit {
            if out.len() >= MAX_RECORDED_PREVIEW_ENTRIES {
                break;
            }
            if !out.iter().any(|existing| existing == id) {
                out.push(id.clone());
            }
        }
        out
    }
}

/// Default template hot-reload filesystem debounce duration.
pub const DEFAULT_WATCHER_DEBOUNCE: Duration = Duration::from_millis(100);

/// Allowed template file extensions scanned and served by [`TemplateEngine`].
pub const ALLOWED_TEMPLATE_EXTENSIONS: &[&str] =
    &["html", "htm", "jinja", "jinja2", "j2", "xml", "txt", "json"];

/// Maximum template file size read by the loader (4 MiB).
const MAX_TEMPLATE_FILE_BYTES: u64 = 4 * 1024 * 1024;

// =============================================================================
// RenderScope & RAII Thread-Local Guard
// =============================================================================

/// Request-scoped content context bound during synchronous [`TemplateEngine::render_with_graph`]
/// calls so global template functions (`collection()`, `entry_by_id()`, `nav()`, `taxonomy()`,
/// `global()`, and `absolute_url`) read a consistent immutable [`ContentGraph`] snapshot.
#[derive(Debug, Clone)]
pub struct RenderScope {
    /// Immutable content graph snapshot for this render.
    pub graph: Arc<ContentGraph>,
    /// Active site handle (e.g. `"default"`, `"en"`, `"fr"`).
    pub site: String,
    /// Active normalized request path used for `nav()` `is_current` / `is_parent` flags.
    pub current_path: String,
    /// Whether draft and future-dated entries are visible during this render.
    pub include_drafts: bool,
    /// Whether visual Click-to-Edit `data-stoke-*` overlay attributes are emitted during this
    /// render. Strictly `false` by default (public SSR, static export, and MCP previews); enabled
    /// only in authenticated Control Panel Live Preview renders.
    pub visual_edit_markers: bool,
    /// Optional explicit clock override for deterministic tests / previews (`Utc::now()` if `None`).
    pub now: Option<DateTime<Utc>>,
    /// Whether `vite()` may use local `public/hot` HMR when enabled on the engine (default `true`).
    /// Forced to `false` during `stoke build --static` and `stoke validate`.
    pub allow_vite_hmr: bool,
    /// Optional one-shot PRG form flash state hydrated from a verified `stoke_form_flash` cookie.
    pub form_flash: Option<Arc<FormFlashState>>,
    /// When `true` (`stoke build --static`), forms omit baked per-request `_stoke_form_sig`
    /// timestamps and point to `/forms/{handle}/token` so exported HTML stays cache-safe.
    pub form_static_export: bool,
    /// Optional canonical base URL prepended to form actions in static export mode.
    pub form_action_base_url: Option<String>,
    /// Optional collector populated strictly during authenticated CP Live Preview renders
    /// (`visual_edit_markers == true`) with distinct entry IDs accessed via `collection()`,
    /// `entry_by_id()`, `entries` relations, entry `link` fields, and `stoke_entry()`. Always
    /// `None` on public SSR, static export, and MCP previews.
    pub referenced_entries: Option<Arc<PreviewEntryCollector>>,
    /// Interior-mutable flag set to `true` whenever a live (non-static-export) `{{ form(...) }}`
    /// or `{{ form_open(...) }}` helper executes during this render. Signals `public::resolve` to
    /// emit `Cache-Control: private, no-store` so single-use `_stoke_form_sig` tokens and Altcha
    /// challenges are never shared across visitors via `StaticHtmlCache` or CDNs.
    rendered_live_form: Arc<AtomicBool>,
}

impl RenderScope {
    /// Creates a public [`RenderScope`] (`include_drafts = false`, `visual_edit_markers = false`,
    /// live clock).
    #[must_use]
    pub fn new(
        graph: Arc<ContentGraph>,
        site: impl Into<String>,
        current_path: impl Into<String>,
    ) -> Self {
        Self {
            graph,
            site: site.into(),
            current_path: current_path.into(),
            include_drafts: false,
            visual_edit_markers: false,
            now: None,
            allow_vite_hmr: true,
            form_flash: None,
            form_static_export: false,
            form_action_base_url: None,
            referenced_entries: None,
            rendered_live_form: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Marks this render as having emitted a live form with per-request signed tokens/challenges.
    pub fn mark_live_form_rendered(&self) {
        self.rendered_live_form.store(true, Ordering::Release);
    }

    /// Returns `true` if a live form was rendered during this scope.
    #[must_use]
    pub fn rendered_live_form(&self) -> bool {
        self.rendered_live_form.load(Ordering::Acquire)
    }

    /// Returns a shared handle to the `rendered_live_form` flag so callers that transfer `self`
    /// into [`TemplateEngine::render_with_graph`] can inspect it after rendering completes.
    #[must_use]
    pub fn live_form_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.rendered_live_form)
    }

    /// Attaches a collector for referenced entry IDs accessed during CP Live Preview renders.
    #[must_use]
    pub fn with_referenced_entries_collector(
        mut self,
        collector: Arc<PreviewEntryCollector>,
    ) -> Self {
        self.referenced_entries = Some(collector);
        self
    }

    /// Attaches a verified one-shot PRG [`FormFlashState`] for `{{ form(...) }}` helpers.
    #[must_use]
    pub fn with_form_flash(mut self, flash: FormFlashState) -> Self {
        self.form_flash = Some(Arc::new(flash));
        self
    }

    /// Enables or disables cache-safe static-export form rendering (`stoke build --static`).
    #[must_use]
    pub const fn with_form_static_export(mut self, enabled: bool) -> Self {
        self.form_static_export = enabled;
        self
    }

    /// Sets an optional base URL prepended to form actions during static export.
    #[must_use]
    pub fn with_form_action_base_url(mut self, base_url: Option<String>) -> Self {
        self.form_action_base_url = base_url;
        self
    }

    /// Sets whether draft and future-dated entries are visible during this render.
    #[must_use]
    pub const fn with_include_drafts(mut self, include_drafts: bool) -> Self {
        self.include_drafts = include_drafts;
        self
    }

    /// Sets whether preview-only visual Click-to-Edit `data-stoke-*` markers are emitted.
    #[must_use]
    pub const fn with_visual_edit_markers(mut self, visual_edit_markers: bool) -> Self {
        self.visual_edit_markers = visual_edit_markers;
        self
    }

    /// Overrides the reference UTC clock for publication visibility checks.
    #[must_use]
    pub const fn with_now(mut self, now: DateTime<Utc>) -> Self {
        self.now = Some(now);
        self
    }

    /// Controls whether `vite()` may use local `public/hot` HMR during this render.
    #[must_use]
    pub const fn with_allow_vite_hmr(mut self, allow: bool) -> Self {
        self.allow_vite_hmr = allow;
        self
    }

    /// Returns the effective UTC timestamp for this render.
    #[must_use]
    pub fn effective_now(&self) -> DateTime<Utc> {
        self.now.unwrap_or_else(Utc::now)
    }
}

thread_local! {
    static ACTIVE_RENDER_SCOPE: RefCell<Option<RenderScope>> = const { RefCell::new(None) };
}

struct RenderScopeGuard {
    previous: Option<RenderScope>,
    previous_open_forms: Vec<crate::forms::OpenFormState>,
}

impl RenderScopeGuard {
    fn enter(scope: RenderScope) -> Self {
        let previous = ACTIVE_RENDER_SCOPE.with(|slot| slot.borrow_mut().replace(scope));
        let previous_open_forms = crate::forms::swap_open_form_stack(Vec::new());
        Self {
            previous,
            previous_open_forms,
        }
    }
}

impl Drop for RenderScopeGuard {
    fn drop(&mut self) {
        let prev = self.previous.take();
        ACTIVE_RENDER_SCOPE.with(|slot| {
            *slot.borrow_mut() = prev;
        });
        let prev_forms = std::mem::take(&mut self.previous_open_forms);
        let _ = crate::forms::swap_open_form_stack(prev_forms);
    }
}

/// Runs `f` against the active thread-local [`RenderScope`], returning a MiniJinja error if
/// called outside [`TemplateEngine::render_with_graph`].
pub(crate) fn with_render_scope<R>(
    f: impl FnOnce(&RenderScope) -> R,
) -> Result<R, minijinja::Error> {
    ACTIVE_RENDER_SCOPE.with(|slot| {
        let borrow = slot.borrow();
        let Some(scope) = borrow.as_ref() else {
            return Err(minijinja::Error::new(
                MiniJinjaErrorKind::InvalidOperation,
                "template graph function requires an active RenderScope (call render_with_graph)",
            ));
        };
        Ok(f(scope))
    })
}

/// Runs `f` against the active thread-local [`RenderScope`] if one is bound.
pub(crate) fn with_optional_render_scope<R>(f: impl FnOnce(&RenderScope) -> R) -> Option<R> {
    ACTIVE_RENDER_SCOPE.with(|slot| slot.borrow().as_ref().map(f))
}

/// Returns `true` strictly when an active [`RenderScope`] explicitly enables preview-only
/// Click-to-Edit `data-stoke-*` markers.
#[must_use]
pub(crate) fn visual_edit_markers_enabled() -> bool {
    with_optional_render_scope(|scope| scope.visual_edit_markers).unwrap_or(false)
}

/// Records an implicitly accessed `entry_id` into the active [`RenderScope`]'s preview
/// referenced-entries collector when `visual_edit_markers` is enabled and a collector is attached.
/// No-op on public SSR, static exports, and MCP previews.
pub(crate) fn record_referenced_entry_id(entry_id: &str) {
    record_preview_entry_id(entry_id, false);
}

/// Records an explicitly marked `{{ stoke_entry(...) }}` `entry_id` into the active
/// [`RenderScope`]'s preview collector with priority over implicit `collection()` queries.
pub(crate) fn record_explicit_referenced_entry_id(entry_id: &str) {
    record_preview_entry_id(entry_id, true);
}

fn record_preview_entry_id(entry_id: &str, explicit: bool) {
    if entry_id.is_empty() {
        return;
    }
    let _ = with_optional_render_scope(|scope| {
        if !scope.visual_edit_markers {
            return;
        }
        let Some(ref collector) = scope.referenced_entries else {
            return;
        };
        if explicit {
            collector.record_explicit(entry_id);
        } else {
            collector.record_implicit(entry_id);
        }
    });
}

/// Returns the active [`RenderScope`] site's configured canonical base URL, if available.
pub(crate) fn current_render_scope_site_url() -> Option<String> {
    with_optional_render_scope(|scope| {
        scope
            .graph
            .config
            .site(&scope.site)
            .or_else(|| scope.graph.config.default_site())
            .map(|s| s.url.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
    .flatten()
}

/// Returns the active [`RenderScope`] site's configured `url_prefix` (e.g. `"/"`, `"/en"`), if available.
pub(crate) fn current_render_scope_site_prefix() -> Option<String> {
    with_optional_render_scope(|scope| {
        scope
            .graph
            .config
            .site(&scope.site)
            .or_else(|| scope.graph.config.default_site())
            .map(|s| s.url_prefix.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
    .flatten()
}

/// Returns the active [`RenderScope`] site's configured locale (e.g. `"en"`, `"fr"`), if available.
pub(crate) fn current_render_scope_site_locale() -> Option<String> {
    with_optional_render_scope(|scope| {
        scope
            .graph
            .config
            .site(&scope.site)
            .or_else(|| scope.graph.config.default_site())
            .map(|s| s.locale.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
    .flatten()
}

// =============================================================================
// Configuration & Errors
// =============================================================================

/// Configuration for [`TemplateEngine`].
#[derive(Clone)]
pub struct TemplateEngineConfig {
    /// MiniJinja VM recursion limit (default `64` per `R2.1 §4.3`).
    pub recursion_limit: usize,
    /// Optional MiniJinja VM fuel cap per render (default `Some(1_000_000)` per `R6.1 GAP-3`).
    pub fuel: Option<u64>,
    /// Undefined variable policy (default [`UndefinedBehavior::Chainable`] for public runtime;
    /// switch to [`UndefinedBehavior::Strict`] or [`UndefinedBehavior::SemiStrict`] for `stoke validate`).
    pub undefined_behavior: UndefinedBehavior,
    /// When `true`, `render_blocks()` errors on missing block partials instead of emitting an HTML comment.
    pub strict_missing_blocks: bool,
    /// Whether MiniJinja attaches source snippets / debug info to runtime errors.
    pub debug_info: bool,
    /// Decoupled media URL resolver for `| image(...)` and `picture(...)`.
    pub media_resolver: Arc<dyn MediaUrlResolver>,
    /// Context-free translation bridge for `__(...)` and `trans_choice(...)` (defaults to
    /// [`DefaultTemplateTranslator`] English passthrough).
    pub translator: Arc<dyn TemplateTranslator>,
    /// Optional explicit `public/` directory for `vite()` and `asset()` resolution
    /// (defaults to `<templates_root>/../public`).
    pub public_dir: Option<PathBuf>,
    /// Whether `vite()` may read `public/hot` for local Vite HMR dev mode (default `false`;
    /// enable strictly in `APP_ENV=local`).
    pub allow_vite_hmr: bool,
    /// Optional CDN base URL (`ASSET_URL`) prepended to built Vite manifest paths (`v0.7.0`).
    pub asset_url: Option<String>,
    /// Context-free form token signer & CAPTCHA site-key resolver for `{{ form(...) }}`.
    pub form_signer: Arc<dyn FormTokenSigner>,
}

impl Default for TemplateEngineConfig {
    fn default() -> Self {
        Self {
            recursion_limit: DEFAULT_RECURSION_LIMIT,
            fuel: Some(DEFAULT_TEMPLATE_FUEL),
            undefined_behavior: UndefinedBehavior::Chainable,
            strict_missing_blocks: false,
            debug_info: cfg!(debug_assertions),
            media_resolver: Arc::new(DefaultMediaUrlResolver),
            translator: Arc::new(DefaultTemplateTranslator),
            public_dir: None,
            allow_vite_hmr: false,
            asset_url: None,
            form_signer: Arc::new(DefaultFormTokenSigner),
        }
    }
}

impl TemplateEngineConfig {
    /// Returns a strict configuration preset suitable for `stoke validate`.
    #[must_use]
    pub fn for_validation() -> Self {
        Self {
            recursion_limit: DEFAULT_RECURSION_LIMIT,
            fuel: Some(DEFAULT_TEMPLATE_FUEL),
            undefined_behavior: UndefinedBehavior::Strict,
            strict_missing_blocks: true,
            debug_info: true,
            media_resolver: Arc::new(DefaultMediaUrlResolver),
            translator: Arc::new(DefaultTemplateTranslator),
            public_dir: None,
            allow_vite_hmr: false,
            asset_url: None,
            form_signer: Arc::new(DefaultFormTokenSigner),
        }
    }

    /// Sets the VM recursion limit.
    #[must_use]
    pub const fn with_recursion_limit(mut self, limit: usize) -> Self {
        self.recursion_limit = limit;
        self
    }

    /// Sets the per-render MiniJinja VM fuel cap (`None` disables fuel tracking).
    #[must_use]
    pub const fn with_fuel(mut self, fuel: Option<u64>) -> Self {
        self.fuel = fuel;
        self
    }

    /// Sets the MiniJinja [`UndefinedBehavior`].
    #[must_use]
    pub const fn with_undefined_behavior(mut self, behavior: UndefinedBehavior) -> Self {
        self.undefined_behavior = behavior;
        self
    }

    /// Sets whether `render_blocks()` fails strictly on missing block partials.
    #[must_use]
    pub const fn with_strict_missing_blocks(mut self, strict: bool) -> Self {
        self.strict_missing_blocks = strict;
        self
    }

    /// Enables or disables MiniJinja debug info capture on errors.
    #[must_use]
    pub const fn with_debug_info(mut self, enabled: bool) -> Self {
        self.debug_info = enabled;
        self
    }

    /// Sets a custom [`MediaUrlResolver`] (e.g. an HMAC-signing resolver from `stoke-media`).
    #[must_use]
    pub fn with_media_resolver(mut self, resolver: Arc<dyn MediaUrlResolver>) -> Self {
        self.media_resolver = resolver;
        self
    }

    /// Sets a custom [`TemplateTranslator`] (e.g. bridging `laravel::lang` in host applications).
    #[must_use]
    pub fn with_translator(mut self, translator: Arc<dyn TemplateTranslator>) -> Self {
        self.translator = translator;
        self
    }

    /// Sets an explicit `public/` directory for `vite()` and `asset()` resolution.
    #[must_use]
    pub fn with_public_dir(mut self, public_dir: impl Into<PathBuf>) -> Self {
        self.public_dir = Some(public_dir.into());
        self
    }

    /// Enables or disables local `public/hot` Vite HMR mode for `vite()`.
    #[must_use]
    pub const fn with_vite_hmr(mut self, allow: bool) -> Self {
        self.allow_vite_hmr = allow;
        self
    }

    /// Sets an optional CDN base URL (`ASSET_URL`) for production `vite()` manifest assets.
    #[must_use]
    pub fn with_asset_url(mut self, asset_url: Option<String>) -> Self {
        self.asset_url = asset_url;
        self
    }

    /// Sets a custom [`FormTokenSigner`] used by `{{ form(...) }}` and `{{ form_open(...) }}`.
    #[must_use]
    pub fn with_form_signer(mut self, signer: Arc<dyn FormTokenSigner>) -> Self {
        self.form_signer = signer;
        self
    }
}

impl fmt::Debug for TemplateEngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TemplateEngineConfig")
            .field("recursion_limit", &self.recursion_limit)
            .field("fuel", &self.fuel)
            .field("undefined_behavior", &self.undefined_behavior)
            .field("strict_missing_blocks", &self.strict_missing_blocks)
            .field("debug_info", &self.debug_info)
            .finish_non_exhaustive()
    }
}

/// Errors produced by [`TemplateEngine`] during compilation, rendering, loading, or watching.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    /// Failed to render a template.
    #[error("template render error in '{template}': {source}")]
    Render {
        /// Relative template name.
        template: String,
        /// Underlying MiniJinja error.
        #[source]
        source: minijinja::Error,
    },

    /// Failed to compile a template during load or `compile_check_all()`.
    #[error("template compilation error in '{template}': {source}")]
    Compile {
        /// Relative template name.
        template: String,
        /// Underlying MiniJinja error.
        #[source]
        source: minijinja::Error,
    },

    /// Rejected an unsafe or escaping template path.
    #[error("unsafe template path '{path}': {message}")]
    UnsafePath {
        /// Offending raw path.
        path: String,
        /// Rejection reason.
        message: String,
    },

    /// Filesystem I/O failure accessing templates directory or files.
    #[error("template I/O error at '{path}': {source}")]
    Io {
        /// Offending path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to initialize or update the template filesystem watcher.
    #[error("template watcher error: {0}")]
    Watcher(String),

    /// Internal `RwLock` poisoned by a panicked thread.
    #[error("template engine lock poisoned")]
    LockPoisoned,
}

impl TemplateError {
    /// Returns formatted MiniJinja debug info (including source context and line markers) for
    /// dev-mode error pages and CLI stderr output. Never expose this to anonymous public traffic.
    #[must_use]
    pub fn debug_info(&self) -> Option<String> {
        match self {
            Self::Render { source, .. } | Self::Compile { source, .. } => {
                Some(source.display_debug_info().to_string())
            }
            _ => None,
        }
    }

    /// Maps this error into a structured [`ValidationDiagnostic`] (`DiagnosticCategory::Template`),
    /// walking `err.source()` to locate the deepest root [`minijinja::Error`] and computing exact
    /// 1-based `(line, col)` coordinates (`R2.1 §4.4`).
    #[must_use]
    pub fn to_validation_diagnostic(&self) -> ValidationDiagnostic {
        match self {
            Self::Render { template, source } | Self::Compile { template, source } => {
                minijinja_error_to_diagnostic(template, source)
            }
            Self::UnsafePath { path, message } => ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Template,
                file: prefix_templates_path(path),
                field_path: None,
                rule: "template_unsafe_path".to_owned(),
                expected: "Safe relative template path inside templates/".to_owned(),
                actual: truncate_actual(path),
                message: format!("Unsafe template path '{path}': {message}"),
                fix_hint: "Use a relative path without '..', leading '/', dotfiles, or escaping symlinks."
                    .to_owned(),
            },
            Self::Io { path, source } => ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Template,
                file: path.display().to_string(),
                field_path: None,
                rule: "template_io".to_owned(),
                expected: "Readable UTF-8 template file".to_owned(),
                actual: truncate_actual(&source.to_string()),
                message: format!("Failed to read template '{}': {source}", path.display()),
                fix_hint: "Ensure the template file exists, is valid UTF-8, and is readable."
                    .to_owned(),
            },
            Self::Watcher(msg) => ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Template,
                file: "templates".to_owned(),
                field_path: None,
                rule: "template_watcher".to_owned(),
                expected: "Active filesystem watcher on templates/".to_owned(),
                actual: truncate_actual(msg),
                message: format!("Template watcher error: {msg}"),
                fix_hint: "Verify that the templates/ directory exists and OS watcher limits are not exceeded."
                    .to_owned(),
            },
            Self::LockPoisoned => ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Template,
                file: "templates".to_owned(),
                field_path: None,
                rule: "template_lock_poisoned".to_owned(),
                expected: "Healthy TemplateEngine lock".to_owned(),
                actual: "poisoned".to_owned(),
                message: "Template engine internal lock was poisoned.".to_owned(),
                fix_hint: "Restart the process or inspect earlier panics.".to_owned(),
            },
        }
    }
}

// =============================================================================
// TemplateEngine
// =============================================================================

struct TemplateSnapshot {
    env: Arc<Environment<'static>>,
    known_templates: Arc<HashSet<String>>,
}

/// CMS-owned MiniJinja template engine with `SafePath`-sandboxed loading, XSS auto-escaping,
/// recursion limits, custom filters/functions, `compile_check_all()`, and hot reload.
#[derive(Clone)]
pub struct TemplateEngine {
    snapshot: Arc<ArcSwap<TemplateSnapshot>>,
    reload_lock: Arc<std::sync::Mutex<()>>,
    templates_root: PathBuf,
    config: TemplateEngineConfig,
}

impl fmt::Debug for TemplateEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TemplateEngine")
            .field("templates_root", &self.templates_root)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl TemplateEngine {
    /// Creates a new [`TemplateEngine`] rooted at `templates_root` with default runtime settings
    /// (`recursion_limit = 64`, `UndefinedBehavior::Chainable`, `AutoEscape::Html` for `.html`/`.jinja`).
    pub fn new(templates_root: impl Into<PathBuf>) -> Result<Self, TemplateError> {
        Self::with_config(templates_root, TemplateEngineConfig::default())
    }

    /// Creates a new [`TemplateEngine`] with explicit [`TemplateEngineConfig`].
    pub fn with_config(
        templates_root: impl Into<PathBuf>,
        config: TemplateEngineConfig,
    ) -> Result<Self, TemplateError> {
        let raw_root = templates_root.into();
        let normalized_root = if raw_root.exists() {
            std::fs::canonicalize(&raw_root).map_err(|source| TemplateError::Io {
                path: raw_root.clone(),
                source,
            })?
        } else {
            raw_root
        };

        let snapshot = build_template_snapshot(&normalized_root, &config)?;
        Ok(Self {
            snapshot: Arc::new(ArcSwap::from_pointee(snapshot)),
            reload_lock: Arc::new(std::sync::Mutex::new(())),
            templates_root: normalized_root,
            config,
        })
    }

    /// Returns the configured templates root directory.
    #[must_use]
    pub fn templates_root(&self) -> &Path {
        &self.templates_root
    }

    /// Returns the active [`TemplateEngineConfig`].
    #[must_use]
    pub const fn config(&self) -> &TemplateEngineConfig {
        &self.config
    }

    /// Returns `true` if `name` is a valid, safe relative template path present in the loaded
    /// `templates_root` snapshot (lock-free O(1) lookup with zero filesystem syscalls).
    #[must_use]
    pub fn has_template(&self, name: &str) -> bool {
        if validate_template_name(name).is_err() {
            return false;
        }
        self.snapshot.load().known_templates.contains(name)
    }

    /// Renders `name` with any `Serialize` context.
    pub fn render_template(
        &self,
        name: &str,
        ctx: impl Serialize,
    ) -> Result<String, TemplateError> {
        self.render_template_value(name, Value::from_serialize(ctx))
    }

    /// Renders `name` with a pre-built [`minijinja::Value`] (such as [`crate::lazy_entry::LazyCascadeContext`]).
    pub fn render_template_value(&self, name: &str, ctx: Value) -> Result<String, TemplateError> {
        if let Err(reason) = validate_template_name(name) {
            return Err(TemplateError::UnsafePath {
                path: name.to_owned(),
                message: reason,
            });
        }

        // Lock-free snapshot load via `ArcSwap` so concurrent renders across cores never contend
        // with each other or with `reload()`.
        let env = Arc::clone(&self.snapshot.load().env);
        let tmpl = env
            .get_template(name)
            .map_err(|source| TemplateError::Render {
                template: name.to_owned(),
                source,
            })?;
        tmpl.render(ctx).map_err(|source| TemplateError::Render {
            template: name.to_owned(),
            source,
        })
    }

    /// Renders `name` with a [`minijinja::Value`] while binding `scope` on the current thread
    /// via an RAII guard so `collection()`, `entry_by_id()`, `nav()`, `taxonomy()`, `global()`,
    /// and `absolute_url` access the snapshot cleanly (restoring any prior scope on drop/panic).
    pub fn render_with_graph(
        &self,
        name: &str,
        ctx: Value,
        scope: RenderScope,
    ) -> Result<String, TemplateError> {
        let _guard = RenderScopeGuard::enter(scope);
        self.render_template_value(name, ctx)
    }

    /// Renders an inline MiniJinja expression or template snippet while binding `scope` on the
    /// current thread (used by built-in Automagic standalone form pages).
    pub fn render_inline_with_graph(
        &self,
        source: &str,
        ctx: Value,
        scope: RenderScope,
    ) -> Result<String, TemplateError> {
        let _guard = RenderScopeGuard::enter(scope);
        let env = Arc::clone(&self.snapshot.load().env);
        env.render_named_str("<inline>.html", source, ctx)
            .map_err(|err| TemplateError::Render {
                template: "<inline>.html".to_owned(),
                source: err,
            })
    }

    /// Rebuilds the internal MiniJinja [`Environment`] and template index from scratch and swaps
    /// the snapshot atomically via `ArcSwap` so template edits on disk take effect immediately.
    ///
    /// Serializes concurrent writers via `reload_lock` (readers stay lock-free via `ArcSwap::load`)
    /// and preserves the existing snapshot intact if directory discovery fails.
    pub fn reload(&self) -> Result<(), TemplateError> {
        let _guard = self
            .reload_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = Arc::new(build_template_snapshot(&self.templates_root, &self.config)?);
        self.snapshot.store(fresh);
        Ok(())
    }

    /// Lists all discovered template names under `templates_root` in sorted POSIX order.
    pub fn list_templates(&self) -> Result<Vec<String>, TemplateError> {
        discover_template_names(&self.templates_root)
    }

    /// Compiles a single template `(name, source)` in a fresh debug-enabled MiniJinja environment
    /// (without writing it to disk), returning `Ok(())` when syntax is valid or
    /// [`TemplateError::Compile`] / [`TemplateError::UnsafePath`] on failure.
    pub fn compile_check(&self, name: &str, source: &str) -> Result<(), TemplateError> {
        if let Err(reason) = validate_template_name(name) {
            return Err(TemplateError::UnsafePath {
                path: name.to_owned(),
                message: reason,
            });
        }
        let check_config = self.config.clone().with_debug_info(true);
        let known = Arc::clone(&self.snapshot.load().known_templates);
        let mut env = build_environment_with_known(&self.templates_root, &check_config, known);
        env.add_template_owned(name.to_owned(), source.to_owned())
            .map_err(|source_err| TemplateError::Compile {
                template: name.to_owned(),
                source: source_err,
            })
    }

    /// Inspects `source` for `{% extends %}`, `{% include %}`, `{% import %}`, and `{% from %}`
    /// targets that do not currently exist inside `templates_root`.
    #[must_use]
    pub fn find_missing_partials(&self, source: &str) -> Vec<String> {
        crate::lint::find_missing_partials_in_source(self, source)
    }

    /// Scans `templates_root` recursively for all allowed template files and compiles each one
    /// in a fresh debug-enabled environment, returning all compilation/path/I/O errors found.
    #[must_use]
    pub fn compile_check_all(&self) -> Vec<TemplateError> {
        let names = match discover_template_names(&self.templates_root) {
            Ok(list) => list,
            Err(err) => return vec![err],
        };

        let check_config = self.config.clone().with_debug_info(true);
        let known: Arc<HashSet<String>> = Arc::new(names.iter().cloned().collect());
        let env = build_environment_with_known(&self.templates_root, &check_config, known);
        let mut errors = Vec::new();

        for name in names {
            if let Err(source) = env.get_template(&name) {
                errors.push(TemplateError::Compile {
                    template: name,
                    source,
                });
            }
        }

        errors
    }

    /// Returns static AST undeclared variables referenced by template `name` (supporting `T2.8`
    /// template linting).
    pub fn template_undeclared_variables(
        &self,
        name: &str,
        nested: bool,
    ) -> Result<HashSet<String>, TemplateError> {
        if let Err(reason) = validate_template_name(name) {
            return Err(TemplateError::UnsafePath {
                path: name.to_owned(),
                message: reason,
            });
        }
        let env = Arc::clone(&self.snapshot.load().env);
        let tmpl = env
            .get_template(name)
            .map_err(|source| TemplateError::Compile {
                template: name.to_owned(),
                source,
            })?;
        Ok(tmpl.undeclared_variables(nested))
    }

    /// Starts a debounced recursive filesystem watcher (`notify` 9.0 + `notify-debouncer-full` 0.8)
    /// on `templates_root` that automatically calls [`Self::reload`] on template creates, edits,
    /// renames, and deletes.
    pub fn watch(&self) -> Result<TemplateWatcher, TemplateError> {
        self.watch_with_debounce(DEFAULT_WATCHER_DEBOUNCE)
    }

    /// Starts a [`TemplateWatcher`] with a custom debounce duration.
    pub fn watch_with_debounce(
        &self,
        debounce: Duration,
    ) -> Result<TemplateWatcher, TemplateError> {
        TemplateWatcher::start(self.clone(), debounce)
    }
}

// =============================================================================
// Environment Builder & SafePath Loader
// =============================================================================

fn build_template_snapshot(
    templates_root: &Path,
    config: &TemplateEngineConfig,
) -> Result<TemplateSnapshot, TemplateError> {
    let known_templates: Arc<HashSet<String>> = Arc::new(
        discover_template_names(templates_root)?
            .into_iter()
            .collect(),
    );
    let env = Arc::new(build_environment_with_known(
        templates_root,
        config,
        Arc::clone(&known_templates),
    ));
    Ok(TemplateSnapshot {
        env,
        known_templates,
    })
}

fn build_environment_with_known(
    templates_root: &Path,
    config: &TemplateEngineConfig,
    known_templates: Arc<HashSet<String>>,
) -> Environment<'static> {
    let mut env = Environment::new();
    env.set_recursion_limit(config.recursion_limit);
    env.set_fuel(config.fuel);
    env.set_undefined_behavior(config.undefined_behavior);
    env.set_debug(config.debug_info);

    // Explicit auto-escape callback (`R2.1 §4.1`): bare `.jinja` MUST use `AutoEscape::Html`.
    env.set_auto_escape_callback(|name| {
        match name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "html" | "htm" | "jinja" | "jinja2" | "j2" | "xml" => AutoEscape::Html,
            "json" => AutoEscape::Json,
            _ => AutoEscape::None,
        }
    });

    // Custom formatter (`R2.1 §4.2`): render `Value::from(())` (`None`) as empty string instead of
    // literal `"None"` across all `UndefinedBehavior` modes, and escape only `& < > " '` in HTML
    // contexts (not `/`, avoiding noisy `&#x2f;` entities in URLs like `href="/en/support"`).
    env.set_formatter(|out, state, value| {
        if value.is_none() {
            return Ok(());
        }
        if matches!(state.auto_escape(), AutoEscape::Html)
            && !value.is_safe()
            && !value.is_undefined()
        {
            return write_html_escaped_value(out, value);
        }
        minijinja::escape_formatter(out, state, value)
    });

    register_filters(&mut env, Arc::clone(&config.media_resolver));
    register_functions(
        &mut env,
        templates_root.to_path_buf(),
        known_templates,
        config.strict_missing_blocks,
        Arc::clone(&config.media_resolver),
        Arc::clone(&config.translator),
    );
    register_seo_function(
        &mut env,
        Arc::clone(&config.media_resolver),
        Arc::clone(&config.translator),
    );
    register_form_functions(&mut env, Arc::clone(&config.form_signer));

    let public_dir = config.public_dir.clone().unwrap_or_else(|| {
        templates_root
            .parent()
            .map_or_else(|| PathBuf::from("public"), |parent| parent.join("public"))
    });
    let vite_resolver = Arc::new(
        SiteViteResolver::new(public_dir)
            .with_allow_hmr(config.allow_vite_hmr)
            .with_asset_url(config.asset_url.as_deref()),
    );
    register_vite_functions(&mut env, vite_resolver);

    let root = templates_root.to_path_buf();
    env.set_loader(move |name| load_template_safe(&root, name));

    env
}

fn write_html_escaped_str(out: &mut minijinja::Output, s: &str) -> std::fmt::Result {
    let mut last = 0;
    for (idx, byte) in s.bytes().enumerate() {
        let replacement = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#x27;",
            _ => continue,
        };
        if last < idx {
            out.write_str(&s[last..idx])?;
        }
        out.write_str(replacement)?;
        last = idx + 1;
    }
    if last < s.len() {
        out.write_str(&s[last..])?;
    }
    Ok(())
}

struct HtmlEscapeWriter<'a, 'b>(&'a mut minijinja::Output<'b>);

impl std::fmt::Write for HtmlEscapeWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        write_html_escaped_str(self.0, s)
    }
}

fn write_html_escaped_value(
    out: &mut minijinja::Output,
    value: &Value,
) -> Result<(), minijinja::Error> {
    let res = if let Some(s) = value.as_str() {
        write_html_escaped_str(out, s)
    } else {
        use std::fmt::Write as _;
        write!(HtmlEscapeWriter(out), "{value}")
    };
    res.map_err(|_| minijinja::Error::from(MiniJinjaErrorKind::WriteFailure))
}

fn load_template_safe(root: &Path, name: &str) -> Result<Option<String>, minijinja::Error> {
    validate_template_name(name).map_err(|reason| {
        minijinja::Error::new(
            MiniJinjaErrorKind::InvalidOperation,
            format!("unsafe template path {name:?}: {reason}"),
        )
    })?;

    if !root.is_dir() {
        return Ok(None);
    }

    let safe = match SafePath::resolve(root, name) {
        Ok(s) => s,
        Err(
            err @ (SafePathError::EmptyPath
            | SafePathError::NullByte
            | SafePathError::InvalidSeparatorOrPrefix { .. }
            | SafePathError::AbsolutePath { .. }
            | SafePathError::PathTraversal { .. }
            | SafePathError::SymlinkEscape { .. }
            | SafePathError::SymlinkLoop { .. }),
        ) => {
            return Err(minijinja::Error::new(
                MiniJinjaErrorKind::InvalidOperation,
                format!("unsafe template path {name:?}: {err}"),
            ));
        }
        Err(SafePathError::InvalidRoot { .. } | SafePathError::RootNotDirectory { .. }) => {
            return Ok(None);
        }
        Err(SafePathError::Io { source, .. }) if source.kind() == IoErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => {
            return Err(minijinja::Error::new(
                MiniJinjaErrorKind::InvalidOperation,
                format!("failed to resolve template {name:?}: {err}"),
            ));
        }
    };

    let metadata = match std::fs::metadata(safe.as_path()) {
        Ok(m) => m,
        Err(err) if err.kind() == IoErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(minijinja::Error::new(
                MiniJinjaErrorKind::InvalidOperation,
                format!("failed to inspect template {name:?}: {err}"),
            ));
        }
    };

    if !metadata.is_file() {
        return Ok(None);
    }

    if metadata.len() > MAX_TEMPLATE_FILE_BYTES {
        return Err(minijinja::Error::new(
            MiniJinjaErrorKind::InvalidOperation,
            format!(
                "template {name:?} exceeds maximum allowed size ({MAX_TEMPLATE_FILE_BYTES} bytes)"
            ),
        ));
    }

    match std::fs::read_to_string(safe.as_path()) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == IoErrorKind::NotFound => Ok(None),
        Err(err) => Err(minijinja::Error::new(
            MiniJinjaErrorKind::InvalidOperation,
            format!("failed to read template {name:?}: {err}"),
        )),
    }
}

/// Validates a relative template path against Stoke's security rules:
/// rejects empty paths, NUL bytes, backslashes, Windows drive prefixes / colons, leading or
/// trailing slashes, `.` / `..`, hidden dotfile segments, control chars, and disallowed extensions.
pub fn validate_template_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("template name must not be empty".to_owned());
    }
    if name.contains('\0') {
        return Err("template name must not contain NUL bytes".to_owned());
    }
    if name.contains('\\') || has_windows_drive_prefix(name) || name.contains(':') {
        return Err("template name contains disallowed separator or drive prefix".to_owned());
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Err("template name must be relative without leading or trailing '/'".to_owned());
    }
    if name.chars().any(char::is_control) {
        return Err("template name must not contain control characters".to_owned());
    }

    let mut segment_count = 0usize;
    let mut last_segment = "";
    for seg in name.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("disallowed path segment {seg:?}"));
        }
        if seg.starts_with('.') {
            return Err(format!(
                "hidden/dotfile template segment {seg:?} is forbidden"
            ));
        }
        segment_count += 1;
        last_segment = seg;
    }

    if segment_count == 0 {
        return Err("template name must contain at least one segment".to_owned());
    }

    let ext = last_segment
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    if !ALLOWED_TEMPLATE_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!(
            "unsupported template extension '.{ext}' (allowed: {})",
            ALLOWED_TEMPLATE_EXTENSIONS.join(", ")
        ));
    }

    Ok(())
}

fn has_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

const MAX_TEMPLATE_WALK_DEPTH: usize = 64;

fn discover_template_names(root: &Path) -> Result<Vec<String>, TemplateError> {
    if !root.exists() {
        return Ok(Vec::new());
    }

    let canonical_root = std::fs::canonicalize(root).map_err(|source| TemplateError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    if !canonical_root.is_dir() {
        return Err(TemplateError::Io {
            path: canonical_root,
            source: std::io::Error::new(
                IoErrorKind::InvalidInput,
                "templates root is not a directory",
            ),
        });
    }

    let mut out = Vec::new();
    let mut visited_dirs = std::collections::HashSet::new();
    visited_dirs.insert(canonical_root.clone());
    walk_template_dir(
        &canonical_root,
        &canonical_root,
        0,
        &mut visited_dirs,
        &mut out,
    )?;
    out.sort();
    out.dedup();
    Ok(out)
}

fn walk_template_dir(
    canonical_root: &Path,
    dir: &Path,
    depth: usize,
    visited_dirs: &mut std::collections::HashSet<PathBuf>,
    out: &mut Vec<String>,
) -> Result<(), TemplateError> {
    if depth >= MAX_TEMPLATE_WALK_DEPTH {
        tracing::warn!(
            dir = %dir.display(),
            max_depth = MAX_TEMPLATE_WALK_DEPTH,
            "skipping deeply nested template directory"
        );
        return Ok(());
    }

    let entries = std::fs::read_dir(dir).map_err(|source| TemplateError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| TemplateError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }

        let path = entry.path();
        let Ok(rel) = path.strip_prefix(canonical_root) else {
            continue;
        };
        let rel_posix = path_to_posix(rel);

        // Enforce `SafePath::resolve` on every discovered file/directory so symlink escapes are skipped.
        let Ok(safe) = SafePath::resolve(canonical_root, &rel_posix) else {
            tracing::warn!(
                path = %rel_posix,
                "skipping unsafe or symlink-escaping entry in templates directory"
            );
            continue;
        };

        let Ok(meta) = std::fs::metadata(safe.as_path()) else {
            continue;
        };

        if meta.is_dir() {
            // Guard against cyclic or duplicate in-sandbox directory symlinks.
            let canon_dir = safe.as_path().to_path_buf();
            if visited_dirs.insert(canon_dir.clone()) {
                walk_template_dir(canonical_root, &canon_dir, depth + 1, visited_dirs, out)?;
            }
        } else if meta.is_file() && validate_template_name(&rel_posix).is_ok() {
            out.push(rel_posix);
        }
    }

    Ok(())
}

fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

// =============================================================================
// Error -> ValidationDiagnostic Mapping (`R2.1 §4.4`)
// =============================================================================

/// Computes 1-based `(line, col)` from a UTF-8 `source` string and `byte_offset`.
#[must_use]
fn compute_line_col(source: &str, byte_offset: usize) -> (usize, usize) {
    let mut clamped = byte_offset.min(source.len());
    while clamped > 0 && !source.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let prefix = &source[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = match prefix.rfind('\n') {
        Some(pos) => prefix[pos + 1..].chars().count() + 1,
        None => prefix.chars().count() + 1,
    };
    (line, col)
}

/// Walks `std::error::Error::source()` to extract the deepest [`minijinja::Error`] root cause
/// (critical when `BadInclude` wraps `InvalidOperation("recursion limit exceeded")` or `TemplateNotFound`).
fn root_minijinja_error(err: &minijinja::Error) -> &minijinja::Error {
    let mut deepest = err;
    let mut cur: &dyn std::error::Error = err;
    while let Some(src) = cur.source() {
        if let Some(mj) = src.downcast_ref::<minijinja::Error>() {
            deepest = mj;
        }
        cur = src;
    }
    deepest
}

fn minijinja_error_to_diagnostic(
    fallback_template: &str,
    err: &minijinja::Error,
) -> ValidationDiagnostic {
    let root = root_minijinja_error(err);
    let template_name = root
        .name()
        .or_else(|| err.name())
        .unwrap_or(fallback_template);
    let file = prefix_templates_path(template_name);

    let (field_path, actual_snippet) =
        if let (Some(src), Some(range)) = (root.template_source(), root.range()) {
            let (line, col) = compute_line_col(src, range.start);
            let snippet = slice_char_safe(src, range.start, range.end);
            (Some(format!("line {line}, col {col}")), snippet)
        } else if let Some(line) = root.line().or_else(|| err.line()) {
            (Some(format!("line {line}")), String::new())
        } else {
            (None, String::new())
        };

    let detail_text = root.detail().unwrap_or("");
    let is_recursion_limit =
        detail_text.contains("recursion limit") || err.to_string().contains("recursion limit");

    let (rule, expected, fix_hint) = if is_recursion_limit {
        (
            "template_recursion_limit",
            "Bounded template include/macro/block nesting depth",
            "Break the recursive {% include %}, {% macro %}, or render_blocks() cycle.",
        )
    } else {
        match root.kind() {
            MiniJinjaErrorKind::SyntaxError => (
                "template_syntax",
                "Valid Jinja2/MiniJinja template syntax",
                "Fix the Jinja2 template syntax at the indicated line/column.",
            ),
            MiniJinjaErrorKind::TemplateNotFound => (
                "template_not_found",
                "Existing template file inside templates/",
                "Create the referenced template or fix the template path.",
            ),
            MiniJinjaErrorKind::UndefinedError => (
                "template_undefined",
                "Defined template variable or Blueprint field handle",
                "Check for typos or guard optional variables with 'is defined' or '| default(...)'.",
            ),
            MiniJinjaErrorKind::UnknownFilter => (
                "template_unknown_filter",
                "Registered MiniJinja or Stoke template filter",
                "Check the filter name spelling or verify the filter is registered.",
            ),
            MiniJinjaErrorKind::UnknownFunction => (
                "template_unknown_function",
                "Registered MiniJinja or Stoke global function",
                "Check the function name spelling or verify the function is registered.",
            ),
            MiniJinjaErrorKind::BadInclude => (
                "template_bad_include",
                "Valid included template partial",
                "Inspect the included partial for syntax errors, missing files, or cycles.",
            ),
            MiniJinjaErrorKind::InvalidOperation => (
                "template_invalid_operation",
                "Valid template operation and argument types",
                "Verify the types and arguments passed to the expression, filter, or function.",
            ),
            MiniJinjaErrorKind::OutOfFuel => (
                "template_out_of_fuel",
                "Bounded template loop and expression work within VM fuel budget",
                "Reduce nested loop iterations or paginate large collections before rendering.",
            ),
            _ => (
                "template_error",
                "Valid MiniJinja template execution",
                "Inspect the template error message and referenced variables at the reported location.",
            ),
        }
    };

    let actual_raw = if !actual_snippet.is_empty() {
        actual_snippet
    } else if !detail_text.is_empty() {
        detail_text.to_owned()
    } else {
        root.kind().to_string()
    };

    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Template,
        file,
        field_path,
        rule: rule.to_owned(),
        expected: expected.to_owned(),
        actual: truncate_actual(&actual_raw),
        message: root.to_string(),
        fix_hint: fix_hint.to_owned(),
    }
}

fn slice_char_safe(src: &str, start: usize, end: usize) -> String {
    let mut s = start.min(src.len());
    while s > 0 && !src.is_char_boundary(s) {
        s -= 1;
    }
    let mut e = end.min(src.len()).max(s);
    while e > s && !src.is_char_boundary(e) {
        e -= 1;
    }
    src[s..e].trim().to_owned()
}

fn prefix_templates_path(name: &str) -> String {
    if name.starts_with("templates/") {
        name.to_owned()
    } else {
        format!("templates/{name}")
    }
}

// =============================================================================
// Debounced Template Hot-Reload Watcher (`notify 9.0` + `notify-debouncer-full 0.8`)
// =============================================================================

type SharedDebouncer = Arc<Mutex<Option<Debouncer<RecommendedWatcher, RecommendedCache>>>>;

enum WatcherSignal {
    Batch(DebounceEventResult),
    Shutdown,
}

/// Active debounced filesystem watcher that automatically calls [`TemplateEngine::reload`]
/// whenever template files inside `templates_root` are created, modified, renamed, or deleted.
///
/// Dropping [`TemplateWatcher`] stops the debouncer non-blockingly and signals the worker thread
/// to exit cleanly. Call [`TemplateWatcher::stop`] for a synchronous orderly shutdown that waits
/// for the debouncer and worker thread to finish.
#[derive(Debug)]
pub struct TemplateWatcher {
    debouncer: SharedDebouncer,
    signal_tx: Option<mpsc::Sender<WatcherSignal>>,
    worker_handle: Option<JoinHandle<()>>,
    watched_root: PathBuf,
}

impl TemplateWatcher {
    fn start(engine: TemplateEngine, debounce: Duration) -> Result<Self, TemplateError> {
        let raw_root = engine.templates_root().to_path_buf();
        let canonical_root =
            std::fs::canonicalize(&raw_root).map_err(|source| TemplateError::Io {
                path: raw_root.clone(),
                source,
            })?;
        if !canonical_root.is_dir() {
            return Err(TemplateError::Io {
                path: canonical_root,
                source: std::io::Error::new(
                    IoErrorKind::InvalidInput,
                    "templates watch root is not a directory",
                ),
            });
        }

        let debounce = debounce.max(Duration::from_millis(1));
        let tick_rate = if debounce < Duration::from_millis(4) {
            Some(debounce)
        } else {
            None
        };

        let (signal_tx, signal_rx) = mpsc::channel::<WatcherSignal>();
        let callback_tx = signal_tx.clone();
        let mut debouncer = new_debouncer(debounce, tick_rate, move |res: DebounceEventResult| {
            let _ = callback_tx.send(WatcherSignal::Batch(res));
        })
        .map_err(|err| TemplateError::Watcher(err.to_string()))?;

        debouncer
            .update_paths(vec![PathOp::watch_recursive(canonical_root.clone())])
            .map_err(|err| TemplateError::Watcher(err.source.to_string()))?;

        let watched_root = canonical_root.clone();
        let worker_handle = thread::Builder::new()
            .name("stoke-template-watcher".to_owned())
            .spawn(move || run_template_watcher_loop(engine, canonical_root, signal_rx))
            .map_err(|err| TemplateError::Watcher(err.to_string()))?;

        Ok(Self {
            debouncer: Arc::new(Mutex::new(Some(debouncer))),
            signal_tx: Some(signal_tx),
            worker_handle: Some(worker_handle),
            watched_root,
        })
    }

    /// Returns the canonical filesystem directory being watched.
    #[must_use]
    pub fn watched_root(&self) -> &Path {
        &self.watched_root
    }

    /// Gracefully stops the OS debouncer and joins the background reload thread.
    pub fn stop(mut self) {
        let debouncer = self
            .debouncer
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(d) = debouncer {
            d.stop();
        }
        if let Some(tx) = self.signal_tx.take() {
            let _ = tx.send(WatcherSignal::Shutdown);
        }
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TemplateWatcher {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.debouncer.lock() {
            drop(guard.take());
        }
        if let Some(tx) = self.signal_tx.take() {
            let _ = tx.send(WatcherSignal::Shutdown);
        }
    }
}

fn run_template_watcher_loop(
    engine: TemplateEngine,
    canonical_root: PathBuf,
    signal_rx: mpsc::Receiver<WatcherSignal>,
) {
    while let Ok(signal) = signal_rx.recv() {
        match signal {
            WatcherSignal::Shutdown => {
                tracing::debug!(root = %canonical_root.display(), "template watcher shutting down");
                break;
            }
            WatcherSignal::Batch(Ok(events)) => {
                let mut should_reload = false;
                for debounced in events {
                    if matches!(debounced.event.kind, EventKind::Access(_)) {
                        continue;
                    }
                    if debounced.event.need_rescan() {
                        should_reload = true;
                        break;
                    }
                    let is_remove_or_rename = matches!(
                        debounced.event.kind,
                        EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    );
                    for path in &debounced.event.paths {
                        if is_relevant_template_watch_path(
                            path,
                            &canonical_root,
                            is_remove_or_rename,
                        ) {
                            should_reload = true;
                            break;
                        }
                    }
                    if should_reload {
                        break;
                    }
                }

                if should_reload {
                    if let Err(err) = engine.reload() {
                        tracing::warn!(
                            error = %err,
                            root = %canonical_root.display(),
                            "failed to reload templates after filesystem change"
                        );
                    } else {
                        tracing::debug!(
                            root = %canonical_root.display(),
                            "reloaded MiniJinja templates after filesystem change"
                        );
                    }
                }
            }
            WatcherSignal::Batch(Err(errors)) => {
                for err in errors {
                    tracing::warn!(error = %err, "template watcher reported OS error");
                }
            }
        }
    }
}

fn is_relevant_template_watch_path(
    path: &Path,
    canonical_root: &Path,
    is_remove_or_rename: bool,
) -> bool {
    // Handle direct prefix match, canonicalized existing path, or deleted file under canonical parent
    // (needed on macOS where `/var` -> `/private/var`).
    let rel_buf = if let Ok(stripped) = path.strip_prefix(canonical_root) {
        stripped.to_path_buf()
    } else if let Ok(canon) = std::fs::canonicalize(path)
        && let Ok(stripped) = canon.strip_prefix(canonical_root)
    {
        stripped.to_path_buf()
    } else if let (Some(parent), Some(fname)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
        && let Ok(stripped) = canon_parent.join(fname).strip_prefix(canonical_root)
    {
        stripped.to_path_buf()
    } else {
        return false;
    };

    for comp in rel_buf.components() {
        if let Component::Normal(seg) = comp {
            let Some(s) = seg.to_str() else {
                return false;
            };
            if s.starts_with('.') {
                return false;
            }
        }
    }

    let Some(filename) = rel_buf.file_name().and_then(|s| s.to_str()) else {
        return false;
    };

    if filename.ends_with(".swp")
        || filename.ends_with(".swo")
        || filename.ends_with(".swx")
        || filename.ends_with(".tmp")
        || filename.ends_with('~')
        || (filename.starts_with('#') && filename.ends_with('#'))
    {
        return false;
    }

    // Reload on any allowed template extension, existing directory, or removed/renamed extensionless
    // directory (which no longer exists on disk so `path.is_dir()` would return `false`).
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    ALLOWED_TEMPLATE_EXTENSIONS.contains(&ext.as_str())
        || path.is_dir()
        || (is_remove_or_rename && ext.is_empty())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use chrono::{TimeZone, Utc};
    use indexmap::IndexMap;
    use minijinja::{UndefinedBehavior, Value, context};
    use serde_json::json;
    use tempfile::TempDir;

    use stoke_core::config::{SiteConfig, StokeConfig};
    use stoke_core::models::Entry;
    use stoke_core::schema::{
        Blueprint, BlueprintFieldEntry, BlueprintSection, EntryStatus, FieldDefinition, FieldType,
        FieldValue, SectionPlacement,
    };
    use stoke_core::store::ContentGraph;

    use super::*;
    use crate::lazy_entry::{LazyCascadeContext, LazyEntry};

    async fn build_rich_graph(root: &Path) -> Arc<ContentGraph> {
        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "Français".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let mut graph = ContentGraph::build(root, config).await.unwrap();

        let make_field = |handle: &str, ft: FieldType, localizable: bool| FieldDefinition {
            handle: handle.to_owned(),
            display: handle.to_owned(),
            field_type: ft,
            required: false,
            instructions: None,
            default: None,
            localizable,
            width: 100,
            show_when: None,
            hide_when: None,
            validate: Vec::new(),
            config: IndexMap::new(),
        };

        let mut related_field = make_field("related", FieldType::Entries, false);
        related_field
            .config
            .insert("collections".to_owned(), json!(["articles"]));

        let mut author_field = make_field("author", FieldType::Entries, false);
        author_field
            .config
            .insert("collections".to_owned(), json!(["articles"]));
        author_field.config.insert("max_items".to_owned(), json!(1));

        let mut sections = IndexMap::new();
        sections.insert(
            "main".to_owned(),
            BlueprintSection {
                display: "Main".to_owned(),
                placement: SectionPlacement::Main,
                fields: vec![
                    BlueprintFieldEntry::Inline(make_field("title", FieldType::Text, true)),
                    BlueprintFieldEntry::Inline(make_field("subtitle", FieldType::Text, true)),
                    BlueprintFieldEntry::Inline(make_field(
                        "summary_md",
                        FieldType::Markdown,
                        true,
                    )),
                    BlueprintFieldEntry::Inline(author_field),
                    BlueprintFieldEntry::Inline(related_field),
                ],
            },
        );
        let bp = Arc::new(Blueprint {
            handle: "article".to_owned(),
            namespace: "collections/articles".to_owned(),
            title: "Article".to_owned(),
            description: None,
            icon: None,
            color: None,
            sections,
        });
        graph.blueprints.insert(bp.key(), bp);

        let now = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();

        let mk = |id: &str,
                  site: &str,
                  origin_id: Option<&str>,
                  slug: &str,
                  title: Option<&str>,
                  summary_md: Option<&str>,
                  body: Option<&str>,
                  author: Option<&str>,
                  related: Vec<&str>| {
            let mut data = IndexMap::new();
            if let Some(t) = title {
                data.insert("title".to_owned(), FieldValue::String(t.to_owned()));
            }
            if let Some(md) = summary_md {
                data.insert("summary_md".to_owned(), FieldValue::String(md.to_owned()));
            }
            if let Some(a) = author {
                data.insert("author".to_owned(), FieldValue::String(a.to_owned()));
            }
            if !related.is_empty() {
                data.insert(
                    "related".to_owned(),
                    FieldValue::List(
                        related
                            .into_iter()
                            .map(|r| FieldValue::String(r.to_owned()))
                            .collect(),
                    ),
                );
            }
            Arc::new(Entry {
                id: id.to_owned(),
                collection: "articles".to_owned(),
                blueprint: "article".to_owned(),
                site: site.to_owned(),
                origin_id: origin_id.map(str::to_owned),
                slug: slug.to_owned(),
                uri: Some(format!("/articles/{slug}")),
                status: EntryStatus::Published,
                published_at: Some(now),
                updated_at: now,
                updated_by: None,
                data,
                body_markdown: body.map(str::to_owned),
                source_path: PathBuf::from(format!("content/collections/articles/{id}.md")),
                content_hash: id.to_owned(),
            })
        };

        // Cycle: cyc_a <-> cyc_b
        let cyc_a = mk(
            "cyc_a",
            "en",
            None,
            "cyc-a",
            Some("Cycle A"),
            None,
            None,
            None,
            vec!["cyc_b"],
        );
        let cyc_b = mk(
            "cyc_b",
            "en",
            None,
            "cyc-b",
            Some("Cycle B"),
            None,
            None,
            None,
            vec!["cyc_a"],
        );

        // Diamond DAG: dia_a -> {dia_b, dia_c} -> dia_d
        let dia_d = mk(
            "dia_d",
            "en",
            None,
            "dia-d",
            Some("Diamond D"),
            Some("**Deep**"),
            None,
            None,
            vec![],
        );
        let dia_b = mk(
            "dia_b",
            "en",
            None,
            "dia-b",
            Some("Diamond B"),
            None,
            None,
            None,
            vec!["dia_d"],
        );
        let dia_c = mk(
            "dia_c",
            "en",
            None,
            "dia-c",
            Some("Diamond C"),
            None,
            None,
            None,
            vec!["dia_d"],
        );
        let dia_a = mk(
            "dia_a",
            "en",
            None,
            "dia-a",
            Some("Diamond A"),
            None,
            None,
            None,
            vec!["dia_b", "dia_c"],
        );

        // Depth-4 chain: c0 -> c1 -> c2 -> c3 -> c4
        let c4 = mk(
            "c4",
            "en",
            None,
            "c4",
            Some("Chain 4"),
            None,
            None,
            None,
            vec![],
        );
        let c3 = mk(
            "c3",
            "en",
            None,
            "c3",
            Some("Chain 3"),
            None,
            None,
            None,
            vec!["c4"],
        );
        let c2 = mk(
            "c2",
            "en",
            None,
            "c2",
            Some("Chain 2"),
            None,
            None,
            None,
            vec!["c3"],
        );
        let c1 = mk(
            "c1",
            "en",
            None,
            "c1",
            Some("Chain 1"),
            None,
            None,
            None,
            vec!["c2"],
        );
        let c0 = mk(
            "c0",
            "en",
            None,
            "c0",
            Some("Chain 0"),
            None,
            None,
            None,
            vec!["c1"],
        );

        // Multi-site origin_id inheritance: art_en <- art_fr (non-localizable author ignores FR override)
        let author_en = mk(
            "auth_en",
            "en",
            None,
            "author-en",
            Some("Root Author"),
            None,
            None,
            None,
            vec![],
        );
        let author_wrong = mk(
            "auth_wrong",
            "en",
            None,
            "author-wrong",
            Some("Wrong Author"),
            None,
            None,
            None,
            vec![],
        );
        let art_en = mk(
            "art_en",
            "en",
            None,
            "hello",
            Some("English Title"),
            Some("Hello **bold** <script>alert(1)</script>"),
            Some("# Heading\n\nBody **content** with <script>evil()</script>."),
            Some("auth_en"),
            vec![],
        );
        let art_fr = mk(
            "art_fr",
            "fr",
            Some("art_en"),
            "bonjour",
            Some("Titre Français"),
            None,
            None,
            Some("auth_wrong"),
            vec![],
        );

        for e in [
            cyc_a,
            cyc_b,
            dia_d,
            dia_b,
            dia_c,
            dia_a,
            c4,
            c3,
            c2,
            c1,
            c0,
            author_en,
            author_wrong,
            art_en,
            art_fr,
        ] {
            graph.entries_by_id.insert(e.id.clone(), e);
        }

        graph.rebuild_indexes_and_validation();
        Arc::new(graph)
    }

    #[tokio::test]
    async fn lazy_entry_cycles_diamond_dag_depth_multisite_raw_and_none_contract() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();

        fs::write(
            tpl_dir.join("inspect.jinja"),
            r#"TITLE:{{ entry.title }}|SUB:{{ entry.subtitle }}|BODY:{{ entry.body_html }}|SUM:{{ entry.summary_md.html }}|WC:{{ entry.word_count }}|RAW_MD:{{ entry.raw.summary_md }}|RAW_BODY:{{ entry.raw.body_markdown }}|RAW_DEF:{{ entry.raw is defined }}|AUTH:{{ entry.author.title }}|RAW_AUTH:{{ entry.raw.author }}"#,
        )
        .unwrap();
        fs::write(
            tpl_dir.join("cycle.html"),
            "{{ entry.related[0].id }}->{{ entry.related[0].related[0].id }}:trunc={{ entry.related[0].related[0].truncated }}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("diamond.html"),
            "{{ entry.related[0].related[0].summary_md.html }}|{{ entry.related[1].related[0].summary_md.html }}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("depth.html"),
            "{{ entry.related[0].related[0].related[0].id }}|d4_trunc={{ entry.related[0].related[0].related[0].related[0].truncated }}",
        )
        .unwrap();
        fs::write(tpl_dir.join("json_out.html"), "{{ entry | tojson }}").unwrap();

        let graph = build_rich_graph(dir.path()).await;
        let engine = TemplateEngine::new(&tpl_dir).unwrap();

        // 1. Multi-site + XSS escaping on bare .jinja + Ammonia safe HTML + None formatter.
        let fr = graph.entry("art_fr").unwrap().clone();
        let lazy_fr = Value::from_object(LazyEntry::new(Arc::clone(&graph), fr));
        let out = engine
            .render_template_value("inspect.jinja", context! { entry => lazy_fr })
            .unwrap();
        assert!(out.contains("TITLE:Titre Français|"), "got: {out}");
        // Unset optional `subtitle` renders empty string, NOT literal "None"!
        assert!(out.contains("SUB:|"), "got: {out}");
        assert!(!out.contains("None"), "must never leak literal None: {out}");
        // Inherited body_markdown renders sanitized HTML (safe string, script stripped).
        assert!(out.contains("<strong>content</strong>"), "got: {out}");
        assert!(!out.contains("<script>"), "got: {out}");
        // summary_md shares parse with reading_metrics and renders safe HTML.
        assert!(out.contains("<strong>bold</strong>"), "got: {out}");
        // entry.raw.<field> returns raw unrendered markdown and honors non-localizable origin author.
        assert!(out.contains("RAW_DEF:True|"), "got: {out}");
        assert!(out.contains("AUTH:Root Author|"), "got: {out}");
        assert!(out.contains("RAW_AUTH:auth_en"), "got: {out}");
        // Untrusted `<script>` inside raw markdown is HTML-escaped on bare `.jinja`!
        assert!(
            out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "got: {out}"
        );

        // 2. Cycle terminates with LazyEntrySummary { truncated: true }.
        let cyc = Value::from_object(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("cyc_a").unwrap().clone(),
        ));
        let cyc_out = engine
            .render_template_value("cycle.html", context! { entry => cyc })
            .unwrap();
        assert_eq!(cyc_out, "cyc_b->cyc_a:trunc=True");

        // 3. Diamond DAG hydrates D fully along both branches.
        let dia = Value::from_object(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("dia_a").unwrap().clone(),
        ));
        let dia_out = engine
            .render_template_value("diamond.html", context! { entry => dia })
            .unwrap();
        assert_eq!(
            dia_out,
            "<p><strong>Deep</strong></p>\n|<p><strong>Deep</strong></p>\n"
        );

        // 4. Depth-4 chain hydrates c3 as full LazyEntry and truncates c4.
        let chain = Value::from_object(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("c0").unwrap().clone(),
        ));
        let chain_out = engine
            .render_template_value("depth.html", context! { entry => chain })
            .unwrap();
        assert_eq!(chain_out, "c3|d4_trunc=True");

        // 5. `tojson` omits `"raw"` and terminates cleanly on cycles.
        let cyc_json_entry = Value::from_object(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("cyc_a").unwrap().clone(),
        ));
        let json_out = engine
            .render_template_value("json_out.html", context! { entry => cyc_json_entry })
            .unwrap();
        assert!(
            !json_out.contains("\"raw\""),
            "tojson must omit raw: {json_out}"
        );
        assert!(json_out.contains("\"truncated\":true"), "got: {json_out}");

        // 6. Strict mode: declared optional Blueprint field (`subtitle`) succeeds, typo fails.
        let strict_engine =
            TemplateEngine::with_config(&tpl_dir, TemplateEngineConfig::for_validation()).unwrap();
        fs::write(tpl_dir.join("strict_ok.html"), "{{ entry.subtitle }}").unwrap();
        fs::write(tpl_dir.join("strict_typo.html"), "{{ entry.typo_field }}").unwrap();

        let art_en_lazy = Value::from_object(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("art_en").unwrap().clone(),
        ));
        assert_eq!(
            strict_engine
                .render_template_value("strict_ok.html", context! { entry => art_en_lazy.clone() })
                .unwrap(),
            ""
        );
        let typo_err = strict_engine
            .render_template_value("strict_typo.html", context! { entry => art_en_lazy })
            .unwrap_err();
        let diag = typo_err.to_validation_diagnostic();
        assert_eq!(diag.category, DiagnosticCategory::Template);
        assert_eq!(diag.rule, "template_undefined");
    }

    #[tokio::test]
    async fn lazy_cascade_context_precedence_and_protected_namespaces() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("cascade.html"),
            "{{ title }}|{{ subtitle }}|{{ site.name }}|{{ request.path }}|{{ entry.slug }}",
        )
        .unwrap();

        let graph = build_rich_graph(dir.path()).await;
        let entry = Arc::new(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("art_en").unwrap().clone(),
        ));

        let mut base = IndexMap::new();
        base.insert("title".to_owned(), Value::from("Base Title"));
        base.insert("subtitle".to_owned(), Value::from("Inherited Subtitle"));
        base.insert("site".to_owned(), context! { name => "Stoke Site" });
        base.insert("request".to_owned(), context! { path => "/articles/hello" });

        let ctx = Value::from_object(LazyCascadeContext::new(base, Some(entry)));
        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let out = engine.render_template_value("cascade.html", ctx).unwrap();
        // `title` promoted from entry overrides base; unset optional `subtitle` preserves inherited default.
        assert_eq!(
            out,
            "English Title|Inherited Subtitle|Stoke Site|/articles/hello|hello"
        );
    }

    #[test]
    fn html_auto_escape_preserves_slashes_while_escaping_html_metacharacters() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("urls.html"),
            r#"<a href="{{ url }}">{{ text }}</a>"#,
        )
        .unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let rendered = engine
            .render_template(
                "urls.html",
                context! {
                    url => "/en/support?a=1&b=2",
                    text => r#"<script>"a"&'b'</script>"#,
                },
            )
            .unwrap();
        assert_eq!(
            rendered,
            r#"<a href="/en/support?a=1&amp;b=2">&lt;script&gt;&quot;a&quot;&amp;&#x27;b&#x27;&lt;/script&gt;</a>"#
        );
        assert!(!rendered.contains("&#x2f;"));
    }

    #[test]
    fn layout_inheritance_includes_and_recursion_limit_diagnostics() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(tpl_dir.join("layouts")).unwrap();
        fs::create_dir_all(tpl_dir.join("partials")).unwrap();

        fs::write(
            tpl_dir.join("layouts/base.html"),
            "<!doctype html><html><body>{% include 'partials/nav.html' %}{% block content %}{% endblock %}</body></html>",
        )
        .unwrap();
        fs::write(tpl_dir.join("partials/nav.html"), "<nav>NAV</nav>").unwrap();
        fs::write(
            tpl_dir.join("home.html"),
            "{% extends 'layouts/base.html' %}{% block content %}<h1>{{ heading }}</h1>{% endblock %}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("inf_macro.html"),
            "{% macro boom(n) %}{{ boom(n + 1) }}{% endmacro %}{{ boom(0) }}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("self_inc.html"),
            "{% include 'self_inc.html' %}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("broken.html"),
            "line1\nline2\n   {{ unclosed_expr\n",
        )
        .unwrap();

        let engine = TemplateEngine::with_config(
            &tpl_dir,
            TemplateEngineConfig::default().with_debug_info(true),
        )
        .unwrap();

        let home = engine
            .render_template("home.html", context! { heading => "Welcome <Stoke>" })
            .unwrap();
        assert_eq!(
            home,
            "<!doctype html><html><body><nav>NAV</nav><h1>Welcome &lt;Stoke&gt;</h1></body></html>"
        );

        // Recursive macro hits recursion limit 64.
        let macro_err = engine
            .render_template("inf_macro.html", context! {})
            .unwrap_err();
        let macro_diag = macro_err.to_validation_diagnostic();
        assert_eq!(macro_diag.rule, "template_recursion_limit");

        // Self-including template wraps recursion limit in BadInclude; diagnostic walks `.source()`.
        let inc_err = engine
            .render_template("self_inc.html", context! {})
            .unwrap_err();
        let inc_diag = inc_err.to_validation_diagnostic();
        assert_eq!(inc_diag.rule, "template_recursion_limit");

        // `compile_check_all` finds `broken.html` with exact line/col diagnostic.
        let compile_errors = engine.compile_check_all();
        assert_eq!(compile_errors.len(), 1);
        let diag = compile_errors[0].to_validation_diagnostic();
        assert_eq!(diag.category, DiagnosticCategory::Template);
        assert_eq!(diag.rule, "template_syntax");
        assert_eq!(diag.file, "templates/broken.html");
        assert!(
            diag.field_path
                .as_deref()
                .unwrap_or("")
                .starts_with("line 3"),
            "expected line 3, got: {:?}",
            diag.field_path
        );
    }

    #[test]
    fn loader_rejects_traversal_dotfiles_nul_drive_prefixes_and_symlink_escapes() {
        let outer = TempDir::new().unwrap();
        let secret = outer.path().join("secret.html");
        fs::write(&secret, "TOP SECRET").unwrap();

        let tpl_dir = outer.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(tpl_dir.join(".hidden.html"), "HIDDEN").unwrap();
        fs::write(tpl_dir.join("notes.rs"), "RUST").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, tpl_dir.join("escape.html")).unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();

        for bad in [
            "../secret.html",
            ".hidden.html",
            "sub/.env.html",
            "bad\0.html",
            "C:\\Windows\\win.html",
            "C:evil.html",
            "/etc/passwd.html",
            "notes.rs",
        ] {
            assert!(
                engine.render_template(bad, context! {}).is_err(),
                "expected unsafe path {bad:?} to be rejected"
            );
        }

        #[cfg(unix)]
        assert!(
            engine.render_template("escape.html", context! {}).is_err(),
            "expected symlink escape to be rejected"
        );
    }

    #[test]
    fn hot_reload_watcher_reloads_on_template_edit() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();

        let page = tpl_dir.join("live.html");
        fs::write(&page, "v1: {{ name }}").unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        assert_eq!(
            engine
                .render_template("live.html", context! { name => "Stoke" })
                .unwrap(),
            "v1: Stoke"
        );

        let watcher = engine
            .watch_with_debounce(Duration::from_millis(25))
            .unwrap();

        // Give OS watcher a brief moment to attach before modifying file.
        thread::sleep(Duration::from_millis(50));
        fs::write(&page, "v2: {{ name }}!").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut updated = false;
        while Instant::now() < deadline {
            if let Ok(rendered) = engine.render_template("live.html", context! { name => "Stoke" })
                && rendered == "v2: Stoke!"
            {
                updated = true;
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }

        watcher.stop();
        assert!(
            updated,
            "expected TemplateWatcher to hot-reload live.html to v2"
        );
    }

    #[test]
    fn undefined_behavior_matrix_matches_r2_1() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(tpl_dir.join("missing.html"), "{{ missing.a.b }}").unwrap();
        fs::write(
            tpl_dir.join("if_missing.html"),
            "{% if missing %}Y{% else %}N{% endif %}",
        )
        .unwrap();

        let chainable = TemplateEngine::with_config(
            &tpl_dir,
            TemplateEngineConfig::default().with_undefined_behavior(UndefinedBehavior::Chainable),
        )
        .unwrap();
        assert_eq!(
            chainable
                .render_template("missing.html", context! {})
                .unwrap(),
            ""
        );
        assert_eq!(
            chainable
                .render_template("if_missing.html", context! {})
                .unwrap(),
            "N"
        );

        let semi = TemplateEngine::with_config(
            &tpl_dir,
            TemplateEngineConfig::default().with_undefined_behavior(UndefinedBehavior::SemiStrict),
        )
        .unwrap();
        assert!(semi.render_template("missing.html", context! {}).is_err());
        assert_eq!(
            semi.render_template("if_missing.html", context! {})
                .unwrap(),
            "N"
        );

        let strict = TemplateEngine::with_config(
            &tpl_dir,
            TemplateEngineConfig::default().with_undefined_behavior(UndefinedBehavior::Strict),
        )
        .unwrap();
        assert!(strict.render_template("missing.html", context! {}).is_err());
        assert!(
            strict
                .render_template("if_missing.html", context! {})
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn compile_check_all_terminates_cleanly_on_in_sandbox_directory_symlink_cycle() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        let sub_dir = tpl_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(tpl_dir.join("ok.html"), "<p>OK</p>").unwrap();
        std::os::unix::fs::symlink(&tpl_dir, sub_dir.join("loop")).unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let errors = engine.compile_check_all();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    }

    #[tokio::test]
    async fn lazy_entry_hides_draft_relations_inherits_undeclared_origin_fields_and_blocks_system_key_fallback()
     {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("check.html"),
            "REL:{% for r in entry.related %}{{ r.id }},{% endfor %}|EXT:{{ entry.extra_origin }}|RAW_EXT:{{ entry.raw.extra_origin }}|PUB:{{ published_at }}",
        )
        .unwrap();

        let base_graph = build_rich_graph(dir.path()).await;
        let mut graph = (*base_graph).clone();
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();

        // Add an undeclared field on `art_en` and a draft related entry on `art_fr`.
        let draft_rel = Arc::new(Entry {
            id: "draft_rel".to_owned(),
            collection: "articles".to_owned(),
            blueprint: "article".to_owned(),
            site: "en".to_owned(),
            origin_id: None,
            slug: "secret-rel".to_owned(),
            uri: Some("/articles/secret-rel".to_owned()),
            status: EntryStatus::Draft,
            published_at: None,
            updated_at: now,
            updated_by: None,
            data: IndexMap::from([("title".to_owned(), FieldValue::String("Secret".to_owned()))]),
            body_markdown: None,
            source_path: PathBuf::from("content/collections/articles/draft_rel.md"),
            content_hash: "draft_rel".to_owned(),
        });
        graph.entries_by_id.insert(draft_rel.id.clone(), draft_rel);

        let mut en_clone = (*graph.entries_by_id["art_en"]).clone();
        en_clone.data.insert(
            "extra_origin".to_owned(),
            FieldValue::String("inherited-val".to_owned()),
        );
        en_clone.data.insert(
            "related".to_owned(),
            FieldValue::List(vec![
                FieldValue::String("draft_rel".to_owned()),
                FieldValue::String("auth_en".to_owned()),
            ]),
        );
        graph
            .entries_by_id
            .insert(en_clone.id.clone(), Arc::new(en_clone));

        let mut fr_clone = (*graph.entries_by_id["art_fr"]).clone();
        fr_clone.published_at = None;
        graph
            .entries_by_id
            .insert(fr_clone.id.clone(), Arc::new(fr_clone));
        graph.rebuild_indexes_and_validation();
        let graph = Arc::new(graph);

        let lazy_fr = Arc::new(LazyEntry::new(
            Arc::clone(&graph),
            graph.entry("art_fr").unwrap().clone(),
        ));
        let mut base = IndexMap::new();
        base.insert(
            "published_at".to_owned(),
            Value::from("1999-01-01T00:00:00Z"),
        );
        let ctx = Value::from_object(LazyCascadeContext::new(base, Some(lazy_fr)));

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let public_scope = RenderScope::new(Arc::clone(&graph), "fr", "/fr/bonjour").with_now(now);
        let out = engine
            .render_with_graph("check.html", ctx, public_scope)
            .unwrap();

        // `draft_rel` must be omitted from public renders; undeclared `extra_origin` inherited via origin_id;
        // unset `published_at` must NOT inherit ancestor/base `1999-01-01`.
        assert_eq!(
            out,
            "REL:auth_en,|EXT:inherited-val|RAW_EXT:inherited-val|PUB:"
        );
    }

    #[tokio::test]
    async fn lazy_entry_resolves_non_localizable_entries_field_to_active_site_with_fallback() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let tpl_dir = root.join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("home.html"),
            "{% for g in entry.games %}{{ g.id }}:{{ g.site }}:{{ g.title }}:{{ g.uri }}|{% endfor %}",
        )
        .unwrap();

        let write = |rel: &str, contents: &str| {
            let p = root.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, contents).unwrap();
        };

        write(
            "blueprints/collections/home/home.yaml",
            r#"handle: home
namespace: collections/home
title: Home
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
      - handle: games
        display: Games
        type: entries
        localizable: false
        config:
          collections: ["games"]
"#,
        );
        write(
            "blueprints/collections/games/game.yaml",
            r#"handle: game
namespace: collections/games
title: Game
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
"#,
        );
        write(
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ndefault_blueprint: collections/home/home\nsites:\n  - el\n  - en\n",
        );
        write(
            "content/collections/games/collection.yaml",
            "title: Games\nroute: /games/{slug}\ndefault_blueprint: collections/games/game\nsites:\n  - el\n  - en\n",
        );

        // Greek origin games:
        // 1: published el + published en -> resolves to en on /en
        // 2: published el + no en -> falls back to el on /en
        // 3: published el + draft en -> falls back to el publicly, resolves to draft en in preview
        // 4: draft el + published en -> resolves to en publicly on /en
        // 5: draft el + draft en -> hidden publicly, resolves to draft en in preview
        write(
            "content/collections/games/el/g1.md",
            "---\nid: g1-el\ntitle: G1-EL\nslug: g1\nstatus: published\n---\n",
        );
        write(
            "content/collections/games/en/g1.md",
            "---\nid: g1-en\norigin_id: g1-el\ntitle: G1-EN\nslug: g1-en\nstatus: published\n---\n",
        );
        write(
            "content/collections/games/el/g2.md",
            "---\nid: g2-el\ntitle: G2-EL\nslug: g2\nstatus: published\n---\n",
        );
        write(
            "content/collections/games/el/g3.md",
            "---\nid: g3-el\ntitle: G3-EL\nslug: g3\nstatus: published\n---\n",
        );
        write(
            "content/collections/games/en/g3.md",
            "---\nid: g3-en\norigin_id: g3-el\ntitle: G3-EN-DRAFT\nslug: g3-en\nstatus: draft\n---\n",
        );
        write(
            "content/collections/games/el/g4.md",
            "---\nid: g4-el\ntitle: G4-EL-DRAFT\nslug: g4\nstatus: draft\n---\n",
        );
        write(
            "content/collections/games/en/g4.md",
            "---\nid: g4-en\norigin_id: g4-el\ntitle: G4-EN\nslug: g4-en\nstatus: published\n---\n",
        );
        write(
            "content/collections/games/el/g5.md",
            "---\nid: g5-el\ntitle: G5-EL-DRAFT\nslug: g5\nstatus: draft\n---\n",
        );
        write(
            "content/collections/games/en/g5.md",
            "---\nid: g5-en\norigin_id: g5-el\ntitle: G5-EN-DRAFT\nslug: g5-en\nstatus: draft\n---\n",
        );

        write(
            "content/collections/home/el/home.md",
            "---\nid: home-el\ntitle: Home EL\nslug: home\nstatus: published\ngames:\n  - g1-el\n  - g2-el\n  - g3-el\n  - g4-el\n  - g5-el\n---\n",
        );
        write(
            "content/collections/home/en/home.md",
            "---\nid: home-en\norigin_id: home-el\ntitle: Home EN\nslug: home\nstatus: published\n---\n",
        );

        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "el".to_owned(),
                    name: "Greek".to_owned(),
                    locale: "el".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/en".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: None,
                },
            ],
            ..StokeConfig::default()
        };

        let graph = Arc::new(ContentGraph::build(root, config).await.unwrap());
        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();

        // Public render on /en:
        let lazy_en_pub = Arc::new(LazyEntry::with_site(
            Arc::clone(&graph),
            graph.entry("home-en").unwrap().clone(),
            "en",
        ));
        let out_pub = engine
            .render_with_graph(
                "home.html",
                Value::from_object(LazyCascadeContext::new(IndexMap::new(), Some(lazy_en_pub))),
                RenderScope::new(Arc::clone(&graph), "en", "/").with_now(now),
            )
            .unwrap();
        assert_eq!(
            out_pub,
            "g1-en:en:G1-EN:/en/games/g1-en|g2-el:el:G2-EL:/games/g2|g3-el:el:G3-EL:/games/g3|g4-en:en:G4-EN:/en/games/g4-en|"
        );

        // Preview render (`include_drafts = true`) on /en:
        let lazy_en_prev = Arc::new(LazyEntry::with_site(
            Arc::clone(&graph),
            graph.entry("home-en").unwrap().clone(),
            "en",
        ));
        let out_prev = engine
            .render_with_graph(
                "home.html",
                Value::from_object(LazyCascadeContext::new(IndexMap::new(), Some(lazy_en_prev))),
                RenderScope::new(Arc::clone(&graph), "en", "/")
                    .with_include_drafts(true)
                    .with_now(now),
            )
            .unwrap();
        assert_eq!(
            out_prev,
            "g1-en:en:G1-EN:/en/games/g1-en|g2-el:el:G2-EL:/games/g2|g3-en:en:G3-EN-DRAFT:/en/games/g3-en|g4-en:en:G4-EN:/en/games/g4-en|g5-en:en:G5-EN-DRAFT:/en/games/g5-en|"
        );

        // Default site (el) render stays in Greek (and does not show draft g4-el or leak g4-en):
        let lazy_el = Arc::new(LazyEntry::with_site(
            Arc::clone(&graph),
            graph.entry("home-el").unwrap().clone(),
            "el",
        ));
        let out_el = engine
            .render_with_graph(
                "home.html",
                Value::from_object(LazyCascadeContext::new(IndexMap::new(), Some(lazy_el))),
                RenderScope::new(Arc::clone(&graph), "el", "/").with_now(now),
            )
            .unwrap();
        assert_eq!(
            out_el,
            "g1-el:el:G1-EL:/games/g1|g2-el:el:G2-EL:/games/g2|g3-el:el:G3-EL:/games/g3|"
        );

        // `entry_by_id()` on `/en` preserves active-site resolution for related entries, and
        // `link` (`kind: entry`) fields record referenced entries during Live Preview renders.
        fs::write(
            tpl_dir.join("via_query.html"),
            "{% set h = entry_by_id('home-el') %}{% for g in h.games %}{{ g.id }}|{% endfor %}",
        )
        .unwrap();
        let via_query = engine
            .render_with_graph(
                "via_query.html",
                Value::from_object(LazyCascadeContext::new(IndexMap::new(), None)),
                RenderScope::new(Arc::clone(&graph), "en", "/").with_now(now),
            )
            .unwrap();
        assert_eq!(via_query, "g1-en|g2-el|g3-el|g4-en|");

        // Verify `hydrate_link` records referenced entry IDs in Live Preview mode.
        write(
            "blueprints/collections/home/home.yaml",
            r#"handle: home
namespace: collections/home
title: Home
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
      - handle: games
        display: Games
        type: entries
        localizable: false
        config:
          collections: ["games"]
      - handle: spotlight
        display: Spotlight
        type: link
        localizable: false
        config:
          collections: ["games"]
"#,
        );
        write(
            "content/collections/home/el/home.md",
            "---\nid: home-el\ntitle: Home EL\nslug: home\nstatus: published\ngames:\n  - g1-el\nspotlight:\n  kind: entry\n  entry_id: g2-el\n  label: Featured\n---\n",
        );
        let graph2 = Arc::new(
            ContentGraph::build(
                root,
                StokeConfig {
                    sites: graph.config.sites.clone(),
                    ..StokeConfig::default()
                },
            )
            .await
            .unwrap(),
        );
        fs::write(
            tpl_dir.join("spotlight.html"),
            r#"<a href="{{ entry.spotlight.url }}">{{ entry.spotlight.label }}</a>"#,
        )
        .unwrap();
        let collector = Arc::new(PreviewEntryCollector::with_excluded_entry("home-en"));
        let lazy_spot = Arc::new(LazyEntry::with_site(
            Arc::clone(&graph2),
            graph2.entry("home-en").unwrap().clone(),
            "en",
        ));
        let spot_html = engine
            .render_with_graph(
                "spotlight.html",
                Value::from_object(LazyCascadeContext::new(IndexMap::new(), Some(lazy_spot))),
                RenderScope::new(Arc::clone(&graph2), "en", "/")
                    .with_include_drafts(true)
                    .with_visual_edit_markers(true)
                    .with_referenced_entries_collector(Arc::clone(&collector))
                    .with_now(now),
            )
            .unwrap();
        assert_eq!(spot_html, r#"<a href="/games/g2">Featured</a>"#);
        assert_eq!(collector.snapshot_ids(), vec!["g2-el".to_owned()]);
    }
}
