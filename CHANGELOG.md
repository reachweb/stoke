# Changelog

All notable changes to **Stoke CMS** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added

- **Public Frontend Kickstart (Vite+ & Tailwind CSS v4):**
  - Default `stoke init --frontend vite` starter scaffolding `package.json` (Vite+ `vp`, `@tailwindcss/vite`, `tailwindcss` v4, `@tailwindcss/typography`, `laravel-vite-plugin`), `vite.config.js` (with `fmt`/`lint` ignore patterns protecting CMS flat files), `resources/css/site.css`, `resources/js/site.js` (progressive vanilla ES module mobile nav), `public/favicon.svg`, Tailwind v4 MiniJinja templates, and a pre-compiled starter `public/build/` bundle so `stoke init && stoke validate --strict && stoke serve` works before `npm install`.
  - Zero-Node static CSS mode (`stoke init --frontend none`) scaffolding `public/css/site.css` with zero `package.json` or JavaScript.
  - Unified local development supervisor `stoke dev [--host] [--port] [--reverb] [--no-frontend] [--pm auto|vp|npm|pnpm|bun] [--path]` running `stoke serve`, Vite+ HMR, and optional Reverb concurrently with prefixed logs, Unix process-group `SIGTERM` shutdown, and stale `public/hot` cleanup.
  - Context-free public template helpers `{{ vite(...) }}` (variadic & list args, mtime-cached manifest resolution, `modulepreload` & SRI `integrity`, `APP_ENV=local`-only `public/hot` HMR) and `{{ asset(...) }}` (percent-encoded `public/` URL resolution) in `crates/stoke-templates/src/vite.rs`.
  - Dedicated developer guide in `docs/FRONTEND.md`.
- **Control Panel Visual Click-to-Edit Overlays (`V2.1`):**
  - Preview-only `{{ stoke_field(path, label=none) }}` and `{{ stoke_block(block, field=none) }}` MiniJinja helpers plus zero-wrapper-`<div>` automatic `render_blocks()` root-tag instrumentation gated by `RenderScope.visual_edit_markers` (zero `data-stoke-*` leakage on public SSR, static export, or MCP previews).
  - Idiomorph-safe parent-hosted Split-Screen Live Preview overlay layer (`PreviewClickToEditOverlay`), compact `Click to edit` toolbar toggle (`Cmd+Shift+E` / `Ctrl+Shift+E`, `localStorage`-persisted), hover/selected coral outlines with smart flip-below pill placement, bidirectional Editor ↔ Preview focus sync, Replicator & Aesop block quick actions (`↑`, `↓`, `EyeOff`), floating 336px right-edge `Details` sheet (`Esc` close, zero backdrop blur), and dismissible empty-template notice strip with `Copy helper`.
  - Updated `stoke init` starter templates with `{{ stoke_field(...) }}` markers, embedded templating/CP agent skills, and dedicated developer guide in `docs/LIVE_PREVIEW.md`.
- **Local DX & Licensing:**
  - `herd.yml` scaffolded by `stoke init` for one-step Laravel Herd local hosting, plus root MIT `LICENSE`.
  - Operational `cache` and `jobs` SQL migrations and helpful HTTP `503` guidance on `/cp` when migrations have not yet been run.

### Changed

