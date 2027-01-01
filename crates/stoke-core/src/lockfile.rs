//! Workspace version and addon lockfile (`stoke.lock`).
//!
//! Tracks the site's pinned Stoke CMS version (and optional version constraint) alongside a
//! forward-compatible `addons` map so every clone, CI runner, and deployment shares a single
//! Git-tracked source of truth for the workspace's Stoke and addon versions.
//!
//! ## Design Invariants
//! - **Strict YAML 1.2:** Parsed via `serde-saphyr` with duplicate-key rejection, merge-key
//!   rejection, zero anchors/aliases, and a strict 2 MiB size ceiling.
//! - **Deterministic round-trips:** Fixed field ordering, sorted `BTreeMap` keys, LF line endings,
//!   and zero volatile timestamps guarantee zero-byte Git diffs when nothing changed.
//! - **Forward compatibility:** Unknown fields inside `stoke`, each addon entry, addon `source`,
//!   addon `frontend`, and the top-level document are preserved verbatim in `extra` maps for
//!   compatible `lockfile_version: 1` files. Files declaring a newer `lockfile_version` fail
//!   closed with an actionable upgrade error (`stoke upgrade --binary-only`).
//! - **Safe workspace I/O:** Reads and writes route exclusively through [`SafePath`], reject
//!   symlinks along the path, enforce byte limits before reading into memory, and write atomically
//!   via temp-file + `fsync` + `rename`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::codec::frontmatter_serializer_options;
use crate::fs::{AtomicWriteError, SafePath, SafePathError, atomic_write_string};
use crate::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic, truncate_actual,
};

/// Canonical lockfile filename at the root of a Stoke workspace.
pub const LOCKFILE_FILENAME: &str = "stoke.lock";

/// Current lockfile schema format version supported by this Stoke release.
pub const CURRENT_LOCKFILE_VERSION: u32 = 1;

/// Maximum permitted raw `stoke.lock` byte size (2 MiB).
pub const MAX_LOCKFILE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum permitted UTF-8 byte length for an addon handle/package key.
const MAX_ADDON_HANDLE_LEN: usize = 128;

/// Maximum permitted UTF-8 byte length for a `source.type` identifier.
const MAX_SOURCE_KIND_LEN: usize = 32;

/// Deterministic header comment emitted at the top of every serialized `stoke.lock`.
pub const LOCKFILE_HEADER: &str = "\
# Managed by Stoke CMS. Commit this file to Git so every environment tracks\n\
# the site's Stoke version and installed addons.\n";

/// Returns locked `serde-saphyr` YAML 1.2 parsing options for `stoke.lock`.
#[must_use]
pub fn lockfile_yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_LOCKFILE_BYTES),
            max_documents: 1,
            max_depth: 24,
            flow_nesting_limit: 16,
            max_events: 50_000,
            max_nodes: 25_000,
            max_total_scalar_bytes: MAX_LOCKFILE_BYTES,
            max_anchors: 0,
            max_aliases: 0,
            max_recorded_anchor_events: 0,
            max_recorded_anchor_bytes: 0,
            max_merge_keys: 0,
            max_inclusion_depth: 0,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 0,
            max_replay_stack_depth: 0,
            max_alias_expansions_per_anchor: 0,
        },
    }
}

/// Errors returned while loading, parsing, validating, or writing `stoke.lock`.
#[derive(Debug, Error)]
pub enum LockfileError {
    /// Path escaped the workspace sandbox.
    #[error("unsafe lockfile path: {0}")]
    SafePath(#[from] SafePathError),

    /// Refused to read or overwrite a symlinked `stoke.lock`.
    #[error("refusing to read or write symlinked lockfile at '{path}'")]
    SymlinkRejected {
        /// Offending lockfile path.
        path: PathBuf,
    },

    /// General filesystem I/O error.
    #[error("failed to access lockfile '{path}': {source}")]
    Io {
        /// Offending path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// Atomic file write error.
    #[error("failed to write stoke.lock: {0}")]
    AtomicWrite(#[from] AtomicWriteError),

    /// Raw `stoke.lock` exceeded [`MAX_LOCKFILE_BYTES`].
    #[error("stoke.lock size ({size} bytes) exceeds maximum allowed ({max_bytes} bytes)")]
    FileTooLarge {
        /// Observed size in bytes.
        size: usize,
        /// Configured ceiling in bytes.
        max_bytes: usize,
    },

    /// YAML 1.2 syntax or DoS-budget error.
    #[error("failed to parse stoke.lock as YAML 1.2: {0}")]
    YamlParse(#[from] serde_saphyr::Error),

    /// YAML serialization error.
    #[error("failed to serialize stoke.lock: {0}")]
    YamlSerialize(#[from] serde_saphyr::SerializeError),

    /// Root YAML document was not a mapping.
    #[error("stoke.lock root must be a YAML mapping")]
    NonMappingRoot,

    /// Deserializing parsed YAML into [`StokeLockfile`] failed.
    #[error("invalid stoke.lock structure: {0}")]
    Deserialize(#[from] serde_json::Error),

    /// `lockfile_version` is newer than [`CURRENT_LOCKFILE_VERSION`] (or zero).
    #[error(
        "stoke.lock uses lockfile_version {found}, which is not supported by Stoke v{} (max supported: {supported}). Run `stoke upgrade --binary-only` to update Stoke.",
        crate::VERSION
    )]
    UnsupportedLockfileVersion {
        /// Version declared inside `stoke.lock`.
        found: u64,
        /// Highest lockfile version understood by this binary.
        supported: u32,
    },

    /// A semantic version field (e.g. `stoke.version` or `addons.<name>.version`) is invalid.
    #[error("invalid semantic version for '{field}': '{value}'")]
    InvalidVersion {
        /// Dotted field path in `stoke.lock`.
        field: String,
        /// Raw invalid value.
        value: String,
    },

    /// A semantic version requirement field (e.g. `stoke.constraint` or `addons.<name>.stoke`) is invalid.
    #[error("invalid semantic version constraint for '{field}': '{value}'")]
    InvalidVersionReq {
        /// Dotted field path in `stoke.lock`.
        field: String,
        /// Raw invalid value.
        value: String,
    },

    /// An addon key under `addons:` failed handle/package grammar validation.
    #[error(
        "invalid addon identifier '{handle}' in stoke.lock (expected lowercase slug, vendor/name, or @scope/name)"
    )]
    InvalidAddonHandle {
        /// Offending addon map key.
        handle: String,
    },

    /// An addon's `source` block failed validation.
    #[error("invalid source for addon '{addon}' in stoke.lock: {reason}")]
    InvalidAddonSource {
        /// Addon identifier.
        addon: String,
        /// Human-readable reason.
        reason: String,
    },

    /// A workspace-relative file recorded in `addons.<name>.files` is unsafe.
    #[error(
        "invalid managed file path '{path}' for addon '{addon}' in stoke.lock (must be a safe relative POSIX path)"
    )]
    InvalidAddonFilePath {
        /// Addon identifier.
        addon: String,
        /// Offending path string.
        path: String,
    },
}

