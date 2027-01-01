---
name: stoke-content-modeling
description: Design Stoke CMS information architecture and author Collections, Taxonomies, Globals, Navigation Trees, Structured Page Trees, and multi-site entries. Use when deciding between Collection vs Taxonomy vs Global vs Nav, configuring route tokens, authoring Markdown entries, or calling upsert_entry, create_collection, upsert_global, or upsert_navigation.
---

# Stoke Content Modeling & Flat-File Authoring

Model site content with clear boundaries between repeatable entries, classification terms, singleton settings, and ordered hierarchies. For fieldtype and Blueprint YAML syntax, see `.agents/skills/stoke-blueprints/SKILL.md`.

## Information Architecture Decision Matrix

| Need | Stoke Primitive | Disk Path | URI / Archive Behavior |
| :--- | :--- | :--- | :--- |
| Repeatable pages, posts, case studies, authors | **Collection** | `content/collections/<handle>/` | Pattern `route:` + optional archive `{handle}/index.html` |
| Root homepage (`/`) | **Single-route Collection (`home`)** | `content/collections/home/` | `route: /`, `template: pages/home.html` |
| Nested pages with parent URLs (`/docs/guides/intro`) | **Structured Collection** (`structured: true`) | `content/collections/<handle>/` + `content/trees/collections/<handle>.yaml` | `route: /{parent_uri}/{slug}`, exposes `ancestors` in Data Cascade |
| Dated posts / RSS feeds | **Dated Collection** (`dated: true`) | `YYYY-MM-DD.<slug>.md` under collection dir | Supports `{year}`, `{month}`, `{day}`, auto `/rss/{collection}.xml` |
| Cross-cutting tags, topics, industries | **Taxonomy** | `content/taxonomies/<handle>/` | `route: /tags/{slug}` + index `/tags` |
| Site-wide singleton settings (brand, footer, SEO defaults) | **Global Set** | `content/globals/<handle>.yaml` | No standalone URI; injected as `globals.<handle>` |
| Header/footer menus & nested links | **Navigation Tree** | `content/trees/navigations/<handle>.yaml` | Resolved via `nav('<handle>')` with `is_current` / `is_parent` |
| Visitor contact forms, RSVPs, surveys, uploads | **Form** | `content/forms/<handle>.yaml` + `blueprints/forms/<handle>.yaml` | Rendered via `{{ form('<handle>') }}` or Automagic `/f/<handle>`; submissions stored in SQL |

## Route Tokens & Collection Configuration

Supported tokens in `collection.yaml` `route:`:
- `{parent_uri}` — slash-joined ancestor slugs for `structured: true` collections (empty for root nodes)
- `{slug}` — entry slug
- `{year}`, `{month}`, `{day}` — formatted from `published_at` (`%Y`, `%m`, `%d`)
- `{collection}`, `{site}`, `{id}` — entry metadata

Supported tokens in `taxonomy.yaml` `route:`: `{slug}`, `{taxonomy}`, `{site}`, `{id}`. Without a `route:`, terms are still served, at `/<handle>/<slug>`.

### Collection Config (`content/collections/articles/collection.yaml`)

```yaml
title: Articles
route: /articles/{slug}
template: articles/show.html
layout: layouts/base.html
dated: true
structured: false
sort_field: published_at
sort_dir: desc
default_blueprint: collections/articles/article
taxonomies:
  - tags
```

### Taxonomy Config (`content/taxonomies/tags/taxonomy.yaml`)

```yaml
title: Tags
route: /tags/{slug}
template: tags/term.html
default_blueprint: taxonomies/tags/tag
```

### Structured Collection Tree (`content/trees/collections/pages.yaml`)

```yaml
tree:
  - entry: 01JFA000000000000000000002
    children: []
```

### Navigation Tree (`content/trees/navigations/main.yaml`)

```yaml
title: Main Navigation
max_depth: 2
tree:
  - title: Home
    url: /
  - title: Articles
    url: /articles
  - title: About
    entry_id: 01JFA000000000000000000002
```

### Global Set (`content/globals/site.yaml`)

```yaml
blueprint: globals/site
site_name: Stoke Studio
tagline: Fast flat-file publishing in Rust.
```

## Deterministic Entry Frontmatter Format

Stoke writes Markdown entries with `SYSTEM_KEYS` first (`id`, `blueprint`, `title`, `slug`, `status`, `published_at`), followed by fields in exact Blueprint declaration order, then a blank line and LF-normalized Markdown body.

Valid `status` values: `draft`, `in_review`, `scheduled`, `published`, `archived`.

```yaml
id: 01JFA000000000000000000010
blueprint: collections/articles/article
title: Building Fast Flat-File Sites with Stoke
slug: building-fast-flat-file-sites
status: published
published_at: 2026-12-01T09:00:00Z
excerpt: How deterministic YAML and Rust ArcSwap snapshots power sub-millisecond reads.
featured: true
category: engineering
seo_title: Building Fast Flat-File Sites
seo_description: Deterministic YAML and lock-free Rust snapshots in Stoke CMS.
seo_noindex: false
```

## Multi-Site Localization & Bulk AI Workflows

