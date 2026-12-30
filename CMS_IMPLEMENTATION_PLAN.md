# Stoke — AI-First Flat-File CMS on Laravel Rust: Architecture & Implementation Plan

> **Working Name:** **Stoke** *(brand name, CP title, CLI prefix, and theme accent are all overridable via `config/stoke.yaml` / `STOKE_*` environment variables).*
> **Target Stack:** Laravel Rust (`laravel-rust` v0.1.x beta / Axum + Tokio + MiniJinja + Inertia v3 + Reverb + Durable Workflows), Rust 2024 Edition, React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` + TipTap, Embedded `rmcp` MCP Server (`stdio` + Streamable HTTP).
> **Document Role:** Execution-ready architectural blueprint and atomic task tracker for human engineers and autonomous coding agents.

---

## Progress Dashboard

Update counts and statuses as tasks are completed. Pick the first unchecked task whose dependencies are satisfied. Tasks prefixed **`R`** are mandatory pre-implementation **Research Spikes** that output verified specs under `docs/research/` before dependent **`T`** build tasks begin.

| Phase | Milestone | Research / Build | Total Tasks | Completed | Status |
| :--- | :--- | :---: | :---: | :---: | :--- |
| **Phase 0** | Project Setup, Workspace Architecture & Laravel Rust Beta Validation | `2R + 6T` | 8 | `8 / 8` | `Complete` |
| **Phase 1** | Core Flat-File Content Engine, Blueprints, Validator & Query Builder | `1R + 10T` | 11 | `11 / 11` | `Complete` |
| **Phase 2** | Templating, Public Routing, Media Pipeline & SEO | `2R + 9T` | 11 | `11 / 11` | `Complete` |
| **Phase 3** | Embedded Rust MCP Server (`stdio` + Streamable HTTP) & Agent Skills | `1R + 8T` | 9 | `9 / 9` | `Complete` |
| **Phase 4** | Control Panel Design System & Authoring MVP | `1R + 11T` | 12 | `12 / 12` | `Complete` |
| **Phase 5** | Split-Screen Live Preview (Reverb), Durable Workflows, Git & Polish | `1R + 8T` | 9 | `9 / 9` | `Complete` |
| **Phase 6** | End-to-End Agent Benchmark, Security Hardening & Production Readiness | `1R + 5T` | 6 | `6 / 6` | `Complete` |
| **v0.2** | Visual Click-to-Edit Overlays in Split-Screen Live Preview | `1T` | 1 | `1 / 1` | `Complete` |
| **Phase 10** | MCP Prompts, `update_asset_meta` & Durable Bulk AI Workflows | `1R + 6T` | 7 | `7 / 7` | `Complete` |
| **Phase 11** | Forms Engine (Forms 2.0 + Easy Forms), Automagic URLs, Connect, Anti-Spam & MCP | `1R + 9T` | 10 | `3 / 10` | `In Progress` |
| **Total** | **All Phases + v0.2 + Phases 10–11** | **`11R + 73T`** | **84** | **`77 / 84`** | **`In Progress`** |

---

## 1. Executive Summary & Architectural Philosophy

### Core Product Thesis
A developer—or an AI coding agent—must be able to run `stoke init`, read the workspace, and immediately know how to model content, author structured entries, build fast server-rendered templates, and ship a production website **without guessing undocumented conventions**.

Stoke achieves this by fusing three mutually reinforcing pillars into a single compiled Rust binary:

1. **Flat-File, Git-Native Content Engine at Rust Speed:** Content entries, YAML Blueprints, reusable Fieldsets/Blocks, Navigation trees, Taxonomies, Globals, and MiniJinja templates live as plain, deterministic text files in Git. At runtime, Stoke holds the entire content graph in memory via lock-free atomic snapshots (`ArcSwap<ContentGraph>`) refreshed incrementally by a filesystem watcher (`notify`), delivering sub-millisecond reads without Statamic's PHP cache-serialization overhead.
2. **Studio-Grade Control Panel on Laravel Rust + Inertia v3:** Editors work inside a calm, distraction-free React + TypeScript + Tailwind v4 + `shadcn/ui` + TipTap authoring studio served over Laravel Rust's native Inertia v3 protocol, paired with real-time split-screen Live Preview and multi-user presence over built-in Laravel Reverb WebSockets, plus durable editorial approval and scheduled publishing via Laravel Rust Durable Workflows.
3. **AI-Native Architecture (AX) as a First-Class Subsystem:** Rather than bolting AI chat onto a Control Panel sidebar, Stoke treats coding and content agents as primary citizens:
   - Every YAML Blueprint compiles deterministically to **JSON Schema (Draft 2020-12)** at runtime.
   - An **embedded Rust MCP Server** (`rmcp`) ships inside the binary supporting both zero-config local `stdio` (`stoke mcp`) and authenticated remote Streamable HTTP (`/mcp`) with scoped tokens and draft-first approval guardrails.
   - `stoke init` scaffolds `AGENTS.md`, `CLAUDE.md`, `.mcp.json`, and six progressive-disclosure **Agent Skills** (`.agents/skills/*/SKILL.md`) so any agent operates inside a tight, verifiable feedback loop (`introspect -> author -> validate_project -> render_route_preview`).

### Non-Negotiable Architectural Principles

| Principle | Concrete Implementation Rule |
| :--- | :--- |
| **Flat Files for Content, SQL for Operations** | Entries, Blueprints, Fieldsets, Taxonomies, Globals, Navs, Form definitions/Blueprints (`content/forms/*.yaml`, `blueprints/forms/*.yaml`), and Asset metadata live in Git-friendly Markdown/YAML. Users, Sessions, RBAC Roles, MCP Personal Access Tokens, Durable Workflow checkpoints, Editorial Reviews, Audit Logs, Form Submissions & delivery logs (plus private non-public form uploads), and the FTS5 Search Index live in SQLite (default, zero-config) or PostgreSQL (multi-node production). Never pollute Git diffs with login timestamps, session tokens, or visitor PII. |
| **Deterministic Serialization** | Every YAML/frontmatter write uses `IndexMap` key ordering (Blueprint field order, system keys first) and atomic temp-file + `fsync` + `rename` writes. Round-tripping an unchanged entry produces a zero-byte Git diff. |
| **Zero-JS Public Delivery by Default** | Public pages (including `{{ form(...) }}` and Automagic standalone `/f/{handle}` forms) render purely server-side via MiniJinja to clean semantic HTML and work without JavaScript via POST/PRG. React/Inertia JavaScript loads **only** on Control Panel routes (`/cp/*`); an optional, standalone ~3 KB progressive script (`stoke-forms.js`) may be opted into per form for AJAX submit, live `show_when`, and Precognition blur validation. |
| **Fail-Loud Schema Validation** | Invalid frontmatter, broken relation UUIDs, missing asset paths, or broken template references emit structured diagnostics (`file`, `field_path`, `expected`, `actual`, `fix_hint`) across CLI (`stoke validate`), CP, and MCP. |
| **Compiled Engine, Runtime Schemas** | Rust static typing guarantees safety and speed for the CMS runtime, while user content types stay dynamic YAML Blueprints so new sites never require Rust recompilation to add a field or collection. |

### Laravel Rust (`v0.1.x` Beta) Capabilities, Grounded APIs & Known Beta Gaps

Research against `laravel/rust-framework` (`laravel-rust` crate, lib name `laravel`, public beta released Dec 2026) establishes the exact framework surface Stoke builds upon—and the explicit adapters needed where beta APIs are still maturing:

| Laravel Rust Subsystem | Verified Beta API / Mechanism | Stoke Integration Strategy & Beta Gap Mitigation |
| :--- | :--- | :--- |
| **Bootstrap & Routing** | `Application::configure().with_routing(\|routing, _\| { routing.web(web); routing.api(api); })`, `laravel::routing::{Router, RouteGroup}` (`prefix`, `middleware`, `domain`, `.group()`, `.fallback()`), built on Axum + Tokio. | Mount `/cp/*` (Inertia + Auth), `/api/v1/*` (Public Content API), `/img/*` (HMAC-signed Media Transforms), `/mcp` (Streamable HTTP, bypassing CSRF `PreventRequestForgery`), and register Stoke's public catch-all URI resolver as `.fallback(...)`. |
| **MiniJinja Templates** | `minijinja` Cargo feature (default). `laravel::view::{view, share, vite, vite_react_refresh, csp_nonce}` renders `resources/views/*.html`. | **Beta Gap:** `laravel::view` wraps MiniJinja internally and does not expose a stable hook for registering custom CMS filters, functions, and a hot-reloaded `/templates` loader. **Workaround:** Use `laravel::view` exclusively for Inertia's root view (`resources/views/app.html` with `vite()`/`csp_nonce()`), and run a dedicated CMS-owned `Arc<RwLock<minijinja::Environment<'static>>>` in `stoke-templates` for public site templates. |
| **Inertia.js v3** | `inertia` feature (default). `inertia.render("Page", props! { ... })`, `inertia::defer(async \|\| ...)`, `.live(on: Event)` for Reverb-synced props, `inertia::Middleware` (`version()`, `configure()`). | Power the entire Control Panel SPA. Use `inertia::defer` for heavy analytics/Git diff tabs and `.live()` for the AI/MCP Activity & Approval Inbox and real-time entry index updates. |
| **Reverb WebSockets** | `reverb` feature + `laravel reverb:start`. `#[event(broadcast(...))]`, `laravel::broadcast::{event, public, private, presence}`, channel auth in `src/routes/channels.rs`. | Use `private` channels (`cp.preview.{token}`) for instant Live Preview HTML/reload broadcasts and `presence` channels (`cp.entry.{collection}.{id}`) for live multi-user presence & soft-locking badges. |
| **Durable Workflows** | `workflows` feature. `#[workflow]` with `async fn handle(self, run: &Run) -> laravel::Result<()>` using `run.step("name", fut).await?` and `run.sleep(duration).await?`. | Power scheduled publishing (`run.sleep(until_publish)`) and multi-step editorial review pipelines. **Beta Gap:** External signal/await API on `Run` is evolving in `0.1.x`. **Workaround:** Persist approval state in `editorial_reviews` table; approval endpoint updates DB + triggers workflow resumption/next step idempotently, isolating Stoke from any `Run::signal` API churn. |
| **Storage** | `laravel::storage::{local, public, DiskConfig}` + `s3` feature flag. | Wrap `laravel::storage` behind a `StokeDisk` adapter for asset upload/read/delete while storing Git-friendly `.meta/<file>.yaml` sidecars locally or alongside media. |
| **Full-Text Search** | `laravel::search` provides FTS synced to `#[model]` SQL database models (not flat files). | **Architecture Decision:** Flat-file entries are not SQL models. Implement a dedicated `SearchIndex` trait backed by **SQLite FTS5** (zero external services, BM25 ranking, snippets, shared operational DB) synced directly from `ContentStore` mutations. Keep `laravel::search` optional for SQL-backed operational tables. |
| **Auth, Input & CLI** | `laravel::auth::{Authenticated<User>, #[derive(Authenticatable)]}`, `#[laravel::input]` typed validation, `#[laravel::console::command]` (Clap-backed). | Use `Authenticated<User>` + custom RBAC `PermissionGuard` middleware for CP routes. Register `stoke:*` commands (`init`, `mcp`, `validate`, `build`, `reindex`, `token:create`) via `laravel::console` AND expose a thin `stoke` CLI alias. |
| **Cargo Workspace & `laravel dev`** | Standard `laravel/rust` projects expect root crate `src/app.rs`, `src/routes/`, `resources/js/`, `resources/views/`. | **Beta Note:** Keep the root package as the runnable Laravel Rust application (`src/main.rs`, `src/app.rs`) and place CMS domain crates under `crates/stoke-*` as workspace members so `laravel dev`, `laravel migrate`, and `cargo run` work with zero friction while maintaining fast incremental compilation. |

---

## 2. Competitive Research Synthesis

### Comparative Analysis Matrix

| Dimension | Statamic (5.x / PHP Laravel) | Craft CMS (5.x / PHP Yii) | Ghost CMS (5.x / Node.js) | Astro (5.x / JS Build) | **Stoke (Laravel Rust)** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Primary Storage** | Flat-file Markdown + YAML (`content/`), optional Eloquent driver | Relational SQL (MySQL/Postgres) + Project Config YAML for schema | Relational SQL (SQLite/MySQL) with Lexical JSON body | Local flat files (MD/MDX/JSON/YAML) + pluggable remote Content Layer loaders | **Hybrid:** Flat-file MD/YAML (Git truth) + SQLite/Postgres (auth, workflows, FTS5, audit) |
| **Query & Indexing Layer** | **The Stache** (serialized file cache hydrated per PHP request; cache warming complexity) | SQL Element Queries (powerful joins, eager loading, relational rigor) | Bookshelf/Knex ORM + Content API (read) / Admin API (write) | Build-time data store synced via Loaders; static bundle output | **Lock-free `ArcSwap<ContentGraph>`** in memory + `notify` watcher + SQLite FTS5 (zero Stache staleness) |
| **Content Modeling & Schemas** | YAML Blueprints, Sections/Tabs, reusable Fieldsets (`import`), Conditional fields, Replicator, Bard | Unified Elements, **global reusable Entry Types**, Matrix-as-nested-Entries, Field Layouts, `InputSchemaFieldInterface` | Fixed domain model (Posts, Pages, Tags, Authors, Members) — rigid schema | `defineCollection()` with **Zod schemas**; fail-loud build validation & generated TS types | **YAML Blueprints + global reusable Fieldsets/Blocks**, conditional fields, Replicator & Aesop, **fail-loud runtime validator + JSON Schema 2020-12 compiler** |
| **Authoring & Editor UX** | Vue CP, Bard (ProseMirror/TipTap) with inline sets, Live Preview, Git automation | Slideouts for nested edits, **Element Cards & colored Chips**, Drafts vs. Revisions, Live Preview | **Best-in-class distraction-free Lexical canvas**, `/` slash cards, drag-drop media, clean Settings drawer | No built-in Control Panel (code/Git or external headless CMS) | **Studio React/shadcn CP:** Ghost-calm TipTap/Aesop canvas + Craft slideouts/chips + Statamic Replicator + Reverb split-screen Live Preview |
| **Public Templating & Delivery** | Antlers / Blade SSR; optional Static Caching; Glide on-the-fly image transforms | Twig SSR or native GraphQL headless | Sandboxed Handlebars SSR (`GScan` theme validator) + headless Content API | Zero-JS HTML-first `.astro` templates + Islands + `<Image />` optimization | **Zero-JS HTML-first MiniJinja** with Data Cascade, custom filters, built-in Rust AVIF/WebP transforms, optional static cache/export & Content API |
| **SEO & Editorial Ops** | Via addons (SEOPress/Alt SEO) or manual fieldsets; Pro revisions/workflows | Via plugins (SEOmatic); native multi-site, drafts/revisions, granular RBAC | **Zero-plugin built-in SEO**, OG/Twitter, JSON-LD, sitemap, webhooks, crisp scheduling | Manual/community integrations; no built-in editorial workflow | **Zero-plugin SEO (`seo_head()`, JSON-LD, sitemap, RSS)**, webhooks, Durable Workflow approvals & scheduling |
| **AI & MCP Readiness** | Community/external plugins; Antlers syntax less common in LLM pretraining | **Pioneering:** `InputSchemaFieldInterface` exposes per-field JSON Schema to MCP clients | Third-party MCP wrappers over Admin/Content API | Great DX for coding agents (strict Zod errors), but no runtime CMS MCP server | **Built-in Native Differentiator:** Compiled `rmcp` server (`stdio` + Streamable HTTP), Blueprint-to-JSON-Schema, `render_route_preview`, 6 modular `SKILL.md` files |

### What We Steal / What We Reject / What Rust Unlocks

#### What We Steal
- **From Statamic:** Flat-file directory ergonomics (`/content`, `/blueprints`, `/fieldsets`, `/globals`, `/navs`), the **Data Cascade**, the **Augmentation pipeline**, YAML `import:` fieldsets, Replicator + Bard-style hybrid block editing (named **Aesop** in Stoke), sidecar asset `.meta/*.yaml`, and signed on-the-fly image transform presets.
- **From Craft CMS 5:** Decoupled global reusable **Block/Entry schemas**, unified `ElementRef` identity, per-fieldtype **JSON Schema compilation** (`InputSchemaFieldInterface` equivalent), **Slideout drawers** for contextual nested editing, visual **Element Cards & colored Chips**, and strict separation of **Drafts vs. Revisions**.
- **From Ghost CMS:** **Distraction-free editorial polish** (68ch writing measure, `/` slash-command card palette, drag-and-drop media upload, collapsible inspector drawer), **zero-plugin SEO & JSON-LD defaults**, clean Admin vs. Content API vs. Theme boundaries, **GScan-style static template/project linting**, and webhooks.
- **From Astro:** **Fail-loud deterministic schema validation** with exact file/field diagnostics, pluggable **`ContentLoader` abstraction**, **HTML-first zero-JS public rendering**, and strict schema-checked image references with automatic `width`/`height` (zero CLS).

#### What We Reject
- **Statamic's Stache Complexity & Antlers:** No per-request file cache warming, no PHP serialization drift, and no bespoke Antlers template language that LLMs routinely hallucinate (Jinja2/MiniJinja is universally mastered by every developer and LLM).
- **Craft's Database-Only Content & Heavy Plugin Tax:** Content belongs in Git, not opaque relational join tables; core SEO, image transforms, and MCP support belong in core, not $300+ third-party plugin stacks.
- **Ghost's Rigid Schema:** Developers must be able to model arbitrary structured content (case studies, docs, directories, landing pages, SaaS pricing) without shoehorning everything into "Posts."
- **Astro's Missing Editorial Studio:** Non-technical editors and marketing teams need a joyful visual Control Panel with live preview, media cropping, and editorial approvals—not raw Git pull requests.

#### What Rust + Laravel Rust Unlocks
- **Zero-Latency In-Memory Content Graph:** Persistent Tokio process with lock-free `ArcSwap<ContentGraph>` reads (~50–200 µs per SSR page vs. 30–150 ms in PHP/Node CMSs) and ~15–30 MB baseline RAM.
- **Native SIMD Image Processing:** `fast_image_resize` + `image` + `webp` + `ravif` compiled directly into the binary—zero ImageMagick/GD vulnerabilities or external Node `sharp` binary mismatches.
- **Single-Binary Embedded MCP Server:** Running `stoke mcp` starts a sub-50 ms cold-boot `stdio` MCP server sharing the exact same `ContentStore`, `Validator`, `Augmenter`, and `TemplateEngine` as the web server—no HTTP sidecar required for local coding agents!
- **Real-Time Live Preview & Durable Editorial Workflows Out of the Box:** Native Rust Reverb WebSockets and checkpointed `laravel::workflow` state machines eliminate external Redis/Temporal infrastructure for MVP deployments.

### Essential Feature Matrix (MVP vs. v1.0 vs. Post-v1)

| Subsystem | **MVP (Phases 0–4)** | **v1.0 (Phases 5–6)** | **Post-v1 (Roadmap)** |
| :--- | :--- | :--- | :--- |
| **Core Content Engine** | Flat-file Markdown+YAML & pure YAML entries; `ArcSwap<ContentGraph>`; `notify` watcher; YAML Blueprints, Tabs/Sections, Fieldsets (`import`), reusable Blocks; 18 core fieldtypes; Conditional `show_when`; Runtime Validator; Augmentation w/ cycle protection; Query Builder; Collections (flat, dated, structured trees), Taxonomies, Globals, Navs; SQLite FTS5 search. | Drafts vs. Revisions snapshots; Multi-site localization & entry lineage fallback; Optimistic concurrency ETags; Full `stoke validate --strict` CI mode. | Remote/API `ContentLoader` plugins (JSON, CSV, Airtable, HTTP); Optional Postgres content driver for >100k-entry catalogs; GraphQL endpoint; `stoke codegen` TS/Rust SDK generator. |
| **Templating & Delivery** | Catch-all URI router; Data Cascade; MiniJinja engine w/ hot reload & custom filters/functions; Signed on-the-fly WebP/AVIF image transforms + disk cache; Zero-plugin `seo_head()`, Open Graph, JSON-LD, `/sitemap.xml`, `/robots.txt`, `/rss.xml`; Read-only `/api/v1/content/*` JSON API. | Static HTML response cache w/ instant tag invalidation; `stoke build --static` full static HTML export; Outgoing Webhooks (`entry.*`, `blueprint.*`). | Edge CDN purge adapters (Cloudflare, Fastly); Incremental static regeneration; Multi-theme packaging & marketplace registry. |
| **Control Panel (Inertia)** | Auth + RBAC roles; Studio shell + `Cmd+K` Command Palette; Collection/Taxonomy Data Tables (search/filter/sort/bulk); Dynamic Blueprint-to-Form renderer; TipTap/Aesop editor w/ `/` slash commands & inline sets; `@dnd-kit` Replicator & Nav tree builder; Slideout nested editor; Element Cards/Chips; Asset Manager + Focal Point picker; Blueprint Visual Builder & Globals editor. | Split-screen **Live Preview** over Reverb (device frames, transient draft overlay, scroll sync); Multi-user presence & soft-locking; Durable Workflow **Editorial Approvals** & **Scheduled Publishing**; Git status/diff/commit viewer; **AI/MCP Activity Log, PAT Manager & Draft Approval Inbox**; Multi-site switcher. | Visual drag-and-drop click-to-edit overlays inside Live Preview iframe; Custom CP fieldtype plugin registry; Automated editorial analytics dashboard; Real-time Yjs CRDT co-editing inside TipTap. |
| **AI-First / AX Layer** | `stoke init` (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, 6 `.agents/skills/*/SKILL.md`); Blueprint-to-JSON-Schema 2020-12 compiler; Embedded `rmcp` server (`stdio` + Streamable HTTP `/mcp`); 22 deterministic MCP tools + `stoke://` resources; Scoped PAT auth + structured self-healing error protocol. | Draft-only agent policy & CP approval inbox integration; Automated **"Zero-to-Site" Agent Benchmark** harness; MCP audit trail & diff rollback. | MCP Prompts & durable bulk AI workflows (**shipped in Phase 10**); Semantic vector & hybrid RRF search (**shipped in v0.3**); Scoped MCP Forms & Submissions tools (`mcp:submissions`, **Phase 11**). |
| **Forms Engine (Phase 11)** | *(Planned in Phase 11)* | *(Planned in Phase 11)* | **Phase 11:** Flat-file Form configs/Blueprints (`20` core `FieldType`s + non-data layout items), reusable entry-scoped forms, Automagic standalone URLs (`/f/{handle}`), Zero-JS `{{ form(...) }}` + opt-in ~3 KB progressive script, private/ephemeral file uploads, layered anti-spam + Spam rescue, Connect tab (`laravel::mail` + custom `lettre` SMTP, `laravel::slack`, HMAC Webhooks), 3-panel CP Form Builder + `.live()` Submissions Inbox + CSV/JSON export, and `mcp:submissions` MCP tools. **Post-Phase 11:** Multi-page branching & visual logic tree, partial/abandoned submissions, `address`/`image_choices` fields, response analytics charts, third-party CRM connectors. |

---

## 3. System Architecture

### Repository & Directory Layout

Stoke uses a **Cargo Workspace** where the root crate is a standard Laravel Rust application (preserving full compatibility with `laravel dev`, `laravel migrate`, `laravel reverb:start`, and Laravel Cloud) while modularizing all CMS engine subsystems into clean workspace crates under `crates/`.

