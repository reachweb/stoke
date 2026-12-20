//! Lock-free in-memory content graph (`ArcSwap<ContentGraph>`) and serialized atomic store.

pub mod content_store;
pub mod graph;
pub mod watcher;

pub use content_store::{
    ContentStore, DEFAULT_ECHO_CAPACITY, DEFAULT_ECHO_TTL, DEFAULT_EVENT_CHANNEL_CAPACITY,
    EchoSuppressionRing, ParsedEntrySnapshot, StoreError, StoreEvent, StoreEventHook,
    UpsertEntryInput, parse_entry_snapshot,
};
pub use graph::{ContentGraph, MAX_LINEAGE_HOPS, normalize_uri};
pub use watcher::{
    ContentWatcher, DEFAULT_DEBOUNCE_DURATION, WatchClassification, WatcherConfig, WatcherError,
};
