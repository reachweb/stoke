# Stoke CMS — 5-Minute Quickstart

This guide walks from a fresh install to a validated site, a signed-in Control Panel, a static export bundle, and a live local MCP connection for an AI coding agent.

> **Beta note:** Stoke builds on `laravel-rust v0.4.0` (public beta). Keep `APP_ENV=local` for local development and review [`docs/DEPLOYMENT.md`](DEPLOYMENT.md) before deploying to production.

---

## 1. Install or Build Stoke

### Option A: Install Prebuilt Binary (GitHub Releases)

Tagged releases publish self-contained, stripped `stoke` binaries (with the compiled Control Panel embedded) for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`, alongside multi-arch GHCR container images (`ghcr.io/reachweb/stoke`).

```bash
VERSION="v0.2.1"
TARGET="aarch64-apple-darwin" # or x86_64-unknown-linux-gnu / aarch64-unknown-linux-gnu

curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | shasum -a 256 -c - # Linux: sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"
install -m 755 "stoke-${VERSION}-${TARGET}/stoke" /usr/local/bin/stoke
```

### Option B: Build from Source

Requires **Rust 1.99+** (Edition `2024`) and **Node.js 22+**.

```bash
# From the Stoke repository root
npm ci && npm run build
cargo build --release --bin stoke
```

Optional: put `stoke` on your `PATH` (for example `export PATH="$PWD/target/release:$PATH"` or `cargo install --path .`) so `.mcp.json`, `herd.yml`, and terminal commands invoke `stoke` directly.

---

## 2. Initialize a Site Workspace (`stoke init`)

Create an empty directory and scaffold a starter site. Stoke ships three presets:

- `minimal` — Home (`/`), structured Pages (`/{parent_uri}/{slug}`), dated Articles (`/articles/{slug}`), `seo` fieldset, `hero` and `callout` blocks, and MiniJinja templates (Tailwind CSS v4 via Vite+ by default, or Zero-JS static CSS with `--frontend none`).
- `editorial` — Adds a `tags` taxonomy (`/tags/{slug}`), tag index/term templates, and multi-article fixtures.
- `agency` — Adds `tags`, a `case_studies` collection (`/work/{slug}`), and a `feature_grid` block.

```bash
mkdir -p ~/sites/fieldnotes && cd ~/sites/fieldnotes
stoke init --name "Fieldnotes" --preset editorial
```

`stoke init` is non-destructive by default (pass `--force` to overwrite existing files). By default (`--frontend vite`) it scaffolds a **Vite+ (`vp`) + Tailwind CSS v4 + progressive vanilla JS** starter (`package.json`, `vite.config.js`, `resources/css/site.css`, `resources/js/site.js`, `public/favicon.svg`, and a pre-compiled starter `public/build/` so `stoke serve` renders styled HTML before `npm install`). Pass `--frontend none` for a zero-Node static CSS site (`public/css/site.css`). In addition to `config/stoke.yaml`, Blueprints, sample content, and MiniJinja templates (`{{ vite(...) }}` / `{{ asset(...) }}`), it writes:

- `.mcp.json` — Portable `stdio` MCP client configuration (`stoke mcp`)
- `herd.yml` — Laravel Herd application server configuration (`stoke serve --port {{port}}`)
- `AGENTS.md` and `CLAUDE.md` — Concise entry guides for coding agents
- `.agents/skills/stoke-*/SKILL.md` — Six modular Agent Skills (`stoke-architecture`, `stoke-blueprints`, `stoke-content-modeling`, `stoke-templating`, `stoke-media-seo`, `stoke-control-panel`)

At the end of `stoke init`, Stoke automatically runs `stoke validate` to confirm the starter workspace passes with zero errors.

---

## 3. Configure `.env`, Run Migrations & Create an Admin Account

Set up local environment variables and run operational SQLite migrations (stored at `storage/stoke.sqlite`):

```bash
cat <<'EOF' > .env
APP_NAME=Fieldnotes
APP_ENV=local
APP_DEBUG=true
APP_URL=http://127.0.0.1:8000
DB_CONNECTION=sqlite
DB_DATABASE=storage/stoke.sqlite
SESSION_DRIVER=database
CACHE_STORE=database
QUEUE_CONNECTION=database
BROADCAST_CONNECTION=discard
EOF

stoke key:generate
stoke migrate --force
```

Create your first Control Panel administrator in either of two ways:

- **Browser first-run wizard:** Start the server and open `http://127.0.0.1:8000/cp/setup`.
- **CLI (`stoke user:create`):**
  ```bash
  stoke user:create \
    --name "Alex Rivera" \
    --email "alex@fieldnotes.test" \
    --password "choose-a-strong-passphrase" \
    --super
  ```
  *(Passwords must be at least 12 characters.)*

