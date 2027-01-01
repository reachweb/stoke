//! Static project, schema, content, and template validator (`T2.8`).
//!
//! Keeps `stoke-templates` decoupled from `stoke-media` via [`AssetChecker`] (matching
//! [`crate::filters::MediaUrlResolver`]) while validating:
//!
//! 1. **Workspace YAML & frontmatter syntax** (`config/stoke.yaml`, `blueprints/**/*.yaml`,
//!    `fieldsets/**/*.yaml`, `blocks/**/*.yaml`, `content/**/*.yaml`, `content/**/*.md`).
//! 2. **Blueprint, referential, asset, navigation, and unused-field checks** across every entry,
//!    taxonomy term, global set, and navigation tree.
//! 3. **MiniJinja compilation** of every template under `templates/`.
//! 4. **Static template partial references** (`{% extends %}`, `{% include %}`, `{% import %}`,
//!    `{% from %}`) and explicit `collection.template` / `entry.template` overrides.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use stoke_core::codec::parse_frontmatter;
use stoke_core::config::{MAX_CONFIG_BYTES, config_yaml_options};
use stoke_core::fs::SafePath;
use stoke_core::models::{Entry, NavNode};
use stoke_core::parallel::map_in_parallel;
use stoke_core::schema::{Blueprint, FieldValue};
use stoke_core::store::{ContentGraph, ContentStore, MAX_LINEAGE_HOPS};
use stoke_core::validation::{
    AssetInfo, DiagnosticCategory, DiagnosticSeverity, ReferentialLookup, ValidationContext,
    ValidationDiagnostic, join_field_path, truncate_actual, validate_data,
};

use crate::engine::{ALLOWED_TEMPLATE_EXTENSIONS, TemplateEngine, validate_template_name};

/// Maximum directory nesting depth traversed while scanning workspace YAML and templates.
const MAX_WALK_DEPTH: usize = 64;

/// Maximum navigation nesting depth traversed while checking `NavNode::entry_id` references.
const MAX_NAV_DEPTH: usize = 64;

/// Maximum raw Markdown file size read during workspace YAML/frontmatter syntax scans (4 MiB).
const MAX_MARKDOWN_SCAN_BYTES: usize = 4 * 1024 * 1024;

/// Maximum raw template file size read during static directive scans (4 MiB).
const MAX_TEMPLATE_SCAN_BYTES: usize = 4 * 1024 * 1024;

// =============================================================================
// AssetChecker Abstraction
// =============================================================================

/// Decoupled asset existence checker injected into [`ProjectValidator`] and
/// [`crate::links::LinkChecker`] so `stoke-templates` never depends directly on `stoke-media`.
pub trait AssetChecker: Send + Sync {
    /// Returns `true` when the asset at disk-relative `rel_path` exists.
    fn asset_exists(&self, rel_path: &str) -> bool;
}

/// Local filesystem [`AssetChecker`] backed by [`SafePath::resolve`] so path traversal (`..`),
/// Windows drive prefixes, NUL bytes, and escaping symlinks are always rejected.
#[derive(Debug, Clone)]
pub struct FilesystemAssetChecker {
    asset_root: PathBuf,
}

impl FilesystemAssetChecker {
    /// Creates a [`FilesystemAssetChecker`] anchored at `asset_root`.
    #[must_use]
    pub fn new(asset_root: impl Into<PathBuf>) -> Self {
        Self {
            asset_root: asset_root.into(),
        }
    }

    /// Returns the configured asset root directory.
    #[must_use]
    pub fn asset_root(&self) -> &Path {
        &self.asset_root
    }
}

impl AssetChecker for FilesystemAssetChecker {
    fn asset_exists(&self, rel_path: &str) -> bool {
        let Some(clean_rel) = sanitize_asset_rel_path(rel_path) else {
            return false;
        };
        let Ok(safe) = SafePath::resolve(&self.asset_root, &clean_rel) else {
            return false;
        };
        safe.as_path().is_file()
    }
}

/// Thread-safe memoizing wrapper around any [`AssetChecker`] so batch validation and link
/// checking avoid repeating `SafePath::resolve` and `stat()` syscalls for frequently referenced
/// assets (such as logos, favicons, and hero images shared across thousands of entries).
pub(crate) struct MemoizedAssetChecker<'a> {
    inner: &'a dyn AssetChecker,
    cache: RwLock<HashMap<String, bool>>,
}

impl<'a> MemoizedAssetChecker<'a> {
    pub(crate) fn new(inner: &'a dyn AssetChecker) -> Self {
        Self {
            inner,
            cache: RwLock::new(HashMap::new()),
        }
    }
}

impl AssetChecker for MemoizedAssetChecker<'_> {
    fn asset_exists(&self, rel_path: &str) -> bool {
        if let Ok(guard) = self.cache.read()
            && let Some(&exists) = guard.get(rel_path)
        {
            return exists;
        }
        let exists = self.inner.asset_exists(rel_path);
        if let Ok(mut guard) = self.cache.write() {
            guard.insert(rel_path.to_owned(), exists);
        }
        exists
    }
}

/// Cleans a disk-relative asset path prior to [`SafePath::resolve`].
///
/// Strips at most one leading `'/'` (rejecting protocol-relative `'//'`), rejects backslashes,
/// NUL bytes, control characters, and traversal/prefix components.
pub(crate) fn sanitize_asset_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }

    let without_leading = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if without_leading.is_empty() || without_leading.starts_with('/') {
        return None;
    }

    let mut segments = Vec::new();
    for comp in Path::new(without_leading).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() || s.contains(':') {
                    return None;
                }
                segments.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    (!segments.is_empty()).then(|| segments.join("/"))
}

// =============================================================================
// ValidationReport
// =============================================================================

/// Deterministic summary and structured diagnostic list produced by [`ProjectValidator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    /// `true` when `error_count == 0` and (`!strict || warning_count == 0`).
    pub valid: bool,
    /// Whether warnings fail validation (`stoke validate --strict`).
    pub strict: bool,
    /// Total number of [`DiagnosticSeverity::Error`] diagnostics.
    pub error_count: usize,
    /// Total number of [`DiagnosticSeverity::Warning`] diagnostics.
    pub warning_count: usize,
    /// Deduplicated, deterministically sorted validation diagnostics.
    pub diagnostics: Vec<ValidationDiagnostic>,
}

impl ValidationReport {
    /// Builds a deduplicated, deterministically sorted [`ValidationReport`] from raw diagnostics.
    ///
    /// Diagnostics are sorted by `(file, field_path, rule, message)` and counted by severity.
    #[must_use]
    pub fn from_diagnostics(diagnostics: Vec<ValidationDiagnostic>, strict: bool) -> Self {
        let mut deduped = Vec::with_capacity(diagnostics.len());
        let mut seen: HashSet<(
            DiagnosticSeverity,
            DiagnosticCategory,
            String,
            Option<String>,
            String,
            String,
        )> = HashSet::with_capacity(diagnostics.len());

        for diag in diagnostics {
            let key = (
                diag.severity,
                diag.category,
                diag.file.clone(),
                diag.field_path.clone(),
                diag.rule.clone(),
                diag.message.clone(),
            );
            if seen.insert(key) {
                deduped.push(diag);
            }
        }

        deduped.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| a.field_path.cmp(&b.field_path))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.message.cmp(&b.message))
                .then_with(|| severity_rank(a.severity).cmp(&severity_rank(b.severity)))
        });

        let error_count = deduped
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count();
        let warning_count = deduped
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count();
        let valid = error_count == 0 && (!strict || warning_count == 0);

        Self {
            valid,
            strict,
            error_count,
            warning_count,
            diagnostics: deduped,
        }
    }
}

const fn severity_rank(severity: DiagnosticSeverity) -> u8 {
    match severity {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
    }
}

// =============================================================================
// ProjectValidator
// =============================================================================

/// Static validator for a complete Stoke CMS workspace (`stoke validate`).
pub struct ProjectValidator;

