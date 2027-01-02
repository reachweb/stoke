# 5-Minute Quickstart

Go from a fresh install to a validated site, a signed-in Control Panel, a static export, and a local MCP connection for your coding agent.

> **Beta note:** Stoke runs on `laravel-rust v0.7.0` (public beta). Keep `APP_ENV=local` locally and read [`docs/DEPLOYMENT.md`](DEPLOYMENT.md) before going to production.

## 1. Install or build Stoke

### Option A: Prebuilt binary (GitHub Releases)

GitHub Releases ships prebuilt `stoke` binaries (with the Control Panel embedded) for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`, plus multi-arch GHCR container images (`ghcr.io/reachweb/stoke`).

```bash
VERSION="v0.4.5"
TARGET="aarch64-apple-darwin" # or x86_64-unknown-linux-gnu / aarch64-unknown-linux-gnu

curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | shasum -a 256 -c - # Linux: sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"
install -m 755 "stoke-${VERSION}-${TARGET}/stoke" /usr/local/bin/stoke
```

### Option B: Build from source

Requires Rust `1.99+` (Edition `2024`) and Node.js `22.18+` (or `24.11+` / `26+`).

```bash
# From the Stoke repository root
npm ci && npm run build
cargo build --release --bin stoke
```

Put `stoke` on your `PATH` (for example, `export PATH="$PWD/target/release:$PATH"` or `cargo install --path .`) so `.mcp.json`, `herd.yml`, and terminal commands find it directly.

## 2. Create a new site (`stoke new` or `stoke init`)

The fastest way to start is the interactive `stoke new <name>` wizard. It creates `<name>` (or uses it if empty, aborting if non-empty), prompts for your website's display name, explains each starter preset before you choose one, optionally creates your first super-admin account, writes `.env` with a fresh `APP_KEY`, runs SQLite migrations, and validates the site:

```bash
stoke new fieldnotes
cd fieldnotes
stoke serve
```

Stoke ships three starter presets:

- `minimal`: Home (`/`), structured Pages (`/{parent_uri}/{slug}`), dated Articles (`/articles/{slug}`), `seo` fieldset, `hero` and `callout` blocks, and MiniJinja templates (Tailwind CSS v4 via Vite+ by default, or static CSS with `--frontend none`).
- `editorial`: Adds a `tags` taxonomy (`/tags/{slug}`), tag index/term templates, and sample articles.
- `agency`: Adds `tags`, a `case_studies` collection (`/work/{slug}`), and a `feature_grid` block.

For scripted setups or initializing an existing directory in place, use `stoke init`:

```bash
mkdir -p ~/sites/fieldnotes && cd ~/sites/fieldnotes
stoke init --name "Fieldnotes" --preset editorial
```

`stoke init` won't overwrite existing files unless you pass `--force`. By default (`--frontend vite`), it scaffolds a Vite+ (`vp`) and Tailwind CSS v4 starter (`package.json`, `vite.config.js`, `resources/css/site.css`, `resources/js/site.js`, `public/favicon.svg`) along with a pre-compiled `public/build/` bundle so `stoke serve` renders styled HTML before `npm install`. Pass `--frontend none` for static CSS (`public/css/site.css`) with no Node toolchain.

Alongside `config/stoke.yaml`, Blueprints, sample content, and MiniJinja templates (`{{ vite(...) }}` / `{{ asset(...) }}`), `stoke new` and `stoke init` write:

- `.env` (with a fresh CSPRNG `APP_KEY` and SQLite defaults) and `.env.example`
- `.mcp.json`: `stdio` MCP client config (`stoke mcp`)
- `herd.yml`: Laravel Herd config (`stoke serve --port {{port}}`)
- `AGENTS.md` and `CLAUDE.md`: short entry guides for coding agents
- `.agents/skills/stoke-*/SKILL.md`: six Agent Skills (`stoke-architecture`, `stoke-blueprints`, `stoke-content-modeling`, `stoke-templating`, `stoke-media-seo`, `stoke-control-panel`)

Both commands run `stoke validate` at the end to verify the new workspace has no errors.

## 3. Database migrations and admin setup (when using `stoke init`)

If you used `stoke new`, your `.env` and SQLite database (`storage/stoke.sqlite`) are already migrated (and your admin account is already created if you opted in). Skip straight to step 4.

If you used `stoke init` (or cloned an existing repository), run the operational SQLite migrations:

```bash
stoke migrate --force
```

Create the first Control Panel admin in either of two ways:

- **Browser wizard:** Start the server and open `http://127.0.0.1:8000/cp/setup`.
- **CLI (`stoke user:create`):**
  ```bash
  stoke user:create --super
  ```
  Omitted fields (`--name`, `--email`, `--password`) are prompted interactively; passwords must be at least 12 characters. You can also pass `--name`, `--email`, and `--password` explicitly for non-interactive scripts.

> **Using Laravel Herd:** Plain HTTP (`APP_URL=http://<site>.test`) works out of the box — Stoke automatically disables Inertia browser-history encryption on non-HTTPS non-loopback hosts where `window.crypto.subtle` is unavailable. If you enable HTTPS with `herd secure`, set both `APP_URL=https://<site>.test` and `STOKE_TRUSTED_PROXIES=127.0.0.1` in `.env` (then run `herd restart`) so Stoke trusts Herd's local `X-Forwarded-Proto: https` header for redirects and encrypted history.

## 4. Run the server and edit content

Start the server using the prebuilt starter bundle:

