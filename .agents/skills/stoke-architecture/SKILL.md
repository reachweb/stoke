---
name: stoke-architecture
description: Orient in a Stoke CMS workspace, configure config/stoke.yaml, run CLI commands, or debug routing, ArcSwap reloads, flat-file vs SQL boundaries, and stdio or Streamable HTTP MCP connections. Use when first exploring a Stoke repository, changing site/brand/MCP settings, or diagnosing project-wide failures.
---

# Stoke CMS Architecture & Operations

Stoke is a compiled Rust flat-file CMS built on `laravel-rust`. Content, schemas, and public templates live as deterministic Git-friendly text files; operational state lives in SQLite (default) or PostgreSQL.

## Flat-File vs. SQL Storage Boundary

| Layer | Location | Format | Managed By |
| :--- | :--- | :--- | :--- |
| Brand, sites, media, MCP config | `config/stoke.yaml` | YAML 1.2 | Human / Git |
| Pinned Stoke & addon versions | `stoke.lock` | YAML 1.2 | `stoke init` / `stoke upgrade` / Git |
| Blueprints, fieldsets, blocks | `blueprints/`, `fieldsets/`, `blocks/` | YAML 1.2 | MCP (`create_blueprint`) / Git |
| Collections, entries, terms, globals, navs, forms | `content/` | Markdown + YAML 1.2 | MCP / CP / Git |
| Public server-rendered templates | `templates/` | MiniJinja HTML | MCP (`scaffold_template`) / Git |
| Uploaded assets & sidecar metadata | `storage/app/public/assets/` | Binary + `.meta/*.yaml` | `MediaService` / Git |
| Private/ephemeral visitor form uploads | `storage/app/private/form-uploads/` | Binary (never public/Git) | `FormUploadService` |
| Users, sessions, RBAC, PATs, audit, reviews, FTS5, `agent_conversations`, `agent_conversation_messages`, `entry_embeddings`, `ai_proposals`, `git_pending_mutations`, `git_sync_runs`, `form_submissions`, `form_submission_files`, `form_deliveries`, `form_submission_notes` | SQLite / Postgres | SQL tables | Stoke runtime (never hand-edit) |

## Canonical Workspace Layout

```text
<project-root>/
├── AGENTS.md                        # Always-loaded agent entry point & skill routing table
├── CLAUDE.md                        # Thin @AGENTS.md bridge + safety invariants
├── .mcp.json                        # Portable stdio MCP client config (`stoke mcp`)
├── .agents/skills/stoke-*/SKILL.md  # Progressive-disclosure domain skills
├── stoke.lock                       # Pinned Stoke version & locked addons (commit to Git)
├── config/stoke.yaml                # Brand, sites, storage, media presets, git, cache, mcp
├── blueprints/
│   ├── collections/<col>/<bp>.yaml  # Collection entry schemas
│   ├── taxonomies/<tax>/<bp>.yaml   # Taxonomy term schemas
│   └── globals/<handle>.yaml        # Global set schemas
├── fieldsets/<handle>.yaml          # Reusable imported field groups
├── blocks/<handle>.yaml             # Global Replicator & Aesop block schemas
├── content/
│   ├── collections/<col>/           # collection.yaml + <slug>.md (single-site) or <site>/<slug>.md (all sites incl. default in multi-site)
│   ├── taxonomies/<tax>/            # taxonomy.yaml + <slug>.yaml (default site) + <site>/<slug>.yaml (secondary sites)
│   ├── globals/                     # <handle>.yaml (single-site) or <site>/<handle>.yaml (all sites in multi-site)
│   └── trees/
│       ├── collections/             # <col>.yaml (single-site) or <site>/<col>.yaml (multi-site)
│       └── navigations/             # <nav>.yaml (single-site) or <site>/<nav>.yaml (multi-site)
├── templates/                       # Public MiniJinja templates (Tailwind v4 + progressive JS)
├── resources/
│   ├── css/site.css                 # Tailwind CSS v4 entry (@tailwindcss/vite)
│   └── js/site.js                   # Progressive vanilla JS entry (compiled by Vite+)
├── public/                          # Static site files (favicon.svg) & Vite+ build (public/build/)
├── package.json & vite.config.js    # Vite+ (vp) + Tailwind CSS v4 public site toolchain
└── storage/app/public/assets/       # Public media files + .meta/<file>.yaml sidecars
```

