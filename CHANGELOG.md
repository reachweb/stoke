# Changelog

All notable changes to **Stoke CMS** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [0.4.5] — 2027-01-02

Release adding one-click Laravel Cloud deployment (`--deploy laravel-cloud`, verified `scripts/install-stoke.sh`, `LARAVEL_CLOUD=1` IPv6/proxy/Postgres/R2 auto-wiring), pure-HTTPS GitHub Git Data API content sync (`git.transport: github_api`), single-container `stoke serve --worker` / `--scheduler` supervision, cloud-backed private form uploads, multi-replica Live Preview & distributed HTML cache invalidation, and signed inbound GitHub sync webhooks (`T12.1`–`T12.13`).

### Added

- **Laravel Cloud Zero-Config Boot, Storage Topology & Proxy Alignment (`T12.1`–`T12.2`):**
  - Integrated `laravel-rust v0.7.0`'s `LARAVEL_CLOUD=1` detection (`src/compat/cloud.rs`) so Stoke automatically binds IPv6 `::` on `$PORT`, trusts Laravel Cloud forwarded headers and host validation (`TrailingSlashMiddleware`), bridges both `DATABASE_URL` and split `DB_*` PostgreSQL variables with `sslmode=require`, and exposes `STOKE_DB_STATEMENT_CACHE_CAPACITY` for PgBouncer / Neon transaction poolers.
  - Added automatic `LaravelCloudDisk` (`LARAVEL_CLOUD_DISK_CONFIG`) detection and `STOKE_STORAGE_DISK` / `STOKE_MEDIA_DISK` / `STOKE_FORMS_UPLOAD_DISK` selection so attached Laravel Cloud Object Storage (R2) public buckets serve CMS media without editing `config/stoke.yaml` (and extend Control Panel CSP `img-src` / `media-src`), while private form uploads fail closed (`503`) unless backed by a dedicated private disk.
- **Cloud-Backed Form Uploads (`T12.3`–`T12.4`):**
  - Refactored `FormUploadService` onto `StokeDisk` and mounted it on `AppState` so visitor form attachments support S3/R2 private buckets alongside local private storage, with strict `_private/` namespace isolation across public delivery, Control Panel Asset Manager, MCP completions, and static export, plus resilient batch deletion (`delete_many`).
- **Stateless GitHub Git Data API Transport & Durable Mutation Snapshots (`T12.5`–`T12.7`):**
  - Added `git.transport: auto | local_cli | github_api` and `git.repository: owner/repo` (`STOKE_GIT_TRANSPORT`, `STOKE_GIT_REPOSITORY`) plus dual-driver migration `2027_01_01_000019_add_git_mutation_payloads` storing allowlisted file snapshots (`content_base64` / `sha256`) durably in `git_pending_mutations`.
  - Added pure-HTTPS GitHub Git Data REST API commits (`crates/stoke-git/src/github_api_sync.rs`) supporting `direct` and `pull_request` push modes, strict `"force": false`, multi-author `Co-authored-by:` trailers, non-fast-forward conflict detection and quarantine (`conflict:*` with atomic `conflict:claiming:*` PR recovery), and zero `.git` directory or shared volume requirements between web and worker pods.
- **Single-Container Process Supervision (`stoke serve --worker` / `--scheduler`) (`T12.8`–`T12.9`):**
  - Extracted a shared `ChildSupervisor` (`src/console/supervisor.rs`) for `stoke dev` and `stoke serve`, adding `--worker`, `--scheduler`, `--no-scheduler`, and `--worker-queues` (plus `STOKE_EMBEDDED_WORKER`, `STOKE_EMBEDDED_SCHEDULER`, `STOKE_WORKER_QUEUES`) so one container runs HTTP + `queue:work` + `schedule:work` with coordinated `SIGTERM` shutdown and automatic skip on `QUEUE_CONNECTION=sync` or `discard`.
- **Control Panel GitHub API UI, `--deploy laravel-cloud` Scaffold & Binary Installer (`T12.10`–`T12.11`):**
  - Upgraded `/cp/git` and `/cp/settings/git` for `github_api` mode (transport selector, `owner/repo` field, pending Postgres mutation queues, remote status/history, and one-click conflict-branch PR recovery without a local `.git` repository).
  - Added `--deploy laravel-cloud` to `stoke new` and `stoke init`, scaffolding `scripts/install-stoke.sh` (POSIX shell installer that downloads and SHA-256-verifies the prebuilt Linux/macOS binary matching `stoke.lock` into `./bin/stoke`), `"build:cloud"` in `package.json`, and `docs/LARAVEL_CLOUD.md`.
- **Multi-Replica Live Preview, Distributed HTML Cache Epochs & Signed GitHub Sync Webhook (`T12.12`–`T12.13`):**
  - Mirrored Split-Screen Live Preview snapshots (`stoke:preview:{token_id}`) in shared `CACHE_STORE` (`redis` / `database`) with typed Tier-2 `FieldValue` fidelity (`Date`, `DateTime`, `Aesop`, `Replicator`) and constant-time owner/session verification across replicas.
  - Added distributed static HTML cache epoch synchronization (`stoke:html_cache:epoch`) so content invalidations propagate across horizontally scaled web pods.
  - Added signed inbound GitHub push webhook (`POST /api/v1/webhooks/github-content-sync`, `STOKE_GIT_WEBHOOK_SECRET`, 2-minute timeout, RAII delivery dedup guard, force-push tree reconciliation, and write-locked `ContentStore` reload preserving local pending mutations) alongside `STOKE_GIT_SYNC_ON_BOOT=true` startup reconciliation.

### Changed

- **Deployment note:** Run `stoke migrate --force` (or `stoke upgrade --site-only`) on deploy to apply `2027_01_01_000019_add_git_mutation_payloads`.

### Fixed

- **CLI `--path` Environment Isolation & Storage Hardening:** Captured inherited process environment variables before CWD `.env` export so `--path <OTHER_DIR>` commands never leak the caller's `.env` or remote S3/R2 buckets; isolated `build_isolated_storage_context` from ambient `MAIL_MAILER`; and enforced canonical/ancestor symlink checks so local private upload roots cannot overlap the workspace root, `public/`, or public media root.
- **GitHub API Sync Reliability:** Prevented `403` auth errors from triggering cached-token retries or returning false `UpToDate` results in `pull_request` mode, ordered inbound blob fetches before disk deletes and upserts (pruning empty parent directories and handling case-only renames safely), expanded `get_content_object_type_at_ref` response limits to 8 MiB, and moved webhook `last_synced_tip` tracking to per-replica memory so multi-replica deployments never skip local reloads.

---

## [0.4.4] — 2027-01-01

Release adding `stoke.lock` and `stoke version`, `stoke assets:sync`, Live Preview entry click-through, per-site localized alt text, `translations()`, `trailing_slash` and `--html-style file` static export options, built-in gzip and `Cache-Control` for `public/` assets, a Control Panel **View site** link, graceful CLI preflight errors, a full-stack security hardening wave, and broad performance optimizations across startup, rendering, search, media, HTTP caching, SQL indexes, and the Control Panel bundle.

### Added

- **Workspace Lockfile (`stoke.lock`) & `stoke version`:**
  - Added forward-compatible `stoke.lock` (`lockfile_version: 1`, pinning `stoke.version`, optional `stoke.constraint`, and locked `addons` entries with semver compatibility rules), generated by `stoke new` and `stoke init`, synced automatically by `stoke upgrade`, and checked by `stoke validate`.
  - Added `stoke version [--check] [--json] [--path <DIR>]` (`alias: stoke:version`) to compare the installed binary against `stoke.lock` and verify addon compatibility in CI.
