//! HTTP middleware (Inertia CP requests, RBAC guards, MCP auth, HTML cache).

pub mod html_cache;
pub mod inertia;
pub mod mcp_auth;
pub mod require_permission;