## Runtime Reload & Determinism Contract

- **Lock-free reads (`ArcSwap<ContentGraph>`):** `ContentStore` serves all public, API, and MCP reads from an immutable in-memory graph snapshot. Writes execute through `SafePath` (blocking `..` traversal, NUL bytes, and escaping symlinks) + atomic temp-file/`fsync`/`rename`, then immediately swap the snapshot and emit `StoreEvent` (refreshing FTS5 search, static HTML cache tags, and webhooks).
- **Zero-diff round-trips:** Frontmatter preserves `IndexMap` key order (`id`, `blueprint`, `title`, `slug`, `status`, `published_at`, then Blueprint field order).
- **YAML 1.2 strictness:** Stoke parses YAML exclusively with `serde-saphyr` (`strict_booleans: true`, no duplicate keys, no merge keys `<<`, no anchors/aliases in schemas or frontmatter). Unquoted `yes`/`no`/`on`/`off` stay strings; booleans must be `true` or `false`.
- **Template hot reload:** Editing files in `templates/` updates the CMS-owned MiniJinja environment automatically in development without restarting Rust.

## `config/stoke.yaml` Reference

String values support `${ENV_VAR}` and `${ENV_VAR:-default}` interpolation. Environment overrides (`STOKE_*`) apply after YAML load. Control Panel settings saves (`/cp/settings`, `/cp/settings/ai`, `/cp/settings/tokens/policy`) only submit and patch keys that changed in `config/stoke.yaml` — preserving untouched `${...}` placeholders, active `STOKE_*` overrides, existing key order, quoting, and comments without writing omitted defaults. Every section uses `deny_unknown_fields`; unrecognized keys exit cleanly on `stderr` (never panicking or polluting `stoke mcp` `stdout`) naming the file and key and suggesting `stoke upgrade --binary-only` when a config came from a newer Stoke release.

```yaml
brand:
  name: Stoke Studio
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
auth:
  remember_days: 30
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
  image_cache_dir: storage/cache/images
  html_cache_dir: storage/cache/html
  # Optional private object-storage disk for visitor form uploads (fail-closed on public buckets):
  # private_uploads_disk: private_cloud
  # Optional S3/R2/MinIO disks (or auto-wired via LARAVEL_CLOUD_DISK_CONFIG on Laravel Cloud):
  # disks:
  #   s3:
  #     driver: s3
  #     bucket: my-stoke-media
  #     region: us-east-1
  #     prefix: media
  #     path_style: false
  #     connect_timeout_ms: 3000
  #     timeout_ms: 30000
media:
  max_width: 4096
  max_height: 4096
  presets:
    thumb:
      width: 320
      height: 240
      fit: cover
      quality: 80
    hero:
      width: 1600
      height: 900
      fit: cover
      quality: 82
      format: webp
git:
  enabled: false
  transport: auto              # auto | local_cli | github_api
  # repository: owner/repo     # required when transport is github_api (no local .git needed)
  branch: main
  remote: origin
  auto_commit: false
  auto_push: false
  track_media: true
  commit_template: "content({collection}): {action} {slug}"
  batch_commit_template: "content: update {count} files ({summary})"
  queue:
    enabled: true
    dispatch_delay_seconds: 60
    in_process_fallback: false
  push_mode: direct            # direct | pull_request
  pr_branch: stoke/content
  pr_branch_prefix: stoke/
  pr_draft: false
  conflict_strategy: rebase_or_fail # fail_fast | rebase_or_fail | rebase_then_pr
  commit_ci_skip: false
  auth:
    method: none               # none | github_app | pat | ssh_deploy_key
    # Secrets live strictly in `.env` (`STOKE_GIT_GITHUB_APP_PRIVATE_KEY*`, `STOKE_GIT_TOKEN`, `STOKE_GIT_SSH_PRIVATE_KEY*`)
cache:
  enabled: false
  ttl_seconds: 3600
mcp:
  enabled: true
  http_path: /mcp
  allowed_origins:
    - http://127.0.0.1:8000
    - http://localhost:8000
  draft_only_policy: false
  allow_submissions_stdio: false
  rate_limit_rpm: 120
ai:
  enabled: false
  draft_only_policy: true
  embeddings:
    enabled: false
    dimensions: 1536
    cache_ttl_days: 30
    auto_index_on_save: false
```