```bash
stoke serve
```

Or install frontend dependencies and run Stoke with Vite+ HMR in one terminal:

```bash
npm install
stoke dev
```

Pass `stoke dev --reverb` to also run the local Reverb WebSocket server for Split-Screen Live Preview. See [`docs/FRONTEND.md`](FRONTEND.md) for Tailwind customization, Vite+ checks, and adding Alpine.js or HTMX. When developing Stoke's own Control Panel inside this repository, run `npm run dev` alongside `cargo run -- serve`; CP assets live under `/vendor/stoke-cp/` and stay separate from your site's `public/build/`.

Endpoints:
- Public site: `http://127.0.0.1:8000/`
- Control Panel: `http://127.0.0.1:8000/cp`
- SEO endpoints: `/sitemap.xml`, `/robots.txt`, `/rss/articles.xml`
- Public Content API: `/api/v1/content/collections/articles`
- Health check: `/up`

Create or edit an article at `/cp/collections/articles`. Press `Cmd+Shift+P` for Split-Screen Live Preview, then click any headline, field, or block to jump to it in the editor (`Cmd+Shift+E` toggles overlays; see [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md)). You can also edit `content/collections/articles/2025-01-15.welcome-to-stoke.md` in your code editor, and Stoke reloads the `ContentGraph` on save.

## 5. Validate (`stoke validate --strict`)

Run static and link checks before committing or deploying:

```bash
stoke validate --strict
```

`stoke validate` checks:
1. Strict YAML 1.2 syntax across `config/`, `blueprints/`, `fieldsets/`, `blocks/`, and `content/`.
2. Blueprint rules, `show_when`/`hide_when` conditions, references (`entries`, `terms`, `asset`), and unused Blueprint fields (`--strict` turns warnings into errors).
3. MiniJinja template compilation and missing `{% extends %}` / `{% include %}` partials.
4. Rendered HTML5 (`html5ever`) across all published routes for broken internal `<a href>` links, missing local `<img src>` files, and missing `<img>` `alt` attributes (`--skip-links` skips this step; `--json` prints machine-readable output).

## 6. Export a static site (`stoke build --static`)

Generate a static bundle for Cloudflare Pages, Netlify, or S3:

```bash
stoke build --static --clean --out dist --base-url https://fieldnotes.example.com
```

This writes clean-URL HTML files (`index.html`, `about/index.html`, `articles/index.html`, `404.html`), `sitemap.xml`, `robots.txt`, `rss/articles.xml`, pre-rendered `/img/*` WebP/AVIF/JPEG images, and `public/` assets (`build/assets/*`, `favicon.svg`, fonts, CSS/JS) into `dist/`. It excludes `public/hot`, Control Panel assets, and all `draft`, `in_review`, `scheduled`, and future-dated entries, then verifies there are no broken links on disk.

## 7. Connect an AI agent via `stoke mcp`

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

Open the workspace in Claude Code, Cursor, or Antigravity to expose Stoke's 33 MCP tools, 10 `stoke://` resources, 4 MCP Prompts, and 6 `.agents/skills/stoke-*/SKILL.md` skills.

To hold local agent writes as drafts for human review, change `"args"` to `["mcp", "--draft-only"]`. For remote Streamable HTTP (`/mcp`) and Personal Access Tokens (`stoke token:create`), see [`docs/MCP_GUIDE.md`](MCP_GUIDE.md).

## 8. Check version (`stoke version`) and upgrade (`stoke upgrade`)

Every site commits a `stoke.lock` file recording its pinned Stoke version and locked addons. Check the installed binary against the current site at any time:

```bash
stoke version
# Or in CI (exits 1 if stoke.lock is missing, out of sync, or has incompatible addons)
stoke version --check --json
```

When a new Stoke version ships, run `stoke upgrade` inside your site directory:

```bash
# Preview what will change without touching disk or the database
stoke upgrade --dry-run

# Download/verify the latest release binary, back up SQLite, run migrations,
# sync Agent Skills, update stoke.lock, reindex search, and validate the site
stoke upgrade
```

Useful flags:
- `--site-only`: skip downloading a new binary and upgrade only the current site workspace (ideal for Docker or source builds).
- `--binary-only`: update only the `stoke` binary (`--version vX.Y.Z` pins a release, `--prerelease` opts into prereleases).
- `--sync-scaffold`: refresh drifted starter companion files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `herd.yml`, `.env.example`) without touching `.env`, `config/stoke.yaml`, schemas, content, or templates.
- `--check --json`: non-mutating CI check that exits `1` when updates or validation errors are detected.

On interactive terminals, CLI commands check GitHub Releases at most once every 24 hours (cached in `~/.cache/stoke/update-check.json`) and print a non-blocking notice on `stderr` when a newer stable release is available. The check is skipped automatically in CI, non-TTY pipes, `--json`, `-q`/`--quiet`, `stoke mcp`, and `stoke upgrade`, or when `STOKE_NO_UPDATE_NOTIFIER=1` is set.

## Next steps

- Wire custom templates for Live Preview and Click-to-Edit in [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md).
- Configure brand name, accent color, sites, and image presets in `config/stoke.yaml` (see [`docs/DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)).
- Define Collections, Fieldsets, Global Blocks, and MiniJinja templates in [`docs/BLUEPRINT_REFERENCE.md`](BLUEPRINT_REFERENCE.md).
- Deploy to a VPS, Docker, or static CDN with [`docs/DEPLOYMENT.md`](DEPLOYMENT.md).