- **Framework Upgrade (`laravel-rust v0.1.5` → `v0.4.0`):**
  - Upgraded `laravel-rust` to `v0.4.0` (`inertia-laravel-rust v0.1.2`, native `rusqlite`/`tokio-postgres` DB drivers, SQLite `BEGIN IMMEDIATE` writable transactions), aligned `rustls` to `aws_lc_rs` + `prefer-post-quantum`, and upgraded `ulid` to `3` (`Ulid::generate()`).
  - Migrated module-level `laravel::db::migrations!`, `Transaction`, `Connection`, `SqliteOptions`, `RequestGuard::user(&mut Request)`, removed redundant manual `sqlx` impls on `TokenHash` (covered by `#[derive(laravel::Newtype)]`), and added idempotent forward-only migration `2026_12_20_000011_add_jobs_queue_id_index` for deployments upgraded from `v0.1.5`.
  - Adopted `v0.3+` CSRF `403 Forbidden` + `X-CSRF-Error: token-mismatch` (`TokenMismatch`) with an Inertia `errors.render` handler that redirects expired `X-Inertia: true` CP visits back (`303 See Other`, ignoring cross-origin `Referer`) with a session-expired flash while keeping JSON/AJAX & `/broadcasting/auth` rejections on `403`.
  - Preserved `Router::fallback(public::resolve)` (`GET`/`HEAD`-only in `v0.3+`, keeping `public/` static file serving ahead of public SSR) and verified automatic JSON `404`/`405` on `/api/*`.
  - Refreshed `docs/LARAVEL_RUST_COMPAT.md`, `docs/DEPLOYMENT.md` (`SERVER_IDLE_TIMEOUT=75`, remember-me & `queue:clear --force` rollout notes, `aws-lc-rs`/`cmake` build prerequisites), `docs/QUICKSTART.md`, `docs/BENCHMARKS.md` (updated 2,050-entry Criterion & `zero_to_site` baselines), `README.md`, `AGENTS.md`, and embedded Agent Skills.
  - Migrated `crates/stoke-core/src/search/sqlite_fts5.rs` from `sqlx` to bundled `rusqlite 0.43` (`prepare_cached` + `BEGIN IMMEDIATE` transactions), removing `sqlx` completely from the workspace and `Cargo.lock`, adopted `#[derive(laravel::Enum)]` on operational enums (`WorkflowRunStatus`, `ScheduledPublishOutcome`, `EditorialApprovalOutcome`, `FrontendPm`), and added `cmake` alongside `nasm` in `Dockerfile`'s `rust-builder` stage for `aws-lc-rs`.
- **Control Panel Asset Isolation (`/vendor/stoke-cp/`):**
  - Moved Control Panel Vite output and HMR hot file to `public/vendor/stoke-cp/` (URL prefix `/vendor/stoke-cp/`, hot file `public/vendor/stoke-cp/hot`) across `vite.config.ts`, `build.rs`, `src/embedded_cp.rs` (with mtime-cached on-disk manifest reads), `HandleInertiaRequests`, `StokeSecurityHeaders`, `Dockerfile`, and CI/release workflows so site developers completely own `public/build/` and `public/hot`.
- **Validation, Live Preview & Static Export:**
  - `LinkChecker` (`stoke validate`) forces manifest mode (`allow_vite_hmr = false`) and checks local `<link rel="stylesheet|icon|apple-touch-icon|modulepreload">`, `<script src>`, `<img>`, and `<a>` references against `public/` (with safe UTF-8 percent-decoding).
  - Split-Screen Live Preview (`/cp/preview/{token}`) dynamically permits validated local `public/hot` HTTP/WebSocket origins in its iframe CSP strictly when `APP_ENV=local`.
  - `StaticExporter` (`stoke build --static`) forces manifest mode and copies `public/**` assets (`build/assets/*`, `favicon.svg`, fonts) into `dist/` while excluding `public/hot`, `public/build/manifest.json`, dotfiles, symlinks, `public/vendor/stoke-cp/`, and already-claimed CMS paths.
  - `scaffold_template` MCP tool auto-detects Vite workspaces and wires `vite()`/`asset()` into generated layouts.
  - Starter `config/stoke.yaml` resolves site canonical URLs and MCP allowed origins from `${APP_URL:-http://127.0.0.1:8000}` and removes duplicate `body` fields and Stoke branding from starter content.

### Fixed

