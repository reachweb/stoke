//! Pluggable content loaders for flat-file and external content sources.

pub mod filesystem;

pub(crate) use filesystem::parse_entry_bytes;
pub use filesystem::{FilesystemLoader, MAX_ENTRY_FILE_BYTES};

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use crate::codec::CodecError;
use crate::fs::SafePathError;
use crate::models::{CollectionConfig, Entry};

/// Object-safe boxed future alias for async [`ContentLoader`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors emitted while loading entries from a [`ContentLoader`].
#[derive(Debug, thiserror::Error)]
pub enum LoaderError {
    /// Filesystem or transport I/O error.
    #[error("I/O error accessing content path '{path}': {source}")]
    Io {
        /// Offending content path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox path validation or symlink-escape rejection from [`crate::fs::SafePath`].
    #[error("unsafe content path: {0}")]
    SafePath(#[from] SafePathError),

    /// Entry file exceeded its maximum permitted byte budget.
    #[error("entry file '{path}' size ({size} bytes) exceeds maximum ({limit} bytes)")]
    FileTooLarge {
        /// Offending content path.
        path: PathBuf,
        /// Observed byte count.
        size: usize,
        /// Configured byte limit.
        limit: usize,
    },

    /// Markdown YAML frontmatter parsing failed.
    #[error("failed to parse frontmatter in '{path}': {source}")]
    Frontmatter {
        /// Offending Markdown entry path.
        path: PathBuf,
        /// Underlying codec error.
        #[source]
        source: Box<CodecError>,
    },

    /// Pure-YAML entry parsing failed.
    #[error("failed to parse YAML entry '{path}': {source}")]
    YamlParse {
        /// Offending YAML entry path.
        path: PathBuf,
        /// Underlying `serde-saphyr` error.
        #[source]
        source: Box<serde_saphyr::Error>,
    },

    /// Pure-YAML entry root value was not a key/value mapping.
    #[error("YAML entry '{path}' root must be a mapping")]
    NonMappingRoot {
        /// Offending YAML entry path.
        path: PathBuf,
    },

    /// Entry path did not match the expected collection/site layout or extension.
    #[error("invalid entry path '{path}': {message}")]
    InvalidEntryPath {
        /// Offending entry path.
        path: PathBuf,
        /// Explanation of the path violation.
        message: String,
    },

    /// A system metadata field in frontmatter/YAML failed strict type or value validation.
    #[error("invalid entry field '{field}' in '{path}': {message}")]
    InvalidEntryField {
        /// Offending entry path.
        path: PathBuf,
        /// Offending system metadata field name.
        field: &'static str,
        /// Detailed validation message.
        message: String,
    },
}

/// Pluggable async content loader trait (`Send + Sync` and `dyn`-compatible).
pub trait ContentLoader: Send + Sync {
    /// Loads all entries belonging to the collection described by `config`.
    fn load_collection<'a>(
        &'a self,
        config: &'a CollectionConfig,
    ) -> BoxFuture<'a, Result<Vec<Entry>, LoaderError>>;

    /// Loads a single entry file (workspace-relative or inside the loader root).
    fn load_single_file<'a>(
        &'a self,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<Entry, LoaderError>>;
}
