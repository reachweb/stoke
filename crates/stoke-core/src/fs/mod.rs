//! SafePath sandbox and atomic file writer primitives.

pub mod atomic_write;
pub mod safe_path;

pub use atomic_write::{
    AtomicWriteError, AtomicWriteResult, atomic_write_bytes, atomic_write_bytes_private,
    atomic_write_bytes_unsynced, atomic_write_string, atomic_write_string_private,
    atomic_write_string_unsynced,
};
pub use safe_path::{SafePath, SafePathError};
