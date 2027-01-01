# Stoke

[![CI](https://github.com/reachweb/stoke/actions/workflows/ci.yml/badge.svg)](https://github.com/reachweb/stoke/actions/workflows/ci.yml)
[![Release](https://github.com/reachweb/stoke/actions/workflows/release.yml/badge.svg)](https://github.com/reachweb/stoke/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**The agent-first flat-file CMS, built in Rust.** · [stoke.rs](https://stoke.rs) · [Docs](https://stoke.rs/docs/quickstart/)

Stoke runs on [`laravel-rust`](https://github.com/laravel/rust-framework) and keeps your content in Git. Agents build and edit over MCP, and people check their work in the Control Panel.

## Quickstart

```bash
curl -fsSL https://stoke.rs/install | sh
stoke new my-site
cd my-site
stoke serve
```

Your site is at `http://127.0.0.1:8000` and the Control Panel is at `/cp`. `stoke new` scaffolds the site, sets up SQLite, writes `.mcp.json` and six Agent Skills, and validates every starter route.

For manual checksum downloads, Docker, Laravel Herd, or building from source, see [Install the binary](https://stoke.rs/docs/install/) or [`docs/QUICKSTART.md`](docs/QUICKSTART.md). Run `stoke upgrade` when a new release comes out.

## What's inside

The web server, template engine, image processor, Control Panel, and MCP server all ship in one compiled binary. You write YAML, Markdown, and Jinja-style templates. You don't have to write Rust.

| Part | What it does |
| :--- | :--- |
| **Your files** | Entries, Blueprints, blocks, taxonomies, globals, menus, forms, and templates are plain Markdown, YAML 1.2, and HTML in Git. Add a field to a Blueprint and the Control Panel, validator, and agent JSON Schemas pick it up without a rebuild. Accounts, sessions, revisions, form submissions, and search live in SQLite (or Postgres). |
| **Agents (MCP)** | Built-in MCP server (33 tools, 10 `stoke://` resources, 4 prompts) over local `stdio` (`stoke mcp`) or HTTPS (`/mcp`). Catches broken links, ETag conflicts, and backlinks on delete. Start with `--draft-only` (or set `draft_only_policy: true`) and agent publishes wait in the AI / MCP Inbox for a person to approve. |
| **Control Panel** | Ships inside the binary at `/cp`. Includes Aesop and Replicator block editing, Split-Screen Live Preview with click-to-edit, focal-point cropping, a Form Builder and live Submissions Inbox, and an optional AI assistant (`Cmd+J`, off by default). Editors can also read Git diffs, commit, push, and open Pull Requests without a terminal. |
| **Templates & images** | MiniJinja templates render plain HTML with SEO tags, sitemaps, and RSS built in. WebP, AVIF, and JPEG sizes are generated on request and cached. Public pages run with no Control Panel JavaScript and no database queries. |
| **Speed** | Boots once, loads your site into memory, and reloads when files change. On an Apple M4 Pro (2,050-entry corpus): **22 ms** starter cold start over HTTP (`96 ms` with 2,050 short articles), **0.78 ms** median uncached article render (`0.92 ms` p99, one core, no HTTP), and ~**100 MiB** RSS. See [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md). |
| **Hosting** | Deploy one-click on **Laravel Cloud** (`stoke new --deploy laravel-cloud` with Serverless Postgres, R2 Object Storage, `stoke serve --worker`, and pure-HTTPS GitHub API sync), run one binary on a VPS, deploy multi-arch Docker images (`ghcr.io/reachweb/stoke`), or export plain HTML with `stoke build --static` for Cloudflare Pages, Netlify, or S3 (how [stoke.rs](https://stoke.rs) is built). |

## Good to know

- **Early release:** Stoke is at `v0.4` and `laravel-rust` (`v0.7.0`) is in public beta. Test upgrades on a copy of your site.
- **Platforms:** Prebuilt binaries cover Apple Silicon Macs, Linux `x86_64`, and Linux `arm64` (glibc 2.35+). There are no Windows, Intel Mac, or musl (Alpine) builds yet.
- **Independent:** Built on `laravel-rust`, not affiliated with or endorsed by Laravel.

## Documentation

Full documentation lives at [stoke.rs/docs](https://stoke.rs/docs/quickstart/). Guides also ship in this repository:

- [`docs/QUICKSTART.md`](docs/QUICKSTART.md) · [`docs/BLUEPRINT_REFERENCE.md`](docs/BLUEPRINT_REFERENCE.md) · [`docs/MCP_GUIDE.md`](docs/MCP_GUIDE.md) · [`docs/LIVE_PREVIEW.md`](docs/LIVE_PREVIEW.md) · [`docs/FRONTEND.md`](docs/FRONTEND.md)
- [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md) · [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) · [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) · [`docs/LARAVEL_RUST_COMPAT.md`](docs/LARAVEL_RUST_COMPAT.md) · [`CHANGELOG.md`](CHANGELOG.md)

## Building from source

Requires Rust `1.99+` (Edition `2024`) and Node.js `22.18+`. Build the Control Panel first, since it compiles into the binary:

```bash
npm ci && npm run build
cargo build --release --locked --bin stoke
```

Run workspace checks and tests:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run typecheck && npm test
```

## License

MIT. See [`LICENSE`](LICENSE).