1. Declare multiple entries in `config/stoke.yaml` under `sites:` (exactly one `default: true`; secondary sites may specify `fallback_site: <handle>`).
2. **Site folder layout (including custom default site handles):**
   - **Multi-site (`sites.len() > 1`):** **Every** site — including the `default: true` site, whether its handle is `default` or a language code like `el` — writes entries under `content/collections/<col>/<site>/<slug>.md` (e.g., `content/collections/pages/el/home.md` and `content/collections/pages/en/home.md`), globals under `content/globals/<site>/<handle>.yaml`, navigation trees under `content/trees/navigations/<site>/<handle>.yaml`, and structured collection trees under `content/trees/collections/<site>/<col>.yaml`. Existing flat root files (`content/collections/<col>/<slug>.md`) are still loaded as the default site and migrated into `<site>/` on save.
   - **Single-site (`sites.len() == 1`):** Entries write flat to `content/collections/<col>/<slug>.md` (and `<col>/<site_handle>/` is also read). If you rename the default site handle away from `default` (e.g., to `el`), put site-scoped files under `el/`, not `default/`.
   - **Taxonomy terms:** Default-site terms live flat at `content/taxonomies/<tax>/<slug>.yaml`; secondary sites live at `content/taxonomies/<tax>/<site>/<slug>.yaml`.
3. Link translations with `origin_id: <origin_entry_id>`. Any Blueprint field with `localizable: false` (default) automatically inherits from the origin entry; fields with `localizable: true` override per site. Inside a non-localizable `group`, `replicator`, or `aesop` field, marking specific child or `blocks/*.yaml` fields `localizable: true` enables partial localization: non-localizable fields (such as shared images) and block order inherit from the origin while `localizable: true` fields override per site (matched by key for `group` and by block `id` for `replicator`/`aesop`).
4. **MCP localization prompt (`mcp:read`):** Run `translate_missing_locales` (`entry_id`, `collection`, `source_site`, `target_sites`, `include_outdated`) to extract strictly `localizable: true` fields, `non_localizable_fields`, `origin_id`, and Blueprint schema URIs before creating `in_review` translations via `upsert_entry`.
5. **Control Panel bulk actions (`Entries/Index`):** Select rows and open the bulk `AI ▾` menu to queue **Draft missing locales** (multi-site collections; deduplicated `AiTranslateEntryWorkflow` runs) or **Fill SEO metadata** (`AiBulkSeoMetaWorkflow` staged proposals in `/cp/ai-inbox`).

## MCP Authoring Workflow & Safety Guardrails

1. **Discover topology first:** Call `get_site_map` to see existing collections, routes, taxonomies, globals, and navigations.
2. **Create collections:** Call `create_collection` (`mcp:schema`) — creates `collection.yaml`, optional tree file, and default blueprint if absent.
3. **Create taxonomies and terms:** Call `create_taxonomy` (`mcp:schema`) with the `collections` that use it: it links each one and adds a `terms` field to its default Blueprint when none accepts the taxonomy. Then add terms with `upsert_term` (`mcp:write` + `mcp:publish`, because terms have no draft state) before entries reference their slugs. `query_terms` and `get_term` list existing terms and the entries using them; reuse those before adding near-duplicates.
4. **Query & inspect:** Call `query_entries` (supports FTS5 `search`, `where` filters, `status`, `sort_by`, `limit`/`offset`) and `get_entry` (returns raw `data`, `body_markdown`, `etag`, and `backlinks`).
5. **Author safely with `upsert_entry` (`mcp:write`):**
   - Pass `expected_etag` when updating existing entries to prevent lost updates (`CONFLICT_ETAG_MISMATCH`).
   - Convenience Markdown strings passed to `aesop` fields automatically convert into valid `Vec<AesopNode>` ProseMirror JSON.
   - If `draft_only_policy` is enabled or `mcp:publish` is missing, `status: "published"` or `"scheduled"` automatically downgrades to `in_review` with `policy_downgraded_to_draft: true` and records an `editorial_reviews` row. Published and scheduled entries, and entries their translations inherit from, can't be changed at all then (`DRAFT_POLICY_ENFORCED`): save new text as a draft under another slug.
6. **Update singletons & menus:** Use `upsert_global` and `upsert_navigation` (validates every `entry_id` and rejects unsafe `javascript:`/`data:` URLs; always requires `mcp:publish`, and is refused under draft-only policy, because globals/navs render live).
7. **Delete with backlink protection:** `delete_entry` blocks deletion with `BROKEN_REFERENCE` if other entries or navigation trees reference the target entry unless `force: true` is passed, and blocks deleting published or scheduled entries under draft-only policy. `delete_term` works the same way, and `force: true` with `remove_links: true` also takes the term out of the entries that use it. Neither covers globals, other terms or field defaults, listed as `other_uses` by `get_term`: take the term out of those first. `delete_taxonomy` is refused while anything uses its terms or a Blueprint field targets it.
8. **Manage Forms & Submissions over MCP:** Use `list_forms`, `get_form`, `upsert_form` (`mcp:schema`, enforcing form-safe fieldtypes and `.env`-only secret keys), and `delete_form` (`confirm: true`; `delete_submissions: true` also requires `mcp:submissions`), plus `stoke://forms/{handle}` and `stoke://forms/{handle}/schema.json`. Reading or triaging visitor submissions (`query_submissions`, `get_submission`, `triage_submission`, `summarize_form_submissions`) requires the opt-in **`mcp:submissions`** scope (never matched by `mcp:*`), wraps visitor input in `<untrusted_submission_data>` delimiters, and exposes uploads strictly as metadata.
9. **Always verify:** Finish mutations with `validate_project` and `check_broken_links`.

## Anti-Patterns

- Never place a homepage entry with `slug: home` inside `route: /{parent_uri}/{slug}` and expect `/` — that resolves to `/home`. Use a dedicated `home` collection with `route: /`.
- Never write `status: published` expecting instant live visibility when operating under `--draft-only` or a token lacking `mcp:publish`; check `policy_downgraded_to_draft` in the response.
- Never delete an entry blindly without inspecting `backlinks` returned by `get_entry`.
- Never manually construct duplicate entry `id` values across files (`ContentGraph` flags duplicate IDs during validation).
