use laravel::container::Inject;
use laravel::http::Request;
use laravel::http::middleware::LimitUploads;
use laravel::inertia;
use laravel::prelude::*;
use laravel::routing::Params;
use stoke_core::config::DEFAULT_MAX_UPLOAD_BYTES;

use crate::http::errors::JsonErrorEnvelope;
use crate::http::handlers::cp::{
    ai_actions as cp_ai_actions, ai_inbox as cp_ai_inbox, ai_studio as cp_ai_studio,
    assets as cp_assets, auth as cp_auth, blueprints as cp_blueprints,
    collections as cp_collections, dashboard as cp_dashboard, entries as cp_entries,
    form_submissions as cp_form_submissions, forms as cp_forms,
    git as cp_git, globals as cp_globals, navigations as cp_navigations, preview as cp_preview,
    revisions as cp_revisions, search as cp_search, settings as cp_settings, shared as cp_shared,
    sites as cp_sites, taxonomies as cp_taxonomies, taxonomy_settings as cp_taxonomy_settings,
    terms as cp_terms, workflows as cp_workflows,
};
use crate::http::handlers::media::{self, MediaTransformState};
use crate::http::handlers::{forms, public, seo};
use crate::http::middleware::html_cache::StaticHtmlCacheMiddleware;
use crate::http::middleware::inertia::{CpEncryptHistory, HandleInertiaRequests};
use crate::http::middleware::require_permission::{
    CpAuthenticate, CpRedirectIfAuthenticated, RequirePermission,
};
use crate::http::middleware::security_headers::CpOriginGuard;

/// Register stateless public site routes (zero session, zero CSRF, zero Inertia JS).
///
/// Mounted inside `routing.routes(...)` in [`crate::app::configure_with_root`]:
/// - `/sitemap.xml`, `/robots.txt`, `/rss/{collection_xml}`, `/{site_prefix}/rss/{collection_xml}` (SEO dynamic endpoints)
/// - `/img/custom/{*path}` and `/img/{preset}/{*path}` (signed/preset media transforms)
/// - `.fallback(public::resolve)` (catch-all zero-JS MiniJinja public page delivery)
pub fn public_routes(route: &mut Router) {
    public_routes_with_upload_limit(route, DEFAULT_MAX_UPLOAD_BYTES);
}

/// Register stateless public site routes with an explicit upload ceiling for `POST /forms/{handle}`.
pub fn public_routes_with_upload_limit(route: &mut Router, max_upload_bytes: u64) {
    let upload_limit = LimitUploads::bytes(effective_upload_limit_bytes(max_upload_bytes));
    route.get("/vendor/stoke-cp/assets/{*path}", crate::embedded_cp::serve_build_asset);
    route.get("/vendor/stoke-forms/forms.js", forms::serve_forms_script);
    route.get("/forms/{handle}/token", forms::mint_token);
    route
        .post("/forms/{handle}", forms::submit_public)
        .precognitive()
        .middleware(upload_limit);
    route.get("/f/{handle}", forms::show_automagic);
    route.get("/{site_prefix}/f/{handle}", forms::show_automagic_prefixed);
    route.get("/sitemap.xml", seo::sitemap);
    route.get("/robots.txt", seo::robots);
    route.get("/rss/{collection_xml}", seo::rss);
    route.get("/{site_prefix}/rss/{collection_xml}", seo::rss_prefixed);
    route.get(
        "/img/custom/{*path}",
        async |Params(path): Params<String>, state: Inject<MediaTransformState>, request: Request| {
            media::serve_image(Params(("custom".to_owned(), path)), state, request).await
        },
    );
    route.get("/img/{preset}/{*path}", media::serve_image);
    route
        .fallback(public::resolve)
        .middleware(StaticHtmlCacheMiddleware::new());
}

/// Headroom reserved above `config.media.max_upload_bytes` for multipart boundary headers and
/// accompanying text form fields (`folder`, `alt`, `caption`, `credit`, `replace_path`).
///
/// Ensures a file whose raw payload equals `max_upload_bytes` is never falsely rejected by HTTP
/// framing overhead, while payloads exceeding `max_upload_bytes + 64 KiB` are rejected early by
/// `LimitUploads` before streaming to disk.
pub const MULTIPART_UPLOAD_FRAMING_OVERHEAD_BYTES: usize = 64 * 1024;

