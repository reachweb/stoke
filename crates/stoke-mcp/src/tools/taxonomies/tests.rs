use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::auth::{McpAuditRecord, McpCallerContext, McpPolicy};
use crate::error::{
    BLUEPRINT_VALIDATION_FAILED, BROKEN_REFERENCE, CONFLICT_ETAG_MISMATCH, DRAFT_POLICY_ENFORCED,
    NOT_FOUND, PATH_TRAVERSAL_BLOCKED, UNAUTHORIZED_SCOPE,
};
use crate::server::StokeMcpServer;
use crate::tools::map_store_error;
use crate::tools::test_support::{
    FixtureWorkspace, build_rich_fixture, call_tool_via_mcp, write_fixture_file,
};
use stoke_core::store::StoreError;

const RUST_TERM: &str = "content/taxonomies/tags/rust.yaml";
const HELLO_ENTRY: &str = "content/collections/articles/hello-stoke.md";
const ARTICLE_BLUEPRINT: &str = "blueprints/collections/articles/article.yaml";

async fn ok(server: &StokeMcpServer, tool: &str, args: Value) -> Value {
    let (is_err, payload) = call_tool_via_mcp(server.clone(), tool, args).await;
    assert!(!is_err, "{tool} failed: {payload}");
    payload
}

/// Calls a tool that has to fail with `code` and returns its error body.
async fn refused(server: &StokeMcpServer, tool: &str, args: Value, code: &str) -> Value {
    let (is_err, payload) = call_tool_via_mcp(server.clone(), tool, args.clone()).await;
    assert!(is_err, "{tool} {args} should have failed: {payload}");
    assert_eq!(payload["error"]["code"], code, "{tool} {args}: {payload}");
    payload["error"].clone()
}

fn read(fx: &FixtureWorkspace, rel: &str) -> String {
    fs::read_to_string(fx.dir.path().join(rel)).unwrap_or_else(|err| panic!("read {rel}: {err}"))
}

