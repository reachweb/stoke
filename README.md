# Stoke

[![CI](https://github.com/reachweb/stoke/actions/workflows/ci.yml/badge.svg)](https://github.com/reachweb/stoke/actions/workflows/ci.yml)
[![Release](https://github.com/reachweb/stoke/actions/workflows/release.yml/badge.svg)](https://github.com/reachweb/stoke/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Content as code. Editing as craft.** · [stoke.rs](https://stoke.rs)

The flat-file CMS that agents and editors both understand. Ships as a single Rust binary built on [`laravel-rust`](https://github.com/laravel/rust-framework) (`v0.7.0`, public beta).

## Why Stoke

Developers, editors, and coding agents share one content system backed by plain files in Git:

- **Plain Markdown and YAML in Git:** Entries, Blueprints, Fieldsets, Blocks, Taxonomies, Globals, Navigations, Forms (`content/forms/*.yaml` + `blueprints/forms/*.yaml`), and `.meta/*.yaml` sidecars write in fixed `IndexMap` key order via atomic temp-file/`fsync`/`rename`. Unchanged round-trips leave a zero-byte Git diff.
- **Server-rendered public sites:** MiniJinja templates render with a 7-layer Data Cascade, on-the-fly WebP/AVIF/JPEG image resizing (`fast_image_resize`), Zero-JS forms (`{{ form(...) }}` and standalone Automagic `/f/{handle}` pages with 5-layer anti-spam, queued Connect email/Slack/webhook notifications, and an optional ~3 KB progressive `forms.js`), and built-in SEO (`seo_head()`, JSON-LD `@graph`, `hreflang`, `/sitemap.xml`, `/robots.txt`, `/rss/*.xml`). `stoke init` scaffolds Vite+ (`vp`) and Tailwind CSS v4 with a pre-compiled starter bundle, or static CSS with `--frontend none`. React and Inertia load only under `/cp/*` from `/vendor/stoke-cp/`.
- **Control Panel (`/cp`):** Built with React 19, TypeScript, Tailwind CSS v4, `shadcn/ui`, TipTap v3, and Inertia v3. Editors get the Aesop rich-text and block editor, drag-and-drop Replicator and nav trees (`@dnd-kit`), a visual Form Builder and live Submissions Inbox, focal-point cropping, and split-screen `Idiomorph` Live Preview with click-to-edit overlays over Reverb. Teams get presence, ETag conflict handling, editorial approvals, scheduled publishing, Git diffs/commits/GitHub push & Pull Request automation, durable bulk AI workflows (alt-text, SEO metadata, and multi-site translation, plus `stoke ai:seo-fill` / `ai:alt-text` / `ai:translate`), and an AI / MCP Approval Inbox.
- **Built-in MCP server:** YAML Blueprints compile to JSON Schema Draft 2020-12 at runtime. The binary embeds an `rmcp` server (33 tools, 10 `stoke://` resources, 4 parameterized MCP Prompts with argument completion, and dynamic site-aware server identity) over local `stdio` (`stoke mcp`) or Streamable HTTP (`/mcp`) with scoped Personal Access Tokens (including opt-in `mcp:submissions`), draft-only approval policies, and structured self-healing errors.
- **Static export:** `stoke build --static` renders published routes, writes `/sitemap.xml`, `/robots.txt`, `/rss/*.xml`, and resized `/img/*` images, copies `public/` assets, and checks for broken links before deploying to Cloudflare Pages, Netlify, or S3.

## 5-Minute Quickstart

### Option A: Prebuilt binary (GitHub Releases)

GitHub Releases ships prebuilt `stoke` binaries (with the Control Panel embedded) for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`, along with multi-arch GHCR container images (`ghcr.io/reachweb/stoke`).

```bash
VERSION="v0.4.3"
TARGET="aarch64-apple-darwin" # or x86_64-unknown-linux-gnu / aarch64-unknown-linux-gnu

# 1. Download, verify SHA-256 checksum, and install the binary
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | shasum -a 256 -c - # Linux: sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"
install -m 755 "stoke-${VERSION}-${TARGET}/stoke" /usr/local/bin/stoke

# 2. Create a new project interactively (website name, preset, and optional admin account)
stoke new my-site
cd my-site
stoke serve
```

> Prefer non-interactive scaffolding inside an existing directory? Use `stoke init --name "Fieldnotes" --preset editorial`, then `stoke migrate --force` and `stoke serve`.

### Option B: Build from source

Requires Rust `1.99+` (Edition `2024`) and Node.js `22.18+` (or `24.11+` / `26+`, with `npm`).

```bash
# 1. Clone and build frontend + self-contained binary
git clone https://github.com/reachweb/stoke.git stoke && cd stoke
npm ci && npm run build
cargo build --release --bin stoke

# 2. Create a new project interactively (scaffolds .env, runs migrations, and optionally creates an admin)
../stoke/target/release/stoke new ../my-site
cd ../my-site

# 3. Serve immediately with the prebuilt starter bundle, or run Vite+ HMR + Stoke together
../stoke/target/release/stoke serve
# Or for live Tailwind CSS v4 + JS HMR:
npm install && ../stoke/target/release/stoke dev
```

When a newer Stoke release is published, run `stoke upgrade` inside your site directory (or `stoke upgrade --site-only` when managing the binary/container separately) to verify and update the binary, back up SQLite, apply pending migrations, sync embedded Agent Skills, rebuild search, report scaffold/override drift, and validate the site.

See [`docs/QUICKSTART.md`](docs/QUICKSTART.md) for the full walkthrough, including first-run setup, `stoke dev`, `stoke validate --strict`, static export, and connecting Claude Code, Cursor, or Antigravity via `stoke mcp`.

## Architecture

### Flat files for content, SQL for operations

| Layer | Location | Storage | Purpose |
| :--- | :--- | :--- | :--- |
| **Content & schemas** | `config/stoke.yaml`, `blueprints/`, `fieldsets/`, `blocks/`, `content/`, `templates/` | Git-tracked YAML 1.2 & Markdown | Loaded into an `ArcSwap<ContentGraph>` and reloaded on file changes (`notify`) |
| **Media & sidecars** | `storage/app/public/assets/` + `.meta/*.yaml` | Local disk or S3 + YAML sidecars | Uploaded assets, alt text, captions, and focal points |
| **Operational state** | `storage/stoke.sqlite` (or PostgreSQL) | SQLite (default) or Postgres | Users, sessions, RBAC roles, SHA-256 `mcp_tokens`, `audit_logs`, `editorial_reviews`, `revisions`, workflow checkpoints, and SQLite FTS5 BM25 search |

### Workspace crates

- `src/`: Host `laravel-rust` binary (`stoke`), HTTP handlers, public/SEO/media/`/mcp` routes, CP Inertia handlers, RBAC and security middleware, Reverb channels, Durable Workflows, CLI commands, and `src/compat/` adapters.
- `crates/stoke-core/`: Flat-file engine (no web runtime dependency): `SafePath`, atomic writer, YAML 1.2 (`serde-saphyr`), Blueprints/Fieldsets/Blocks, validator, Draft 2020-12 JSON Schema compiler, `ContentStore` (`ArcSwap`), `notify` watcher, `EntryQuery`, `Augmenter`, SQLite FTS5 search, and `stoke init`.
- `crates/stoke-templates/`: Public rendering: multi-site `SiteRouter`, 7-layer `DataCascade`, MiniJinja `TemplateEngine` (`LazyEntry`), filters and functions, SEO/sitemap/RSS, `ProjectValidator`, `html5ever` `LinkChecker`, and `StaticExporter`.
- `crates/stoke-media/`: `MediaDisk`, `.meta/*.yaml` sidecars, allowlist SVG sanitizer, HMAC URL signer, and `fast_image_resize` WebP/AVIF/JPEG/PNG pipeline with decompression-bomb guards.
- `crates/stoke-mcp/`: Embedded `rmcp` MCP server (`stdio` and Streamable HTTP), 33 annotated tools, 10 `stoke://` resources, 4 parameterized MCP Prompts with `completion/complete`, dynamic site-aware server identity, scope/policy checks, and `McpToolError` envelopes.
- `crates/stoke-git/`: `gix` (Gitoxide) status/diff/log/remote reads paired with allowlisted non-interactive `git` commits, secret-safe GitHub App / PAT / SSH deploy-key push, non-destructive `rebase --abort`, and Pull Request publishing.
- `resources/`: React 19, TypeScript, Tailwind CSS v4, and `shadcn/ui` Control Panel SPA.

## Performance baselines

Measured on an Apple M4 Pro (12 cores, 24 GiB RAM, `rustc 1.100.1`, release build) across a 2,050-entry corpus (50 `authors`, 200 nested `pages`, 1,200 dated `articles` with relations, taxonomies, and Replicator blocks, and 600 `docs`). See [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) for methodology and full percentiles.

| Benchmark (2,050-entry corpus) | Median | `p99` | Target |
| :--- | :---: | :---: | :---: |
| Cold boot (`ContentGraph::build`) | **77.4 ms** | — | — |
| Uncached rich article SSR (relations + `<picture>` + Replicator + `seo_head()`) | **778.6 µs** | **0.923 ms** | `< 2.0 ms` |
| Uncached nested structured page SSR | **324.5 µs** | **0.350 ms** | `< 2.0 ms` |
| Uncached articles archive (1,200 entries) | **246.6 µs** | **0.320 ms** | `< 2.0 ms` |
| `StaticHtmlCache` HIT (`200 OK` & `304 Not Modified`) | **164.8 ns** | **< 0.001 ms** | `< 0.3 ms` |
| SQLite FTS5 BM25 search (`rusqlite`) + `<mark>` snippets | **1.673 ms** | **2.111 ms** | `< 5.0 ms` |
| Image transform (`1600×900 -> 800×500` Lanczos3 WebP) | **32.59 ms** (cold) / **231 µs** (cache hit) | 33.78 ms | — |
| Memory footprint (2,050 entries + FTS5 + caches + 1-shot WebP/AVIF) | **84.7 MiB** peak `phys_footprint` / **100.2 MiB** RSS | — | — |

## Documentation

| Guide | Covers |
| :--- | :--- |
| [`docs/QUICKSTART.md`](docs/QUICKSTART.md) | `stoke init`, CP setup, authoring, `stoke dev`, `stoke validate --strict`, static export, and connecting an AI agent |
| [`docs/FRONTEND.md`](docs/FRONTEND.md) | Public site frontend pipeline: Vite+ (`vp`), Tailwind CSS v4, `--frontend none`, `stoke dev`, `vite()`/`asset()`, and `/vendor/stoke-cp/` isolation |
| [`docs/LIVE_PREVIEW.md`](docs/LIVE_PREVIEW.md) | Split-Screen Live Preview (`Idiomorph` + Reverb), `stoke_field()`/`stoke_block()`, automatic `render_blocks()` markers, block quick actions, and the `Details` sheet |
| [`docs/BLUEPRINT_REFERENCE.md`](docs/BLUEPRINT_REFERENCE.md) | Collections, Taxonomies, Globals, Navigations, Trees, Forms, Fieldsets, Blocks, 20 fieldtypes, `show_when`/`hide_when`, validation, JSON Schema 2020-12, and MiniJinja templates |
| [`docs/MCP_GUIDE.md`](docs/MCP_GUIDE.md) | Local `stdio` (`stoke mcp`), Streamable HTTP (`/mcp`), PAT scopes, `draft_only_policy` and AI Inbox, all 33 tools, 10 `stoke://` resources, 4 MCP Prompts & completions, multi-project client configs, and the Zero-to-Site benchmark |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md) | Control Panel Ink & Coral CSS tokens, white-label accent overrides, status colors, `shadcn/ui` primitives, shortcuts, and custom fieldtypes |
| [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) | Single-binary VPS (`systemd` + Caddy/Nginx + Reverb + SQLite WAL backups), Docker & Compose, Laravel Cloud, and static export |
| [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) | Reproducible Criterion benchmarks (`benches/content_engine.rs`) and live HTTP load script (`scripts/bench_http.sh`) |
| [`docs/LARAVEL_RUST_COMPAT.md`](docs/LARAVEL_RUST_COMPAT.md) | Verified `laravel-rust v0.7.0` contracts and `src/compat/` adapters |
| [`CHANGELOG.md`](CHANGELOG.md) | Release notes and unreleased changes |

## Development & verification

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

## License

MIT. See [`LICENSE`](LICENSE).
