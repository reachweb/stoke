# Frontend & Asset Pipeline

Stoke renders public pages server-side with MiniJinja and leaves your site's Vite+ (`vp`), Tailwind CSS v4, and JS setup under your control, separate from the React/Inertia Control Panel.

## 1. Starter modes (`stoke init --frontend`)

`stoke init` supports two frontend modes across all three presets (`minimal`, `editorial`, `agency`):

### Default: `--frontend vite` (Vite+ & Tailwind CSS v4)

```bash
stoke init --name "Fieldnotes" --preset editorial
```

Scaffolds:
- `package.json`: declares `"engines": { "node": "^22.18.0 || ^24.11.0 || >=26.0.0" }` and scripts (`dev`, `build`, `check`, `check:fix`) using Vite+ (`vite-plus@^1.11.1`, `@tailwindcss/vite@^4.3.5`, `tailwindcss@^4.3.5`, `@tailwindcss/typography@^0.5.19`, `laravel-vite-plugin@^3.2.1`, pinned `@voidzero-dev/vite-plus-core@^8.4.4001`).
- `vite.config.js`: configures `laravel-vite-plugin` (`input: ['resources/css/site.css', 'resources/js/site.js']`, `refresh: ['templates/**', 'content/**']`), `@tailwindcss/vite`, and `fmt`/`lint` ignores so `vp check --fix` skips Stoke's flat files and local AI directories (`content/`, `blueprints/`, `fieldsets/`, `blocks/`, `config/`, `templates/`, `.agents/`, `.claude/`, `herd.yml`, `AGENTS.md`, `CLAUDE.md`).
- `resources/css/site.css`: Tailwind CSS v4 entry with `@plugin "@tailwindcss/typography"`, `@source` globs for `templates/**/*.html`, `templates/**/*.jinja`, and `resources/js/**/*.js`, plus `@theme` tokens.
- `resources/js/site.js`: vanilla ES module for the mobile nav toggle (`[data-nav-toggle]` / `[data-nav-menu]`, `aria-expanded`, `Escape` key).
- `public/favicon.svg`: starter SVG icon loaded via `{{ asset('favicon.svg') }}`.
- Pre-compiled bundle (`public/build/manifest.json`, `public/build/assets/site-starter.css`, `public/build/assets/site-starter.js`) so `stoke init`, `stoke validate --strict`, `stoke serve`, and `stoke build --static` work before `npm install`.

### Static mode: `--frontend none`

```bash
stoke init --name "Static Notes" --preset minimal --frontend none
```

Skips `package.json`, `vite.config.js`, and `resources/`. Writes standalone CSS to `public/css/site.css` and loads it with `<link rel="stylesheet" href="{{ asset('css/site.css') }}">` and no JavaScript.

## 2. Local development (`stoke dev`)

Run Stoke's HTTP server and the Vite+ dev server together in one terminal with prefixed logs (`[stoke]`, `[vite+]`, `[reverb]`):

```bash
npm install
stoke dev
```

### Flags

| Flag | Default | Purpose |
| :--- | :--- | :--- |
| `--host <addr>` | `127.0.0.1` | Bind address passed to `stoke serve` |
| `--port <port>` | `8000` | Port passed to `stoke serve` |
| `--reverb` | `false` | Also run `stoke reverb:start` for Split-Screen Live Preview |
| `--no-frontend` | `false` | Run `stoke serve` without the frontend dev server |
| `--pm <runner>` | `auto` | Force `auto`, `vp`, `npm`, `pnpm`, or `bun` (`auto` checks `node_modules/.bin/vp` -> `pnpm-lock.yaml` -> `bun.lock`/`bun.lockb` -> `npm`) |
| `--path <dir>` | current dir | Target Stoke workspace directory |

### Shutdown and `public/hot` cleanup

- On `Ctrl-C`, `SIGTERM`, or an early exit from `stoke serve`, `stoke dev` sends `SIGTERM` to each child process group so `laravel-vite-plugin` can remove `public/hot`. After 2 seconds it falls back to `SIGKILL` and deletes any leftover regular `public/hot` file.
- Under `--pm auto`, if `node_modules/` isn't installed yet, `stoke dev` warns and serves the prebuilt starter bundle.

### Control Panel Inertia DevTools (`INERTIA_DEVTOOLS_ENABLED=true`)

To enable `laravel-rust`'s Inertia DevTools recorder locally, add this to `.env` (or prefix `stoke dev`):

```bash
APP_ENV=local
INERTIA_DEVTOOLS_ENABLED=true
# Optional: allow custom local dev domains beyond localhost / 127.0.0.1
# INERTIA_DEVTOOLS_HOSTS=localhost,*.test
```

`stoke dev` forwards your environment to `stoke serve`. With `APP_ENV=local` and `INERTIA_DEVTOOLS_ENABLED=true`, Stoke records Control Panel Inertia visits, partial reloads, live-prop refreshes, and Precognition checks in memory, redacting passwords, secrets, tokens, cookies, and `Authorization` headers. It exposes `GET /_inertia/devtools/entries/{id}` to loopback and allowlisted local hosts for the Inertia DevTools browser extension, turns off outside `APP_ENV=local`, and never touches public routes.