## Public Request Routing Order

`SiteRouter` resolves incoming `(Host, path)` requests in strict precedence:

1. **Site selection:** Matched `sites[].url` host + longest segment-aligned `url_prefix`, falling back to the single `default: true` site.
2. **Exact entry URI (`entries_by_uri`):** Published entries with `published_at <= now` (drafts return `404` publicly unless a signed preview token is supplied).
3. **Collection archive:** Static route prefix (e.g., `/articles` for `/articles/{slug}`) only when `{collection}/index.html` or `default.html` exists (otherwise falls through to custom routes or `404`).
4. **Taxonomy routes:** Term URI (`/tags/{slug}`) then taxonomy index (`/tags`), only when a candidate taxonomy or `default.html` template exists (otherwise falls through to custom routes or `404`).
5. **Custom routes** and built-in endpoints (`/sitemap.xml`, `/robots.txt`, `/rss/{collection}.xml`, `/img/*`, `/api/v1/content/*`, `/mcp`).
6. **`404 Not Found`:** `templates/errors/404.html` -> `templates/404.html` -> built-in fallback.

## CLI Command Reference

| Command | Purpose |
| :--- | :--- |
| `stoke new [name] [--site-name "..."] [--preset minimal\|editorial\|agency] [--frontend vite\|none] [--deploy laravel-cloud] [--no-admin] [--admin-name "..."] [--admin-email "..."] [--admin-password "..."]` | Interactively create a new Stoke project in `[name]` (creating it if missing, using it if empty, aborting if non-empty): prompts for website name, explains and selects a preset, optionally creates an initial super-admin account, writes `.env`, runs SQLite migrations, and validates the site (`--deploy laravel-cloud` adds `scripts/install-stoke.sh` and `docs/LARAVEL_CLOUD.md`). |
| `stoke init [--name "..."] [--preset minimal\|editorial\|agency] [--frontend vite\|none] [--deploy laravel-cloud] [--force] [--path <dir>]` | Scaffold starter config, blueprints, content, templates, Vite+ + Tailwind v4 (or static CSS) frontend, `.mcp.json`, `AGENTS.md`, `CLAUDE.md`, and skills in place, then auto-run `stoke validate`. |
| `stoke serve [--host <addr>] [--port <port>] [--worker] [--worker-queues <csv>] [--scheduler \| --no-scheduler]` | Start the HTTP server (automatically binds IPv6 `::` + `$PORT` under `LARAVEL_CLOUD=1`; `--worker` supervises `queue:work` + `schedule:work` inside one container with coordinated `SIGTERM` shutdown). |
| `stoke dev [--host 127.0.0.1] [--port 8000] [--reverb] [--worker] [--no-frontend]` | Run `stoke serve`, the site frontend dev server (`vp dev` / `npm run dev`), and optionally local Reverb (`--reverb`) and a queue worker (`--worker`: `--queue=default,workflows,webhooks,mail,ai,git`) concurrently with prefixed logs and clean Ctrl-C shutdown. |
| `stoke validate [--strict] [--json] [--skip-links] [--path <dir>]` | Validate YAML syntax, `stoke.lock`, Blueprints, content, templates, partials, relations, assets, static `public/` assets, and rendered links/alt text. Exits `0` on pass, `1` on failure. |
| `stoke version [--check] [--json] [--path <dir>]` | Show the installed `stoke` binary version alongside the site's `stoke.lock` version, optional `stoke.constraint`, and locked addons (`--check` exits `1` on mismatch, missing/invalid lockfile, or incompatible addons). |
| `stoke build --static [--out <dir>] [--clean] [--base-url <url>] [--html-style directory\|file] [--include-all-assets] [--path <dir>] [--json]` | Export all published routes, `/sitemap.xml`, `/robots.txt`, `/rss/*.xml`, per-site `404.html`, pre-rendered `/img/*` derivatives, and `public/` static assets into a static deployable bundle. |
| `stoke assets:sync [--folder <dir>] [--dry-run] [--force] [--prune] [--path <dir>] [--json]` | Generate or refresh `.meta/*.yaml` sidecar metadata (intrinsic raster/SVG dimensions, MIME type, bytes, BLAKE3 hash) for hand-copied or updated media assets while preserving editorial fields (`alt`, `caption`, `credit`, `focal_point`, `custom`). |
| `stoke mcp [--read-only] [--draft-only] [--allow-submissions] [--path <dir>]` | Start the embedded `rmcp` server over `stdio` (all logs routed strictly to `stderr`; `stdout` carries only JSON-RPC; pass `--allow-submissions` to opt into `mcp:submissions`). |
| `stoke forms:list [--path <dir>] [--json]` | List configured flat-file forms (`content/forms/*.yaml`) with live open/scheduled/closed status, Automagic URLs, and submission/unread counts. |
| `stoke forms:export <handle> [--format csv\|json] [--status <filter>] [--entry <id>] [--search <q>] [--redact-pii] [--output <file>] [--path <dir>]` | Stream formula-injection-safe CSV or JSON submissions to stdout or a file (with optional `--redact-pii` masking). |
| `stoke forms:prune [--form <handle>] [--dry-run] [--path <dir>] [--json]` | Prune aged form submissions, expired spam rows, and orphaned ephemeral upload files per form privacy retention settings. |
| `stoke token:create --name "<name>" --scopes "<csv>" [--user-id <id>] [--draft-only] [--rate-limit-rpm <rpm>] [--expires-in-days <n>] [--json]` | Mint a scoped Personal Access Token (`stoke_pat_...`) for Streamable HTTP `/mcp` (supports interactive user lookup via `console.search`); prints plaintext once to `stdout`. |
| `stoke token:revoke [--id <id> \| --prefix <prefix>] [--json]` | Revoke an active MCP Personal Access Token (interactive `console.search` when flags are omitted). |
| `stoke user:create [--name "<name>"] [--email "<email>"] [--password "<pw>"] [--super] [--role <handle>] [--json]` | Create a Control Panel user account in the operational database (prompts interactively for omitted fields, using a masked prompt when `--password` is omitted; minimum 12-character password). |
| `stoke user:role [--user <id\|email>] [--role <handle>...] [--clear-roles] [--super \| --no-super] [--json]` | Assign/clear RBAC roles or toggle super-admin status (guards against demoting the last super-admin; interactive search when omitted). |
| `stoke search:reindex [--semantic] [--path <dir>] [--json]` | Rebuild the FTS5 `content_fts` search index (and optional `entry_embeddings` vector index with `--semantic`, skipping unchanged BLAKE3 hashes; isolated lock). |
| `stoke ai:status [--json]` | Show secret-free AI SDK provider readiness, enabled capabilities, daily token budget usage, and stored `agent_conversations` counts. |
| `stoke ai:translate <collection> [entry_id] --to <site> [--missing] [--overwrite] [--dry-run] [--path <dir>] [--json]` | Translate `localizable: true` Blueprint fields and body into a target site as Draft / InReview with Blueprint validation and 1 self-healing retry (isolated lock). |
| `stoke ai:alt-text [--folder <dir>] [--missing] [--apply] [--concurrency <n>] [--path <dir>] [--json]` | Generate accessible alt text and captions for raster assets (dry-run by default; pass `--apply` to write `.meta/*.yaml` sidecars; isolated lock). |
| `stoke ai:seo-fill [--collection <handle>] [--entry <id>] [--site <handle>] [--missing] [--stage-review \| --apply \| --dry-run] [--limit <n>] [--path <dir>] [--json]` | Generate validated SEO metadata for collection entries (dry-run by default; `--stage-review` stages `ai_proposals` for `/cp/ai-inbox`, `--apply` writes directly while respecting `ai.draft_only_policy`; isolated lock). |
| `stoke git:status [--path <dir>] [--json]` | Show Git repository status, configured remote (credentials stripped), `.env` secret readiness, pending batch mutations, worker health, and recent `git_sync_runs`. |
| `stoke git:sync [--commit-only \| --push-only] [--path <dir>] [--json]` | Commit pending allowlisted content changes and push to the configured remote (or open/update a Pull Request in `pull_request` mode) without ever force-pushing. |
| `stoke git:push [--remote <name>] [--branch <name>] [--path <dir>] [--json]` | Push committed local `HEAD` to the configured remote/branch (strictly push-only, zero force-push, non-destructive `rebase --abort` on conflict). |
| `stoke maintenance:prune [--autosaves-days <n>] [--webhooks-days <n>] [--audit-days <n>] [--ai-conversations-days <n>] [--git-syncs-days <n>] [--chunk-size <n>] [--dry-run] [--json]` | Prune aged `draft_autosaves`, `webhook_deliveries`, `audit_logs`, `agent_conversations`, and `git_sync_runs` via keyset `chunk_by_id` (scheduled daily via `with_schedule`; isolated lock). |
| `stoke upgrade [--site-only \| --binary-only] [--version <vX.Y.Z>] [--prerelease] [--dry-run \| --check] [--sync-scaffold] [--no-backup] [--skip-migrations] [--skip-reindex] [--semantic] [--skip-validate] [--strict] [--skip-links] [--path <dir>] [--json]` | Upgrade the `stoke` binary from GitHub Releases (verifying `SHA256SUMS.txt` and `--version` smoke check) and upgrade the site workspace in place (Git dirty warning, `stoke.lock` preflight/sync, SQLite `VACUUM INTO` backup, DB migrations, Agent Skills sync, editable scaffold drift check/sync, CP override & `.env` advisories, FTS5/semantic reindex, and `stoke validate`). |
| `stoke skills:sync [--check] [--no-overwrite] [--force] [--path <dir>]` | Refresh the 6 Stoke-managed `.agents/skills/stoke-*/SKILL.md` files from the binary after upgrades. |

