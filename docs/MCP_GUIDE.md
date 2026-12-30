# MCP Server & AI Agent Guide

The `stoke` binary embeds a Rust Model Context Protocol (MCP) server (`crates/stoke-mcp`, built on `rmcp`). Agents discover the site, inspect compiled JSON Schemas, write content, validate it, and preview routes using the same `ContentStore`, `Validator`, `Augmenter`, and `TemplateEngine` as the web runtime.

## 1. Transports: local `stdio` vs. remote Streamable HTTP

### Local `stdio` (`stoke mcp`)

For local coding agents (Claude Code, Cursor, Antigravity). Starts in tens of milliseconds without running a web server.

```bash
# Full local authoring access
stoke mcp --path /path/to/site

# Read-only introspection & verification (`mcp:read` only)
stoke mcp --read-only

# Draft-only authoring (omits `mcp:publish`; writes downgrade to drafts/review)
stoke mcp --draft-only

# Opt-in access to visitor form submissions (`mcp:submissions`, contains PII; off by default)
stoke mcp --allow-submissions
```

**`stdout` hygiene:** When started as `stoke mcp` (or `stoke stoke:mcp`), Stoke sends all tracing output to `stderr` so non-JSON-RPC bytes never reach `stdout`.

### Remote Streamable HTTP (`/mcp`)

Mounted at `mcp.http_path` (default `/mcp`, or `STOKE_MCP_HTTP_PATH`), outside Control Panel session and CSRF middleware. Every request passes five fail-closed checks in `src/http/middleware/mcp_auth.rs`:

1. **DNS-rebinding defense (`Origin` + `Host`):** Both headers must match explicit `scheme://host[:port]` entries in `mcp.allowed_origins` (never `*`). Mismatches return `403 Forbidden`.
2. **Bearer PAT auth (`401 Unauthorized`):** Requires `Authorization: Bearer stoke_pat_<...>`. Tokens match via constant-time SHA-256 lookup against `mcp_tokens`, checking expiry and revocation.
3. **Session binding (`403 Forbidden`):** `Mcp-Session-Id` sessions bind to the authenticating token ID so another token cannot hijack them.
4. **Per-token rate limits (`429 Too Many Requests`):** Sliding 60-second window per token (default `config.mcp.rate_limit_rpm = 120`), returning `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and `Retry-After`.
5. **Audit log & live Inbox:** Tool calls and resource reads write to `audit_logs` and broadcast `McpActionLogged` on private Reverb channel `cp.ai.inbox`, updating `/cp/ai-inbox` live.

## 2. Personal Access Tokens (PATs) and scopes

Create tokens with `stoke token:create` or in the Control Panel at `/cp/settings/tokens`. Plaintext tokens (`stoke_pat_<43-char base64url>`) display once; Stoke stores only the SHA-256 hex digest and a 16-character prefix.

```bash
# Draft-only content agent token expiring in 90 days
stoke token:create \
  --name "editorial-assistant" \
  --scopes "mcp:read,mcp:write" \
  --draft-only \
  --rate-limit-rpm 60 \
  --expires-in-days 90 \
  --json
```

### Scope matrix

| Scope | Grants |
| :--- | :--- |
| `mcp:read` | All 12 introspection tools (including `search_content`, `semantic_search`, `query_terms`, `get_term`, `list_assets`, `list_forms`, `get_form`), all 3 verification tools, all 10 `stoke://` resources, all 4 MCP prompts (`prompts/list`, `prompts/get`), and `completion/complete` |
| `mcp:schema` | `create_collection`, `create_taxonomy`, `delete_taxonomy`, `create_blueprint`, `upsert_form`, `delete_form`, `scaffold_template` |
| `mcp:write` | `upsert_entry`, `delete_entry`, `upsert_term`, `delete_term`, `upsert_global`, `upsert_navigation`, `update_asset_meta` |
| `mcp:publish` | Publishing entries directly to `status: published`, changing or deleting published and scheduled entries, direct `.meta/*.yaml` writes via `update_asset_meta`, and changes that are live at once: globals, navigations, terms, and deleting a taxonomy |
| `mcp:submissions` *(opt-in PII)* | `query_submissions`, `get_submission`, `triage_submission`, `summarize_form_submissions`, and `delete_form(delete_submissions=true)`. **Off by default** on new PATs and `stoke mcp` (`stdio`), and **never** matched by `mcp:*`. |