/// Top-level `stoke.lock` workspace manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StokeLockfile {
    /// Format version for forward-compatible evolution (currently `1`).
    pub lockfile_version: u32,
    /// Pinned Stoke CMS version metadata for this site workspace.
    pub stoke: LockedStoke,
    /// Installed addons keyed alphabetically by canonical addon identifier
    /// (e.g. `reachweb/stoke-filters`, `@reachweb/easy-forms`, or `stoke-filters`).
    #[serde(default)]
    pub addons: BTreeMap<String, LockedAddon>,
    /// Forward-compatible top-level extension fields preserved across round-trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Locked Stoke runtime version information inside `stoke.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedStoke {
    /// Exact semantic version of Stoke this site workspace was initialized or last upgraded with.
    pub version: String,
    /// Optional semver requirement expressing the site's intended Stoke compatibility range
    /// (for example `"^0.4"` or `">=0.4.3, <1.0.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint: Option<String>,
    /// Forward-compatible fields preserved across round-trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Locked metadata for a single installed Stoke addon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedAddon {
    /// Exact resolved semantic version of the addon.
    pub version: String,
    /// Optional requested semver constraint (e.g. `"^1.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint: Option<String>,
    /// Optional Stoke CMS version requirement declared by the addon (e.g. `">=0.5.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stoke: Option<String>,
    /// Origin transport descriptor (`registry`, `git`, `npm`, `path`, `tarball`, or future kinds).
    pub source: LockedAddonSource,
    /// Optional cryptographic digest for download verification (e.g. `sha256-...` SRI or `sha256:<hex>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    /// Optional installation mode (e.g. `"mounted"` vendor layer or `"copied"` into workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_mode: Option<String>,
    /// Whether the addon is active (defaults to `true`; omitted from YAML when `true`).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Optional frontend asset/package metadata for Vite+ sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<LockedAddonFrontend>,
    /// Workspace-relative POSIX paths published/managed by this addon (templates, blocks, skills).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Forward-compatible per-addon fields preserved across round-trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Origin descriptor for a locked addon.
///
/// Uses an open `type` string + `extra` map instead of a closed enum so future addon transports
/// (such as OCI registries or signed tarballs) round-trip cleanly without breaking older v1 readers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedAddonSource {
    /// Transport kind (`"registry"`, `"git"`, `"npm"`, `"path"`, `"tarball"`, or future kinds).
    #[serde(rename = "type")]
    pub kind: String,
    /// Remote repository, registry, or download URL (for `git`, `registry`, `tarball`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Package identifier in a registry (e.g. `@reachweb/stoke-filters` for `npm` or `registry`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Tag or branch ref (for `git`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Pinned commit SHA (for `git`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Local path (for `path` addons during local development).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Forward-compatible transport-specific fields preserved across round-trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Optional frontend asset integration metadata for an addon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedAddonFrontend {
    /// npm package name installed in the site's `package.json` (e.g. `@reachweb/stoke-filters`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    /// Resolved npm package version or range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional stylesheet entry to import in `resources/css/site.css`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    /// Optional JavaScript/TypeScript entry to import in `resources/js/site.js`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js: Option<String>,
    /// Forward-compatible frontend metadata preserved across round-trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Relationship between a workspace's locked Stoke version and a running `stoke` binary version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockfileVersionComparison {
    /// `stoke.lock` matches the running binary version exactly.
    Matches,
    /// `stoke.lock` pins an older Stoke version than the running binary (workspace needs `stoke upgrade --site-only`).
    SiteOlder {
        /// Version locked in `stoke.lock`.
        site: Version,
        /// Version of the running `stoke` binary.
        binary: Version,
    },
    /// `stoke.lock` pins a newer Stoke version than the running binary (binary needs `stoke upgrade --binary-only`).
    SiteNewer {
        /// Version locked in `stoke.lock`.
        site: Version,
        /// Version of the running `stoke` binary.
        binary: Version,
    },
}

/// Reported when an enabled locked addon declares a `stoke` semver requirement that does not match
/// a target Stoke version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonCompatibilityIssue {
    /// Addon handle key in `stoke.lock`.
    pub addon: String,
    /// Locked addon semantic version.
    pub addon_version: String,
    /// SemVer requirement declared by `addons.<addon>.stoke`.
    pub required_stoke: String,
    /// Candidate or running Stoke version tested against `required_stoke`.
    pub target_stoke: String,
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(v: &bool) -> bool {
    *v
}

