//! Compatibility adapters isolating Stoke from volatile `laravel-rust` 0.7.x APIs.
//!
//! `laravel-rust` follows pre-1.0 SemVer (`0.7.x` patch releases are non-breaking; `0.8` may
//! change public APIs). Stoke's Control Panel, Media, AI, and Workflow layers depend on the narrow
//! contracts in this module rather than binding directly to high-churn framework surfaces:
//!
//! - [`ai`]: Fail-closed `laravel::ai` capability guards (`503 ai_not_configured` /
//!   `403 ai_capability_disabled`), secret-free [`ai::AiStatusReport`], shared-cache
//!   [`ai::StokeTokenBudgetMiddleware`], per-user shared-store rate limiting, bounded
//!   `MediaService`/`SafePath` asset attachments, and `laravel::config::ai::Ai` boot wiring.
//! - [`inertia`]: Inertia.js v3 page rendering, Blueprint diagnostic-to-error-bag conversion
//!   (with bracket-to-dot path normalization), and Reverb live-prop channel binding.
//! - [`workflow`]: Durable workflow status mapping (decoupled from `#[non_exhaustive]`
//!   `laravel::workflow::Status`), typed review tokens, lossless `chrono` <-> `jiff` timestamp
//!   conversion, and async run control (`status`, `waiting_for`, `resume_typed`, `cancel`).
//! - [`storage`]: Object-safe async [`storage::StokeDisk`] trait with [`storage::LaravelStorageDisk`]
//!   (using `get_with_limit` to bypass the 8 MiB `Disk::get` cap) and a context-free
//!   [`storage::LocalFsDisk`] for `stoke-media`, `stoke mcp`, and standalone unit tests.

pub mod ai;
pub mod cloud;
pub mod inertia;
pub mod mail;
pub mod storage;
pub mod workflow;
