# Stoke CMS — MCP Server & AI Agent Guide

Stoke embeds a pure-Rust **Model Context Protocol (MCP)** server (`crates/stoke-mcp`, built on `rmcp`) directly inside the `stoke` binary. Agents operate inside a deterministic, verifiable loop — **discover -> inspect JSON Schema -> author -> validate -> render preview** — using the exact same `ContentStore`, `Validator`, `Augmenter`, and `TemplateEngine` as the web runtime.

---

## 1. Transports: Local `stdio` vs. Remote Streamable HTTP

### Local `stdio` (`stoke mcp`)

Ideal for local coding agents (**Claude Code**, **Cursor**, **Antigravity**). Boots in tens of milliseconds with zero web server required.

```bash
# Full local authoring access
stoke mcp --path /path/to/site

# Read-only introspection & verification (`mcp:read` only)
stoke mcp --read-only

# Draft-only authoring (omits `mcp:publish`; writes downgrade to drafts/review)
stoke mcp --draft-only
```

**Strict `stdout` hygiene:** When invoked as `stoke mcp` (or `stoke stoke:mcp`), Stoke installs a `stderr`-only `tracing` subscriber before application startup so zero non-JSON-RPC bytes ever appear on `stdout`.

### Remote Streamable HTTP (`/mcp`)

Mounted statelessly at `mcp.http_path` (default `/mcp`, overridable via `STOKE_MCP_HTTP_PATH`) outside the Control Panel session/CSRF middleware.

Fail-closed security gates enforced on every HTTP `/mcp` request (`src/http/middleware/mcp_auth.rs`):

1. **DNS-Rebinding Defense (`Origin` + `Host`):** Every request validates `Host` and `Origin` against explicit `scheme://host[:port]` entries in `mcp.allowed_origins` (never `*`). Mismatches return `403 Forbidden`.
2. **Bearer PAT Authentication (`401 Unauthorized`):** Requires `Authorization: Bearer stoke_pat_<...>`. Tokens are looked up via constant-time SHA-256 digest comparison against `mcp_tokens` (checking expiry and revocation).
3. **Session Binding (`403 Forbidden`):** `Mcp-Session-Id` sessions bind strictly to the authenticating token ID so sessions cannot be hijacked across tokens.
4. **Per-Token Rate Limiting (`429 Too Many Requests`):** Sliding 60-second window ceiling configured per token (default `config.mcp.rate_limit_rpm = 120`), emitting `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and `Retry-After`.
5. **Audit Trail & Live Inbox:** Every tool call and resource read records an `audit_logs` entry and broadcasts `McpActionLogged` over private Reverb channel `cp.ai.inbox` to update `/cp/ai-inbox` in real time.

---

## 2. Personal Access Tokens (PATs) & Scopes

Mint tokens via the CLI (`stoke token:create`) or in the Control Panel at **`/cp/settings/tokens`**. Plaintext tokens (`stoke_pat_<43-char base64url>`) are displayed **once** and stored exclusively as SHA-256 hex digests plus a 16-character display prefix.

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

### Scope Matrix

| Scope | Grants |
| :--- | :--- |
| `mcp:read` | All 6 introspection tools, all 3 verification tools, and all 6 `stoke://` resources |
| `mcp:schema` | `create_collection`, `create_blueprint`, `scaffold_template` |
| `mcp:write` | `upsert_entry`, `delete_entry`, `upsert_global`, `upsert_navigation` |
| `mcp:publish` | Publishing entries directly to `status: published`, deleting published entries, and updating live globals/navigations when `draft_only_policy` is active |

*(Wildcard `mcp:*` or `*` may be granted for trusted automation tokens.)*

---

## 3. Draft-Only Agent Policy & AI Approval Inbox

Enable draft-only governance globally (`mcp.draft_only_policy: true` in `config/stoke.yaml`, `STOKE_MCP_DRAFT_ONLY=true`, or toggling the switch in `/cp/settings/tokens`), per-token (`--draft-only`), or per-session (`stoke mcp --draft-only`):