impl ProjectValidator {
    /// Runs all static checks against `store` and `templates` with `strict = false`.
    ///
    /// When `media` is `None`, falls back to a [`FilesystemAssetChecker`] anchored at
    /// `store.root().join(graph.config.storage.active_local_asset_root())` (or `storage.asset_root`).
    #[must_use]
    pub fn validate_all(
        store: &ContentStore,
        templates: &TemplateEngine,
        media: Option<&dyn AssetChecker>,
    ) -> ValidationReport {
        Self::validate_all_with_options(store, templates, media, false)
    }

    /// Runs all static checks against `store` and `templates`, honoring `strict`.
    ///
    /// Warnings (such as `unused_blueprint_field` or `hidden_field_has_value`) are always
    /// collected and counted in [`ValidationReport::warning_count`]; setting `strict = true`
    /// marks [`ValidationReport::valid`] as `false` whenever `warning_count > 0`.
    #[must_use]
    pub fn validate_all_with_options(
        store: &ContentStore,
        templates: &TemplateEngine,
        media: Option<&dyn AssetChecker>,
        strict: bool,
    ) -> ValidationReport {
        let graph = store.load();
        Self::validate_graph_with_options(store.root(), &graph, templates, media, strict)
    }

    /// Runs all static checks against an explicit `(root, graph, templates)` triple.
    #[must_use]
    pub fn validate_graph_with_options(
        root: &Path,
        graph: &ContentGraph,
        templates: &TemplateEngine,
        media: Option<&dyn AssetChecker>,
        strict: bool,
    ) -> ValidationReport {
        let local_asset_root = graph
            .config
            .storage
            .active_local_asset_root()
            .unwrap_or(&graph.config.storage.asset_root);
        let default_checker = FilesystemAssetChecker::new(root.join(local_asset_root));
        let raw_checker: &dyn AssetChecker = media.unwrap_or(&default_checker);
        let memoized_checker = MemoizedAssetChecker::new(raw_checker);
        let asset_checker: &dyn AssetChecker = &memoized_checker;

        let mut diagnostics = Vec::new();

        // 1. YAML & frontmatter syntax checks across workspace files on disk.
        diagnostics.extend(Self::validate_yaml_files(root));

        // 1b. Workspace `stoke.lock` schema, version sync, and addon compatibility checks (if present).
        diagnostics.extend(stoke_core::lockfile::validate_workspace_lockfile(
            root,
            stoke_core::VERSION,
        ));

        // 2. Graph, Blueprint, referential, asset, navigation, and unused-field checks.
        validate_content_graph(graph, asset_checker, &mut diagnostics);

        // 3. MiniJinja template compilation & static directive / partial checks.
        diagnostics.extend(Self::validate_templates_only(templates));

        // 4. Configured collection & entry template override existence checks.
        validate_configured_templates(graph, templates, &mut diagnostics);

        ValidationReport::from_diagnostics(diagnostics, strict)
    }

    /// Recursively scans workspace YAML and Markdown frontmatter files on disk using
    /// `config_yaml_options()` and `parse_frontmatter`, emitting `rule: "yaml_syntax"` errors
    /// for any malformed file.
    #[must_use]
    pub fn validate_yaml_files(root: &Path) -> Vec<ValidationDiagnostic> {
        let mut diagnostics = Vec::new();
        if !root.is_dir() {
            return diagnostics;
        }

        let Ok(canonical_root) = std::fs::canonicalize(root) else {
            return diagnostics;
        };

        // `config/stoke.yaml` and `config/webhooks.yaml` (if present).
        for cfg_rel in ["config/stoke.yaml", "config/webhooks.yaml"] {
            if let Ok(safe_cfg) = SafePath::resolve(&canonical_root, cfg_rel)
                && safe_cfg.as_path().is_file()
            {
                check_yaml_file(safe_cfg.as_path(), cfg_rel, &mut diagnostics);
            }
        }

        // Schema & content directories.
        for &(dir_rel, include_markdown) in &[
            ("blueprints", false),
            ("fieldsets", false),
            ("blocks", false),
            ("content", true),
        ] {
            let Ok(safe_dir) = SafePath::resolve(&canonical_root, dir_rel) else {
                continue;
            };
            if !safe_dir.as_path().is_dir() {
                continue;
            }
            let mut files = Vec::new();
            let mut visited_dirs = HashSet::new();
            visited_dirs.insert(safe_dir.as_path().to_path_buf());
            walk_workspace_dir(
                &canonical_root,
                safe_dir.as_path(),
                0,
                include_markdown,
                &mut visited_dirs,
                &mut files,
            );
            files.sort_by(|a, b| a.0.cmp(&b.0));

            let per_file_diags = map_in_parallel(&files, |(rel_posix, abs_path, is_markdown)| {
                let mut local = Vec::new();
                if *is_markdown {
                    check_markdown_frontmatter_file(abs_path, rel_posix, &mut local);
                } else {
                    check_yaml_file(abs_path, rel_posix, &mut local);
                }
                local
            });
            for batch in per_file_diags {
                diagnostics.extend(batch);
            }
        }

        diagnostics
    }

    /// Runs MiniJinja compilation checks (`compile_check_all`) and static template directive checks
    /// (`{% extends %}`, `{% include %}`, `{% import %}`, `{% from %}`) across `templates/`.
    #[must_use]
    pub fn validate_templates_only(templates: &TemplateEngine) -> Vec<ValidationDiagnostic> {
        let mut diagnostics = Vec::new();

        for err in templates.compile_check_all() {
            diagnostics.push(err.to_validation_diagnostic());
        }

        check_template_directives(templates, &mut diagnostics);

        diagnostics
    }
}

// =============================================================================
// Phase A: Workspace YAML & Frontmatter Syntax Checks
// =============================================================================

fn walk_workspace_dir(
    canonical_root: &Path,
    dir: &Path,
    depth: usize,
    include_markdown: bool,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf, bool)>,
) {
    if depth >= MAX_WALK_DEPTH {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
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

        // Fast path: `dir` is already canonical and confined under `canonical_root`. When
        // `symlink_metadata` confirms a regular non-symlink file, skip per-file `SafePath::resolve`
        // canonicalization (eliminating thousands of redundant `lstat` syscalls on large corpora).
        // Directories and symlinks still pass through `SafePath::resolve` to enforce confinement.
        let Ok(sym_meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if sym_meta.file_type().is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            match ext.as_str() {
                "yaml" | "yml" => out.push((rel_posix, path, false)),
                "md" if include_markdown => out.push((rel_posix, path, true)),
                _ => {}
            }
            continue;
        }

        let Ok(safe) = SafePath::resolve(canonical_root, &rel_posix) else {
            continue;
        };

        let Ok(meta) = std::fs::metadata(safe.as_path()) else {
            continue;
        };

        if meta.is_dir() {
            let canon_dir = safe.as_path().to_path_buf();
            if visited_dirs.insert(canon_dir.clone()) {
                walk_workspace_dir(
                    canonical_root,
                    &canon_dir,
                    depth + 1,
                    include_markdown,
                    visited_dirs,
                    out,
                );
            }
        } else if meta.is_file() {
            let ext = safe
                .as_path()
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            match ext.as_str() {
                "yaml" | "yml" => out.push((rel_posix, safe.as_path().to_path_buf(), false)),
                "md" if include_markdown => {
                    out.push((rel_posix, safe.as_path().to_path_buf(), true));
                }
                _ => {}
            }
        }
    }
}

fn check_yaml_file(abs_path: &Path, rel_posix: &str, diagnostics: &mut Vec<ValidationDiagnostic>) {
    let raw = match read_capped_utf8(abs_path, MAX_CONFIG_BYTES) {
        Ok(text) => text,
        Err(msg) => {
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: rel_posix.to_owned(),
                field_path: None,
                rule: "yaml_syntax".to_owned(),
                expected: "Readable UTF-8 YAML 1.2 file".to_owned(),
                actual: truncate_actual(&msg),
                message: format!("Failed to read YAML file '{rel_posix}': {msg}"),
                fix_hint: format!(
                    "Ensure '{rel_posix}' is valid UTF-8 and smaller than {MAX_CONFIG_BYTES} bytes."
                ),
            });
            return;
        }
    };

    let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    if is_effectively_empty_yaml(cleaned) {
        return;
    }

    if let Err(err) =
        serde_saphyr::from_str_with_options::<serde_json::Value>(cleaned, config_yaml_options())
    {
        let err_str = err.to_string();
        diagnostics.push(ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Schema,
            file: rel_posix.to_owned(),
            field_path: None,
            rule: "yaml_syntax".to_owned(),
            expected: "Valid YAML 1.2 document".to_owned(),
            actual: truncate_actual(&err_str),
            message: format!("YAML syntax error in '{rel_posix}': {err_str}"),
            fix_hint: format!(
                "Fix the YAML syntax in '{rel_posix}' (check indentation, quotes, colons, and duplicate keys)."
            ),
        });
    }
}