## Embedded MCP Server (Tools, Resources, Prompts & Security)

Prefer MCP tools over manual file edits so schema validation, atomic writes, graph reloads, and audit logging happen automatically.

### Transports, Identity & Fail-Closed Guardrails

- **Local `stdio` (`.mcp.json`):** Zero-config command `["mcp"]`. Pass `--read-only` (only `mcp:read`) or `--draft-only` (omits `mcp:publish`) to restrict privileges.
- **Remote Streamable HTTP (`/mcp`):** Mounted statelessly (bypassing session cookies and CSRF). Enforces `Origin` + `Host` allowlists (DNS-rebinding defense -> `403`), constant-time SHA-256 `Authorization: Bearer stoke_pat_...` verification (`401`), `Mcp-Session-Id` token binding (`403`), and per-token sliding-window rate limits (`429`).
- **Multi-project server identity:** During MCP `initialize`, `StokeMcpServer` dynamically advertises the workspace's sanitized `brand.name` and configured site URLs in server title, description, and instructions so multi-project clients route calls accurately. `/cp/settings/tokens` emits slugified remote server keys (`stoke-<brand-slug>`) for Claude Code and Cursor HTTP configs while keeping local `stdio` `.mcp.json` as `"stoke"`.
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
- **Scopes:** `mcp:read`, `mcp:schema`, `mcp:write`, `mcp:publish`, plus opt-in **`mcp:submissions`** (visitor form submission PII — off by default on new PATs and `local_stdio`, NEVER matched by `mcp:*`). When `draft_only_policy: true` or `mcp:publish` is missing, `upsert_entry` downgrades `published` and `scheduled` writes to `in_review`, returns `policy_downgraded_to_draft: true`, and logs an `editorial_reviews` record; `update_asset_meta` stages an `ai_proposals` (`alt_text`) record without mutating `.meta/*.yaml` until approved in `/cp/ai-inbox`.