```text
stoke/
├── Cargo.toml                         # Cargo workspace root + runnable Laravel Rust app
├── package.json                       # Vite + React 19 + TS + Tailwind v4 + TipTap + shadcn
├── vite.config.ts                     # @tailwindcss/vite + laravel-vite-plugin + React
├── components.json                    # shadcn/ui registry config (Radix + Tailwind v4)
├── AGENTS.md                          # Primary AI coding agent operating guide (generated by `stoke init`)
├── CLAUDE.md                          # Concise Claude Code entry pointing to AGENTS.md & skills
├── .mcp.json                          # Zero-config local stdio MCP server config (`stoke mcp`)
├── .agents/
│   └── skills/                        # Progressive-disclosure Agent Skills (6 modular skills)
│       ├── stoke-architecture/SKILL.md
│       ├── stoke-blueprints/SKILL.md
│       ├── stoke-templating/SKILL.md
│       ├── stoke-content-modeling/SKILL.md
│       ├── stoke-media-seo/SKILL.md
│       └── stoke-control-panel/SKILL.md
├── config/
│   ├── stoke.yaml                     # Brand name, CP prefix, sites/locales, media presets, MCP policy
│   └── webhooks.yaml                  # Outgoing webhook definitions (optional)
├── blueprints/                        # Runtime YAML content schemas (Git-tracked)
│   ├── collections/
│   │   ├── pages/page.yaml
│   │   └── articles/article.yaml
│   ├── taxonomies/
│   │   └── tags/tag.yaml
│   ├── globals/
│   │   └── site.yaml
│   ├── forms/
│   │   └── contact.yaml               # Form Blueprint (reuses core FieldTypes + file/time + layout items)
│   └── assets/
│       └── default.yaml               # Custom metadata fields for uploaded assets
├── fieldsets/                         # Reusable YAML field groups (`import: seo`)
│   ├── seo.yaml
│   └── link_button.yaml
├── blocks/                            # Global reusable Replicator & Aesop block schemas (Craft 5 style)
│   ├── hero.yaml
│   ├── callout.yaml
│   ├── feature_grid.yaml
│   └── code_snippet.yaml
├── content/                           # Flat-file content repository (Git Single Source of Truth)
│   ├── collections/
│   │   ├── pages/
│   │   │   ├── collection.yaml        # Route pattern, template, structure, sites, sort defaults
│   │   │   ├── home.md
│   │   │   └── about.md
│   │   └── articles/
│   │       ├── collection.yaml
│   │       └── 2026-12-01.hello-stoke.md
│   ├── trees/                         # Hierarchical page structures & navigations
│   │   ├── collections/pages.yaml
│   │   └── navigations/main.yaml
│   ├── taxonomies/
│   │   └── tags/
│   │       ├── taxonomy.yaml
│   │       └── rust.yaml
│   ├── globals/
│   │   └── site.yaml
│   ├── forms/
│   │   └── contact.yaml               # Form settings, Connect rules, Automagic URL, limits, spam config
│   └── drafts/                        # Optional uncommitted/working draft overlays (gitignored or branch-tracked)
├── templates/                         # Public MiniJinja templates (Zero-JS HTML-first)
│   ├── layouts/
│   │   └── base.html
│   ├── pages/
│   │   ├── home.html
│   │   └── show.html
│   ├── articles/
│   │   ├── index.html
│   │   └── show.html
│   ├── blocks/
│   │   ├── hero.html
│   │   └── callout.html
│   ├── forms/                         # Optional themeable form partials & Automagic page override
│   │   ├── form.html
│   │   └── automagic.html
│   ├── emails/                        # Optional MiniJinja form notification & auto-responder templates
│   └── partials/
│       ├── nav.html
│       └── pagination.html
├── storage/
│   ├── app/public/assets/             # Uploaded media + `.meta/<filename>.yaml` sidecars
│   ├── app/private/form-uploads/      # Quarantined visitor form uploads (never public, never Git-tracked)
│   ├── cache/
│   │   ├── images/                    # Transformed WebP/AVIF derivative cache
│   │   └── html/                      # Optional static HTML page cache
│   └── stoke.sqlite                   # Default zero-config operational DB (auth, FTS5, workflows, MCP logs)
├── database/
│   └── migrations/                    # Laravel Rust SQL migrations (users, roles, tokens, reviews, fts5, audit)
├── resources/
│   ├── views/
│   │   └── app.html                   # Laravel Rust root view for Inertia CP (`vite()`, `csp_nonce()`)
│   ├── css/
│   │   └── app.css                    # Tailwind v4 `@import "tailwindcss"` + `@theme` 3-layer tokens
│   └── js/                            # Control Panel React + TypeScript + Inertia v3 SPA
│       ├── app.tsx
│       ├── types/                     # Blueprint, Entry, FieldValue, Asset, MCP TS interfaces
│       ├── layouts/                   # StudioLayout, AuthLayout, SplitPreviewLayout
│       ├── components/
│       │   ├── ui/                    # shadcn/ui Radix primitives (Button, Dialog, Sheet, Command, etc.)
│       │   ├── fields/                # 1:1 Blueprint fieldtype renderers (18 components)
│       │   ├── editor/                # TipTap/Aesop editor, SlashMenu, ReplicatorBuilder, NavTree
│       │   ├── media/                 # AssetGrid, MediaPickerModal, FocalPointEditor
│       │   └── studio/                # CommandPalette, SlideoutDrawer, ElementCard, StatusChip
│       └── pages/                     # Inertia pages (Dashboard, Entries/Index, Entries/Edit, Assets, Blueprints, Git, AiInbox)
├── crates/                            # Pure Rust modular CMS crates (fast incremental builds & isolated tests)
│   ├── stoke-core/                    # SafePath, YAML/MD codec, FieldValue, Blueprint, Validator, JsonSchema, ContentStore, QueryBuilder, Augmenter, FTS5
│   ├── stoke-templates/               # CMS-owned MiniJinja engine, Data Cascade, filters/functions, SEO head, Sitemap/RSS, Template linter
│   ├── stoke-media/                   # Disk abstraction, sidecar `.meta/*.yaml`, HMAC transform signer, fast_image_resize/WebP/AVIF pipeline
│   ├── stoke-mcp/                     # Embedded `rmcp` MCP server (`stdio` + Streamable HTTP Tower service), 22 tools, `stoke://` resources
│   └── stoke-git/                     # Git status/diff/commit/log abstraction (`gix` read + safe git commit wrapper)
├── src/                               # Root Laravel Rust binary crate
│   ├── main.rs                        # Boots CLI (`stoke` / `laravel`) or HTTP Server
│   ├── app.rs                         # `Application::configure()` wiring routes, middleware, workflows, channels, commands
│   ├── state.rs                       # Shared `AppState` (`Arc<ContentStore>`, `TemplateEngine`, `MediaService`, `SearchIndex`)
│   ├── routes/
│   │   ├── web.rs                     # `/cp/*` Inertia routes, `/img/*` media, `/sitemap.xml`, `.fallback(public::resolve)`
│   │   ├── api.rs                     # `/api/v1/content/*` public API + `/mcp` Streamable HTTP service
│   │   ├── channels.rs                # Reverb private/presence channel authorization
│   │   └── console.rs                 # `stoke:init`, `stoke:mcp`, `stoke:validate`, `stoke:build`, `stoke:reindex`, `stoke:token`
│   ├── http/
│   │   ├── middleware/                # `RequirePermission`, `McpBearerAuth`, `StaticHtmlCache`
│   │   └── handlers/                  # `public.rs`, `media.rs`, `forms.rs`, `cp/*` (entries, blueprints, assets, forms, preview, git, workflows, mcp_inbox)
│   ├── models/                        # `User`, `Role`, `McpToken`, `EditorialReview`, `Revision`, `AuditLog`
│   ├── events/                        # `PreviewUpdated`, `EntrySaved`, `McpActionLogged` (`#[event(broadcast(...))]`)
│   └── workflows/                     # `EditorialApprovalWorkflow`, `ScheduledPublishWorkflow` (`#[workflow]`)
├── docs/
│   └── research/                      # Output specs from Phase 0-6 pre-build Research Spikes (`R0.1`–`R6.1`)
└── tests/
    ├── integration/                   # Full HTTP + Inertia + MCP + FTS5 integration tests (`#[laravel::test]`)
    └── agent_benchmark/               # Phase 6 "Zero-to-Site" automated MCP verification suite
```

### Core Rust Data Structures (`crates/stoke-core`)

Every core type uses `indexmap::IndexMap` for deterministic key ordering (guaranteeing clean Git diffs) and `serde` for symmetric YAML/JSON round-tripping.

```rust
use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use arc_swap::ArcSwap;

/// Strongly-typed recursive representation of any CMS field value.
/// Avoids untyped `serde_json::Value` soup while supporting runtime YAML Blueprints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldValue {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
    String(String),
    /// Structured TipTap/ProseMirror document with optional inline Aesop block sets.
    Aesop(Vec<AesopNode>),
    /// Ordered modular page-builder blocks (Statamic Replicator / Craft Matrix).
    Replicator(Vec<ReplicatorBlock>),
    /// Ordered list of values (tags, multi-select, relation IDs, asset paths).
    List(Vec<FieldValue>),
    /// Nested field group or inline map with deterministic key order.
    Map(IndexMap<String, FieldValue>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AesopNode {
    /// ProseMirror/TipTap JSON node (paragraph, heading, list, codeBlock, table, etc.)
    Prose { node: serde_json::Value },
    /// Embedded structured block set referencing a schema in `blocks/` or inline blueprint set.
    Set {
        id: String,
        #[serde(rename = "type")]
        block_type: String,
        enabled: bool,
        values: IndexMap<String, FieldValue>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplicatorBlock {
    pub id: String,
    #[serde(rename = "type")]
    pub block_type: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub values: IndexMap<String, FieldValue>,
}

fn default_true() -> bool { true }

/// Uniform element identity across entries, terms, assets, and globals (Craft 5 inspired).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Entry { collection: String },
    Term { taxonomy: String },
    Asset { disk: String },
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ElementRef {
    pub id: String, // ULID or UUIDv7 (time-sortable, URL-safe)
    pub kind: ElementKind,
    pub site: String,
}

/// Runtime YAML Blueprint schema definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Blueprint {
    pub handle: String,
    pub namespace: String, // e.g. "collections/articles", "globals", "blocks"
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>, // Used for Craft-inspired Element Chips
    pub sections: IndexMap<String, BlueprintSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintSection {
    pub display: String,
    #[serde(default)]
    pub placement: SectionPlacement, // Main | Sidebar
    pub fields: Vec<BlueprintFieldEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionPlacement {
    #[default]
    Main,
    Sidebar,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BlueprintFieldEntry {
    Import {
        import: String, // References `fieldsets/<handle>.yaml`
        #[serde(default)]
        prefix: Option<String>,
    },
    Inline(FieldDefinition),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDefinition {
    pub handle: String,
    pub display: String,
    #[serde(rename = "type")]
    pub field_type: FieldType,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub localizable: bool,
    #[serde(default = "default_width")]
    pub width: u8, // 25, 33, 50, 66, 75, 100 (12-col CP grid)
    #[serde(default)]
    pub default: Option<FieldValue>,
    #[serde(default)]
    pub validate: Vec<ValidationRule>,
    #[serde(default)]
    pub show_when: Option<ConditionExpr>,
    #[serde(default)]
    pub config: IndexMap<String, serde_json::Value>,
}

fn default_width() -> u8 { 100 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Text, Textarea, Markdown, Aesop, Replicator, Slug, Number, Toggle,
    Select, Checkboxes, Date, Asset, Entries, Terms, Link, Code, Color, Group,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum ValidationRule {
    Required,
    MinLength { value: usize },
    MaxLength { value: usize },
    Min { value: f64 },
    Max { value: f64 },
    Regex { pattern: String, message: Option<String> },
    Email,
    Url,
    UniqueInCollection,
    AllowedValues { values: Vec<String> },
    AllowedMimeTypes { types: Vec<String> },
    MaxItems { value: usize },
    MinItems { value: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionExpr {
    Equals { field: String, value: serde_json::Value },
    NotEquals { field: String, value: serde_json::Value },
    Truthy { field: String },
    In { field: String, values: Vec<serde_json::Value> },
    All { conditions: Vec<ConditionExpr> },
    Any { conditions: Vec<ConditionExpr> },
}

/// Canonical flat-file content entry stored in `ContentGraph`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub collection: String,
    pub blueprint: String,
    pub site: String,
    pub origin_id: Option<String>, // Multi-site translation lineage
    pub slug: String,
    pub uri: Option<String>,       // Computed from collection route pattern + tree parentage
    pub status: EntryStatus,
    pub published_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<String>,
    pub data: IndexMap<String, FieldValue>,
    pub body_markdown: Option<String>, // Trailing Markdown body after `---` frontmatter
    pub source_path: PathBuf,
    pub content_hash: String,      // BLAKE3 hash for optimistic concurrency (ETag) & echo suppression
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Draft,
    InReview,
    Scheduled,
    Published,
    Archived,
}

/// Immutable in-memory snapshot of the entire flat-file repository.
/// Readers grab an `Arc<ContentGraph>` with zero locks via `ArcSwap`.
#[derive(Debug, Default)]
pub struct ContentGraph {
    pub generation: u64,
    pub blueprints: HashMap<String, Arc<Blueprint>>,       // key: "collections/articles/article"
    pub fieldsets: HashMap<String, Arc<Fieldset>>,
    pub blocks: HashMap<String, Arc<Blueprint>>,           // global reusable block schemas
    pub collections: HashMap<String, Arc<CollectionConfig>>,
    pub taxonomies: HashMap<String, Arc<TaxonomyConfig>>,
    pub entries_by_id: HashMap<String, Arc<Entry>>,
    pub entries_by_uri: HashMap<(String, String), String>, // (site, normalized_uri) -> entry_id
    pub entries_by_collection: HashMap<String, Vec<String>>,
    pub terms_by_id: HashMap<String, Arc<Term>>,
    pub globals: HashMap<(String, String), Arc<GlobalSet>>,// (site, handle) -> GlobalSet
    pub navigations: HashMap<(String, String), Arc<NavTree>>,
    pub trees: HashMap<String, Arc<CollectionTree>>,
    pub backlinks: HashMap<String, HashSet<String>>,       // target_id -> referencing_entry_ids
    pub validation_issues: Vec<ValidationDiagnostic>,
}

/// Thread-safe handle shared across HTTP handlers, Live Preview, and MCP tools.
pub struct ContentStore {
    root: PathBuf,
    graph: ArcSwap<ContentGraph>,
    write_lock: tokio::sync::Mutex<()>, // Serializes disk mutations & atomic snapshot swaps
}

/// Hydrates raw `FieldValue` into template-ready `minijinja::Value` with cycle detection.
pub struct Augmenter<'a> {
    pub graph: &'a ContentGraph,
    pub max_depth: usize, // Default: 3 to prevent cyclic relation explosion
}
```

### Request Lifecycle Diagrams

#### 1. Public Page Render (Zero-JS HTML-First)
```mermaid
sequenceDiagram
    autonumber
    participant Browser
    participant Axum as Laravel Rust Router (.fallback)
    participant Cache as Static HTML Cache (opt.)
    participant Store as ContentStore (ArcSwap)
    participant Aug as Data Cascade & Augmenter
    participant Jinja as MiniJinja Engine

    Browser->>Axum: GET /articles/hello-stoke
    alt Static HTML Cache Hit
        Axum->>Cache: lookup(site, uri)
        Cache-->>Browser: 200 OK (HTML + ETag + X-Cache: HIT)
    else Cache Miss / Dynamic
        Axum->>Store: graph = store.load() [lock-free]
        Store-->>Axum: Arc<ContentGraph> (entry + site + globals + navs)
        alt URI Not Found or Draft (unauthenticated)
            Axum-->>Browser: 404 Not Found (templates/errors/404.html)
        else Entry Resolved
            Axum->>Aug: build_cascade(site, globals, collection, entry)
            Aug->>Aug: augment_fields(entry, depth=0, visited={id})
            Aug-->>Axum: Augmented Context Map
            Axum->>Jinja: render(resolved_template, ctx)
            Jinja-->>Axum: Rendered HTML (w/ seo_head, signed /img/ URLs)
            Axum->>Cache: store(site, uri, html, tags=[entry_id, "globals"])
            Axum-->>Browser: 200 OK (text/html; charset=utf-8)
        end
    end
```

#### 2. Control Panel Inertia Save + Atomic Write + Git Commit + FTS5 Sync
```mermaid
sequenceDiagram
    autonumber
    participant Editor as CP Editor (React + Inertia v3)
    participant Handler as CP Entry Handler (Rust)
    participant Val as Blueprint Validator
    participant Store as ContentStore (write_lock)
    participant Disk as Atomic File Writer
    participant SQL as SQLite/Postgres (FTS5 + Revisions)
    participant Git as stoke-git (Optional Auto-Commit)
    participant Reverb as Laravel Reverb

    Editor->>Handler: PUT /cp/collections/articles/entries/{id} (X-Inertia + If-Match ETag)
    Handler->>Handler: Check Authenticated<User> + RBAC Permission + ETag match
    Handler->>Val: validate_entry(blueprint, payload, graph)
    alt Validation Fails
        Val-->>Handler: Vec<ValidationDiagnostic>
        Handler-->>Editor: 302 / 422 Inertia validation errors (mapped to exact field handles)
    else Valid
        Handler->>Store: acquire write_lock()
        Store->>Disk: write temp -> fsync -> atomic rename (deterministic YAML)
        Store->>Store: register hash in watcher echo-suppression ring
        Store->>Store: rebuild affected indexes & atomic ArcSwap::store(new_graph)
        Store->>SQL: upsert FTS5 row + insert Revision snapshot + AuditLog
        opt Git Auto-Commit Enabled
            Handler->>Git: stage(entry_path) & commit(author=user, msg)
        end
        Handler->>Reverb: broadcast EntrySaved (triggers .live() props in CP Indexes)
        Handler-->>Editor: 303 Redirect / Inertia partial props (new ETag + toast)
    end
```

#### 3. Split-Screen Live Preview & Multi-User Presence over Reverb WebSockets
```mermaid
sequenceDiagram
    autonumber
    participant Editor as CP Split-Pane Editor (React)
    participant Preview as Preview Iframe (/cp/preview/{token})
    participant Handler as Preview Controller (Rust)
    participant Reverb as Laravel Reverb WS Server
    participant Other as Co-Editor Browser

    Editor->>Reverb: Join Presence Channel `cp.entry.articles.{id}`
    Reverb-->>Other: Presence MemberJoined (displays avatar + "Editing now" badge)
    Editor->>Reverb: Subscribe Private Channel `cp.preview.{token}`
    Editor->>Handler: POST /cp/preview/{token} (debounced 150ms unsaved form JSON)
    Handler->>Handler: Merge unsaved JSON as transient overlay on Arc<ContentGraph> (NO disk write)
    Handler->>Handler: Augment overlay + render MiniJinja template in memory
    Handler->>Handler: Store rendered HTML in short-lived TTL cache (preview_store[token])
    Handler->>Reverb: Broadcast `PreviewUpdated { token, version, errors }`
    Reverb-->>Editor: WS Event `PreviewUpdated`
    Editor->>Preview: postMessage("morph" or reload /cp/preview/{token}?v=N preserving scrollY)
    Preview->>Handler: GET /cp/preview/{token}?v=N
    Handler-->>Preview: 200 OK (Instant Preview HTML w/ non-destructive draft data)
```

#### 4. AI Coding / Content Agent MCP Loop (`stdio` & Streamable HTTP)
```mermaid
sequenceDiagram
    autonumber
    participant Agent as AI Agent (Claude Code / Cursor / Antigravity)
    participant MCP as stoke-mcp (rmcp: stdio or /mcp HTTP)
    participant Auth as PAT Scope & Policy Gate
    participant Store as ContentStore & Blueprint Compiler
    participant Jinja as MiniJinja + Link Checker
    participant CP as CP AI/MCP Inbox (Reverb .live())

    Agent->>MCP: tools/call get_site_map()
    MCP->>Store: inspect collections, blueprints, routes, templates
    Store-->>Agent: Site topology JSON
    Agent->>MCP: tools/call get_blueprint_json_schema(handle="collections/articles/article")
    Store-->>Agent: Strict JSON Schema (Draft 2020-12) w/ Replicator oneOf unions
    Agent->>MCP: tools/call upsert_entry(collection="articles", slug="...", data={...})
    MCP->>Auth: Verify scope (`mcp:write`) & Draft-Only Policy
    MCP->>Store: Validate against Blueprint -> Atomic write (or Draft if policy active)
    alt Validation Error
        Store-->>Agent: Structured Error { code, field_path, expected, fix_hint }
        Note over Agent: Agent self-corrects deterministically and retries
    else Success
        MCP->>CP: Log AuditEvent + Broadcast McpActionLogged
        Store-->>Agent: { id, uri, status, source_path }
    end
    Agent->>MCP: tools/call validate_project() & render_route_preview(uri="/articles/...")
    MCP->>Jinja: Compile templates + check broken links + render route HTML
    Jinja-->>Agent: { valid: true, status: 200, html_excerpt, warnings: [] }
```


---

## 4. AI-First & MCP Specification

### Embedded Rust MCP Server (`crates/stoke-mcp`)

Stoke embeds the official Rust Model Context Protocol SDK (**`rmcp`**, `modelcontextprotocol/rust-sdk`) directly into the compiled binary so there is zero external Node/Python sidecar and zero schema drift between the CMS runtime and AI clients.

#### Dual-Transport Architecture

| Transport | Invocation | Primary Clients | Auth & Safety Model |
| :--- | :--- | :--- | :--- |
| **`stdio`** (`transport-io`) | `stoke mcp` (or `laravel stoke:mcp`), pre-configured in `.mcp.json` | Claude Code, Cursor, Antigravity, Windsurf, Codex CLI | Local workspace trust (`--read-only` or `--draft-only` CLI flags supported). **Critical rule:** All `tracing` logs route exclusively to `stderr` so `stdout` carries pure newline-delimited JSON-RPC 2.0 frames. |
| **Streamable HTTP** (`transport-streamable-http-server`) | Mounted at `/mcp` (`POST` JSON-RPC + `GET` SSE stream) via `rmcp::transport::streamable_http_server::tower::StreamableHttpService` on Laravel Rust's Axum router (CSRF bypassed on `/mcp`) | Remote AI agents, CI pipelines, ChatGPT/Claude Connectors, team workflows | Mandatory `Authorization: Bearer stoke_pat_<hash>` header validated against `mcp_tokens` SQL table. Granular scopes (`mcp:read`, `mcp:write`, `mcp:schema`, `mcp:publish`), per-token rate limiting, full audit log, and configurable **Draft-Only Agent Policy** routing writes into the CP AI Approval Inbox. |

### Structured Self-Healing Error Protocol

Every MCP tool failure returns a deterministic JSON error payload (using MCP `isError: true` with machine-parseable JSON content) so agents can repair invalid inputs on the very next turn without human intervention:

```json
{
  "error": {
    "code": "BLUEPRINT_VALIDATION_FAILED",
    "message": "Entry data failed validation against blueprint 'collections/articles/article'.",
    "details": [
      {
        "field_path": "data.blocks[1].cta_url",
        "rule": "url",
        "expected": "Absolute https:// URL or site-relative /path",
        "actual": "not-a-url",
        "fix_hint": "Prefix with 'https://' or start with '/' for an internal route."
      }
    ],
    "schema_resource": "stoke://blueprints/collections/articles/article/schema.json"
  }
}
```

Standard error codes: `UNAUTHORIZED_SCOPE`, `NOT_FOUND`, `PATH_TRAVERSAL_BLOCKED`, `BLUEPRINT_VALIDATION_FAILED`, `CONFLICT_ETAG_MISMATCH`, `TEMPLATE_COMPILE_ERROR`, `BROKEN_REFERENCE`, `DRAFT_POLICY_ENFORCED`.

### Complete MCP Tool Catalog (22 Deterministic Tools)

#### A. Introspection Tools (`mcp:read`)

1. **`get_site_map`**
   - **Purpose:** Returns the entire project topology in one call so an agent never has to guess directory layouts or crawl files blindly.
   - **Input Schema:** `{ "type": "object", "properties": { "include_drafts": { "type": "boolean", "default": true } } }`
   - **Output Schema:** `{ "brand": "string", "sites": [{ "handle": "string", "locale": "string", "url": "string" }], "collections": [{ "handle": "string", "route": "string", "template": "string", "entry_count": "integer", "blueprints": ["string"] }], "taxonomies": [...], "globals": [...], "navigations": [...], "templates": ["string"], "blocks": ["string"], "fieldsets": ["string"] }`

2. **`list_blueprints`**
   - **Purpose:** Lists all blueprints, fieldsets, and global reusable block schemas with metadata and field summaries.
   - **Input Schema:** `{ "type": "object", "properties": { "namespace": { "type": "string", "enum": ["all", "collections", "taxonomies", "globals", "blocks", "fieldsets"], "default": "all" } } }`
   - **Output Schema:** `{ "items": [{ "key": "string", "namespace": "string", "handle": "string", "title": "string", "field_count": "integer", "required_fields": ["string"], "schema_uri": "string" }] }`

3. **`get_blueprint_json_schema`**
   - **Purpose:** Compiles a YAML Blueprint (resolving all `import:` fieldsets and global `blocks/`) into a strict **JSON Schema Draft 2020-12** object ready for tool-call payload construction.
   - **Input Schema:** `{ "type": "object", "required": ["blueprint"], "properties": { "blueprint": { "type": "string", "description": "Full key e.g. 'collections/articles/article' or 'globals/site'" } } }`
   - **Output Schema:** `{ "blueprint": "string", "json_schema": { "$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object", "properties": {}, "required": [] }, "example_frontmatter_yaml": "string" }`

4. **`query_entries`**
   - **Purpose:** Queries entries across a collection using filters, full-text search (FTS5), sorting, and pagination.
   - **Input Schema:** `{ "type": "object", "required": ["collection"], "properties": { "collection": { "type": "string" }, "site": { "type": "string" }, "status": { "type": "string", "enum": ["any", "draft", "in_review", "scheduled", "published", "archived"], "default": "any" }, "search": { "type": "string" }, "where": { "type": "array", "items": { "type": "object", "required": ["field", "op", "value"], "properties": { "field": { "type": "string" }, "op": { "type": "string", "enum": ["eq", "neq", "contains", "in", "gt", "lt"] }, "value": {} } } }, "sort_by": { "type": "string", "default": "updated_at" }, "sort_dir": { "type": "string", "enum": ["asc", "desc"], "default": "desc" }, "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 25 }, "offset": { "type": "integer", "minimum": 0, "default": 0 } } }`
   - **Output Schema:** `{ "total": "integer", "entries": [{ "id": "string", "slug": "string", "uri": "string|null", "title": "string", "blueprint": "string", "status": "string", "published_at": "string|null", "source_path": "string", "etag": "string" }] }`

5. **`get_entry`**
   - **Purpose:** Retrieves full raw data, Markdown body, augmented preview fields, and backlinks for a single entry by ID or `(collection, slug)`.
   - **Input Schema:** `{ "type": "object", "properties": { "id": { "type": "string" }, "collection": { "type": "string" }, "slug": { "type": "string" }, "site": { "type": "string" }, "augmented": { "type": "boolean", "default": false } } }`
   - **Output Schema:** `{ "entry": { "id": "string", "collection": "string", "blueprint": "string", "slug": "string", "uri": "string|null", "status": "string", "data": {}, "body_markdown": "string|null", "etag": "string", "source_path": "string" }, "backlinks": ["string"] }`

6. **`list_assets`**
   - **Purpose:** Lists media assets on configured disks with dimensions, MIME types, alt text, focal points, and available image transform presets.
   - **Input Schema:** `{ "type": "object", "properties": { "disk": { "type": "string", "default": "public" }, "folder": { "type": "string" }, "query": { "type": "string" }, "limit": { "type": "integer", "default": 50 } } }`
   - **Output Schema:** `{ "presets": ["string"], "assets": [{ "path": "string", "mime": "string", "width": "integer|null", "height": "integer|null", "alt": "string|null", "focal_point": [0.5, 0.5] }] }`

#### B. Authoring & Scaffolding Tools (`mcp:schema` / `mcp:write` / `mcp:publish`)

7. **`create_collection`** *(Scope: `mcp:schema`)*
   - **Purpose:** Creates or updates `content/collections/{handle}/collection.yaml`, optional tree file, and registers a default blueprint if none exists.
   - **Input Schema:** `{ "type": "object", "required": ["handle", "title"], "properties": { "handle": { "type": "string", "pattern": "^[a-z0-9_]+$" }, "title": { "type": "string" }, "route": { "type": "string", "description": "e.g. '/blog/{slug}' or '/{parent_uri}/{slug}'" }, "template": { "type": "string", "default": "{handle}/show" }, "layout": { "type": "string", "default": "layouts/base" }, "dated": { "type": "boolean", "default": false }, "structured": { "type": "boolean", "default": false }, "sort_field": { "type": "string", "default": "title" }, "sort_dir": { "type": "string", "enum": ["asc", "desc"], "default": "asc" }, "taxonomies": { "type": "array", "items": { "type": "string" } } } }`
   - **Output Schema:** `{ "handle": "string", "config_path": "string", "tree_path": "string|null", "default_blueprint": "string" }`

8. **`create_blueprint`** *(Scope: `mcp:schema`)*
   - **Purpose:** Writes a validated YAML Blueprint, Fieldset, or Global Block schema to `blueprints/`, `fieldsets/`, or `blocks/`, reloads `ContentStore`, and returns its compiled JSON Schema.
   - **Input Schema:** `{ "type": "object", "required": ["namespace", "handle", "title", "sections"], "properties": { "namespace": { "type": "string", "description": "e.g. 'collections/articles', 'globals', 'taxonomies/tags', 'blocks', 'fieldsets'" }, "handle": { "type": "string", "pattern": "^[a-z0-9_]+$" }, "title": { "type": "string" }, "icon": { "type": "string" }, "color": { "type": "string" }, "sections": { "type": "object" }, "overwrite": { "type": "boolean", "default": false } } }`
   - **Output Schema:** `{ "key": "string", "path": "string", "compiled_json_schema": {} }`

9. **`upsert_entry`** *(Scope: `mcp:write`, plus `mcp:publish` if `status: "published"`)*
   - **Purpose:** Creates or updates a flat-file entry after full Blueprint validation. Respects Draft-Only Agent Policy and optional optimistic locking via `expected_etag`.
   - **Input Schema:** `{ "type": "object", "required": ["collection", "slug", "data"], "properties": { "id": { "type": "string" }, "collection": { "type": "string" }, "blueprint": { "type": "string" }, "site": { "type": "string" }, "slug": { "type": "string", "pattern": "^[a-z0-9-]+$" }, "status": { "type": "string", "enum": ["draft", "in_review", "scheduled", "published"], "default": "draft" }, "published_at": { "type": "string", "format": "date-time" }, "data": { "type": "object" }, "body_markdown": { "type": "string" }, "expected_etag": { "type": "string" }, "commit_message": { "type": "string" } } }`
   - **Output Schema:** `{ "id": "string", "uri": "string|null", "status": "string", "policy_downgraded_to_draft": "boolean", "source_path": "string", "etag": "string", "warnings": ["string"] }`

10. **`delete_entry`** *(Scope: `mcp:write`)*
    - **Purpose:** Safely deletes an entry; blocks by default if other entries reference it via `backlinks` unless `force: true`.
    - **Input Schema:** `{ "type": "object", "required": ["id"], "properties": { "id": { "type": "string" }, "force": { "type": "boolean", "default": false } } }`
    - **Output Schema:** `{ "deleted_id": "string", "removed_path": "string", "broken_backlinks": ["string"] }`

11. **`upsert_global`** *(Scope: `mcp:write`)*
    - **Purpose:** Validates and updates a Global Set YAML file (e.g. `content/globals/site.yaml`).
    - **Input Schema:** `{ "type": "object", "required": ["handle", "data"], "properties": { "handle": { "type": "string" }, "site": { "type": "string" }, "data": { "type": "object" } } }`
    - **Output Schema:** `{ "handle": "string", "source_path": "string", "etag": "string" }`

12. **`upsert_navigation`** *(Scope: `mcp:write`)*
    - **Purpose:** Updates a hierarchical navigation tree (`content/trees/navigations/{handle}.yaml`), validating every referenced entry ID or URL.
    - **Input Schema:** `{ "type": "object", "required": ["handle", "tree"], "properties": { "handle": { "type": "string" }, "site": { "type": "string" }, "tree": { "type": "array", "items": { "type": "object", "properties": { "title": { "type": "string" }, "entry_id": { "type": "string" }, "url": { "type": "string" }, "children": { "type": "array" } } } } } }`
    - **Output Schema:** `{ "handle": "string", "node_count": "integer", "source_path": "string" }`

13. **`scaffold_template`** *(Scope: `mcp:schema`)*
    - **Purpose:** Generates a clean, accessible, MiniJinja starter template (`templates/{path}.html`) pre-wired to a Blueprint's exact field handles, Replicator block switch, `seo_head()`, and responsive `image()` filters—and compiles it immediately to guarantee zero syntax errors.
    - **Input Schema:** `{ "type": "object", "required": ["template_path"], "properties": { "template_path": { "type": "string", "description": "Relative path under templates/, e.g. 'articles/show.html'" }, "blueprint": { "type": "string" }, "kind": { "type": "string", "enum": ["layout", "collection_show", "collection_index", "block_partial", "custom"], "default": "collection_show" }, "content": { "type": "string", "description": "Optional explicit MiniJinja template content; if omitted, auto-generated from blueprint." }, "overwrite": { "type": "boolean", "default": false } } }`
    - **Output Schema:** `{ "template_path": "string", "compiled": "boolean", "referenced_fields": ["string"], "missing_partials": ["string"] }`

#### C. Verification Tools (`mcp:read`)

14. **`validate_project`**
    - **Purpose:** Runs the complete Stoke static & runtime integrity suite: YAML syntax, Blueprint validation of every entry/term/global, MiniJinja compilation of every template, referenced partial existence, asset path existence, and relation integrity.
    - **Input Schema:** `{ "type": "object", "properties": { "scope": { "type": "string", "enum": ["all", "blueprints", "content", "templates", "links"], "default": "all" } } }`
    - **Output Schema:** `{ "valid": "boolean", "error_count": "integer", "warning_count": "integer", "diagnostics": [{ "severity": "error|warning", "category": "string", "file": "string", "field_path": "string|null", "message": "string", "fix_hint": "string" }] }`

15. **`render_route_preview`**
    - **Purpose:** Renders any public URI directly in memory through the exact Data Cascade + Augmenter + MiniJinja pipeline (with optional `include_drafts: true` and `max_html_bytes`), returning HTTP status, resolved template, `<title>`, SEO meta tags, and rendered HTML—without requiring a browser or running HTTP server!
    - **Input Schema:** `{ "type": "object", "required": ["uri"], "properties": { "uri": { "type": "string", "description": "Site path e.g. '/articles/hello-stoke'" }, "site": { "type": "string" }, "include_drafts": { "type": "boolean", "default": true }, "max_html_bytes": { "type": "integer", "default": 16384 } } }`
    - **Output Schema:** `{ "status": "integer", "resolved_template": "string", "entry_id": "string|null", "title": "string|null", "meta_description": "string|null", "render_time_us": "integer", "html": "string", "truncated": "boolean", "warnings": ["string"] }`

16. **`check_broken_links`**
    - **Purpose:** Crawls every rendered public route in memory, parsing `<a href>`, `<img src>`, and internal Markdown/Aesop links to detect 404 internal routes, missing assets, missing alt attributes, and invalid anchor targets.
    - **Input Schema:** `{ "type": "object", "properties": { "include_drafts": { "type": "boolean", "default": false }, "check_images": { "type": "boolean", "default": true } } }`
    - **Output Schema:** `{ "routes_checked": "integer", "links_checked": "integer", "broken_links": [{ "source_uri": "string", "source_file": "string", "target": "string", "reason": "string" }], "missing_alt_images": [{ "source_uri": "string", "src": "string" }] }`

#### D. Taxonomy Tools (`mcp:read` / `mcp:schema` / `mcp:write` / `mcp:publish`)

All six call the same `stoke-core` functions as the Control Panel. Terms have no draft state, so changing them also needs `mcp:publish`.

17. **`query_terms`** *(Scope: `mcp:read`)*
    - **Purpose:** Lists and searches the terms of a taxonomy on one site, with the number of entries using each.
    - **Input Schema:** `{ "type": "object", "required": ["taxonomy"], "properties": { "taxonomy": { "type": "string" }, "site": { "type": "string" }, "search": { "type": "string" }, "usage": { "type": "string", "enum": ["all", "used", "unused"], "default": "all" }, "sort_by": { "type": "string", "enum": ["title", "slug", "entry_count", "updated_at"], "default": "title" }, "sort_dir": { "type": "string", "enum": ["asc", "desc"] }, "limit": { "type": "integer", "default": 25 }, "offset": { "type": "integer", "default": 0 } } }`
    - **Output Schema:** `{ "taxonomy": "string", "taxonomy_etag": "string", "site": "string", "total": "integer", "terms": [{ "id": "string", "slug": "string", "title": "string", "site": "string", "uri": "string", "blueprint": "string|null", "entry_count": "integer", "updated_at": "string", "source_path": "string", "etag": "string" }] }`

18. **`get_term`** *(Scope: `mcp:read`)*
    - **Purpose:** Returns one term with its raw data, public URI, `etag`, and the entries that use it.
    - **Input Schema:** `{ "type": "object", "required": ["taxonomy", "slug"], "properties": { "taxonomy": { "type": "string" }, "slug": { "type": "string" }, "site": { "type": "string" } } }`
    - **Output Schema:** `{ "term": { "...": "query_terms row", "taxonomy": "string", "data": {} }, "backlinks": ["string"], "other_uses": ["string"], "slug_locked": "boolean", "schema_resource": "string|null" }`

19. **`create_taxonomy`** *(Scope: `mcp:schema`)*
    - **Purpose:** Creates or updates `content/taxonomies/{handle}/taxonomy.yaml` and sets which collections use it, adding a `terms` field to their default Blueprints when none accepts the taxonomy. When updating, omitted fields keep their value; an empty `route` clears it.
    - **Input Schema:** `{ "type": "object", "required": ["handle"], "properties": { "handle": { "type": "string", "pattern": "^[a-z0-9_]+$" }, "title": { "type": "string", "description": "Required for a new taxonomy" }, "route": { "type": "string", "description": "e.g. '/tags/{slug}'" }, "collections": { "type": "array", "items": { "type": "string" } }, "expected_etag": { "type": "string" } } }`
    - **Output Schema:** `{ "handle": "string", "title": "string", "route": "string|null", "effective_route": "string", "created": "boolean", "collections": ["string"], "blueprint_fields_added": ["string"], "changed_files": ["string"], "config_path": "string", "etag": "string" }`

20. **`delete_taxonomy`** *(Scope: `mcp:schema` + `mcp:publish`)*
    - **Purpose:** Deletes a taxonomy with its terms and unlinks it from collections. Fails with `BROKEN_REFERENCE`, listing the blockers, while anything uses its terms or a Blueprint field targets it.
    - **Input Schema:** `{ "type": "object", "required": ["handle"], "properties": { "handle": { "type": "string" }, "expected_etag": { "type": "string" } } }`
    - **Output Schema:** `{ "deleted_handle": "string", "deleted_terms": "integer", "changed_files": ["string"] }`

21. **`upsert_term`** *(Scope: `mcp:write` + `mcp:publish`)*
    - **Purpose:** Creates or updates a term after Blueprint validation. When updating, omitted fields keep their value and `null` removes one. `new_slug` is refused while anything uses the term.
    - **Input Schema:** `{ "type": "object", "required": ["taxonomy", "slug"], "properties": { "taxonomy": { "type": "string" }, "slug": { "type": "string" }, "site": { "type": "string" }, "title": { "type": "string", "description": "Required for a new term" }, "data": { "type": "object" }, "new_slug": { "type": "string" }, "expected_etag": { "type": "string" } } }`
    - **Output Schema:** `{ "id": "string", "taxonomy": "string", "site": "string", "slug": "string", "title": "string", "uri": "string", "source_path": "string", "etag": "string", "created": "boolean", "changed": "boolean" }`

22. **`delete_term`** *(Scope: `mcp:write` + `mcp:publish`)*
    - **Purpose:** Deletes a term; blocks with `BROKEN_REFERENCE` while entries use it unless `force: true`. `remove_links: true` with `force` also takes the term out of those entries. A term used by a global, another term or a field default is never deleted.
    - **Input Schema:** `{ "type": "object", "required": ["taxonomy", "slug"], "properties": { "taxonomy": { "type": "string" }, "slug": { "type": "string" }, "site": { "type": "string" }, "force": { "type": "boolean", "default": false }, "remove_links": { "type": "boolean", "default": false } } }`
    - **Output Schema:** `{ "deleted_id": "string", "removed_path": "string", "unlinked_entries": ["string"], "broken_backlinks": ["string"] }`

#### E. Forms & Submissions Tools *(Phase 11 — `mcp:read`, `mcp:schema`, `mcp:publish`, and opt-in `mcp:submissions`)*

Form definitions and blueprints use existing read/schema scopes, while visitor submissions carry PII and are gated behind a dedicated 5th scope (`mcp:submissions`, **off by default** on new PATs and stdio configs). Submission text returned to MCP clients is wrapped in `<untrusted_submission_data>` boundaries to mitigate indirect prompt injection from public form inputs, and uploaded files are exposed strictly as metadata (never raw binary bytes).

- **`list_forms`** *(Scope: `mcp:read`)* — Lists all configured forms, handles, Automagic URLs, status (`open|scheduled|closed|limit_reached`), blueprint keys, and aggregate submission/unread counts (zero PII).
- **`get_form`** *(Scope: `mcp:read`)* — Returns a single form's canonical YAML config, compiled Draft 2020-12 JSON Schema, active Connect summary (with `.env` secret names redacted), and Automagic URL.
- **`upsert_form`** *(Scope: `mcp:schema`)* — Creates or updates `content/forms/{handle}.yaml` and `blueprints/forms/{handle}.yaml` atomically with `expected_etag`, validating form-safe fieldtypes and `send_when` conditions.
- **`delete_form`** *(Scope: `mcp:schema` + `mcp:publish`)* — Deletes a form config and blueprint; blocks with `BROKEN_REFERENCE` if stored submissions exist unless `force: true`.
- **`query_submissions`** *(Scope: `mcp:submissions`)* — Queries paginated submissions by `form`, `status` (`unread|read|replied|archived|spam`), `entry_id`, `search`, and date range with optional `redact_pii: true` masking and attachment metadata.
- **`get_submission`** *(Scope: `mcp:submissions`)* — Retrieves one submission's fields, linked entry/URI metadata, attachment metadata, internal notes, and email/Slack/webhook delivery receipts.
- **`triage_submission`** *(Scope: `mcp:submissions`)* — Updates submission status (`read`, `unread`, `replied`, `archived`, `spam`, or `not_spam` rescue with optional `dispatch_notifications: true`) and appends an internal editorial note.
- **`summarize_form_submissions`** *(Scope: `mcp:submissions`)* — Returns PII-safe aggregate counts by status, day, linked entry, and choice/rating option distribution without returning raw personal fields.

### Complete MCP Resource Catalog

| Resource URI Template | MIME Type | Purpose |
| :--- | :--- | :--- |
| `stoke://site/map` | `application/json` | Live snapshot of site topology, collections, routes, forms, and templates. |
| `stoke://blueprints/{namespace}/{handle}` | `application/yaml` | Raw canonical Blueprint YAML source. |
| `stoke://blueprints/{namespace}/{handle}/schema.json` | `application/schema+json` | Compiled Draft 2020-12 JSON Schema for a Blueprint or Global Block. |
| `stoke://content/{collection}/{slug}` | `text/markdown` | Raw flat-file entry source (YAML frontmatter + Markdown body). |
| `stoke://templates/{path}` | `text/html` | MiniJinja template source under `templates/`. |
| `stoke://validation/report` | `application/json` | Latest cached output of `validate_project`. |
| `stoke://assets/missing-alt` | `application/json` | *(Phase 10)* Raster assets missing alt text with sidecar ETags and backlinks. |
| `stoke://assets/{path}/meta` | `application/yaml` | *(Phase 10)* Sidecar `.meta/*.yaml` metadata for a specific asset. |
| `stoke://forms/{handle}` | `application/yaml` | *(Phase 11)* Raw canonical `content/forms/{handle}.yaml` configuration. |
| `stoke://forms/{handle}/schema.json` | `application/schema+json` | *(Phase 11)* Compiled Draft 2020-12 JSON Schema for a form's public submission payload. |

### Blueprint-to-JSON-Schema Compiler Algorithm

Inspired directly by Craft CMS 5's `InputSchemaFieldInterface` and Astro's strict Zod schemas, `crates/stoke-core/src/schema/json_schema.rs` deterministically compiles any `Blueprint` into Draft 2020-12 JSON Schema:

1. **Expand Imports:** Inline every `import: <fieldset>` (applying optional `prefix`) and detect circular imports at load time.
2. **Map Each `FieldType`:**
   - `text`, `textarea`, `markdown`, `slug`, `code` -> `{ "type": "string" }` + `minLength`, `maxLength`, `pattern` (from `Regex` rule), `format: "email" | "uri"`.
   - `color` -> `{ "type": "string", "pattern": "^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$" }`.
   - `number` -> `{ "type": "integer" | "number", "minimum", "maximum" }`.
   - `toggle` -> `{ "type": "boolean" }`.
   - `date` -> `{ "type": "string", "format": "date" | "date-time" }`.
   - `select` -> `{ "type": "string", "enum": [...] }` (or `{ "type": "array", "items": { "enum": [...] } }` if `multiple: true`).
   - `checkboxes` -> `{ "type": "array", "uniqueItems": true, "items": { "type": "string", "enum": [...] } }`.
   - `asset` -> `{ "type": "string", "description": "Asset path on disk '<disk>' (allowed MIME: ...)" }` (or array with `minItems`/`maxItems`).
   - `entries` / `terms` -> `{ "type": "string" | "array", "description": "Valid entry ULID or slug in collections: [...]" }`.
   - `link` -> `{ "oneOf": [{ "type": "object", "required": ["kind", "url"], ... }, { "type": "object", "required": ["kind", "entry_id"], ... }] }`.
   - `group` -> Nested `{ "type": "object", "properties": { ... }, "required": [...], "additionalProperties": false }`.
   - `replicator` -> `{ "type": "array", "items": { "oneOf": [ ... ] } }` where every allowed block schema in `blocks/` compiles to an object with `"type": { "const": "<block_handle>" }`, `"id": { "type": "string" }`, `"enabled": { "type": "boolean" }`, and its own compiled fields!
   - `aesop` -> `{ "type": "array", "items": { "oneOf": [ ProseNodeSchema, ...InlineBlockSetSchemas ] } }` (also accepting plain Markdown string convenience input in `upsert_entry` which Stoke parses into ProseMirror JSON automatically!).
3. **Inject Descriptions:** Field `display`, `instructions`, and `show_when` condition descriptions propagate into JSON Schema `"title"` and `"description"` so LLMs see editor guidance inline.

### Modular Agent Skills Architecture (`stoke init`)

Running `stoke init` scaffolds a zero-ambiguity AI workspace layout following progressive disclosure (tiny root entrypoints -> targeted skills loaded on demand):

- **`AGENTS.md` (~120 lines):** Authoritative map of directory paths, CLI commands (`stoke validate`, `stoke mcp`, `laravel dev`), MCP tool preference rule ("prefer MCP tools for schema/content mutations and always finish with `validate_project` + `render_route_preview`"), and pointers to the 6 skills.
- **`CLAUDE.md` (~25 lines):** Thin Claude Code entry file importing/referencing `AGENTS.md` and listing critical safety invariants (never edit `storage/stoke.sqlite` manually; never write unvalidated YAML bypassing `stoke validate`).
- **`.mcp.json`:** Ready-to-use `stdio` server entry:
  ```json
  {
    "mcpServers": {
      "stoke": {
        "command": "stoke",
        "args": ["mcp"]
      }
    }
  }
  ```
- **Six Modular Skills in `.agents/skills/`:**

| Skill Path | Trigger Boundary (When Agent Loads It) | Progressive-Disclosure Content |
| :--- | :--- | :--- |
| `.agents/skills/stoke-architecture/SKILL.md` | First orientation in a repo, debugging routing, understanding flat-file vs SQL boundaries, CLI usage | Repo layout, Data Cascade precedence order, `config/stoke.yaml` reference, `ArcSwap` reload semantics, `stoke` CLI commands. |
| `.agents/skills/stoke-blueprints/SKILL.md` | Creating/editing Blueprints, Fieldsets, or global Blocks | Exact YAML syntax for all 18 fieldtypes, `import:` fieldsets, `show_when` expressions, validation rules, Replicator/Aesop set definitions, common mistakes. |
| `.agents/skills/stoke-templating/SKILL.md` | Authoring or fixing MiniJinja templates in `templates/` | Data Cascade variables (`entry`, `site`, `globals`, `nav`, `collection`), all custom filters (`\| markdown`, `\| image`, `\| date_format`, `\| widont`), block rendering pattern, layout inheritance, zero-JS guidelines. |
| `.agents/skills/stoke-content-modeling/SKILL.md` | Designing site IA, creating collections/taxonomies/navs/globals, authoring entries | When to use Collection vs Taxonomy vs Global vs Tree, URI route tokens (`{slug}`, `{year}`, `{parent_uri}`), deterministic frontmatter format, multi-site localization. |
| `.agents/skills/stoke-media-seo/SKILL.md` | Adding images, configuring transform presets, wiring SEO/OG/JSON-LD/sitemaps | Sidecar `.meta/*.yaml` format, focal points, `image(preset="hero")` `<picture>` helper, `seo_head()` contract, `seo` fieldset overrides, RSS/sitemap routes. |
| `.agents/skills/stoke-control-panel/SKILL.md` | Extending the React/Inertia CP, adding custom fieldtypes, Reverb events, or Workflows | Inertia v3 `props!`/`defer`/`live`, `shadcn/ui` 3-layer token compliance, registering custom CP field components, `#[workflow]` patterns. |

### End-to-End "Zero-to-Site" Agent Verification Loop

A fresh AI coding agent tasked with *"Build a 3-section studio marketing site with Home, Case Studies (filterable by Industry taxonomy), and a Blog"* executes deterministically in 8 verifiable steps with zero guesswork:

1. **Discover:** Read `AGENTS.md` -> call `get_site_map()` to inspect existing collections, blueprints, and templates.
2. **Load Modeling & Blueprint Skills:** Read `.agents/skills/stoke-content-modeling/SKILL.md` and `.agents/skills/stoke-blueprints/SKILL.md`.
3. **Define Reusable Blocks & Collections:** Call `create_blueprint` for `blocks/hero`, `blocks/feature_grid`, `blocks/case_study_metrics`, `collections/case_studies/case_study`, and `collections/articles/article`; call `create_collection` for `case_studies` (`/work/{slug}`) and `articles` (`/blog/{year}/{slug}`); call `create_taxonomy` for `industries`, linked to `case_studies`.
4. **Fetch Strict Schemas:** Call `get_blueprint_json_schema` for each blueprint to receive exact JSON Schema Draft 2020-12 definitions.
5. **Author Content & Navigation:** Call `upsert_term` for each industry; call `upsert_entry` for Home, 3 Case Studies, and 3 Blog posts; call `upsert_global` (`site`) and `upsert_navigation` (`main`). Any field mistake triggers a structured `BLUEPRINT_VALIDATION_FAILED` diagnostic that the agent repairs immediately.
6. **Build Templates:** Load `.agents/skills/stoke-templating/SKILL.md` -> call `scaffold_template` for `layouts/base.html`, `pages/home.html`, `case_studies/show.html`, `articles/index.html`, `articles/show.html`, and `blocks/*.html`.
7. **Static & Integrity Verification:** Call `validate_project(scope="all")` -> confirm `valid: true, error_count: 0`.
8. **Render & Link Proof:** Call `render_route_preview` on `/`, `/work/...`, and `/blog/...` to verify 200 OK, SEO tags, and rendered blocks -> call `check_broken_links()` to verify `broken_links: []` and `missing_alt_images: []`.

---

## 5. Control Panel Design System

### UI Stack Evaluation & Rationale

| Candidate Stack | Strengths | Weaknesses / Risks for Stoke | Verdict |
| :--- | :--- | :--- | :--- |
| **React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` (Radix UI) + TipTap** | Official default Inertia v3 frontend ecosystem in Laravel Rust; 100% MIT source-owned components in `resources/js/components/ui/`; unmatched React ecosystem for complex CMS widgets (TipTap React NodeViews, `@dnd-kit` sortable trees, `react-resizable-panels`, `cmdk`, `@tanstack/react-table`); highest coding-agent accuracy across all LLMs. | Requires explicit discipline on token architecture and state boundaries (solved cleanly by our 3-layer CSS token spec + `react-hook-form`). | **CHOSEN PRIMARY STACK** |
| **React + Flux for React** | Shipped in some Laravel Rust starter skeletons; cohesive Laravel aesthetic out of the box. | Commercial licensing constraints on Flux Pro components conflict with redistributing an open-source CMS binary; lacks CMS-specialized primitives (nested Replicator trees, TipTap slash-block NodeViews, split-pane preview chrome). | **Rejected for Core CMS** *(keep compatible styling conventions)* |
| **Vue 3 + Reka UI / PrimeVue** | Statamic's battle-tested CP stack; crisp SFC ergonomics. | Diverges from Laravel Rust's React-first Inertia starter kits; smaller TypeScript/React NodeView and AI-agent codegen ecosystem than React + `shadcn/ui`. | **Rejected** |
| **Svelte 5 + Bits UI** | Tiny bundle size and fast reactivity. | Smallest ecosystem for rich-text block editors (TipTap Svelte wrappers lag behind `@tiptap/react`) and complex nested drag-and-drop trees. | **Rejected** |

### Exact Frontend Package Stack (`package.json`)

| Category | Exact Packages | Role in Stoke CP |
| :--- | :--- | :--- |
| **Core Runtime** | `react@^19`, `react-dom@^19`, `@inertiajs/react@^3`, `typescript@^5.8`, `vite@^6` | Inertia v3 SPA runtime with partial reloads, deferred props, and `.live()` updates |
| **Styling & Tokens** | `tailwindcss@^4`, `@tailwindcss/vite@^4`, `class-variance-authority`, `clsx`, `tailwind-merge` | CSS-first `@theme` three-layer design token system |
| **Primitives & Icons** | `shadcn/ui` (CLI-installed Radix primitives: `@radix-ui/react-dialog`, `popover`, `dropdown-menu`, `tabs`, `select`, `switch`, `tooltip`, `scroll-area`, `collapsible`), `lucide-react` | Accessible WAI-ARIA primitives with full keyboard navigation and source ownership |
| **Rich Text & Aesop** | `@tiptap/react`, `@tiptap/pm`, `@tiptap/starter-kit`, `@tiptap/extension-link`, `@tiptap/extension-image`, `@tiptap/extension-table`, `@tiptap/extension-placeholder`, `@tiptap/extension-code-block-lowlight`, `@tiptap/suggestion`, `lowlight` | Ghost-inspired distraction-free editor + Aesop (Statamic Bard-style) inline structured block sets via React NodeViews |
| **Forms & Validation** | `react-hook-form`, `@hookform/resolvers`, `ajv`, `ajv-formats` | Dynamic Blueprint-to-Form state compiled straight from the server's JSON Schema 2020-12 |
| **Data Grids** | `@tanstack/react-table` | High-density Collection/Taxonomy/Asset/Audit tables with column visibility, sort, filter, and bulk selection |
| **Command Palette** | `cmdk` | Global `Cmd+K` / `Ctrl+K` quick-jump across entries, collections, blueprints, assets, and actions |
| **Drag & Drop** | `@dnd-kit/core`, `@dnd-kit/sortable`, `@dnd-kit/utilities` | Replicator block reordering, hierarchical Navigation & Page Tree nesting, multi-asset sorting |
| **Split Preview & Diff** | `react-resizable-panels`, `idiomorph`, `diff`, `sonner` | Resizable split-screen Live Preview shell with flicker-free DOM morphing, revision/Git field diffs, non-blocking studio toasts |
| **Real-Time** | `laravel-echo`, `pusher-js` | Connects directly to Laravel Rust's built-in Reverb WebSocket server |

### Visual Direction & Three-Layer Design Tokens

**Aesthetic Direction — "Quiet Studio" (Ink and Coral):**
Calm, tactile editorial clarity inspired by Linear's spatial precision, Craft 5's scannable cards/chips, and Ghost's distraction-free prose canvas. Cool near-neutral Graphite greys in light mode (`#FAFAFB`) and near-black Obsidian (`#0D0D0F`) in dark mode keep long editing sessions effortless. **Ink** (`#1B1B1F` light) and **Bone** (`#F5F5F6` dark) anchor primary actions and focus rings, **Coral** (`#FF5A4D` light / `#FF6F62` dark, with Ink `#1B1B1F` on top — never white) marks selected, active, or on states, **Crimson** (`#A8123A` light / `#D02F5C` dark filled Delete, `#FFA3BE` dark text) signals danger clearly apart from coral, and **AI Violet** (`#6D5CE7` / `#9A8DF7`) unmistakably identifies MCP/agent-authored drafts and activity.

#### CSS Three-Layer Token Specification (`resources/css/app.css`)

```css
@import "tailwindcss";

/* ============================================================================
   LAYER 1: PRIMITIVE TOKENS (Raw palette, typography, scale, radii, motion)
   ============================================================================ */