fn check_markdown_frontmatter_file(
    abs_path: &Path,
    rel_posix: &str,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let raw = match read_capped_utf8(abs_path, MAX_MARKDOWN_SCAN_BYTES) {
        Ok(text) => text,
        Err(msg) => {
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: rel_posix.to_owned(),
                field_path: None,
                rule: "yaml_syntax".to_owned(),
                expected: "Readable UTF-8 Markdown file with YAML frontmatter".to_owned(),
                actual: truncate_actual(&msg),
                message: format!("Failed to read Markdown file '{rel_posix}': {msg}"),
                fix_hint: format!(
                    "Ensure '{rel_posix}' is valid UTF-8 and within the allowed size limit."
                ),
            });
            return;
        }
    };

    if let Err(err) = parse_frontmatter(&raw) {
        let err_str = err.to_string();
        diagnostics.push(ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Schema,
            file: rel_posix.to_owned(),
            field_path: None,
            rule: "yaml_syntax".to_owned(),
            expected: "Valid Markdown document with YAML 1.2 frontmatter".to_owned(),
            actual: truncate_actual(&err_str),
            message: format!("Frontmatter YAML error in '{rel_posix}': {err_str}"),
            fix_hint: format!(
                "Fix the YAML frontmatter between '---' delimiters in '{rel_posix}'."
            ),
        });
    }
}

fn read_capped_utf8(path: &Path, max_bytes: usize) -> Result<String, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let meta = file.metadata().map_err(|err| err.to_string())?;
    if !meta.is_file() {
        return Err("path is not a regular file".to_owned());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "file size ({} bytes) exceeds limit ({max_bytes} bytes)",
            meta.len()
        ));
    }
    let cap = usize::try_from(meta.len()).unwrap_or(0).min(max_bytes);
    let mut buf = Vec::with_capacity(cap);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| err.to_string())?;
    if buf.len() > max_bytes {
        return Err(format!("file size exceeds limit ({max_bytes} bytes)"));
    }
    String::from_utf8(buf).map_err(|err| format!("invalid UTF-8: {err}"))
}

fn is_effectively_empty_yaml(raw: &str) -> bool {
    raw.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    })
}

// =============================================================================
// Phase B: Blueprint, Referential, Asset, Navigation & Unused Field Checks
// =============================================================================

struct LintReferentialLookup<'a> {
    graph: &'a ContentGraph,
    asset_checker: &'a dyn AssetChecker,
    asset_info_cache: RwLock<HashMap<(String, String), Option<AssetInfo>>>,
}

impl<'a> LintReferentialLookup<'a> {
    fn new(graph: &'a ContentGraph, asset_checker: &'a dyn AssetChecker) -> Self {
        Self {
            graph,
            asset_checker,
            asset_info_cache: RwLock::new(HashMap::new()),
        }
    }
}

impl ReferentialLookup for LintReferentialLookup<'_> {
    fn entry_exists(&self, id_or_slug: &str, allowed_collections: &[String], site: &str) -> bool {
        self.graph
            .entry_exists(id_or_slug, allowed_collections, site)
    }

    fn term_exists(&self, slug_or_id: &str, allowed_taxonomies: &[String], site: &str) -> bool {
        self.graph
            .term_exists(slug_or_id, allowed_taxonomies, site)
    }

    fn asset_info(&self, disk: &str, path: &str) -> Option<AssetInfo> {
        let key = (disk.to_owned(), path.to_owned());
        if let Ok(guard) = self.asset_info_cache.read()
            && let Some(cached) = guard.get(&key)
        {
            return cached.clone();
        }
        let result = if !self.asset_checker.asset_exists(path) {
            None
        } else if let Some(info) = self.graph.asset_info(disk, path) {
            Some(info)
        } else {
            let clean = sanitize_asset_rel_path(path).unwrap_or_else(|| path.to_owned());
            let mime_type = infer_mime_from_extension(Path::new(&clean));
            Some(AssetInfo {
                path: clean,
                mime_type,
            })
        };
        if let Ok(mut guard) = self.asset_info_cache.write() {
            guard.insert(key, result.clone());
        }
        result
    }

    fn find_unique_conflict(
        &self,
        collection: &str,
        site: &str,
        field_handle: &str,
        value: &FieldValue,
        exclude_entry_id: Option<&str>,
    ) -> Option<String> {
        self.graph
            .find_unique_conflict(collection, site, field_handle, value, exclude_entry_id)
    }
}

fn validate_content_graph(
    graph: &ContentGraph,
    asset_checker: &dyn AssetChecker,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    // Include all `graph.validation_issues` except local-disk asset `reference_not_found`,
    // which is replaced below by authoritative `AssetChecker`-backed `missing_asset` diagnostics.
    for issue in &graph.validation_issues {
        if is_asset_reference_not_found(issue) {
            continue;
        }
        diagnostics.push(issue.clone());
    }

    let lookup = LintReferentialLookup::new(graph, asset_checker);

    // Track entries grouped by `(collection, blueprint_key)` for unused-field analysis.
    let mut entries_by_col_bp: BTreeMap<(String, String), Vec<&Arc<Entry>>> = BTreeMap::new();

    // 1. Validate every entry against its resolved Blueprint with strict warning detection.
    let mut entry_ids: Vec<&String> = graph.entries_by_id.keys().collect();
    entry_ids.sort();

    for id in &entry_ids {
        let entry = &graph.entries_by_id[*id];
        if let Some(bp) = graph.blueprint_for_entry(entry) {
            entries_by_col_bp
                .entry((entry.collection.clone(), bp.key()))
                .or_default()
                .push(entry);
        }
    }

    let entry_diag_batches = map_in_parallel(&entry_ids, |id| {
        let entry = &graph.entries_by_id[*id];
        let Some(bp) = graph.blueprint_for_entry(entry) else {
            return Vec::new();
        };

        let file = path_to_posix(&entry.source_path);
        let ctx = ValidationContext::new(&graph.fieldsets, &graph.blocks)
            .with_file(file)
            .with_site(&entry.site)
            .with_collection(&entry.collection)
            .with_entry_id(&entry.id)
            .with_referential(&lookup)
            .with_resolved_blueprints(graph.resolved_blueprints_map())
            .with_strict(true);

        let effective_data = build_effective_entry_data_for_lint(graph, entry, bp);
        validate_entry_data_stripping_undeclared_slug(graph, bp, &effective_data, &ctx)
            .into_iter()
            .map(normalize_asset_diagnostic)
            .collect::<Vec<_>>()
    });
    for batch in entry_diag_batches {
        diagnostics.extend(batch);
    }

    // 2. Validate every taxonomy term that has a matching Blueprint.
    let mut term_ids: Vec<&String> = graph.terms_by_id.keys().collect();
    term_ids.sort();
    for id in term_ids {
        let term = &graph.terms_by_id[id];
        let Some(bp) = graph.blueprint_for_term(term) else {
            continue;
        };
        let file = path_to_posix(&term.source_path);
        let ctx = ValidationContext::new(&graph.fieldsets, &graph.blocks)
            .with_file(file)
            .with_site(&term.site)
            .with_referential(&lookup)
            .with_resolved_blueprints(graph.resolved_blueprints_map())
            .with_strict(true);
        for diag in validate_data(bp, &term.data, &ctx) {
            diagnostics.push(normalize_asset_diagnostic(diag));
        }
    }

    // 3. Validate every global set that has a matching Blueprint.
    let mut global_keys: Vec<&(String, String)> = graph.globals.keys().collect();
    global_keys.sort();
    for key in global_keys {
        let global = &graph.globals[key];
        let Some(bp) = graph.blueprint_for_global(global) else {
            continue;
        };
        let file = path_to_posix(&global.source_path);
        let ctx = ValidationContext::new(&graph.fieldsets, &graph.blocks)
            .with_file(file)
            .with_site(&global.site)
            .with_referential(&lookup)
            .with_resolved_blueprints(graph.resolved_blueprints_map())
            .with_strict(true);
        let effective = graph.build_effective_global_data(global);
        for diag in validate_data(bp, &effective, &ctx) {
            diagnostics.push(normalize_asset_diagnostic(diag));
        }
    }

    // 4. Validate every NavNode `entry_id` reference across all navigation trees.
    let mut nav_keys: Vec<&(String, String)> = graph.navigations.keys().collect();
    nav_keys.sort();
    for key in nav_keys {
        let nav = &graph.navigations[key];
        let nav_file = path_to_posix(&nav.source_path);
        for (idx, node) in nav.tree.iter().enumerate() {
            let node_path = format!("tree[{idx}]");
            validate_nav_node(
                graph,
                &nav.handle,
                &nav_file,
                node,
                &node_path,
                0,
                diagnostics,
            );
        }
    }

    // 5. Unused Blueprint field warnings across non-empty collections.
    check_unused_blueprint_fields(graph, &entries_by_col_bp, diagnostics);
}