## 3. Template helpers: `vite()` and `asset()`

Stoke registers two MiniJinja globals for public templates (see [docs/BLUEPRINT_REFERENCE.md](BLUEPRINT_REFERENCE.md)):

```jinja
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" type="image/svg+xml" href="{{ asset('favicon.svg') }}">
  {{ seo_head() }}
  {{ vite('resources/css/site.css', 'resources/js/site.js') }}
</head>
```

### How `vite(...)` resolves assets

1. **Local HMR (`APP_ENV=local` + valid `public/hot`):**
   - Active only when `APP_ENV=local` and the current `RenderScope` permits HMR.
   - Reads `public/hot` (rejecting symlinks, files over 512 bytes, credentials, paths, queries, and unsafe characters) and outputs `<script type="module" src="<origin>/@vite/client"></script>` plus entry `<link>` and `<script type="module">` tags.
   - Split-Screen Live Preview (`/cp/preview/{token}`) extends its iframe `Content-Security-Policy` with that validated `public/hot` HTTP/WebSocket origin while `APP_ENV=local`.
2. **Production / manifest mode (non-local environments, `stoke validate`, and `stoke build --static`):**
   - Ignores `public/hot`.
   - Reads `public/build/.vite/manifest.json` (falling back to `public/build/manifest.json`), cached by mtime and size so `npm run build` updates take effect without restarting `stoke serve`.
   - Outputs deduplicated `<link rel="stylesheet">`, `<link rel="modulepreload">` for chunk imports, and `<script type="module">` tags, including validated `sha256-`/`sha384-`/`sha512-` SRI `integrity` attributes when present.
   - Accepts variadic strings (`vite('a.css', 'b.js')`) or a list (`vite(['a.css', 'b.js'])`).

### How `asset(...)` resolves static files

- Turns a path under `public/` into a percent-encoded root-relative URL (`asset('favicon.svg')` -> `/favicon.svg`, `asset('fonts/Inter Variable.woff2')` -> `/fonts/Inter%20Variable.woff2`).
- Rejects empty paths, `..` traversal, backslashes, control characters, and external schemes (`http://`, `https://`, `//`, `javascript:`, `data:`).
- `stoke validate` (`LinkChecker`) checks every local `<link rel="stylesheet|icon|apple-touch-icon|modulepreload">`, `<script src>`, `<img>`, and `<a>` target against `public/` (percent-decoded safely) and configured media disks.

### Live Preview Click-to-Edit (`stoke_field` and `stoke_block`)

Starter templates include preview-only `{{ stoke_field('title') }}` markers on opening HTML tags, and `{{ render_blocks(...) }}` instruments block root tags during Split-Screen Live Preview without adding wrapper `<div>`s or emitting anything on public SSR or static exports. See [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md).

## 4. Customizing styles, scripts, and tooling

### Tailwind CSS v4 tokens and typography

Edit `resources/css/site.css` to change colors, fonts, or utilities:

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

### Adding JS libraries (Alpine.js, HTMX, TypeScript)

`resources/js/site.js` is a standard Vite+ ES module entry, so you can install any library you want:

```bash
npm install alpinejs
```

```js
import Alpine from 'alpinejs';
window.Alpine = Alpine;
Alpine.start();
```

To use TypeScript, rename `resources/js/site.js` to `resources/js/site.ts`, update `input` in `vite.config.js` and `{{ vite('resources/css/site.css', 'resources/js/site.ts') }}` in `templates/layouts/base.html`, then run `npm run build`.

### Formatting, linting, and building with Vite+

```bash
npm run check       # Runs `vp check` (oxfmt + oxlint on JS/CSS/config, ignoring CMS flat files)
npm run check:fix   # Runs `vp check --fix`
npm run build       # Compiles hashed production assets into `public/build/`
```

## 5. Production builds, static export, and CP asset isolation

- **Control Panel isolation (`/vendor/stoke-cp/`):** Control Panel assets live under `public/vendor/stoke-cp/` (URL prefix `/vendor/stoke-cp/`, HMR file `public/vendor/stoke-cp/hot`) and are embedded in the `stoke` binary at compile time. Your site owns `public/build/`, `public/hot`, and `vite.config.*`.
- **Server deploys (`stoke serve`):** Run `npm ci && npm run build` during your build step so `public/build/assets/*` and `public/build/manifest.json` exist on disk before starting `stoke serve`.
- **Static export (`stoke build --static`):** Forces manifest mode (`allow_vite_hmr = false`) and copies `public/**` (including `public/build/assets/*`, `favicon.svg`, and fonts) into `dist/`. It skips `public/hot`, `public/build/manifest.json`, dotfiles, symlinks, `public/vendor/stoke-cp/`, and paths already claimed by CMS routes or SEO feeds, then checks that every exported link, stylesheet, script, and image exists on disk.