:root {
  /* Graphite Neutrals (cool, near-neutral) */
  --p-graphite-50: #FAFAFB;
  --p-graphite-100: #F2F2F4;
  --p-graphite-200: #E4E4E8;
  --p-graphite-300: #D3D3DA;
  --p-graphite-400: #A1A1AB;
  --p-graphite-500: #6B6B75;
  --p-graphite-600: #56565F;
  --p-graphite-700: #45454D;
  --p-graphite-800: #303036;
  --p-graphite-900: #1B1B1F;
  --p-graphite-950: #0D0D0F;

  /* Dark Obsidian Surfaces */
  --p-obsidian-950: #0D0D0F;
  --p-obsidian-900: #151518;
  --p-obsidian-850: #1D1D21;
  --p-obsidian-800: #26262C;
  --p-obsidian-700: #32323C;

  /* Ink & Bone Accent (Overridable via config/stoke.yaml CSS injection) */
  --p-ink-900: #1B1B1F; /* 17.17:1 contrast with #FFFFFF */
  --p-ink-700: #3A3A42;
  --p-bone-100: #F5F5F6;
  --p-bone-300: #D9D9DE;

  /* Coral signal: selected, active or on. Never buttons, small text, notices or focus. */
  --p-coral-50: #FFF5F2;
  --p-coral-100: #FFEFEB;
  --p-coral-200: #FFB9B0;
  --p-coral-300: #FF8075;
  --p-coral-400: #FF6F62;
  --p-coral-500: #FF5A4D; /* put Ink on it (5.58:1), never white (3.08:1) */
  --p-coral-600: #EE4436; /* icons and thin lines: 3.81:1 on #FFFFFF */

  /* Functional Status & AI Spectrum */
  --p-emerald-600: #047857; /* 5.48:1 contrast on white (synced with resources/css/app.css) */
  --p-emerald-400: #34D399;
  --p-amber-600: #B45309;
  --p-amber-400: #FBBF24;
  --p-indigo-600: #4F46E5;
  --p-indigo-400: #818CF8;
  --p-violet-600: #6D5CE7; /* AI / MCP Agent Indicator */
  --p-violet-400: #9A8DF7;
  --p-crimson-50: #FBE9EF;
  --p-crimson-200: #F0C2D0;
  --p-crimson-600: #A8123A; /* kept clear of coral; 7.47:1 on #FFFFFF */
  --p-crimson-500: #D02F5C; /* filled Delete on dark: 4.95:1 with #FFFFFF */
  --p-crimson-400: #FFA3BE;

  /* Typography Families */
  --p-font-sans: "Inter Variable", "Inter", "Geist", -apple-system, BlinkMacSystemFont, sans-serif;
  --p-font-serif: "Newsreader", "Source Serif 4", Georgia, serif;
  --p-font-mono: "JetBrains Mono Variable", "JetBrains Mono", "Geist Mono", ui-monospace, monospace;

  /* Radii & Motion */
  --p-radius-sm: 0.375rem;   /* 6px - chips, inputs */
  --p-radius-md: 0.5rem;     /* 8px - buttons, cards, popovers */
  --p-radius-lg: 0.75rem;    /* 12px - modals, slideouts */
  --p-motion-fast: 120ms cubic-bezier(0.2, 0, 0, 1);
  --p-motion-base: 200ms cubic-bezier(0.16, 1, 0.3, 1);
}

/* ============================================================================
   LAYER 2: SEMANTIC TOKENS (Light Mode Default)
   ============================================================================ */
:root {
  --bg-canvas: var(--p-graphite-50);
  --bg-surface: #FFFFFF;
  --bg-subtle: var(--p-graphite-100);
  --bg-elevated: #FFFFFF;
  --bg-interactive-hover: var(--p-graphite-100);
  --bg-row-selected: var(--p-coral-50);

  --fg-primary: var(--p-graphite-900);
  --fg-secondary: var(--p-graphite-600);
  --fg-muted: var(--p-graphite-500);
  --fg-on-accent: #FFFFFF;

  --border-subtle: var(--p-graphite-200);
  --border-strong: var(--p-graphite-300);
  --border-focus: var(--p-ink-900);
  --border-accent-soft: var(--p-coral-200);

  --accent-primary: var(--p-ink-900);
  --accent-primary-hover: var(--p-ink-700);
  --accent-soft: var(--p-coral-100);

  --signal: var(--p-coral-500);
  --signal-strong: var(--p-coral-600);
  --fg-on-signal: var(--p-ink-900);

  --logo-body: var(--p-ink-900);
  --logo-ember: var(--p-coral-500);

  --status-published: var(--p-emerald-600);
  --status-draft: var(--p-amber-600);
  --status-scheduled: var(--p-indigo-600);
  --status-review: var(--p-amber-600); /* Amber + eye icon; Violet reserved strictly for AI/MCP */
  --status-danger: var(--p-crimson-600);
  --status-danger-fill: var(--p-crimson-600);
  --fg-on-danger: #FFFFFF;
  --status-ai: var(--p-violet-600);

  --elevation-sm: 0 1px 2px 0 rgb(27 27 31 / 0.05);
  --elevation-md: 0 6px 20px -4px rgb(27 27 31 / 0.08), 0 2px 6px -2px rgb(27 27 31 / 0.04);
  --elevation-slideout: -8px 0 32px -4px rgb(27 27 31 / 0.14);
}

/* ============================================================================
   LAYER 2: SEMANTIC TOKENS (Dark Mode)
   ============================================================================ */
.dark {
  --bg-canvas: var(--p-obsidian-950);
  --bg-surface: var(--p-obsidian-900);
  --bg-subtle: var(--p-obsidian-850);
  --bg-elevated: var(--p-obsidian-800);
  --bg-interactive-hover: var(--p-obsidian-850);
  --bg-row-selected: rgb(255 111 98 / 0.08);

  --fg-primary: #F5F5F6;
  --fg-secondary: #B2B2BA;
  --fg-muted: #85858F;
  --fg-on-accent: #0D0D0F;

  --border-subtle: #2A2A30;
  --border-strong: #3B3B44;
  --border-focus: var(--p-bone-100);
  --border-accent-soft: rgb(255 111 98 / 0.35);

  --accent-primary: var(--p-bone-100);
  --accent-primary-hover: var(--p-bone-300);
  --accent-soft: rgb(255 111 98 / 0.13);

  --signal: var(--p-coral-400);
  --signal-strong: var(--p-coral-300);

  --logo-body: var(--p-bone-100);
  --logo-ember: var(--p-coral-400);

  --status-published: var(--p-emerald-400);
  --status-draft: var(--p-amber-400);
  --status-scheduled: var(--p-indigo-400);
  --status-review: var(--p-amber-400); /* Amber + eye icon; Violet reserved strictly for AI/MCP */
  --status-danger: var(--p-crimson-400);
  --status-danger-fill: var(--p-crimson-500);
  --status-ai: var(--p-violet-400);

  --elevation-sm: 0 1px 2px 0 rgb(0 0 0 / 0.35);
  --elevation-md: 0 8px 24px -4px rgb(0 0 0 / 0.55);
  --elevation-slideout: -12px 0 40px -4px rgb(0 0 0 / 0.65);
}

/* ============================================================================
   LAYER 3: COMPONENT TOKENS & TAILWIND v4 @theme MAPPING
   ============================================================================ */
:root {
  --sidebar-width: 15.5rem;      /* 248px studio rail */
  --inspector-width: 21rem;      /* 336px collapsible meta drawer */
  --topbar-height: 3.25rem;      /* 52px sticky command bar */
  --editor-prose-max: 68ch;      /* Ghost-inspired optimal reading measure */
  --row-height-compact: 2.25rem; /* 36px data-table density */
  --input-height: 2.25rem;       /* 36px form controls */
}

@theme inline {
  --color-canvas: var(--bg-canvas);
  --color-surface: var(--bg-surface);
  --color-subtle: var(--bg-subtle);
  --color-elevated: var(--bg-elevated);
  --color-row-selected: var(--bg-row-selected);
  --color-ink: var(--fg-primary);
  --color-ink-secondary: var(--fg-secondary);
  --color-ink-muted: var(--fg-muted);
  --color-border: var(--border-subtle);
  --color-border-strong: var(--border-strong);
  --color-border-focus: var(--border-focus);
  --color-border-accent-soft: var(--border-accent-soft);
  --color-accent: var(--accent-primary);
  --color-accent-hover: var(--accent-primary-hover);
  --color-accent-soft: var(--accent-soft);
  --color-signal: var(--signal);
  --color-signal-strong: var(--signal-strong);
  --color-on-signal: var(--fg-on-signal);
  --color-published: var(--status-published);
  --color-draft: var(--status-draft);
  --color-scheduled: var(--status-scheduled);
  --color-review: var(--status-review);
  --color-danger: var(--status-danger);
  --color-danger-fill: var(--status-danger-fill);
  --color-on-danger: var(--fg-on-danger);
  --color-ai: var(--status-ai);

  --font-sans: var(--p-font-sans);
  --font-serif: var(--p-font-serif);
  --font-mono: var(--p-font-mono);

  --radius-sm: var(--p-radius-sm);
  --radius-md: var(--p-radius-md);
  --radius-lg: var(--p-radius-lg);
}

@media (prefers-reduced-motion: reduce) {
  :root {
    --p-motion-fast: 0ms;
    --p-motion-base: 0ms;
  }
}
```

#### Typography, Spacing & Density Rules

| Role | Font Family | Size / Line-Height | Tracking / Features | Usage |
| :--- | :--- | :--- | :--- | :--- |
| **Entry Display Title** | `--font-sans` (or `--font-serif` in Prose Mode) | `1.875rem` / `1.2` (`700`) | `-0.025em` | Seamless borderless headline input at top of Entry Editor (Ghost style) |
| **Page / Section Heading** | `--font-sans` | `1.25rem` / `1.3` (`600`) | `-0.015em` | Collection Index headers, Blueprint titles |
| **Field Label** | `--font-sans` | `0.8125rem` / `1.4` (`500`) | `0` | Form labels above inputs (paired with optional monospace handle badge on hover) |
| **UI Body / Table Cell** | `--font-sans` | `0.875rem` / `1.5` (`400`) | `tabular-nums` on counts/dates | Table rows, dropdown items, instructions |
| **Micro / Metadata** | `--font-sans` | `0.75rem` / `1.4` (`500`) | `+0.02em` | Status pills, sidebar group labels, helper hints |
| **Code / Handles / Slugs** | `--font-mono` | `0.8125rem` / `1.5` (`400`) | `tabular-nums` | Blueprint handles, URL slugs, route patterns, YAML diffs, MCP JSON payloads |

### Core CMS Component Inventory

1. **Studio Shell (`StudioLayout`):** Collapsible 248px left navigation rail (Collections, Taxonomies, Navigations, Globals, Assets, Blueprints, Git, AI/MCP Inbox, Settings), 52px sticky top bar (Breadcrumbs, Site Switcher, `Cmd+K` trigger, Status Pill, Primary Save/Publish split-button), and collapsible 336px right Meta Inspector drawer (Slug, Status, Publish Date, Author, Locale Lineage, Revisions).
2. **Split-Pane Live Preview Shell (`SplitPreviewLayout`):** Powered by `react-resizable-panels`. Left pane hosts the Entry Editor; right pane hosts the live MiniJinja iframe with Viewport switcher (Desktop 100% / Tablet 768px / Mobile 390px), open-in-new-tab, scroll-position preservation, and real-time latency pill.
3. **Slideout Contextual Drawer (`SlideoutDrawer`):** Craft 5-inspired right-edge stacked sheet (`max-w-2xl`, `--shadow-slideout`) allowing editors to edit a related entry, inspect an asset's focal point/metadata, or configure a deeply nested Replicator block without navigating away from the parent entry.
4. **Element Cards & Colored Chips (`ElementCard`, `ElementChip`):** Used across relation pickers (`entries`, `terms`, `asset`), Replicator collapsed summaries, and Revision references—displaying colored blueprint icon badge, status dot, thumbnail (if image), title, monospace slug, and hover action menu (Edit in Slideout / Open / Remove).
5. **Ghost-Caliber TipTap / Aesop Block Editor (`AesopEditor`):** Clean 68ch centered canvas with floating bubble selection toolbar, `/` slash-command menu (Headings, Callout, Code, Table, Image, + any Blueprint-configured inline Block Sets), drag-and-drop media upload with inline progress, and collapsible React NodeView cards for inline structured sets.
6. **Replicator Block Builder (`ReplicatorField`):** Sortable `@dnd-kit` stack of typed blocks with add-between insertion bars (`+ Add Block` popover with icon + preview description), collapse/expand all, duplicate, enable/disable toggle, and drag handles.
7. **Media Picker Grid & Focal Point Editor (`MediaPickerModal`, `FocalPointPicker`):** Fast virtualized asset grid/list with folder tree, MIME filter, drag-drop upload zone, sidecar alt/caption editing, and click-to-place crosshair focal point picker with live 16:9 / 1:1 / 4:5 crop previews.
8. **AI / MCP Activity & Approval Inbox (`AiInboxPage`):** Live-updating (`.live()` via Reverb) timeline of MCP tool calls (`stdio` and Streamable HTTP), Personal Access Token scope manager, field-level visual diff of AI-authored drafts, and one-click **Approve & Publish / Request Changes / Discard** actions.

### Fieldtype-to-UI Component Mapping (1:1 Blueprint Contract)

| Blueprint `type` | Rust `FieldValue` | React Component (`resources/js/components/fields/`) | Key UX & Accessibility Behavior |
| :--- | :--- | :--- | :--- |
| `text` | `String` | `TextField.tsx` | Single-line input, optional prepend/append prefix, live char counter against `max_length` |
| `textarea` | `String` | `TextareaField.tsx` | Auto-growing multiline input with char counter |
| `markdown` | `String` | `MarkdownField.tsx` | Split write/preview toggle, toolbar shortcuts (`Cmd+B`, `Cmd+K`), drag-drop image insertion |
| `aesop` | `Aesop(Vec<AesopNode>)` | `AesopField.tsx` | Full TipTap editor, `/` slash menu, floating toolbar, inline Block Set NodeViews |
| `replicator` | `Replicator(Vec<ReplicatorBlock>)` | `ReplicatorField.tsx` | `@dnd-kit` sortable block stack, between-block insertion bar, duplicate/toggle/collapse |
| `slug` | `String` | `SlugField.tsx` | Monospace input auto-synced from `from: title` until manually locked, live URI preview |
| `number` | `Integer` / `Float` | `NumberField.tsx` | Step/min/max validation, optional prefix/suffix (`$`, `%`, `px`), `tabular-nums` |
| `toggle` | `Bool` | `ToggleField.tsx` | Radix Switch with inline label + secondary description |
| `select` | `String` / `List` | `SelectField.tsx` | Searchable combobox (`cmdk` + Popover) supporting single or multi-tag chips |
| `checkboxes` | `List` | `CheckboxesField.tsx` | Accessible checkbox group (`inline: true/false` layout option) |
| `date` | `Date` / `DateTime` | `DateField.tsx` | Calendar popover + optional time input + timezone indicator |
| `asset` | `String` / `List` | `AssetField.tsx` | Visual thumbnail cards, drag-drop direct upload, `MediaPickerModal`, inline Focal Point trigger |
| `entries` | `String` / `List` | `EntriesRelationField.tsx` | Searchable command picker + sortable `ElementChip`/`ElementCard` items + Slideout quick-edit/create |
| `terms` | `String` / `List` | `TermsRelationField.tsx` | Tag pill combobox with optional inline "Create new term" action |
| `link` | `Map` | `LinkField.tsx` | Segmented toggle (`Entry` vs `Custom URL` vs `Email`), target `_blank` switch, custom label |
| `code` | `String` | `CodeField.tsx` | Monospace editor with language selector, tab indent handling, line numbers |
| `color` | `String` | `ColorField.tsx` | Swatch popover (presets from `config/stoke.yaml`) + validated hex input + contrast badge |
| `group` | `Map` | `GroupField.tsx` | Bordered fieldset card rendering nested child fields in a 12-column responsive CSS Grid |
| `import: <fieldset>` | *(Flattened into parent)* | `FieldRenderer.tsx` | Transparently resolved server-side into field definitions; preserves `show_when` conditional logic |


---

## 6. Master Implementation Roadmap & Task Tracker

Every task below is scoped for a single focused coding-agent or engineer session. Execute tasks in dependency order and mark each checkbox `[x]` alongside the Progress Dashboard at the top of this file only after its **Verification** command passes.

---

### Phase 0: Project Setup, Workspace Architecture & Laravel Rust Beta Validation (8 Tasks: 2 Research + 6 Build)

- [x] **T0.1 — Bootstrap Laravel Rust Application & Cargo Workspace Structure**
  - **Depends on:** None
  - **Files:** `Cargo.toml`, `src/main.rs`, `src/app.rs`, `src/state.rs`, `crates/stoke-core/Cargo.toml`, `crates/stoke-core/src/lib.rs`, `crates/stoke-templates/Cargo.toml`, `crates/stoke-media/Cargo.toml`, `crates/stoke-mcp/Cargo.toml`, `crates/stoke-git/Cargo.toml`, `.env.example`, `.gitignore`
  - **Steps:**
    1. Initialize the root Laravel Rust package (`laravel-rust` crate with features `["inertia", "minijinja", "database-sqlite", "database-postgres", "reverb", "workflows", "s3"]`) alongside `tokio`, `axum`, `serde`, `serde_json`, `indexmap`, `arc-swap`, `chrono`, `ulid`, `blake3`, `thiserror`, and `tracing`.
    2. Configure the Cargo `[workspace]` with members `["crates/stoke-core", "crates/stoke-templates", "crates/stoke-media", "crates/stoke-mcp", "crates/stoke-git"]` while keeping the root crate runnable via `cargo run` and `laravel dev`.
    3. Scaffold `src/app.rs` using `Application::configure().with_routing(...).with_middleware(...).run()` and health route `/up`.
    4. Scaffold `src/state.rs` with `AppState` injected via Axum/Laravel shared state.
  - **Verification:** `cargo check --workspace` succeeds with zero errors, and `cargo test --workspace` compiles and passes smoke tests.

- [x] **R0.1 — [Research] Inspect Installed `laravel-rust` Crate Source, Docs & Built-In `.agents/skills/`**
  - **Depends on:** T0.1
  - **Files:** `docs/research/R0.1_laravel_rust_api_audit.md`
  - **Steps:**
    1. Inspect the resolved local `laravel-rust` crate documentation (`cargo doc --no-deps --package laravel`), crate source under Cargo registry, and any `.agents/skills/` bundled by the Laravel Rust starter kit.
    2. Record exact verified Rust types, trait bounds, and macro signatures for: `Router::fallback` & wildcard catch-all path capture; `laravel::view` MiniJinja internals (confirming whether custom filter hooks exist or CMS-owned `minijinja::Environment` is required); `laravel::inertia` v3 (`props!`, `defer`, `.live()`, validation error bag shape, partial reloads); `laravel::broadcast` + Reverb (`reverb:start`, `channels.rs`); `laravel::workflow::Run` (`step`, `sleep`, cancel/signal behavior); `laravel::storage` (`local`, `public`, `s3`); `laravel::search`; `laravel::auth` (`Authenticated<User>`, guards/permissions); and `#[laravel::console::command]`.
    3. Explicitly list every beta gap, undocumented quirk, or breaking-change risk that must be insulated behind `src/compat/` adapters in `T0.2`.
  - **Verification:** `docs/research/R0.1_laravel_rust_api_audit.md` exists with exact verified `laravel-rust` version, code signatures tested against `cargo doc`, and zero unverified assumptions.

- [x] **R0.2 — [Research] Audit YAML 1.2 Safety (`serde-saphyr` vs `serde_yaml_ng`) & Workspace Dependency Matrix**
  - **Depends on:** T0.1
  - **Files:** `docs/research/R0.2_yaml_and_dependency_matrix.md`
  - **Steps:**
    1. Evaluate `serde-saphyr` (pure-Rust YAML 1.2 with built-in anchor-bomb budgets and duplicate-key protection) against `serde_yaml_ng` (`unsafe-libyaml`, YAML 1.1) for: (a) deterministic serialization with `IndexMap` key order, (b) unquoted YAML 1.1 boolean traps (`yes`/`no`/`on`/`off`), (c) unquoted ISO date handling, and (d) multiline Markdown frontmatter round-tripping. Choose the winning crate (or split parse-via-`serde-saphyr` / emit-via-deterministic serializer) with documented rationale.
    2. Audit compatible crate versions sharing Axum/Tokio/Serde/MiniJinja versions with the installed `laravel-rust` crate (`rmcp`, `notify-debouncer-full`, `pulldown-cmark`, `ammonia`, `fast_image_resize`, `ravif`, `image-webp`/`zenwebp`, `gix`) so Cargo does not pull duplicate incompatible `axum` or `minijinja` major versions.
    3. Lock compatible Node/Frontend package versions (`react@19`, `@inertiajs/react@3`, `tailwindcss@4`, `@tiptap/react@3`, `shadcn/ui` Radix primitives, `@dnd-kit`, `@tanstack/react-table`, `idiomorph`).
  - **Verification:** `docs/research/R0.2_yaml_and_dependency_matrix.md` exists and `cargo tree -d` confirms zero conflicting `axum`, `tokio`, or `minijinja` duplicate major versions.

- [x] **T0.2 — Verify Laravel Rust Beta APIs & Build Compatibility Adapters**
  - **Depends on:** R0.1
  - **Files:** `src/compat/mod.rs`, `src/compat/inertia.rs`, `src/compat/workflow.rs`, `src/compat/storage.rs`, `docs/LARAVEL_RUST_COMPAT.md`, `tests/integration/framework_smoke.rs`
  - **Steps:**
    1. Write compile-verified integration smoke tests exercising every `laravel-rust` API audited in `R0.1`: `Router::fallback`, `RouteGroup::prefix/middleware`, `inertia.render` + `props!` + `inertia::defer` + `.live()`, `#[laravel::input]`, `Authenticated<User>`, `#[laravel::console::command]`, `laravel::storage::public()`, `#[event(broadcast(...))]`, and `#[workflow]` (`run.step` / `run.sleep`).
    2. Wrap every beta-volatile API identified in `R0.1` (notably workflow external approval signals/cancellation, storage disk handles, and Inertia validation error flashing) behind thin internal adapter traits in `src/compat/`.
    3. Summarize final locked adapter contracts in `docs/LARAVEL_RUST_COMPAT.md`.
  - **Verification:** `cargo test --test framework_smoke` passes 100% against the installed `laravel-rust` beta crate.