- Any `upsert_entry` requesting `status: "published"` is automatically downgraded to `in_review` (or draft), returns `"policy_downgraded_to_draft": true` in the tool response, and creates an `editorial_reviews` record.
- `delete_entry` refuses to delete already-published entries (`DRAFT_POLICY_ENFORCED`), and `upsert_global`/`upsert_navigation` require `mcp:publish` because they take effect live.
- Human editors review incoming AI-authored drafts in **`/cp/ai-inbox`** (highlighted with Stoke's **AI Violet** badge), inspect field-level diffs, and choose **Approve & Publish**, **Open in Editor**, or **Reject & Discard**.

---

## 4. Complete Tool & Resource Catalog

### 16 MCP Tools

Every tool declares all 4 MCP `ToolAnnotations` booleans (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).

| Tool | Required Scope | Annotations (`RO / Destr / Idemp / Open`) | Purpose |
| :--- | :---: | :---: | :--- |
| `get_site_map` | `mcp:read` | `T / F / T / F` | Inspect collections, routes, taxonomies, globals, navs, sites, and templates |
| `list_blueprints` | `mcp:read` | `T / F / T / F` | List all Blueprints, Fieldsets, and global Block schemas |
| `get_blueprint_json_schema` | `mcp:read` | `T / F / T / F` | Compile Blueprint to strict JSON Schema Draft 2020-12 + example frontmatter YAML |
| `query_entries` | `mcp:read` | `T / F / T / F` | Filter, sort, paginate, or FTS5-search entries across collections and sites |
| `get_entry` | `mcp:read` | `T / F / T / F` | Read an entry's raw data, Markdown body, BLAKE3 `etag`, and incoming `backlinks` |
| `list_assets` | `mcp:read` | `T / F / T / F` | List uploaded assets, intrinsic dimensions, sidecar `alt` text, focal points, and image presets |
| `create_collection` | `mcp:schema` | `F / F / T / F` | Create `collection.yaml`, optional tree file, and starter Blueprint |
| `create_blueprint` | `mcp:schema` | `F / F / F / F` | Write a validated Blueprint, Fieldset (`fieldsets`), or Block (`blocks`) and return its JSON Schema |
| `upsert_entry` | `mcp:write` (+ `mcp:publish` for live) | `F / F / T / F` | Validate & atomically write a Markdown entry (supports `expected_etag` optimistic locking and Markdown-to-Aesop coercion) |
| `delete_entry` | `mcp:write` (+ `mcp:publish` if live) | `F / T / F / F` | Delete an entry with automatic `backlinks` guard (`BROKEN_REFERENCE` unless `force: true`) |
| `upsert_global` | `mcp:write` (+ `mcp:publish` if draft-only) | `F / F / T / F` | Validate and update a global set (`content/globals/*.yaml`) |
| `upsert_navigation` | `mcp:write` (+ `mcp:publish` if draft-only) | `F / F / T / F` | Validate entry references and safe URLs and update a navigation tree |
| `scaffold_template` | `mcp:schema` | `F / F / F / F` | Compile-check and write a MiniJinja template under `templates/`, returning `referenced_fields` and `missing_partials` |
| `validate_project` | `mcp:read` | `T / F / T / F` | Run `ProjectValidator` (`scope`: `"all"`, `"blueprints"`, `"content"`, `"templates"`) |
| `render_route_preview` | `mcp:read` | `T / F / T / F` | Render any route URI in memory (including drafts) and return HTML, `<title>`, meta description, and microsecond timing |
| `check_broken_links` | `mcp:read` | `T / F / T / F` | Render all published routes with `html5ever` and report `broken_links`, `broken_images`, and `missing_alt_images` |

### 6 `stoke://` Resources (`mcp:read`)

- `stoke://site/map` — Live JSON site topology
- `stoke://validation/report` — Cached full project validation report
- `stoke://blueprints/{namespace}/{handle}` — Raw Blueprint / Fieldset / Block YAML
- `stoke://blueprints/{namespace}/{handle}/schema.json` — Compiled Draft 2020-12 JSON Schema
- `stoke://content/{collection}/{slug}` — Raw Markdown + YAML frontmatter source file
- `stoke://templates/{path}` — Raw MiniJinja template source file

### Self-Healing Error Protocol

Domain and policy errors return tool-level `CallToolResult::error` (`isError: true`) containing structured JSON:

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

Error codes: `UNAUTHORIZED_SCOPE`, `NOT_FOUND`, `PATH_TRAVERSAL_BLOCKED`, `BLUEPRINT_VALIDATION_FAILED`, `CONFLICT_ETAG_MISMATCH`, `TEMPLATE_COMPILE_ERROR`, `BROKEN_REFERENCE`, `DRAFT_POLICY_ENFORCED`, `INTERNAL_ERROR`.

---

## 5. Client Configurations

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

### Remote Streamable HTTP Client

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

---

## 6. Zero-to-Site Agent Benchmark

Stoke includes both a deterministic CI replay test and a live external-agent prompt fixture for evaluating coding agents end-to-end over MCP:

- **Automated CI harness:** `cargo test --test zero_to_site` (`tests/agent_benchmark/zero_to_site.rs`)
- **Live agent prompt & scoring rubric:** [`tests/agent_benchmark/prompts/studio_site.md`](../tests/agent_benchmark/prompts/studio_site.md)
- **Keeping Agent Skills up to date after upgrades:** Run `stoke skills:sync --check` in CI and `stoke skills:sync` to refresh the 6 embedded `.agents/skills/stoke-*/SKILL.md` files without touching custom team skills.
