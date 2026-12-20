# Stoke CMS — Frontend & Asset Pipeline Guide

Stoke renders public pages server-side through its CMS-owned MiniJinja engine while giving site developers full ownership of a modern **Vite+ (`vp`) + Tailwind CSS v4 + progressive vanilla JS** frontend pipeline—completely isolated from Stoke's React/Inertia Control Panel.

---

## 1. Two Starter Modes (`stoke init --frontend`)

`stoke init` supports two frontend modes across all three presets (`minimal`, `editorial`, `agency`):

### Default: `--frontend vite` (Vite+ & Tailwind CSS v4)

```bash
stoke init --name "Fieldnotes" --preset editorial
```

Scaffolds:
- `package.json` — scripts (`dev`, `build`, `check`, `check:fix`) using **Vite+** (`vite-plus@^1.11.1`, `@tailwindcss/vite@^4.3.5`, `tailwindcss@^4.3.5`, `@tailwindcss/typography@^0.5.19`, `laravel-vite-plugin@^3.2.1`, pinned `@voidzero-dev/vite-plus-core@^8.4.4001`).
- `vite.config.js` — configures `laravel-vite-plugin` (`input: ['resources/css/site.css', 'resources/js/site.js']`, `refresh: ['templates/**', 'content/**']`), `@tailwindcss/vite`, and `fmt`/`lint` ignore patterns so `vp check --fix` never touches Stoke flat-file directories (`content/`, `blueprints/`, `fieldsets/`, `blocks/`, `config/`, `templates/`, `.agents/`, `herd.yml`, `AGENTS.md`, `CLAUDE.md`).
- `resources/css/site.css` — Tailwind CSS v4 entry with `@plugin "@tailwindcss/typography"`, `@source` globs for `templates/**/*.html` / `templates/**/*.jinja` / `resources/js/**/*.js`, and customizable `@theme` design tokens.
- `resources/js/site.js` — zero-dependency vanilla ES module with progressive mobile navigation toggle (`[data-nav-toggle]` / `[data-nav-menu]`, `aria-expanded`, `Escape` key handling).
- `public/favicon.svg` — starter SVG icon referenced via `{{ asset('favicon.svg') }}`.
- **Pre-compiled starter bundle** (`public/build/manifest.json`, `public/build/assets/site-starter.css`, `public/build/assets/site-starter.js`) so `stoke init` → `stoke validate --strict` → `stoke serve` → `stoke build --static` works immediately before running `npm install`.

### Zero-Node Static Mode: `--frontend none`

```bash
stoke init --name "Static Notes" --preset minimal --frontend none
```

Skips `package.json`, `vite.config.js`, and `resources/` entirely. Writes standalone static CSS to `public/css/site.css` and loads it via `<link rel="stylesheet" href="{{ asset('css/site.css') }}">` with zero JavaScript.

---

## 2. Local Development (`stoke dev`)

Run Stoke's HTTP server and the workspace Vite+ dev server together in one terminal with prefixed logs (`[stoke]`, `[vite+]`, `[reverb]`):

```bash
npm install
stoke dev
```

### Flags

| Flag | Default | Purpose |
| :--- | :--- | :--- |
| `--host <addr>` | `127.0.0.1` | Bind address passed to `stoke serve` |
| `--port <port>` | `8000` | Port passed to `stoke serve` |
| `--reverb` | `false` | Also supervise `stoke reverb:start` for Split-Screen Live Preview |
| `--no-frontend` | `false` | Run `stoke serve` without starting the frontend dev server |
| `--pm <runner>` | `auto` | Force `auto`, `vp`, `npm`, `pnpm`, or `bun` (`auto` checks `node_modules/.bin/vp` → `pnpm-lock.yaml` → `bun.lock`/`bun.lockb` → `npm`) |
| `--path <dir>` | current dir | Target Stoke workspace directory |

### Graceful Shutdown & `public/hot` Hygiene

- On `Ctrl-C`, `SIGTERM`, or early exit of `stoke serve`, `stoke dev` signals each supervised child process group with `SIGTERM` first (giving `laravel-vite-plugin` time to remove `public/hot`), waits up to 2 seconds, falls back to `SIGKILL` on the process group, and removes any stale regular `public/hot` file left behind.
- If `node_modules/` is not installed yet under `--pm auto`, `stoke dev` warns and serves the prebuilt starter bundle cleanly instead of failing.

### Control Panel Inertia DevTools (`INERTIA_DEVTOOLS_ENABLED=true`)

When working on the Control Panel locally with `stoke dev`, you can enable `laravel-rust`'s built-in Inertia DevTools recorder by adding the following to `.env` (or prefixing `stoke dev`):

```bash
APP_ENV=local
INERTIA_DEVTOOLS_ENABLED=true
# Optional: allow custom local dev domains beyond localhost / 127.0.0.1
# INERTIA_DEVTOOLS_HOSTS=localhost,*.test
```

`stoke dev` passes your environment straight through to `stoke serve`. While `APP_ENV=local` and `INERTIA_DEVTOOLS_ENABLED=true` are set, Stoke records Control Panel Inertia visits, partial reloads, live-prop refreshes, and Precognition checks in memory (redacting passwords, secrets, tokens, cookies, and authorization headers automatically) and exposes `GET /_inertia/devtools/entries/{id}` strictly to loopback / allowlisted local hosts for the Inertia DevTools browser extension. DevTools is automatically disabled outside `APP_ENV=local` and never affects Zero-JS public routes.

---

## 3. Template Helpers: `vite()` & `asset()`