- [x] **T0.3 — Implement Brand & CMS Configuration Loader (`config/stoke.yaml`)**
  - **Depends on:** R0.2
  - **Files:** `crates/stoke-core/src/config.rs`, `config/stoke.yaml`
  - **Steps:**
    1. Define `StokeConfig` covering `brand` (`name`, `logo_svg`, `accent_hex`, `cp_prefix`), `sites` (multi-site handles, locales, URL prefixes, default fallback), `storage` (disks, asset root, cache dirs), `media` (named transform presets, max dimensions, allowed MIME types), `git` (`enabled`, `auto_commit`, `branch`, `commit_template`), `cache` (static HTML TTL/enabled), and `mcp` (`enabled`, `http_path`, `allowed_origins`, `draft_only_policy`, `rate_limit_rpm`).
    2. Support `${ENV_VAR}` and `STOKE_*` environment overrides (including `STOKE_BRAND_NAME` so the working name "Stoke" is trivially replaceable).
    3. Provide sensible zero-config defaults when `config/stoke.yaml` omits optional blocks.
  - **Verification:** `cargo test -p stoke-core config::tests` verifies YAML parsing, env overrides, and invalid config error reporting.

- [x] **T0.4 — Initialize Hybrid Operational Database (SQLite/Postgres Migrations & Auth Models)**
  - **Depends on:** T0.2, T0.3
  - **Files:** `database/migrations/0001_create_users_and_roles.sql`, `database/migrations/0002_create_mcp_tokens_and_audit.sql`, `database/migrations/0003_create_editorial_reviews_and_revisions.sql`, `database/migrations/0004_create_content_fts5.sql`, `src/models/user.rs`, `src/models/role.rs`, `src/models/mcp_token.rs`, `src/models/editorial_review.rs`, `src/models/revision.rs`, `src/models/audit_log.rs`
  - **Steps:**
    1. Author SQL migrations compatible with SQLite (default at `storage/stoke.sqlite`) and PostgreSQL (using portable types + FTS5 guard for SQLite / `tsvector` migration path for Postgres).
    2. Create tables: `users`, `roles`, `user_roles`, `mcp_tokens` (SHA-256 hashed tokens + JSON scopes + rate limits), `audit_logs` (actor type human/mcp, tool/action, diff summary), `editorial_reviews` (entry_id, workflow_run_id, status, reviewer_id, notes), `revisions` (entry_id, content_hash, yaml_snapshot, author_id), and `content_fts` (virtual FTS5 table indexing `entry_id`, `collection`, `site`, `title`, `slug`, `body_text`).
    3. Implement Laravel Rust `#[model]` + `#[derive(Authenticatable)]` structs and RBAC permission helper methods (`can("entries.publish", Some("articles"))`).
  - **Verification:** `cargo test --test migrations_test` runs all migrations cleanly against an in-memory SQLite DB and verifies CRUD + RBAC queries.

- [x] **T0.5 — Implement SafePath Sandbox, Atomic File Writer & Deterministic YAML Frontmatter Codec**
  - **Depends on:** R0.2
  - **Files:** `crates/stoke-core/src/fs/safe_path.rs`, `crates/stoke-core/src/fs/atomic_write.rs`, `crates/stoke-core/src/codec/frontmatter.rs`, `crates/stoke-core/src/fs/mod.rs`, `crates/stoke-core/src/codec/mod.rs`
  - **Steps:**
    1. Implement `SafePath::resolve(root, untrusted_rel_path)` rejecting `..`, null bytes, absolute paths, Windows drive prefixes, and symlink escapes outside `root`.
    2. Implement `atomic_write_string(path, contents)` writing to a sibling `.tmp.<ulid>` file, calling `sync_all()`, and atomically renaming into place; return the BLAKE3 `content_hash`.
    3. Implement `parse_frontmatter` and `serialize_frontmatter(map, body, blueprint_field_order)` using the YAML 1.2 crate selected in `R0.2` with strict anchor/depth DoS budgets, duplicate-key rejection, deterministic key ordering (system keys `id`, `blueprint`, `title`, `slug`, `status`, `published_at` first, then Blueprint order, then unknown keys alphabetically), and normalized LF newlines.
  - **Verification:** `cargo test -p stoke-core fs:: codec::` passes traversal rejection tests, YAML anchor-bomb rejection tests, atomic write crash-safety tests, and round-trip zero-diff idempotency tests.

- [x] **T0.6 — Set Up Frontend Toolchain (Vite + React 19 + TypeScript + Tailwind CSS v4 + Inertia v3)**
  - **Depends on:** R0.2, T0.2
  - **Files:** `package.json`, `tsconfig.json`, `vite.config.ts`, `resources/views/app.html`, `resources/css/app.css`, `resources/js/app.tsx`, `resources/js/pages/Dashboard.tsx`, `src/routes/web.rs`
  - **Steps:**
    1. Initialize `package.json` with the locked versions from `R0.2` (React 19, TypeScript 5.8, Vite 6, `@tailwindcss/vite`, `tailwindcss` v4, `@inertiajs/react` v3, `lucide-react`, `clsx`, `tailwind-merge`, `class-variance-authority`, and `sonner`).
    2. Create `resources/views/app.html` rendered via `laravel::view` including `vite()`, `vite_react_refresh()`, `csp_nonce()`, and `@inertia` mount root (used exclusively for `/cp/*`).
    3. Configure `resources/js/app.tsx` with Inertia v3 `createInertiaApp`, lazy page resolution from `resources/js/pages/**/*.tsx`, and theme class persistence (`light`/`dark`/`system`).
    4. Mount a smoke `/cp` route returning `inertia.render("Dashboard", props! { brand => ... })`.
  - **Verification:** `npm run build` succeeds with zero TypeScript (`npx tsc --noEmit`) or Vite errors, and `GET /cp` returns valid Inertia HTML + JSON on `X-Inertia: true`.

---

### Phase 1: Core Flat-File Content Engine, Blueprints, Validator & Query Builder (11 Tasks: 1 Research + 10 Build)

- [x] **R1.1 — [Research] Spec Statamic, Craft 5 & Astro Schema Edge Cases (Blueprints, JSON Schema & Augmentation)**
  - **Depends on:** R0.2
  - **Files:** `docs/research/R1.1_schema_and_augmentation_spec.md`
  - **Steps:**
    1. Document exact Statamic Blueprint edge cases to replicate cleanly: `import:` fieldset prefixing rules, nested `show_when`/`hide_when` conditional evaluation when referencing sibling vs root fields, and multi-site `origin_id` non-localizable field inheritance precedence.
    2. Audit Craft CMS 5 `InputSchemaFieldInterface` JSON Schema conventions for nullable optional fields, single-vs-array relation fields, asset path hints, and discriminated `oneOf` Replicator/Aesop unions so MCP clients (Claude, GPT, Gemini) emit valid payloads on the first attempt.
    3. Document Astro Content Layer diagnostic ergonomics (`file`, `field_path`, `expected`, `actual`, `fix_hint`) and specify exact `FieldValue` disambiguation rules (avoiding `#[serde(untagged)]` collisions between ISO dates, numeric strings, and `Aesop`/`Replicator` arrays) plus SQLite FTS5 `unicode61`/`porter` vs PostgreSQL `tsvector` tokenization parity.
  - **Verification:** `docs/research/R1.1_schema_and_augmentation_spec.md` includes concrete YAML/JSON Schema edge-case fixtures ready to be codified as unit tests in `T1.1`–`T1.10`.

- [x] **T1.1 — Define Core `FieldValue`, `AesopNode`, `ReplicatorBlock` & `ElementRef` Types**
  - **Depends on:** T0.5, R1.1
  - **Files:** `crates/stoke-core/src/schema/field_value.rs`, `crates/stoke-core/src/schema/element.rs`, `crates/stoke-core/src/schema/mod.rs`
  - **Steps:**
    1. Implement the recursive `FieldValue` enum (`Null`, `Bool`, `Integer`, `Float`, `Date`, `DateTime`, `String`, `Aesop(Vec<AesopNode>)`, `Replicator(Vec<ReplicatorBlock>)`, `List(Vec<FieldValue>)`, `Map(IndexMap<String, FieldValue>)`).
    2. Implement Blueprint-aware deserialization helpers per `R1.1` so dates, integers, floats, numeric strings, Aesop prose/set nodes, and Replicator blocks round-trip cleanly without ambiguous `#[serde(untagged)]` mismatches.
    3. Implement `ElementKind`, `ElementRef`, `EntryStatus`, and `FieldValue::as_plain_text()` (for FTS5 indexing and reading-time calculations).
  - **Verification:** `cargo test -p stoke-core schema::field_value` passes unit tests covering nested Replicator blocks, Aesop inline sets, dates, numeric strings, and plain-text extraction.

- [x] **T1.2 — Implement YAML Blueprint, Section, Fieldset & Global Block Schema Parser**
  - **Depends on:** T1.1, R1.1
  - **Files:** `crates/stoke-core/src/schema/blueprint.rs`, `crates/stoke-core/src/schema/fieldset.rs`, `crates/stoke-core/src/schema/condition.rs`
  - **Steps:**
    1. Implement `Blueprint`, `BlueprintSection`, `SectionPlacement`, `BlueprintFieldEntry` (`Import` / `Inline`), `FieldDefinition`, all 18 `FieldType` variants, `ValidationRule`, and `ConditionExpr` (`Equals`, `NotEquals`, `Truthy`, `In`, `All`, `Any`).
    2. Implement `BlueprintRegistry::load_from_disk(root)` scanning `blueprints/**/*.yaml`, `fieldsets/*.yaml`, and `blocks/*.yaml`.
    3. Implement `Blueprint::resolve_fields(&self, fieldsets, blocks)` expanding `import:` references (with optional `prefix`), detecting circular fieldset/block imports, and preserving field order.
    4. Implement `ConditionExpr::evaluate(&self, data: &IndexMap<String, FieldValue>) -> bool`.
  - **Verification:** `cargo test -p stoke-core schema::blueprint` verifies parsing of all 18 fieldtypes, recursive fieldset imports, circular import detection, and `show_when` evaluation.

- [x] **T1.3 — Build Blueprint Runtime Validator with Structured Field-Path Diagnostics**
  - **Depends on:** T1.2
  - **Files:** `crates/stoke-core/src/validation/validator.rs`, `crates/stoke-core/src/validation/diagnostic.rs`, `crates/stoke-core/src/validation/mod.rs`
  - **Steps:**
    1. Define `ValidationDiagnostic { severity, category, file, field_path, rule, expected, actual, message, fix_hint }`.
    2. Implement `validate_data(blueprint, data, context)` checking required fields (respecting `show_when`—hidden conditional fields skip `required`), type compatibility for all 18 fieldtypes, string/numeric/item bounds, regex/email/URL rules, enum membership, nested `group`, `replicator` block schemas, and `aesop` inline set schemas.
    3. Add cross-graph referential validation: verifying `entries` relation IDs exist in allowed collections, `terms` exist in allowed taxonomies, `asset` paths exist on the configured disk with allowed MIME types, and `UniqueInCollection` holds across siblings.
  - **Verification:** `cargo test -p stoke-core validation::` passes comprehensive tests for valid payloads, nested `blocks[1].cta_url` path diagnostics, conditional required bypasses, and broken relation detection.

- [x] **T1.4 — Build Blueprint-to-JSON-Schema (Draft 2020-12) Compiler**
  - **Depends on:** T1.2, R1.1
  - **Files:** `crates/stoke-core/src/schema/json_schema.rs`
  - **Steps:**
    1. Implement `compile_blueprint_to_json_schema(blueprint, fieldsets, blocks, graph_hints) -> serde_json::Value` emitting strict Draft 2020-12 JSON Schema aligned with the Craft 5 `InputSchemaFieldInterface` conventions documented in `R1.1`.
    2. Map every `FieldType` and `ValidationRule` to exact JSON Schema constraints (`minLength`, `maxLength`, `minimum`, `maximum`, `pattern`, `format`, `enum`, `minItems`, `maxItems`, `additionalProperties: false`).
    3. Compile `replicator` and `aesop` set fields into discriminated `oneOf` unions keyed by `"type": { "const": "<block_handle>" }`.
    4. Implement `generate_example_frontmatter_yaml(blueprint)` to include alongside MCP schema responses.
  - **Verification:** `cargo test -p stoke-core schema::json_schema` validates generated JSON Schemas using the `jsonschema` Rust crate against both valid and invalid sample entry payloads.

- [x] **T1.5 — Implement Pluggable `ContentLoader` Trait & Filesystem Markdown/YAML Loader**
  - **Depends on:** T0.5, T1.1
  - **Files:** `crates/stoke-core/src/loader/mod.rs`, `crates/stoke-core/src/loader/filesystem.rs`
  - **Steps:**
    1. Define an async `ContentLoader` trait (`fn load_collection(&self, config: &CollectionConfig) -> Result<Vec<Entry>>`, `fn load_single_file(&self, path: &Path) -> Result<Entry>`) modeled after Astro's Content Layer abstraction.
    2. Implement `FilesystemLoader` parsing `.md` (YAML frontmatter + Markdown body) and `.yaml` entries, supporting dated filename convention (`YYYY-MM-DD.slug.md`) as well as plain `slug.md`, deriving `slug`, `published_at`, `content_hash`, and `source_path`.
    3. Support multi-site directory sub-folders (`content/collections/{handle}/{site}/...`) when `sites.len() > 1`, falling back cleanly to single-site root folder.
  - **Verification:** `cargo test -p stoke-core loader::filesystem` parses dated, undated, pure-YAML, and localized fixtures with deterministic `Entry` structs.

- [x] **T1.6 — Implement Collections, Taxonomies, Globals & Navigation Tree Models**
  - **Depends on:** T1.5
  - **Files:** `crates/stoke-core/src/models/collection.rs`, `crates/stoke-core/src/models/taxonomy.rs`, `crates/stoke-core/src/models/global.rs`, `crates/stoke-core/src/models/navigation.rs`, `crates/stoke-core/src/models/tree.rs`, `crates/stoke-core/src/models/mod.rs`
  - **Steps:**
    1. Implement `CollectionConfig` (`collection.yaml`: `title`, `route`, `template`, `layout`, `dated`, `structured`, `sort_field`, `sort_dir`, `default_blueprint`, `taxonomies`, `sites`, `revisions`).
    2. Implement `TaxonomyConfig` (`taxonomy.yaml`) and `Term` (`content/taxonomies/{handle}/{slug}.yaml`).
    3. Implement `GlobalSet` (`content/globals/{handle}.yaml`) and `NavTree` / `NavNode` (`content/trees/navigations/{handle}.yaml`).
    4. Implement `CollectionTree` (`content/trees/collections/{handle}.yaml`) computing `parent_id`, `depth`, `order`, and nested `{parent_uri}` paths for structured page collections.
  - **Verification:** `cargo test -p stoke-core models::` verifies parsing, nested tree URI resolution (3+ levels deep), and cycle detection in trees.

- [x] **T1.7 — Build Lock-Free `ContentStore` (`ArcSwap<ContentGraph>`) with Secondary Indexes & Backlinks**
  - **Depends on:** T1.3, T1.6
  - **Files:** `crates/stoke-core/src/store/graph.rs`, `crates/stoke-core/src/store/content_store.rs`, `crates/stoke-core/src/store/mod.rs`
  - **Steps:**
    1. Implement `ContentGraph::build(root, config)` loading blueprints, fieldsets, blocks, collections, entries, trees, taxonomies, terms, globals, and navigations, computing all URIs, populating secondary indexes (`entries_by_id`, `entries_by_uri`, `entries_by_collection`, `terms_by_id`, `backlinks`), and running full project validation.
    2. Implement `ContentStore` wrapping `ArcSwap<ContentGraph>` + `tokio::sync::Mutex<()>` write lock + `tokio::sync::broadcast::Sender<StoreEvent>` for reactive downstream subscribers (FTS5, HTML cache, Reverb).
    3. Implement atomic write APIs (`upsert_entry`, `delete_entry`, `save_blueprint`, `save_collection`, `save_global`, `save_navigation`, `save_tree`) performing validation -> `atomic_write_string` -> incremental graph clone + index update -> `ArcSwap::store` -> event emit.
  - **Verification:** `cargo test -p stoke-core store::` verifies concurrent multi-task readers alongside writers with zero deadlocks, accurate backlinks updates, and ETag mismatch protection.

- [x] **T1.8 — Implement `notify` Filesystem Watcher with Debouncing & Self-Echo Suppression**
  - **Depends on:** T1.7
  - **Files:** `crates/stoke-core/src/store/watcher.rs`
  - **Steps:**
    1. Use `notify-debouncer-full` (100ms debounce) watching `content/`, `blueprints/`, `fieldsets/`, `blocks/`, and `config/stoke.yaml`.
    2. Maintain a time-bounded `(PathBuf, String /* blake3 hash */)` echo-suppression ring populated by `ContentStore` mutations so CP/MCP saves never trigger redundant filesystem reloads.
    3. Handle external Git pulls / editor saves cleanly: reload single entry for entry edits, or rebuild full `ContentGraph` on blueprint/collection/tree changes, emitting `StoreEvent::GraphReloaded { generation }`.
  - **Verification:** `cargo test -p stoke-core store::watcher` modifies a temp `.md` file on disk and asserts `ContentStore::load().generation` increments within 350ms while self-written files do not double-reload.

- [x] **T1.9 — Build Type-Safe Content `QueryBuilder` (Filter, Sort, Paginate, Scope, Multi-Site)**
  - **Depends on:** T1.7
  - **Files:** `crates/stoke-core/src/query/builder.rs`, `crates/stoke-core/src/query/mod.rs`
  - **Steps:**
    1. Implement `EntryQuery<'a>` over `&'a ContentGraph` supporting `.collection(handle)`, `.site(site)`, `.status(EntryStatus)` (defaulting to `Published` with `published_at <= now` for public queries), `.where_eq/neq/contains/in/gt/lt(field, val)`, `.where_taxonomy(taxonomy, term_slug)`, `.sort_by(field, dir)`, `.limit(n)`, `.offset(n)`, and `.paginate(page, per_page)`.
    2. Return `PaginatedResult<Arc<Entry>>` with `items`, `total`, `page`, `per_page`, `total_pages`, `has_prev`, `has_next`.
    3. Support multi-site fallback lookup (`site` -> `origin_id` fallback to default site if configured).
  - **Verification:** `cargo test -p stoke-core query::` verifies filtering, taxonomy intersection, date-ordered pagination, scheduled future-post hiding, and multi-site fallback.

- [x] **T1.10 — Implement Content `Augmenter` Pipeline (Relations, Markdown, Assets, Cycle Detection) & SQLite FTS5 Search Index**
  - **Depends on:** T0.4, R1.1, T1.7, T1.9
  - **Files:** `crates/stoke-core/src/augment/mod.rs`, `crates/stoke-core/src/augment/markdown.rs`, `crates/stoke-core/src/search/mod.rs`, `crates/stoke-core/src/search/sqlite_fts5.rs`
  - **Steps:**
    1. Implement `Augmenter::augment_entry(&self, entry, depth, visited)` transforming: Markdown fields & `body_markdown` -> sanitized HTML via `pulldown-cmark` + `ammonia` (with heading IDs & Table of Contents extraction), `aesop` -> rendered HTML + structured block list, `entries` -> hydrated related entry summaries (guarded by `visited: HashSet<String>` and `max_depth = 3`), `terms` -> hydrated `Term` objects, `asset` -> enriched `AssetRef` objects (path, alt, dimensions, focal point), plus computed helpers (`reading_time_minutes`, `excerpt`, `word_count`).
    2. Define `SearchIndex` trait (`index_entry`, `remove_entry`, `rebuild_all`, `search(query, collection, site, limit) -> Vec<SearchHit>`).
    3. Implement `SqliteFts5Search` syncing automatically via `StoreEvent` listener with BM25 ranking, `unicode61`/`porter` tokenizer config from `R1.1`, and `<mark>` highlighted snippets.
  - **Verification:** `cargo test -p stoke-core augment:: search::` verifies A↔B cyclic relation termination, Markdown-to-HTML + TOC generation, and FTS5 prefix + BM25 ranked search queries.

---

### Phase 2: Templating, Public Routing, Media Pipeline & SEO (11 Tasks: 2 Research + 9 Build)

- [x] **R2.1 — [Research] Spike MiniJinja `Object` Trait Lazy Augmentation & Template Sandboxing Limits**
  - **Depends on:** T1.10
  - **Files:** `docs/research/R2.1_minijinja_lazy_object_spike.md`
  - **Steps:**
    1. Prototype and benchmark implementing `minijinja::value::Object` (`ObjectRepr::Map`, `get_value`, `enumerate`) for a `LazyEntry` wrapper vs eager `serde_json::Value` serialization so heavy fields (relation traversal `entry.author.name`, Markdown rendering, reading time) compute **only when a template reads them**, while preserving `entry.raw.<field>` access.
    2. Verify MiniJinja `AutoEscape::Html`, recursion limit enforcement, custom template error line/column formatting, and `UndefinedBehavior::Strict` vs `Chainable` behavior for `stoke validate` static checks.
    3. Verify how `render_blocks()` safely resolves dynamic `templates/blocks/{type}.html` partials without allowing template path traversal.
  - **Verification:** `docs/research/R2.1_minijinja_lazy_object_spike.md` contains benchmark comparisons (lazy vs eager) and a verified `LazyEntry` trait design.

- [x] **R2.2 — [Research] Evaluate Pure-Rust Image Encoding (`fast_image_resize`, `image-webp`/`zenwebp`, `ravif`) & 2026 SEO/JSON-LD Rules**
  - **Depends on:** T0.3
  - **Files:** `docs/research/R2.2_media_pipeline_and_seo_spec.md`
  - **Steps:**
    1. Benchmark and verify `fast_image_resize` sRGB -> linear premultiplied-alpha -> sRGB color-space conversion (preventing dark fringes on transparent PNG/WebP thumbnails) and SIMD acceleration on macOS ARM64 (Neon) + Linux x86_64 (AVX2/SSE4.1).
    2. Compare pure-Rust WebP (`image-webp` lossless + `zenwebp` lossy, eliminating C `libwebp` CVE-2023-4863 attack surface) against an optional `libwebp` Cargo feature flag, and establish `ravif` speed/quality/thread ceilings so on-the-fly AVIF never stalls Tokio workers or OOMs on large uploads.
    3. Audit Ghost CMS defaults and current 2026 Google Rich Results structured data guidelines (`WebSite`, `Article`/`BlogPosting`, `BreadcrumbList`, excluding deprecated FAQ rich results, `og:image` 1200×630 rules, and multi-site `hreflang` reciprocal link rules).
  - **Verification:** `docs/research/R2.2_media_pipeline_and_seo_spec.md` locks exact encoder crate choices, `ravif` speed/memory presets, and JSON-LD schema templates.

- [x] **T2.1 — Build Data Cascade Resolver & URI Pattern Router (Collections, Trees, Taxonomies, Multi-Site)**
  - **Depends on:** T1.9, T1.10
  - **Files:** `crates/stoke-templates/src/cascade.rs`, `crates/stoke-templates/src/router.rs`, `crates/stoke-templates/src/lib.rs`
  - **Steps:**
    1. Implement `SiteRouter::resolve(graph, host, path, include_drafts)` matching: site prefix/domain -> exact `entries_by_uri` match -> collection archive route (e.g., `/articles`) -> taxonomy archive (`/tags/{slug}`) -> custom route overrides -> `404`.
    2. Implement `DataCascade::assemble(...)` merging variables in strict documented precedence: `config/site` -> `globals` -> `nav` handles -> collection defaults -> ancestor tree entries (for structured collections) -> augmented `entry` (all entry fields promoted to top-level AND accessible under `entry.*`) -> `request` query params (sanitized).
    3. Resolve the target template in fallback order: `entry.template` override -> `collection.template` -> `{collection}/show.html` -> `default.html`.
  - **Verification:** `cargo test -p stoke-templates router:: cascade::` verifies multi-site URI resolution, structured nested URLs, taxonomy archives, and cascade override precedence.

- [x] **T2.2 — Build CMS-Owned MiniJinja Template Engine with Lazy `Object` Context, Hot Reload & Sandboxing**
  - **Depends on:** T0.5, R2.1, T2.1
  - **Files:** `crates/stoke-templates/src/engine.rs`, `crates/stoke-templates/src/lazy_entry.rs`
  - **Steps:**
    1. Build `TemplateEngine` wrapping `Arc<RwLock<minijinja::Environment<'static>>>` with a custom `SafePath`-validated loader scanning `templates/**/*.html` and `templates/**/*.jinja`.
    2. Implement `LazyEntry` (`minijinja::value::Object` per `R2.1`) for on-demand relation hydration, Markdown rendering, and cycle-bounded traversal (`max_depth = 3`).
    3. Enable `AutoEscape::Html` for `.html`/`.jinja`, `set_recursion_limit(64)`, and `set_undefined_behavior(UndefinedBehavior::Chainable)` (with strict mode toggle for `stoke validate`).
    4. Attach a `notify` watcher on `templates/` in development mode so template edits take effect immediately with zero Rust recompilation, and expose `render_template(name, ctx)` + `compile_check_all() -> Vec<TemplateError>`.
  - **Verification:** `cargo test -p stoke-templates engine::` verifies lazy field evaluation, layout inheritance (`{% extends %}`), partials (`{% include %}`), hot-reload on temp file modification, and recursion limit enforcement.

- [x] **T2.3 — Implement MiniJinja Custom Filters & Template Query Functions**
  - **Depends on:** R2.1, T2.2
  - **Files:** `crates/stoke-templates/src/filters.rs`, `crates/stoke-templates/src/functions.rs`
  - **Steps:**
    1. Register custom MiniJinja filters: `markdown` (renders Markdown to safe HTML), `date_format(fmt)`, `widont` (prevents typographic orphans), `truncate_words(n)`, `reading_time`, `slugify`, `absolute_url`, and `image(preset=..., w=..., h=..., fit=..., fm=...)` (returns signed `/img/...` URL).
    2. Register global MiniJinja query functions bound to the current `Arc<ContentGraph>`: `collection(handle, sort=..., limit=..., page=..., where=...)`, `entry_by_id(id)`, `nav(handle)`, `taxonomy(handle)`, `global(handle)`, `picture(asset, preset=..., sizes=..., class=..., loading=...)` (emits responsive `<picture>` with AVIF + WebP `<source>`, fallback `<img>`, intrinsic `width`/`height`, and `alt`), and `render_blocks(blocks)` (safely dispatches each Replicator/Aesop block to `templates/blocks/{type}.html`).
  - **Verification:** `cargo test -p stoke-templates filters:: functions::` renders fixture templates exercising every filter, `collection()`, `nav()`, `render_blocks()`, and responsive `picture()` HTML output.

- [x] **T2.4 — Wire Catch-All Public Delivery Handler in Laravel Rust with Draft Preview Overlay**
  - **Depends on:** T0.2, T2.1, T2.3
  - **Files:** `src/http/handlers/public.rs`, `src/routes/web.rs`
  - **Steps:**
    1. Register public routes in `src/routes/web.rs`: `/sitemap.xml`, `/robots.txt`, `/rss/{collection}.xml`, `/img/*`, and mount `public::resolve` as `.fallback(...)` after `/cp/*` and `/api/*`.
    2. In `public::resolve`, grab a lock-free `Arc<ContentGraph>`, resolve the URI via `SiteRouter`, build the Data Cascade, render via `TemplateEngine`, and return `text/html; charset=utf-8` with `ETag` and zero injected SPA JS.
    3. Render custom `templates/errors/404.html` and `templates/errors/500.html` (falling back to clean built-in HTML when templates are absent).
    4. Support authenticated preview token override (`?preview_token=...` or `/cp/preview/{token}`) merging an in-memory transient `Entry` overlay without touching disk.
  - **Verification:** `cargo test --test public_delivery` verifies 200 HTML rendering, 404 on unknown/draft URIs for anonymous visitors, and 200 on draft preview with valid signed token.

- [x] **T2.5 — Implement Asset Disk Manager, Sidecar YAML Metadata & Focal Point Model**
  - **Depends on:** T0.3, T0.5, T1.7
  - **Files:** `crates/stoke-media/src/disk.rs`, `crates/stoke-media/src/metadata.rs`, `crates/stoke-media/src/lib.rs`
  - **Steps:**
    1. Define `AssetMeta` (`alt`, `caption`, `credit`, `focal_point: [f32; 2]` default `[0.5, 0.5]`, `width`, `height`, `mime`, `bytes`, `custom: IndexMap<String, FieldValue>`) persisted as Git-friendly YAML sidecars at `<dir>/.meta/<filename>.yaml`.
    2. Implement `MediaService` wrapping `laravel::storage` (local `storage/app/public/assets` + optional `s3` disk) with `upload`, `list_folder`, `get_meta`, `update_meta`, `delete`, and `rename` (with backlink check).
    3. Inspect uploaded image headers (`imagesize` / `image`) to populate intrinsic `width`/`height` and validate allowed MIME types + magic bytes (preventing disguised executable uploads and sanitizing or sandboxing SVG uploads).
  - **Verification:** `cargo test -p stoke-media disk:: metadata::` verifies upload, MIME magic-byte validation, sidecar `.meta/*.yaml` round-trip, and focal point persistence.

- [x] **T2.6 — Build On-the-Fly Responsive Image Transform Pipeline (`fast_image_resize`, WebP/AVIF, HMAC Signing)**
  - **Depends on:** R2.2, T2.5
  - **Files:** `crates/stoke-media/src/transform.rs`, `crates/stoke-media/src/signer.rs`, `src/http/handlers/media.rs`
  - **Steps:**
    1. Implement `TransformParams` (`w`, `h`, `fit: Cover | Contain | Scale`, `fm: Webp | Avif | Jpeg | Png`, `q: u8`, `focal: [f32; 2]`) plus named presets loaded from `config/stoke.yaml` (`thumb`, `card`, `hero`, `og`).
    2. Implement HMAC-SHA256 URL signer (`sign_transform(app_key, path, params)`) so `/img/{preset}/{path}` requires no signature while ad-hoc query transforms `/img/custom/{path}?w=800&fm=webp&s=<hmac>` reject unsigned/tampered requests with `403`.
    3. Implement focal-point-aware crop calculation + linear premultiplied-alpha SIMD resizing via `fast_image_resize` + pure-Rust WebP / `ravif` AVIF encoding (using encoder choices & thread/memory ceilings from `R2.2`) executed on `tokio::task::spawn_blocking` with a concurrency semaphore.
    4. Cache derivatives content-addressed by `blake3(source_hash + params)` under `storage/cache/images/` and serve with `Cache-Control: public, max-age=31536000, immutable`.
  - **Verification:** `cargo test -p stoke-media transform:: signer::` verifies focal-point crop accuracy, transparent alpha resize fidelity, WebP/AVIF output validity, cache hit speedup, and 403 on forged signatures.

- [x] **T2.7 — Implement Zero-Plugin SEO Engine (`seo_head()`, Open Graph, JSON-LD, Sitemap, RSS, Robots)**
  - **Depends on:** R2.2, T2.3, T2.6
  - **Files:** `crates/stoke-templates/src/seo.rs`, `src/http/handlers/seo.rs`
  - **Steps:**
    1. Implement `seo_head()` MiniJinja global function emitting `<title>` (with site suffix), `<meta name="description">`, `<link rel="canonical">`, `robots` (`noindex` automatically for drafts/previews), Open Graph (`og:title`, `og:description`, `og:type`, `og:url`, `og:image` auto-transformed to 1200×630 `og` preset), Twitter Card tags, reciprocal `hreflang` alternates for multi-site entries, and 2026-compliant JSON-LD (`WebSite`, `Article`/`WebPage`, `BreadcrumbList` per `R2.2`).
    2. Support seamless per-entry overrides via the built-in `seo` fieldset (`seo_title`, `seo_description`, `seo_image`, `seo_noindex`, `seo_canonical`).
    3. Implement dynamic `/sitemap.xml` (listing all published indexable entries with `lastmod` and `xhtml:link` alternates), `/robots.txt`, and `/rss/{collection}.xml` (Atom/RSS 2.0 feed for dated collections).
  - **Verification:** `cargo test -p stoke-templates seo::` parses emitted HTML/JSON-LD/XML and asserts valid JSON-LD schema, `</script>` escaping, canonical URLs, and exclusion of drafts and `seo_noindex` entries from `/sitemap.xml`.

- [x] **T2.8 — Build Project & Template Static Validator (`stoke validate`, Broken Links & Unused Fields)**
  - **Depends on:** T1.3, T2.2, T2.7
  - **Files:** `crates/stoke-templates/src/lint.rs`, `crates/stoke-templates/src/links.rs`, `src/routes/console.rs`
  - **Steps:**
    1. Implement `ProjectValidator::validate_all(store, templates, media)` combining: YAML syntax checks, Blueprint validation of every entry/term/global, MiniJinja compilation of every template in `templates/`, missing `{% include %}`/`{% extends %}` partial detection, and missing asset/relation references.
    2. Implement `LinkChecker::check_all(store, templates)` rendering every published URI in memory, extracting `<a href>` and `<img src>` via `scraper`/`html5ever`, verifying every internal link resolves in `SiteRouter`, every local image exists, and flagging missing `alt` attributes.
    3. Expose via `#[laravel::console::command]` as `stoke validate [--strict] [--json]` returning exit code `0` on clean pass and `1` on errors (ready for CI pipelines).
  - **Verification:** `cargo test -p stoke-templates lint:: links::` verifies detection of broken internal hrefs, syntax-broken templates, invalid frontmatter, and missing image `alt` tags.

- [x] **T2.9 — Implement Optional Static HTML Response Cache, Public Read-Only Content API & Webhooks**
  - **Depends on:** T2.4, T2.8
  - **Files:** `src/http/middleware/html_cache.rs`, `src/http/handlers/content_api.rs`, `src/services/webhooks.rs`, `src/routes/api.rs`
  - **Steps:**
    1. Implement `StaticHtmlCache` middleware storing rendered public HTML keyed by `(site, uri)` with dependency tags (`entry:{id}`, `collection:{handle}`, `globals`), auto-invalidating cleanly on `StoreEvent` mutations.
    2. Implement optional read-only headless Content API under `/api/v1/content/`: `GET /collections/{handle}`, `GET /collections/{handle}/{slug}`, `GET /globals/{handle}`, `GET /navs/{handle}`, `GET /search?q=...` returning clean augmented JSON (published entries only).
    3. Implement outgoing `WebhookDispatcher` subscribing to `StoreEvent` (`entry.published`, `entry.updated`, `entry.deleted`, `blueprint.changed`) and dispatching HMAC-signed HTTP POST payloads via Laravel Rust background queues with exponential retry.
  - **Verification:** `cargo test --test content_api_and_cache` verifies cache hit/invalidation after entry update, Content API draft isolation, and signed webhook delivery to a local mock server.


---

### Phase 3: Embedded Rust MCP Server (`stdio` + Streamable HTTP) & Agent Skills (9 Tasks: 1 Research + 8 Build)