- **Asset Sidecar Sync (`stoke assets:sync`):** Added `stoke assets:sync [--folder <DIR>] [--dry-run] [--force] [--prune] [--path <DIR>] [--json]` to generate and refresh `.meta/*.yaml` sidecars for hand-copied or updated assets (raster/SVG dimensions, MIME types, byte sizes, and BLAKE3 hashes) while preserving editorial metadata (`alt`, `caption`, `credit`, `focal_point`, `custom`) with zero-byte diffs on unchanged files.
- **Per-Site Localized Asset Alt Text:** `.meta/*.yaml` sidecars now support per-site alt-text maps (`alt: { en: "...", fr: "..." }`) alongside plain strings, resolved along each site's `fallback_site` chain in `picture()`, `og:image:alt`, Control Panel Asset Details, MCP `update_asset_meta`, and AI alt-text proposals.
- **Live Preview Entry Click-Through & `{{ stoke_entry(item) }}`:** Split-Screen Live Preview now lets editors click entries rendered from `collection()` loops, `entry_by_id()`, entry relations, or explicit `{{ stoke_entry(item, label=none) }}` markers to edit them in a `SlideoutDrawer` with live Idiomorph refresh on save. The **Collections** group in the Studio Rail now opens by default while remembering explicit collapse.
- **View Site Link in the Control Panel:** The top bar now links to the active site's public homepage in a new tab next to the account menu (icon-only on small screens), following the site switcher on multi-site installs and staying on the current host for local and staging panels.
- **Multi-Site Translations Helper & Nested Localizable Fields:**
  - Added `entry.translations` and `translations(entry=..., fallback="home")` in MiniJinja for language switchers across entries and taxonomy terms.
  - Added support for `localizable: true` inside nested `group` and `replicator` block fields.
- **Trailing-Slash Policy, Static Export Modes & HTTP Asset Optimization:**
  - Added top-level `trailing_slash: never | always` in `config/stoke.yaml` (default `never`) with canonical `301` redirects in `stoke serve`, plus `stoke build --static --html-style directory|file` (emitting flat `.html` files for Cloudflare Pages pretty URLs) and `--include-all-assets`.
  - Added built-in gzip compression (`Accept-Encoding` negotiation, `Vary: Accept-Encoding`, and weak `ETag` conversion) and default `Cache-Control` headers for static files under `public/`.
- **Media & SEO Controls:**
  - Added `media.max_avif_pixels` in `config/stoke.yaml` (default `2,073,600`, hard cap `16,777,216`) so `picture()` skips oversized AVIF widths and validates early; capped `picture()` fallback `<img>` widths (`<= 1600px`) and added `style`, `fetchpriority`, and art-direction `sources` kwargs.
  - Added optional per-site `sites[].og_locale`, custom `@graph` nodes via `seo_head(json_ld=...)`, and localized 404 titles via translations (`errors.404.title`), `globals.seo` (`not_found_title` / `error_404_title`), and `seo_title`.
- **Operational SQL Performance Indexes:** Added dual-driver migration `2026_12_31_000018_add_operational_performance_indexes` with 5 composite indexes on `editorial_reviews`, `revisions`, `audit_logs`, `ai_proposals`, and `entry_embeddings`.

### Changed

- **Full-Stack Performance Optimizations:**
  - **Startup & validation:** Added `SafePath::resolve_listed`, multi-threaded collection loading and validation (up to 8 threads for collections with 128+ files), and validation-pass asset lookup caching — cutting 2,050-entry `ContentGraph::build` cold boot from 433 ms to 77 ms and `stoke serve` cold start to first page from 230 ms to 96 ms. Parallelized `stoke validate` (~10× faster on 1,773 routes) and `stoke build --static` (~3× faster with bounded concurrent streaming writes).
  - **Core graph, rendering & media:** Added O(1) `ContentGraph` indexes (`resolved_blueprints`, `entries_by_term`, `translation_cluster_ids`), `LazyLock` `ammonia` sanitizer and plain-text Markdown extraction, `ArcSwap<TemplateSnapshot>` with in-memory template lookup, generation-cached `DataCascade` base layers, unified bounded sidecar metadata caching with `(dev, ino)` verification, pre-crop before linear-u16 image resize, and fast-path `/img/*` `304 Not Modified`.
  - **Search, HTTP caching & API:** Added a SQLite FTS5 WAL reader pool with `prepare_cached` and generation-tracked sync, routed `/api/v1/content/search` through FTS5 (~22× faster single-client latency), added generation-keyed `ETag` / `304` on public Content API collection and entry endpoints, and added pre-gzipped single-`Bytes` caching with singleflight coalescing on `StaticHtmlCache`, `/sitemap.xml`, and `/rss/*.xml`.
  - **Control Panel & release binary:** Split non-Inertia CP endpoints (`/assets/file/*`, `/api/search`, `/api/ai/*`, autosaves, preview renders) out of `HandleInertiaRequests`, parallelized shared props queries via `tokio::join!`, indexed asset backlinks with `AssetCatalogCache` (eliminating quadratic `GET /cp/assets` scans), removed unused `ajv`/`ajv-formats`/`@laravel/echo-react`, lazy-loaded Aesop and Reverb Echo chunks, added `Vary: Accept-Encoding` to pre-gzipped embedded CP assets, and enabled `lto = "thin"` + `strip = "symbols"` in `[profile.release]` (reducing the release binary by ~30%).
  - **Deployment note:** Run `stoke migrate --force` (or `stoke upgrade --site-only`) on deploy to apply `2026_12_31_000018_add_operational_performance_indexes` and update `stoke.lock`.

### Fixed

- **Security Hardening:**
  - **Media & cache isolation:** Blocked unauthenticated `/img/{preset}/*` and `/img/custom/*` transforms on `visibility: private` disks; bypassed `StaticHtmlCache` and suppressed public `Cache-Control` on CMS pages rendering `{{ form(...) }}` or `{{ form_open(...) }}` so signed anti-spam tokens and Altcha challenges are never shared across visitors.
  - **Control Panel & MCP authorization:** Added strict `CpOriginGuard` (`Origin` + `Sec-Fetch-Site: same-origin` + HTTP/2 authority checks) and `Cache-Control: private, no-store` on CP responses; enforced `entries.publish` checks on bulk draft/delete, `submit-review`, `revert_to_draft`, `destroy` (with TOCTOU `expected_etag`), and scheduled revision restores; enforced `draft_only_policy` / `mcp:publish` on `scaffold_template`, `create_collection`, `create_blueprint` (live/shared namespaces), and `create_taxonomy`; closed MCP token-minting escalation (super-admin-only `mcp:schema` and strict `mcp:submissions` checks); scoped `/cp` dashboard, shared props, asset search, and AI Studio endpoints strictly by RBAC; and enforced `ai.draft_only_policy` approvals on AI Studio `update_asset_meta` (`credit` / `focal_point`).
  - **SVG, proxy, lockout & input hardening:** Fixed an `O(N²)` XML entity decoding DoS in the SVG sanitizer (and offloaded sanitization from Tokio async workers), blocked CSS `image-set()`/`cross-fade()`/`src()` external URLs, and rejected `/*`/`*/` CSS comments fail-closed; fixed `POST /cp/login` rate limiting to enforce the full 15-minute lockout window; fixed `TrailingSlashMiddleware` to read `STOKE_TRUSTED_FORWARDED_HEADERS` (including `.env`), match proxy CIDRs, and validate the rightmost `X-Forwarded-Host` authority; rejected backslash protocol-relative URLs (`/\evil.example`) in navigation, form redirects, and Markdown preview; escaped prompt-injection delimiters in SEO and Translator agents; and hardened public JSON form origin/Referer checks, honeypot oracle parity, export memory bounds, and IPv6 PII redaction.
- **Multi-Site, Templates, SEO & Static Export:**
  - Resolved related entries and entry links on secondary sites to the active site's localized sibling along `fallback_site` chains (with `public_nav_entry_uri` avoiding 404 nav URLs when `fallback_site` is unset), inherited fallback-site fields when validating and saving globals, and included `site.url_prefix` in `entry.uri`, `term.uri`, and link URLs.
  - Stabilized the Control Panel multi-site locale switcher (fixed inspector position for `LocalizationPanel`, full-width locale links, preserved Blueprint tab and scroll positions across Entries and Globals, and preserved HTTP method/payload when replaying blocked Inertia visits).
  - Rendered SVG assets as plain `<img>` in `picture()` and raw URLs in `| image(...)`, unified audio/video MIME extension inference (including ISO-BMFF `.m4a`), unified multi-site `Organization`/`WebSite` JSON-LD while preserving raw `organization_logo`, stopped escaping forward slashes as `&#x2f;` in HTML output, generated localized per-site `404.html` pages in static export, and scanned `<audio>`, `<video>`, `data-*`, JSON-LD, and entity-encoded `/img/custom/` URLs during export.
- **Graceful CLI Errors & `-v` / `--verbose` Diagnostics:** Validated commands, flags, typos (`did you mean ...`), `-q`/`-v` conflicts, and subcommand `--help` before loading `.env` or booting `StokeCoreProvider`, printed direct hints for missing production signing keys, suppressed noisy server error dumps on one-off CLI failures, and wired `-v`/`-vv`/`-vvv` for structured error details, backtraces, and debug/trace logs.
- **Starter Scaffold:** Declared Node `^22.18.0` engines with unsupported-version warnings, excluded `.claude/**` from `vp check`, ignored `.claude/settings.local.json`, and updated starter `AGENTS.md` references to 20 fieldtypes.