Wildcard `mcp:*` grants all four non-PII CMS scopes (`read`, `schema`, `write`, `publish`) while strictly excluding `mcp:submissions`. To grant visitor submission access, list `mcp:submissions` explicitly (or pass `--allow-submissions` / set `mcp.allow_submissions_stdio: true` for local `stdio`).

### Indirect prompt-injection guard on form submissions

Public form submissions are untrusted attacker-controlled strings. `query_submissions` and `get_submission` wrap every visitor-supplied field (plus `origin_uri`, `user_agent`, and attachment `original_name`) inside `<untrusted_submission_data submission_id="..." field="...">...</untrusted_submission_data>`, neutralize any case-insensitive embedded closing/opening tags so visitors cannot break out of the boundary, include a top-level `security_notice`, expose uploaded files strictly as metadata (never disk paths or bytes), and audit every submission read/triage call without writing raw visitor PII into `audit_logs`.

## 3. Draft-only policy and AI Approval Inbox

Turn on draft-only mode globally (`mcp.draft_only_policy: true` in `config/stoke.yaml`, `STOKE_MCP_DRAFT_ONLY=true`, or the switch in `/cp/settings/tokens`), per token (`--draft-only`), or per session (`stoke mcp --draft-only`):

- `upsert_entry` calls with `status: "published"` or `"scheduled"` downgrade to `in_review`, return `"policy_downgraded_to_draft": true`, and create an `editorial_reviews` record.
- `upsert_entry` and `delete_entry` refuse to touch an entry that is published or scheduled, or one that a published or scheduled translation inherits from (`DRAFT_POLICY_ENFORCED`). A schedule publishes whatever the entry holds at that time, so an edit would go live without approval. The same applies to any token without `mcp:publish`.
- `update_asset_meta` stages an `ai_proposals` (`alt_text`) proposal without modifying `.meta/*.yaml` on disk, returning `"staged": true, "policy_downgraded_to_draft": true` (and failing closed with `DRAFT_POLICY_ENFORCED` when no operational review sink is configured).
- `upsert_global`, `upsert_navigation`, `upsert_term`, `delete_term` and `delete_taxonomy` require `mcp:publish` because they change the live site right away.
- Editors review agent drafts and staged asset/SEO proposals in `/cp/ai-inbox` (marked with Stoke's AI Violet badge), read field-level diffs, and choose **Approve & Publish**, **Open in Editor**, or **Reject & Discard**.

## 4. Tool and resource catalog

### 33 MCP tools

Every tool declares all 4 MCP `ToolAnnotations` booleans (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).

| Tool | Required Scope | Annotations (`RO / Destr / Idemp / Open`) | Purpose |
| :--- | :---: | :---: | :--- |
| `get_site_map` | `mcp:read` | `T / F / T / F` | Inspect collections, routes, taxonomies, globals, navs, sites, and templates |
| `list_blueprints` | `mcp:read` | `T / F / T / F` | List Blueprints, Fieldsets, and global Block schemas |
| `get_blueprint_json_schema` | `mcp:read` | `T / F / T / F` | Compile a Blueprint to JSON Schema Draft 2020-12 plus example frontmatter YAML |
| `query_entries` | `mcp:read` | `T / F / T / F` | Filter, sort, paginate, or FTS5-search entries across a collection and site |
| `search_content` | `mcp:read` | `T / F / T / F` | Search across collections with `mode`: `"keyword"` (FTS5), `"semantic"`, or `"hybrid"` (RRF `k=60`, falling back to FTS5 when disabled); published-only unless `include_drafts: true` |
| `semantic_search` | `mcp:read` | `T / F / T / F` | Run vector similarity search over `entry_embeddings` (returns `AI_NOT_CONFIGURED` when disabled); published-only unless `include_drafts: true` |
| `get_entry` | `mcp:read` | `T / F / T / F` | Read raw data, Markdown body, BLAKE3 `etag`, and incoming `backlinks` |
| `list_assets` | `mcp:read` | `T / F / T / F` | List uploaded assets, dimensions, sidecar `alt` text, focal points, and image presets |
| `create_collection` | `mcp:schema` | `F / F / T / F` | Create `collection.yaml`, optional tree file, and starter Blueprint |
| `create_blueprint` | `mcp:schema` | `F / F / F / F` | Write a validated Blueprint, Fieldset (`fieldsets`), or Block (`blocks`) and return its JSON Schema |
| `upsert_entry` | `mcp:write` (+ `mcp:publish` for live) | `F / F / T / F` | Validate and atomically write a Markdown entry (supports `expected_etag` locking and Markdown-to-Aesop coercion) |
| `delete_entry` | `mcp:write` (+ `mcp:publish` if live) | `F / T / F / F` | Delete an entry with `backlinks` guard (`BROKEN_REFERENCE` unless `force: true`) |
| `upsert_global` | `mcp:write` + `mcp:publish` | `F / F / T / F` | Validate and update a global set (`content/globals/*.yaml`) |
| `upsert_navigation` | `mcp:write` + `mcp:publish` | `F / F / T / F` | Validate entry references and URLs and update a navigation tree |
| `update_asset_meta` | `mcp:write` (+ `mcp:publish` for direct write) | `F / F / T / F` | Update asset `.meta/*.yaml` (`alt`, `caption`, `credit`, `focal_point`) with `expected_etag` locking and draft-only staging into `ai_proposals` |
| `query_terms` | `mcp:read` | `T / F / T / F` | List and search a taxonomy's terms on one site, with the number of entries using each |
| `get_term` | `mcp:read` | `T / F / T / F` | Read a term's raw data, public URI, BLAKE3 `etag`, and `backlinks` (IDs of entries using it) |
| `create_taxonomy` | `mcp:schema` | `F / F / T / F` | Create or update `taxonomy.yaml` and link collections, adding a `terms` field to their Blueprints when needed. When updating, omitted fields keep their value |
| `delete_taxonomy` | `mcp:schema` + `mcp:publish` | `F / T / F / F` | Delete a taxonomy and its terms (`BROKEN_REFERENCE` while anything uses its terms or a Blueprint field targets it) |
| `upsert_term` | `mcp:write` + `mcp:publish` | `F / F / T / F` | Validate and create or update a term (supports `expected_etag` and partial updates; the slug is locked while anything uses the term) |
| `delete_term` | `mcp:write` + `mcp:publish` | `F / T / F / F` | Delete a term (`BROKEN_REFERENCE` while entries use it unless `force: true`; add `remove_links: true` to take it out of them too). A term used by a global, another term or a field default is never deleted |
| `list_forms` | `mcp:read` | `T / F / T / F` | List configured flat-file forms, Automagic `/f/{handle}` URLs, Blueprint keys, and optional submission counts (when caller also holds `mcp:submissions`) |
| `get_form` | `mcp:read` | `T / F / T / F` | Inspect one form's config, Blueprint fields, ETag, `{{ form(...) }}` snippet, and compiled Draft 2020-12 JSON Schema |
| `upsert_form` | `mcp:schema` | `F / F / T / F` | Atomically create or update `content/forms/{handle}.yaml` and optional form-safe Blueprint (`blueprints/forms/{handle}.yaml`), enforcing form-safe fieldtypes and `.env`-only secret keys |
| `delete_form` | `mcp:schema` (+ `mcp:submissions` if purging rows) | `F / T / F / F` | Delete a form config and dedicated Blueprint (requires `confirm: true`; pass `delete_submissions: true` with `mcp:submissions` to also purge SQL rows and private files) |
| `query_submissions` | `mcp:submissions` | `T / F / T / F` | Query visitor submissions with status, entry, date, and search filters; wraps visitor strings in `<untrusted_submission_data>` |
| `get_submission` | `mcp:submissions` | `T / F / T / F` | Read one submission's wrapped answers, metadata-only attachments, Connect delivery receipts, and internal notes |
| `triage_submission` | `mcp:submissions` (non-read-only) | `F / F / F / F` | Update submission status, rescue quarantined spam (`rescue_spam: true` + retroactive Connect dispatch), and/or add an internal note |
| `summarize_form_submissions` | `mcp:submissions` | `T / F / T / F` | Return PII-safe aggregate metrics (counts by status, day, entry, and option histograms — zero free-text PII) |
| `scaffold_template` | `mcp:schema` | `F / F / F / F` | Compile-check and write a MiniJinja template under `templates/`, returning `referenced_fields` and `missing_partials` |
| `validate_project` | `mcp:read` | `T / F / T / F` | Run `ProjectValidator` (`scope`: `"all"`, `"blueprints"`, `"content"`, `"templates"`) |
| `render_route_preview` | `mcp:read` | `T / F / T / F` | Render a route URI in memory (including drafts) and return HTML, `<title>`, meta description, and microsecond timing |
| `check_broken_links` | `mcp:read` | `T / F / T / F` | Render all published routes with `html5ever` and report `broken_links`, `broken_images`, and `missing_alt_images` |

### 10 `stoke://` resources (`mcp:read`)

- `stoke://site/map`: Live JSON site topology (including configured forms)
- `stoke://validation/report`: Cached project validation report
- `stoke://assets/missing-alt`: Raster image assets missing sidecar `alt` text (up to 200), with dimensions, sidecar `etag`, and content backlinks (`application/json`)
- `stoke://assets/{path}/meta`: Canonical YAML 1.2 sidecar metadata (`.meta/*.yaml`) for a single asset (`application/yaml`)
- `stoke://forms/{handle}`: Canonical YAML 1.2 form configuration (`content/forms/{handle}.yaml`) (`application/yaml`)
- `stoke://forms/{handle}/schema.json`: Compiled Draft 2020-12 JSON Schema for a form's validated submission payload (`application/schema+json`)
- `stoke://blueprints/{namespace}/{handle}`: Raw Blueprint / Fieldset / Block YAML
- `stoke://blueprints/{namespace}/{handle}/schema.json`: Compiled Draft 2020-12 JSON Schema
- `stoke://content/{collection}/{slug}`: Raw Markdown + YAML frontmatter source
- `stoke://templates/{path}`: Raw MiniJinja template source

### Self-healing error protocol

Domain and policy errors return `CallToolResult::error` (`isError: true`) with structured JSON:

```json
{
  "error": {
    "code": "BLUEPRINT_VALIDATION_FAILED",
    "message": "Entry failed blueprint validation with 1 error.",
    "details": [
      {
        "field_path": "data.blocks[0].cta_url",
        "rule": "url",
        "expected": "Valid http(s):// URL or site-relative /path",
        "actual": "not a url",
        "fix_hint": "Provide an https:// URL or a root-relative path starting with '/'."
      }
    ],
    "schema_resource": "stoke://blueprints/collections/pages/page/schema.json"
  }
}
```

Error codes: `UNAUTHORIZED_SCOPE`, `NOT_FOUND`, `PATH_TRAVERSAL_BLOCKED`, `BLUEPRINT_VALIDATION_FAILED`, `CONFLICT_ETAG_MISMATCH`, `TEMPLATE_COMPILE_ERROR`, `BROKEN_REFERENCE`, `DRAFT_POLICY_ENFORCED`, `AI_NOT_CONFIGURED`, `INTERNAL_ERROR`.

## 5. MCP Prompts & Argument Completion

`StokeMcpServer` advertises both `prompts` (`prompts/list`, `prompts/get`) and `completions` (`completion/complete`) over `stdio` and Streamable HTTP `/mcp`. All prompts require `mcp:read`, write `mcp.prompt.get` audit entries, wrap untrusted CMS data inside `<workspace_data>...</workspace_data>` boundaries with an explicit prompt-injection guard, and enforce a strict 48 KiB JSON payload budget.

### 4 parameterized prompts (`mcp:read`)

| Prompt | Arguments (all optional) | Grounded Payload & Target Tool |
| :--- | :--- | :--- |
| `generate_alt_text` | `folder`, `limit` (default `20`, max `50`), `locale`, `style` (`concise` \| `descriptive` \| `editorial`) | Lists raster images missing sidecar `alt` text with dimensions, sidecar ETags, and content backlinks; guides updates via `update_asset_meta`. |
| `translate_missing_locales` | `entry_id`, `collection`, `source_site`, `target_sites` (CSV), `include_outdated` (`"true"` \| `"false"`) | Identifies entries missing collection-allowed site localizations and packs `origin_id`, strictly `localizable: true` fields, `non_localizable_fields`, and Blueprint schema URIs for `in_review` `upsert_entry` calls. |
| `fill_seo_metadata` | `collection`, `entry_id`, `site`, `limit` (default `15`, max `50`), `overwrite` (`"true"` \| `"false"`) | Scans entries missing SEO title or meta description, detects top-level vs. nested `seo` group Blueprint handles, includes `brand.name` and current `etag`, and guides ETag-safe `upsert_entry` updates. |
| `editorial_audit` | `collection`, `site` | Combines cached `ProjectValidator` diagnostics with missing alt-text, localization, and SEO counts/samples into a prioritized editorial remediation plan naming exact Stoke MCP tools. |

### Argument & resource autocomplete (`completion/complete`)

MCP clients that support completion receive live prefix-filtered suggestions (capped at 100 values per response):

- **Prompt arguments:** `collection` (configured collections), `site` / `source_site` / `target_sites` (comma-separated site handles), `folder` (existing asset folders), `entry_id` (optionally scoped by `collection` context), `locale` (configured site BCP-47 locales), `style` (`concise`, `descriptive`, `editorial`), and boolean flags (`overwrite`, `include_outdated`).
- **Resource template variables:** `stoke://content/{collection}/{slug}` (`collection`, `slug`), `stoke://assets/{path}/meta` (`path`), `stoke://forms/{handle}` and `.../schema.json` (`handle`), `stoke://blueprints/{namespace}/{handle}` and `.../schema.json` (`namespace`, `handle`), and `stoke://templates/{path}` (`path`).

## 6. Client configurations

### Claude Code (`.mcp.json`)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."]
    }
  }
}
```

### Cursor (`.cursor/mcp.json`)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."]
    }
  }
}
```