fn is_asset_reference_not_found(diag: &ValidationDiagnostic) -> bool {
    diag.category == DiagnosticCategory::Reference
        && diag.rule == "reference_not_found"
        && diag.expected.starts_with("Existing asset in [")
}

fn normalize_asset_diagnostic(mut diag: ValidationDiagnostic) -> ValidationDiagnostic {
    if is_asset_reference_not_found(&diag) {
        diag.rule = "missing_asset".to_owned();
        diag.fix_hint = format!(
            "Upload or place '{}' in the configured asset root, or update '{}' to an existing asset path.",
            diag.actual,
            diag.field_path.as_deref().unwrap_or("field")
        );
    }
    diag
}

fn validate_entry_data_stripping_undeclared_slug(
    graph: &ContentGraph,
    bp: &Blueprint,
    data: &IndexMap<String, FieldValue>,
    ctx: &ValidationContext<'_>,
) -> Vec<ValidationDiagnostic> {
    if data.contains_key("slug")
        && let Some(resolved) = graph.resolved_fields_for_blueprint(bp)
        && !resolved.iter().any(|rf| rf.field.handle == "slug")
    {
        let mut filtered = data.clone();
        filtered.shift_remove("slug");
        return validate_data(bp, &filtered, ctx);
    }
    validate_data(bp, data, ctx)
}

fn build_effective_entry_data_for_lint(
    graph: &ContentGraph,
    entry: &Entry,
    blueprint: &Blueprint,
) -> IndexMap<String, FieldValue> {
    if entry.origin_id.is_none() || entry_has_lineage_error(graph, entry) {
        return entry.data.clone();
    }

    let Some(resolved) = graph.resolved_fields_for_blueprint(blueprint) else {
        return entry.data.clone();
    };

    let mut merged = IndexMap::new();
    let mut declared = HashSet::with_capacity(resolved.len());

    for rf in resolved.iter() {
        declared.insert(rf.field.handle.as_str());
        if rf.field.handle == "slug" {
            if let Some(val) = entry.data.get("slug") {
                merged.insert("slug".to_owned(), val.clone());
            }
            continue;
        }
        if !rf.field.localizable {
            let val = graph.resolve_entry_field(entry, &rf.field.handle);
            if !matches!(val, FieldValue::Null) {
                merged.insert(rf.field.handle.clone(), val);
            }
        } else if let Some(local_val) = entry.data.get(&rf.field.handle) {
            merged.insert(rf.field.handle.clone(), local_val.clone());
        } else {
            let val = graph.resolve_entry_field(entry, &rf.field.handle);
            if !matches!(val, FieldValue::Null) {
                merged.insert(rf.field.handle.clone(), val);
            }
        }
    }

    for (key, val) in &entry.data {
        if !declared.contains(key.as_str()) {
            merged.insert(key.clone(), val.clone());
        }
    }

    merged
}

fn entry_has_lineage_error(graph: &ContentGraph, entry: &Entry) -> bool {
    let Some(mut cur_oid) = entry.origin_id.as_deref() else {
        return false;
    };
    let mut visited = HashSet::new();
    visited.insert(entry.id.as_str());

    for hop in 0..=MAX_LINEAGE_HOPS {
        if !visited.insert(cur_oid) || hop == MAX_LINEAGE_HOPS {
            return true;
        }
        let Some(origin) = graph.entries_by_id.get(cur_oid) else {
            return true;
        };
        if origin.collection != entry.collection {
            return true;
        }
        match origin.origin_id.as_deref() {
            Some(next) => cur_oid = next,
            None => return false,
        }
    }
    true
}

fn validate_nav_node(
    graph: &ContentGraph,
    nav_handle: &str,
    nav_file: &str,
    node: &NavNode,
    node_path: &str,
    depth: usize,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if depth > MAX_NAV_DEPTH {
        return;
    }

    if let Some(entry_id) = node.entry_id.as_deref() {
        let trimmed = entry_id.trim();
        if !trimmed.is_empty() && !graph.entries_by_id.contains_key(trimmed) {
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Reference,
                file: nav_file.to_owned(),
                field_path: Some(format!("{node_path}.entry_id")),
                rule: "broken_nav_reference".to_owned(),
                expected: "Existing entry ID in content graph".to_owned(),
                actual: truncate_actual(trimmed),
                message: format!(
                    "Navigation '{nav_handle}' item '{}' references missing entry_id '{trimmed}'.",
                    node.title
                ),
                fix_hint: format!(
                    "Update '{node_path}.entry_id' in '{nav_file}' to an existing entry ID or remove the stale navigation item."
                ),
            });
        }
    }

    for (idx, child) in node.children.iter().enumerate() {
        let child_path = format!("{node_path}.children[{idx}]");
        validate_nav_node(
            graph,
            nav_handle,
            nav_file,
            child,
            &child_path,
            depth + 1,
            diagnostics,
        );
    }
}

/// Emits a `Warning` (`rule: "unused_blueprint_field"`) for any unconditional top-level Blueprint
/// field that is never populated by any entry in a non-empty `(collection, blueprint)` group.
///
/// Clean fixtures where every declared Blueprint field is populated by at least one entry in the
/// collection emit zero warnings and pass `--strict`.
fn check_unused_blueprint_fields(
    graph: &ContentGraph,
    entries_by_col_bp: &BTreeMap<(String, String), Vec<&Arc<Entry>>>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    for ((collection, bp_key), entries) in entries_by_col_bp {
        if entries.is_empty() {
            continue;
        }
        let Some(bp) = graph.blueprints.get(bp_key) else {
            continue;
        };
        let Some(resolved) = graph.resolved_fields_for_blueprint(bp) else {
            continue;
        };

        let any_has_body = entries.iter().any(|e| {
            e.body_markdown
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty())
        });
        let bp_file = format!("blueprints/{bp_key}.yaml");

        for rf in resolved.iter() {
            let handle = rf.field.handle.as_str();
            // Envelope-backed `slug` is always populated; conditional `show_when` fields may
            // legitimately be unpopulated until an entry matches their condition.
            if handle == "slug" || rf.field.show_when.is_some() {
                continue;
            }
            if handle == "body" && any_has_body {
                continue;
            }

            let is_populated = entries.iter().any(|entry| {
                if let Some(val) = entry.data.get(handle)
                    && !matches!(val, FieldValue::Null)
                {
                    return true;
                }
                if entry.origin_id.is_some() {
                    let inherited = graph.resolve_entry_field(entry, handle);
                    return !matches!(inherited, FieldValue::Null);
                }
                false
            });

            if !is_populated {
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    category: DiagnosticCategory::Schema,
                    file: bp_file.clone(),
                    field_path: Some(join_field_path("fields", handle)),
                    rule: "unused_blueprint_field".to_owned(),
                    expected: format!(
                        "Blueprint field populated by at least one entry in collection '{collection}'"
                    ),
                    actual: format!("0 of {} entries populate '{handle}'", entries.len()),
                    message: format!(
                        "Blueprint '{bp_key}' field '{handle}' is never populated by any entry in collection '{collection}'."
                    ),
                    fix_hint: format!(
                        "Populate '{handle}' in at least one '{collection}' entry or remove the unused field from '{bp_file}'."
                    ),
                });
            }
        }
    }
}