---

## [0.4.3] — 2026-12-30

Release adding the flat-file Forms Engine, Automagic standalone `/f/{handle}` pages, queued Connect notifications, 5-layer anti-spam, Control Panel Forms workspace, and opt-in `mcp:submissions` MCP tools (`R11.1`, `T11.1`–`T11.9`), along with the interactive `stoke new` project wizard and interactive `stoke user:create` prompts.

### Added

- **Forms Engine, Automagic URLs, Connect, Anti-Spam & Opt-In MCP (`R11.1`, `T11.1`–`T11.9`):**
  - Added `FieldType::{File, Time}` (20 built-in fieldtypes total, each with a unique 14px Lucide icon), `BlueprintFieldEntry::Presentation` layout items, and `ValidationRule::{Accepted, Phone}` in `crates/stoke-core/`, alongside flat-file `FormConfig` (`content/forms/{handle}.yaml`) and form-safe Blueprint loading (`blueprints/forms/{handle}.yaml`) with `ArcSwap<ContentGraph>` hot reloads and env-var-only secret enforcement.
  - Added operational SQL migration `2026_12_30_000017_create_forms_tables` (`form_submissions`, `form_submission_files`, `form_deliveries`, `form_submission_notes`, registered in `stoke upgrade`), transactional submission caps, magic-byte MIME sniffing and IDOR-bound private/ephemeral uploads (`storage/app/private/form-uploads/`), retention pruning, and formula-safe CSV/JSON exports.
  - Added stateless public submission pipelines (`POST /forms/{handle}`, `POST /api/v1/forms/{handle}`, `GET /forms/{handle}/token`) with Precognition blur validation, entry scoping, 5-layer anti-spam (honeypot, signed minimum fill time, IPv6 `/64` rate limiting, Turnstile/hCaptcha/reCAPTCHA/Altcha verification, and optional Akismet), and HMAC-signed PRG flash cookies so static-cached pages stay session-free.
  - Added queued Connect notifications (`laravel::mail` with a rustls `lettre` SMTP adapter in `src/compat/mail.rs`, `laravel::slack`, and SSRF-guarded outbound webhooks on the `mail`/`webhooks` queues) with per-delivery audit logs, retry/resend, and idempotent retroactive dispatch on spam rescue.
  - Added MiniJinja `{{ form(...) }}` helpers, standalone Automagic `/f/{handle}` pages, and the embedded opt-in progressive script `/vendor/stoke-forms/forms.js` (`<= 4 kB` gzipped, also emitted by `stoke build --static`).
  - Added the Control Panel Forms workspace (`/cp/forms`, 3-panel visual Form Builder, Connect rule editor with test sends, Settings, and live Submissions Inbox with a 560px detail slideout, `J`/`K` navigation, safe attachment downloads, internal notes, and RBAC-guarded Reverb `cp.forms` broadcasts).
  - Added opt-in 5th MCP scope `McpScope::Submissions` (`mcp:submissions`, unchecked by default and excluded from `mcp:*`), `mcp.allow_submissions_stdio` (`STOKE_MCP_ALLOW_SUBMISSIONS_STDIO`), 8 Form & Submission MCP tools (`list_forms`, `get_form`, `upsert_form`, `delete_form`, `query_submissions`, `get_submission`, `triage_submission`, `summarize_form_submissions`, bringing total canonical tools from 25 to 33), 2 `stoke://forms/*` resources (10 total) with `<untrusted_submission_data>` prompt-injection delimiters, and CLI commands `stoke forms:list`, `stoke forms:export` (`--redact-pii`, `0o600` atomic file output), and `stoke forms:prune`.
- **Interactive `stoke new` Project Wizard & `stoke user:create` Prompts:**
  - Added `stoke new [name]` (`alias: stoke:new`) to interactively create a new Stoke project (creating the target folder if missing, aborting before prompting if non-empty or not a directory), prompt for the website display name and starter preset (`minimal`, `editorial`, `agency`), optionally create an initial super-admin account inside a transaction, generate `.env` with a fresh `APP_KEY`, pre-create `storage/stoke.sqlite` (`0600` + `O_NOFOLLOW`), run SQLite migrations, and auto-run `stoke validate`.
  - Updated `stoke user:create` to interactively prompt for omitted `--name`, `--email`, and masked password inputs using shared hardened validation helpers.

### Changed

- **Queue Worker & Container Updates:** Updated `Dockerfile` (building and embedding `public/vendor/stoke-forms/forms.js` and creating `storage/app/private/form-uploads/`), `docker-compose.yml`, `stoke dev --worker`, and `docs/DEPLOYMENT.md` to include the `mail` queue (`--queue=default,workflows,webhooks,mail,ai,git`) for queued form Connect emails.
  - **Deployment note:** Run `stoke migrate --force` (or `stoke upgrade --site-only`) on deploy to apply `2026_12_30_000017_create_forms_tables`, and include `mail` in your queue worker's `--queue=` list when using Form Connect email rules.

---

## [0.4.2] — 2026-12-29

Release adding MCP Prompts, asset metadata authoring and resources, durable bulk AI workflows and Collection bulk AI actions (`R10.1`, `T10.1`–`T10.6`), server-side image cropping with EXIF orientation and redesigned Focal Point and Image Details dialogs (`V2.5`), and a cached non-blocking CLI update notifier.

### Added

- **MCP Prompts, `update_asset_meta` & Durable Bulk AI Workflows (`R10.1`, `T10.1`–`T10.6`):**
  - Added the 25th MCP tool `update_asset_meta` (`mcp:write` + `mcp:publish` for direct `.meta/*.yaml` writes, with atomic `expected_etag` locking via `MediaService::update_meta_with_etag` and fail-closed `AssetMetaReviewSink` / `SqlAssetMetaReviewSink` staging into `ai_proposals` under `draft_only_policy` with `awaiting_approval` audit outcomes), static resource `stoke://assets/missing-alt` (with sidecar ETags and single-pass backlinks), and templated resource `stoke://assets/{path}/meta`.
  - Enabled `prompts` and `completions` capabilities on `StokeMcpServer` with 4 parameterized MCP Prompts (`generate_alt_text`, `translate_missing_locales`, `fill_seo_metadata`, `editorial_audit`) wrapped in `<workspace_data>` prompt-injection delimiters, shared Blueprint SEO schema resolution (including `FieldType::Group` `import:` expansion), `completion/complete` autocomplete across prompt arguments and `stoke://` resource templates, and dynamic site-aware `initialize` server identity (`brand.name` and configured site URLs, with Unicode bidi control stripping) for multi-project MCP clients.
  - Added durable `AiBulkAltTextWorkflow` (`stoke.ai_bulk_alt_text`, lifting the bulk alt-text batch ceiling to 50) and `AiBulkSeoMetaWorkflow` (`stoke.ai_bulk_seo`, up to 50 entries staging `seo_metadata` proposals) on `queue = "ai"` with per-item memoized steps, failure isolation, daily token budget stops, cooperative cancel/retry, and live progress in `/cp/ai-inbox` (`Active workflows` strip with lazy partial reloads and tab-visibility polling guards).
  - Added Collection bulk `AI ▾` actions (`POST /cp/api/ai/entries/{collection}/seo/bulk` and `POST /cp/api/ai/entries/{collection}/translate/bulk`, up to 25 selected entries / 50 queued `AiTranslateEntryWorkflow` runs) and the headless `stoke ai:seo-fill` CLI (`--dry-run` / `--stage-review` / `--apply`).
  - Added zero-key site-prefixed `"Copy MCP prompt"` fallbacks (`resources/js/lib/mcpPrompts.ts`) across Assets, `LocalizationPanel`, and Entry Editor SEO tab, slugified remote HTTP MCP server keys (`stoke-<brand-slug>`) in `/cp/settings/tokens`, coral `bg-signal` active section/inbox tab underlines, and updated embedded Agent Skills and `docs/MCP_GUIDE.md`.
