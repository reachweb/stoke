//! HTTP middleware (Inertia CP requests, RBAC guards, MCP auth, Reverb hardening, HTML cache, security headers).

pub mod html_cache;
pub mod inertia;
pub mod mcp_auth;
pub mod require_permission;
pub mod response_optimization;
pub mod reverb_hardening;
pub mod security_headers;
pub mod trailing_slash;