// =============================================================================
// Phase C & D: Static Template Directive & Configured Template Checks
// =============================================================================

/// Extracts all missing `{% extends %}`, `{% include %}`, `{% import %}`, and `{% from %}`
/// partial targets referenced by a single template source string.
pub(crate) fn find_missing_partials_in_source(
    templates: &TemplateEngine,
    source: &str,
) -> Vec<String> {
    let sanitized = mask_comments_and_raw_blocks(source);
    let mut missing = Vec::new();
    let mut seen = HashSet::new();

    for directive in extract_template_directives(&sanitized) {
        match directive {
            TemplateDirective::Single { target, .. } => {
                if !templates.has_template(&target) && seen.insert(target.clone()) {
                    missing.push(target);
                }
            }
            TemplateDirective::AnyOf { targets, .. } => {
                if !targets.is_empty() && !targets.iter().any(|t| templates.has_template(t)) {
                    for target in targets {
                        if seen.insert(target.clone()) {
                            missing.push(target);
                        }
                    }
                }
            }
        }
    }

    missing
}

fn check_template_directives(
    templates: &TemplateEngine,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let root = templates.templates_root();
    if !root.is_dir() {
        return;
    }
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return;
    };

    let mut template_files = Vec::new();
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canonical_root.clone());
    walk_templates_for_lint(
        &canonical_root,
        &canonical_root,
        0,
        &mut visited_dirs,
        &mut template_files,
    );
    template_files.sort_by(|a, b| a.0.cmp(&b.0));

    for (rel_name, abs_path) in template_files {
        let Ok(source) = read_capped_utf8(&abs_path, MAX_TEMPLATE_SCAN_BYTES) else {
            continue;
        };
        let sanitized = mask_comments_and_raw_blocks(&source);
        let file = format!("templates/{rel_name}");

        for directive in extract_template_directives(&sanitized) {
            match directive {
                TemplateDirective::Single {
                    keyword,
                    target,
                    line,
                } => {
                    if !templates.has_template(&target) {
                        diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Template,
                            file: file.clone(),
                            field_path: Some(format!("line {line}")),
                            rule: "missing_template_partial".to_owned(),
                            expected: format!(
                                "Existing template partial referenced by {{% {keyword} %}}"
                            ),
                            actual: truncate_actual(&target),
                            message: format!(
                                "Template '{rel_name}' line {line} references missing template '{target}' via {{% {keyword} %}}."
                            ),
                            fix_hint: format!(
                                "Create 'templates/{target}' or fix the {{% {keyword} %}} path in '{file}'."
                            ),
                        });
                    }
                }
                TemplateDirective::AnyOf {
                    keyword,
                    targets,
                    line,
                } => {
                    if !targets.is_empty() && !targets.iter().any(|t| templates.has_template(t)) {
                        let joined = targets.join(", ");
                        diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Template,
                            file: file.clone(),
                            field_path: Some(format!("line {line}")),
                            rule: "missing_template_partial".to_owned(),
                            expected: format!(
                                "At least one existing template partial referenced by {{% {keyword} %}}"
                            ),
                            actual: truncate_actual(&joined),
                            message: format!(
                                "Template '{rel_name}' line {line} references missing templates [{joined}] via {{% {keyword} %}}."
                            ),
                            fix_hint: format!(
                                "Create one of [{joined}] under templates/, fix the paths in '{file}', or add 'ignore missing'."
                            ),
                        });
                    }
                }
            }
        }
    }
}

fn validate_configured_templates(
    graph: &ContentGraph,
    templates: &TemplateEngine,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let mut col_handles: Vec<&String> = graph.collections.keys().collect();
    col_handles.sort();

    for handle in col_handles {
        let col = &graph.collections[handle];
        if let Some(raw_tpl) = col.template.as_deref() {
            let tpl = raw_tpl.trim();
            if !tpl.is_empty() && !templates.has_template(tpl) {
                let file = format!("content/collections/{handle}/collection.yaml");
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Template,
                    file: file.clone(),
                    field_path: Some("template".to_owned()),
                    rule: "missing_template".to_owned(),
                    expected: "Existing template file inside templates/".to_owned(),
                    actual: truncate_actual(tpl),
                    message: format!(
                        "Collection '{handle}' specifies template '{tpl}' which does not exist in templates/."
                    ),
                    fix_hint: format!(
                        "Create 'templates/{tpl}' or update 'template' in '{file}'."
                    ),
                });
            }
        }
    }

    let mut tax_handles: Vec<&String> = graph.taxonomies.keys().collect();
    tax_handles.sort();

    for handle in tax_handles {
        let tax = &graph.taxonomies[handle];
        if let Some(raw_tpl) = tax.template.as_deref() {
            let tpl = raw_tpl.trim();
            if !tpl.is_empty() && !templates.has_template(tpl) {
                let file = format!("content/taxonomies/{handle}/taxonomy.yaml");
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Template,
                    file: file.clone(),
                    field_path: Some("template".to_owned()),
                    rule: "missing_template".to_owned(),
                    expected: "Existing template file inside templates/".to_owned(),
                    actual: truncate_actual(tpl),
                    message: format!(
                        "Taxonomy '{handle}' specifies template '{tpl}' which does not exist in templates/."
                    ),
                    fix_hint: format!(
                        "Create 'templates/{tpl}' or update 'template' in '{file}'."
                    ),
                });
            }
        }
    }

    let mut entry_ids: Vec<&String> = graph.entries_by_id.keys().collect();
    entry_ids.sort();

    for id in entry_ids {
        let entry = &graph.entries_by_id[id];
        if let Some(FieldValue::String(raw_tpl)) = entry.data.get("template") {
            let tpl = raw_tpl.trim();
            if !tpl.is_empty() && !templates.has_template(tpl) {
                let file = path_to_posix(&entry.source_path);
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Template,
                    file: file.clone(),
                    field_path: Some("data.template".to_owned()),
                    rule: "missing_template".to_owned(),
                    expected: "Existing template file inside templates/".to_owned(),
                    actual: truncate_actual(tpl),
                    message: format!(
                        "Entry '{}' specifies template '{tpl}' which does not exist in templates/.",
                        entry.id
                    ),
                    fix_hint: format!(
                        "Create 'templates/{tpl}' or update 'template' in '{file}'."
                    ),
                });
            }
        }
    }

    validate_forms_and_template_refs(graph, templates, diagnostics);
}

