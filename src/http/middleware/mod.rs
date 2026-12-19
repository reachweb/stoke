//! HTTP middleware (Inertia CP requests, RBAC guards, MCP auth, HTML cache, security headers).

pub mod html_cache;
pub mod inertia;
pub mod mcp_auth;
pub mod require_permission;
pub mod security_headers;