impl StokeLockfile {
    /// Creates a fresh [`StokeLockfile`] pinned to this Stoke crate's compiled [`crate::VERSION`].
    #[must_use]
    pub fn for_current_version() -> Self {
        Self {
            lockfile_version: CURRENT_LOCKFILE_VERSION,
            stoke: LockedStoke {
                version: crate::VERSION.to_owned(),
                constraint: None,
                extra: BTreeMap::new(),
            },
            addons: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }

    /// Creates a fresh [`StokeLockfile`] pinned to an explicit semantic version string.
    pub fn for_version(version: impl Into<String>) -> Result<Self, LockfileError> {
        let version = version.into();
        let lockfile = Self {
            lockfile_version: CURRENT_LOCKFILE_VERSION,
            stoke: LockedStoke {
                version,
                constraint: None,
                extra: BTreeMap::new(),
            },
            addons: BTreeMap::new(),
            extra: BTreeMap::new(),
        };
        lockfile.validate()?;
        Ok(lockfile)
    }

    /// Parses and validates a `stoke.lock` YAML 1.2 document.
    pub fn parse_yaml(raw: &str) -> Result<Self, LockfileError> {
        if raw.len() > MAX_LOCKFILE_BYTES {
            return Err(LockfileError::FileTooLarge {
                size: raw.len(),
                max_bytes: MAX_LOCKFILE_BYTES,
            });
        }

        let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let value: Value = serde_saphyr::from_str_with_options(cleaned, lockfile_yaml_options())?;
        let Some(map) = value.as_object() else {
            return Err(LockfileError::NonMappingRoot);
        };

        // Check `lockfile_version` BEFORE full schema deserialization so a future major
        // lockfile format always surfaces a clear upgrade error instead of a cryptic serde error.
        if let Some(raw_ver) = map.get("lockfile_version") {
            let found = raw_ver.as_u64().ok_or_else(|| {
                LockfileError::Deserialize(serde::de::Error::custom(
                    "`lockfile_version` must be a positive integer",
                ))
            })?;
            if found == 0 {
                return Err(LockfileError::Deserialize(serde::de::Error::custom(
                    "`lockfile_version` must be >= 1",
                )));
            }
            if found > u64::from(CURRENT_LOCKFILE_VERSION) {
                return Err(LockfileError::UnsupportedLockfileVersion {
                    found,
                    supported: CURRENT_LOCKFILE_VERSION,
                });
            }
        }

        let lockfile: Self = serde_json::from_value(value)?;
        lockfile.validate()?;
        Ok(lockfile)
    }

    /// Validates all semantic invariants of `self` (versions, semver constraints, addon handles,
    /// source descriptors, and workspace-relative file lists).
    pub fn validate(&self) -> Result<(), LockfileError> {
        if self.lockfile_version == 0 {
            return Err(LockfileError::Deserialize(serde::de::Error::custom(
                "`lockfile_version` must be >= 1",
            )));
        }
        if self.lockfile_version > CURRENT_LOCKFILE_VERSION {
            return Err(LockfileError::UnsupportedLockfileVersion {
                found: u64::from(self.lockfile_version),
                supported: CURRENT_LOCKFILE_VERSION,
            });
        }

        parse_strict_semver(&self.stoke.version, "stoke.version")?;
        if let Some(ref constraint) = self.stoke.constraint {
            parse_strict_version_req(constraint, "stoke.constraint")?;
        }

        for (handle, addon) in &self.addons {
            if !is_valid_addon_handle(handle) {
                return Err(LockfileError::InvalidAddonHandle {
                    handle: handle.clone(),
                });
            }
            parse_strict_semver(&addon.version, &format!("addons.{handle}.version"))?;
            if let Some(ref constraint) = addon.constraint {
                parse_strict_version_req(constraint, &format!("addons.{handle}.constraint"))?;
            }
            if let Some(ref req) = addon.stoke {
                parse_strict_version_req(req, &format!("addons.{handle}.stoke"))?;
            }
            validate_addon_source(handle, &addon.source)?;
            for file in &addon.files {
                if !is_safe_lockfile_rel_path(file) {
                    return Err(LockfileError::InvalidAddonFilePath {
                        addon: handle.clone(),
                        path: file.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Serializes `self` into a deterministic YAML 1.2 string with [`LOCKFILE_HEADER`] and
    /// LF-normalized line endings.
    pub fn to_yaml(&self) -> Result<String, LockfileError> {
        self.validate()?;
        let value = serde_json::to_value(self)?;
        let body = serde_saphyr::to_string_with_options(&value, frontmatter_serializer_options())?;
        let normalized_body = body.replace("\r\n", "\n").replace('\r', "\n");
        let mut out = String::with_capacity(LOCKFILE_HEADER.len() + normalized_body.len() + 1);
        out.push_str(LOCKFILE_HEADER);
        out.push_str(&normalized_body);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        Ok(out)
    }

    /// Loads `<root>/stoke.lock` safely if present, returning `Ok(None)` when absent.
    ///
    /// Rejects symlinks and files exceeding [`MAX_LOCKFILE_BYTES`] before allocating memory.
    pub fn load_from_workspace(root: &Path) -> Result<Option<Self>, LockfileError> {
        let (safe, Some(meta)) = resolve_lockfile_path_and_metadata(root)? else {
            return Ok(None);
        };
        let path = safe.as_path();

        if !meta.is_file() {
            return Err(LockfileError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "stoke.lock must be a regular file",
                ),
            });
        }
        let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
        if len > MAX_LOCKFILE_BYTES {
            return Err(LockfileError::FileTooLarge {
                size: len,
                max_bytes: MAX_LOCKFILE_BYTES,
            });
        }

        let file = open_verified_regular_lockfile(path, &meta)?;
        let mut raw_bytes = Vec::with_capacity(len.min(64 * 1024));
        file.take((MAX_LOCKFILE_BYTES as u64) + 1)
            .read_to_end(&mut raw_bytes)
            .map_err(|source| LockfileError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if raw_bytes.len() > MAX_LOCKFILE_BYTES {
            return Err(LockfileError::FileTooLarge {
                size: raw_bytes.len(),
                max_bytes: MAX_LOCKFILE_BYTES,
            });
        }
        let raw = String::from_utf8(raw_bytes).map_err(|err| LockfileError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
        })?;

        Self::parse_yaml(&raw).map(Some)
    }

    /// Atomically writes `self` to `<root>/stoke.lock` if absent or changed.
    ///
    /// Returns `Ok(true)` if the file was created or updated, or `Ok(false)` when the existing
    /// file on disk already matched byte-for-byte (zero-byte Git diff guarantee).
    pub fn write_to_workspace(&self, root: &Path) -> Result<bool, LockfileError> {
        let rendered = self.to_yaml()?;
        let (safe, meta) = resolve_lockfile_path_and_metadata(root)?;
        let path = safe.as_path();

        if let Some(meta) = meta {
            if !meta.is_file() {
                return Err(LockfileError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "stoke.lock must be a regular file",
                    ),
                });
            }
            if meta.len() == rendered.len() as u64 {
                match open_verified_regular_lockfile(path, &meta) {
                    Ok(file) => {
                        let mut existing = Vec::with_capacity(rendered.len());
                        if file
                            .take((rendered.len() as u64) + 1)
                            .read_to_end(&mut existing)
                            .is_ok()
                            && existing.as_slice() == rendered.as_bytes()
                        {
                            return Ok(false);
                        }
                    }
                    Err(err @ LockfileError::SymlinkRejected { .. }) => return Err(err),
                    Err(_) => {}
                }
            }
        }

        atomic_write_string(path, &rendered)?;
        Ok(true)
    }

    /// Returns a cloned copy of `self` with `stoke.version` updated to `new_version`, preserving
    /// `stoke.constraint`, all `addons`, and all forward-compatible `extra` fields verbatim.
    pub fn with_stoke_version(&self, new_version: impl Into<String>) -> Result<Self, LockfileError> {
        let mut updated = self.clone();
        updated.stoke.version = new_version.into();
        updated.validate()?;
        Ok(updated)
    }

    /// Parses `self.stoke.version` into a [`semver::Version`].
    pub fn parsed_stoke_version(&self) -> Result<Version, LockfileError> {
        parse_strict_semver(&self.stoke.version, "stoke.version")
    }

    /// Compares `self.stoke.version` against `running_version`.
    pub fn compare_stoke_version(
        &self,
        running_version: &str,
    ) -> Result<LockfileVersionComparison, LockfileError> {
        let site = self.parsed_stoke_version()?;
        let binary = parse_strict_semver(running_version, "running_version")?;
        Ok(match site.cmp(&binary) {
            std::cmp::Ordering::Equal => LockfileVersionComparison::Matches,
            std::cmp::Ordering::Less => LockfileVersionComparison::SiteOlder { site, binary },
            std::cmp::Ordering::Greater => LockfileVersionComparison::SiteNewer { site, binary },
        })
    }

    /// Returns `true` if `stoke.constraint` is unset or satisfied by `candidate_version`.
    pub fn satisfies_stoke_constraint(&self, candidate_version: &str) -> Result<bool, LockfileError> {
        let Some(ref raw_req) = self.stoke.constraint else {
            return Ok(true);
        };
        let req = parse_strict_version_req(raw_req, "stoke.constraint")?;
        let candidate = parse_strict_semver(candidate_version, "candidate_version")?;
        Ok(req.matches(&candidate))
    }

    /// Checks every enabled locked addon's optional `stoke` version requirement against
    /// `target_stoke_version`, returning all incompatible addons in deterministic key order.
    pub fn incompatible_addons_for(
        &self,
        target_stoke_version: &str,
    ) -> Result<Vec<AddonCompatibilityIssue>, LockfileError> {
        let target = parse_strict_semver(target_stoke_version, "target_stoke_version")?;
        let mut issues = Vec::new();
        for (handle, addon) in &self.addons {
            if !addon.enabled {
                continue;
            }
            if !addon.satisfies_stoke_version(handle, &target)? {
                issues.push(AddonCompatibilityIssue {
                    addon: handle.clone(),
                    addon_version: addon.version.clone(),
                    required_stoke: addon.stoke.clone().unwrap_or_default(),
                    target_stoke: target.to_string(),
                });
            }
        }
        Ok(issues)
    }
}

impl LockedAddon {
    /// Returns `true` if this addon declares no `stoke` requirement or its `stoke` semver
    /// requirement is satisfied by `target_stoke_version` (regardless of `self.enabled`).
    pub fn is_compatible_with_stoke(
        &self,
        handle: &str,
        target_stoke_version: &str,
    ) -> Result<bool, LockfileError> {
        let target = parse_strict_semver(target_stoke_version, "target_stoke_version")?;
        self.satisfies_stoke_version(handle, &target)
    }

    fn satisfies_stoke_version(
        &self,
        handle: &str,
        target: &Version,
    ) -> Result<bool, LockfileError> {
        let Some(ref raw_req) = self.stoke else {
            return Ok(true);
        };
        let req = parse_strict_version_req(raw_req, &format!("addons.{handle}.stoke"))?;
        Ok(req.matches(target))
    }
}

impl LockfileError {
    /// Returns an error description guaranteed not to leak absolute host filesystem paths
    /// (suitable for MCP responses and API surfaces).
    #[must_use]
    pub fn safe_summary(&self) -> String {
        match self {
            Self::SafePath(_) => "unsafe stoke.lock path rejected".to_owned(),
            Self::SymlinkRejected { .. } => {
                "refusing to read or write symlinked stoke.lock".to_owned()
            }
            Self::Io { source, .. } => format!("failed to access stoke.lock: {source}"),
            Self::AtomicWrite(_) => "failed to write stoke.lock atomically".to_owned(),
            other => other.to_string(),
        }
    }
}

/// Validates `<root>/stoke.lock` (when present) against `running_version` and emits structured
/// [`ValidationDiagnostic`]s suitable for `stoke validate` and MCP `validate_project`.
///
/// Absence of `stoke.lock` (or a non-existent synthetic root) emits zero diagnostics so legacy
/// workspaces and minimal fixtures stay backwards-compatible; `stoke init` creates `stoke.lock`
/// automatically and `stoke upgrade` backfills it for existing sites.
#[must_use]
pub fn validate_workspace_lockfile(
    root: &Path,
    running_version: &str,
) -> Vec<ValidationDiagnostic> {
    let mut diagnostics = Vec::new();
    if !root.is_dir() {
        return diagnostics;
    }

    let lockfile = match StokeLockfile::load_from_workspace(root) {
        Ok(Some(lock)) => lock,
        Ok(None) => return diagnostics,
        Err(err) => {
            let (rule, expected, fix_hint) = match &err {
                LockfileError::UnsupportedLockfileVersion { supported, .. } => (
                    "lockfile_unsupported_version",
                    format!("lockfile_version <= {supported}"),
                    "Run `stoke upgrade --binary-only` to update your Stoke binary.".to_owned(),
                ),
                _ => (
                    "lockfile_invalid",
                    "Valid stoke.lock YAML 1.2 manifest".to_owned(),
                    "Fix the syntax/fields in stoke.lock, or remove stoke.lock and regenerate it via `stoke upgrade --site-only`."
                        .to_owned(),
                ),
            };
            let summary = err.safe_summary();
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: LOCKFILE_FILENAME.to_owned(),
                field_path: None,
                rule: rule.to_owned(),
                expected,
                actual: truncate_actual(&summary),
                message: summary,
                fix_hint,
            });
            return diagnostics;
        }
    };

    if let Ok(cmp) = lockfile.compare_stoke_version(running_version) {
        match cmp {
            LockfileVersionComparison::Matches => {}
            LockfileVersionComparison::SiteOlder { site, binary } => {
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    category: DiagnosticCategory::Schema,
                    file: LOCKFILE_FILENAME.to_owned(),
                    field_path: Some("stoke.version".to_owned()),
                    rule: "lockfile_site_older".to_owned(),
                    expected: binary.to_string(),
                    actual: site.to_string(),
                    message: format!(
                        "stoke.lock pins Stoke v{site}, which is older than the running binary v{binary}."
                    ),
                    fix_hint: "Run `stoke upgrade --site-only` to upgrade the site workspace and update stoke.lock."
                        .to_owned(),
                });
            }
            LockfileVersionComparison::SiteNewer { site, binary } => {
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    category: DiagnosticCategory::Schema,
                    file: LOCKFILE_FILENAME.to_owned(),
                    field_path: Some("stoke.version".to_owned()),
                    rule: "lockfile_binary_older".to_owned(),
                    expected: site.to_string(),
                    actual: binary.to_string(),
                    message: format!(
                        "stoke.lock pins Stoke v{site}, which is newer than the running binary v{binary}."
                    ),
                    fix_hint: format!(
                        "Run `stoke upgrade --binary-only --version v{site}` (or `stoke upgrade --binary-only`) to update your Stoke binary."
                    ),
                });
            }
        }
    }

    if let Some(ref constraint) = lockfile.stoke.constraint
        && lockfile
            .satisfies_stoke_constraint(running_version)
            .is_ok_and(|ok| !ok)
    {
        diagnostics.push(ValidationDiagnostic {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Schema,
            file: LOCKFILE_FILENAME.to_owned(),
            field_path: Some("stoke.constraint".to_owned()),
            rule: "lockfile_constraint_mismatch".to_owned(),
            expected: constraint.clone(),
            actual: running_version.to_owned(),
            message: format!(
                "Running Stoke binary v{running_version} does not satisfy stoke.lock constraint '{constraint}'."
            ),
            fix_hint: "Install a Stoke version matching `stoke.constraint` or update `stoke.constraint` in stoke.lock."
                .to_owned(),
        });
    }

    if let Ok(issues) = lockfile.incompatible_addons_for(running_version) {
        for issue in issues {
            diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Warning,
                category: DiagnosticCategory::Schema,
                file: LOCKFILE_FILENAME.to_owned(),
                field_path: Some(format!("addons.{}.stoke", issue.addon)),
                rule: "lockfile_addon_incompatible".to_owned(),
                expected: issue.required_stoke.clone(),
                actual: issue.target_stoke.clone(),
                message: format!(
                    "Locked addon '{}' v{} requires Stoke {}, which is incompatible with running Stoke v{}.",
                    issue.addon, issue.addon_version, issue.required_stoke, issue.target_stoke
                ),
                fix_hint: format!(
                    "Upgrade addon '{}' to a release compatible with Stoke v{}, or use a matching Stoke version.",
                    issue.addon, issue.target_stoke
                ),
            });
        }
    }

    diagnostics
}