- **Redesigned Focal Point Dialog, Image Details Panel & Server-Side Image Cropping (`V2.5`):**
  - Added pure-Rust server-side image cropping (`ImageTransformer::crop_asset`, `POST /cp/assets/crop`) with EXIF orientation normalization (recording EXIF-oriented dimensions for raster assets), strict bounds and never-enlarging validation, collision-safe new-file numbering (`MediaService::upload_new`), metadata preservation (excluding transcripts), focal-point projection, cache invalidation, audit logging, and Git auto-commit.
  - Exposed configured `media.presets` (`name`, `width`, `height`, `fit`) and upload/transform limits in shared Control Panel Inertia props, replaced the legacy `FocalPointEditor` slideout with the focused `FocalPointDialog` (full uncropped canvas plus live `computeFocalCropRect`-accurate previews for site presets and common shapes), and added `CropImageDialog` (`CropCanvas`, `CropSizeSelector`) with site presets, common sizes, lockable custom dimensions, never-enlarge warnings, keyboard/mouse/touch controls, and mobile full-screen layouts.
  - Extracted the shared `AssetDetailsPanel` (Assets sidebar and 480px `AssetField` details slideout) and added always-visible `Focal point` and `Crop` actions across Assets, Media Picker (with Credit editing), and `AssetField`.
- **Non-Blocking Cached CLI Update Notifier (`STOKE_NO_UPDATE_NOTIFIER`):** Interactive TTY CLI commands (`stoke init`, `stoke validate`, `stoke build`, `stoke dev`, `stoke serve`, bare `stoke`/`--help`, etc.) now check GitHub Releases at most once every 24 hours (cached atomically in `$XDG_CACHE_HOME/stoke/update-check.json` or `~/.cache/stoke/update-check.json` with a 1-hour offline backoff and bounded timeouts) and print a non-blocking upgrade suggestion to `stderr` when a newer stable release is available, while `stoke upgrade` refreshes the cache automatically. Checks are skipped automatically in CI, non-TTY pipes/services, `--json`, `-q`/`--quiet`, `-n`/`--no-interaction`, `stoke --version`, `stoke mcp`, `stoke __git-cred`, `stoke upgrade`, `stoke key:generate`, and worker/daemon commands, or when `STOKE_NO_UPDATE_NOTIFIER=1` is set.

---

## [0.4.1] — 2026-12-29

Release adding Control Panel GitHub push and queued Git automation (`R9.1`, `T9.1`–`T9.7`), fixing surgical `config/stoke.yaml` persistence, placeholder/env-override preservation, clean unknown-config-key and top-level CLI help diagnostics, and hardening Git remote security, concurrency, and Control Panel parity.

### Added

- **Control Panel GitHub Push & Queued Git Automation (`R9.1`, `T9.1`–`T9.7`):**
  - Extended `git:` in `config/stoke.yaml` (and `STOKE_GIT_*` environment overrides) with `remote`, `auto_push`, `batch_commit_template`, `queue` (`enabled`, `dispatch_delay_seconds`, `in_process_fallback`), `push_mode` (`direct` | `pull_request`), `pr_branch`, `pr_branch_prefix`, `pr_draft`, `conflict_strategy` (`fail_fast` | `rebase_or_fail` | `rebase_then_pr`), `commit_ci_skip`, and non-secret `auth` metadata (`none` | `github_app` | `pat` | `ssh_deploy_key`). All credentials (`STOKE_GIT_GITHUB_APP_PRIVATE_KEY*`, `STOKE_GIT_TOKEN`, `STOKE_GIT_SSH_PRIVATE_KEY*`) remain strictly `.env`-only.
  - Added pure-Rust GitHub App RS256 JWT signing (`aws-lc-rs`) with 55-minute cached Installation Access Tokens, scoped `0600` ephemeral `credential.helper` (`stoke __git-cred`) with strict `protocol`/`host`/`path` pinning (supporting `:443` and Git LFS paths), isolated OpenSSH deploy-key execution (`-F /dev/null`, `GlobalKnownHostsFile=/dev/null`, `IdentityAgent=none`, embedded pinned GitHub host keys), SSRF-hardened DNS-pinned `GitHubClient`, strict no-force-push `--atomic --porcelain` pushes, guaranteed `git rebase --abort` on conflict, `GH006`/`GH013` protected-branch classification, and automatic conflict-branch Pull Request creation.
  - Added operational SQL tables (`2026_12_28_000016_create_git_sync_tables`: `git_pending_mutations` and `git_sync_runs`), durable queued `GitSyncJob` / `GitManualPushJob` on `queue = "git"` with cross-process `stoke:git:sync` locking and heartbeat renewal, debounced multi-author `Co-authored-by:` batching, trailing-edge follow-up dispatch, optional single-node in-process worker fallback, Reverb `private-cp.git` live updates (`GitSyncUpdated`), `git_sync_runs` pruning (`STOKE_PRUNE_GIT_SYNCS_DAYS`), `stoke dev --worker`, and CLI commands (`stoke git:status`, `stoke git:sync`, `stoke git:push`).
  - Added RBAC-gated Control Panel push/fetch/recovery/settings endpoints (`git.push` permission, `POST /cp/git/push`, `POST /cp/git/fetch`, `POST /cp/git/conflict/push-branch`, `POST /cp/git/sync/{run_id}/retry`, `POST /cp/git/test-connection`, Precognition-enabled `GET`/`PUT /cp/settings/git`), upgraded `/cp/git` with remote badges, `Commit & push`, live sync activity table, conflict/protected-branch PR recovery banner, and idle queue-worker advisory, added secret-free **Settings → Git** (`/cp/settings/git`), and surfaced live `syncing` / `conflict` indicators in the Studio Rail footer.
  - Updated `Dockerfile` (`INCLUDE_GIT=true` installs `git` and `openssh-client`), `docker-compose.yml` (`--queue=default,workflows,webhooks,ai,git`), added opt-in `docker-compose.git.yml` overlay for mounting `.git`/`.gitignore`, and updated `.env.example`, `docs/DEPLOYMENT.md`, `README.md`, and embedded Agent Skills.

### Fixed

- **Bare `stoke` and Top-Level `--help` Command Listing:** Running `stoke` with no arguments or `stoke --help` / `stoke -h` now prints the formatted Stoke CLI command list directly instead of falling through without showing available commands.
- **Git Page Branch Badge on Non-Git Sites (`/cp/git`):** `Git/Index.tsx` now checks `summary.isRepo` before rendering the branch badge in the page header, so workspaces without a `.git` repository no longer show a `"main"` badge above the `"Not a Git repository"` empty state.
- **Clean CLI Errors for Unknown `config/stoke.yaml` Keys:** Removed the startup panic in `configure_with_root` and added a typed `ConfigError::UnknownKey` diagnostic across `stoke mcp`, `stoke build --static`, `stoke migrate --force`, `stoke serve`, `stoke upgrade`, and `stoke validate`. Unknown configuration keys now remain strictly rejected (to catch typos) while exiting non-zero with a concise error on `stderr` (and zero non-JSON-RPC bytes on `stoke mcp` `stdout`) that names the file and dotted key path, explains that the file may have been written by a newer Stoke version, and recommends running `stoke upgrade --binary-only`.
- **Minimal Surgical Patching of `config/stoke.yaml` (`ContentStore::update_config`):** Saving a setting via the Control Panel no longer re-serializes the full `StokeConfig` struct with every omitted default (`storage.disks`, `media` limits, `auth`, the full `ai` block, `null`s, and `git.track_media: true`). `update_config` now patches only the keys that changed while preserving existing key order, quoting, block scalars, and comments (and still allows resetting any value back to its default), keeping atomic writes, write locking, validation, and self-write echo suppression intact. *Compatibility note:* `v0.3.0` cannot load a `config/stoke.yaml` containing `git.track_media` (added after `v0.3.0`, because config sections use `deny_unknown_fields`); if an existing site on `v0.3.0` fails to load after being saved by a newer build, either remove `git.track_media` or upgrade the binary with `stoke upgrade --binary-only`.
- **Settings Save Preserving `${...}` Placeholders and Environment Overrides:** Saving changes in `/cp/settings`, `/cp/settings/ai`, or `/cp/settings/git` now submits only modified fields from the Control Panel and enforces the same unchanged-field guard on the server (`PUT /cp/settings`, `PUT /cp/settings/ai`, and `PUT /cp/settings/git`), including across adding, removing, reordering, and renaming sites. Untouched `${...}` placeholders (such as `sites[].url: "${APP_URL:-http://127.0.0.1:8000}"`, `brand.name`, and `brand.accent_hex`) and active `STOKE_BRAND_NAME`, `STOKE_BRAND_ACCENT_HEX`, `STOKE_AI_*`, and `STOKE_GIT_*` environment overrides are no longer written over the raw values in `config/stoke.yaml`. *Action for existing sites:* if you previously saved `/cp/settings` on `v0.3.0`, inspect `sites[].url` in `config/stoke.yaml` and restore `"${APP_URL:-http://127.0.0.1:8000}"` (or your original placeholder) if it was replaced with a local address.
- **Git Automation, Remote Subprocess & Control Panel Hardening:** Hardened Git subprocess isolation (stripping inherited `GIT_*`/`SSH_AUTH_SOCK`, rejecting `.git/config` `url.*.insteadOf` and multi-URL remotes, Unix process-group timeout reaping, `O_NOFOLLOW` + `fstat` secret-file checks, expanded secret redaction), eliminated `GitSyncJob` queue/run-row race conditions and poison-pill retry loops, added `git_pending_mutations` and `git_sync_runs` to `stoke upgrade` operational migration checks, and ensured Control Panel push, retry authorization, diff freshness, and sidebar badge priority stay consistent across Reverb live updates.