### Antigravity (`mcp_config.json`)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."]
    }
  }
}
```

### Remote Streamable HTTP client

```json
{
  "mcpServers": {
    "stoke-remote": {
      "type": "http",
      "url": "https://cms.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${STOKE_MCP_TOKEN}"
      }
    }
  }
}
```

### Connecting multiple Stoke projects

When one MCP client connects to several Stoke sites at once, assign a distinct key per project under `mcpServers`:

```json
{
  "mcpServers": {
    "stoke-fieldnotes-journal": {
      "type": "http",
      "url": "https://fieldnotes.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${FIELDNOTES_MCP_TOKEN}"
      }
    },
    "stoke-acme-docs": {
      "command": "stoke",
      "args": ["mcp", "--path", "/srv/sites/acme-docs"]
    }
  }
}
```

- **Dynamic `initialize` identity:** `StokeMcpServer::get_info()` reads `config/stoke.yaml` at handshake time and advertises each workspace's sanitized `brand.name` and configured site URLs in `title` (`Stoke CMS — Fieldnotes Journal`), `description`, and `instructions` so agents always know which site each server controls.
- **Auto-generated slugified token keys:** In the Control Panel at `/cp/settings/tokens`, Claude Code and Cursor remote HTTP snippets automatically derive a unique slugified server key (`stoke-<brand-slug>`, e.g. `"stoke-fieldnotes-journal"`, falling back to `"stoke"`), while keeping local `stdio` `.mcp.json` as `"stoke"`. Copyable MCP prompts in the Control Panel also prefix `brand.name` and the active site URL.

## 7. Zero-to-Site agent benchmark

Stoke ships both a CI replay test and a live-agent prompt fixture for testing coding agents end-to-end over MCP:

- **CI harness:** `cargo test --test zero_to_site` (`tests/agent_benchmark/zero_to_site.rs`)
- **Live prompt & rubric:** [`tests/agent_benchmark/prompts/studio_site.md`](../tests/agent_benchmark/prompts/studio_site.md)
- **Syncing Agent Skills after upgrades:** Run `stoke skills:sync --check` in CI and `stoke skills:sync` to update the 6 embedded `.agents/skills/stoke-*/SKILL.md` files without touching custom skills.
