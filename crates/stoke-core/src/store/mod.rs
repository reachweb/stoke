//! Lock-free in-memory content graph (`ArcSwap<ContentGraph>`) and serialized atomic store.

pub mod content_store;
pub mod graph;
mod readback;
pub mod watcher;
mod yaml_patch;

pub use content_store::{
    ContentStore, CreateTermInput, DEFAULT_ECHO_CAPACITY, DEFAULT_ECHO_TTL, DEFAULT_EVENT_CHANNEL_CAPACITY,
    DeleteTermsInput, DeletedTerms, EchoSuppressionRing, ParsedEntrySnapshot, SaveTaxonomyInput, SavedTaxonomy, SavedTerm, StoreError,
    StoreEvent, StoreEventHook, UpdateTermInput, UpsertEntryInput, parse_entry_snapshot,
};
pub use graph::{ContentGraph, GlobalTermRef, MAX_LINEAGE_HOPS, TaxonomyDeleteBlockers, TaxonomyFieldRef,
    TermHolderKind, normalize_uri};
pub use watcher::{
    ContentWatcher, DEFAULT_DEBOUNCE_DURATION, WatchClassification, WatcherConfig, WatcherError,
};