/// Every content and schema file, to prove that a refused or no-op call wrote nothing.
fn snapshot(fx: &FixtureWorkspace) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for item in fs::read_dir(dir).expect("read dir") {
            let path = item.expect("dir entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).expect("inside root");
                out.insert(
                    rel.to_string_lossy().into_owned(),
                    fs::read(&path).expect("read file"),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    for dir in ["content", "blueprints"] {
        walk(fx.dir.path(), &fx.dir.path().join(dir), &mut out);
    }
    out
}

/// The rich fixture plus a Blueprint for tags.
async fn fixture(policy: McpPolicy) -> FixtureWorkspace {
    let fx = build_rich_fixture(policy).await;
    write_fixture_file(
        fx.dir.path(),
        "blueprints/taxonomies/tags/term.yaml",
        r"
handle: term
title: Tag
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: description
        display: Description
        type: textarea
      - handle: homepage
        display: Homepage
        type: text
        validate:
          - rule: url
      - handle: intro
        display: Intro
        type: aesop
",
    );
    reload(&fx).await;
    fx
}

async fn reload(fx: &FixtureWorkspace) {
    fx.server
        .content_store()
        .reload_full()
        .await
        .expect("reload fixture");
}

fn caller(scopes: &[&str], draft_only: bool) -> McpCallerContext {
    let scopes = scopes.iter().map(|s| (*s).to_owned()).collect();
    McpCallerContext::from_token(7, Some(3), "mcp_token:7", scopes, draft_only)
}

fn last_audit(fx: &FixtureWorkspace) -> McpAuditRecord {
    fx.audit_sink.snapshot().pop().expect("audit record")
}

fn slugs(payload: &Value) -> Vec<&str> {
    payload["terms"]
        .as_array()
        .expect("terms array")
        .iter()
        .map(|t| t["slug"].as_str().expect("slug"))
        .collect()
}

#[tokio::test]
async fn query_terms_searches_filters_sorts_and_paginates() {
    let fx = fixture(McpPolicy::default()).await;
    for (slug, title) in [("cms", "CMS"), ("web", "Web"), ("rustic", "Rustic design")] {
        let args = json!({ "taxonomy": "tags", "slug": slug, "title": title });
        ok(&fx.server, "upsert_term", args).await;
    }

    let all = ok(&fx.server, "query_terms", json!({ "taxonomy": "tags" })).await;
    assert_eq!(all["total"], 4);
    assert_eq!(all["site"], "default");
    assert_eq!(slugs(&all), ["cms", "rust", "rustic", "web"]);
    let rust = &all["terms"][1];
    assert_eq!(rust["id"], "term_rust");
    assert_eq!(rust["entry_count"], 1);
    assert_eq!(rust["uri"], "/tags/rust");
    assert_eq!(rust["blueprint"], "taxonomies/tags/term");

    let page = json!({ "taxonomy": "tags", "limit": 2, "offset": 1, "sort_dir": "desc" });
    let page = ok(&fx.server, "query_terms", page).await;
    assert_eq!(page["total"], 4);
    assert_eq!(slugs(&page), ["rustic", "rust"]);

    for (args, expected) in [
        (json!({ "search": "RUST", "sort_by": "entry_count" }), vec!["rust", "rustic"]),
        (json!({ "usage": "used" }), vec!["rust"]),
        (
            json!({ "usage": "unused", "sort_by": "slug", "sort_dir": "desc" }),
            vec!["web", "rustic", "cms"],
        ),
    ] {
        let mut args = args;
        args["taxonomy"] = json!("tags");
        assert_eq!(slugs(&ok(&fx.server, "query_terms", args).await), expected);
    }

    let missing = json!({ "taxonomy": "nope" });
    let missing = refused(&fx.server, "query_terms", missing, NOT_FOUND).await;
    assert!(missing["message"].as_str().unwrap().contains("[tags]"));
    let site = json!({ "taxonomy": "tags", "site": "nope" });
    refused(&fx.server, "query_terms", site, NOT_FOUND).await;
}

#[tokio::test]
async fn get_term_returns_data_etag_backlinks_and_the_served_uri() {
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({ "taxonomy": "tags", "slug": "rust" });
    let got = ok(&fx.server, "get_term", args.clone()).await;
    let on_disk = blake3::hash(read(&fx, RUST_TERM).as_bytes()).to_hex().to_string();
    assert_eq!(got["term"]["etag"], on_disk);
    assert_eq!(got["term"]["data"]["title"], "Rust");
    assert_eq!(got["term"]["taxonomy"], "tags");
    assert_eq!(got["backlinks"], json!(["art_hello"]));
    assert_eq!(got["slug_locked"], true);
    assert_eq!(
        got["schema_resource"],
        "stoke://blueprints/taxonomies/tags/term/schema.json"
    );

    // Without a route, terms are served at /{handle}/{slug}.
    let clear = json!({ "handle": "tags", "route": "" });
    ok(&fx.server, "create_taxonomy", clear).await;
    assert!(!read(&fx, "content/taxonomies/tags/taxonomy.yaml").contains("route"));
    let got = ok(&fx.server, "get_term", args).await;
    assert_eq!(got["term"]["uri"], "/tags/rust");

    let missing = json!({ "taxonomy": "tags", "slug": "nope" });
    refused(&fx.server, "get_term", missing, NOT_FOUND).await;
}

#[tokio::test]
async fn create_taxonomy_links_collections_then_updates_only_what_it_gets() {
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({ "handle": "industries", "title": "Industries", "collections": ["pages"] });
    let created = ok(&fx.server, "create_taxonomy", args).await;
    assert_eq!(created["created"], true);
    assert_eq!(created["route"], Value::Null);
    assert_eq!(created["effective_route"], "/industries/{slug}");
    assert_eq!(created["collections"], json!(["pages"]));
    assert_eq!(created["blueprint_fields_added"], json!(["pages"]));
    let page_blueprint = "blueprints/collections/pages/page.yaml";
    assert!(read(&fx, page_blueprint).contains("handle: industries"));

    let record = last_audit(&fx);
    assert_eq!(json!(record.changed_files), created["changed_files"]);
    assert_eq!(record.changed_files.len(), 3);
    for file in &record.changed_files {
        assert!(record.diff_summary.as_deref().unwrap().contains(file.as_str()));
    }
    assert_eq!(record.action, "mcp.tool.create_taxonomy");
    assert_eq!(record.outcome, "ok");
    assert_eq!(record.before_hash, None);
    assert_eq!(record.after_hash.as_deref(), created["etag"].as_str());
    assert_eq!(
        record.target_path.as_deref(),
        Some("content/taxonomies/industries/taxonomy.yaml")
    );

    // Partial update: the title and the links stay.
    let args = json!({
        "handle": "industries", "route": "/sectors/{slug}", "expected_etag": created["etag"]
    });
    let updated = ok(&fx.server, "create_taxonomy", args).await;
    assert_eq!(updated["created"], false);
    assert_eq!(updated["title"], "Industries");
    assert_eq!(updated["route"], "/sectors/{slug}");
    assert_eq!(updated["collections"], json!(["pages"]));
    assert_eq!(
        updated["changed_files"],
        json!(["content/taxonomies/industries/taxonomy.yaml"])
    );

    // Saving the same values again writes nothing.
    let before = snapshot(&fx);
    let args = json!({
        "handle": "industries", "title": "Industries", "route": "/sectors/{slug}",
        "collections": ["pages"]
    });
    let same = ok(&fx.server, "create_taxonomy", args).await;
    assert_eq!(same["changed_files"], json!([]));
    assert_eq!(same["etag"], updated["etag"]);
    assert!(last_audit(&fx).changed_files.is_empty());
    let stale = json!({ "handle": "industries", "title": "X", "expected_etag": created["etag"] });
    refused(&fx.server, "create_taxonomy", stale, CONFLICT_ETAG_MISMATCH).await;
    assert_eq!(snapshot(&fx), before);

    // Unlinking keeps the field that was added.
    let args = json!({ "handle": "industries", "collections": [] });
    let unlinked = ok(&fx.server, "create_taxonomy", args).await;
    assert_eq!(unlinked["collections"], json!([]));
    assert!(read(&fx, page_blueprint).contains("handle: industries"));
}

#[tokio::test]
async fn create_taxonomy_refuses_bad_input_without_writing() {
    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);
    for (args, field) in [
        (json!({ "handle": "topics" }), "title"),
        (json!({ "handle": "Bad-Handle", "title": "Bad" }), "handle"),
        (json!({ "handle": "topics", "title": "T", "route": "/t/{year}" }), "route"),
        (json!({ "handle": "topics", "title": "T", "collections": ["nope"] }), "collections"),
    ] {
        let err = refused(&fx.server, "create_taxonomy", args, BLUEPRINT_VALIDATION_FAILED).await;
        assert_eq!(err["details"][0]["field_path"], field, "{err}");
        let hint = err["details"][0]["fix_hint"].as_str().unwrap();
        assert!(!hint.is_empty(), "{err}");
        assert!(field != "collections" || hint.contains("[articles, pages]"), "{err}");
    }
    let etag = json!({ "handle": "topics", "title": "T", "expected_etag": "abc" });
    refused(&fx.server, "create_taxonomy", etag, NOT_FOUND).await;
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn delete_taxonomy_reports_blockers_then_deletes_terms_and_links() {
    let fx = fixture(McpPolicy::default()).await;
    // Target the taxonomy explicitly, so the Blueprint field blocks the delete too.
    let blueprint = read(&fx, ARTICLE_BLUEPRINT).replace("taxonomy: tags", "taxonomies: [tags]");
    write_fixture_file(fx.dir.path(), ARTICLE_BLUEPRINT, &blueprint);
    reload(&fx).await;

    let before = snapshot(&fx);
    let args = json!({ "handle": "tags" });
    let err = refused(&fx.server, "delete_taxonomy", args, BROKEN_REFERENCE).await;
    let blockers: Vec<&str> = err["details"]
        .as_array()
        .expect("details")
        .iter()
        .map(|d| d["actual"].as_str().expect("actual"))
        .collect();
    assert_eq!(blockers, ["collections/articles/article:tags", "art_hello"]);
    assert_eq!(snapshot(&fx), before);

    let args = json!({ "handle": "topics", "title": "Topics" });
    let created = ok(&fx.server, "create_taxonomy", args).await;
    let args = json!({ "taxonomy": "topics", "slug": "ai", "title": "AI" });
    ok(&fx.server, "upsert_term", args).await;
    let stale = json!({ "handle": "topics", "expected_etag": "0000" });
    refused(&fx.server, "delete_taxonomy", stale, CONFLICT_ETAG_MISMATCH).await;
    let args = json!({ "handle": "topics", "expected_etag": created["etag"] });
    let deleted = ok(&fx.server, "delete_taxonomy", args).await;
    assert_eq!(deleted["deleted_terms"], 1);
    let record = last_audit(&fx);
    assert_eq!(record.outcome, "ok");
    assert_eq!(record.before_hash.as_deref(), created["etag"].as_str());
    let mut files = record.changed_files.clone();
    files.sort();
    assert_eq!(
        files,
        ["content/taxonomies/topics/ai.yaml", "content/taxonomies/topics/taxonomy.yaml"]
    );
    assert!(record.diff_summary.as_deref().unwrap().contains(&files[0]));
    assert_eq!(snapshot(&fx), before);
    assert!(!fx.dir.path().join("content/taxonomies/topics").exists());
    refused(&fx.server, "delete_taxonomy", json!({ "handle": "topics" }), NOT_FOUND).await;
}

#[tokio::test]
async fn upsert_term_creates_updates_partially_and_skips_no_op_writes() {
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({
        "taxonomy": "tags", "slug": "cms", "title": "CMS",
        "data": { "description": "Content systems", "homepage": "https://example.com" }
    });
    let created = ok(&fx.server, "upsert_term", args).await;
    assert_eq!(created["created"], true);
    assert_eq!(created["uri"], "/tags/cms");
    assert_eq!(created["source_path"], "content/taxonomies/tags/cms.yaml");

    let args = json!({
        "taxonomy": "tags", "slug": "cms", "expected_etag": created["etag"],
        "data": { "description": "Tools for editors", "homepage": null }
    });
    let updated = ok(&fx.server, "upsert_term", args).await;
    assert_eq!(updated["created"], false);
    assert_eq!(updated["changed"], true);
    assert_eq!(updated["title"], "CMS");
    let record = fx.audit_sink.snapshot().pop().expect("audit record");
    assert_eq!(record.before_hash.as_deref(), created["etag"].as_str());
    assert_eq!(record.after_hash.as_deref(), updated["etag"].as_str());
    let get = json!({ "taxonomy": "tags", "slug": "cms" });
    let term = ok(&fx.server, "get_term", get).await;
    assert_eq!(
        term["term"]["data"],
        json!({ "title": "CMS", "description": "Tools for editors" })
    );

    // Markdown is accepted for an `aesop` field, as in upsert_entry.
    let args = json!({
        "taxonomy": "tags", "slug": "docs", "title": "Docs",
        "data": { "intro": "## Heading\n\nText." }
    });
    ok(&fx.server, "upsert_term", args).await;
    let get = json!({ "taxonomy": "tags", "slug": "docs" });
    let docs = ok(&fx.server, "get_term", get).await;
    assert!(docs["term"]["data"]["intro"].is_array(), "{docs}");

    let before = snapshot(&fx);
    for args in [
        json!({ "taxonomy": "tags", "slug": "cms", "data": term["term"]["data"] }),
        json!({ "taxonomy": "tags", "slug": "docs", "data": docs["term"]["data"] }),
        json!({ "taxonomy": "tags", "slug": "rust", "title": "Rust" }),
        json!({ "taxonomy": "tags", "slug": "rust" }),
    ] {
        assert_eq!(ok(&fx.server, "upsert_term", args).await["changed"], false);
        assert!(last_audit(&fx).changed_files.is_empty());
    }
    let stale = json!({
        "taxonomy": "tags", "slug": "cms", "title": "Stale", "expected_etag": created["etag"]
    });
    refused(&fx.server, "upsert_term", stale, CONFLICT_ETAG_MISMATCH).await;
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn upsert_term_validates_data_and_locks_slugs_in_use() {
    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);

    let bad_url = json!({
        "taxonomy": "tags", "slug": "cms", "title": "CMS", "data": { "homepage": "not a url" }
    });
    let err = refused(&fx.server, "upsert_term", bad_url, BLUEPRINT_VALIDATION_FAILED).await;
    assert_eq!(err["details"][0]["field_path"], "data.homepage");
    assert_eq!(
        err["schema_resource"],
        "stoke://blueprints/taxonomies/tags/term/schema.json"
    );
    for args in [
        json!({ "taxonomy": "tags", "slug": "cms" }),
        json!({ "taxonomy": "tags", "slug": "Bad_Slug", "title": "Bad" }),
        json!({ "taxonomy": "tags", "slug": "cms", "title": "CMS", "data": { "unknown": 1 } }),
        json!({ "taxonomy": "tags", "slug": "rust", "title": "" }),
    ] {
        refused(&fx.server, "upsert_term", args, BLUEPRINT_VALIDATION_FAILED).await;
    }
    let locked = json!({ "taxonomy": "tags", "slug": "rust", "new_slug": "rust-lang" });
    let err = refused(&fx.server, "upsert_term", locked, BLUEPRINT_VALIDATION_FAILED).await;
    let detail = &err["details"][0];
    assert_eq!(detail["rule"], "slug_locked");
    assert_eq!(detail["field_path"], "new_slug");
    assert!(detail["fix_hint"].as_str().unwrap().contains("Leave new_slug out"), "{err}");
    let missing = json!({ "taxonomy": "tags", "slug": "nope", "new_slug": "other" });
    refused(&fx.server, "upsert_term", missing, NOT_FOUND).await;
    let missing = json!({ "taxonomy": "nope", "slug": "a", "title": "A" });
    refused(&fx.server, "upsert_term", missing, NOT_FOUND).await;
    assert_eq!(snapshot(&fx), before);

    // An unused term can be renamed, but not onto another one.
    let cms = json!({ "taxonomy": "tags", "slug": "cms", "title": "CMS" });
    ok(&fx.server, "upsert_term", cms).await;
    let bad = json!({ "taxonomy": "tags", "slug": "cms", "new_slug": "Bad_Slug" });
    let err = refused(&fx.server, "upsert_term", bad, BLUEPRINT_VALIDATION_FAILED).await;
    assert_eq!(err["details"][0]["field_path"], "new_slug");
    let clash = json!({ "taxonomy": "tags", "slug": "cms", "new_slug": "rust" });
    refused(&fx.server, "upsert_term", clash, CONFLICT_ETAG_MISMATCH).await;
    let rename = json!({ "taxonomy": "tags", "slug": "cms", "new_slug": "content" });
    let renamed = ok(&fx.server, "upsert_term", rename).await;
    assert_eq!(renamed["slug"], "content");
    assert_eq!(renamed["id"], "tags:default:content");
    let mut files = last_audit(&fx).changed_files;
    files.sort();
    assert_eq!(
        files,
        ["content/taxonomies/tags/cms.yaml", "content/taxonomies/tags/content.yaml"]
    );
    assert!(!fx.dir.path().join("content/taxonomies/tags/cms.yaml").exists());
}

#[tokio::test]
async fn delete_term_guards_references_and_removes_them_on_request() {
    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);
    for args in [
        json!({ "taxonomy": "tags", "slug": "rust" }),
        json!({ "taxonomy": "tags", "slug": "rust", "remove_links": true }),
    ] {
        let err = refused(&fx.server, "delete_term", args, BROKEN_REFERENCE).await;
        assert_eq!(err["details"][0]["actual"], "art_hello");
        assert!(err["message"].as_str().unwrap().contains("remove_links: true"));
    }
    assert_eq!(snapshot(&fx), before);

    let old_entry_hash = blake3::hash(read(&fx, HELLO_ENTRY).as_bytes()).to_hex().to_string();
    let audits_before = fx.audit_sink.snapshot().len();
    let args = json!({ "taxonomy": "tags", "slug": "rust", "force": true, "remove_links": true });
    let deleted = ok(&fx.server, "delete_term", args).await;
    // One record for the entry under its own path, then one for the term with every file.
    let audits = fx.audit_sink.snapshot().split_off(audits_before);
    assert_eq!(audits.len(), 2);
    assert!(audits.iter().all(|a| a.outcome == "ok" && a.action == "mcp.tool.delete_term"));
    assert_eq!(audits[0].target_path.as_deref(), Some(HELLO_ENTRY));
    assert_eq!(audits[0].before_hash.as_deref(), Some(old_entry_hash.as_str()));
    let entry_hash = blake3::hash(read(&fx, HELLO_ENTRY).as_bytes()).to_hex().to_string();
    assert_eq!(audits[0].after_hash.as_deref(), Some(entry_hash.as_str()));
    assert!(audits[0].changed_files.is_empty());
    assert_eq!(audits[1].target_path.as_deref(), Some(RUST_TERM));
    assert_eq!(audits[1].changed_files, [HELLO_ENTRY, RUST_TERM]);
    assert_eq!(deleted["deleted_id"], "term_rust");
    assert_eq!(deleted["removed_path"], RUST_TERM);
    assert_eq!(deleted["unlinked_entries"], json!(["art_hello"]));
    assert_eq!(deleted["broken_backlinks"], json!([]));
    assert!(!fx.dir.path().join(RUST_TERM).exists());
    let entry = read(&fx, HELLO_ENTRY);
    assert!(!entry.contains("- rust"), "{entry}");
    assert!(entry.contains("Stoke combines flat-file speed"), "{entry}");

    // `force` alone leaves the reference behind and says so.
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({ "taxonomy": "tags", "slug": "rust", "force": true });
    let deleted = ok(&fx.server, "delete_term", args).await;
    assert_eq!(deleted["unlinked_entries"], json!([]));
    assert_eq!(deleted["broken_backlinks"], json!(["art_hello"]));
    assert!(read(&fx, HELLO_ENTRY).contains("- rust"));
}

#[tokio::test]
async fn remove_links_changes_nothing_when_one_entry_would_become_invalid() {
    let fx = fixture(McpPolicy::default()).await;
    // Two entries use the term. A page can lose it, but an article must keep at least one.
    let blueprint = read(&fx, ARTICLE_BLUEPRINT).replace(
        "        config:\n          taxonomy: tags",
        "        required: true\n        config:\n          taxonomies: [tags]",
    );
    write_fixture_file(fx.dir.path(), ARTICLE_BLUEPRINT, &blueprint);
    reload(&fx).await;
    let link = json!({ "handle": "tags", "collections": ["articles", "pages"] });
    ok(&fx.server, "create_taxonomy", link).await;
    let page = json!({
        "id": "aaa_page", "collection": "pages", "slug": "first", "status": "published",
        "data": { "title": "First", "tags": ["rust"] }
    });
    ok(&fx.server, "upsert_entry", page).await;

    let before = snapshot(&fx);
    let args = json!({ "taxonomy": "tags", "slug": "rust", "force": true, "remove_links": true });
    let err = refused(&fx.server, "delete_term", args, BLUEPRINT_VALIDATION_FAILED).await;
    assert!(err["message"].as_str().unwrap().contains("art_hello"), "{err}");
    assert_eq!(
        err["schema_resource"],
        "stoke://blueprints/collections/articles/article/schema.json"
    );
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn scopes_and_draft_only_policy_guard_every_tool() {
    let create = json!({ "handle": "topics", "title": "Topics" });
    let delete_tax = json!({ "handle": "tags" });
    let upsert = json!({ "taxonomy": "tags", "slug": "cms", "title": "CMS" });
    let delete = json!({ "taxonomy": "tags", "slug": "rust", "force": true, "remove_links": true });
    let query = json!({ "taxonomy": "tags" });
    let get = json!({ "taxonomy": "tags", "slug": "rust" });

    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);
    let as_caller = |scopes: &[&str]| fx.server.clone().with_default_caller(caller(scopes, false));

    let reader = as_caller(&["mcp:read", "mcp:publish"]);
    ok(&reader, "query_terms", query.clone()).await;
    ok(&reader, "get_term", get.clone()).await;
    for (tool, args) in [
        ("create_taxonomy", &create),
        ("delete_taxonomy", &delete_tax),
        ("upsert_term", &upsert),
        ("delete_term", &delete),
    ] {
        refused(&reader, tool, args.clone(), UNAUTHORIZED_SCOPE).await;
    }
    // Content rights don't include the schema, and the other way around.
    let writer = as_caller(&["mcp:write", "mcp:publish"]);
    refused(&writer, "create_taxonomy", create.clone(), UNAUTHORIZED_SCOPE).await;
    refused(&writer, "delete_taxonomy", delete_tax.clone(), UNAUTHORIZED_SCOPE).await;
    refused(&writer, "query_terms", query, UNAUTHORIZED_SCOPE).await;
    refused(&writer, "get_term", get, UNAUTHORIZED_SCOPE).await;
    let schema = as_caller(&["mcp:schema", "mcp:publish"]);
    refused(&schema, "upsert_term", upsert.clone(), UNAUTHORIZED_SCOPE).await;
    refused(&schema, "delete_term", delete.clone(), UNAUTHORIZED_SCOPE).await;
    // Changes are live at once, so they need publish rights even without the policy.
    let no_publish = as_caller(&["mcp:schema", "mcp:write"]);
    refused(&no_publish, "create_taxonomy", create.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&no_publish, "upsert_term", upsert.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&no_publish, "delete_term", delete.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&no_publish, "delete_taxonomy", delete_tax.clone(), DRAFT_POLICY_ENFORCED).await;
    // A token's own draft-only flag wins over its publish scope.
    let flagged = caller(&["mcp:schema", "mcp:write", "mcp:publish"], true);
    let flagged = fx.server.clone().with_default_caller(flagged);
    refused(&flagged, "create_taxonomy", create.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&flagged, "upsert_term", upsert.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&flagged, "delete_term", delete.clone(), DRAFT_POLICY_ENFORCED).await;
    refused(&flagged, "delete_taxonomy", delete_tax.clone(), DRAFT_POLICY_ENFORCED).await;
    assert_eq!(snapshot(&fx), before);
    let last = last_audit(&fx);
    assert_eq!(last.outcome, "denied");
    assert!(last.changed_files.is_empty());

    let policy = McpPolicy {
        read_only: false,
        draft_only_policy: true,
        allow_submissions: false,
    };
    let fx = fixture(policy).await;
    let before = snapshot(&fx);
    refused(&fx.server, "create_taxonomy", create, DRAFT_POLICY_ENFORCED).await;
    refused(&fx.server, "upsert_term", upsert, DRAFT_POLICY_ENFORCED).await;
    refused(&fx.server, "delete_term", delete, DRAFT_POLICY_ENFORCED).await;
    refused(&fx.server, "delete_taxonomy", delete_tax, DRAFT_POLICY_ENFORCED).await;
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn path_traversal_is_blocked_in_handles_and_slugs() {
    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);
    for bad in ["../evil", "a/b", "..", "a\\b", "C:evil"] {
        for (tool, args) in [
            ("query_terms", json!({ "taxonomy": bad })),
            ("get_term", json!({ "taxonomy": bad, "slug": "rust" })),
            ("get_term", json!({ "taxonomy": "tags", "slug": bad })),
            ("create_taxonomy", json!({ "handle": bad, "title": "Bad" })),
            ("delete_taxonomy", json!({ "handle": bad })),
            ("upsert_term", json!({ "taxonomy": bad, "slug": "a", "title": "A" })),
            ("upsert_term", json!({ "taxonomy": "tags", "slug": bad, "title": "A" })),
            ("upsert_term", json!({ "taxonomy": "tags", "slug": "rust", "new_slug": bad })),
            ("delete_term", json!({ "taxonomy": bad, "slug": "rust", "force": true })),
            ("delete_term", json!({ "taxonomy": "tags", "slug": bad, "force": true })),
        ] {
            refused(&fx.server, tool, args, PATH_TRAVERSAL_BLOCKED).await;
        }
    }
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn terms_are_separate_on_each_site() {
    let fx = fixture(McpPolicy::default()).await;
    let config = read(&fx, "config/stoke.yaml").replace(
        "    default: true\n",
        "    default: true\n  - handle: fr\n    name: French\n    locale: fr\n    url_prefix: /fr\n    url: https://example.com\n",
    );
    write_fixture_file(fx.dir.path(), "config/stoke.yaml", &config);
    reload(&fx).await;

    let french = json!({ "taxonomy": "tags", "site": "fr", "slug": "rust", "title": "Rouille" });
    let french = ok(&fx.server, "upsert_term", french).await;
    assert_eq!(french["created"], true);
    assert_eq!(french["source_path"], "content/taxonomies/tags/fr/rust.yaml");

    for (site, title, count) in [("default", "Rust", 1), ("fr", "Rouille", 0)] {
        let list = json!({ "taxonomy": "tags", "site": site });
        let list = ok(&fx.server, "query_terms", list).await;
        assert_eq!(list["total"], 1);
        assert_eq!(list["terms"][0]["title"], title);
        assert_eq!(list["terms"][0]["entry_count"], count);
    }

    // Only the French term is unused, so only that one can go without `force`.
    let args = json!({ "taxonomy": "tags", "site": "fr", "slug": "rust" });
    ok(&fx.server, "delete_term", args).await;
    assert!(fx.dir.path().join(RUST_TERM).exists());
    let args = json!({ "taxonomy": "tags", "site": "de", "slug": "rust", "title": "Rost" });
    refused(&fx.server, "upsert_term", args, NOT_FOUND).await;
}

#[tokio::test]
async fn agent_builds_a_taxonomy_and_tags_an_entry_with_a_valid_project() {
    let fx = build_rich_fixture(McpPolicy::default()).await;
    let server = &fx.server;
    let taxonomy = json!({
        "handle": "industries", "title": "Industries", "route": "/industries/{slug}",
        "collections": ["pages"]
    });
    let created = ok(server, "create_taxonomy", taxonomy).await;
    assert_eq!(created["blueprint_fields_added"], json!(["pages"]));
    let term = json!({ "taxonomy": "industries", "slug": "publishing", "title": "Publishing" });
    ok(server, "upsert_term", term).await;
    let entry = json!({
        "collection": "pages", "slug": "for-publishers", "status": "published",
        "data": { "title": "For publishers", "industries": ["publishing"] }
    });
    let entry = ok(server, "upsert_entry", entry).await;

    let tagged = json!({
        "collection": "pages", "taxonomy": [{ "taxonomy": "industries", "term": "publishing" }]
    });
    let tagged = ok(server, "query_entries", tagged).await;
    assert_eq!(tagged["total"], 1);
    assert_eq!(tagged["entries"][0]["id"], entry["id"]);
    let term = json!({ "taxonomy": "industries", "slug": "publishing" });
    assert_eq!(ok(server, "get_term", term).await["backlinks"], json!([entry["id"]]));

    let report = ok(server, "validate_project", json!({ "scope": "all" })).await;
    assert_eq!(report["error_count"], 0, "{report}");
    assert_eq!(report["valid"], true);
}

#[test]
fn new_store_errors_map_to_policy_and_reference_codes() {
    let in_use = StoreError::InUse {
        kind: "term",
        id: "tags:default:rust".to_owned(),
    };
    assert_eq!(map_store_error(in_use, None).code(), BROKEN_REFERENCE);
    let locked = StoreError::EntryNotEditable {
        entry_id: "art_hello".to_owned(),
    };
    let err = map_store_error(locked, None);
    assert_eq!(err.code(), DRAFT_POLICY_ENFORCED);
    assert!(err.body().message.contains("art_hello"));
    let invalid = StoreError::LinksNotRemovable {
        entry_id: "art_hello".to_owned(),
        diagnostics: Vec::new(),
    };
    assert_eq!(map_store_error(invalid, None).code(), BLUEPRINT_VALIDATION_FAILED);
    let inherited = StoreError::TermInherited {
        entry_id: "art_fr".to_owned(),
        origin_id: "art_hello".to_owned(),
    };
    let err = map_store_error(inherited, None);
    assert_eq!(err.code(), BROKEN_REFERENCE);
    assert!(err.body().details[0].fix_hint.contains("art_hello"));
    let changed = StoreError::UsageChanged {
        usage: BTreeMap::from([("rust".to_owned(), 3)]),
    };
    let err = map_store_error(changed, None);
    assert_eq!(err.code(), CONFLICT_ETAG_MISMATCH);
    assert!(err.body().message.contains("rust: 3"));
    let collection = StoreError::CollectionNotEditable {
        collection: "articles".to_owned(),
    };
    assert_eq!(map_store_error(collection, None).code(), UNAUTHORIZED_SCOPE);
}

#[tokio::test]
async fn query_terms_caps_the_page_size() {
    let fx = fixture(McpPolicy::default()).await;
    for n in 0..100 {
        let rel = format!("content/taxonomies/tags/term-{n:03}.yaml");
        write_fixture_file(fx.dir.path(), &rel, &format!("title: Term {n:03}\n"));
    }
    reload(&fx).await;
    for (limit, expected) in [(500, 100), (0, 1)] {
        let args = json!({ "taxonomy": "tags", "limit": limit });
        let page = ok(&fx.server, "query_terms", args).await;
        assert_eq!(page["total"], 101);
        assert_eq!(page["terms"].as_array().unwrap().len(), expected);
    }
}

#[tokio::test]
async fn upsert_term_explains_reserved_data_keys() {
    let fx = fixture(McpPolicy::default()).await;
    let before = snapshot(&fx);
    for slug in ["rust", "cms"] {
        let args = json!({
            "taxonomy": "tags", "slug": slug, "title": "T",
            "data": { "id": "x", "slug": "y", "blueprint": "z", "updated_at": "2026-01-01" }
        });
        let err = refused(&fx.server, "upsert_term", args, BLUEPRINT_VALIDATION_FAILED).await;
        let details = err["details"].as_array().unwrap();
        assert_eq!(details.len(), 4, "{err}");
        assert!(details.iter().all(|d| d["rule"] == "reserved_key"), "{err}");
        assert!(details[1]["fix_hint"].as_str().unwrap().contains("new_slug"), "{err}");
    }

    // The fixture's rust.yaml holds a `slug` key, so what get_term returns can still be sent back.
    let get = json!({ "taxonomy": "tags", "slug": "rust" });
    let data = ok(&fx.server, "get_term", get).await["term"]["data"].clone();
    let args = json!({ "taxonomy": "tags", "slug": "rust", "data": data });
    assert_eq!(ok(&fx.server, "upsert_term", args).await["changed"], false);
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn create_collection_reports_every_file_it_wrote() {
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({ "handle": "guides", "title": "Guides", "structured": true });
    ok(&fx.server, "create_collection", args.clone()).await;
    let files = [
        "content/collections/guides/collection.yaml",
        "content/trees/collections/guides.yaml",
        "blueprints/collections/guides/guides.yaml",
    ];
    assert_eq!(last_audit(&fx).changed_files, files);
    ok(&fx.server, "create_collection", args).await;
    assert!(last_audit(&fx).changed_files.is_empty());
}

#[tokio::test]
async fn globals_terms_and_defaults_block_deletes_and_renames_and_are_named() {
    let fx = fixture(McpPolicy::default()).await;
    write_fixture_file(
        fx.dir.path(),
        "blueprints/globals/site.yaml",
        r"
handle: site
title: Site Settings
sections:
  main:
    display: Main
    fields:
      - handle: site_name
        display: Site Name
        type: text
      - handle: tagline
        display: Tagline
        type: text
      - handle: featured
        display: Featured
        type: terms
        config:
          taxonomies: [topics]
",
    );
    write_fixture_file(fx.dir.path(), "content/taxonomies/topics/taxonomy.yaml", "title: Topics\n");
    write_fixture_file(fx.dir.path(), "content/taxonomies/topics/ai.yaml", "title: AI\n");
    write_fixture_file(
        fx.dir.path(),
        "content/globals/site.yaml",
        "site_name: Stoke\nfeatured:\n  - ai\n",
    );
    // A tag that points to the topic, and a field that starts out with it.
    let topic_field = |default: &str| {
        format!("      - handle: topic\n        display: Topic\n        type: terms\n{default}        config:\n          taxonomies: [topics]\n")
    };
    let tag = "blueprints/taxonomies/tags/term.yaml";
    let blueprint = read(&fx, tag) + &topic_field("");
    write_fixture_file(fx.dir.path(), tag, &blueprint);
    let rust = read(&fx, RUST_TERM) + "topic:\n  - ai\n";
    write_fixture_file(fx.dir.path(), RUST_TERM, &rust);
    let page = "blueprints/collections/pages/page.yaml";
    let blueprint = read(&fx, page).replace(
        "  seo:\n",
        &format!("{}  seo:\n", topic_field("        default:\n          - ai\n")),
    );
    write_fixture_file(fx.dir.path(), page, &blueprint);
    reload(&fx).await;
    let before = snapshot(&fx);

    let get = json!({ "taxonomy": "topics", "slug": "ai" });
    let term = ok(&fx.server, "get_term", get).await;
    let uses = [
        "default:collections/pages/page:topic",
        "global:default/site",
        "term:default/tags/rust",
    ];
    let mut listed: Vec<&str> =
        term["other_uses"].as_array().unwrap().iter().map(|u| u.as_str().unwrap()).collect();
    listed.sort_unstable();
    assert_eq!(listed, uses);
    assert_eq!(term["slug_locked"], true);

    let delete = json!({ "taxonomy": "topics", "slug": "ai", "force": true, "remove_links": true });
    let err = refused(&fx.server, "delete_term", delete, BROKEN_REFERENCE).await;
    let details = err["details"].as_array().unwrap();
    assert_eq!(details.len(), 3, "{err}");
    for (name, tool) in uses.iter().zip(["create_blueprint", "upsert_global", "upsert_term"]) {
        let detail = details.iter().find(|d| d["actual"] == *name).expect("use is named");
        assert!(detail["fix_hint"].as_str().unwrap().contains(tool), "{err}");
    }
    let rename = json!({ "taxonomy": "topics", "slug": "ai", "new_slug": "ml" });
    refused(&fx.server, "upsert_term", rename, BLUEPRINT_VALIDATION_FAILED).await;
    let args = json!({ "handle": "topics" });
    let err = refused(&fx.server, "delete_taxonomy", args, BROKEN_REFERENCE).await;
    assert!(err["message"].as_str().unwrap().contains("3 global(s)"), "{err}");
    let named = err["details"].as_array().unwrap().iter().any(|d| d["actual"] == uses[1]);
    assert!(named, "{err}");
    assert_eq!(snapshot(&fx), before);
}

#[tokio::test]
async fn translations_that_inherit_a_term_count_as_usage() {
    let fx = fixture(McpPolicy::default()).await;
    let config = read(&fx, "config/stoke.yaml").replace(
        "    default: true\n",
        "    default: true\n  - handle: fr\n    name: French\n    locale: fr\n    url_prefix: /fr\n    url: https://example.com\n",
    );
    write_fixture_file(fx.dir.path(), "config/stoke.yaml", &config);
    write_fixture_file(
        fx.dir.path(),
        "content/collections/articles/fr/hello-stoke.md",
        "---\nid: art_fr\nblueprint: collections/articles/article\nslug: hello-stoke\nstatus: published\norigin_id: art_hello\ntitle: Bonjour\n---\n\nBonjour.\n",
    );
    // Slugs resolve per site, so the origin refers to the term by ID.
    let origin = read(&fx, HELLO_ENTRY).replace("  - rust\n", "  - term_rust\n");
    write_fixture_file(fx.dir.path(), HELLO_ENTRY, &origin);
    reload(&fx).await;
    let get = json!({ "taxonomy": "tags", "slug": "rust" });
    let term = ok(&fx.server, "get_term", get).await;
    assert_eq!(term["backlinks"], json!(["art_fr", "art_hello"]));
    assert_eq!(term["term"]["entry_count"], 2);

    let args = json!({ "taxonomy": "tags", "slug": "rust", "force": true, "remove_links": true });
    let deleted = ok(&fx.server, "delete_term", args).await;
    assert_eq!(deleted["unlinked_entries"], json!(["art_hello"]));
    assert_eq!(deleted["broken_backlinks"], json!([]));
}

#[tokio::test]
async fn fields_on_a_taxonomy_without_a_blueprint_say_how_to_add_one() {
    let fx = fixture(McpPolicy::default()).await;
    let args = json!({ "handle": "topics", "title": "Topics" });
    ok(&fx.server, "create_taxonomy", args).await;
    let args = json!({
        "taxonomy": "topics", "slug": "ai", "title": "AI", "data": { "color": "red" }
    });
    let err = refused(&fx.server, "upsert_term", args, BLUEPRINT_VALIDATION_FAILED).await;
    assert_eq!(err["details"][0]["field_path"], "data.color");
    let hint = err["details"][0]["fix_hint"].as_str().unwrap();
    assert!(hint.contains("create_blueprint") && hint.contains("taxonomies/topics"), "{err}");
}

#[tokio::test]
async fn taxonomy_etag_from_query_terms_guards_settings_and_links() {
    let fx = fixture(McpPolicy::default()).await;
    let listed = ok(&fx.server, "query_terms", json!({ "taxonomy": "tags" })).await;
    let etag = &listed["taxonomy_etag"];
    let link = json!({
        "handle": "tags", "collections": ["articles", "pages"], "expected_etag": etag
    });
    ok(&fx.server, "create_taxonomy", link).await;
    // Changing the links changed the version, although taxonomy.yaml is the same.
    let stale = json!({ "handle": "tags", "title": "Labels", "expected_etag": etag });
    refused(&fx.server, "create_taxonomy", stale, CONFLICT_ETAG_MISMATCH).await;
}
