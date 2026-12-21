# Stoke

[![CI](https://github.com/reachweb/stoke/actions/workflows/ci.yml/badge.svg)](https://github.com/reachweb/stoke/actions/workflows/ci.yml)
[![Release](https://github.com/reachweb/stoke/actions/workflows/release.yml/badge.svg)](https://github.com/reachweb/stoke/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Content as code. Editing as craft.** · [stoke.rs](https://stoke.rs)

The flat-file CMS that agents and editors both understand — shipped as a single compiled Rust binary built on [`laravel-rust`](https://github.com/laravel/rust-framework) (`v0.4.0`, public beta).

---

## Why Stoke

Stoke gives developers, editors, and coding agents one content system with plain files in Git as the shared source of truth:

- **Plain Markdown & YAML in Git:** Entries, YAML Blueprints, reusable Fieldsets, global Blocks, Taxonomies, Globals, Navigation trees, and asset `.meta/*.yaml` sidecars serialize deterministically (`IndexMap` key order, atomic temp-file/`fsync`/`rename`). Round-tripping unchanged content produces a zero-byte Git diff.
- **Fast Public Delivery + Vite+ / Tailwind v4 Kickstart:** Public pages render purely server-side through a CMS-owned MiniJinja engine with a 7-layer Data Cascade, `vite()` / `asset()` helpers, on-the-fly SIMD WebP/AVIF/JPEG image transforms (`fast_image_resize`), and built-in SEO (`seo_head()`, JSON-LD `@graph`, `hreflang`, `/sitemap.xml`, `/robots.txt`, `/rss/*.xml`). `stoke init` scaffolds a Vite+ (`vp`) + Tailwind CSS v4 + progressive vanilla JS starter (plus a pre-compiled starter bundle and `--frontend none` zero-Node mode). React and Inertia load exclusively on `/cp/*` from isolated `/vendor/stoke-cp/` assets.
- **Studio Control Panel (`/cp`):** React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` + TipTap v3 authoring studio over Inertia v3, featuring the Aesop rich-text & inline block editor, `@dnd-kit` Replicator & navigation trees, focal-point cropping, split-screen `Idiomorph` Live Preview with **Visual Click-to-Edit Overlays** (field/block jump, inline block quick actions, floating `Details` sheet, zero public HTML leakage) over Reverb WebSockets, multi-user presence, optimistic ETag conflict resolution, durable editorial approvals & scheduled publishing, Git diff/commit viewer, and an AI / MCP Approval Inbox.
- **Native Embedded MCP Server:** Every YAML Blueprint compiles deterministically to **JSON Schema Draft 2020-12** at runtime. The binary embeds an `rmcp` MCP server supporting zero-config local `stdio` (`stoke mcp`) and authenticated Streamable HTTP (`/mcp`) with scoped Personal Access Tokens, draft-only approval policies, structured self-healing error envelopes, 16 tools, and 6 `stoke://` resources.
- **Hybrid Static Export:** Run `stoke build --static` to crawl all published routes, generate `/sitemap.xml`, `/robots.txt`, and `/rss/*.xml`, pre-render referenced `/img/*` WebP/AVIF/JPEG derivatives, copy `public/` static assets (`build/assets/*`, `favicon.svg`, fonts), and verify zero broken links for Cloudflare Pages, Netlify, or S3.

---

## 5-Minute Quickstart

### Option A: Install Prebuilt Binary (GitHub Releases)

Tagged releases publish self-contained, stripped `stoke` binaries (with the compiled Control Panel embedded) for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`, alongside multi-arch GHCR container images (`ghcr.io/reachweb/stoke`).

```bash
VERSION="v0.1.0"
TARGET="aarch64-apple-darwin" # or x86_64-unknown-linux-gnu / aarch64-unknown-linux-gnu

# 1. Download, verify SHA-256 checksum, and install the binary
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | shasum -a 256 -c - # Linux: sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"
install -m 755 "stoke-${VERSION}-${TARGET}/stoke" /usr/local/bin/stoke

# 2. Initialize a new workspace (presets: minimal, editorial, agency) and start serving
mkdir -p my-site && cd my-site
stoke init --name "Fieldnotes" --preset editorial
cp "../stoke-${VERSION}-${TARGET}/.env.example" .env
stoke key:generate
stoke migrate --force
stoke serve
```

### Option B: Build from Source

Requires **Rust** `1.99+` (Edition `2024`) and **Node.js** `22+` (`npm`).

```bash
# 1. Clone and build frontend + self-contained binary
git clone https://github.com/reachweb/stoke.git stoke && cd stoke
npm ci && npm run build
cargo build --release --bin stoke

# 2. Initialize a new workspace (presets: minimal, editorial, agency)
mkdir -p ../my-site && cd ../my-site
../stoke/target/release/stoke init --name "Fieldnotes" --preset editorial

# 3. Configure environment and run operational SQLite migrations
cp ../stoke/.env.example .env
../stoke/target/release/stoke key:generate
../stoke/target/release/stoke migrate --force

# 4. Serve immediately with the prebuilt starter bundle, or run Vite+ HMR + Stoke together
../stoke/target/release/stoke serve
# Or for live Tailwind CSS v4 + JS HMR:
npm install && ../stoke/target/release/stoke dev
```

See [`docs/QUICKSTART.md`](docs/QUICKSTART.md) for the complete walkthrough including first-run setup, `stoke dev`, `stoke validate --strict`, static export, and connecting Claude Code, Cursor, or Antigravity via `stoke mcp`.

---

## Architecture Overview

### Storage Boundary: Flat Files for Content, SQL for Operations

| Layer | Location | Storage | Purpose |
| :--- | :--- | :--- | :--- |
| **Content & Schemas** | `config/stoke.yaml`, `blueprints/`, `fieldsets/`, `blocks/`, `content/`, `templates/` | Git-tracked YAML 1.2 & Markdown | Single source of truth loaded into a lock-free `ArcSwap<ContentGraph>` with debounced `notify` reloads |
| **Media & Sidecars** | `storage/app/public/assets/` + `.meta/*.yaml` | Local disk or S3 + Git-friendly YAML sidecars | Uploaded assets, alt text, captions, and normalized focal points |
| **Operational State** | `storage/stoke.sqlite` (or PostgreSQL) | SQLite (default) / Postgres | Users, sessions, RBAC roles, SHA-256 `mcp_tokens`, `audit_logs`, `editorial_reviews`, `revisions`, durable workflow checkpoints, and SQLite FTS5 BM25 search |

### Workspace Crates

- `src/` — Host `laravel-rust` binary (`stoke`): HTTP handlers, stateless public/SEO/media/`/mcp` routes, CP Inertia handlers, RBAC & security middleware, Reverb channels, Durable Workflows, CLI commands, and `src/compat/` adapters.
- `crates/stoke-core/` — Context-free flat-file engine: `SafePath`, atomic writer, strict YAML 1.2 (`serde-saphyr`), Blueprints/Fieldsets/Blocks, runtime validator, Draft 2020-12 JSON Schema compiler, `ContentStore` (`ArcSwap`), `notify` watcher, `EntryQuery`, `Augmenter`, SQLite FTS5 search, and `stoke init` scaffolding.
- `crates/stoke-templates/` — Context-free public rendering: multi-site `SiteRouter`, 7-layer `DataCascade`, CMS-owned MiniJinja `TemplateEngine` (`LazyEntry`), filters/functions, `seo_head()` / JSON-LD / sitemap / RSS, `ProjectValidator`, `html5ever` `LinkChecker`, and `StaticExporter`.
- `crates/stoke-media/` — Pure-Rust `MediaDisk`, `.meta/*.yaml` sidecars, allowlist SVG sanitizer, HMAC URL signer, and `fast_image_resize` + WebP/AVIF/JPEG/PNG pipeline with decompression-bomb guards.
- `crates/stoke-mcp/` — Embedded `rmcp` MCP server (`stdio` + Streamable HTTP), 16 annotated tools, 6 `stoke://` resources, scope/policy enforcement, and self-healing `McpToolError` envelopes.
- `crates/stoke-git/` — High-speed `gix` (Gitoxide) status/diff/log reads paired with allowlisted non-interactive `git` commits.
- `resources/` — React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` Control Panel SPA.

---

## Measured Performance Baselines

Recorded on an Apple M4 Pro (12 cores, 24 GiB RAM, `rustc 1.100.1`, release profile) against a zero-error **2,050-entry** multi-collection corpus (`authors`, 200 nested `pages`, 1,200 dated `articles` with relations/taxonomies/Replicator blocks, 600 `docs`). Full methodology and percentile tables live in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).

| Benchmark (2,050-entry corpus) | Median | `p99` | Target |
| :--- | :---: | :---: | :---: |
| Cold boot (`ContentGraph::build`) | **646.9 ms** | 892.2 ms | — |
| Uncached rich article SSR (relations + `<picture>` + Replicator + `seo_head()`) | **778.6 µs** | **0.923 ms** | `< 2.0 ms` |
| Uncached nested structured page SSR | **324.5 µs** | **0.350 ms** | `< 2.0 ms` |
| Uncached articles archive (1,200 entries) | **246.6 µs** | **0.320 ms** | `< 2.0 ms` |
| `StaticHtmlCache` HIT (`200 OK` & `304 Not Modified`) | **164.8 ns** | **< 0.001 ms** | `< 0.3 ms` |
| SQLite FTS5 BM25 search (`rusqlite`) + `<mark>` snippets | **1.673 ms** | **2.111 ms** | `< 5.0 ms` |
| Image transform (`1600×900 -> 800×500` Lanczos3 WebP) | **32.59 ms** (cold) / **231 µs** (cache hit) | 33.78 ms | — |
| Memory footprint (2,050 entries + FTS5 + caches + 1-shot WebP/AVIF) | **84.7 MiB** peak `phys_footprint` / **100.2 MiB** RSS | — | — |

---

## Documentation

| Guide | Covers |
| :--- | :--- |
| [`docs/QUICKSTART.md`](docs/QUICKSTART.md) | 5-minute walkthrough: `stoke init`, CP setup, authoring, `stoke dev`, `stoke validate --strict`, `stoke build --static`, and connecting an AI agent |
| [`docs/FRONTEND.md`](docs/FRONTEND.md) | Public site frontend pipeline: Vite+ (`vp`), Tailwind CSS v4, progressive vanilla JS, `--frontend none`, `stoke dev`, `vite()`/`asset()` helpers, and CP `/vendor/stoke-cp/` isolation |
| [`docs/LIVE_PREVIEW.md`](docs/LIVE_PREVIEW.md) | Split-Screen Live Preview (`Idiomorph` + Reverb) and Visual Click-to-Edit Overlays: `stoke_field()`, `stoke_block()`, automatic `render_blocks()` instrumentation, block quick actions, and floating `Details` sheet |
| [`docs/BLUEPRINT_REFERENCE.md`](docs/BLUEPRINT_REFERENCE.md) | Collections, Taxonomies, Globals, Navigations, Trees, Fieldsets, Global Blocks, all 18 fieldtypes, `show_when`/`hide_when`, validation rules, JSON Schema 2020-12, and MiniJinja filters/functions/SEO |
| [`docs/MCP_GUIDE.md`](docs/MCP_GUIDE.md) | Local `stdio` (`stoke mcp`), Streamable HTTP (`/mcp`), PAT scoping, `draft_only_policy` & AI Approval Inbox, all 16 tools & 6 `stoke://` resources, client configs, and the Zero-to-Site benchmark |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md) | Control Panel Ink & Coral three-layer CSS token architecture, white-label accent overrides, status semantics, `shadcn/ui` primitives, keyboard shortcuts, and custom fieldtype extensions |
| [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) | Single-binary VPS (`systemd` + Caddy/Nginx + Reverb + SQLite WAL backups), Docker & Compose, Laravel Cloud notes, and static export workflows |
| [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) | Reproducible Criterion benchmarks (`benches/content_engine.rs`) and live HTTP load script (`scripts/bench_http.sh`) |
| [`docs/LARAVEL_RUST_COMPAT.md`](docs/LARAVEL_RUST_COMPAT.md) | Verified `laravel-rust v0.4.0` contracts and `src/compat/` adapters |
| [`CHANGELOG.md`](CHANGELOG.md) | Release notes and unreleased changes |

---

## Development & Verification

```bash
# Rust checks (workspace clippy + all unit & integration tests)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Frontend checks (TypeScript, Vitest, Vite production bundle)
npm run typecheck
npm test
npm run build

# Benchmarks & automated Zero-to-Site MCP benchmark
cargo bench --bench content_engine
cargo test --test zero_to_site
```

---

## License

MIT — see [`LICENSE`](LICENSE).