- [x] **R3.1 — [Research] Audit `rmcp` Crate APIs, MCP Streamable HTTP Security (`Origin` Validation) & Cross-Agent Skills Format**
  - **Depends on:** R0.2
  - **Files:** `docs/research/R3.1_rmcp_and_agent_skills_spec.md`
  - **Steps:**
    1. Inspect the installed `rmcp` crate docs/source (`modelcontextprotocol/rust-sdk`) to lock exact macro signatures for `#[tool_router]`, `#[tool]`, `Parameters<T>`, `rmcp::model::ToolAnnotations` (`read_only_hint`, `destructive_hint`, `idempotent_hint`, `open_world_hint`), `ServerHandler` resources, `rmcp::serve_stdio`, and `StreamableHttpService` + `LocalSessionManager`.
    2. Document mandatory MCP 2025/2026 Streamable HTTP security controls: `Origin` and `Host` header validation to prevent DNS rebinding on localhost/LAN servers, `Mcp-Session-Id` lifecycle, SSE stream reconnect behavior, and scoped Bearer PAT / OAuth discovery headers.
    3. Audit cross-agent conventions for `AGENTS.md`, `CLAUDE.md`, `.mcp.json`, and `.agents/skills/*/SKILL.md` (Claude Code, Cursor, Codex, Windsurf, Antigravity) to guarantee zero incompatible frontmatter fields or path assumptions.
  - **Verification:** `docs/research/R3.1_rmcp_and_agent_skills_spec.md` lists exact verified `rmcp` signatures, a tool-annotation matrix for all 16 tools, and an `Origin`-validation checklist.

- [x] **T3.1 — Scaffold `stoke-mcp` Crate with `rmcp` Dual-Transport Core (`stdio` + Streamable HTTP)**
  - **Depends on:** R3.1, T1.7, T2.2, T2.5
  - **Files:** `crates/stoke-mcp/Cargo.toml`, `crates/stoke-mcp/src/lib.rs`, `crates/stoke-mcp/src/server.rs`, `crates/stoke-mcp/src/error.rs`, `crates/stoke-mcp/src/auth.rs`, `src/routes/console.rs`
  - **Steps:**
    1. Configure `rmcp` with features `["server", "macros", "transport-io", "transport-streamable-http-server"]` and `schemars` for tool input schemas using the `#[tool_router]` + `ToolAnnotations` patterns verified in `R3.1`.
    2. Implement `StokeMcpServer` holding shared `Arc<ContentStore>`, `Arc<TemplateEngine>`, `Arc<MediaService>`, `Arc<dyn SearchIndex>`, `McpPolicy`, and `McpCallerContext` (scopes + actor ID).
    3. Annotate every tool with accurate `ToolAnnotations` (`read_only_hint: true` for introspection/verification tools, `destructive_hint: true` for `delete_entry`, `idempotent_hint: true` for `upsert_*`).
    4. Implement structured error helper `McpToolError` emitting machine-parseable JSON payloads (`code`, `message`, `details`, `schema_resource`).
    5. Register `stoke mcp [--read-only] [--draft-only]` in `src/routes/console.rs` configuring `tracing_subscriber` strictly to `std::io::stderr` before calling `rmcp::serve_stdio`.
  - **Verification:** `cargo test -p stoke-mcp server::` performs an in-process JSON-RPC `initialize` + `tools/list` handshake over duplex pipe, verifies `ToolAnnotations` metadata, and confirms zero stray stdout bytes.

- [x] **T3.2 — Implement MCP Introspection Tools (`get_site_map`, `list_blueprints`, `get_blueprint_json_schema`, `query_entries`, `get_entry`, `list_assets`)**
  - **Depends on:** T1.4, T1.10, T3.1
  - **Files:** `crates/stoke-mcp/src/tools/introspection.rs`, `crates/stoke-mcp/src/tools/mod.rs`
  - **Steps:**
    1. Implement all 6 read-only introspection tools enforcing `mcp:read` scope.
    2. Wire `get_blueprint_json_schema` directly to `compile_blueprint_to_json_schema` (T1.4) + `generate_example_frontmatter_yaml`.
    3. Wire `query_entries` to both `EntryQuery` filters and `SqliteFts5Search` when `search` is provided.
    4. Return compact, token-efficient JSON payloads (excluding raw bodies in list views unless explicitly fetched via `get_entry`).
  - **Verification:** `cargo test -p stoke-mcp tools::introspection` executes each tool via MCP `tools/call` against a fixture site and validates response schemas.

- [x] **T3.3 — Implement MCP Authoring & Scaffolding Tools (`create_collection`, `create_blueprint`, `upsert_entry`, `delete_entry`, `upsert_global`, `upsert_navigation`, `scaffold_template`)**
  - **Depends on:** T1.7, T2.2, T3.1
  - **Files:** `crates/stoke-mcp/src/tools/authoring.rs`, `crates/stoke-mcp/src/tools/scaffold.rs`
  - **Steps:**
    1. Implement `create_collection` and `create_blueprint` enforcing `mcp:schema`, `SafePath` validation, and immediate `ContentStore` reload.
    2. Implement `upsert_entry`, `delete_entry`, `upsert_global`, and `upsert_navigation` enforcing `mcp:write` (and `mcp:publish` when `status == "published"`). When `draft_only_policy` is enabled or `mcp:publish` is absent, automatically downgrade `status` to `in_review`/`draft`, set `policy_downgraded_to_draft: true`, and create an `editorial_reviews` record.
    3. Accept convenience Markdown input on `aesop` fields in `upsert_entry`, converting cleanly into valid `Vec<AesopNode>` ProseMirror JSON.
    4. Implement `scaffold_template` generating idiomatic MiniJinja HTML bound to a Blueprint's exact fields and running immediate `TemplateEngine::compile_check`.
  - **Verification:** `cargo test -p stoke-mcp tools::authoring` verifies valid creation, structured `BLUEPRINT_VALIDATION_FAILED` self-healing responses, backlink deletion guards, and draft-policy downgrading.

- [x] **T3.4 — Implement MCP Verification Tools (`validate_project`, `render_route_preview`, `check_broken_links`)**
  - **Depends on:** T2.8, T3.1
  - **Files:** `crates/stoke-mcp/src/tools/verification.rs`
  - **Steps:**
    1. Wire `validate_project(scope)` directly to `ProjectValidator::validate_all` (T2.8), returning structured diagnostics with `fix_hint`.
    2. Wire `render_route_preview(uri, site, include_drafts, max_html_bytes)` directly to `SiteRouter` + `DataCascade` + `TemplateEngine` in memory, extracting `<title>`, `<meta name="description">`, render timing in microseconds, and truncated HTML preview.
    3. Wire `check_broken_links(include_drafts, check_images)` to `LinkChecker::check_all`.
  - **Verification:** `cargo test -p stoke-mcp tools::verification` verifies end-to-end detection of intentionally broken links and accurate in-memory HTML rendering with microsecond timing.

- [x] **T3.5 — Implement MCP Resources (`stoke://...`) & Audit Event Hook**
  - **Depends on:** T0.4, T3.2, T3.4
  - **Files:** `crates/stoke-mcp/src/resources.rs`, `crates/stoke-mcp/src/audit.rs`
  - **Steps:**
    1. Register all 6 MCP resource templates (`stoke://site/map`, `stoke://blueprints/{namespace}/{handle}`, `stoke://blueprints/{namespace}/{handle}/schema.json`, `stoke://content/{collection}/{slug}`, `stoke://templates/{path}`, `stoke://validation/report`) with `resources/list` and `resources/read` handlers.
    2. Implement an `McpAuditSink` trait that records every tool call (`actor`, `transport`, `tool_name`, `target_path`, `duration_ms`, `outcome`, `before_hash`, `after_hash`) into the `audit_logs` SQL table and emits an event for the CP AI/MCP Inbox.
  - **Verification:** `cargo test -p stoke-mcp resources:: audit::` reads every `stoke://` resource URI and asserts audit records are emitted on write calls.

- [x] **T3.6 — Mount Authenticated Streamable HTTP `/mcp` Endpoint with Scoped PATs, `Origin` Protection & Rate Limiting**
  - **Depends on:** T0.4, R3.1, T3.1, T3.5
  - **Files:** `src/http/middleware/mcp_auth.rs`, `src/routes/api.rs`, `src/routes/console.rs`
  - **Steps:**
    1. Implement `McpBearerAuth` middleware enforcing: (a) strict `Origin` / `Host` header allowlist per `R3.1` to block DNS-rebinding attacks; (b) `Authorization: Bearer stoke_pat_...` constant-time SHA-256 verification against `mcp_tokens` (checking expiry & revocation); (c) per-token sliding-window rate limits; and (d) attaching `McpCallerContext` to request extensions.
    2. Mount `rmcp::transport::streamable_http_server::tower::StreamableHttpService` (backed by `LocalSessionManager`) at `config.mcp.http_path` (default `/mcp`) in `src/routes/api.rs` with CSRF protection explicitly bypassed on `/mcp`.
    3. Add CLI command `stoke token:create --name "ci-agent" --scopes "mcp:read,mcp:write" [--draft-only]` outputting the plaintext token once.
  - **Verification:** `cargo test --test mcp_http_transport` tests unauthenticated 401, forged `Origin` 403, insufficient-scope 403, valid `POST /mcp` tool calls + SSE `GET /mcp` streaming, and rate-limit 429 behavior.

- [x] **T3.7 — Build `stoke init` CLI Scaffolding (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, Starter Blueprints & Templates)**
  - **Depends on:** T0.3, T3.6
  - **Files:** `crates/stoke-core/src/scaffold/mod.rs`, `crates/stoke-core/src/scaffold/templates.rs`, `src/routes/console.rs`
  - **Steps:**
    1. Implement `stoke init [--name "My Site"] [--preset minimal|editorial|agency]` generating: `config/stoke.yaml`, starter `blueprints/` (`pages/page.yaml`, `articles/article.yaml`, `globals/site.yaml`), `fieldsets/seo.yaml`, `blocks/` (`hero.yaml`, `callout.yaml`), sample `content/`, clean Zero-JS `templates/` (`layouts/base.html`, `pages/home.html`, `articles/show.html`, `blocks/*.html`), `.mcp.json`, `AGENTS.md`, and `CLAUDE.md`.
    2. Ensure `stoke init` is non-destructive by default (skipping existing files unless `--force` is passed) and runs `stoke validate` automatically at the end to prove the freshly initialized project passes with 0 errors.
  - **Verification:** `cargo test --test stoke_init_test` runs `stoke init` in a clean temp directory and asserts `stoke validate --strict` exits with code `0`.

- [x] **T3.8 — Author All Six Modular Agent Skills in `.agents/skills/` with Progressive Disclosure**
  - **Depends on:** R3.1, T3.7
  - **Files:** `.agents/skills/stoke-architecture/SKILL.md`, `.agents/skills/stoke-blueprints/SKILL.md`, `.agents/skills/stoke-templating/SKILL.md`, `.agents/skills/stoke-content-modeling/SKILL.md`, `.agents/skills/stoke-media-seo/SKILL.md`, `.agents/skills/stoke-control-panel/SKILL.md`, `crates/stoke-core/src/scaffold/skills.rs`
  - **Steps:**
    1. Author each `SKILL.md` following the cross-agent frontmatter & progressive-disclosure spec from `R3.1` (`name`, `description` with crisp activation triggers), concise canonical examples, anti-pattern warnings, and zero duplication across skills.
    2. Embed all 6 skills into the binary (`include_str!`) so `stoke init` writes them into every new project and `stoke skills:sync` refreshes them after CMS upgrades.
    3. Cross-check every YAML key, MiniJinja filter name, and MCP tool name referenced in the skills against the actual Rust code in `stoke-core`, `stoke-templates`, and `stoke-mcp`.
  - **Verification:** `cargo test --test skills_consistency` parses all 6 `SKILL.md` frontmatters, checks every referenced MCP tool name exists in `StokeMcpServer`, and validates every embedded YAML/MiniJinja example compiles cleanly.

---

### Phase 4: Control Panel Design System & Authoring MVP (12 Tasks: 1 Research + 11 Build)