fn validate_forms_and_template_refs(
    graph: &ContentGraph,
    templates: &TemplateEngine,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let mut form_handles: Vec<&String> = graph.forms.keys().collect();
    form_handles.sort();

    for handle in form_handles {
        let form = &graph.forms[handle];
        let file = format!("content/forms/{handle}.yaml");

        if !graph.blueprints.contains_key(&form.blueprint) {
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: file.clone(),
                field_path: Some("blueprint".to_owned()),
                rule: "missing_form_blueprint".to_owned(),
                expected: "Existing form blueprint under blueprints/forms/".to_owned(),
                actual: truncate_actual(&form.blueprint),
                message: format!(
                    "Form '{handle}' references blueprint '{}' which does not exist.",
                    form.blueprint
                ),
                fix_hint: format!(
                    "Create 'blueprints/{}.yaml' or update 'blueprint' in '{file}'.",
                    form.blueprint
                ),
            });
        }

        if let Some(raw_tpl) = form.automagic.template.as_deref() {
            let tpl = raw_tpl.trim();
            if !tpl.is_empty() && !templates.has_template(tpl) {
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Template,
                    file: file.clone(),
                    field_path: Some("automagic.template".to_owned()),
                    rule: "missing_template".to_owned(),
                    expected: "Existing template file inside templates/".to_owned(),
                    actual: truncate_actual(tpl),
                    message: format!(
                        "Form '{handle}' specifies automagic template '{tpl}' which does not exist in templates/."
                    ),
                    fix_hint: format!(
                        "Create 'templates/{tpl}' or clear 'automagic.template' in '{file}'."
                    ),
                });
            }
        }

        for (idx, email_rule) in form.connect.emails.iter().enumerate() {
            if let Some(raw_tpl) = email_rule.template.as_deref() {
                let tpl = raw_tpl.trim();
                if !tpl.is_empty() && !templates.has_template(tpl) {
                    diagnostics.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Template,
                        file: file.clone(),
                        field_path: Some(format!("connect.emails.{idx}.template")),
                        rule: "missing_template".to_owned(),
                        expected: "Existing email template inside templates/".to_owned(),
                        actual: truncate_actual(tpl),
                        message: format!(
                            "Form '{handle}' email rule '{}' specifies template '{tpl}' which does not exist in templates/.",
                            email_rule.id
                        ),
                        fix_hint: format!(
                            "Create 'templates/{tpl}' or switch body_mode in '{file}'."
                        ),
                    });
                }
            }
        }
    }

    // Scan templates/ inside MiniJinja tags (`{{ ... }}`, `{% ... %}`) for static form helper calls
    // (`form`, `form_open`, `form_fields`, `form_honeypot`, `form_errors`, `form_old`, `form_close`),
    // skipping `{# ... #}` comments, `{% raw %}...{% endraw %}`, plain HTML/JS, and method calls
    // like `obj.form(...)`.
    let templates_root = templates.templates_root();
    if !templates_root.is_dir() {
        return;
    }
    let Ok(canonical_root) = std::fs::canonicalize(templates_root) else {
        return;
    };
    let mut tpl_files = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(canonical_root.clone());
    walk_templates_for_lint(&canonical_root, &canonical_root, 0, &mut visited, &mut tpl_files);
    tpl_files.sort_by(|a, b| a.0.cmp(&b.0));

    static FORM_HELPER_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?:^|[^A-Za-z0-9_.])(?:form|form_open|form_fields|form_honeypot|form_errors|form_old|form_close)\s*\(\s*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#,
        )
        .expect("static form helper regex is valid")
    });
    let re = &*FORM_HELPER_REGEX;

    for (rel_name, abs_path) in tpl_files {
        let Ok(raw) = read_capped_utf8(&abs_path, MAX_TEMPLATE_SCAN_BYTES) else {
            continue;
        };
        let sanitized = mask_comments_and_raw_blocks(&raw);
        let bytes = sanitized.as_bytes();
        let mut cursor = 0usize;
        while cursor + 1 < bytes.len() {
            let close_pair = if bytes[cursor] == b'{' && bytes[cursor + 1] == b'{' {
                (b'}', b'}')
            } else if bytes[cursor] == b'{' && bytes[cursor + 1] == b'%' {
                (b'%', b'}')
            } else {
                cursor += 1;
                continue;
            };
            let body_start = cursor + 2;
            let mut end = body_start;
            let mut in_quote: Option<u8> = None;
            let mut escaped = false;
            while end + 1 < bytes.len() {
                let b = bytes[end];
                if let Some(q) = in_quote {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == q {
                        in_quote = None;
                    }
                    end += 1;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    in_quote = Some(b);
                    end += 1;
                    continue;
                }
                if b == close_pair.0 && bytes[end + 1] == close_pair.1 {
                    break;
                }
                end += 1;
            }
            if end + 1 >= bytes.len() {
                break;
            }
            let tag_body = &sanitized[body_start..end];
            for caps in re.captures_iter(tag_body) {
                if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
                    let handle = m.as_str();
                    if !graph.forms.contains_key(handle) {
                        let abs_offset = body_start + m.start();
                        let line_num = sanitized[..abs_offset]
                            .bytes()
                            .filter(|&b| b == b'\n')
                            .count()
                            + 1;
                        let file = format!("templates/{rel_name}");
                        diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Template,
                            file: file.clone(),
                            field_path: Some(format!("line {line_num}")),
                            rule: "missing_form".to_owned(),
                            expected: "Existing form handle defined under content/forms/".to_owned(),
                            actual: truncate_actual(handle),
                            message: format!(
                                "Template '{rel_name}' line {line_num} references unknown form '{handle}'."
                            ),
                            fix_hint: format!(
                                "Create 'content/forms/{handle}.yaml' or update the form helper handle in '{file}'."
                            ),
                        });
                    }
                }
            }
            cursor = end + 2;
        }
    }
}

fn walk_templates_for_lint(
    canonical_root: &Path,
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) {
    if depth >= MAX_WALK_DEPTH {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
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

        let Ok(safe) = SafePath::resolve(canonical_root, &rel_posix) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(safe.as_path()) else {
            continue;
        };

        if meta.is_dir() {
            let canon_dir = safe.as_path().to_path_buf();
            if visited_dirs.insert(canon_dir.clone()) {
                walk_templates_for_lint(canonical_root, &canon_dir, depth + 1, visited_dirs, out);
            }
        } else if meta.is_file() && is_allowed_template_file(&rel_posix) {
            out.push((rel_posix, safe.as_path().to_path_buf()));
        }
    }
}

fn is_allowed_template_file(rel_posix: &str) -> bool {
    if validate_template_name(rel_posix).is_err() {
        return false;
    }
    let ext = rel_posix
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    ALLOWED_TEMPLATE_EXTENSIONS.contains(&ext.as_str())
}

#[derive(Debug, PartialEq, Eq)]
enum TemplateDirective {
    Single {
        keyword: &'static str,
        target: String,
        line: usize,
    },
    AnyOf {
        keyword: &'static str,
        targets: Vec<String>,
        line: usize,
    },
}

/// Replaces `{# ... #}` comments and `{% raw %}...{% endraw %}` spans with ASCII spaces while
/// preserving `\n` bytes so all 1-based line numbers remain exact.
fn mask_comments_and_raw_blocks(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0usize;

    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'#' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'#' && bytes[i + 1] == b'}') {
                i += 1;
            }
            let end = if i + 1 < bytes.len() {
                i += 2;
                i
            } else {
                bytes.len()
            };
            mask_non_newlines(&mut out[start..end]);
            continue;
        }

        if bytes[i] == b'{' && bytes[i + 1] == b'%' {
            let tag_start = i;
            if let Some(tag_end) = find_tag_close(bytes, i + 2) {
                let inner = &src[tag_start + 2..tag_end - 2];
                let trimmed = inner
                    .trim_start_matches(['-', '+'])
                    .trim_end_matches(['-', '+'])
                    .trim();
                if trimmed == "raw" {
                    let mut scan = tag_end;
                    let mut endraw_end = bytes.len();
                    while scan + 1 < bytes.len() {
                        if bytes[scan] == b'{'
                            && bytes[scan + 1] == b'%'
                            && let Some(close) = find_tag_close(bytes, scan + 2)
                        {
                            let inner_end = &src[scan + 2..close - 2];
                            let trimmed_end = inner_end
                                .trim_start_matches(['-', '+'])
                                .trim_end_matches(['-', '+'])
                                .trim();
                            if trimmed_end == "endraw" {
                                endraw_end = close;
                                break;
                            }
                            scan = close;
                            continue;
                        }
                        scan += 1;
                    }
                    mask_non_newlines(&mut out[tag_start..endraw_end]);
                    i = endraw_end;
                    continue;
                }
                i = tag_end;
                continue;
            }
        }

        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| src.to_owned())
}