/// Computes the `LimitUploads` byte ceiling derived from `config.media.max_upload_bytes`.
#[must_use]
pub fn effective_upload_limit_bytes(max_upload_bytes: u64) -> usize {
    usize::try_from(max_upload_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(MULTIPART_UPLOAD_FRAMING_OVERHEAD_BYTES)
}

/// Register Control Panel routes under `cp_prefix` inside `routing.web(...)` with
/// CP-scoped Inertia v3 middleware, session auth, and RBAC guards (`T4.2`, `T4.3`, `T4.4`).
pub fn cp_routes(route: &mut Router, cp_prefix: &str) {
    cp_routes_with_upload_limit(route, cp_prefix, DEFAULT_MAX_UPLOAD_BYTES);
}

/// Register Control Panel routes under `cp_prefix` with an explicit `config.media.max_upload_bytes`
/// ceiling wired into `LimitUploads`.
pub fn cp_routes_with_upload_limit(
    route: &mut Router,
    cp_prefix: &str,
    max_upload_bytes: u64,
) {
    let upload_limit = LimitUploads::bytes(effective_upload_limit_bytes(max_upload_bytes));
    route.prefix(cp_prefix).group(|route| {
        route.get("/favicon.svg", cp_shared::serve_favicon);
        route.get("/csrf", cp_auth::csrf_cookie);

        // Authenticated non-Inertia CP endpoints (JSON APIs, asset file streaming, autosave,
        // Live Preview iframe, SSE chat, and downloads). Mounted outside `HandleInertiaRequests`
        // so thumbnails, command-palette keystrokes, and autosaves skip 7–9 wasted shared-prop
        // SQL/Git/asset queries while preserving `JsonErrorEnvelope::cp()`, `CpAuthenticate`,
        // session/CSRF middleware, and exact RBAC `RequirePermission` guards.
        route
            .middleware(CpOriginGuard)
            .middleware(JsonErrorEnvelope::cp())
            .middleware(CpAuthenticate)
            .group(|route| {
                route.get("/api/search", cp_search::search);
                route.get("/api/relations/entries", cp_entries::search_relations);
                route.get("/api/relations/terms", cp_taxonomies::search_relations);

                // Built-in AI Editorial & Multimodal Media Actions (`R8.1` Wave 3, `T10.3`, `T10.4`).
                route.post(
                    "/api/ai/entries/{collection}/{id}/seo",
                    cp_ai_actions::entry_seo,
                );
                route.post(
                    "/api/ai/entries/{collection}/seo/bulk",
                    cp_ai_actions::entry_seo_bulk,
                );
                route.post(
                    "/api/ai/entries/{collection}/{id}/translate/{target_site}",
                    cp_ai_actions::entry_translate,
                );
                route.post(
                    "/api/ai/entries/{collection}/translate/bulk",
                    cp_ai_actions::entry_translate_bulk,
                );
                route.post(
                    "/api/ai/entries/{collection}/{id}/classify",
                    cp_ai_actions::entry_classify,
                );
                route.post(
                    "/api/ai/entries/{collection}/{id}/narrate",
                    cp_ai_actions::entry_narrate,
                );
                route.post("/api/ai/assets/alt-text", cp_ai_actions::asset_alt_text);
                route.post(
                    "/api/ai/assets/alt-text/bulk",
                    cp_ai_actions::asset_alt_text_bulk,
                );
                route.post("/api/ai/assets/transcribe", cp_ai_actions::asset_transcribe);
                route.post("/api/ai/assets/generate", cp_ai_actions::asset_generate);

                // Built-in AI Studio Conversations, Streaming, Approvals & Durable Tasks (`R8.1` Wave 5).
                route.get("/api/ai/conversations", cp_ai_studio::list_conversations);
                route.get("/api/ai/conversations/{id}", cp_ai_studio::show_conversation);
                route.delete(
                    "/api/ai/conversations/{id}",
                    cp_ai_studio::delete_conversation,
                );
                route.post("/api/ai/chat", cp_ai_studio::chat);
                route.post(
                    "/api/ai/conversations/{id}/approvals",
                    cp_ai_studio::resume_approvals,
                );
                route.post("/api/ai/tasks", cp_ai_studio::start_task);
                route.get("/api/ai/tasks/{task_id}", cp_ai_studio::show_task);
                route.post("/api/ai/tasks/{task_id}/decide", cp_ai_studio::decide_task);

                // Split-Screen Live Preview (`T5.2`).
                route.post("/preview/session", cp_preview::create_session);
                route.post("/preview/{token}", cp_preview::render_draft);
                route.get("/preview/{token}", cp_preview::show);
                route.delete("/preview/{token}", cp_preview::destroy_session);

                // Drafts vs. Revisions Manager & Provisional Auto-Save (`T5.5`).
                route.get("/entries/{id}/revisions", cp_revisions::index);
                route.put("/entries/{id}/autosave", cp_revisions::upsert_autosave);
                route.delete("/entries/{id}/autosave", cp_revisions::discard_autosave);

                // Authenticated raw/download/SVG-sandboxed CP asset file streaming.
                route
                    .get("/assets/file/{*path}", cp_assets::serve_file)
                    .middleware(
                        RequirePermission::new("assets.view")
                            .or_permissions(&["assets.upload", "assets.edit", "assets.manage"])
                            .resource("Assets")
                            .permission_label("view assets")
                            .locked_section("assets"),
                    );

                // Git JSON file diff endpoint.
                route
                    .get("/git/diff", cp_git::diff)
                    .middleware(
                        RequirePermission::new("git.view")
                            .or_permissions(&[
                                "git.commit",
                                "git.push",
                                "git.manage",
                                "settings.manage",
                            ])
                            .resource("Git")
                            .permission_label("view Git status and history")
                            .locked_section("git"),
                    );

                // Form submission file downloads & CSV/JSON exports.
                route
                    .middleware(
                        RequirePermission::new("submissions.export")
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("export submissions")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.get(
                            "/forms/{handle}/submissions/export.csv",
                            cp_form_submissions::export_csv,
                        );
                        route.get(
                            "/forms/{handle}/submissions/export.json",
                            cp_form_submissions::export_json,
                        );
                    });
                route
                    .get(
                        "/forms/{handle}/submissions/{id}/files/{file_id}",
                        cp_form_submissions::download_file,
                    )
                    .middleware(
                        RequirePermission::new("submissions.view")
                            .or_permissions(cp_forms::SUBMISSIONS_VIEW_PERMISSIONS)
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("view submissions")
                            .locked_section("forms"),
                    );
            });

        route
            .middleware(CpOriginGuard)
            .middleware(JsonErrorEnvelope::cp())
            .middleware(inertia::middleware(HandleInertiaRequests))
            .middleware(CpEncryptHistory)
            .group(|route| {
            // Guest-only auth & first-run setup routes.
            route.middleware(CpRedirectIfAuthenticated).group(|route| {
                route.get("/login", cp_auth::show_login);
                route.post("/login", cp_auth::login);
                route.get("/setup", cp_auth::show_setup);
                route
                    .post("/setup", cp_auth::store_setup)
                    .middleware(cp_auth::CpSetupGuard)
                    .precognitive();
            });

            // Authenticated Control Panel Inertia routes.
            route.middleware(CpAuthenticate).group(|route| {
                route.get("/", cp_dashboard::index);
                route.post("/logout", cp_auth::logout);
                route.post("/site", cp_sites::switch_site);
                route.post("/sites/switch", cp_sites::switch_site);
                route
                    .post("/api/taxonomies/{handle}/terms", cp_taxonomies::store_term)
                    .precognitive();

                // Drafts vs. Revisions restore (`T5.5`).
                route.post(
                    "/entries/{id}/revisions/{rev_id}/restore",
                    cp_revisions::restore,
                );

                // Multi-Site Localization & Origin Drift Acknowledgement (`T5.8`).
                route.post(
                    "/entries/{id}/localize/{target_site}",
                    cp_sites::localize_entry,
                );
                route.post(
                    "/entries/{id}/localization/acknowledge",
                    cp_sites::acknowledge_localization,
                );

                // Durable Editorial Approval & Scheduled Publishing Workflows (`T5.4`).
                route.post(
                    "/collections/{handle}/entries/{id}/publish",
                    cp_workflows::publish_now,
                );
                route.post(
                    "/collections/{handle}/entries/{id}/schedule",
                    cp_workflows::schedule_entry,
                );
                route.post(
                    "/collections/{handle}/entries/{id}/draft",
                    cp_workflows::revert_to_draft,
                );
                route.post(
                    "/collections/{handle}/entries/{id}/submit-review",
                    cp_workflows::submit_for_review,
                );
                route.post("/reviews/{id}/decide", cp_workflows::decide_review);
                route.post("/workflows/{run_id}/retry", cp_workflows::retry_run);

                // Collections, Entry Editor & Structured Trees (`T4.5`, `T4.6`, `T4.7`, `T4.9`).
                route.get("/collections", cp_collections::index);
                route
                    .post("/collections", cp_collections::store)
                    .precognitive()
                    .middleware(
                        RequirePermission::new("collections.manage")
                            .or_permissions(&["blueprints.manage", "settings.manage"])
                            .resource("Collections")
                            .permission_label("create collections")
                            .locked_section("collections"),
                    );
                route.get("/collections/{handle}", cp_entries::index);
                route.post("/collections/{handle}/bulk", cp_entries::bulk);
                route.get("/collections/{handle}/tree", cp_entries::tree);
                route.put("/collections/{handle}/tree", cp_entries::update_tree);
                route.get("/collections/{handle}/create", cp_entries::create);
                route.post("/collections/{handle}", cp_entries::store).precognitive();
                route.get("/collections/{handle}/entries/{id}", cp_entries::edit);
                route
                    .put("/collections/{handle}/entries/{id}", cp_entries::update)
                    .precognitive();
                route.delete("/collections/{handle}/entries/{id}", cp_entries::destroy);

                // Taxonomies (`T4.5`).
                route.get("/taxonomies", cp_taxonomy_settings::index);
                route.post("/taxonomies", cp_taxonomy_settings::store).precognitive();
                route.get("/taxonomies/{handle}", cp_taxonomies::index);
                route.put("/taxonomies/{handle}", cp_taxonomy_settings::update).precognitive();
                route.delete("/taxonomies/{handle}", cp_taxonomy_settings::destroy);
                route.post("/taxonomies/{handle}/bulk", cp_terms::bulk);
                route.get("/taxonomies/{handle}/terms/{slug}", cp_terms::edit);
                route.put("/taxonomies/{handle}/terms/{slug}", cp_terms::update);

                // Navigations (`T4.9`).
                route.get("/navigations", cp_navigations::index);
                route.get("/navigations/{handle}", cp_navigations::edit);
                route.put("/navigations/{handle}", cp_navigations::update);

                // Asset Manager, Media Picker & Focal Point Editor (`T4.10`).
                route
                    .get("/assets", cp_assets::index)
                    .middleware(
                        RequirePermission::new("assets.view")
                            .or_permissions(&["assets.upload", "assets.edit", "assets.manage"])
                            .resource("Assets")
                            .permission_label("view assets")
                            .locked_section("assets"),
                    );
                route
                    .post("/assets/upload", cp_assets::upload)
                    .middleware(upload_limit)
                    .middleware(
                        RequirePermission::new("assets.upload")
                            .or_permissions(&["assets.manage"])
                            .resource("Assets")
                            .permission_label("upload assets")
                            .locked_section("assets"),
                    );
                route
                    .post("/assets/crop", cp_assets::crop)
                    .middleware(
                        RequirePermission::new("assets.upload")
                            .or_permissions(&["assets.manage"])
                            .resource("Assets")
                            .permission_label("crop assets")
                            .locked_section("assets"),
                    );
                route
                    .post("/assets/folders", cp_assets::create_folder)
                    .precognitive()
                    .middleware(
                        RequirePermission::new("assets.upload")
                            .or_permissions(&["assets.manage"])
                            .resource("Assets")
                            .permission_label("create asset folders")
                            .locked_section("assets"),
                    );
                route
                    .put("/assets/meta", cp_assets::update_meta)
                    .middleware(
                        RequirePermission::new("assets.edit")
                            .or_permissions(&["assets.manage"])
                            .resource("Assets")
                            .permission_label("edit asset metadata")
                            .locked_section("assets"),
                    );
                route
                    .delete("/assets", cp_assets::destroy)
                    .middleware(
                        RequirePermission::new("assets.delete")
                            .or_permissions(&["assets.manage"])
                            .resource("Assets")
                            .permission_label("delete assets")
                            .locked_section("assets"),
                    );

                // Globals (`T4.11`, handle-scoped RBAC enforced inside handlers).
                route.get("/globals", cp_globals::index);
                route.get("/globals/{handle}", cp_globals::edit);
                route.put("/globals/{handle}", cp_globals::update);

                // Forms Engine, Visual Form Builder, Connect, Settings & Live Submissions (`T11.6`–`T11.8`).
                // Handle-scoped RBAC is enforced inside `cp_forms::index` so users with scoped
                // permissions like `forms.view:<handle>` or `submissions.view:<handle>` can list
                // their permitted forms cleanly.
                route.get("/forms", cp_forms::index);
                route
                    .post("/forms", cp_forms::store)
                    .middleware(
                        RequirePermission::new("forms.manage")
                            .resource("Forms")
                            .permission_label("manage forms")
                            .locked_section("forms"),
                    );
                route
                    .middleware(
                        RequirePermission::new("forms.view")
                            .or_permissions(cp_forms::FORMS_CONFIG_VIEW_PERMISSIONS)
                            .scope_param("handle")
                            .resource("Forms")
                            .permission_label("view forms")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.get("/forms/{handle}/builder", cp_forms::builder);
                        route.post(
                            "/forms/{handle}/blueprint/preview",
                            cp_forms::preview_blueprint,
                        );
                        route.get("/forms/{handle}/connect", cp_forms::connect);
                        route.get("/forms/{handle}/settings", cp_forms::settings);
                    });
                route
                    .middleware(
                        RequirePermission::new("forms.manage")
                            .scope_param("handle")
                            .resource("Forms")
                            .permission_label("manage forms")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.put("/forms/{handle}/blueprint", cp_forms::update_blueprint);
                        route.put("/forms/{handle}/connect", cp_forms::update_connect);
                        route.post("/forms/{handle}/connect/test", cp_forms::test_connect);
                        route.put("/forms/{handle}/settings", cp_forms::update_settings);
                        route.post("/forms/{handle}/duplicate", cp_forms::duplicate);
                        route.delete("/forms/{handle}", cp_forms::destroy);
                    });

                // Form Submissions Inbox (`.live()`), Spam Rescue & Detail Slideout (`T11.8`).
                route
                    .middleware(
                        RequirePermission::new("submissions.delete")
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("delete submissions")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.delete(
                            "/forms/{handle}/submissions/spam",
                            cp_form_submissions::empty_spam,
                        );
                        route.delete(
                            "/forms/{handle}/submissions/{id}",
                            cp_form_submissions::destroy,
                        );
                    });
                route
                    .post("/forms/{handle}/submissions/bulk", cp_form_submissions::bulk)
                    .middleware(
                        RequirePermission::new("submissions.manage")
                            .or_permissions(&["submissions.delete"])
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("manage submissions")
                            .locked_section("forms"),
                    );
                route
                    .middleware(
                        RequirePermission::new("submissions.manage")
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("manage submissions")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.put(
                            "/forms/{handle}/submissions/{id}/status",
                            cp_form_submissions::update_status,
                        );
                        route.post(
                            "/forms/{handle}/submissions/{id}/rescue",
                            cp_form_submissions::rescue,
                        );
                        route.post(
                            "/forms/{handle}/submissions/{id}/notes",
                            cp_form_submissions::add_note,
                        );
                        route.post(
                            "/forms/{handle}/deliveries/{delivery_id}/retry",
                            cp_form_submissions::retry_delivery,
                        );
                    });
                route
                    .middleware(
                        RequirePermission::new("submissions.view")
                            .or_permissions(cp_forms::SUBMISSIONS_VIEW_PERMISSIONS)
                            .scope_param("handle")
                            .resource("Submissions")
                            .permission_label("view submissions")
                            .locked_section("forms"),
                    )
                    .group(|route| {
                        route.get("/forms/{handle}/submissions", cp_form_submissions::index);
                        route.get(
                            "/forms/{handle}/submissions/{id}",
                            cp_form_submissions::show,
                        );
                    });

                // Blueprint Visual Builder, Fieldsets & Global Blocks (`T4.11`).
                route
                    .middleware(
                        RequirePermission::new("blueprints.manage")
                            .resource("Blueprints")
                            .permission_label("manage blueprints")
                            .locked_section("blueprints"),
                    )
                    .group(|route| {
                        route.get("/blueprints", cp_blueprints::index);
                        route.post("/blueprints", cp_blueprints::store).precognitive();
                        route.post("/blueprints/preview", cp_blueprints::preview);
                        route.get("/blueprints/{*key}", cp_blueprints::edit);
                        route.put("/blueprints/{*key}", cp_blueprints::update).precognitive();
                    });

                // Git Status, Safe Commit, Remote Push & Recovery (`T5.6`, `T9.5`).
                route
                    .get("/git", cp_git::index)
                    .middleware(
                        RequirePermission::new("git.view")
                            .or_permissions(&[
                                "git.commit",
                                "git.push",
                                "git.manage",
                                "settings.manage",
                            ])
                            .resource("Git")
                            .permission_label("view Git status and history")
                            .locked_section("git"),
                    );
                route
                    .post("/git/commit", cp_git::commit)
                    .middleware(
                        RequirePermission::new("git.commit")
                            .or_permissions(&["git.manage", "settings.manage"])
                            .resource("Git")
                            .permission_label("commit flat-file changes")
                            .locked_section("git"),
                    );
                route
                    .middleware(
                        RequirePermission::new("git.push")
                            .or_permissions(&["git.manage", "settings.manage"])
                            .resource("Git")
                            .permission_label("push commits to remote")
                            .locked_section("git"),
                    )
                    .group(|route| {
                        route.post("/git/push", cp_git::push);
                        route.post("/git/fetch", cp_git::fetch);
                        route.post("/git/conflict/push-branch", cp_git::conflict_push_branch);
                        route.post("/git/sync/{run_id}/retry", cp_git::retry_sync);
                    });
                route
                    .post("/git/test-connection", cp_git::test_connection)
                    .middleware(
                        RequirePermission::new("git.manage")
                            .or_permissions(&["settings.manage"])
                            .resource("Git")
                            .permission_label("test Git remote connection")
                            .locked_section("settings"),
                    );

                // AI / MCP Activity Log, Draft Approval Inbox & Token Manager (`T5.7`).
                route
                    .get("/ai-inbox", cp_ai_inbox::index)
                    .middleware(
                        RequirePermission::new("ai.view")
                            .or_permissions(&[
                                "ai.manage",
                                "mcp.view",
                                "mcp.manage",
                                "reviews.view",
                                "reviews.approve",
                                "reviews.manage",
                                "settings.manage",
                                "entries.publish",
                            ])
                            .resource("AI / MCP Inbox")
                            .permission_label("view the AI / MCP Inbox")
                            .locked_section("ai-inbox"),
                    );
                route.post("/ai/reviews/{id}/approve", cp_ai_inbox::approve_review);
                route.post("/ai/reviews/{id}/reject", cp_ai_inbox::reject_review);
                route.post(
                    "/ai/proposals/approve-all",
                    cp_ai_inbox::approve_all_proposals,
                );
                route.post(
                    "/ai/proposals/{id}/approve",
                    cp_ai_inbox::approve_proposal,
                );
                route.post(
                    "/ai/proposals/{id}/reject",
                    cp_ai_inbox::reject_proposal,
                );
                route.post(
                    "/ai/workflows/{run_id}/cancel",
                    cp_ai_inbox::cancel_workflow,
                );

                route
                    .middleware(
                        RequirePermission::new("mcp.manage")
                            .or_permissions(&["settings.manage"])
                            .resource("MCP Tokens")
                            .permission_label("manage MCP access tokens")
                            .locked_section("settings"),
                    )
                    .group(|route| {
                        route.get("/settings/tokens", cp_ai_inbox::tokens_index);
                        route.post("/settings/tokens", cp_ai_inbox::tokens_store).precognitive();
                        route.delete("/settings/tokens/{id}", cp_ai_inbox::tokens_destroy);
                        route.put("/settings/tokens/policy", cp_ai_inbox::tokens_update_policy);
                    });

                route
                    .middleware(
                        RequirePermission::new("git.manage")
                            .or_permissions(&["settings.manage"])
                            .resource("Git Settings")
                            .permission_label("manage Git remote and automation settings")
                            .locked_section("settings"),
                    )
                    .group(|route| {
                        route.get("/settings/git", cp_settings::git_index);
                        route
                            .put("/settings/git", cp_settings::git_update)
                            .precognitive();
                    });

                // Brand Settings, Validation & Search Maintenance (`T4.11`).
                route
                    .middleware(
                        RequirePermission::new("settings.manage")
                            .resource("Settings")
                            .permission_label("manage settings")
                            .locked_section("settings"),
                    )
                    .group(|route| {
                        route.get("/settings", cp_settings::index);
                        route.put("/settings", cp_settings::update).precognitive();
                        route.get("/settings/ai", cp_settings::ai_index);
                        route.put("/settings/ai", cp_settings::ai_update).precognitive();
                        route.post("/settings/validate", cp_settings::validate_project);
                        route.post("/settings/reindex", cp_settings::reindex_search);
                    });
            });
        });
    });
}

/// Convenience wrapper mounting default `/cp` Control Panel routes (kept for compatibility).
pub fn routes(route: &mut Router) {
    cp_routes(route, "/cp");
}