---

## [0.4.0] — 2026-12-27

Feature and framework release introducing one-command binary & site upgrades (`stoke upgrade`), upgrading Stoke CMS to `laravel-rust v0.7.0` with adopted `v0.6.0`/`v0.7.0` primitives (S3 encryption & storage classes, batched `Disk::delete_many`, `Ai::supports`, `Stream::on_error`, `STOKE_TRUSTED_FORWARDED_HEADERS`, and CDN `ASSET_URL`), adding public media library delivery and opt-out Git media tracking (`git.track_media`), refreshing the Control Panel AI icon, and hardening routing, Git, and editor edge cases.

### Added

- **One-Command Binary & Site Upgrade (`stoke upgrade`):**
  - Added `stoke upgrade` (`alias: stoke:upgrade`) to upgrade both the `stoke` binary and a site workspace in one flow: checks GitHub Releases (`reachweb/stoke`) via semver, verifies the release tarball's SHA-256 digest against `SHA256SUMS.txt` in constant time, extracts strictly `stoke-{tag}-{target}/stoke` via a pure-Rust ustar/PAX `.tar.gz` reader, runs a pre-swap `<staged> --version` smoke test, atomically replaces the executable, and re-execs with `--site-only` to finish the site upgrade on the new binary.
  - Added full site upgrade orchestration: pure-Rust `gix` Git dirty working-tree warnings (`GitService::working_tree_status`), consistent owner-only (`0600`) pre-migration SQLite `VACUUM INTO` backups in `storage/backups/` (`--no-backup` to skip), pending operational migration detection & execution (for both cwd and isolated `--path <DIR>` workspaces), automatic `.agents/skills/stoke-*/SKILL.md` synchronization, editable starter companion file drift detection (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `herd.yml`, `.env.example`, refreshable with `--sync-scaffold` without ever touching `.env`, `config/stoke.yaml`, content, schemas, or templates), read-only compatibility/override advisories (stale `public/vendor/stoke-cp/` and `resources/views/app.html` overrides, `.env` hygiene, worker queue flags, missing Vite build), FTS5 / `--semantic` search reindexing, and final `stoke validate` verification.
  - Added `--site-only`, `--binary-only`, `--version <vX.Y.Z>`, `--prerelease`, `--dry-run`, `--check`, `--sync-scaffold`, `--no-backup`, `--skip-migrations`, `--skip-reindex`, `--semantic`, `--skip-validate`, `--strict`, `--skip-links`, `--json`, and `--path <DIR>` flags with workspace-scoped isolation locking.
- **S3 Encryption, Storage Class & Batched Deletes (`laravel-rust v0.6.0`):**
  - Added optional `server_side_encryption`, `kms_key_id`, `bucket_key_enabled`, and `storage_class` fields on S3 `storage.disks.*` entries in `config/stoke.yaml` with fail-closed validation (requiring a KMS `server_side_encryption` mode whenever `kms_key_id` or `bucket_key_enabled: true` is configured, and rejecting control characters or empty/malformed values), and offloaded ambient `AWS_*` env parsing to `S3Disk::from_env(env)`.
  - Added `delete_many` to `StokeDisk` / `MediaDisk` delegating `LaravelStorageDisk::delete_many` to `Disk::delete_many` so `MediaService::delete` removes each asset and its `.meta/*.yaml` sidecar in one S3 `DeleteObjects` batch.
- **Trusted Forwarded Header Allowlist (`STOKE_TRUSTED_FORWARDED_HEADERS`):**
  - Added fail-closed `STOKE_TRUSTED_FORWARDED_HEADERS` environment support wired into both Laravel's `middleware.trust_forwarded_headers(...)` (`v0.6.0`) and `ReverbHardeningMiddleware`, allowing deployments behind proxies that forward client `X-Forwarded-Host` verbatim to restrict trusted forwarded headers (such as `X-Forwarded-For,X-Forwarded-Proto`) while keeping HTTP and Reverb IP handling aligned.
- **CDN `ASSET_URL` Support (`laravel-rust v0.7.0`):**
  - Wired validated `ASSET_URL` (`config.app.asset_url`) through `AppStateOptions` into public `{{ vite(...) }}` manifest tags across `stoke serve`, `stoke build --static`, `stoke validate --path`, and `stoke mcp`, ignoring `ASSET_URL` in local HMR mode and sanitizing invalid URLs fail-closed with a warning.
- **Git Media Tracking Toggle (`git.track_media`):** Added `git.track_media` in `config/stoke.yaml` (and `STOKE_GIT_TRACK_MEDIA` environment override, defaulting to `true`) to control whether the configured local media folder and its `.meta/*.yaml` sidecars are included in Control Panel Git status, diffs, commits, and auto-commits.

### Changed

- **Framework Upgrade (`laravel-rust v0.5.0` → `v0.7.0`, `laravel-vite-rust v0.1.1` → `v0.1.2`):**
  - Migrated `SkillsSyncCommand` from the deprecated `isolation_lock_expires_at` method to `#[laravel::console::command(isolated, isolated_for = 5.minutes(), isolated_exit_code = 1)]`.
  - Delegated AI driver modality checks in `ai_provider_supports_capability` to `Ai::supports(name, Modality)` (`v0.6.0`) and removed the superseded `provider_supports_capability` helper.
  - Wired `Stream::on_error` (`v0.6.0`) into AI Studio SSE streaming (`src/http/handlers/cp/ai_studio.rs`) for redacted error logging and immediate inline conversation lock release / empty Turn-1 cleanup before error frames reach the client.
  - Aligned public `__(...)` and `trans_choice(...)` `None` placeholders to render `""` instead of `"none"` (`v0.7.0`), aligned `LaravelTemplateTranslator`'s out-of-context locale fallback so Traditional Chinese (`zh_TW`, `zh_HK`, `zh_MO`, `zh_Hant_*`) resolves `lang/zh_Hant.json` and never falls back to Simplified Chinese `lang/zh.json` (`v0.6.0`), and clamped `max_connections = 1` on private in-memory SQLite pools (`DATABASE_URL=sqlite::memory:`, `DB_DATABASE=sqlite::memory:`, and `mode=memory` URIs without `cache=shared`).
  - **Deployment notes:** If `ASSET_URL` is set in your environment, built Vite assets now load from that CDN URL (upload `public/build` as `/build` or unset `ASSET_URL` before deploying). Traditional Chinese sites using `zh_TW` / `zh_HK` should provide `lang/zh_Hant.json`. `stoke workflow:recover` now waits until a run is 15 minutes overdue before re-queuing.
- **Control Panel AI Marker Icon:** Replaced the generic sparkles icon across the Control Panel (Studio Rail, AI Studio slideout, Entry Editor, Assets, and AI Inbox) with Stoke's custom feather-of-lines AI icon (`AiIcon`).
- **Automatic Media Commits on Existing `git.auto_commit` Sites:** Existing sites with `git.enabled: true` and `git.auto_commit: true` using a local media disk will now automatically commit uploaded, replaced, metadata-updated, moved/renamed, and deleted media files together with their `.meta/*.yaml` sidecars. Set `git.track_media: false` (or `STOKE_GIT_TRACK_MEDIA=false`) if you prefer to keep media assets out of Git. Non-local storage disks (such as S3) and unsafe or out-of-repo media roots are unaffected.

### Fixed