fn mask_non_newlines(slice: &mut [u8]) {
    for b in slice {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn find_tag_close(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'%' && bytes[i + 1] == b'}' {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

fn extract_template_directives(src: &str) -> Vec<TemplateDirective> {
    let bytes = src.as_bytes();
    let mut directives = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;

    while i + 1 < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }

        if bytes[i] == b'{' && bytes[i + 1] == b'%' {
            let tag_line = line;
            if let Some(tag_end) = find_tag_close(bytes, i + 2) {
                let raw_tag = &src[i + 2..tag_end - 2];
                let inner = raw_tag
                    .trim_start_matches(['-', '+'])
                    .trim_end_matches(['-', '+'])
                    .trim();

                if let Some(parsed) = parse_directive_tag(inner, tag_line) {
                    directives.push(parsed);
                }

                line += bytes[i..tag_end].iter().filter(|&&b| b == b'\n').count();
                i = tag_end;
                continue;
            }
        }

        i += 1;
    }

    directives
}

fn parse_directive_tag(inner: &str, line: usize) -> Option<TemplateDirective> {
    let (keyword, rest) = split_leading_keyword(inner)?;
    match keyword {
        "extends" => {
            let (target, _) = parse_string_literal(rest.trim_start())?;
            Some(TemplateDirective::Single {
                keyword: "extends",
                target,
                line,
            })
        }
        "include" => {
            let trimmed = rest.trim_start();
            if trimmed.starts_with('[') || trimmed.starts_with('(') {
                let close_ch = if trimmed.starts_with('[') { ']' } else { ')' };
                let (targets, trailing) = parse_string_literal_list(trimmed, close_ch)?;
                if has_ignore_missing(trailing) {
                    return None;
                }
                Some(TemplateDirective::AnyOf {
                    keyword: "include",
                    targets,
                    line,
                })
            } else {
                let (target, trailing) = parse_string_literal(trimmed)?;
                if has_ignore_missing(trailing) {
                    return None;
                }
                Some(TemplateDirective::Single {
                    keyword: "include",
                    target,
                    line,
                })
            }
        }
        "import" => {
            let (target, _) = parse_string_literal(rest.trim_start())?;
            Some(TemplateDirective::Single {
                keyword: "import",
                target,
                line,
            })
        }
        "from" => {
            let (target, _) = parse_string_literal(rest.trim_start())?;
            Some(TemplateDirective::Single {
                keyword: "from",
                target,
                line,
            })
        }
        _ => None,
    }
}

fn split_leading_keyword(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    let end = trimmed
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(trimmed.len());
    if end == 0 {
        return None;
    }
    let kw = &trimmed[..end];
    let rest = &trimmed[end..];
    // Require whitespace after keyword (e.g. avoid matching `imported` or `includes`).
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some((kw, rest))
}

fn parse_string_literal(input: &str) -> Option<(String, &str)> {
    let mut chars = input.char_indices();
    let (_, quote) = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }

    let mut value = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            value.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            let rest = &input[idx + ch.len_utf8()..];
            return Some((value, rest));
        }
        value.push(ch);
    }
    None
}

fn parse_string_literal_list(input: &str, close_ch: char) -> Option<(Vec<String>, &str)> {
    let mut rest = &input[1..];
    let mut targets = Vec::new();

    loop {
        rest = rest.trim_start();
        if let Some(after_close) = rest.strip_prefix(close_ch) {
            return Some((targets, after_close));
        }
        let (lit, after_lit) = parse_string_literal(rest)?;
        targets.push(lit);
        rest = after_lit.trim_start();
        if let Some(after_comma) = rest.strip_prefix(',') {
            rest = after_comma;
        } else {
            let after_close = rest.strip_prefix(close_ch)?;
            return Some((targets, after_close));
        }
    }
}

fn has_ignore_missing(trailing: &str) -> bool {
    let tokens: Vec<&str> = trailing.split_whitespace().collect();
    tokens
        .windows(2)
        .any(|pair| pair[0] == "ignore" && pair[1] == "missing")
}

// =============================================================================
// Shared Path & MIME Helpers
// =============================================================================

