//! Application-level background and integration services (AI audit, auth audit, outgoing webhooks, preview cache, semantic search, etc.).

pub mod ai_audit;
pub mod auth_audit;
pub mod mcp_sinks;
pub mod preview_store;
pub mod semantic_search;
pub mod webhooks;