> **Paraframe Visual Source of Truth:** Board **`Stoke`** (`board_id: 01ma4hp9c1xcnp1pqp8j3hbcac`, 41 ready frames + locked Design Guide). Before building any UI task below, call `paraframe::get_instructions`, `paraframe::get_design_guide(board_id="01ma4hp9c1xcnp1pqp8j3hbcac")`, and `paraframe::get_frame_guide(frames=[...])` + `get_frame_screenshot` for the task's listed frames. Build using Stoke's real React 19 + Inertia v3 + `shadcn/ui` + 3-layer token stack (never copy raw mockup HTML), then compare rendered screens at `1440×900` (and `390×844` for mobile frames) region-by-region against the Paraframe screenshots.
> **Design-First Gate (Missing Screens / States):** Whenever implementing a Control Panel screen, drawer, modal, or significant UI state that is **not yet designed on the Paraframe board** (across Phase 4 or Phase 5), **pause before coding that UI** and output a self-contained, copy-pasteable Paraframe prompt (referencing the board's Design Guide, exact viewport size, states, realistic Fieldnotes Journal content, and required interactions) so the user can design and approve it in Paraframe first.
> **Locked Design Guide Alignments:** `In Review` uses amber + eye icon (Violet `#6D5CE7`/`#9A8DF7` is reserved strictly for AI/MCP); Published light emerald `#047857`; primary actions always Ink (`#1B1B1F` light) or Bone (`#F5F5F6` dark); Coral (`#FF5A4D`/`#FF6F62` with dark Ink text, never white) marks selected, active, or on states; focus rings are always Ink or Bone (never coral); filled Delete buttons use crimson `danger-fill` (`#A8123A` light / `#D02F5C` dark) with white text; confirm dialogs `480px` wide / `12px` radius / dimmed backdrop (no blur); stacked slideouts offset `24px` left per layer (max 3 deep); below `1024px` (`lg`), rail -> slide-in drawer, meta inspector -> "Details" bottom sheet, tables -> stacked rows.

- [x] **R4.1 — [Research] Spike TipTap v3 React NodeViews, Radix Focus-Trapping, Tree DnD & Inertia v3 Form Protocol**
  - **Depends on:** T0.6
  - **Files:** `docs/research/R4.1_cp_frontend_architecture_spike.md`
  - **Steps:**
    1. Prototype and verify bidirectional lossless serialization between TipTap v3 ProseMirror JSON (`ReactNodeViewRenderer` for inline `AesopSet` blocks) and Rust `Vec<AesopNode>`, and verify non-conflicting focus/keyboard handling when `@tiptap/suggestion` `/` slash menus open inside Radix Dialog/Sheet portals.
    2. Document exact Inertia v3 React hooks (`useForm`, `<Deferred>`, partial reload `only`, scroll preservation) paired with `laravel-rust`'s validation error bag shape and `react-hook-form` + `ajv` dynamic JSON Schema resolvers.
    3. Evaluate `@dnd-kit` projection logic vs `@atlaskit/pragmatic-drag-and-drop` for multi-level hierarchical trees (Navigation & Structured Page Trees) with WAI-ARIA keyboard announcements (`aria-live`).
    4. Document Ghost / Craft 5 editorial UX invariants to enforce across Phase 4: stacked Slideout z-index + unsaved-changes guard, 68ch distraction-free prose measure, and `Cmd+S` dirty-state tracking.
  - **Key Findings (`R4.1` Locked Decisions):**
    - **TipTap v3 <-> `Vec<AesopNode>`:** Emit one `AesopNode::Prose` per top-level ProseMirror block node interleaved with `AesopNode::Set` (`stokeSet` atom NodeView) and unwrap legacy `doc`-wrapped prose on decode (1:1 parity with `markdown_to_aesop_nodes` and `data.body.2.values.<field>` error paths). Lock all `@tiptap/*` at `^3.35.1`; `StarterKit` v3 already bundles `Link` and `Underline`; import `BubbleMenu` from `@tiptap/react/menus`, `Placeholder` from `@tiptap/extensions`, and `TableKit` from `@tiptap/extension-table`; install `@floating-ui/dom` (replaces `tippy.js`); keep `shouldRerenderOnTransaction: false` + `useEditorState`; guard `getPos() === undefined` and pass `{ event }` `stopEvent` + `ignoreMutation: () => true` on `ReactNodeViewRenderer`.
    - **Radix Dialog/Sheet Portals:** Mount floating menus (`SlashCommandMenu`, `BubbleToolbar`, nested `Popover`/`Select`/`DropdownMenu`) inside `StudioPortalContext` rendered within `DialogContent`, add `data-stoke-floating-overlay` outside-event guards + `onMouseDown` selection preservation + 4-tier `Escape` chain, and verify single-instance `@radix-ui/react-dismissable-layer` / `@radix-ui/react-focus-scope`.
    - **Inertia v3 + Custom `Ajv2020` Resolver:** **Drop `@hookform/resolvers`** (hardcodes Draft-07 `new Ajv()` and fails on `stoke-core`'s Draft 2020-12 `$schema`, nullable union types, and 5 `x-stoke-*` keywords). Use Inertia `useForm` for fixed forms and `react-hook-form` + custom `createBlueprintAjvResolver` (`ajv/dist/2020` + `ajv-formats` + two-scope `ConditionExpr` visibility pruning) + `router.put` for Blueprint forms. Never name an Inertia prop `head`.
    - **Hierarchical Tree DnD:** Selected **unified `@dnd-kit`** (`@dnd-kit/core@^6.3.1` + `@dnd-kit/sortable@^10.0.0` + `@dnd-kit/utilities@^3.2.2`) with pure `treeDnd.ts` flattened projection (`removeChildrenOf` cycle prevention, subtree-height `maxDepth` clamping with `minDepth > maxDepth` abort guard) + WAI-ARIA `role="tree"` `Alt+Arrow` keyboard reducers & `aria-live` announcements.
    - **Ghost / Craft 5 Editorial UX:** `T0.6` already shipped core Layer 1–3 tokens in `resources/css/app.css`, `<head>` theme script, and `resources/js/lib/theme.ts`; enforce stacked `SlideoutDrawer` max depth `3` (`z-index: 50/51/55 + d*20`) with per-layer unsaved-changes guard, `68ch` (`--editor-prose-max`) prose measure, and LIFO `Cmd+S` `SaveScopeRegistry` + `beforeunload`/`router.on('before')` dirty guards.
  - **Verification:** `docs/research/R4.1_cp_frontend_architecture_spike.md` contains verified TipTap <-> `AesopNode` JSON fixtures, Radix focus-trap rules, and the chosen nested-tree DnD algorithm.

- [x] **T4.1 — Implement Three-Layer Design Tokens (`@theme`, Light/Dark Modes, Typography & Motion)**
  - **Depends on:** T0.6, R4.1
  - **Files:** `resources/css/app.css`, `resources/js/hooks/useTheme.ts`, `resources/js/lib/theme.ts`, `resources/views/app.html`
  - **Paraframe Frames:** Board Design Guide (`01ma4hp9c1xcnp1pqp8j3hbcac`), `frame:30vaiwd420` (Dashboard placeholder light), `frame:wzwvtnna5m` (Dashboard placeholder dark)
  - **Steps:**
    1. Audit and complete the Layer 1 (Primitive), Layer 2 (Semantic Light + Dark), and Layer 3 (Component + Tailwind v4 `@theme inline`) token stylesheet in `resources/css/app.css` (building on the baseline already shipped in `T0.6` per `R4.1 §5.1`, updating `--status-review` to amber so Violet stays AI/MCP-only and preserving `#047857` light published emerald).
    2. Inject server-rendered dynamic brand accent override from `config/stoke.yaml` (`--p-ember-600` / `--accent-primary` / `--fg-on-accent`) via inline `<style nonce="{{ csp_nonce() }}">` in `resources/views/app.html` so white-label branding paints on first byte with zero JS flash.
    3. Self-host or bundle `Inter` and `JetBrains Mono` WOFF2 fonts (`@fontsource-variable/inter`, `@fontsource-variable/jetbrains-mono` or `public/fonts/`), expose `resources/js/hooks/useTheme.ts` (`light` | `dark` | `system`, consolidating `resources/js/lib/theme.ts`), and verify the `<head>` zero-FOUT theme script.
  - **Verification:** `npm run build && npx tsc --noEmit` passes; Vitest/unit check confirms no hardcoded hex colors in CP components and WCAG AA (`>= 4.5:1`) contrast ratios on primary buttons in both themes.

- [x] **T4.2 — Install & Configure `shadcn/ui` Primitives, Iconography & Core Studio Layout Shell**
  - **Depends on:** T4.1, R4.1
  - **Files:** `components.json`, `resources/js/lib/utils.ts`, `resources/js/components/studio/StudioPortalContext.tsx`, `resources/js/components/ui/*` (`button.tsx`, `input.tsx`, `textarea.tsx`, `badge.tsx`, `dialog.tsx`, `alert-dialog.tsx`, `sheet.tsx`, `popover.tsx`, `dropdown-menu.tsx`, `tabs.tsx`, `select.tsx`, `switch.tsx`, `checkbox.tsx`, `tooltip.tsx`, `scroll-area.tsx`, `separator.tsx`, `table.tsx`, `command.tsx`), `resources/js/layouts/StudioLayout.tsx`, `resources/js/layouts/AuthLayout.tsx`, `resources/js/pages/Dashboard.tsx`
  - **Paraframe Frames:** `frame:tviegys4kj` (Home: overview), `frame:ivpbjb3yda` (Mobile: navigation drawer open, 390×844)
  - **Steps:**
    1. Initialize `shadcn/ui` pointing to `resources/js/components/ui` mapped strictly to our semantic Tailwind v4 tokens (`bg-surface`, `text-ink`, `border-border`, `bg-accent`, `480px` / `12px` radius confirm dialogs with dimmed backdrop and no blur, 2px Ember focus ring with 2px offset). Implement `StudioPortalContext.tsx` per `R4.1 §2.2` so `Popover`, `Select`, `DropdownMenu`, and `Tooltip` portals default to `useStudioPortalContainer()`, and verify single-instance `@radix-ui/react-dismissable-layer` / `@radix-ui/react-focus-scope` resolution in `npm ls`.
    2. Build `StudioLayout.tsx` featuring the collapsible 248px (`--sidebar-width`) left Studio Rail (Collections, Taxonomies, Navigations, Globals, Assets, Blueprints, Git, AI/MCP Inbox, Settings + footer sync pill), 52px (`--topbar-height`) sticky top bar (Breadcrumbs, Site Switcher, `Cmd+K` button, User menu, Theme toggle), `Dashboard.tsx` overview matching `frame:tviegys4kj`, and `sonner` toast host respecting the `R4.1 §5.2` z-index ladder.
    3. Add responsive mobile slide-in navigation drawer below `1024px` (`lg`) matching `frame:ivpbjb3yda`.
  - **Verification:** `npx tsc --noEmit && npm run build` succeeds; Vitest smoke test renders `StudioLayout` in both light and dark modes with zero accessibility warnings.

- [x] **T4.3 — Implement Control Panel Authentication, Role/Permission Guards & Inertia Shared Props**
  - **Depends on:** T0.4, T4.2
  - **Files:** `src/http/middleware/require_permission.rs`, `src/http/handlers/cp/auth.rs`, `src/http/handlers/cp/shared.rs`, `resources/js/pages/Auth/Login.tsx`, `resources/js/pages/Auth/Setup.tsx`, `resources/js/pages/Errors/Forbidden.tsx`, `resources/js/types/inertia.d.ts`
  - **Paraframe Frames:** `frame:cie9v3b3je` (Sign in: light), `frame:z4z0csskqi` (Sign in: wrong password), `frame:al6v6pa7k2` (First-run setup: create admin), `frame:hl73lfm6qf` (Forbidden: 403)
  - **Steps:**
    1. Implement CP login, logout, and first-run admin setup screen (`POST /cp/login`, `POST /cp/logout`, `GET/POST /cp/setup`, `stoke user:create --super` CLI) using Inertia `useForm` (`R4.1 §3.1`), matching the centered card layouts, lockout/error states, password show/hide toggle, and strength meter in the Paraframe frames.
    2. Configure `inertia::Middleware` to share typed global props on every `/cp/*` request (extending `resources/js/types/inertia.d.ts`, never naming any prop `head`): `brand`, `auth.user` (id, name, email, permissions), `nav.collections`, `nav.taxonomies`, `nav.globals`, `sites`, `activeSite`, `flash` toasts, and `aiPendingCount`.
    3. Implement `RequirePermission` route middleware enforcing collection/blueprint/asset/settings RBAC rules with a clean 403 Inertia error page (`Errors/Forbidden.tsx` matching `frame:hl73lfm6qf`).
  - **Verification:** `cargo test --test cp_auth` verifies unauthenticated redirect to `/cp/login`, successful login + session cookie, and 403 enforcement for non-privileged roles.

- [x] **T4.4 — Build Command Palette (`Cmd+K`), Global Search Endpoint & Keyboard Shortcut Registry**
  - **Depends on:** T1.10, T4.2, T4.3
  - **Files:** `src/http/handlers/cp/search.rs`, `resources/js/components/studio/CommandPalette.tsx`, `resources/js/hooks/useHotkeys.ts`
  - **Paraframe Frames:** `frame:w2za92zq36` (Command palette: open)
  - **Steps:**
    1. Add `GET /cp/api/search?q=...` powered by `SqliteFts5Search` returning grouped instant results (Entries, Collections, Blueprints, Assets, Quick Actions) in <15ms.
    2. Build `CommandPalette.tsx` (`z-[130]` per `R4.1 §5.2`, matching `frame:w2za92zq36`) using `cmdk` triggered by `Cmd+K` / `Ctrl+K` with keyboard navigation, recent items, "Create new [Collection]" actions, and quick navigation.
    3. Implement `useHotkeys` including the LIFO `SaveScopeRegistry` (`R4.1 §5.4`, so `Cmd+S` always calls `preventDefault()` and dispatches strictly to the highest-priority open `SlideoutDrawer` or main editor) alongside `Cmd+Shift+P` (toggle preview), `Cmd+\` (toggle inspector), and `G then C` (collections).
  - **Verification:** Vitest tests verify `Cmd+K` opening, debounced search rendering, keyboard Enter navigation, and `Cmd+S` LIFO scope dispatch; `cargo test --test cp_search` validates `/cp/api/search` auth and response speed.

- [x] **T4.5 — Build Collection & Taxonomy Data Tables (`@tanstack/react-table`, Search, Filter, Sort, Bulk Actions)**
  - **Depends on:** T1.9, T4.3
  - **Files:** `src/http/handlers/cp/entries.rs`, `src/http/handlers/cp/taxonomies.rs`, `resources/js/pages/Entries/Index.tsx`, `resources/js/pages/Taxonomies/Index.tsx`, `resources/js/components/studio/DataTable.tsx`, `resources/js/components/studio/StatusChip.tsx`
  - **Paraframe Frames:** `frame:h1pbrhercc` (Articles: 2 selected), `frame:0xc39yyjq9` (Articles: dark), `frame:t4xyd8cb6u` (Articles: no results), `frame:nxjwh9dlsu` (Newsletters: empty collection), `frame:vlfusm5nsn` (Articles: delete confirm), `frame:mnb9dpq99o` (Articles: mobile, 390×844), `frame:783sqr249r` (Tags: taxonomy terms)
  - **Steps:**
    1. Implement `GET /cp/collections/{handle}` and `GET /cp/taxonomies/{handle}` returning paginated entries/terms via `EntryQuery` + Inertia partial reload support (`only: ['entries', 'filters']`) for search, status filter, blueprint filter, sort column/dir, and page.
    2. Implement `POST /cp/collections/{handle}/bulk` supporting bulk publish, unpublish (draft), and delete (with backlink warning summary + `480px` confirmation dialog matching `frame:vlfusm5nsn`).
    3. Build `DataTable.tsx` on `@tanstack/react-table` with compact 36px (`--row-height-compact`) density (stacked rows on mobile `<1024px` matching `frame:mnb9dpq99o`), clean empty & no-results states (`frame:nxjwh9dlsu`, `frame:t4xyd8cb6u`), sticky bulk-action bar (`z-35`), Craft-inspired `StatusChip` (always icon/dot + label: Published emerald check-circle, Draft amber dashed-circle, In Review amber eye, Scheduled indigo clock, plus Violet `MCP Draft` pill when last edited via MCP), and instant search/filter query syncing via Inertia `router.get(..., { only: ['entries', 'filters'], preserveState: true, preserveScroll: true, replace: true })`.
  - **Verification:** `cargo test --test cp_entries_index` tests pagination, filtering, and bulk status updates; `npm run build` compiles with zero type errors.

- [x] **T4.6 — Build Dynamic Blueprint-to-Form Renderer (Sections/Tabs, Conditional `show_when`, Error Mapping)**
  - **Depends on:** R4.1, T1.3, T1.4, T4.2
  - **Files:** `resources/js/types/blueprint.ts`, `resources/js/lib/conditions.ts`, `resources/js/lib/blueprintResolver.ts`, `resources/js/components/fields/BlueprintForm.tsx`, `resources/js/components/fields/FieldRenderer.tsx`, `resources/js/pages/Entries/Edit.tsx`
  - **Paraframe Frames:** `frame:8b0s8m1xx1` (Entry Editor: focus mode), `frame:dgj56fw6qs` (Entry Editor: validation errors), `frame:f5i469orqq` (Entry Editor: SEO tab), `frame:mi2f83c8z3` (Entry Editor: leave with unsaved changes), `frame:av7yt46j02` (Entry Editor: mobile, Details sheet, 390×844)
  - **Steps:**
    1. Mirror Rust's `ConditionExpr::evaluate_in` (all 7 variants, two-scope `root` vs `local`, strict non-coercive `isTruthy` where `"0"` and `"false"` are `true`) in `resources/js/lib/conditions.ts` per `R4.1 §3.5`.
    2. Build `BlueprintForm.tsx` rendering Main sections as clean horizontal Tabs (with per-tab error count badges when >1 section, matching `frame:dgj56fw6qs` & `frame:f5i469orqq`) and Sidebar sections in the collapsible 336px (`--inspector-width`) right Meta Inspector drawer (and bottom "Details" sheet below `1024px` matching `frame:av7yt46j02`), respecting each field's `width` (`25`/`33`/`50`/`66`/`75`/`100`) on a 12-column grid.
    3. Implement `createBlueprintAjvResolver` in `resources/js/lib/blueprintResolver.ts` directly on `ajv/dist/2020` + `ajv-formats` (**without** `@hookform/resolvers`, per `R4.1 §3.2–3.3`: `allowUnionTypes: true`, `strictTypes: false`, explicit `ajv.addKeyword` for the 5 `x-stoke-*` keywords, recursive hidden-field pruning, cleared optional `"" -> null` normalization, and `x-stoke-conditional-required` checks), submitting via Inertia `router.put(..., { preserveScroll: true, preserveState: true })` and hydrating dot-path server errors (`data.blocks.1.cta_url`, `data.body.2.values.heading`) via `applyServerErrorsToForm`.
    4. Implement the Ghost-inspired `68ch` (`--editor-prose-max`) editorial canvas with focus mode (`frame:8b0s8m1xx1`), borderless display `title` textarea (`Enter` focuses first content field), sticky save bar with dirty-state indicator, `Cmd+S` `SaveScopeRegistry` registration, and dual `beforeunload` + `router.on('before')` unsaved-changes confirmation dialog (`frame:mi2f83c8z3`, `R4.1 §5.3–5.4`).
  - **Verification:** Vitest unit tests verify conditional field visibility toggling (including two-scope `root.*` & strict truthiness), Draft 2020-12 `Ajv2020` resolver with `x-stoke-*` keywords, 12-column width grid rendering, and nested server error display on exact fields.

- [x] **T4.7 — Implement Core Scalar & Relational Field Components (Element Cards, Chips & Slideout Editor)**
  - **Depends on:** T4.6
  - **Files:** `resources/js/components/fields/TextField.tsx`, `resources/js/components/fields/TextareaField.tsx`, `resources/js/components/fields/MarkdownField.tsx`, `resources/js/components/fields/SlugField.tsx`, `resources/js/components/fields/NumberField.tsx`, `resources/js/components/fields/ToggleField.tsx`, `resources/js/components/fields/SelectField.tsx`, `resources/js/components/fields/CheckboxesField.tsx`, `resources/js/components/fields/DateField.tsx`, `resources/js/components/fields/LinkField.tsx`, `resources/js/components/fields/CodeField.tsx`, `resources/js/components/fields/ColorField.tsx`, `resources/js/components/fields/GroupField.tsx`, `resources/js/components/fields/EntriesRelationField.tsx`, `resources/js/components/fields/TermsRelationField.tsx`, `resources/js/components/studio/ElementCard.tsx`, `resources/js/components/studio/ElementChip.tsx`, `resources/js/components/studio/SlideoutStackContext.tsx`, `resources/js/components/studio/SlideoutDrawer.tsx`
  - **Paraframe Frames:** `frame:0p7l0g5tgw` (Entry Editor: Author slideout, dark), `frame:e4tn6n57td` (Entry Editor: stacked slideouts)
  - **Steps:**
    1. Build all 15 non-block/non-asset field components adhering strictly to our 1:1 Fieldtype-to-UI mapping in Section 5 and consuming only Layer 2/3 CSS tokens.
    2. Build Craft 5-inspired `ElementChip` (colored icon badge + status dot + title + quick menu) and `ElementCard` (thumbnail + title + slug + excerpt) used by `EntriesRelationField` and `TermsRelationField`.
    3. Build `SlideoutStackContext.tsx` and `SlideoutDrawer.tsx` per `R4.1 §2.2 & §5.2` matching `frame:0p7l0g5tgw` & `frame:e4tn6n57td` (max nesting depth `3`, `24px` left offset per stacked layer with underlying layer dimmed, z-index ladder `50/51/55 + d*20`, inner `StudioPortalProvider` + `data-stoke-floating-overlay` outside-event guards + 4-tier `Escape` chain, per-layer unsaved-changes `AlertDialog`, and `Cmd+S` save priority `10 + depth`), allowing editors to click "Edit in Slideout" on any related `ElementChip` to fetch and save via JSON endpoint (`Accept: application/json`) without leaving the parent editor.
  - **Verification:** Vitest component tests cover all 15 field components (keyboard interaction, validation states, `SlugField` auto-sync/lock, and Slideout open/nested-stack/unsaved-guard/save cycle).

- [x] **T4.8 — Build Ghost-Inspired TipTap Rich Text & Aesop Block Editor (Slash Commands, Inline Sets, Drag-Drop Upload)**
  - **Depends on:** R4.1, T4.6, T4.7
  - **Files:** `resources/js/lib/aesopCodec.ts`, `resources/js/components/editor/AesopEditor.tsx`, `resources/js/components/editor/SlashCommandMenu.tsx`, `resources/js/components/editor/BubbleToolbar.tsx`, `resources/js/components/editor/AesopSetNodeView.tsx`, `resources/js/components/fields/AesopField.tsx`
  - **Paraframe Frames:** `frame:md5jaw9bkw` (Entry Editor: Aesop block + slash menu), `frame:5tkgplaq8s` (Entry Editor: text selection toolbar)
  - **Steps:**
    1. Configure TipTap v3 (`@tiptap/*@^3.35.1` lockstep + `@floating-ui/dom` + `lowlight` + `ulid`, per `R4.1 §0 & §1.2`) with `StarterKit` (v3 bundles `Link` & `Underline`; disable `codeBlock`), `@tiptap/extension-image`, `TableKit` (`@tiptap/extension-table`), `Placeholder` (`@tiptap/extensions`), `CodeBlockLowlight`, `shouldRerenderOnTransaction: false`, and custom `stokeSet` (`atom: true`, `isolating: true`, `stopEvent` + `ignoreMutation: () => true`, `getPos()` `undefined` guard) backed by `ReactNodeViewRenderer` (`AesopSetNodeView.tsx`) rendering Blueprint-allowed Block Schemas via `FieldRenderer` with nested error plumbing at `${fieldPath}.${aesopIndex}.values.${handle}`.
    2. Build `SlashCommandMenu.tsx` (`/` trigger via `@tiptap/suggestion` + `@floating-ui/dom` mounted in `useStudioPortalContainer()` with `data-stoke-floating-overlay` and `onMouseDown` preventDefault per `R4.1 §2.2`, matching `frame:md5jaw9bkw`) with fuzzy search across prose formatting, images, tables, and Blueprint inline block sets.
    3. Build `BubbleToolbar.tsx` using `BubbleMenu` from `@tiptap/react/menus` + `useEditorState` floating cleanly over text selections (Bold, Italic, Code, Link, Heading level, matching `frame:5tkgplaq8s`).
    4. Support drag-and-drop & paste image uploads directly into the editor canvas (uploading to `/cp/assets/upload` with inline skeleton progress).
    5. Implement `aesopNodesToTiptapDoc` and `tiptapDocToAesopNodes` in `resources/js/lib/aesopCodec.ts` per `R4.1 §1.3–1.4` (one `AesopNode::Prose` per top-level block, legacy `doc` unwrap, empty doc <-> `[]`).
  - **Verification:** Vitest + JSDOM tests verify `R4.1 §1.4` Fixtures A–C lossless round-trip, slash-command insertion of an inline `callout` set (including inside a `SlideoutDrawer` portal), and bubble toolbar formatting commands.

- [x] **T4.9 — Build Replicator Block Builder & Hierarchical Navigation/Page Tree Editor (`@dnd-kit`)**
  - **Depends on:** R4.1, T4.6, T4.7
  - **Files:** `resources/js/lib/treeDnd.ts`, `resources/js/components/editor/ReplicatorBuilder.tsx`, `resources/js/components/fields/ReplicatorField.tsx`, `resources/js/components/editor/TreeBuilder.tsx`, `resources/js/pages/Navigations/Edit.tsx`, `src/http/handlers/cp/navigations.rs`
  - **Paraframe Frames:** `frame:xlnvbstl6m` (Pages: page builder), `frame:x2r5ryqpcs` (Main Navigation: dragging item), `frame:zg3jqx80rk` (Pages: structured tree)
  - **Steps:**
    1. Build `ReplicatorBuilder.tsx` (matching `frame:xlnvbstl6m`) with `@dnd-kit/sortable` supporting smooth vertical drag reordering (`<DragOverlay>` in `useStudioPortalContainer()`), keyboard drag accessibility + `aria-live` announcements, between-block `+ Add Block` popover listing allowed `blocks/` schemas, collapse/expand individual or all blocks, duplicate block, and enable/disable toggle (preserving flattened `ReplicatorBlock` wire shape vs nested `AesopNode::Set.values`, per `R4.1 §1.1`).
    2. Implement `resources/js/lib/treeDnd.ts` and `TreeBuilder.tsx` (matching `frame:x2r5ryqpcs` & `frame:zg3jqx80rk`) using the unified `@dnd-kit` flattened-tree projection algorithm locked in `R4.1 §4.4–4.5` (`flattenTree`, `removeChildrenOf` cycle guard, `getSubtreeHeight` + `minDepth > maxDepth` drop-abort guard, `buildTree`, `MeasuringStrategy.Always`, plus WAI-ARIA `role="tree"` `Alt+Arrow` keyboard reducers & `aria-live` announcements) for both **Navigation Menus** (`content/trees/navigations/*.yaml`) and **Structured Collection Page Trees** (`content/trees/collections/*.yaml`).
    3. Wire `PUT /cp/navigations/{handle}` and `PUT /cp/collections/{handle}/tree` to atomically update tree YAML files and recompute nested entry URIs.
  - **Verification:** `cargo test --test cp_trees` verifies saving nested navigation & page trees updates entry URIs accurately; Vitest tests `treeDnd.ts` projection/cycle/maxDepth clamping + keyboard reducers and Replicator block add/reorder/duplicate/disable transitions.

- [x] **T4.10 — Build Asset Manager, Visual Media Picker Modal & Interactive Focal Point Editor**
  - **Depends on:** T2.5, T2.6, T4.2
  - **Files:** `src/http/handlers/cp/assets.rs`, `resources/js/pages/Assets/Index.tsx`, `resources/js/components/media/MediaPickerModal.tsx`, `resources/js/components/media/FocalPointEditor.tsx`, `resources/js/components/fields/AssetField.tsx`
  - **Paraframe Frames:** `frame:bkceokbkna` (Assets: grid), `frame:0etazl1bjs` (Assets: uploading), `frame:7fnqylbs1z` (Media picker: insert image), `frame:su27jj6i0z` (Asset: focal point, light)
  - **Steps:**
    1. Implement CP asset endpoints: `GET /cp/assets` (folder browsing, MIME filter, search), `POST /cp/assets/upload` (multipart upload with validation), `PUT /cp/assets/meta` (updates `.meta/*.yaml` alt/caption/focal_point), and `DELETE /cp/assets` (with backlink warning).
    2. Build `Assets/Index.tsx` (`frame:bkceokbkna`, `frame:0etazl1bjs`) and reusable `MediaPickerModal.tsx` (`frame:7fnqylbs1z`) with drag-drop upload zone, grid/list toggle, folder breadcrumbs, and instant thumbnail rendering via `/img/thumb/...`.
    3. Build `FocalPointEditor.tsx` inside a Slideout Drawer (`frame:su27jj6i0z`) letting editors click/drag a crosshair over the image while previewing live 16:9, 1:1, and 4:5 focal-cropped frames.
    4. Wire `AssetField.tsx` supporting single or multi-asset sortable cards.
  - **Verification:** `cargo test --test cp_assets` uploads a test PNG, edits focal point + alt text, verifies `.meta/*.yaml` write, and renders `/img/thumb/...`; `npm run build` passes cleanly.

- [x] **T4.11 — Build Blueprint Visual Builder, Globals Editor & Brand Settings UI**
  - **Depends on:** T1.2, T1.4, T4.6, T4.9
  - **Files:** `src/http/handlers/cp/blueprints.rs`, `src/http/handlers/cp/globals.rs`, `src/http/handlers/cp/settings.rs`, `resources/js/pages/Blueprints/Index.tsx`, `resources/js/pages/Blueprints/Edit.tsx`, `resources/js/pages/Globals/Edit.tsx`, `resources/js/pages/Settings/Index.tsx`
  - **Paraframe Frames:** `frame:5xi7t3ggne` (Blueprints: index), `frame:sjkdrretbj` (Blueprint: builder), `frame:ur53ra5f86` (Blueprint: YAML preview), `frame:g1zk4a6erw` (Globals: Site settings), `frame:sct0gptdt2` (Settings: general)
  - **Steps:**
    1. Build `Blueprints/Index.tsx` (`frame:5xi7t3ggne`) and `Blueprints/Edit.tsx` (`frame:sjkdrretbj`, `frame:ur53ra5f86`) enabling visual drag-and-drop creation of Sections, Field imports (`import: seo`), and all 18 fieldtypes with live YAML & compiled JSON Schema preview tabs.
    2. Implement `PUT /cp/blueprints/{namespace}/{handle}` validating the Blueprint AST before atomic YAML write and immediate `ContentStore` reload.
    3. Build `Globals/Edit.tsx` (`frame:g1zk4a6erw`) reusing `BlueprintForm.tsx` for editing `content/globals/*.yaml`, and `Settings/Index.tsx` (`frame:sct0gptdt2`) for inspecting brand configuration, sites, image presets, and running on-demand `Validate Project` / `Rebuild FTS5 Index`.
  - **Verification:** `cargo test --test cp_blueprints_globals` verifies Blueprint visual save round-trips cleanly to YAML and immediately exposes updated fields in `Entries/Edit`.

---

### Phase 5: Split-Screen Live Preview (Reverb), Durable Workflows, Git & Polish (9 Tasks: 1 Research + 8 Build)

> **Paraframe Design-First Gate:** Applies to all Phase 5 UI tasks (`T5.2`–`T5.8`). The frames listed under each task are its designs on board **`Stoke`** (`01ma4hp9c1xcnp1pqp8j3hbcac`); every task's main screens are designed. These smaller states have no frame and follow existing patterns: `T5.2` Tablet/Mobile preview widths, `T5.5` Unified diff view, `T5.6` nothing to commit and failed commit, `T5.7` empty AI Inbox and the confirmations for Reject & discard and revoking a token. For any other screen, modal, drawer, or UI state not yet on Paraframe, **pause before coding that UI** and provide a copy-pasteable Paraframe prompt first.

- [x] **R5.1 — [Research] Spike Reverb Auth + `Idiomorph` Live Preview, Workflow Cancellation/Signals & `gix` Write Boundaries**
  - **Depends on:** R0.1, T4.6
  - **Files:** `docs/research/R5.1_realtime_workflows_git_spike.md`
  - **Steps:**
    1. Verify Laravel Rust Reverb (`laravel reverb:start`) Pusher protocol handshake, private/presence channel HMAC auth response format, and **Idiomorph** (`Idiomorph.morph`) inside `/cp/preview/{token}` for flicker-free DOM morphing (preserving scroll position, CSS transitions, and media state vs iframe reload fallback).
    2. Verify exact `laravel::workflow` behavior when cancelling or rescheduling an active sleeping `ScheduledPublishWorkflow` (e.g., an editor moves a scheduled post to next week or reverts to draft while `run.sleep(...)` is pending—design generation/nonce guard if workflow cancellation is not natively exposed in `0.1.x`).
    3. Audit `gix` (Gitoxide) current crate capabilities for status/diff/log vs safe `git` CLI invocation (`GIT_TERMINAL_PROMPT=0`, `--` path guards) for commits, plus concurrent `index.lock` retry handling.
  - **Verification:** `docs/research/R5.1_realtime_workflows_git_spike.md` documents verified Reverb auth contracts, the Idiomorph iframe morph bridge, the workflow reschedule guard pattern, and the `gix`/CLI boundary.

- [x] **T5.1 — Configure Laravel Reverb WebSocket Server, Echo Client & Private/Presence Channels**
  - **Depends on:** T0.2, R5.1, T4.3
  - **Files:** `src/routes/channels.rs`, `src/events/preview.rs`, `src/events/entry.rs`, `src/events/mcp.rs`, `resources/js/lib/echo.ts`
  - **Steps:**
    1. Define `#[event(broadcast(...))]` structs: `PreviewUpdated` (private `cp.preview.{token}`), `EntrySaved` (private `cp.collection.{handle}`), `McpActionLogged` (private `cp.ai.inbox`), and `EditorialReviewUpdated` (private `cp.ai.inbox`).
    2. Register channel authorization callbacks in `src/routes/channels.rs` verifying `Authenticated<User>` and collection permissions for private and presence (`cp.entry.{collection}.{id}`) channels per `R5.1`.
    3. Initialize `resources/js/lib/echo.ts` with `laravel-echo` + `pusher-js` pointing at the Laravel Rust Reverb host/port from env vars, gracefully degrading to HTTP polling when Reverb is disabled in minimal single-process deployments.
  - **Verification:** `cargo test --test channels_auth` verifies authorized channel subscriptions pass and unauthorized users receive 403; Echo client builds cleanly with zero TS errors.

- [x] **T5.2 — Build Split-Screen Live Preview Engine (Transient Draft Overlay, `Idiomorph` DOM Morph, Device Viewports)**
  - **Depends on:** T2.4, R5.1, T4.6, T5.1
  - **Files:** `src/http/handlers/cp/preview.rs`, `src/services/preview_store.rs`, `resources/js/layouts/SplitPreviewLayout.tsx`, `resources/js/components/studio/LivePreviewPane.tsx`
  - **Paraframe Frames:** `frame:x3jnuw562v` (Entry Editor: split live preview, Desktop viewport), `frame:7fnm3b0owy` (Entry Editor: split preview, render error), `frame:0pw8gcnwuv` (Entry Editor: split preview, reconnecting)
  - **Steps:**
    1. Implement `PreviewStore` (TTL-evicting in-memory `DashMap<String, PreviewSnapshot>`) storing transient rendered HTML + validation warnings per editor session token without touching disk.
    2. Implement `POST /cp/preview/{token}` accepting unsaved form JSON, merging it as an overlay onto `Arc<ContentGraph>`, rendering MiniJinja in memory, caching the result, and broadcasting `PreviewUpdated { token, version, render_us }` via Reverb.
    3. Implement `GET /cp/preview/{token}` returning the rendered HTML with CSP `frame-ancestors 'self'`, and wire `LivePreviewPane.tsx` to apply updates via **Idiomorph** (`Idiomorph.morph(doc.documentElement, html)` per `R5.1`) for zero-flicker scroll-preserving updates (with full-reload fallback on layout change).
    4. Build `SplitPreviewLayout.tsx` using `react-resizable-panels` with debounced (150ms) preview pushes, Desktop/Tablet/Mobile viewport toggles, latency readout, and open-in-new-tab button.
    5. Degraded states: on a render error keep the last working preview visible (marked stale) with the template, line, and message; when Reverb drops, show `Reconnecting…` and fall back to 1,500 ms polling per `R5.1`.
  - **Verification:** `cargo test --test live_preview` pushes unsaved title/block changes to `/cp/preview/{token}` and asserts rendered HTML reflects draft edits while the underlying `.md` file on disk remains untouched.

- [x] **T5.3 — Implement Multi-User Entry Presence Indicators & Optimistic Concurrency / Soft Locking**
  - **Depends on:** T1.7, T5.1
  - **Files:** `resources/js/hooks/useEntryPresence.ts`, `resources/js/components/studio/PresenceBanner.tsx`, `src/http/handlers/cp/entries.rs`
  - **Paraframe Frames:** `frame:5gdd8s0umz` (Entry Editor: presence, 409 conflict), `frame:o2iajxn4qe` (Entry Editor: conflict, field review)
  - **Steps:**
    1. Join Reverb presence channel `cp.entry.{collection}.{id}` upon mounting `Entries/Edit.tsx` to display live avatar stacks of co-editors viewing or editing the same entry.
    2. Enforce `If-Match` / `expected_etag` (BLAKE3 `content_hash`) on `PUT /cp/collections/{handle}/entries/{id}` returning HTTP `409 Conflict` with latest remote data when another user or MCP agent updated the file concurrently.
    3. Render a non-destructive conflict resolution modal in `Entries/Edit.tsx` offering **Reload & Review** (primary: load the latest and keep the editor's unsaved changes to go through field by field), **Reload Latest** (discard unsaved changes and load the file on disk), **View Field Diff**, or **Overwrite with My Version**.
    4. Build the field review drawer opened by **Reload & Review**: each differing field is decided with **Keep mine** or **Use latest**, nothing is saved until every field is decided, and **Save merged version** saves against the latest ETag. **View Field Diff** opens the same drawer read-only.
  - **Verification:** `cargo test --test optimistic_locking` simulates two concurrent editors saving with stale ETags and verifies HTTP 409 response + payload integrity.

- [x] **T5.4 — Implement Durable Editorial Approval & Scheduled Publishing Workflows (`laravel::workflow`)**
  - **Depends on:** T0.2, T0.4, R5.1, T1.7, T5.1
  - **Files:** `src/workflows/scheduled_publish.rs`, `src/workflows/editorial_approval.rs`, `src/http/handlers/cp/workflows.rs`, `resources/js/components/studio/PublishPopover.tsx`
  - **Paraframe Frames:** `frame:bplwonqujf` (Entry Editor: publish popover, schedule), `frame:qiawk7eah0` (Entry Editor: publish popover, review), `frame:u23ae2d2bi` (Entry Editor: publish popover, scheduled), `frame:gsalcuvja8` (Entry Editor: review, request changes)
  - **Steps:**
    1. Implement `ScheduledPublishWorkflow` (`#[workflow]`) taking `(entry_id, publish_at, schedule_nonce)`: executes `run.sleep(until_publish_at).await?`, then `run.step("publish_entry", ...)` verifying `schedule_nonce` still matches (safely no-oping cancelled/rescheduled runs per `R5.1`) before atomically flipping status to `Published`, emitting webhooks, and invalidating cache.
    2. Implement `EditorialApprovalWorkflow` (`#[workflow]`) creating an `editorial_reviews` record, notifying reviewers via Reverb/mail, pausing durably until approved/rejected via `POST /cp/reviews/{id}/decide` (using the `src/compat/workflow.rs` bridge from T0.2/R5.1), and automatically publishing or returning to draft with reviewer feedback.
    3. Build Ghost-inspired `PublishPopover.tsx` in the editor top bar offering **Publish Now**, **Schedule for Later** (date/time picker), **Submit for Review** (reviewer picker + optional one-line note), and a last option that depends on the entry's status: **Keep as draft** when it is already a Draft, **Revert to draft** otherwise (In Review, Scheduled, Published). On a Scheduled entry the schedule option becomes **Change schedule** (reschedules with a new `schedule_nonce`) and **Revert to draft** cancels the schedule.
    4. Build the reviewer's view in the Entry Editor: for the assigned reviewer, **Request changes** (feedback required; returns the entry to Draft and notifies the author) and **Approve & publish** replace the Publish button, with a review card in the Meta Inspector showing who asked, when, and their note.
  - **Verification:** `cargo test --test workflows_editorial` tests scheduled publish transition, rescheduled-nonce cancellation, and approval -> publish / reject -> draft state machines across simulated restarts.

- [x] **T5.5 — Build Drafts vs. Revisions Manager with Auto-Save & Side-by-Side Field Diffing**
  - **Depends on:** T0.4, T1.7, T4.6
  - **Files:** `src/http/handlers/cp/revisions.rs`, `resources/js/components/studio/RevisionsDrawer.tsx`, `resources/js/components/studio/FieldDiffViewer.tsx`
  - **Paraframe Frames:** `frame:gf41rk97bi` (Entry Editor: revisions, field diff), `frame:2pbre0d4qv` (Entry Editor: revisions, restore confirm)
  - **Steps:**
    1. Distinguish **Provisional Draft Auto-Saves** (debounced every 30s to `content/drafts/{id}.yaml` or DB scratchpad without polluting published files) from **Immutable Revisions** (snapshotted into `revisions` SQL table on every explicit save/publish).
    2. Implement `GET /cp/entries/{id}/revisions` and `POST /cp/entries/{id}/revisions/{rev_id}/restore`.
    3. Build `RevisionsDrawer.tsx` and `FieldDiffViewer.tsx` (using `diff` library) displaying clean per-field side-by-side/unified visual diffs and revision restore behind a confirmation dialog.
    4. Restore rules: restoring brings back the revision's content only and keeps the entry's current status and publish date; it is saved as a new immutable revision (no snapshot is deleted) and replaces any provisional auto-save. The dialog warns when an auto-save will be replaced and, on a Published entry, that the change goes live immediately.
  - **Verification:** `cargo test --test revisions` saves 3 sequential entry edits, asserts 3 immutable snapshots exist, and restores revision #1 cleanly with deterministic YAML output.

- [x] **T5.6 — Build Git Integration Crate (`stoke-git`) & CP Git Status / Diff / Commit Viewer**
  - **Depends on:** T0.3, T0.5, R5.1, T4.2
  - **Files:** `crates/stoke-git/Cargo.toml`, `crates/stoke-git/src/lib.rs`, `crates/stoke-git/src/repo.rs`, `src/http/handlers/cp/git.rs`, `resources/js/pages/Git/Index.tsx`
  - **Paraframe Frames:** `frame:up1fxjped7` (Git: changes)
  - **Steps:**
    1. Implement `GitService` following the `gix`/CLI boundary verified in `R5.1`: `gix` (Gitoxide) for high-speed read operations (branch, status, commit history, file diffs) paired with safe non-interactive `git` commit/stage execution (`GIT_TERMINAL_PROMPT=0`, `--` path separator, explicit allowlist under `content/`, `blueprints/`, `fieldsets/`, `blocks/`, `templates/`, `config/`—never staging `.env` or `storage/stoke.sqlite`).
    2. Support optional `git.auto_commit: true` in `config/stoke.yaml` with configurable author attribution (`Editor Name <editor@site.com>` or `Stoke MCP Agent <mcp@stoke.local>`) and bounded `index.lock` retry.
    3. Build `Git/Index.tsx` Inertia page showing modified flat files, tokenized diff viewer, commit message box, commit button, and recent commit log (loaded via `inertia::defer` so navigation is instant).
  - **Verification:** `cargo test -p stoke-git` initializes a temp Git repo, modifies content files, asserts accurate status/diff output, commits cleanly, and rejects attempts to stage `.env`.

- [x] **T5.7 — Build AI / MCP Activity Log, Token Manager & Draft Approval Inbox in Control Panel**
  - **Depends on:** T3.5, T3.6, T5.1, T5.4, T5.5
  - **Files:** `src/http/handlers/cp/ai_inbox.rs`, `resources/js/pages/AiInbox/Index.tsx`, `resources/js/pages/Settings/Tokens.tsx`
  - **Paraframe Frames:** `frame:1f1inwko08` (AI / MCP Inbox: dark), `frame:g9a0kmamko` (Settings: MCP tokens), `frame:2k6d5bpipq` (Settings: create token), `frame:0ng9zwo0tn` (Settings: token created)
  - **Steps:**
    1. Build `AiInbox/Index.tsx` using Inertia `.live(on: McpActionLogged)` so every MCP tool call and AI-authored draft appears in real time with the signature AI Violet indicator (`--status-ai`).
    2. Show field-level visual diff (reusing `FieldDiffViewer.tsx`) and one-click **Approve & Publish**, **Open in Editor**, or **Reject & Discard** actions for entries held by the Draft-Only Agent Policy.
    3. Build `Settings/Tokens.tsx` allowing admins to mint, scope (`mcp:read`, `mcp:write`, `mcp:schema`, `mcp:publish`), toggle `draft_only`, copy once, and revoke Streamable HTTP MCP Personal Access Tokens, plus display copyable `.mcp.json` / remote client snippets.
  - **Verification:** `cargo test --test cp_ai_inbox` simulates an MCP Streamable HTTP `upsert_entry` under `draft_only_policy`, verifies it lands in `AiInbox`, approves it via `POST /cp/ai/reviews/{id}/approve`, and confirms the public route returns 200 OK.

- [x] **T5.8 — Implement Multi-Site Localization UI, Entry Lineage Sync & Fallback Indicators**
  - **Depends on:** T1.9, T4.6, T4.5
  - **Files:** `src/http/handlers/cp/sites.rs`, `resources/js/components/studio/SiteSwitcher.tsx`, `resources/js/components/studio/LocalizationPanel.tsx`
  - **Paraframe Frames:** `frame:1wo4w6opw7` (Entry Editor: French localization), `frame:026ak1gury` (Entry Editor: review translation changes)
  - **Steps:**
    1. Add `POST /cp/entries/{id}/localize/{target_site}` creating a linked translation entry sharing `origin_id`, copying non-localizable fields automatically while flagging `localizable: true` fields for translation.
    2. Build `SiteSwitcher.tsx` in the top bar and `LocalizationPanel.tsx` inside the Entry Meta Inspector displaying translation status badges (`Translated`, `Missing`, `Outdated vs. Origin`) per configured site.
    3. Visually badge inherited non-localizable fields in `BlueprintForm.tsx` with a subtle link icon indicating sync from the origin site.
    4. Sync rules: non-localizable fields inherit from the origin automatically; syncing never overwrites a localizable (translated) field. When a localizable field changes on the origin, mark that field `Outdated` in each localization and offer **Review changes**, which shows what changed on the origin beside the editable translation and leaves it as it is. A field stays `Outdated` until the translator marks it up to date.
  - **Verification:** `cargo test --test multisite` creates an `en` origin entry, localizes to `fr`, updates a non-localizable field on `en`, and asserts `fr` inherits/syncs properly while `/fr/...` resolves with `hreflang` alternates.

---

### Phase 6: End-to-End Agent Benchmark, Security Hardening & Production Readiness (6 Tasks: 1 Research + 5 Build)

- [x] **R6.1 — [Research] CMS Adversarial Threat Model & AI Agent Benchmark Scoring Rubric**
  - **Depends on:** T3.8, T5.7
  - **Files:** `docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md`
  - **Steps:**
    1. Compile a concrete CMS-specific threat matrix covering: MiniJinja SSTI / recursion / filter escapes, SVG XSS in uploaded media, SSRF via outgoing webhooks targeting loopback/RFC1918/cloud metadata (`169.254.169.254`), DNS rebinding on `/mcp`, YAML anchor/billion-laughs bombs, image decompression bombs (pixel-count caps before decoding), and ETag/CSRF/RBAC bypass vectors.
    2. Define the quantitative "Zero-to-Site" AI Agent Benchmark rubric: first-pass schema validity %, validation-error self-repair turn count, total MCP tool calls, tokens per generated page, broken-link/missing-alt rate, and HTML/SEO validity score—plus baseline prompt fixtures for running live agent evaluations.
  - **Verification:** `docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md` maps every threat vector to a concrete automated test assertion in `T6.1` and every benchmark metric to `T6.3`.

- [x] **T6.1 — Security Audit & Hardening Suite (Path Traversal, XSS, SVG/SSRF, DNS Rebinding, HMAC Media, MCP Scopes)**
  - **Depends on:** R6.1, T2.6, T3.6, T4.3, T5.6
  - **Files:** `tests/integration/security_suite.rs`, `src/http/middleware/security_headers.rs`
  - **Steps:**
    1. Write automated negative security tests covering every threat vector from `R6.1`: path traversal (`../../.env`, symlink escapes, null bytes) across `SafePath`, MCP tools, asset uploads, and template names; XSS payloads inside Markdown, Aesop JSON, MiniJinja variables, SVG uploads, and JSON-LD script blocks (`</script>` escaping); SSRF rejection in `WebhookDispatcher` (blocking `127.0.0.0/8`, `10.0.0.0/8`, `169.254.169.254`, `::1`); CSRF enforcement on `/cp/*` vs `Origin` DNS-rebinding defense on `/mcp`; YAML anchor bombs; HMAC signature tampering and oversized dimension/pixel-bomb DoS on `/img/*`; MIME spoofing; MCP PAT scope escalation and revoked-token rejection; and Git staging blocklist enforcement.
    2. Add strict security headers middleware (`X-Content-Type-Options: nosniff`, `Referrer-Policy`, `X-Frame-Options: SAMEORIGIN`, CSP with nonce on CP).
  - **Verification:** `cargo test --test security_suite` passes 100% of adversarial test cases with zero regressions.

- [x] **T6.2 — Performance Benchmarking Suite (Cold Boot, Read Throughput, MiniJinja p99, Image Pipeline, Memory)**
  - **Depends on:** T2.4, T2.6, T2.9
  - **Files:** `benches/content_engine.rs`, `scripts/bench_http.sh`, `docs/BENCHMARKS.md`
  - **Steps:**
    1. Generate a realistic 2,000-entry benchmark corpus (pages, dated articles, taxonomies, nested Replicator blocks, relations, globals).
    2. Implement Criterion benchmarks in `benches/content_engine.rs` measuring: full `ContentGraph::build` cold boot time, lock-free URI lookup + lazy `Object` Augmentation + MiniJinja SSR render latency (target: **p99 < 2 ms** uncached, **< 0.3 ms** HTML-cached), SQLite FTS5 search latency (target: **< 5 ms**), and `fast_image_resize` WebP/AVIF transform throughput.
    3. Record baseline metrics and RSS memory footprint in `docs/BENCHMARKS.md`.
  - **Verification:** `cargo bench --bench content_engine` runs cleanly and meets all target latency and memory budgets.

- [x] **T6.3 — Implement Automated "Zero-to-Site" AI Agent Benchmark Harness**
  - **Depends on:** R6.1, T3.7, T3.8, T5.7
  - **Files:** `tests/agent_benchmark/zero_to_site.rs`, `tests/agent_benchmark/prompts/studio_site.md`
  - **Steps:**
    1. Build an automated deterministic integration harness that spawns `stoke init` in an empty temp workspace, launches `stoke mcp` over `stdio`, and replays the complete 8-step "Zero-to-Site" MCP loop (Section 4) creating collections, global blocks, blueprints, entries, globals, navs, and MiniJinja templates.
    2. Assert programmatic acceptance criteria and emit the JSON scorecard defined in `R6.1`: `validate_project` returns `valid: true, error_count: 0`; `check_broken_links` returns `broken_links: [], missing_alt_images: []`; every public URI (`/`, `/work/...`, `/blog/...`, `/sitemap.xml`, `/robots.txt`, `/rss/articles.xml`) returns `200 OK` with valid `<title>`, Open Graph, JSON-LD, and zero SPA JS `<script>` tags.
    3. Document how to run the same prompt live against external coding agents (Claude Code, Cursor, Antigravity) to score first-pass success rate, self-repair turns, and token/tool efficiency.
  - **Verification:** `cargo test --test zero_to_site` passes end-to-end in under 10 seconds with zero errors or warnings.

- [x] **T6.4 — Add Static Site Export (`stoke build --static`) & Production Deployment Artifacts**
  - **Depends on:** T2.7, T2.8, T6.1
  - **Files:** `crates/stoke-templates/src/static_export.rs`, `src/routes/console.rs`, `Dockerfile`, `docker-compose.yml`, `docs/DEPLOYMENT.md`
  - **Steps:**
    1. Implement `stoke build --static --out dist/` crawling all published routes, `/sitemap.xml`, `/robots.txt`, `/rss/*.xml`, and pre-rendering every referenced `/img/*` derivative into a self-contained static directory deployable to Cloudflare Pages / Netlify / S3.
    2. Create a multi-stage `Dockerfile` (Node Vite build -> Rust `--release` build -> distroless/debian-slim runtime image < 50 MB) and `docker-compose.yml` (app + optional Postgres + Reverb).
    3. Document single-binary VPS deployment, Laravel Cloud deployment, and hybrid static-export + headless-CP workflows in `docs/DEPLOYMENT.md`.
  - **Verification:** `cargo test --test static_export` exports the starter site into a temp `dist/` directory and verifies all HTML files, sitemap, and transformed WebP images exist with zero broken relative links.

- [x] **T6.5 — Write Operator Docs, Starter Kit Templates & Release Readiness Checklist**
  - **Depends on:** T6.1, T6.2, T6.3, T6.4
  - **Files:** `README.md`, `docs/QUICKSTART.md`, `docs/BLUEPRINT_REFERENCE.md`, `docs/MCP_GUIDE.md`, `docs/DESIGN_SYSTEM.md`, `CHANGELOG.md`
  - **Steps:**
    1. Author concise, accurate documentation covering 5-minute quickstart (`stoke init` -> `laravel dev`), brand customization (`config/stoke.yaml`), Blueprint YAML reference, MiniJinja templating guide, MCP `stdio` + Streamable HTTP setup, and CP Design System extension.
    2. Verify every CLI flag, config key, and code snippet in docs against the compiled binary (`stoke --help`, `stoke validate --strict`).
    3. Run full workspace CI sweep (`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npx tsc --noEmit`, `npm run build`).
  - **Verification:** All Rust clippy lints, workspace unit/integration tests, TypeScript checks, and production Vite + Cargo release builds pass with zero warnings or errors.

---

### v0.2 Milestones: Visual Click-to-Edit Overlays in Split-Screen Live Preview

- [x] **V2.1 — Implement Visual Click-to-Edit Overlays, Bidirectional Editor ↔ Preview Sync & Floating `Details` Inspector Sheet**
  - **Depends on:** T5.2, T4.6, T4.8, T4.9, T3.7, T3.8
  - **Files:** `crates/stoke-templates/src/engine.rs`, `crates/stoke-templates/src/functions.rs`, `crates/stoke-templates/src/lazy_entry.rs`, `crates/stoke-templates/src/lib.rs`, `src/http/handlers/cp/preview.rs`, `crates/stoke-core/src/scaffold/templates.rs`, `resources/css/app.css`, `resources/js/lib/previewClickToEdit.ts`, `resources/js/components/studio/PreviewLinkContext.tsx`, `resources/js/components/studio/PreviewClickToEditOverlay.tsx`, `resources/js/components/studio/LivePreviewPane.tsx`, `resources/js/components/studio/ElementCard.tsx`, `resources/js/components/fields/FieldWrapper.tsx`, `resources/js/components/fields/GroupField.tsx`, `resources/js/components/fields/TermsRelationField.tsx`, `resources/js/components/editor/ReplicatorBuilder.tsx`, `resources/js/components/editor/AesopContext.tsx`, `resources/js/components/editor/AesopSetNodeView.tsx`, `resources/js/components/editor/AesopEditor.tsx`, `resources/js/pages/Entries/Edit.tsx`, `.agents/skills/stoke-templating/SKILL.md`, `.agents/skills/stoke-control-panel/SKILL.md`, `tests/integration/live_preview.rs`, `tests/integration/static_export.rs`, `resources/js/test/clickToEditPreview.test.tsx`
  - **Paraframe Frames:** `frame:br0qt008pt` (Click-to-edit overlays), `frame:2w7gt43uej` (Inspector field jump), `frame:kbaanixo7t` (No editable fields)
  - **Steps:**
    1. Added preview-only `RenderScope.visual_edit_markers: bool` (default `false`) enabled strictly in authenticated CP Live Preview renders (`src/http/handlers/cp/preview.rs`), ensuring zero `data-stoke-*` attributes ever leak into public SSR, `stoke build --static`, or MCP `render_route_preview`.
    2. Registered strict, HTML-escaped MiniJinja helpers `stoke_field(path, label=none)` and `stoke_block(block, field=none)` plus zero-wrapper-`<div>` automatic root-tag instrumentation in `render_blocks()` (preserving all 4 security layers and strict `PREVIEW_CSP_HEADER`).
    3. Built the Idiomorph-safe parent-hosted `PreviewClickToEditOverlay` layer with compact `Click to edit` toolbar toggle (`localStorage` + `Cmd+Shift+E`), dashed hover / solid selected coral outlines, dark Ink / white floating pills with smart flip-below placement, block quick actions (`↑`, `↓`, `EyeOff`) wired to both Replicator and TipTap/Aesop, and the dismissible two-line empty-template notice strip with `Copy helper`.
    4. Implemented bidirectional Editor ↔ Preview sync with 3px coral left edge accents, cross-tab switching, collapsed block auto-expand, and the floating 336px right-edge `Details` sheet (`Esc` close, zero backdrop dimming/blur) for sidebar/inspector fields.
    5. Updated `stoke init` starter templates and `.agents/skills/stoke-{templating,control-panel}/SKILL.md` (auto-embedded in `crates/stoke-core/src/scaffold/skills.rs`) and verified pixel parity across Light and Dark modes at `1440×900`.
  - **Verification:** `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck`, `npm run build`, and `npm test` (15 files, 106 tests) all pass cleanly with zero warnings.

- [x] **V2.2 — Taxonomy Management in the Control Panel & MCP (Index, Create, Settings, Term Slideout, Delete Guards)**
  - **Depends on:** T1.6, T3.3, T4.5, T4.6, T4.7
  - **Files:** `crates/stoke-core/src/store/`, `crates/stoke-mcp/src/tools/`, `src/http/handlers/cp/{taxonomies,taxonomy_settings,terms}.rs`, `src/routes/web.rs`, `resources/js/pages/Taxonomies/{List,Index}.tsx`, `resources/js/components/taxonomies/`, `resources/js/components/studio/RailSubmenu.tsx`, `tests/integration/cp_taxonomies.rs`, `e2e/taxonomies.spec.ts`
  - **Paraframe Frames:** `frame:piw1ezj7qo` (Index), `frame:hmsvpekphc` (Empty), `frame:lm573eacke` (Create dialog), `frame:hrkyy801wc` (Selection & row menu), `frame:2goa7uwck5` (Edit term), `frame:o0vp1lrtod` (Delete term in use), `frame:wzkjnvanfy` (Settings)
  - **Steps:**
    1. Keep every taxonomy and term rule in `stoke-core` (`save_taxonomy`, `delete_taxonomy`, `create_term`, `update_term`, `delete_terms`), so the Control Panel and MCP share them.
    2. Add the CP routes for the index, create, settings, term editor and bulk delete, with RBAC, ETags, Precognition and audit logging.
    3. Build the seven designed screens and the rail submenu.
    4. Add six MCP tools: `query_terms`, `get_term`, `create_taxonomy`, `delete_taxonomy`, `upsert_term`, `delete_term`.
  - **Verification:** `cargo test --test cp_taxonomies`, `cargo test -p stoke-core store::`, `cargo test -p stoke-mcp`, `npm run test:coverage` and `npx playwright test e2e/taxonomies.spec.ts` pass, along with the workspace quality gate.

- [x] **V2.3 — Protect Scheduled Entries from MCP Callers Without Publish Rights**
  - **Depends on:** T3.3, T5.4
  - **Files:** `crates/stoke-mcp/src/tools/authoring.rs`, `tests/integration/workflows_editorial.rs`, `docs/MCP_GUIDE.md`, `.agents/skills/`
  - **Steps:**
    1. Refuse `upsert_entry` and `delete_entry` on scheduled entries when the caller can't publish, as for published entries. Otherwise the scheduler publishes content nobody with publish rights approved. The same goes for entries that a published or scheduled translation inherits from.
    2. Downgrade status `scheduled` to `in_review` for these callers, as for `published`, so they can't revive a schedule left on an entry.
  - **Verification:** `cargo test -p stoke-mcp` covers the refusal under draft-only policy and without `mcp:publish`, and that callers with publish rights are unaffected.

- [x] **V2.4 — Refuse Saves the Loader Can't Read Back**
  - **Depends on:** T1.7, V2.2
  - **Files:** `crates/stoke-core/src/store/content_store.rs`, `crates/stoke-core/src/loader/`
  - **Steps:**
    1. Before writing, check entries, globals and navigations (and page trees and fieldsets, if affected) against the loader's own size, depth and item limits, reusing the check built for terms in V2.2.
    2. Return a validation error and leave the existing file unchanged.
  - **Verification:** `cargo test -p stoke-core store::` proves each save type refuses oversized, over-deep and over-long input, and that the project still reloads afterwards.

- [x] **V2.5 — Redesigned Focal Point Dialog, Image Details Panel & Server-Side Crop Image**
  - **Depends on:** T2.5, T2.6, T4.10
  - **Files:** `crates/stoke-media/src/{disk,transform,lib}.rs`, `src/http/handlers/cp/{assets,shared}.rs`, `src/routes/web.rs`, `resources/js/lib/{focalPoint,assetApi}.ts`, `resources/js/types/{media,inertia.d}.ts`, `resources/js/components/media/{FocalPointDialog,CropImageDialog,FocalCropPreview,AssetDetailsPanel,MediaPickerModal}.tsx`, `resources/js/components/fields/AssetField.tsx`, `resources/js/pages/Assets/Index.tsx`, `docs/DESIGN_SYSTEM.md`, `tests/integration/cp_assets.rs`, `resources/js/test/mediaComponents.test.tsx`, `e2e/assets.spec.ts`
  - **Paraframe Frames:** `frame:zg3mdsjdys` (Assets: details sidebar, focal point and crop), `frame:v759165x9i` (Assets: focal point dialog), `frame:fc2xwsrfng` (Assets: crop dialog, common size), `frame:pla8u0szce` (Assets: crop dialog, custom size), `frame:gsb97bg36e` (Pages: image field, details slideout), `frame:yum0w6hnzz` (Media picker: focal point and crop), `frame:01dtk1jhhz` (Mobile: focal point), `frame:gdbwehzl12` (Mobile: crop) — replaces `frame:su27jj6i0z`
  - **Steps:**
    1. Expose configured `media.presets` (`name`, `width`, `height`, `fit`) and limits in shared CP Inertia props, and record EXIF-oriented dimensions for raster assets.
    2. Add `ImageTransformer::crop_asset` (reusing `decode_raster_safe`, `resize_color_correct`, `encode_pixels`, EXIF orientation, and concurrency permits) and `POST /cp/assets/crop` with strict validation, never-enlarging bounds, collision-safe `MediaService::upload_new` numbering, metadata copy (excluding transcripts), focal-point projection, cache invalidation, audit logging, and Git auto-commit.
    3. Replace the legacy `FocalPointEditor` slideout with the focused `FocalPointDialog` (whole uncropped image canvas, `computeFocalCropRect`-accurate previews for site presets and common shapes, minimal `PUT /cp/assets/meta` payload) and add `CropImageDialog` (site presets, common sizes, lockable custom size, never-enlarge warnings, keyboard/touch/mouse crop controls, and mobile full-screen layouts).
    4. Move image details into the shared `AssetDetailsPanel` (Assets sidebar and 480px `AssetField` details slideout without Delete), add always-visible `Focal point` and `Crop` actions across Assets, Media Picker (with Credit editing), and `AssetField`, and verify stacked modal/slideout Escape and focus-return behavior.
  - **Verification:** `cargo test -p stoke-media`, `cargo test --test cp_assets`, `npm run typecheck && npm run test:coverage && npm run build`, `cargo build --bin stoke && npm run test:e2e`, plus the full workspace clippy/test gate and light/dark visual parity check against all 8 Paraframe frames.

---

### Phase 10: MCP Prompts, `update_asset_meta` & Durable Bulk AI Workflows (7 Tasks: 1 Research + 6 Build)

> **Paraframe Design-First Gate:** Applies to Phase 10 Control Panel UI updates (`T10.3`–`T10.6`). Pinned frames on board **`Stoke`** (`01ma4hp9c1xcnp1pqp8j3hbcac`): `frame:dcogwqss4l` (Assets: generate alt text modal), `frame:gwlp7turlq` (Entry Editor: SEO AI assistant), `frame:vwfyyoovh6` (AI / MCP Inbox: alt text tab & workflows strip), `frame:tkjr7j60pm` (AI / MCP Inbox: SEO metadata tab).

- [x] **R10.1 — [Research] MCP Prompts, `update_asset_meta` & Durable Bulk AI Workflows Spec**
  - **Depends on:** T3.5, T5.7, V2.5
  - **Files:** `docs/research/R10.1_mcp_prompts_and_durable_ai_batches_spec.md`
  - **Steps:**
    1. Audit `rmcp v3.15.0` `prompts/list`, `prompts/get`, `completion/complete`, and `ServerCapabilities` (`enable_prompts`, `enable_completions`) signatures, dynamic multi-project `ServerHandler::get_info` identity, and protocol compatibility across `stdio` and Streamable HTTP `/mcp`.
    2. Specify the pure-Rust `AssetMetaReviewSink` boundary, `update_asset_meta` fail-closed draft-only staging into `ai_proposals`, atomic `MediaService::update_meta_with_etag` optimistic concurrency, and new asset `stoke://` resources (`stoke://assets/missing-alt`, `stoke://assets/{path}/meta`).
    3. Define the 4 curated parameterized MCP prompts (`generate_alt_text`, `translate_missing_locales`, `fill_seo_metadata`, `editorial_audit`), prompt-injection delimiters (`<workspace_data>`), 48 KiB UTF-8 payload budgets, and argument completion rules.
    4. Specify the Wave 2 durable bulk AI workflows (`AiBulkAltTextWorkflow`, `AiBulkSeoMetaWorkflow`, bulk multi-site translation dispatch), per-item checkpointing, cooperative cancellation, and zero-key multi-project CP UX.
  - **Verification:** `docs/research/R10.1_mcp_prompts_and_durable_ai_batches_spec.md` is verified against compiled crate sources and unblocks `T10.1`–`T10.6`.

- [x] **T10.1 — Add `update_asset_meta` MCP Tool, `AssetMetaReviewSink`, Atomic Sidecar ETags & Asset `stoke://` Resources**
  - **Depends on:** R10.1, T2.5, T3.3, T3.5
  - **Files:** `crates/stoke-media/src/{disk,metadata,backlinks,lib}.rs`, `crates/stoke-mcp/src/{auth,server,resources}.rs`, `crates/stoke-mcp/src/tools/authoring.rs`, `src/services/mcp_sinks.rs`, `src/console/mcp.rs`, `src/http/handlers/cp/{ai_inbox,ai_proposals}.rs`, `resources/js/types/ai.ts`, `resources/js/pages/AiInbox/Index.tsx`, `tests/integration/{mcp_http_transport,cp_ai_inbox}.rs`
  - **Paraframe Frames:** `frame:vwfyyoovh6` (AI / MCP Inbox: alt text tab)
  - **Steps:**
    1. Add `MediaError::EtagMismatch` and atomic `MediaService::update_meta_with_etag` under `write_lock` (with zero-byte no-op preservation) plus single-pass `find_all_asset_backlinks`.
    2. Register the 25th MCP tool `update_asset_meta` (`mcp:write` + `mcp:publish` / draft-only staging via `AssetMetaReviewSink` / fail-closed when unconfigured) and wire `SqlAssetMetaReviewSink` into HTTP and CLI MCP servers.
    3. Add static resource `stoke://assets/missing-alt` (with sidecar `etag` and backlinks) and resource template `stoke://assets/{path}/meta` with strict path sanitization.
    4. Extend AI / MCP Inbox alt-text proposals to surface MCP metadata badges (`caption`, `credit`, `focalPoint`, `clear*`), support empty-alt approvals for non-alt/clear patches, skip non-alt patches safely during one-click `Approve all`, and enforce fail-closed RBAC on `mcp.tool.update_asset_meta` activity rows.
  - **Verification:** `cargo test -p stoke-media -p stoke-mcp`, `cargo test --test mcp_http_transport --test cp_ai_inbox`, and `npm run typecheck && npm test` pass with zero warnings.

- [x] **T10.2 — Implement Curated Parameterized MCP Prompts, Argument Completions & Dynamic Multi-Project Identity**
  - **Depends on:** R10.1, T10.1
  - **Files:** `crates/stoke-mcp/src/{prompts,server,lib}.rs`, `crates/stoke-core/src/scaffold/skills.rs`, `.agents/skills/*/SKILL.md`, `docs/MCP_GUIDE.md`, `tests/integration/{mcp_http_transport,skills_consistency}.rs`
  - **Steps:**
    1. Enable `prompts` and `completions` capabilities on `StokeMcpServer` and populate dynamic sanitized multi-project identity (`brand.name`, `format_site_display_url` stripping credentials/query/fragment and joining `url_prefix`) in `ServerHandler::get_info` and prompt headers.
    2. Implement all 4 parameterized MCP prompts (`generate_alt_text`, `translate_missing_locales`, `fill_seo_metadata`, `editorial_audit`) with `mcp:read` enforcement, `mcp.prompt.get` auditing, strict BCP-47 `locale` validation, `<workspace_data>` prompt-injection boundaries with `<`/`>` escaping, 48 KiB UTF-8 byte budgeting, O(N) lineage/backlink indexing on `spawn_blocking`, cached validation reports, and localized SEO detection.
    3. Implement sidecar-free `completion/complete` for prompt arguments (`collection`, `site`, `source_site`, `target_sites` CSV, `folder`, `entry_id`, `locale`, `style`, booleans) and `stoke://` resource templates.
    4. Document all 25 tools, 8 resources, and 4 prompts across `docs/MCP_GUIDE.md` and `.agents/skills/`.
  - **Verification:** `cargo test -p stoke-mcp`, `cargo test --test mcp_http_transport --test skills_consistency` pass cleanly with zero warnings.

- [x] **T10.3 — Implement Durable `AiBulkAltTextWorkflow` & Lift Bulk Alt-Text Ceiling to 50**
  - **Depends on:** R10.1, T10.1
  - **Files:** `src/workflows/ai_bulk_alt_text.rs`, `src/workflows/mod.rs`, `src/http/handlers/cp/{ai_actions,ai_inbox,ai_proposals,workflows}.rs`, `resources/js/components/media/GenerateAltTextDialog.tsx`, `resources/js/pages/AiInbox/Index.tsx`, `tests/integration/cp_ai_actions.rs`
  - **Paraframe Frames:** `frame:dcogwqss4l` (Assets: generate alt text modal), `frame:vwfyyoovh6` (AI / MCP Inbox: alt text tab & workflows strip)
  - **Steps:**
    1. Build `AiBulkAltTextWorkflow` (`stoke.ai_bulk_alt_text`, `queue = "ai"`) with per-item memoized steps (`item_{idx}`), daily token budget checks, failure isolation, live progress attributes, and Reverb `McpActionLogged` notifications.
    2. Migrate `POST /cp/api/ai/assets/alt-text/bulk` to dispatch durable workflow runs (up to 50 raster assets) with cooperative cancel/retry support and RBAC-scoped progress cards in `/cp/ai-inbox`.
    3. Update `GenerateAltTextDialog.tsx` to show the 50-asset durable batch flow and link directly to the live progress strip in `/cp/ai-inbox`.
  - **Verification:** `cargo test --test cp_ai_actions --test cp_ai_inbox` verifies 50-item batch dispatch, failure isolation, budget stop, cancellation, and live approval in `/cp/ai-inbox`.

- [x] **T10.4 — Implement Durable `AiBulkSeoMetaWorkflow` & Bulk SEO Generation Endpoint**
  - **Depends on:** R10.1, T10.3
  - **Files:** `src/workflows/ai_bulk_seo.rs`, `src/workflows/mod.rs`, `src/http/handlers/cp/{ai_actions,ai_inbox,ai_proposals,workflows}.rs`, `src/routes/web.rs`, `resources/js/pages/Entries/Index.tsx`, `resources/js/pages/AiInbox/Index.tsx`, `tests/integration/cp_ai_actions.rs`
  - **Paraframe Frames:** `frame:gwlp7turlq` (Entry Editor: SEO AI assistant), `frame:tkjr7j60pm` (AI / MCP Inbox: SEO metadata tab)
  - **Steps:**
    1. Build `AiBulkSeoMetaWorkflow` (`stoke.ai_bulk_seo`, `queue = "ai"`) staging per-entry `seo_metadata` proposals (`MAX_BULK_SEO_BATCH = 50`) without mutating live published entries until human approval.
    2. Add `POST /cp/api/ai/entries/{collection}/seo/bulk` guarded by `entries.edit:{collection}`, AI text capability, daily token budget, and per-user rate limit.
    3. Wire bulk SEO action into `Entries/Index.tsx` bulk bar and live workflow progress strip in `AiInbox/Index.tsx`.
  - **Verification:** `cargo test --test cp_ai_actions --test cp_ai_inbox` proves RBAC fail-closed behavior, staged proposals for published entries, and live progress/approval.

- [x] **T10.5 — Add Bulk Multi-Site Translation Dispatch Endpoint & Entries Index Integration**
  - **Depends on:** R10.1, T5.8, T10.4
  - **Files:** `src/http/handlers/cp/ai_actions.rs`, `src/routes/web.rs`, `resources/js/pages/Entries/Index.tsx`, `resources/js/components/studio/LocalizationPanel.tsx`, `tests/integration/cp_ai_actions.rs`
  - **Paraframe Frames:** `frame:vwfyyoovh6` (AI / MCP Inbox: active workflows strip)
  - **Steps:**
    1. Add `POST /cp/api/ai/entries/{collection}/translate/bulk` accepting up to 25 selected `entryIds`, resolving missing collection-allowed target sites, dispatching deduplicated `AiTranslateEntryWorkflow` runs (capped at 50 dispatches), and returning `202 Accepted`.
    2. Surface bulk translate action in `Entries/Index.tsx` for multi-site collections when AI translation is enabled.
  - **Verification:** `cargo test --test cp_ai_actions` confirms RBAC enforcement, deduplication, cap enforcement, and queued `in_review` translations.

- [x] **T10.6 — Multi-Project MCP Identity Snippets, Zero-Key Copy-Prompt UX & Phase 10 Verification Gate**
  - **Depends on:** T10.2, T10.3, T10.4, T10.5
  - **Files:** `src/http/handlers/cp/ai_inbox.rs`, `resources/js/components/media/GenerateAltTextDialog.tsx`, `resources/js/components/studio/LocalizationPanel.tsx`, `resources/js/pages/Entries/Edit.tsx`, `resources/js/pages/Settings/Tokens.tsx`, `tests/integration/cp_ai_inbox.rs`
  - **Paraframe Frames:** `frame:dcogwqss4l`, `frame:gwlp7turlq`, `frame:vwfyyoovh6`, `frame:tkjr7j60pm`
  - **Steps:**
    1. Slugify remote HTTP MCP server keys (`stoke-<brand-slug>`) in `build_client_snippets` while keeping local `stdio` `.mcp.json` as `"stoke"`.
    2. Add zero-key copyable MCP prompt fallbacks prefixed with `brand.name` and active site URL across Assets (`GenerateAltTextDialog`), `LocalizationPanel`, and Entry Editor SEO tab.
    3. Run full Rust + Frontend + Playwright verification gate and light/dark parity checks.
  - **Verification:** `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck && npm run test:coverage && npm run build`, and `cargo build --bin stoke && npm run test:e2e` pass cleanly.

---

### Phase 11: Forms Engine (Forms 2.0 + Easy Forms Ergonomics), Automagic URLs, Connect, Anti-Spam & MCP (10 Tasks: 1 Research + 9 Build)

#### Competitive Research Synthesis & Architectural Decisions

Designed by synthesizing **Statamic Forms 2.0 & Forms Pro (Statamic 6.44+)**, **Statamic Easy Forms (`easy-forms.dev`)**, **Craft CMS (Formie / Freeform)**, **Kirby DreamForm**, and **Payload Form Builder**, grounded directly in Stoke's flat-file/SQL split and `laravel-rust v0.7.0`'s built-in `laravel::mail` and `laravel::slack` modules:

| Capability | Adopted From | Stoke Phase 11 Implementation |
| :--- | :--- | :--- |
| **Flat-File Definitions + SQL Submissions** | Statamic Forms + Stoke core invariant | `content/forms/<handle>.yaml` + `blueprints/forms/<handle>.yaml` live in Git (deterministic `IndexMap` YAML 1.2, `ArcSwap<ContentGraph>` hot reload, `stoke-git` allowlisted). Submissions, spam state, delivery logs, internal notes, and private upload records live in SQLite/Postgres (zero PII in Git). |
| **3-Panel Live Visual Form Builder** | Statamic Forms 2.0 | Left categorized field palette, center live 12-column form preview with drag/drop + coral selection ring, right contextual field inspector + YAML/JSON Schema preview — built inside Quiet Studio (`Ink and Coral`). |
| **Single-Tag WCAG 2.1 AA Rendering + Opt-In Progressive Script** | Easy Forms (`easy-forms.dev`) | `{{ form("contact") }}` renders clean, themeable, WCAG 2.1 AA HTML working **100% Zero-JS** via POST/PRG, with low-level helpers (`form_open`, `form_fields`, `form_honeypot`, `form_errors`, `form_old`) for full custom markup. Opt-in ~3 KB gzipped `stoke-forms.js` adds AJAX submit, live `show_when`, and **Precognition** blur validation without breaking `StaticHtmlCacheMiddleware` or `stoke build --static`. |
| **Automagic Standalone URLs** | Statamic Forms Pro | One toggle exposes any form at `/f/{handle}` (multi-site `/{site_prefix}/f/{handle}`) with brand/form overrides, custom thank-you/closed states, and `noindex` by default — zero custom template required (`templates/forms/automagic.html` optional override). |
| **Reusable Entry-Scoped Forms** | Statamic Forms Pro | Attach one form (`event_rsvp`, `job_application`) to many entries via `{{ form("event_rsvp", entry=entry) }}` using an HMAC-signed `entry_id` binding, isolating per-entry caps, notifications, and CP inbox filtering. |
| **Operational Form Controls** | Statamic Forms 2.0 | Submission caps (`total`, `daily`, `weekly`, `monthly`, or `per_entry`), open/close date schedule, `require_login`, `store: false` pass-through mode (email/Slack/webhook without persisting PII), configurable retention auto-pruning, and IP privacy mode (`none` | `hashed` | `full`). |
| **Centralized "Connect" Tab** | Statamic Forms 2.0 + Craft Formie | Conditional email notifications & visitor auto-responders (`laravel::mail` Resend/SES/Log/Failover + custom `lettre` rustls SMTP transport), first-party **Slack** notifications (`laravel::slack` Block Kit), and SSRF-hardened HMAC **Webhooks** (`form.submitted`) with queued delivery logs & one-click retry/resend. |
| **Layered Anti-Spam + Spam Quarantine Rescue** | Craft Formie / Freeform + Easy Forms | Built-in Honeypot (with silent fake-success mode), HMAC-signed minimum fill-time, IPv6 `/64` per-form rate limiting (`request.ip_network()`), keyword/email/IP blocklist, and pluggable **Cloudflare Turnstile / hCaptcha / Altcha**. Flagged entries land in a CP **Spam** tab where **"Not spam"** rescues the submission and retroactively dispatches missed Connect deliveries. |
| **Private & Ephemeral File Uploads** | Statamic `files` vs. `assets` + Stoke security | Dedicated `FieldType::File` supporting persisted private storage (`storage/app/private/form-uploads/...`, authenticated CP download, never public/Git) or `ephemeral_email_only` (attached to queued notification emails and deleted immediately after delivery), enforcing magic-byte sniffing, MIME/extension allowlists, and `LimitUploads` caps. |
| **Scoped AI/MCP Access (PII-Safe)** | Stoke AX architecture | Form configs/Blueprints on `mcp:read` / `mcp:schema`; visitor submissions gated behind a new opt-in 5th scope **`mcp:submissions`** (off by default on new PATs), wrapped in `<untrusted_submission_data>` prompt-injection delimiters, with metadata-only file uploads and PII-safe `summarize_form_submissions`. |

> **Explicitly Deferred Beyond Phase 11 (Forward-Compatible Schema Hooks Preserved):** `address` (country-aware + autocomplete) and `image_choices` fieldtypes; multi-page/wizard forms & visual branching logic trees (`sections` maps 1:1 to future pages); partial/abandoned submissions & Save-and-Resume; CP response analytics charts; third-party CRM connectors (Google Sheets, HubSpot, Mailchimp — served by Webhooks in Phase 11).

#### Reuse-First Fieldtype & Form Builder Palette Matrix (Easy Forms + Forms 2.0 Parity)

Stoke reuses **11 of its existing 18 `FieldType`s** via clean `config` display modes and adds only **2 net-new `FieldType` variants** (`File` and `Time`, bringing the core enum from 18 → **20**) plus non-data **`BlueprintFieldEntry::Presentation`** layout items and **2 validation rules** (`Accepted`, `Phone`). Every new `FieldType` ships with a unique 14px Lucide icon in `resources/js/lib/fieldTypeIcon.ts` and `docs/BLUEPRINT_REFERENCE.md` in the same change.

| 3-Panel Palette Item | Underlying `FieldType` / AST | Key `config` / `validate` Presets | Notes |
| :--- | :--- | :--- | :--- |
| **Short Text** | `text` *(existing)* | `input_type: text`, `placeholder`, `autocomplete` | Standard `<input type="text">` |
| **Email** | `text` *(existing)* | `input_type: email`, `validate: [email]` | Available as Reply-To / Auto-responder target in Connect |
| **Phone** | `text` *(existing)* | `input_type: tel`, `international: bool`, `default_country`, `validate: [phone]` | Easy Forms-style country selector when progressive script is enabled; works as `<input type="tel">` Zero-JS |
| **Website URL** | `text` *(existing)* | `input_type: url`, `validate: [url]` | Strict `http://`/`https://` validation |
| **Hidden** | `text` *(existing)* | `input_type: hidden`, `default` / `from_query` | Hidden metadata (UTM params, referral codes) |
| **Long Text** | `textarea` *(existing)* | `rows`, `max_length` | `<textarea>` |
| **Number / Counter / Currency** | `number` *(existing)* | `display: number \| counter \| currency`, `min`, `max`, `step`, `currency`, `prefix` | Stepper buttons for Counter; formatted prefix for Currency |
| **Star Rating / Opinion Scale** | `number` *(existing)* | `display: rating \| scale`, `integer: true`, `min: 1`, `max: 5 \| 10`, `low_label`, `high_label` | Zero-JS accessible radio group styled as stars or 1–10 scale |
| **Date / Date Range** | `date` *(existing)* | `mode: single \| range`, `time_enabled`, `min_date`, `max_date` | Native `<input type="date">` Zero-JS; range renders start/end pair |
| **Time** | **`time` *(NEW — Lucide `Clock`)*** | `format: 12h \| 24h`, `min_time`, `max_time`, `step_minutes` | Standalone wall-clock `HH:MM` / `HH:MM:SS` (usable in Entries & Forms) |
| **Dropdown / Combobox / Radio** | `select` *(existing)* | `display: dropdown \| combobox \| radio`, `options`, `searchable`, `multiple` | Native `<select>` / `<input type="radio">` Zero-JS; Combobox enhances with search |
| **Checkboxes / Ranking** | `checkboxes` *(existing)* | `display: checkboxes \| ranking`, `options`, `min_items`, `max_items` | Ranking stores ordered `List<String>` with up/down Zero-JS controls + drag enhancement |
| **Toggle / Yes-No / Consent** | `toggle` *(existing)* | `display: switch \| yes_no \| consent`, `consent_markdown`, `validate: [accepted]` | `ValidationRule::Accepted` requires `Bool(true)` for GDPR consent |
| **File Upload** | **`file` *(NEW — Lucide `Paperclip`)*** | `max_files`, `max_size_mb`, `allowed_extensions`, `allowed_mimes`, `storage_mode: private \| ephemeral_email_only` | Public untrusted uploads strictly isolated from CMS `asset` media library |
| **Field Group** | `group` *(existing)* | Nested form-safe child fields | Logical grouping (`<fieldset>`) with shared `show_when` |
| **Heading / Paragraph / Divider / Spacer** | **`BlueprintFieldEntry::Presentation` *(NEW non-data AST)*** | `kind: heading \| paragraph \| divider \| spacer`, `text`, `level`, `show_when` | Carries no submitted value; omitted from JSON Schema `properties` & submission rows |

*Admin-only CMS fieldtypes (`aesop`, `replicator`, `entries`, `terms`, `asset`, `slug`, `code`, `markdown`, `link`) are rejected by `blueprints/forms/*` validation so public forms never expose internal CMS relations or ProseMirror payloads.*

---

#### Paraframe Design-First Gate & Required Frames (`board_id: 01ma4hp9c1xcnp1pqp8j3hbcac`)

> **Design-First Gate:** Applies strictly to Wave 3 Control Panel UI tasks (`T11.6`–`T11.8`) and the Automagic standalone page reference (`T11.5`). Pinned frames on board **`Stoke`** (`01ma4hp9c1xcnp1pqp8j3hbcac`): `frame:3nb3dcqy58` (Forms: index), `frame:zkb2ep8y93` (Forms: empty), `frame:wvryf9ada4` (Forms: new form dialog), `frame:8thudjd3ku` (Form Builder: 3-panel editor, light), `frame:zdd5cm8bml` (Form Builder: 3-panel editor, dark), `frame:vdmhdtsajp` (Form: Connect tab), `frame:qdyu0to0bt` (Form: Edit email notification slideout), `frame:wn20q2mqnv` (Form: Settings & Automagic URL), `frame:8ya5u8rljb` (Submissions: inbox table), `frame:xilm593lc1` (Submissions: spam tab & rescue), `frame:21q8ldvxyh` (Submissions: detail slideout), `frame:wa79o58ker` (Forms & Submissions: mobile, 390×844), `frame:bvfnjrh69t` (Automagic Form: standalone public page). **Do not code any Wave 3 CP UI screen before its frame is approved.** For any other screen, modal, drawer, or UI state not yet on Paraframe, **pause before coding that UI** and provide a copy-pasteable Paraframe prompt first. Backend, storage, anti-spam, Connect delivery, and templating engine tasks (`R11.1`, `T11.1`–`T11.5` engine) may proceed in parallel.

All prompts below follow the locked **`Stoke: Ink and Coral`** Design Guide (`01ma6wn0q7sspcpqsxxw1b3e9d`), `Fieldnotes Journal` (`fieldnotes.dev`) content world, Theo Brennan (Admin), `1440×900` desktop / `390×844` mobile viewports, `Inter` + `JetBrains Mono`, Ink/Bone primary actions, Coral (`#FF5A4D` / `#FF6F62`) strictly for selected/active/on states, Crimson (`#A8123A` / `#D02F5C`) strictly for errors/destructive actions, and Violet (`#6D5CE7` / `#9A8DF7`) strictly for AI/MCP.

| # | Frame Title | Viewport / Theme | Target Task | Frame Ref (board `01ma4hp9c1xcnp1pqp8j3hbcac`) | Status |
| :---: | :--- | :---: | :---: | :---: | :---: |
| **F1** | `Forms: index` | `1440×900` Light | `T11.6` | `frame:3nb3dcqy58` | Ready |
| **F2** | `Forms: empty` | `1440×900` Light | `T11.6` | `frame:zkb2ep8y93` | Ready |
| **F3** | `Forms: new form dialog` | `1440×900` Light | `T11.6` | `frame:wvryf9ada4` | Ready |
| **F4** | `Form Builder: 3-panel editor (light)` | `1440×900` Light | `T11.6` | `frame:8thudjd3ku` | Ready |
| **F5** | `Form Builder: 3-panel editor (dark)` | `1440×900` Dark | `T11.6` | `frame:zdd5cm8bml` | Ready |
| **F6** | `Form: Connect tab (emails, Slack, webhooks)` | `1440×900` Light | `T11.7` | `frame:vdmhdtsajp` | Ready |
| **F7** | `Form: Edit email notification slideout` | `1440×900` Light | `T11.7` | `frame:qdyu0to0bt` | Ready |
| **F8** | `Form: Settings & Automagic URL` | `1440×900` Light | `T11.7` | `frame:wn20q2mqnv` | Ready |
| **F9** | `Submissions: inbox table` | `1440×900` Light | `T11.8` | `frame:8ya5u8rljb` | Ready |
| **F10** | `Submissions: spam tab & rescue` | `1440×900` Light | `T11.8` | `frame:xilm593lc1` | Ready |
| **F11** | `Submissions: detail slideout` | `1440×900` Light | `T11.8` | `frame:21q8ldvxyh` | Ready |
| **F12** | `Forms & Submissions: mobile` | `390×844` Light | `T11.6`–`T11.8` | `frame:wa79o58ker` | Ready |
| **F13** | `Automagic Form: standalone public page` | `1440×900` Light | `T11.5` | `frame:bvfnjrh69t` | Ready |

*F8 is longer than its 900px viewport: the Storage & Privacy, Spam Protection and Danger zone cards sit below the fold (see them with a full-page frame screenshot).*

*Smaller states reusing existing board patterns (no extra frame required): delete-form / delete-submission `480px` confirmation dialogs (follows `frame:vlfusm5nsn`), Connect Slack/Webhook slideouts (follows F7), Submissions empty/no-results states (follows `frame:t4xyd8cb6u`), and the 5th opt-in `mcp:submissions` checkbox row inside the existing Create MCP Token dialog (`frame:2k6d5bpipq`).*

<details>
<summary><strong>Copy-Pasteable Paraframe Prompt Pack (F1–F13) — Ready for Board <code>Stoke</code> (<code>01ma4hp9c1xcnp1pqp8j3hbcac</code>)</strong></summary>

1. **F1 — `Forms: index` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. Standard shared shell (`Fieldnotes Journal` / `fieldnotes.dev`, Theo Brennan Admin). In the left `248px` Studio Rail under Content (between Globals and Assets), highlight **Forms** active with the 3px coral bar, `#FFEFEB` soft fill, coral icon, and subtle unread counter `12`. Page header: title `Forms`, subtitle `Collect submissions and route notifications`, primary Ink (`#1B1B1F`) button `+ New form`. Compact `36px`-row DataTable showing 4 realistic forms: **Contact** (`contact`, Automagic pill `/f/contact`, `48` submissions with coral-dot `8 unread`, status emerald `Open`, `14m ago`), **Workshop RSVP** (`workshop_rsvp`, chip `Entry-scoped`, `124 / 150`, `4 unread`, status emerald `Open`, `2h ago`), **Newsletter Pitch** (`newsletter_pitch`, Automagic pill `/f/newsletter-pitch`, `19` submissions, `0 unread`, status indigo `Scheduled`, `3d ago`), and **2026 Reader Survey** (`reader_survey`, `312` submissions, status muted `Closed`, `2w ago`). Right-aligned quick link `Submissions` and `⋯` row menu (`Edit form`, `Copy Automagic URL`, `Duplicate`, `Delete`). Filter pills (`All 4`, `Open 2`, `Scheduled 1`, `Closed 1`) + search input.

2. **F2 — `Forms: empty` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. Left Studio Rail with **Forms** active (count `0`). Centered quiet empty state matching `Newsletters: empty collection` and `Taxonomies: empty`: single Lucide `Inbox` icon (thin 1.5px stroke, muted), heading `No forms yet`, one sentence `Create a form to capture reader inquiries, RSVPs, or uploads without wiring custom backends.`, and one primary Ink (`#1B1B1F`) button `+ New form`. No illustrations or marketing cards.

3. **F3 — `Forms: new form dialog` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode, dimmed backdrop (no blur) over `Forms: index`, centered `480px`-wide dialog (`12px` radius). Header: `New form` + close `×`. Fields: `Title` (`Workshop RSVP`), `Handle` (`workshop_rsvp` in `JetBrains Mono` with auto-sync lock), `Starter template` segmented/card selector (`Blank`, `Contact` selected with coral border + `#FFF5F2` fill, `Event RSVP`, `Newsletter signup`), and `Store submissions in database` coral toggle (on by default, muted helper text `Turn off to pass directly to email or webhooks without storing visitor data`). Footer: secondary `Cancel`, primary Ink `Create form`.

4. **F4 — `Form Builder: 3-panel editor (light)` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode, Studio Rail collapsed to icons (`56px`) so the 3-panel Form Builder breathes comfortably. Sticky `52px` top bar: breadcrumbs `Forms / Contact`, emerald `Open` status chip, coral-underlined tabs **`Builder`** (active), `Connect`, `Settings`, `Submissions 48`, secondary `Preview /f/contact` link button, and primary Ink `Save` (`⌘S`). Below the top bar, 3 clean bordered panels: (1) **Left `236px` Field Palette** with search input and compact grouped draggable tiles (14px Lucide icons): *Text & Contact* (`Short Text`, `Email`, `Phone`, `Website URL`, `Long Text`, `Hidden`), *Choice & Survey* (`Dropdown`, `Radio`, `Checkboxes`, `Star Rating`, `Opinion Scale`, `Consent`), *Dates & Numbers* (`Number`, `Currency`, `Date`, `Time`), *Upload & Layout* (`File Upload`, `Group`, `Heading`, `Divider`); (2) **Center Canvas (`#FAFAFB`)** with a centered `68ch` white form card previewing `Contact` fields on a 12-col grid: `Name` (50%), **`Email` (50%, selected with coral `#EE4436` outline, 3px coral left bar, drag handle, duplicate & delete icon buttons)**, `Topic` radio options (`Editorial pitch`, `Partnerships`, `Bug report`), `Message` textarea (`100%`), `Attachment` file dropzone (`PDF, PNG up to 10 MB`), and `Privacy consent` checkbox, plus subtle bottom drop bar `+ Drop a field here or pick from palette`; (3) **Right `336px` Field Inspector** showing settings for selected `Email` field (`Label`, `Handle` mono `email`, `Width` segmented `25 / 50 / 100` with `50` active, `Placeholder`, `Instructions`, `Required` coral switch ON, `Validation` pills `email`, collapsible `Conditional visibility (show_when)` section, and footer toggle `View YAML / Schema`).

5. **F5 — `Form Builder: 3-panel editor (dark)` (`1440×900`, Dark):**
   > Exact dark-mode counterpart of **F4 (`Form Builder: 3-panel editor`)** following the Stoke `Ink and Coral` Design Guide Dark tokens: `#0D0D0F` canvas, `#151518` sidebar/inspector/form surface, `#1D1D21` subtle palette tiles, `#2A2A30` borders, `#F5F5F6` primary text, Bone (`#F5F5F6` fill / `#0D0D0F` text) `Save` button, coral `#FF6F62` switches and `#FF8075` selected field outline & active `Builder` tab underline.

6. **F6 — `Form: Connect tab (emails, Slack, webhooks)` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. `Forms / Contact` header with **`Connect`** tab active (coral underline). Centered `880px` max-width workspace with 3 quiet white bordered sections: (1) **Email Notifications** (header + `+ Add email` button, mailer status badge `Resend · queued` with Settings link): 2 compact cards — **Editorial team alert** (`To: editorial@fieldnotes.dev`, `Reply-To: {email}`, `Subject: New contact: {topic}`, badge `Attach files`, enabled coral switch ON, `Test`, `Edit`, `⋯`) and **Visitor confirmation** (`To: {email}`, condition pill `when consent = true`, template `emails/contact_receipt.html`, enabled coral switch ON, `Test`, `Edit`, `⋯`); (2) **Slack** (`+ Add Slack rule`): 1 card routing `#editorial-inbox` (`Webhook env: STOKE_SLACK_EDITORIAL_WEBHOOK`, condition pill `when topic = Partnerships`, enabled switch ON, `Test`, `Edit`); (3) **Webhooks** (`+ Add webhook`): 1 card `https://hooks.fieldnotes.dev/crm` (`HMAC-SHA256`, `form.submitted`, last delivery emerald `200 OK · 14m ago`, `Test`, `Edit`). No marketing hero banners or third-party logos cluttering the page.

7. **F7 — `Form: Edit email notification slideout` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. `560px` right slideout (`12px` radius, dimmed backdrop, no blur) over **F6 (`Form: Connect tab`)** titled `Edit email notification`. Fields: `Name` (`Editorial team alert`), `Enabled` coral switch, `To` tag input with clickable field variable chips (`+ {email}`, `+ {name}`, `+ {topic}`), collapsible `CC / BCC`, `Reply-To` (`{email}`), `Subject` (`New contact from {name}: {topic}`), `Body mode` segmented (`Built-in summary`, `Custom Markdown`, `MiniJinja template`), template path input (`templates/emails/contact_admin.html`), `Attach uploaded files` coral switch ON (helper note `Respects 10 MB mail limit`), and collapsible **Conditional send (`send_when`)** rule builder (`topic` `equals` `Partnerships`). Footer: `Send test email`, `Cancel`, primary Ink `Save notification`.

8. **F8 — `Form: Settings & Automagic URL` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. `Forms / Contact` header with **`Settings`** tab active (coral underline). Centered `820px` single-column settings cards: (1) **Automagic Standalone URL** — coral switch ON, copyable mono URL `https://fieldnotes.dev/f/contact` (`Copy`, `Open`), `Page title`, `Intro text`, `Thank-you message` vs `Redirect URL` toggle, `Hide from search engines (noindex)` switch ON, plus compact MiniJinja embed box `{{ form("contact") }}` with `Copy`; (2) **Access, Scope & Limits** — `Entry-scoped form` toggle (off, helper `Attach across multiple entries with isolated submission limits`), `Require sign-in` toggle, `Submission cap` (`Unlimited` / `Total` / `Daily` / `Weekly` / `Monthly`), `Open / Close schedule` date-time pickers; (3) **Storage & Privacy** — `Store submissions` coral switch ON, `Auto-delete after` (`90 days`), `IP address storage` segmented (`None` / `Hashed` selected / `Full`); (4) **Spam Protection** — `Honeypot` switch ON (`_hp_website` + `Silent fake-success` ON), `Minimum fill time` (`2 seconds`), `Per-IP rate limit` (`5 / 10 min`), `CAPTCHA` dropdown (`Cloudflare Turnstile` with env-status badge `TURNSTILE_SECRET_KEY configured`), `Blocked keywords / emails` tag input; (5) **Danger zone** — crimson `Delete form` button.

9. **F9 — `Submissions: inbox table` (`1440×900`, Light):**
   > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. `Forms / Contact` header with **`Submissions 48`** tab active (coral underline). Sub-bar: coral-underlined status filter tabs **`All 48`** (active), `Unread 8`, `Spam 5`, `Archived 3`; search input (`Search submissions...`); Entry filter dropdown (`All entries`, shown when entry-scoped); date range picker; secondary `Export ▾` button (`CSV`, `JSON`). Compact `36px`-row DataTable with 2 rows checked (`#FFF5F2` soft fill, 3px coral left bar) and dark floating bulk-action bar at bottom (`2 selected` | `Mark read` | `Mark spam` | `Export selected` | crimson `Delete`). Columns: checkbox, unread dot, **Name** (`Clara Osei`, `Henrik Lind`, `Maya Patel`, `Devon Brooks`), **Email** (mono), **Topic** (neutral chip), **Message** (single-line truncated), **Files** (subtle paperclip + `1`), **Submitted** (mono `14m ago`, `2h ago`, `Yesterday`). Unread rows use medium-weight primary text; read rows use secondary text.

10. **F10 — `Submissions: spam tab & rescue` (`1440×900`, Light):**
    > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. Same `Forms / Contact / Submissions` screen as **F9**, now with **`Spam 5`** tab active (coral underline). Quiet neutral notice banner at top: `Flagged submissions don't trigger emails or webhooks and auto-delete after 30 days.` with right-aligned `Empty spam` crimson text button. Compact `36px`-row DataTable showing 5 quarantined items with muted reason pills (`Honeypot`, `Too fast · 0.6s`, `Blocked keyword`, `Turnstile failed`), and per-row quick action button **`Not spam`** (rescues & delivers notifications) + crimson trash icon.

11. **F11 — `Submissions: detail slideout` (`1440×900`, Light):**
    > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Desktop `1440×900`, Light mode. `560px` right slideout (`12px` radius, dimmed backdrop) over **F9 (`Submissions: inbox table`)**. Header: submission ID `sub_01JMX9K2` (mono), prev/next `↑` `↓` (`K` / `J`) stepper buttons, status dropdown (`Unread` / `Read` / `Replied` / `Archived`), `Mark spam`, crimson trash icon, close `×`. Body: clean vertical key-value answers for `Clara Osei` (`clara@studiokind.co`, Topic `Partnerships`, Star rating `5 / 5`, Message paragraph, Consent emerald check `Accepted · Dec 29, 14:12`); **Attachments** section showing 1 compact card (`partnership-brief.pdf · 420 KB · PDF` + `Download` button); **Context** muted metadata row (`Site: English`, `Page: /contact`, `IP: hashed · 9f2a…c1`, `Submitted: Dec 29, 2026 14:12`); collapsible **Deliveries** section showing 3 receipt rows (`Editorial team alert · Email` emerald `Delivered`, `Visitor confirmation · Email` emerald `Delivered`, `CRM Webhook` crimson `Failed (502)` with `Retry` button); **Internal notes** timeline with 1 note from Theo Brennan and compact note input (`Add internal note...`).

12. **F12 — `Forms & Submissions: mobile` (`390×844`, Light):**
    > Follow the Stoke `Ink and Coral` Design Guide on board `Stoke`. Mobile `390×844`, Light mode (matching `Articles: mobile` and `Entry Editor: mobile`). Sticky `52px` mobile top bar with hamburger menu, `Contact · Submissions`, and `Export` icon button. Scrollable horizontal filter tabs (`All 48`, `Unread 8`, `Spam 5`). Stacked bordered submission cards (`12px` inner padding, unread dot, submitter name + mono email, topic chip, 2-line message snippet, paperclip badge if file attached, relative time). Tapping a card opens a full-screen detail sheet.

13. **F13 — `Automagic Form: standalone public page` (`1440×900`, Light):**
    > Standalone public-facing Automagic Form page served at `https://fieldnotes.dev/f/contact` (NOT the Control Panel — clean, distraction-free editorial web page with zero CMS chrome). Calm `#FAFAFB` backdrop, centered `600px` white card (`1px solid #E4E4E8`, `12px` radius, `32px` padding). Top brand lockup: `Fieldnotes Journal` monogram + title `Get in touch` + 1-sentence intro. Clean WCAG 2.1 AA form layout matching the `Contact` blueprint: 2-column `Name` + `Email` row (with `Email` showing an inline crimson error state `Enter a valid email address` for reference), `Topic` radio group, `Message` textarea, accessible `Attachment` file input dropzone, `Privacy consent` checkbox, and full-width Ink submit button `Send message`. Subtle footer `Powered by Fieldnotes Journal`.

</details>

---

#### Phase 11 Atomic Task Tracker (`1R + 9T` Across 4 Waves)

- [x] **R11.1 — [Research] Forms Architecture, `laravel::mail` / `lettre` SMTP, Stateless Public POST/PRG, Anti-Spam & MCP PII Spec**
  - **Depends on:** T2.9, T3.5, T10.2
  - **Files:** `docs/research/R11.1_forms_engine_and_submissions_spec.md`
  - **Steps:**
    1. Audit `laravel-rust v0.7.0`'s `laravel::mail` (`Resend`, `Ses`, `Log`, `Failover`, `Drivers::extend`, `Attachment` size limits, `mail::fake()`, queue placement) and `laravel::slack` (`Webhook`, Block Kit `Message`) against compiled crate sources, and lock the `lettre` (`tokio1-rustls-tls` / `aws-lc-rs`, zero OpenSSL) custom `SmtpTransport` contract (`src/compat/mail.rs`, `src/services/mail_smtp.rs`).
    2. Lock the canonical YAML 1.2 schemas for `content/forms/<handle>.yaml` (`FormConfig`, `AutomagicConfig`, `FormLimits`, `SpamConfig`, `ConnectConfig`, `PrivacyConfig`) and `blueprints/forms/<handle>.yaml`, including `FieldType::File`, `FieldType::Time`, `BlueprintFieldEntry::Presentation`, `ValidationRule::{Accepted, Phone}`, and strict rejection of admin-only CMS fieldtypes.
    3. Lock the **Zero-JS Public Submission & Static-Cache Compatibility Protocol**: stateless HMAC `_stoke_form_sig` (handle + optional `entry_id` + `issued_at`), `Origin`/`Sec-Fetch-Site` CSRF defense, `GET /forms/{handle}/token` refresh for fully static/CDN-exported pages, signed short-lived `HttpOnly` PRG flash cookie for errors/old input (with `StaticHtmlCacheMiddleware` bypass strictly when the cookie is present), and `Precognition: true` header handling without persisting or firing Connect jobs.
    4. Lock the SQL schema (`form_submissions`, `form_submission_files`, `form_deliveries`, `form_submission_notes`), `db::transaction` duplicate-insert guards, private upload quarantine path & magic-byte validation, `ephemeral_email_only` cleanup lifecycle, CSV formula-injection escaping, RBAC permissions (`forms.view`, `forms.manage`, `submissions.view`, `submissions.manage`, `submissions.export`, `submissions.delete`), and the 5th opt-in **`McpScope::Submissions`** (`mcp:submissions`) + `<untrusted_submission_data>` indirect prompt-injection defense.
  - **Verification:** `docs/research/R11.1_forms_engine_and_submissions_spec.md` is verified against compiled crate sources and unblocks `T11.1`–`T11.9`.

##### Wave 1 — Core Schema, Reuse-First Fieldtypes & Operational Storage

- [x] **T11.1 — Extend Core Blueprints (`File`, `Time`, `Presentation`, `Accepted`/`Phone`) & Add Flat-File Form Models (`stoke-core`)**
  - **Depends on:** R11.1, T1.4, T1.7
  - **Files:** `crates/stoke-core/src/schema/{blueprint,field_value,validation,json_schema}.rs`, `crates/stoke-core/src/models/{form,mod}.rs`, `crates/stoke-core/src/store/{content_store,graph,watcher}.rs`, `crates/stoke-git/src/repo.rs`, `resources/js/types/blueprint.ts`, `resources/js/lib/fieldTypeIcon.ts`, `resources/js/components/fields/{FieldRenderer,TimeField,FileField}.tsx`, `docs/BLUEPRINT_REFERENCE.md`
  - **Steps:**
    1. Add `FieldType::File` (Lucide `Paperclip`) and `FieldType::Time` (Lucide `Clock`) to `stoke-core`, JSON Schema compiler, TS `FieldType` union, `FIELD_TYPE_ICONS`, `FieldRenderer`, and `docs/BLUEPRINT_REFERENCE.md` in the same change.
    2. Add non-data `BlueprintFieldEntry::Presentation` (`heading`, `paragraph`, `divider`, `spacer` with optional `show_when`) skipped during entry/submission data validation and JSON Schema `properties` emission, plus `ValidationRule::Accepted` and `ValidationRule::Phone`.
    3. Add `FormConfig` (`content/forms/<handle>.yaml`), `blueprints/forms/<handle>.yaml` namespace resolution (enforcing the form-safe fieldtype allowlist), atomic `ContentStore::{save_form, delete_form}` (with loader-limit guards from `V2.4`), `ContentGraph` form indexing, `ContentWatcher` hot reload, and `stoke-git` allowlist inclusion for `content/forms/` and `blueprints/forms/` (while keeping `storage/app/private/form-uploads/` strictly excluded).
  - **Verification:** `cargo test -p stoke-core -p stoke-git`, `npm run typecheck && npm test` pass with zero warnings; round-trip YAML tests confirm zero-byte Git diffs and rejection of admin-only fieldtypes inside `blueprints/forms/`.

- [x] **T11.2 — Add Submissions Operational SQL Tables, Transactional Repository, Private Upload Storage, Retention Pruner & Export**
  - **Depends on:** R11.1, T11.1
  - **Files:** `database/migrations/2026_12_30_000017_create_forms_tables.rs`, `src/models/{form_submission,form_submission_file,form_delivery,form_submission_note,mod}.rs`, `src/services/form_submissions.rs`, `src/services/form_uploads.rs`, `src/console/prune.rs`, `src/console/upgrade.rs`, `tests/integration/form_submissions_store.rs`
  - **Steps:**
    1. Create dual-driver (SQLite + Postgres) migration `create_forms_tables` adding `form_submissions` (ULID id, `form_handle`, `site`, optional `entry_id`, `origin_uri`, `status` `unread|read|replied|archived|spam`, `spam_reasons_json`, `data_json`, `ip_hash_or_addr`, `user_agent`, `created_at`, `updated_at`), `form_submission_files`, `form_deliveries`, and `form_submission_notes`, and register them in `stoke upgrade` operational migration checks.
    2. Implement `FormSubmissionService` wrapping all non-unique inserts in `db::transaction(...)` (per `v0.5.0` retry safety), enforcing submission limits (`total`, `daily`, `weekly`, `monthly`, `per_entry`) atomically inside the transaction, and supporting search, filtering, status transitions, internal notes, and PII redaction/anonymization.
    3. Implement `FormUploadService` storing uploads strictly in private non-public storage (`SafePath`, magic-byte MIME verification, allowlist SVG/executable blocking, per-field `max_files` & `max_size_mb`), supporting both `private` persisted uploads and `ephemeral_email_only` temporary storage cleaned up after queued mail completion (plus orphan sweep in `stoke maintenance:prune`).
    4. Implement streaming CSV (with `=`, `+`, `-`, `@`, `\t`, `\r` formula-injection neutralization) and JSON exporters, plus retention auto-pruning (`retention_days` & spam auto-prune) integrated into `stoke maintenance:prune`.
  - **Verification:** `cargo test --test migrations_test --test form_submissions_store` verifies atomic cap enforcement under concurrency, private upload magic-byte rejection, ephemeral cleanup, retention pruning, and CSV formula-injection escaping.

##### Wave 2 — Public Submission Pipeline, Anti-Spam, Connect Transports & Templating

- [ ] **T11.3 — Implement Public Submission Endpoints, Precognition, Layered Anti-Spam, Entry Scoping & Webhooks**
  - **Depends on:** R11.1, T11.1, T11.2
  - **Files:** `src/http/handlers/forms.rs`, `src/services/form_spam.rs`, `src/services/webhooks.rs`, `src/events/form.rs`, `src/routes/{web,api,channels}.rs`, `tests/integration/public_forms.rs`
  - **Steps:**
    1. Mount stateless public endpoints: `POST /forms/{handle}` (supporting both Zero-JS `application/x-www-form-urlencoded` / `multipart/form-data` PRG redirects with signed 60s `HttpOnly` flash cookie and `Accept: application/json`), `GET /forms/{handle}/token` (stateless signed token minting for static/CDN pages), and `POST /api/v1/forms/{handle}` (JSON headless endpoint), bounded by `LimitUploads`.
    2. Implement `Precognition: true` header handling: validates submitted field(s) against the form's Blueprint + `ConditionExpr` visibility pruning and returns `204 No Content` / `422 Unprocessable Entity` without storing submissions, triggering Connect deliveries, or counting against submission caps.
    3. Implement the 5-layer `FormSpamGuard`: configurable honeypot (with silent fake-success mode), HMAC-signed minimum fill-time (`min_fill_seconds`), IPv6 `/64` per-form rate limiting (`request.ip_network()`), keyword/email/IP blocklist, and pluggable **Cloudflare Turnstile / hCaptcha / Altcha** server-side verification (SSRF-safe pinned endpoints, `.env`-only secrets, fail-closed). Quarantined spam writes `status = 'spam'` with `spam_reasons` and skips Connect deliveries.
    4. Enforce open/close schedule, `require_login`, signed `entry_id` binding for entry-scoped forms, `store: false` pass-through mode (fires Connect deliveries without inserting a submission row), `form.submitted` outgoing HMAC webhooks via `WebhookDispatcher`, and immediate Reverb broadcast `FormSubmitted` on `private-cp.forms` / `private-cp.forms.{handle}`.
  - **Verification:** `cargo test --test public_forms` verifies Zero-JS PRG errors/old-input, JSON API submit, Precognition `204`/`422`, honeypot silent fake-success, fill-time rejection, IPv6 `/64` throttling, mocked Turnstile/hCaptcha/Altcha, entry-scoped cap isolation, `store: false` pass-through, and `StaticHtmlCacheMiddleware` bypass on flash cookie.

- [ ] **T11.4 — Implement Queued Connect Delivery Engine (`laravel::mail` + Custom `lettre` SMTP, Auto-Responders & `laravel::slack`)**
  - **Depends on:** R11.1, T11.2, T11.3
  - **Files:** `Cargo.toml`, `src/compat/mail.rs`, `src/services/mail_smtp.rs`, `src/services/form_connect.rs`, `src/jobs/deliver_form_connect.rs`, `src/app.rs`, `.env.example`, `tests/integration/form_connect.rs`
  - **Steps:**
    1. Wire `laravel::mail` (`resend`, optional `ses`, `log`, `failover`) in `src/app.rs` and register custom `smtp` transport (`Drivers::extend("smtp", ...)`) backed by `lettre` (`tokio1-rustls-tls` + `aws-lc-rs`, reading `MAIL_HOST`, `MAIL_PORT`, `MAIL_USERNAME`, `MAIL_PASSWORD`, `MAIL_ENCRYPTION`).
    2. Build `DeliverFormEmailJob` and `DeliverFormSlackJob` (on `queue = "mail"` / `"webhooks"` with `form_deliveries` status tracking, retry/resend support, and `Option<JobId>` handling): evaluate `send_when` (`ConditionExpr`), interpolate `{field}` tokens in `to`/`reply_to`/`subject` with strict CRLF/header-injection rejection, render MiniJinja email templates (`templates/emails/*.html` or clean built-in default with HTML + plain text), attach uploaded files when enabled (respecting mail size caps and deleting `ephemeral_email_only` temp files once all email jobs settle), and deliver Slack Block Kit cards via `laravel::slack` (reading webhook URLs strictly from `.env` keys).
    3. Support retroactive dispatch when a quarantined spam submission is rescued via **"Not spam"** (guarded by an idempotency key so deliveries never fire twice).
  - **Verification:** `cargo test --test form_connect` uses `laravel::mail::fake()` and mocked Slack/webhook servers to verify conditional admin emails, visitor auto-responders, header-injection rejection, attachment delivery + ephemeral cleanup, Slack Block Kit payloads, and spam-rescue retroactive dispatch.

- [ ] **T11.5 — Build MiniJinja `{{ form(...) }}` Helpers, Accessible Partials, Automagic Standalone URLs (`/f/{handle}`) & Opt-In `stoke-forms.js`**
  - **Depends on:** R11.1, T11.1, T11.3
  - **Files:** `crates/stoke-templates/src/{functions,forms,validator,static_export}.rs`, `crates/stoke-core/src/scaffold/templates.rs`, `src/http/handlers/forms.rs`, `src/routes/web.rs`, `resources/forms/stoke-forms.ts`, `vite.config.ts`, `tests/integration/form_templates_automagic.rs`
  - **Paraframe Frames:** `frame:bvfnjrh69t` (Automagic Form: standalone public page)
  - **Steps:**
    1. Register MiniJinja functions `form(handle, entry=none, js=false, ...)`, `form_open(...)`, `form_fields(...)`, `form_honeypot(...)`, `form_errors(...)`, `form_old(...)`, and `form_close()`, rendering WCAG 2.1 AA markup (`aria-invalid`, `aria-describedby`, `role="alert"`, `<fieldset>`/`<legend>`, clean CSS custom properties) for all 11 reused + 2 new fieldtypes and `Presentation` layout items, overridable via `templates/forms/`.
    2. Implement **Automagic standalone routes** (`GET /f/{handle}`, `GET /{site_prefix}/f/{handle}`) when `automagic.enabled: true`, honoring `noindex` default, custom branding/intro/thank-you/closed/limit-reached states, `require_login`, and optional `templates/forms/automagic.html` override.
    3. Build and embed the opt-in standalone progressive script (`/vendor/stoke-forms/forms.js`, target `<= 4 KB` gzipped, zero React/Inertia dependencies) adding AJAX submit, live `ConditionExpr` `show_when` toggling, `Precognition` blur validation, file upload previews, and international phone country-code selector — while guaranteeing 100% functionality with JavaScript disabled.
    4. Extend `ProjectValidator` (`stoke validate`) to verify every `form("...")` template reference resolves to an existing form and `StaticExporter` (`stoke build --static`) to emit cache-safe markup pointing to the configured submission origin + `/forms/{handle}/token`.
  - **Verification:** `cargo test -p stoke-templates --test form_templates_automagic` renders Zero-JS forms, Automagic `/f/{handle}` states, entry-scoped forms, and static-exported HTML with zero SPA JS leaks; bundle check verifies `stoke-forms.js` <= 4 KB gzipped.

##### Wave 3 — Control Panel UI *(Paraframe Design-First Gate: F1–F12)*

- [ ] **T11.6 — Build CP Forms Index, Create Dialog, RBAC & 3-Panel Visual Form Builder**
  - **Depends on:** T11.1, T11.5, *Paraframe F1–F5 & F12 approved*
  - **Files:** `src/http/handlers/cp/forms.rs`, `src/http/handlers/cp/shared.rs`, `src/http/middleware/require_permission.rs`, `src/routes/web.rs`, `resources/js/types/forms.ts`, `resources/js/layouts/StudioLayout.tsx`, `resources/js/pages/Forms/{Index,Builder}.tsx`, `resources/js/components/forms/{CreateFormDialog,FormPalette,FormPreviewCanvas,FormFieldInspector,FormWorkspaceHeader}.tsx`, `tests/integration/cp_forms.rs`
  - **Paraframe Frames:** `frame:3nb3dcqy58` (Forms: index), `frame:zkb2ep8y93` (Forms: empty), `frame:wvryf9ada4` (Forms: new form dialog), `frame:8thudjd3ku` (Form Builder: 3-panel editor, light), `frame:zdd5cm8bml` (Form Builder: 3-panel editor, dark), `frame:wa79o58ker` (Forms & Submissions: mobile, 390×844)
  - **Steps:**
    1. Add `Forms` to Studio Rail (with live unread count) and RBAC permissions (`forms.view`, `forms.manage`, `submissions.view`, `submissions.manage`, `submissions.export`, `submissions.delete`).
    2. Build `Forms/Index.tsx` (status filters, search, compact `36px` rows, empty state, row actions, duplicate, delete confirm) and `CreateFormDialog.tsx` (with starter presets: Blank, Contact, Event RSVP, Newsletter signup).
    3. Build the 3-panel `Forms/Builder.tsx` (`FormPalette` -> `@dnd-kit` `FormPreviewCanvas` with 12-col width resize, coral selection outline, inline duplicate/delete -> `FormFieldInspector` with validation rules, `show_when` builder, type-specific Easy Forms display options, and YAML/JSON Schema preview drawer), saving atomically via `PUT /cp/forms/{handle}/blueprint` with ETag conflict checks and `Cmd+S` `SaveScopeRegistry`.
  - **Verification:** `cargo test --test cp_forms`, `npm run typecheck && npm run test:coverage && npm run build`, plus light/dark visual parity check against Paraframe F1–F5 & F12.

- [ ] **T11.7 — Build CP Connect Tab (Email/Slack/Webhooks Composer + Test Send) & Settings / Automagic URL Tab**
  - **Depends on:** T11.4, T11.6, *Paraframe F6–F8 approved*
  - **Files:** `src/http/handlers/cp/forms.rs`, `resources/js/pages/Forms/{Connect,Settings}.tsx`, `resources/js/components/forms/{EmailRuleSlideout,SlackRuleSlideout,WebhookRuleSlideout}.tsx`, `tests/integration/cp_forms.rs`
  - **Paraframe Frames:** `frame:vdmhdtsajp` (Form: Connect tab), `frame:qdyu0to0bt` (Form: Edit email notification slideout), `frame:wn20q2mqnv` (Form: Settings & Automagic URL)
  - **Steps:**
    1. Build `Forms/Connect.tsx` and slideouts (`EmailRuleSlideout`, `SlackRuleSlideout`, `WebhookRuleSlideout`) with field-variable picker chips (`{email}`, `{name}`), `send_when` conditional rule builder, mailer health indicator, `.env` secret-key pickers (never persisting raw Slack/webhook secrets in YAML), and `POST /cp/forms/{handle}/connect/test` test-send endpoints.
    2. Build `Forms/Settings.tsx` managing Automagic URL toggle + branding/copy/noindex + copyable `{{ form("...") }}` snippet, entry-scoping, login guard, submission caps, open/close schedule, `store: false` pass-through, retention days, IP privacy mode, layered spam controls (with `.env` status badges for Turnstile/hCaptcha/Altcha), and crimson `Delete form` confirmation dialog.
  - **Verification:** `cargo test --test cp_forms`, `npm run typecheck && npm run test:coverage && npm run build`, plus visual parity check against Paraframe F6–F8.

- [ ] **T11.8 — Build CP Submissions Inbox (`.live()`), Spam Quarantine & Rescue Flow, Detail Slideout & Export**
  - **Depends on:** T11.2, T11.3, T11.4, T11.6, *Paraframe F9–F12 approved*
  - **Files:** `src/http/handlers/cp/form_submissions.rs`, `src/routes/web.rs`, `resources/js/pages/Forms/Submissions.tsx`, `resources/js/components/forms/{SubmissionDetailSlideout,SubmissionDeliveryLog}.tsx`, `tests/integration/cp_form_submissions.rs`
  - **Paraframe Frames:** `frame:8ya5u8rljb` (Submissions: inbox table), `frame:xilm593lc1` (Submissions: spam tab & rescue), `frame:21q8ldvxyh` (Submissions: detail slideout), `frame:wa79o58ker` (Forms & Submissions: mobile, 390×844)
  - **Steps:**
    1. Implement `GET /cp/forms/{handle}/submissions` (Reverb `.live()` on `FormSubmitted`, dynamic Blueprint columns, `All | Unread | Spam | Archived` tabs, search, entry-scope filter, date range), bulk actions (`POST /cp/forms/{handle}/submissions/bulk`), `POST /cp/forms/{handle}/submissions/{id}/rescue` (**Not spam** + retroactive Connect dispatch), `POST /cp/forms/{handle}/submissions/{id}/notes`, `POST /cp/forms/{handle}/deliveries/{delivery_id}/retry`, authenticated private attachment download (`GET /cp/forms/{handle}/submissions/{id}/files/{file_id}` with `Content-Disposition: attachment` + `nosniff`), and streaming `GET /cp/forms/{handle}/submissions/export.{csv|json}`.
    2. Build `Forms/Submissions.tsx` and `SubmissionDetailSlideout.tsx` (`560px` slideout with `J`/`K` keyboard navigation, clean formatted field rendering, safe attachment cards, delivery log + one-click Retry/Resend, and internal editorial notes).
  - **Verification:** `cargo test --test cp_form_submissions`, `npm run typecheck && npm run test:coverage && npm run build`, plus visual parity check against Paraframe F9–F12.

##### Wave 4 — MCP Server (`mcp:submissions`), CLI, Agent Skills, Security Audit & E2E

- [ ] **T11.9 — Implement MCP Form & Submission Tools (`mcp:submissions`), CLI Commands, Agent Skills & Security/E2E Suite**
  - **Depends on:** T11.1–T11.8
  - **Files:** `crates/stoke-mcp/src/{auth,server,resources}.rs`, `crates/stoke-mcp/src/tools/forms.rs`, `src/services/mcp_sinks.rs`, `src/console/{mcp,forms}.rs`, `src/http/handlers/cp/ai_inbox.rs`, `resources/js/pages/Settings/Tokens.tsx`, `.agents/skills/stoke-{architecture,blueprints,content-modeling,templating,control-panel}/SKILL.md`, `docs/{MCP_GUIDE,BLUEPRINT_REFERENCE,DEPLOYMENT}.md`, `tests/integration/{mcp_http_transport,security_suite,forms_e2e}.rs`, `e2e/forms.spec.ts`
  - **Steps:**
    1. Add `McpScope::Submissions` (`"mcp:submissions"`, **off by default** on new PATs and stdio policy unless explicitly enabled) across `stoke-mcp`, `stoke token:create`, and `Settings/Tokens.tsx` (with clear PII warning badge).
    2. Register the 8 Form & Submission MCP tools (`list_forms`, `get_form`, `upsert_form`, `delete_form`, `query_submissions`, `get_submission`, `triage_submission`, `summarize_form_submissions`) and 2 resources (`stoke://forms/{handle}`, `stoke://forms/{handle}/schema.json`) backed by a context-free `FormSubmissionMcpSink` trait + `SqlFormSubmissionMcpSink`. Wrap untrusted visitor fields in `<untrusted_submission_data>` delimiters, expose uploads strictly as metadata, and audit every submission read/triage call.
    3. Add CLI commands `stoke forms:list`, `stoke forms:export <handle> --format csv|json`, and `stoke forms:prune`; update embedded `.agents/skills/`, `docs/MCP_GUIDE.md`, `docs/BLUEPRINT_REFERENCE.md`, and `docs/DEPLOYMENT.md` (mail/SMTP/Turnstile env vars + `mail` queue worker).
    4. Add adversarial security tests in `tests/integration/security_suite.rs` (SMTP CRLF header injection, CSV formula injection, honeypot/fill-time/rate-limit/Turnstile bypass, private upload traversal & MIME spoofing, `mcp:submissions` fail-closed scope isolation, indirect prompt-injection delimiter escaping, static-cache flash-cookie isolation) and Playwright E2E coverage in `e2e/forms.spec.ts`.
  - **Verification:** `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck && npm run test:coverage && npm run build`, and `cargo build --bin stoke && npm run test:e2e` all pass cleanly with zero warnings.