fn resolve_lockfile_path_and_metadata(
    root: &Path,
) -> Result<(SafePath, Option<fs::Metadata>), LockfileError> {
    let safe = SafePath::resolve(root, LOCKFILE_FILENAME)?;
    let candidate = if safe.relative() == Path::new(LOCKFILE_FILENAME) {
        safe.as_path().to_path_buf()
    } else {
        fs::canonicalize(root)
            .map_err(|source| LockfileError::Io {
                path: root.to_path_buf(),
                source,
            })?
            .join(LOCKFILE_FILENAME)
    };

    let meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(LockfileError::SymlinkRejected { path: candidate });
        }
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(LockfileError::Io {
                path: candidate,
                source,
            });
        }
    };

    Ok((safe, meta))
}

fn open_verified_regular_lockfile(
    path: &Path,
    expected_meta: &fs::Metadata,
) -> Result<File, LockfileError> {
    let file = File::open(path).map_err(|source| LockfileError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let fd_meta = file.metadata().map_err(|source| LockfileError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !fd_meta.is_file() {
        return Err(LockfileError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "stoke.lock must be a regular file",
            ),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if fd_meta.ino() != expected_meta.ino() || fd_meta.dev() != expected_meta.dev() {
            return Err(LockfileError::SymlinkRejected {
                path: path.to_path_buf(),
            });
        }
    }
    #[cfg(not(unix))]
    let _ = expected_meta;
    Ok(file)
}

fn parse_strict_semver(raw: &str, field: &str) -> Result<Version, LockfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(LockfileError::InvalidVersion {
            field: field.to_owned(),
            value: raw.to_owned(),
        });
    }
    Version::parse(trimmed).map_err(|_| LockfileError::InvalidVersion {
        field: field.to_owned(),
        value: raw.to_owned(),
    })
}