### Complete Tool, Resource & Prompt Index (33 Tools, 10 Resources, 4 Prompts)

- **Introspection (`mcp:read`):** `get_site_map`, `list_blueprints`, `get_blueprint_json_schema`, `query_entries`, `search_content`, `semantic_search`, `get_entry`, `query_terms`, `get_term`, `list_assets`, `list_forms`, `get_form`.
- **Authoring & Scaffolding (`mcp:schema` / `mcp:write` / `mcp:publish`):** `create_collection`, `create_taxonomy`, `delete_taxonomy`, `create_blueprint`, `upsert_entry`, `delete_entry`, `upsert_term`, `delete_term`, `upsert_global`, `upsert_navigation`, `update_asset_meta`, `upsert_form`, `delete_form`, `scaffold_template`.
- **Form Submissions (`mcp:submissions` — opt-in PII scope):** `query_submissions`, `get_submission`, `triage_submission`, `summarize_form_submissions` (visitor strings wrapped in `<untrusted_submission_data>` delimiters; attachments metadata-only).
- **Verification (`mcp:read`):** `validate_project`, `render_route_preview`, `check_broken_links`.
- **Resources (`mcp:read`):** `stoke://site/map`, `stoke://blueprints/{namespace}/{handle}`, `stoke://blueprints/{namespace}/{handle}/schema.json`, `stoke://content/{collection}/{slug}`, `stoke://templates/{path}`, `stoke://validation/report`, `stoke://assets/missing-alt`, `stoke://assets/{path}/meta`, `stoke://forms/{handle}`, `stoke://forms/{handle}/schema.json`.
- **Prompts & Autocomplete (`mcp:read`):** `generate_alt_text`, `translate_missing_locales`, `fill_seo_metadata`, `editorial_audit` (grounded workspace snapshots wrapped in `<workspace_data>` delimiters), plus `completion/complete` autocomplete for prompt arguments and `stoke://` resource template variables.

## Sibling Skills

- Blueprints, fieldtypes, validation, and blocks -> `.agents/skills/stoke-blueprints/SKILL.md`
- Public MiniJinja templates and Data Cascade -> `.agents/skills/stoke-templating/SKILL.md`
- Collections, taxonomies, globals, navs, and localization -> `.agents/skills/stoke-content-modeling/SKILL.md`
- Media transforms, sidecar metadata, and SEO -> `.agents/skills/stoke-media-seo/SKILL.md`
- Control Panel React/Inertia, design tokens, and workflows -> `.agents/skills/stoke-control-panel/SKILL.md`

## Anti-Patterns

- Never edit `storage/stoke.sqlite` directly; use CLI commands, CP routes, or MCP tools.
- Never assume a manual YAML edit is valid without running `validate_project` or `stoke validate --strict`.
- Never write non-JSON-RPC output to `stdout` when invoking `stoke mcp`.
- Never configure wildcard origins (`*`) in `mcp.allowed_origins`; always list explicit scheme, host, and port.