pub(crate) fn path_to_posix(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

fn infer_mime_from_extension(path: &Path) -> Option<String> {
    stoke_core::media::infer_mime_from_extension(path).map(str::to_owned)
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use std::fs;

    use stoke_core::config::StokeConfig;
    use tempfile::TempDir;

    use super::*;

    struct MockAssetChecker {
        existing: HashSet<String>,
    }

    impl MockAssetChecker {
        fn new(paths: &[&str]) -> Self {
            Self {
                existing: paths.iter().map(|p| (*p).to_owned()).collect(),
            }
        }
    }

    impl AssetChecker for MockAssetChecker {
        fn asset_exists(&self, rel_path: &str) -> bool {
            sanitize_asset_rel_path(rel_path).is_some_and(|clean| self.existing.contains(&clean))
        }
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    fn build_clean_fixture() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke Test
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
"#,
        );

        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: hero_image
        display: Hero Image
        type: asset
      - handle: related
        display: Related Articles
        type: entries
        config:
          collections: [articles]
"#,
        );

        write_file(
            root,
            "content/collections/articles/collection.yaml",
            r#"
title: Articles
route: /articles/{slug}
template: articles/show.html
default_blueprint: collections/articles/article
"#,
        );

        write_file(
            root,
            "storage/app/public/assets/hero.jpg",
            "fake-jpeg-bytes",
        );

        write_file(
            root,
            "content/collections/articles/hello.md",
            r#"---
id: art_hello
blueprint: collections/articles/article
slug: hello
status: published
title: Hello Stoke
hero_image: hero.jpg
related:
  - art_hello
---

Hello body content.
"#,
        );

        write_file(
            root,
            "content/trees/navigations/main.yaml",
            r#"
title: Main Nav
tree:
  - title: Hello
    entry_id: art_hello
"#,
        );

        write_file(
            root,
            "templates/layouts/base.html",
            "<!doctype html><html><body>{% include \"partials/nav.html\" %}{% block content %}{% endblock %}</body></html>",
        );
        write_file(
            root,
            "templates/partials/nav.html",
            "<nav><a href=\"/articles/hello\">Hello</a></nav>",
        );
        write_file(
            root,
            "templates/articles/show.html",
            "{% extends \"layouts/base.html\" %}{% block content %}<h1>{{ title }}</h1>{% endblock %}",
        );

        dir
    }

    #[tokio::test]
    async fn clean_workspace_passes_standard_and_strict_validation() {
        let dir = build_clean_fixture();
        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = ProjectValidator::validate_all(&store, &templates, None);
        assert!(report.valid, "expected clean report, got: {report:#?}");
        assert_eq!(report.error_count, 0);
        assert_eq!(report.warning_count, 0);

        let strict_report = ProjectValidator::validate_all_with_options(&store, &templates, None, true);
        assert!(strict_report.valid, "expected clean strict report, got: {strict_report:#?}");
        assert_eq!(strict_report.error_count, 0);
        assert_eq!(strict_report.warning_count, 0);
    }

    #[tokio::test]
    async fn catches_malformed_yaml_on_disk() {
        let dir = build_clean_fixture();
        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        // Write a malformed YAML file and malformed Markdown frontmatter after store load.
        write_file(
            dir.path(),
            "blueprints/broken.yaml",
            "title: [unclosed\n  bad: indent:\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/unclosed.md",
            "---\ntitle: Missing closing fence\n",
        );

        let report = ProjectValidator::validate_all(&store, &templates, None);
        assert!(!report.valid);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "yaml_syntax" && d.file == "blueprints/broken.yaml"),
            "expected yaml_syntax for blueprints/broken.yaml: {:#?}",
            report.diagnostics
        );
        assert!(
            report.diagnostics.iter().any(|d| d.rule == "yaml_syntax"
                && d.file == "content/collections/articles/unclosed.md"),
            "expected yaml_syntax for unclosed.md: {:#?}",
            report.diagnostics
        );
    }

    #[tokio::test]
    async fn catches_missing_assets_broken_relations_and_broken_nav_refs() {
        let dir = build_clean_fixture();
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            r#"---
id: art_hello
blueprint: collections/articles/article
slug: hello
status: published
title: Hello Stoke
hero_image: missing.jpg
related:
  - nonexistent_entry
---

Body.
"#,
        );
        write_file(
            dir.path(),
            "content/trees/navigations/main.yaml",
            r#"
title: Main Nav
tree:
  - title: Missing Entry
    entry_id: art_missing
"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = ProjectValidator::validate_all(&store, &templates, None);
        assert!(!report.valid);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "missing_asset"
                    && d.category == DiagnosticCategory::Reference
                    && d.field_path.as_deref() == Some("data.hero_image")),
            "expected missing_asset: {:#?}",
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "reference_not_found"
                    && d.category == DiagnosticCategory::Reference
                    && d.field_path.as_deref() == Some("data.related[0]")),
            "expected reference_not_found: {:#?}",
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "broken_nav_reference"
                    && d.category == DiagnosticCategory::Reference
                    && d.field_path.as_deref() == Some("tree[0].entry_id")),
            "expected broken_nav_reference: {:#?}",
            report.diagnostics
        );

        // Custom AssetChecker can override asset existence cleanly (e.g. remote S3 disk).
        let mock_media = MockAssetChecker::new(&["missing.jpg"]);
        let mock_report = ProjectValidator::validate_all(&store, &templates, Some(&mock_media));
        assert!(
            !mock_report
                .diagnostics
                .iter()
                .any(|d| d.rule == "missing_asset"),
            "custom AssetChecker should satisfy hero_image: {:#?}",
            mock_report.diagnostics
        );
    }

    #[tokio::test]
    async fn catches_template_syntax_missing_partials_and_missing_configured_templates() {
        let dir = build_clean_fixture();
        write_file(
            dir.path(),
            "templates/broken_syntax.html",
            "{% if unclosed %}hello",
        );
        write_file(
            dir.path(),
            "templates/articles/show.html",
            concat!(
                "{% extends \"layouts/missing_base.html\" %}\n",
                "{% include \"partials/missing.html\" %}\n",
                "{% include \"partials/optional.html\" ignore missing %}\n",
                "{% include [\"partials/a.html\", \"partials/b.html\"] %}\n",
                "{% import \"macros/missing.html\" as m %}\n",
                "{% from \"macros/also_missing.html\" import btn %}\n",
                "{# {% include \"partials/commented_out.html\" %} #}\n",
                "{% raw %}{% include \"partials/raw_example.html\" %}{% endraw %}\n",
            ),
        );
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            r#"
title: Articles
route: /articles/{slug}
template: articles/does_not_exist.html
default_blueprint: collections/articles/article
"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = ProjectValidator::validate_all(&store, &templates, None);
        assert!(!report.valid);

        // Syntax error detected by compile_check_all.
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "template_syntax" && d.file == "templates/broken_syntax.html"),
            "expected template_syntax: {:#?}",
            report.diagnostics
        );

        // Missing partials detected for extends, include, include-array, import, from.
        let missing_partials: Vec<&str> = report
            .diagnostics
            .iter()
            .filter(|d| d.rule == "missing_template_partial")
            .map(|d| d.actual.as_str())
            .collect();
        assert!(missing_partials.contains(&"layouts/missing_base.html"));
        assert!(missing_partials.contains(&"partials/missing.html"));
        assert!(missing_partials.contains(&"partials/a.html, partials/b.html"));
        assert!(missing_partials.contains(&"macros/missing.html"));
        assert!(missing_partials.contains(&"macros/also_missing.html"));

        // `ignore missing`, comments, and raw blocks must NOT be flagged.
        assert!(!missing_partials.contains(&"partials/optional.html"));
        assert!(!missing_partials.contains(&"partials/commented_out.html"));
        assert!(!missing_partials.contains(&"partials/raw_example.html"));

        // Collection configured template check.
        assert!(
            report.diagnostics.iter().any(|d| d.rule == "missing_template"
                && d.file == "content/collections/articles/collection.yaml"),
            "expected missing_template for collection: {:#?}",
            report.diagnostics
        );
    }

    #[tokio::test]
    async fn catches_entry_template_override_missing_term_and_hidden_field_warning() {
        let dir = build_clean_fixture();
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: template
        display: Template Override
        type: text
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies: [tags]
      - handle: show_promo
        display: Show Promo
        type: toggle
      - handle: promo_code
        display: Promo Code
        type: text
        show_when:
          truthy:
            field: show_promo
"#,
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            r#"---
id: art_hello
blueprint: collections/articles/article
slug: hello
status: published
title: Hello Stoke
template: articles/nonexistent_override.html
tags:
  - missing-tag
show_promo: false
promo_code: HIDDEN50
---

Body.
"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = ProjectValidator::validate_all(&store, &templates, None);
        assert!(!report.valid);
        assert!(
            report.diagnostics.iter().any(|d| d.rule == "missing_template"
                && d.field_path.as_deref() == Some("data.template")),
            "expected missing_template for entry override: {:#?}",
            report.diagnostics
        );
        assert!(
            report.diagnostics.iter().any(|d| d.rule == "reference_not_found"
                && d.field_path.as_deref() == Some("data.tags[0]")),
            "expected reference_not_found for missing term: {:#?}",
            report.diagnostics
        );
        assert!(
            report.diagnostics.iter().any(|d| d.rule == "hidden_field_has_value"
                && d.severity == DiagnosticSeverity::Warning
                && d.field_path.as_deref() == Some("data.promo_code")),
            "expected hidden_field_has_value warning: {:#?}",
            report.diagnostics
        );
    }

    #[tokio::test]
    async fn unused_blueprint_field_emits_warning_and_fails_only_in_strict_mode() {
        let dir = build_clean_fixture();
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: hero_image
        display: Hero Image
        type: asset
      - handle: related
        display: Related Articles
        type: entries
        config:
          collections: [articles]
      - handle: unused_legacy_field
        display: Unused Legacy Field
        type: text
"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let standard = ProjectValidator::validate_all_with_options(&store, &templates, None, false);
        assert!(standard.valid, "warnings should not fail non-strict mode");
        assert_eq!(standard.error_count, 0);
        assert_eq!(standard.warning_count, 1);
        assert_eq!(standard.diagnostics[0].rule, "unused_blueprint_field");
        assert_eq!(
            standard.diagnostics[0].severity,
            DiagnosticSeverity::Warning
        );

        let strict = ProjectValidator::validate_all_with_options(&store, &templates, None, true);
        assert!(!strict.valid, "warnings must fail strict mode");
        assert_eq!(strict.error_count, 0);
        assert_eq!(strict.warning_count, 1);
    }

    #[test]
    fn filesystem_asset_checker_rejects_traversal_and_escaping_symlinks() {
        let dir = TempDir::new().expect("temp dir");
        let assets = dir.path().join("assets");
        fs::create_dir_all(&assets).expect("create assets");
        fs::write(assets.join("ok.png"), b"png").expect("write ok.png");
        fs::write(dir.path().join("secret.txt"), b"secret").expect("write secret");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.path().join("secret.txt"), assets.join("escape.txt"))
                .expect("create escaping symlink");
        }

        let checker = FilesystemAssetChecker::new(&assets);
        assert!(checker.asset_exists("ok.png"));
        assert!(checker.asset_exists("/ok.png"));
        assert!(!checker.asset_exists("missing.png"));
        assert!(!checker.asset_exists("../secret.txt"));
        assert!(!checker.asset_exists("sub/../../secret.txt"));
        assert!(!checker.asset_exists("//ok.png"));
        assert!(!checker.asset_exists(""));
        #[cfg(unix)]
        assert!(!checker.asset_exists("escape.txt"));
    }

    #[tokio::test]
    async fn empty_workspace_is_valid() {
        let dir = TempDir::new().expect("temp dir");
        let store = ContentStore::open(dir.path(), StokeConfig::default())
            .await
            .expect("open empty store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = ProjectValidator::validate_all_with_options(&store, &templates, None, true);
        assert!(report.valid);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.warning_count, 0);
    }

    #[tokio::test]
    async fn validates_explicit_taxonomy_template_existence() {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\ntemplate: tags/custom.html\n",
        );
        write_file(
            root,
            "content/taxonomies/topics/taxonomy.yaml",
            "title: Topics\nroute: /topics/{slug}\n",
        );

        let store = ContentStore::open(root, StokeConfig::default())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(root.join("templates")).expect("templates");

        let report = ProjectValidator::validate_all_with_options(&store, &templates, None, true);
        assert!(!report.valid);
        assert!(
            report.diagnostics.iter().any(|d| {
                d.rule == "missing_template"
                    && d.file == "content/taxonomies/tags/taxonomy.yaml"
                    && d.actual == "tags/custom.html"
            }),
            "expected missing_template error for explicit taxonomy.template: {:#?}",
            report.diagnostics
        );
        assert!(
            !report
                .diagnostics
                .iter()
                .any(|d| d.file == "content/taxonomies/topics/taxonomy.yaml"),
            "taxonomy without explicit template should remain optional: {:#?}",
            report.diagnostics
        );
    }
}
