//! Application-level background and integration services (AI audit, auth audit, Git automation, outgoing webhooks, preview cache, semantic search, etc.).

pub mod ai_audit;
pub mod auth_audit;
pub mod form_connect;
pub mod form_spam;
pub mod form_submissions;
pub mod form_uploads;
pub mod git_automation;
pub mod mail_smtp;
pub mod mcp_sinks;
pub mod preview_store;
pub mod semantic_search;
pub mod webhooks;