---

## 4. Run the Server & Author Content

Start the web server immediately using the prebuilt starter bundle:

```bash
stoke serve
```

Or install frontend dependencies and run **Stoke + Vite+ HMR** together in one terminal (with live Tailwind CSS v4 and JS reloads):

```bash
npm install
stoke dev
```

*(Pass `stoke dev --reverb` to also run the local Reverb WebSocket server for Split-Screen Live Preview. See [`docs/FRONTEND.md`](FRONTEND.md) for Tailwind CSS v4 customization, Vite+ checks, and adding Alpine.js or HTMX. When developing Stoke's own Control Panel inside the Stoke repository, run `npm run dev` alongside `cargo run -- serve` — CP assets stay isolated under `/vendor/stoke-cp/` so they never collide with your site's `public/build/`.)*

Open:
- **Public site (MiniJinja + Tailwind v4):** `http://127.0.0.1:8000/`
- **Control Panel (React + Inertia v3):** `http://127.0.0.1:8000/cp`
- **Built-in SEO endpoints:** `/sitemap.xml`, `/robots.txt`, `/rss/articles.xml`
- **Public Content API:** `/api/v1/content/collections/articles`
- **Health check:** `/up`

Try creating or editing an article in `/cp/collections/articles` — press **`Cmd+Shift+P`** to open Split-Screen Live Preview and click any headline, field, or block directly in the preview (toggle overlays with **`Cmd+Shift+E`**; see [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md)). You can also edit `content/collections/articles/2025-01-15.welcome-to-stoke.md` directly in your editor; Stoke's `notify` watcher reloads the flat-file `ContentGraph` automatically.

---

## 5. Validate Strictly (`stoke validate --strict`)

Before committing or deploying, run the full static and link-integrity check:

```bash
stoke validate --strict
```

`stoke validate` verifies:
1. Strict YAML 1.2 syntax across `config/`, `blueprints/`, `fieldsets/`, `blocks/`, and `content/`.
2. Blueprint compliance, conditional `show_when`/`hide_when` rules, referential integrity (`entries`, `terms`, `asset`), and unused Blueprint fields (warnings become errors under `--strict`).
3. MiniJinja template compilation and missing `{% extends %}` / `{% include %}` partials.
4. In-memory HTML5 rendering (`html5ever`) across all published routes checking internal `<a href>` links, local `<img src>` existence, and `<img>` `alt` attributes (skip with `--skip-links`; emit machine-readable JSON with `--json`).

---

## 6. Export a Static Site (`stoke build --static`)

To generate a self-contained static site ready for Cloudflare Pages, Netlify, or S3:

```bash
stoke build --static --clean --out dist --base-url https://fieldnotes.example.com
```

This writes clean-URL HTML files (`index.html`, `about/index.html`, `articles/index.html`, `404.html`), `sitemap.xml`, `robots.txt`, `rss/articles.xml`, pre-rendered `/img/*` WebP/AVIF/JPEG derivatives, and `public/` static assets (`build/assets/*`, `favicon.svg`, fonts, CSS/JS) into `dist/`, excluding `public/hot`, Control Panel assets, and all `draft`, `in_review`, `scheduled`, and future-dated entries, and verifies zero broken links on disk.

---

## 7. Connect an AI Agent via `stoke mcp`

`stoke init` already created `.mcp.json` in your workspace root:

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

Open the workspace in **Claude Code**, **Cursor**, or **Antigravity**. The agent automatically discovers Stoke's 16 MCP tools, 6 `stoke://` resources, and 6 `.agents/skills/stoke-*/SKILL.md` skills.

To restrict a local agent to draft-only changes that wait for human review, change `"args"` to `["mcp", "--draft-only"]`. For remote Streamable HTTP agents (`/mcp`) and Personal Access Tokens (`stoke token:create`), see [`docs/MCP_GUIDE.md`](MCP_GUIDE.md).

---

## Next Steps

- Instrument custom templates for Split-Screen Live Preview and Visual Click-to-Edit using [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md).
- Customize brand name, accent color, sites, and image presets in `config/stoke.yaml` (see [`docs/DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)).
- Define new Collections, Fieldsets, Global Blocks, and MiniJinja templates using [`docs/BLUEPRINT_REFERENCE.md`](BLUEPRINT_REFERENCE.md).
- Deploy to a VPS, Docker, or static CDN using [`docs/DEPLOYMENT.md`](DEPLOYMENT.md).