fn parse_strict_version_req(raw: &str, field: &str) -> Result<VersionReq, LockfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LockfileError::InvalidVersionReq {
            field: field.to_owned(),
            value: raw.to_owned(),
        });
    }
    VersionReq::parse(trimmed).map_err(|_| LockfileError::InvalidVersionReq {
        field: field.to_owned(),
        value: raw.to_owned(),
    })
}

/// Validates an addon identifier (`stoke-filters`, `reachweb/stoke-filters`, or `@reachweb/stoke-filters`).
#[must_use]
pub fn is_valid_addon_handle(handle: &str) -> bool {
    if handle.is_empty() || handle.len() > MAX_ADDON_HANDLE_LEN || handle.contains("..") {
        return false;
    }

    let valid_segment = |seg: &str, allow_leading_at: bool| -> bool {
        let seg = if allow_leading_at {
            seg.strip_prefix('@').unwrap_or(seg)
        } else {
            seg
        };
        if seg.is_empty() {
            return false;
        }
        let mut bytes = seg.bytes();
        let Some(first) = bytes.next() else {
            return false;
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return false;
        }
        bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
    };

    match handle.split_once('/') {
        Some((scope, name)) => {
            !name.contains('/') && valid_segment(scope, true) && valid_segment(name, false)
        }
        None => valid_segment(handle, false),
    }
}