- Fixed `HtmlLinkSink` (`crates/stoke-templates/src/links.rs`) where duplicated tag arms inside the `<img>` attribute match could enter `Rawtext`/`Rcdata` mode on `<img style="..." title="...">` and skip validating the rest of the page.
- Hardened `STOKE_CP_PREFIX` / `STOKE_MCP_HTTP_PATH` env resolution, `stdio` MCP workspace SQLite DB resolution, on-disk ETag verification, and CP Markdown body editing.
- Hardened Click-to-Edit Live Preview overlays and root-tag parser: split iframe `load` vs. `Idiomorph` morph revisions to avoid listener teardown/cursor flicker on keystrokes, keyed pill width measurement by target to prevent right-edge clamping glitches, routed sidebar-placed block jumps into `Details` with post-mount cross-tab auto-expand, guarded `Details` `Esc` dismissal against nested modals/alertdialogs, added clipboard `execCommand` fallback with honest failure toasts, prevented unintended clicks on unannotated preview links while Click-to-Edit is ON, upgraded `find_tag_end` for unquoted HTML5 attributes ending in `/`, and suppressed unresolvable `_stoke_field` handles on nested sub-blocks.

---

## [0.1.0] — 2026-12-19

Initial complete release covering Phases 0–6 of Stoke CMS on `laravel-rust v0.1.5` (public beta).

### Added

- **Workspace & Core Flat-File Engine (Phases 0–1):**
  - Modular Rust 2024 Cargo workspace (`stoke`, `stoke-core`, `stoke-templates`, `stoke-media`, `stoke-mcp`, `stoke-git`) with `src/compat/` adapters insulating `laravel-rust v0.1.5` Inertia, Durable Workflow, and Storage contracts.
  - Brand & CMS configuration loader (`config/stoke.yaml`) supporting `${ENV_VAR}` interpolation, `STOKE_*` overrides, and strict YAML 1.2 validation (`serde-saphyr`).
  - `SafePath` sandbox, atomic temp-file/`fsync`/`rename` writer, and deterministic `IndexMap` YAML frontmatter codec (zero-byte diffs on unchanged round-trips).
  - Full schema engine: YAML Blueprints, Sections, reusable `import:` Fieldsets, global Blocks, all 18 native fieldtypes, `show_when`/`hide_when` two-scope conditions, runtime validator with field-path diagnostics, and Draft 2020-12 JSON Schema compiler.
  - Lock-free `ContentStore` (`ArcSwap<ContentGraph>`) with secondary indexes, backlinks, debounced `notify` watcher with self-echo suppression, `EntryQuery`, cycle-safe `Augmenter`, and SQLite FTS5 BM25 search with XSS-safe `<mark>` snippets.
- **Zero-JS Templating, Media Pipeline, SEO & Content API (Phase 2):**
  - Multi-site `SiteRouter`, 7-layer `DataCascade`, CMS-owned MiniJinja `TemplateEngine` with `LazyEntry`, custom filters (`markdown`, `date_format`, `widont`, `truncate_words`, `reading_time`, `slugify`, `absolute_url`, `image`) and global functions (`collection`, `entry_by_id`, `nav`, `taxonomy`, `global`, `picture`, `render_blocks`, `seo_head`).
  - Pure-Rust `stoke-media` pipeline: `MediaDisk`, `.meta/*.yaml` sidecar metadata, allowlist SVG sanitizer, HMAC-SHA256 signed `/img/custom/*` URLs, named presets (`/img/{preset}/*`), and linear-light `fast_image_resize` WebP/AVIF/JPEG/PNG transforms with BLAKE3 disk caching and 4-layer decompression-bomb guards.
  - Zero-plugin SEO (`seo_head()`, Open Graph, Twitter Cards, reciprocal `hreflang`, JSON-LD `@graph`, `/sitemap.xml`, `/robots.txt`, `/rss/{collection}.xml`, `/{site_prefix}/rss/{collection}.xml`).
  - `ProjectValidator`, `html5ever` `LinkChecker`, `stoke validate [--strict] [--json]`, read-only Public Content API (`/api/v1/content/*`), tag-invalidated `StaticHtmlCache`, and SSRF-hardened outgoing webhooks.