Stoke registers two context-free MiniJinja global functions on public templates (see [docs/BLUEPRINT_REFERENCE.md](BLUEPRINT_REFERENCE.md)):

```jinja
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" type="image/svg+xml" href="{{ asset('favicon.svg') }}">
  {{ seo_head() }}
  {{ vite('resources/css/site.css', 'resources/js/site.js') }}
</head>
```

### How `vite(...)` Resolves Assets

1. **Local HMR mode (`APP_ENV=local` + valid `public/hot`):**
   - Strictly enabled only when `APP_ENV=local` **and** the active `RenderScope` permits HMR.
   - Reads `public/hot` (rejecting symlinks, files > 512 bytes, credentials, paths, queries, or unsafe characters) and emits `<script type="module" src="<origin>/@vite/client"></script>` plus entry `<link>`/`<script type="module">` tags.
   - Split-Screen Live Preview (`/cp/preview/{token}`) dynamically extends its iframe `Content-Security-Policy` with the same validated local `public/hot` HTTP/WebSocket origin only when `APP_ENV=local`.
2. **Production / manifest mode (all non-local envs, `stoke validate`, and `stoke build --static`):**
   - Ignores `public/hot` unconditionally.
   - Reads `public/build/.vite/manifest.json` (falling back to `public/build/manifest.json`), mtime- and size-cached so `npm run build` updates take effect without restarting `stoke serve`.
   - Emits deduplicated `<link rel="stylesheet">`, `<link rel="modulepreload">` for transitive chunk imports, and `<script type="module">` tags (including validated `sha256-`/`sha384-`/`sha512-` SRI `integrity` attributes when present).
   - Accepts either variadic string arguments (`vite('a.css', 'b.js')`) or a list (`vite(['a.css', 'b.js'])`).

### How `asset(...)` Resolves Static Files

- Normalizes a path under `public/` into a safe, percent-encoded root-relative URL (e.g. `asset('favicon.svg')` → `/favicon.svg`, `asset('fonts/Inter Variable.woff2')` → `/fonts/Inter%20Variable.woff2`).
- Rejects empty paths, traversal (`..`), backslashes, control characters, and external schemes (`http://`, `https://`, `//`, `javascript:`, `data:`).
- `stoke validate` (`LinkChecker`) verifies every local `<link rel="stylesheet|icon|apple-touch-icon|modulepreload">`, `<script src>`, `<img>`, and `<a>` target against `public/` (percent-decoded safely) and configured media disks.

### Pairing with Live Preview Click-to-Edit (`stoke_field` & `stoke_block`)

Starter templates also include preview-only `{{ stoke_field('title') }}` markers inside opening HTML tags (and automatic root-tag block instrumentation via `{{ render_blocks(...) }}`) so editors can click directly on rendered text or blocks inside Split-Screen Live Preview without adding any wrapper `<div>`s or leaking attributes/JS into public SSR or static exports. See [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md).

---

## 4. Customizing Styles, Scripts & Tooling

### Tailwind CSS v4 Tokens & Typography

Edit `resources/css/site.css` to customize your palette, fonts, or utilities:

```css
@import 'tailwindcss';
@plugin "@tailwindcss/typography";

@source "../../templates/**/*.html";
@source "../../templates/**/*.jinja";
@source "../js/**/*.js";

@theme {
  --color-canvas: #fafafb;
  --color-surface: #ffffff;
  --color-ink: #1b1b1f;
  --color-muted: #56565f;
  --color-line: #e4e4e8;
  --color-accent: #1b1b1f;
  --color-signal: #ff5a4d;
}
```

### Adding Progressive JS Libraries (Alpine.js, HTMX, TypeScript)

Because `resources/js/site.js` is a standard Vite+ ES module entry, you can drop in any progressive enhancement library:

```bash
npm install alpinejs
```

```js
import Alpine from 'alpinejs';
window.Alpine = Alpine;
Alpine.start();
```

To use TypeScript, rename `resources/js/site.js` → `resources/js/site.ts`, update `vite.config.js` `input` and `{{ vite('resources/css/site.css', 'resources/js/site.ts') }}` in `templates/layouts/base.html`, and run `npm run build`.

### Formatting, Linting & Building with Vite+

```bash
npm run check       # Runs `vp check` (oxfmt + oxlint on JS/CSS/config, ignoring CMS flat files)
npm run check:fix   # Runs `vp check --fix`
npm run build       # Compiles hashed production assets into `public/build/`
```

---

## 5. Production Builds, Static Export & CP Asset Isolation

- **Control Panel isolation (`/vendor/stoke-cp/`):** Stoke's Control Panel assets live exclusively under `public/vendor/stoke-cp/` (URL prefix `/vendor/stoke-cp/`, HMR file `public/vendor/stoke-cp/hot`) and are embedded inside the `stoke` binary at compile time. Your site completely owns `public/build/`, `public/hot`, and `vite.config.*` with zero collisions.
- **Dynamic server deploys (`stoke serve`):** Run `npm ci && npm run build` during your build step so compiled `public/build/assets/*` and `public/build/manifest.json` exist on disk before starting `stoke serve`.
- **Static export (`stoke build --static`):** Forces manifest mode (`allow_vite_hmr = false`), copies `public/**` (including `public/build/assets/*`, `favicon.svg`, and fonts) into `dist/`, strictly excludes `public/hot`, `public/build/manifest.json`, dotfiles, symlinks, and `public/vendor/stoke-cp/`, skips any path already claimed by CMS routes/SEO feeds, and verifies every exported link, stylesheet, script, and image exists on disk.