fn validate_addon_source(addon: &str, source: &LockedAddonSource) -> Result<(), LockfileError> {
    let kind = source.kind.as_str();
    if kind.is_empty()
        || kind.len() > MAX_SOURCE_KIND_LEN
        || !kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(LockfileError::InvalidAddonSource {
            addon: addon.to_owned(),
            reason: format!(
                "source.type '{kind}' must be 1..={MAX_SOURCE_KIND_LEN} lowercase ASCII alphanumeric, `-`, or `_` characters"
            ),
        });
    }

    for (label, opt) in [
        ("url", &source.url),
        ("package", &source.package),
        ("reference", &source.reference),
        ("commit", &source.commit),
        ("path", &source.path),
    ] {
        if let Some(val) = opt
            && (val.trim().is_empty() || val.contains('\0') || val.chars().any(char::is_control))
        {
            return Err(LockfileError::InvalidAddonSource {
                addon: addon.to_owned(),
                reason: format!(
                    "source.{label} must be a non-empty string without control characters"
                ),
            });
        }
    }

    match kind {
        "git" | "tarball" if source.url.is_none() => {
            return Err(LockfileError::InvalidAddonSource {
                addon: addon.to_owned(),
                reason: format!("source.type '{kind}' requires 'url'"),
            });
        }
        "npm" if source.package.is_none() => {
            return Err(LockfileError::InvalidAddonSource {
                addon: addon.to_owned(),
                reason: "source.type 'npm' requires 'package'".to_owned(),
            });
        }
        "path" if source.path.is_none() => {
            return Err(LockfileError::InvalidAddonSource {
                addon: addon.to_owned(),
                reason: "source.type 'path' requires 'path'".to_owned(),
            });
        }
        _ => {}
    }

    Ok(())
}