- **Public Media Library Delivery (`stoke serve`):** `public::resolve` now serves raw media library files directly from the active media disk under the default disk's configured local `url` prefix (or `/assets` by default), behind `public/` static files (including existing `public/assets` symlinks) and ahead of CMS page fallback routing. Responses share `serve_file`'s MIME detection, `X-Content-Type-Options: nosniff`, SVG/non-raster sandbox CSP, and `attachment` disposition for non-images, while adding strong BLAKE3 `ETag` / `304 Not Modified`, `HEAD`, percent-decoded paths, sidecar `.meta` blocking, `SafePath` traversal/symlink protection, and non-immutable `public` caching (keeping Control Panel `/cp/assets/file/*` responses `private`). `ProjectValidator` and `LinkChecker` now also resolve the active local disk root (`active_local_asset_root()`) to stay consistent with `stoke serve`.
- **Control Panel Git Media Commits:** `GitService` and `/cp/git` now allow the configured local media folder (including `.meta/*.yaml` sidecars) in Git status, diffs (with status-aware binary file handling in the diff viewer), and commits while keeping `storage/stoke.sqlite`, caches, logs, private storage, sensitive extensions, symlinks, and traversal paths strictly blocked. Control Panel and AI media mutations now trigger best-effort `git.auto_commit` alongside each asset's sidecar without ever failing the media operation on Git errors.
- **Control Panel Footer on Non-Git Sites:** `build_shared_nav` (`SharedGitSummary`) and `StudioLayout` no longer display `"main · synced"` or a green status dot when the workspace is not a Git repository (even if `git.enabled: true` is set in `config/stoke.yaml`). The expanded rail, collapsed rail, and mobile navigation drawer now show a neutral indicator and `"local files"` with no branch name or ahead badge unless a live Git repository is detected.
- **Slug Field Route Preview (`SlugField`):** `renderRoutePreview` now preserves literal routes without `{slug}` (such as `route: /` showing `/` instead of `/home`), hides the URL preview on unrouted collections (`route: null`), formats `{year}`, `{month}`, and `{day}` from the entry's UTC `published_at` (collapsing empty segments when undated to match `substitute_entry_route`), substitutes `{parent_uri}`, `{collection}`, `{site}`, and `{id}`, and preserves suffixes after `{slug}`.
- **Templateless Collection & Taxonomy Archive Routes (`404` Instead of `500`):** Added template-aware resolution (`SiteRouter::resolve_request_with_templates` / `resolve_request_with_templates_at`) across `public::resolve`, `StaticHtmlCacheMiddleware`, MCP `render_route_preview`, `LinkChecker`, and `StaticExporter`. Collection archive, taxonomy index, and taxonomy term URLs with no matching candidate template (including no `default.html`) now fall through cleanly to custom routes or the site's `errors/404.html` page (and links to them are flagged as broken by `stoke validate` and static export), while published entries missing a template continue to error explicitly.

---

## [0.3.0] — 2026-12-25

Major feature and framework release upgrading Stoke CMS to `laravel-rust v0.5.0`, introducing opt-in built-in AI Studio, editorial intelligence, multimodal asset AI, semantic & hybrid RRF search, localization helpers (`laravel::lang`), Control Panel Collections & Taxonomy management, fieldtype icons, and extensive security and concurrency hardening.

### Added

- **AI SDK Foundation, Guardrails & Audit Telemetry (`laravel::ai`):**
  - Added fail-closed `ai:` configuration in `config/stoke.yaml` (`enabled: false` by default, `provider`, `fallback_providers`, `model_tier`, `draft_only_policy`, `max_steps`, `max_tokens_per_request`, `daily_token_budget`, `rate_limit_rpm`, `embeddings`, and `media` toggles) with zero-key boot safety and live `ArcSwap` reload across CP handlers, agents, workflows, and `/mcp`.
  - Added `src/compat/ai/` adapters (`AiEnvBaseline`, `resolve_live_ai_config`, `ensure_ai_capability`, `StokeTokenBudgetMiddleware`, shared-store per-user RPM rate limits, bounded `safe_asset_attachment` with SVG/traversal blocking, and secret-free `AiStatusReport`).
  - Added `2026_12_22_000013_create_agent_conversations_tables` (`laravel::ai::tables!()`), `2026_12_25_000015_create_ai_proposals`, chunked transactional conversation pruning (`--ai-conversations-days` in `stoke maintenance:prune`), `laravel::ai::events::*` audit listeners with secret/URL-credential redaction in `src/services/ai_audit.rs`, and `stoke ai:status [--json]`.
- **Editorial Intelligence, Durable Translation & Multimodal Media AI:**
  - Added schema-aware `SeoAssistantAgent`, Blueprint-aware `TranslatorAgent` + durable `AiTranslateEntryWorkflow` (`stoke ai:translate`) translating strictly `localizable: true` fields with self-healing validation retries, pre-overwrite baseline revisions, and unconditional protection of `Published`/`Scheduled` localizations and chained `origin_id` live descendants.
  - Added multimodal asset alt-text & caption generation (`stoke ai:alt-text [--missing] [--apply]`), diarized audio transcription (`ai::transcribe` + `.webm` audio-only EBML sniffing), article audio narration (`ai::audio`), AI image generation (`ai::image` piped through magic-byte sniffing and pixel caps), and calibrated `EditorialReadiness` / auto-taxonomy classification (`ai::classify`).
  - Added RBAC- and CSRF-protected `/cp/api/ai/entries/*` and `/cp/api/ai/assets/*` endpoints plus staged `ai_proposals` review workflows (`POST /cp/ai/proposals/*`).
- **Semantic & Hybrid (FTS5 + Vector RRF) Search:**
  - Added context-free `SemanticSearchIndex` and `hybrid_rrf_merge` in `stoke-core` with dual-driver migration `2026_12_22_000014_create_entry_embeddings` (using `pgvector` HNSW on PostgreSQL when available, with automatic savepoint fallback to binary `embedding_blob` cosine similarity on vanilla PostgreSQL and SQLite).
  - Added incremental BLAKE3-hashed embedding indexing (`LaravelSemanticSearch`, `ReindexEntryEmbeddingJob`, `ReconcileSemanticEmbeddingsJob` on the `ai` queue), `stoke search:reindex --semantic`, MCP `semantic_search` + `mode: keyword|semantic|hybrid` on `search_content` (24 MCP tools total), and `mode=hybrid|semantic` on `/cp/api/search` and `/api/v1/content/search` with strict draft isolation and multi-collection FTS5 RBAC pushdown.
- **Embedded `StokeEditorialAgent`, AI Studio Streaming & Control Panel AI UI:**
  - Added `StokeEditorialAgent` with RBAC-scoped CMS read/write tools (`src/ai/tools/cms_bridge/`), `#[ai::tool(approve)]` human-in-the-loop approval gates, delegated `seo_assistant` / `translator` sub-agents, persisted per-user conversations, SSE / Vercel / AG-UI streaming (`/cp/api/ai/chat`, `/cp/api/ai/conversations/*`), and durable `AiEditorialTaskWorkflow` with Reverb streaming on `private-cp.ai.task.{task_id}`.
  - Added Control Panel AI Studio slideout (`⌘J`), approval diff cards with inline argument editing, Entry Editor inline SEO fill / AI localize / Editorial Readiness & auto-tag pills, Assets bulk alt-text dialog / AI image generator slideout / diarized Audio Transcript inspector, unified AI / MCP Inbox source filtering & proposal/workflow review tabs, and **Settings → AI** (`/cp/settings/ai`) with provider readiness, token budget usage, and semantic reindexing.
- **Localization (`laravel::lang`):**
  - Wired `APP_LOCALE` / `APP_FALLBACK_LOCALE`, `stoke lang:publish <locale>`, `laravel::lang::choice!` in CP auth throttling, and context-free `TemplateTranslator` (`__(...)` and `trans_choice(...)`) aligned to each site's `site.locale` in public MiniJinja templates and out-of-context MCP previews.
- **Control Panel Collections Index, Create Collection Dialog, and Rail Submenu:**
  - Added `GET /cp/collections` (`Collections/Index`) listing all RBAC-visible collections with search, `All | Dated | Structured | Unrouted` mode filtering, entry counts, route patterns, blueprint handles, quick `+ New` / `Tree` / `Configure` actions, and a dedicated empty state when a site has zero collections.
  - Added `POST /cp/collections` (`ValidatedCreateCollection`, Precognition-enabled) and the **Create collection** dialog with auto-slugified handle/route defaults, `Dated entries` and `Structured page tree` switches, starter blueprint/tree scaffolding, and audit logging (`cp.collections.create`).
  - Upgraded the Studio Rail `Collections` navigation item (`StudioLayout`) with an expandable submenu (with neutral parent / active child highlight and `localStorage`-persisted disclosure state), a collapsed-rail `Popover` flyout (`All collections` + collections list), and 44px mobile drawer rows; wired `G then C` and entry breadcrumbs to `/cp/collections`.