- **Embedded MCP Server & Agent Skills (Phase 3):**
  - Pure-Rust `rmcp` MCP server (`stoke-mcp`) supporting `stderr`-clean local `stdio` (`stoke mcp`) and fail-closed Streamable HTTP (`/mcp`) with DNS-rebinding (`Origin`/`Host`) checks, constant-time SHA-256 PAT authentication (`stoke token:create`), session binding, and per-token rate limiting.
  - 16 annotated MCP tools, 6 `stoke://` resources, structured self-healing `McpToolError` envelopes, and draft-only agent policies.
  - `stoke init` (`minimal`, `editorial`, `agency` presets) scaffolding `.mcp.json`, `AGENTS.md`, `CLAUDE.md`, and 6 embedded `.agents/skills/stoke-*/SKILL.md` skills synchronized via `stoke skills:sync`.
- **Control Panel Studio (Phase 4):**
  - React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` + Inertia v3 authoring studio styled with the Ink & Coral three-layer CSS token system and white-label accent injection.
  - Session auth, `/cp/setup` first-run wizard, `stoke user:create`, RBAC middleware, `Cmd+K` Command Palette + FTS5 search, LIFO `Cmd+S` save registry, Collection & Taxonomy `@tanstack/react-table` grids with bulk actions, and `Ajv2020` Blueprint-to-Form renderer across all 18 fieldtypes.
  - TipTap v3 Aesop rich-text & inline block editor, `@dnd-kit` Replicator & Navigation/Page Tree builders, stacked Slideout Drawers, Asset Manager with interactive Focal Point Editor, Blueprint Visual Builder, Globals editor, and Brand Settings.
- **Live Preview, Durable Workflows, Git, AI Inbox & Multi-Site (Phase 5):**
  - Laravel Reverb WebSocket channels (`cp.preview.{token}`, `cp.entry.{collection}.{id}`, `cp.ai.inbox`), split-screen `Idiomorph` Live Preview with transient overlays and polling fallback, co-editor presence, and BLAKE3 ETag HTTP `409 Conflict` field-level merge review.
  - Durable `ScheduledPublishWorkflow` (nonce-guarded rescheduling) and `EditorialApprovalWorkflow` (`editorial_reviews` + `PublishPopover`), provisional draft auto-saves vs. immutable revisions with field diff/restore.
  - `stoke-git` (`gix` reads + allowlisted `git` commits) and CP Git diff/commit viewer, live `.live()` AI / MCP Activity & Approval Inbox (`/cp/ai-inbox`) and PAT manager (`/cp/settings/tokens`), and multi-site localization with `origin_id` drift review.
- **Security Hardening, Benchmarks, Static Export & Production Readiness (Phase 6):**
  - Adversarial security test suite (`tests/integration/security_suite.rs`) and per-request nonce-based CP `Content-Security-Policy` middleware (`StokeSecurityHeaders`).
  - Reproducible 2,050-entry Criterion benchmark suite (`benches/content_engine.rs`), live HTTP load harness (`scripts/bench_http.sh`), and verified baselines in `docs/BENCHMARKS.md` (0.80 ms median / 1.11 ms p99 uncached rich article SSR; 171 ns static cache hits; 1.79 ms FTS5 search; 58.5 MiB physical memory).
  - Automated "Zero-to-Site" MCP agent benchmark harness (`tests/agent_benchmark/zero_to_site.rs`) and live external agent prompt rubric (`tests/agent_benchmark/prompts/studio_site.md`).
  - Context-free static site exporter (`stoke-templates::StaticExporter`, `stoke build --static`), multi-stage `Dockerfile` (`runtime` + size-optimized `runtime-distroless`), `docker-compose.yml` (SQLite default + optional Reverb & Postgres profiles), and full operator documentation (`README.md`, `docs/QUICKSTART.md`, `docs/BLUEPRINT_REFERENCE.md`, `docs/MCP_GUIDE.md`, `docs/DESIGN_SYSTEM.md`, `docs/DEPLOYMENT.md`).