/// Validates that an addon-managed file entry is a safe, canonical workspace-relative POSIX path.
#[must_use]
pub fn is_safe_lockfile_rel_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return false;
    }

    let mut has_segment = false;
    for seg in path.split('/') {
        if seg.is_empty() || matches!(seg, "." | "..") || seg.contains(':') {
            return false;
        }
        has_segment = true;
    }
    has_segment
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_lockfile_serializes_deterministically_and_round_trips_zero_diff() {
        let lock = StokeLockfile::for_current_version();
        let yaml = lock.to_yaml().expect("serialize lockfile");
        assert!(yaml.starts_with(LOCKFILE_HEADER), "yaml:\n{yaml}");
        assert!(yaml.contains("lockfile_version: 1\n"), "yaml:\n{yaml}");
        assert!(
            yaml.contains(&format!("version: {}\n", crate::VERSION))
                || yaml.contains(&format!("version: \"{}\"\n", crate::VERSION))
                || yaml.contains(&format!("version: '{}'\n", crate::VERSION)),
            "yaml:\n{yaml}"
        );
        assert!(yaml.contains("addons: {}\n"), "yaml:\n{yaml}");

        let parsed = StokeLockfile::parse_yaml(&yaml).expect("parse serialized lockfile");
        assert_eq!(parsed, lock);
        assert_eq!(parsed.to_yaml().expect("re-serialize"), yaml);

        // Zero-byte write on unchanged disk content.
        let dir = TempDir::new().expect("temp dir");
        assert!(lock.write_to_workspace(dir.path()).expect("initial write"));
        assert!(
            !lock
                .write_to_workspace(dir.path())
                .expect("unchanged second write")
        );
        let loaded = StokeLockfile::load_from_workspace(dir.path())
            .expect("load from disk")
            .expect("lockfile exists");
        assert_eq!(loaded, lock);
    }

    #[test]
    fn forward_compatible_addon_and_extension_fields_survive_round_trip() {
        let raw = r#"
# Custom comment
lockfile_version: 1
stoke:
  version: 0.4.3
  constraint: "^0.4"
  future_stoke_flag: true
addons:
  reachweb/easy-forms:
    version: 1.0.0
    constraint: "^1.0"
    stoke: ">=0.4.0, <1.0.0"
    source:
      type: oci
      registry: ghcr.io/reachweb/easy-forms
      digest: sha256:abcdef
    integrity: sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=
    install_mode: mounted
    frontend:
      npm: "@reachweb/easy-forms"
      version: 1.0.0
      css: "@reachweb/easy-forms/forms.css"
      future_bundler_hint: vite-plus
    files:
      - templates/vendor/easy-forms/form.html
      - .agents/skills/easy-forms/SKILL.md
    future_addon_meta:
      priority: 10
  reachweb/stoke-filters:
    version: 0.9.0
    stoke: ">=0.5.0"
    enabled: false
    source:
      type: git
      url: https://github.com/reachweb/stoke-filters.git
      reference: v0.9.0
      commit: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b
future_top_level:
  channel: stable
"#;

        let parsed = StokeLockfile::parse_yaml(raw).expect("parse forward-compat lockfile");
        assert_eq!(parsed.stoke.version, "0.4.3");
        assert_eq!(parsed.stoke.constraint.as_deref(), Some("^0.4"));
        assert_eq!(
            parsed.stoke.extra.get("future_stoke_flag"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            parsed.extra.get("future_top_level"),
            Some(&serde_json::json!({ "channel": "stable" }))
        );
        assert_eq!(parsed.addons.len(), 2);

        let forms = &parsed.addons["reachweb/easy-forms"];
        assert!(forms.enabled);
        assert_eq!(forms.source.kind, "oci");
        assert_eq!(
            forms.source.extra.get("registry"),
            Some(&serde_json::json!("ghcr.io/reachweb/easy-forms"))
        );
        assert_eq!(
            forms.frontend.as_ref().unwrap().extra.get("future_bundler_hint"),
            Some(&serde_json::json!("vite-plus"))
        );
        assert_eq!(
            forms.extra.get("future_addon_meta"),
            Some(&serde_json::json!({ "priority": 10 }))
        );

        // Updating stoke.version must preserve all addons & forward-compat fields verbatim.
        let upgraded = parsed
            .with_stoke_version("0.4.4")
            .expect("upgrade stoke version");
        let serialized = upgraded.to_yaml().expect("serialize upgraded lockfile");
        let reparsed = StokeLockfile::parse_yaml(&serialized).expect("reparse upgraded lockfile");
        assert_eq!(reparsed, upgraded);
        assert_eq!(reparsed.stoke.version, "0.4.4");
        assert_eq!(reparsed.addons.len(), 2);
        assert!(!reparsed.addons["reachweb/stoke-filters"].enabled);

        // All-digit commit SHAs must serialize as YAML strings and round-trip cleanly.
        let mut digit_lock = StokeLockfile::for_current_version();
        digit_lock.addons.insert(
            "reachweb/numeric-sha".to_owned(),
            LockedAddon {
                version: "1.0.0".to_owned(),
                constraint: None,
                stoke: None,
                source: LockedAddonSource {
                    kind: "git".to_owned(),
                    url: Some("https://github.com/reachweb/numeric-sha.git".to_owned()),
                    package: None,
                    reference: Some("20270101".to_owned()),
                    commit: Some("1234567890123456789012345678901234567890".to_owned()),
                    path: None,
                    extra: BTreeMap::new(),
                },
                integrity: None,
                install_mode: None,
                enabled: true,
                frontend: None,
                files: Vec::new(),
                extra: BTreeMap::new(),
            },
        );
        let digit_yaml = digit_lock.to_yaml().expect("serialize all-digit sha");
        let digit_parsed = StokeLockfile::parse_yaml(&digit_yaml).expect("reparse all-digit sha");
        assert_eq!(digit_parsed, digit_lock);
    }

    #[test]
    fn unsupported_future_lockfile_version_fails_with_actionable_upgrade_hint() {
        let raw = "lockfile_version: 2\nstoke:\n  brand_new_schema: {}\n";
        let err = StokeLockfile::parse_yaml(raw).expect_err("must reject v2 lockfile");
        assert!(
            matches!(
                err,
                LockfileError::UnsupportedLockfileVersion {
                    found: 2,
                    supported: 1
                }
            ),
            "unexpected error: {err:?}"
        );
        assert!(err.to_string().contains("stoke upgrade --binary-only"));
    }

    #[test]
    fn addon_compatibility_and_version_comparison_helpers_work() {
        let raw = r#"
lockfile_version: 1
stoke:
  version: 0.4.2
  constraint: "^0.4"
addons:
  reachweb/stoke-filters:
    version: 1.0.0
    stoke: ">=0.5.0"
    source:
      type: npm
      package: "@reachweb/stoke-filters"
  reachweb/disabled-addon:
    version: 0.1.0
    stoke: ">=9.0.0"
    enabled: false
    source:
      type: path
      path: addons/disabled
"#;
        let lock = StokeLockfile::parse_yaml(raw).expect("parse lockfile");

        assert!(matches!(
            lock.compare_stoke_version("0.4.3").unwrap(),
            LockfileVersionComparison::SiteOlder { .. }
        ));
        assert!(matches!(
            lock.compare_stoke_version("0.4.2").unwrap(),
            LockfileVersionComparison::Matches
        ));
        assert!(matches!(
            lock.compare_stoke_version("0.4.1").unwrap(),
            LockfileVersionComparison::SiteNewer { .. }
        ));

        assert!(lock.satisfies_stoke_constraint("0.4.9").unwrap());
        assert!(!lock.satisfies_stoke_constraint("0.5.0").unwrap());

        // Only enabled addons are flagged as incompatible.
        let issues = lock.incompatible_addons_for("0.4.3").unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].addon, "reachweb/stoke-filters");
        assert_eq!(issues[0].required_stoke, ">=0.5.0");
        assert!(lock.incompatible_addons_for("0.5.0").unwrap().is_empty());
    }

    #[test]
    fn rejects_invalid_handles_traversal_files_duplicate_keys_and_symlinks() {
        // Invalid addon handle
        let bad_handle = r#"
lockfile_version: 1
stoke:
  version: 0.4.3
addons:
  ../evil:
    version: 1.0.0
    source:
      type: path
      path: addons/evil
"#;
        assert!(matches!(
            StokeLockfile::parse_yaml(bad_handle),
            Err(LockfileError::InvalidAddonHandle { .. })
        ));

        // Unsafe managed file path
        let bad_file = r#"
lockfile_version: 1
stoke:
  version: 0.4.3
addons:
  stoke-filters:
    version: 1.0.0
    source:
      type: npm
      package: "@reachweb/stoke-filters"
    files:
      - ../escape.html
"#;
        assert!(matches!(
            StokeLockfile::parse_yaml(bad_file),
            Err(LockfileError::InvalidAddonFilePath { .. })
        ));

        // Duplicate keys rejected by YAML 1.2 strict options
        let dup_keys = "lockfile_version: 1\nlockfile_version: 1\nstoke:\n  version: 0.4.3\n";
        assert!(matches!(
            StokeLockfile::parse_yaml(dup_keys),
            Err(LockfileError::YamlParse(_))
        ));

        // Symlinked stoke.lock rejected on both read and write (escaping and in-workspace)
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // 1. Escaping symlink rejected via SafePath
            let dir = TempDir::new().expect("temp dir");
            let outside = TempDir::new().expect("outside dir");
            let target = outside.path().join("outside.lock");
            fs::write(&target, "lockfile_version: 1\nstoke:\n  version: 0.4.3\n").unwrap();
            symlink(&target, dir.path().join(LOCKFILE_FILENAME)).unwrap();

            assert!(matches!(
                StokeLockfile::load_from_workspace(dir.path()),
                Err(LockfileError::SafePath(_) | LockfileError::SymlinkRejected { .. })
            ));
            assert!(matches!(
                StokeLockfile::for_current_version().write_to_workspace(dir.path()),
                Err(LockfileError::SafePath(_) | LockfileError::SymlinkRejected { .. })
            ));

            // 2. In-workspace symlink (`stoke.lock -> secret.yaml`) rejected explicitly
            let dir2 = TempDir::new().expect("temp dir 2");
            let secret = dir2.path().join("secret.yaml");
            fs::write(&secret, "lockfile_version: 1\nstoke:\n  version: 0.4.3\n").unwrap();
            symlink(&secret, dir2.path().join(LOCKFILE_FILENAME)).unwrap();

            assert!(matches!(
                StokeLockfile::load_from_workspace(dir2.path()),
                Err(LockfileError::SymlinkRejected { .. })
            ));
            assert!(matches!(
                StokeLockfile::for_current_version().write_to_workspace(dir2.path()),
                Err(LockfileError::SymlinkRejected { .. })
            ));
            assert_eq!(
                fs::read_to_string(&secret).unwrap(),
                "lockfile_version: 1\nstoke:\n  version: 0.4.3\n"
            );
        }
    }

    #[test]
    fn validate_workspace_lockfile_reports_clean_absent_mismatch_and_invalid_states() {
        let dir = TempDir::new().expect("temp dir");

        // Absent lockfile -> zero diagnostics
        assert!(validate_workspace_lockfile(dir.path(), "0.4.3").is_empty());

        // Matching lockfile -> zero diagnostics
        StokeLockfile::for_version("0.4.3")
            .unwrap()
            .write_to_workspace(dir.path())
            .unwrap();
        assert!(validate_workspace_lockfile(dir.path(), "0.4.3").is_empty());

        // Older site lockfile -> warning
        let older = validate_workspace_lockfile(dir.path(), "0.4.4");
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(older[0].rule, "lockfile_site_older");

        // Newer site lockfile -> warning
        let newer = validate_workspace_lockfile(dir.path(), "0.4.2");
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(newer[0].rule, "lockfile_binary_older");

        // Invalid lockfile -> error with accurate fix_hint
        fs::write(dir.path().join(LOCKFILE_FILENAME), "not: [valid").unwrap();
        let invalid = validate_workspace_lockfile(dir.path(), "0.4.3");
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].severity, DiagnosticSeverity::Error);
        assert_eq!(invalid[0].rule, "lockfile_invalid");
        assert!(
            invalid[0]
                .fix_hint
                .contains("remove stoke.lock and regenerate"),
            "unexpected fix_hint: {}",
            invalid[0].fix_hint
        );

        // Symlinked stoke.lock diagnostics must never leak absolute host paths or targets.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_dir = TempDir::new().expect("sym dir");
            let outside = TempDir::new().expect("outside dir");
            let secret_target = outside.path().join("host-secret-target.yaml");
            fs::write(&secret_target, "lockfile_version: 1\nstoke:\n  version: 0.4.3\n").unwrap();
            symlink(&secret_target, sym_dir.path().join(LOCKFILE_FILENAME)).unwrap();

            let diags = validate_workspace_lockfile(sym_dir.path(), "0.4.3");
            assert_eq!(diags.len(), 1);
            assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
            assert_eq!(diags[0].rule, "lockfile_invalid");
            let root_str = sym_dir.path().display().to_string();
            let outside_str = outside.path().display().to_string();
            assert!(
                !diags[0].message.contains(&root_str)
                    && !diags[0].message.contains(&outside_str)
                    && !diags[0].message.contains("host-secret-target.yaml"),
                "leaked host path in diagnostic message: {}",
                diags[0].message
            );
            assert!(
                !diags[0].actual.contains(&root_str)
                    && !diags[0].actual.contains(&outside_str)
                    && !diags[0].actual.contains("host-secret-target.yaml"),
                "leaked host path in diagnostic actual: {}",
                diags[0].actual
            );
        }
    }

    #[test]
    fn is_safe_lockfile_rel_path_rejects_drive_prefixes_ads_and_non_canonical_segments() {
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "templates/foo/",
            "templates//foo.html",
            "./foo.html",
            "templates/./foo.html",
            "../escape.html",
            "templates/../escape.html",
            "C:/Windows/win.ini",
            "c:/foo.html",
            "templates/foo.html:ads",
            "templates\\foo.html",
            "templates/foo\0bar.html",
            "templates/foo\nbar.html",
        ] {
            assert!(
                !is_safe_lockfile_rel_path(bad),
                "expected unsafe rel path to be rejected: {bad:?}"
            );
        }

        for good in [
            "stoke.lock",
            "templates/vendor/easy-forms/form.html",
            ".agents/skills/easy-forms/SKILL.md",
        ] {
            assert!(
                is_safe_lockfile_rel_path(good),
                "expected safe rel path to be accepted: {good:?}"
            );
        }
    }

    #[test]
    fn disabled_addon_compatibility_helper_evaluates_stoke_constraint_directly() {
        let raw = r#"
lockfile_version: 1
stoke:
  version: 0.4.3
addons:
  reachweb/disabled-future:
    version: 1.0.0
    stoke: ">=9.0.0"
    enabled: false
    source:
      type: path
      path: addons/disabled
"#;
        let lock = StokeLockfile::parse_yaml(raw).expect("parse lockfile");
        let addon = &lock.addons["reachweb/disabled-future"];
        assert!(
            !addon
                .is_compatible_with_stoke("reachweb/disabled-future", "0.4.3")
                .expect("check disabled addon compatibility")
        );
        assert!(
            addon
                .is_compatible_with_stoke("reachweb/disabled-future", "9.1.0")
                .expect("check disabled addon compatibility")
        );
        assert!(
            lock.incompatible_addons_for("0.4.3")
                .expect("enabled-only check")
                .is_empty()
        );
    }
}