- **Fieldtype and Fieldset Icons:**
  - Every fieldtype now has its own icon, shown in the Blueprint builder, beside field labels in all editors, and in revision, translation, and click-to-edit views.
  - Fieldsets accept an optional `icon:` in `fieldsets/*.yaml`, `POST`/`PUT /cp/blueprints`, and the MCP `create_blueprint` tool. Unset icons are not written to YAML, so existing files do not change.
- **Taxonomy Management in the Control Panel:**
  - Added `GET /cp/taxonomies` (`Taxonomies/List`) with routes, linked collections, term and entry counts, a filter and an empty state, plus the same expandable rail submenu, collapsed flyout and mobile drawer rows that Collections has.
  - Added the **Create taxonomy** dialog (`POST /cp/taxonomies`, Precognition-enabled) and a settings slideout behind **Configure** (`PUT` / `DELETE /cp/taxonomies/{handle}`). Linking a collection updates its `collection.yaml` and adds a `terms` field to its default Blueprint when none targets the taxonomy. A taxonomy can't be deleted while entries use its terms or a Blueprint field targets it.
  - Added a term slideout with the term's Blueprint fields and the entries that use it, and single and bulk delete with a backlink warning and an option to take the terms out of those entries. A term's slug is locked while entries or globals use it, including translations that inherit it. Deleting a term in use needs edit rights on every entry that uses it.
- **MCP Taxonomy Tools:** added `query_terms`, `get_term`, `create_taxonomy`, `delete_taxonomy`, `upsert_term` and `delete_term`, built on the same `stoke-core` rules as the Control Panel.

### Changed

- **Framework Upgrade (`laravel-rust v0.4.0` → `v0.5.0`):**
  - Migrated `src/services/webhooks.rs` to `Option<JobId>` unique-dispatch results, suppressing cross-process phantom `WebhookDispatched` events when `unique_for` locks absorb a deploy trigger.
  - Aligned CP login throttling (`src/http/handlers/cp/auth.rs`) and `ReverbHardeningMiddleware` to IPv6 `/64` rate-limit bucketing (`request.ip_network()`) while preserving exact client IPs in audit logs.
  - Wrapped non-unique state-bearing SQL inserts (`editorial_reviews`, `revisions`, `audit_logs`, and approval claims) in `db::transaction(...)` for `v0.5.0` lost-connection auto-retry safety.
  - Updated `docker-compose.yml` and `docs/DEPLOYMENT.md` workers to `--queue=default,workflows,webhooks,ai` and documented `/cp/api/ai/` SSE proxy buffering (`X-Accel-Buffering: no`) and `STOKE_AI_*` environment variables.

### Fixed

- **Config Persistence & Placeholders:** `ContentStore::update_config` reads raw `config/stoke.yaml` and validates with active-env placeholder expansion without `STOKE_*` overrides, preserving `${APP_URL:-...}` and required `${VAR}` placeholders without baking transient env overrides to disk.
- **AI Inbox, Workflow & Reverb Hardening:** Scoped AI Inbox reviews, activity logs, proposals, and `props.aiPendingCount` strictly by collection/asset/owner RBAC; stripped cross-collection/user fields from shared `private-cp.ai.inbox` broadcasts; hardened `POST /cp/workflows/{run_id}/retry` for AI workflows; prevented `reject_review` from deleting pre-existing entries when `base_etag` is set; and eliminated PostgreSQL AB/BA lock-order deadlocks between conversation pruning and deletion.
- **Taxonomies link on sites without taxonomies:** the rail linked to `/cp/taxonomies`, which had no route and returned `404`.
- **Unsaved edits in stacked slideouts:** opening a second slideout no longer discards unsaved changes in the one underneath.
- **Git auto-commit:** MCP tools that write several files (such as `create_collection`) now commit all of them. Deleting a file Git never tracked no longer skips the whole commit, saves of more than 500 files are committed in batches, and an entry save that moves its file commits the old path too.
- **Blueprint save errors:** errors from a refused save stay visible until the next edit. Before, the live preview could clear them a moment later.
- **Media picker in slideouts:** the picker can now be clicked, and takes keyboard focus, when it opens on top of a slideout.
- **Scheduled entries and MCP draft-only mode:** callers without publish rights can no longer edit or delete scheduled entries, or change a live or scheduled translation through its origin. Their `scheduled` writes are downgraded to `in_review`, like `published` ones.
- **Unreadable saves:** entries, globals, navigations and page trees that exceed the loader's size, depth or item limits are refused with a validation error. Before, the save succeeded and the site could no longer load.
- **Control Panel Inertia History Encryption on Plain-HTTP Non-Loopback Hosts:**
  - Replaced unconditional `encrypt_history(true)` in `HandleInertiaRequests` with per-request `CpEncryptHistory` (`supports_browser_crypto`), enabling Inertia v3 browser history encryption only on W3C Secure Contexts (`https://` honoring `X-Forwarded-Proto` behind `STOKE_TRUSTED_PROXIES`, plus loopback `localhost`, `127.0.0.0/8`, and `[::1]`). Prevents `@inertiajs/core` v3 from deadlocking its history queue (freezing `/cp/setup` and other CP form submits) on plain-HTTP `.test` (Laravel Herd) and LAN origins where `window.crypto.subtle` is unavailable.
  - Documented `STOKE_TRUSTED_PROXIES=127.0.0.1` alongside `herd secure` and Caddy/Nginx reverse-proxy configs in `docs/QUICKSTART.md`, `docs/DEPLOYMENT.md`, and `docs/LARAVEL_RUST_COMPAT.md`.

---

## [0.2.1] — 2026-12-21

Patch release fixing fresh-workspace scaffolding, Markdown rendering in templates and blocks, MCP no-op round-trips and navigation backlinks, default-queue workflow execution, CLI version/help branding, and Docker/GHCR end-to-end verification.

### Fixed

- **Starter Scaffolding & Local Vite DX:**
  - `stoke init` now generates a local `.env` (with a fresh 32-byte CSPRNG `APP_KEY`, SQLite defaults, and owner-only `0o600` Unix permissions without ever overwriting an existing `.env` even under `--force`), plus committed `.env.example` and starter `README.md` documenting fresh-clone setup (`cp .env.example .env && stoke key:generate && npm install && npm run build`).
  - Added YAML quoting for starter entry frontmatter dates and site-name-interpolated scalars in `crates/stoke-core/src/scaffold/templates.rs`.
  - Added a local-development-only (`APP_ENV=local` / `allow_vite_hmr`) diagnostic page when `public/build/manifest.json` is missing after a fresh clone, while keeping production/staging strictly on the generic `500` page.
- **Markdown Block & Template Rendering:**
  - Updated the MiniJinja `| markdown` filter to accept already-augmented `RenderedMarkdown` mappings (`{ html, toc, plain_text }`) and re-sanitize their `html` through Ammonia instead of stringifying raw JSON.
  - Updated starter block partials (`callout`, `feature_grid`) and the MCP `scaffold_template` tool to emit `{{ field.html | safe }}` for augmented Markdown fields with safe fallback to `| markdown`.
- **MCP No-Op Round-Trips & Backlink Parity:**
  - Added a semantic no-op guard in `ContentStore::upsert_entry` so unchanged entry upserts preserve exact on-disk bytes and produce a zero-byte Git diff without injecting `updated_by` or re-quoting frontmatter scalars.
  - Unified `get_entry` and `delete_entry` backlink collection (`collect_entry_backlinks`) so `get_entry` reports `navigation:<site>/<handle>` references consistently with deletion guards.
- **Durable Workflows & Worker Queues:**
  - Moved `EditorialApprovalWorkflow` and `ScheduledPublishWorkflow` to the default queue so plain `stoke queue:work` processes scheduled publishes and editorial approvals out of the box, while `docker-compose.yml` and `docs/DEPLOYMENT.md` configure workers with `--queue=default,workflows,webhooks` to also drain any in-flight `v0.2.0` `workflows`-queue jobs during upgrade.
- **CLI Branding & Docker/GHCR Release Verification:**
  - Branded `stoke --version`, `stoke -V`, `stoke help`, and `stoke list` with `Stoke <version>`.
  - Mounted `public/build` (and `public/favicon.svg`) in `.github/workflows/release.yml`'s `docker-verify` job, `docker-compose.yml`, and `docs/DEPLOYMENT.md`, and verified `stoke --version`, `/build/assets/*`, and `/favicon.svg` end-to-end on both `linux/amd64` and `linux/arm64` GHCR images.

---

## [0.2.0] — 2026-12-21

Major feature and framework release upgrading Stoke CMS to `laravel-rust v0.4.0` (zero `sqlx`, bundled `rusqlite 0.43`, `aws-lc-rs`), shipping Public Frontend Kickstart (`stoke dev` + Vite+ / Tailwind v4), Visual Click-to-Edit Live Preview overlays, Control Panel hot-path query optimizations, Precognition & CSRF recovery, durable queued webhooks, S3 multi-disk storage, and interactive/isolated CLI operations.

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
  - Refreshed `docs/LARAVEL_RUST_COMPAT.md`, `docs/DEPLOYMENT.md` (`SERVER_IDLE_TIMEOUT=75`, `STOKE_TRUSTED_PROXIES`, `queue:work --queue=default,webhooks`, `schedule:run`, remember-me & `queue:clear --force` rollout notes, `aws-lc-rs`/`cmake` build prerequisites), `docs/QUICKSTART.md`, `docs/BENCHMARKS.md` (updated 2,050-entry Criterion & `zero_to_site` baselines), `README.md`, `AGENTS.md`, and embedded Agent Skills.
  - Migrated `crates/stoke-core/src/search/sqlite_fts5.rs` from `sqlx` to bundled `rusqlite 0.43` (`prepare_cached`, async mutex gating before `spawn_blocking`, `BEGIN IMMEDIATE` transactions, atomic `hydrate_and_spawn_sync_listener`), removing `sqlx` completely from the workspace and `Cargo.lock`, adopted `#[derive(laravel::Enum)]` on operational enums (`WorkflowRunStatus`, `ScheduledPublishOutcome`, `EditorialApprovalOutcome`, `FrontendPm`), and added `cmake` alongside `nasm` in `Dockerfile`'s `rust-builder` stage for `aws-lc-rs`.
- **Control Panel Hot-Path Performance, Transactions & Workflow Recovery (`R7.1` Wave 2):**
  - Eliminated O(N) full-table scans and N+1 queries across `cp/ai_inbox.rs`, `cp/revisions.rs`, `cp/settings.rs` (also fixing `activeTokenCount` to exclude revoked/expired tokens), `cp/workflows.rs`, `cp/git.rs`, and `cp/sites.rs` (including PostgreSQL-safe boolean bindings and batched locale counts).
  - Replaced per-request asset directory scans in `cp/shared.rs` with an epoch-guarded cached counter (`AppState::assets_count_cached`) and moved `ProjectValidator::validate_all` on `GET /cp` into `inertia::defer` + `tokio::task::spawn_blocking`.
  - Wrapped first-run `store_setup` and multi-step editorial/AI-inbox state transitions in explicit `BEGIN IMMEDIATE` / `LOCK TABLE` observed transactions (`db::observe_transaction`) so post-commit broadcasts and cache invalidations fire strictly after commit.
  - Added `WorkflowController::list_runs(...)` (`workflow::runs()`), `WorkflowController::retry(...)` (`workflow::retry(RunId)`), and RBAC-guarded `POST /cp/workflows/{run_id}/retry` recovery endpoint.
- **Security, Auth Audit, Distributed MCP Throttling, Reverb Hardening & Unified JSON Errors (`R7.1` Wave 3):**
  - Wired `laravel::auth::events` (`LoggedIn`, `LoginFailed`, `LoginThrottled`, `LoggedOut`, `CurrentDeviceLoggedOut`, `Registered`) to `AuditLog`, switched `POST /cp/logout` to `logout_current_device()` by default (with `all_devices=1` revoking remember tokens and other database sessions), and added configurable `auth.remember_days` / `STOKE_AUTH_REMEMBER_DAYS` (default `30` days).
  - Replaced process-local MCP rate limiting with shared-store `laravel::rate_limit` (`mcp:token:{id}`), added fail-closed `ReverbHardeningMiddleware` via `.with_reverb(...)` (strict RFC 6454 `Origin` validation ignoring bare `*`, per-IP `Throttle::by`, and baseline security headers), added multi-site `TrustHosts` wiring and fail-closed opt-in `STOKE_TRUSTED_PROXIES`, and hardened `Origin`/`Host` authority parsing against `http::uri::Authority` bracket-spoofing and invalid-port quirks.
  - Unified `/mcp`, `/api/*`, and CP JSON error envelopes via `JsonErrorEnvelope` + `errors.respond` (`Response::error()`, `errors::public_message()`, zero internal `err.to_string()` leaks when `APP_DEBUG=false`, and `errors.capture_backtraces(true)` server-side frame logging).
- **Durable Unique Webhooks, S3 Multi-Disk Storage, Scheduled Pruning & Interactive CLI (`R7.1` Wave 4):**
  - Activated durable queued webhooks on `queue = "webhooks"` (`DeliverWebhookJob` + unique coalesced `DeliverDeployWebhookJob` with `coalesce_seconds`, trailing-edge dirty re-dispatch, multi-address DNS pinning, expanded IPv6 SSRF blocking, URL redaction, and `2026_12_20_000012_create_webhook_deliveries` telemetry via `JobProcessed`).
  - Wired `LaravelStorageDisk` / `StokeDiskMediaAdapter` into `AppState` for `driver: s3` disks (mapping `prefix`, `path_style`, `connect_timeout_ms`, `timeout_ms`, and `AWS_*` env fallbacks with spawned-task `Context` fallback for MCP), replaced direct local filesystem calls in `cp/assets.rs`, and bound `LimitUploads` dynamically to `config.media.max_upload_bytes`.
  - Added isolated CLI locking (`#[command(isolated)]`) to `stoke build --static`, `stoke skills:sync`, `stoke search:reindex`, and daily scheduled `stoke maintenance:prune` (`with_schedule` + `chunk_by_id` + `STOKE_PRUNE_*_DAYS`), plus interactive `console.secret`/`console.search` prompts on `user:create`/`token:create` and new `stoke user:role`, `stoke token:revoke`, `stoke search:reindex`, and `stoke maintenance:prune` commands.
- **Control Panel Live UX: Precognition, CSRF Recovery & Live `Entries/Index` (`R7.1` Wave 5):**
  - Enabled Laravel Precognition (`.precognitive()`) across `/cp/setup`, `/cp/settings`, `/cp/settings/tokens`, `/cp/assets/folders`, `/cp/blueprints`, `/cp/api/taxonomies/{handle}/terms`, and `/cp/collections/{handle}` create/update routes with blur validation in `Auth/Setup` and `Entries/Edit`.
  - Added `GET /cp/csrf` refresh endpoint, centralized `cpFetch` single-flight `X-CSRF-Error: token-mismatch` recovery, Inertia `httpException` interception, `LivePreviewPane` session/CSRF expiry handling, `useFlashToasts` deduplication, and `live_on_private::<EntrySaved>` real-time collection updates on `Entries/Index` plus `INERTIA_DEVTOOLS_ENABLED=true` documentation.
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
- Hardened pre-release security, durability, storage, CLI, and Control Panel UX: replaced `http::uri::Authority` parsing with strict RFC 6454/9110 authority validation across `/mcp` and Reverb, wired multi-site `TrustHosts` and opt-in `STOKE_TRUSTED_PROXIES`, fixed IPv6 `/mcp` hosts and CP JSON error envelopes (`403 TokenMismatch`, `413`, `405`), unified unassigned MCP draft review RBAC and explicit Blueprint validation on entry updates/transitions, eliminated `ScheduledPublishWorkflow` and `ai_inbox::reject_review` disk-before-SQL split-brain windows, added spawned-task S3 `Context` fallback for MCP and sidecar-free asset counting, hardened webhook trailing-edge coalescing/DNS pinning/IPv6 SSRF/conflict-safe telemetry, guarded `search:reindex --path` isolation and `user:role --no-super` last-super-admin protection, updated `docker-compose.yml` Reverb mounts and worker profile, and resolved frontend CSRF dedupe, abort/`401` expiry, `useFlashToasts`, Precognition cancellation, and custom `STOKE_CP_PREFIX` edge cases.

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
