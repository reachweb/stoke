---
name: stoke-templating
description: Author, scaffold, or debug Zero-JS public MiniJinja templates under templates/. Use when building layouts, collection show/index pages, taxonomy archives, Replicator/Aesop block partials, using Stoke filters or global query functions, or resolving TEMPLATE_COMPILE_ERROR and render_route_preview failures.
---

# Stoke Public MiniJinja Templating

Public pages render purely server-side through Stoke's CMS-owned MiniJinja engine (`templates/**/*.html` and `.jinja`). Zero React or Inertia JavaScript ships on public routes.

## Engine Safety & Isolation Contract

- **Auto-escaping:** `AutoEscape::Html` is enabled for all `.html` and `.jinja` files. Never apply `| safe` to untrusted user input; Stoke's `| markdown`, `seo_head()`, `picture()`, and `render_blocks()` already return sanitized safe HTML.
- **Bounds:** Template recursion limit is `64`; nested `render_blocks()` recursion depth is capped at `8`; `LazyEntry` relation hydration depth is capped at `3` with cycle protection.
- **Template names:** Always relative POSIX paths under `templates/` (e.g., `articles/show.html`, `layouts/base.html`, `blocks/hero.html`). Never use `..` or leading slashes.

## 7-Layer Data Cascade Precedence

Variables merge from lowest to highest precedence. Later layers override earlier top-level keys, while protected namespace keys (`config`, `site`, `globals`, `nav`, `navs`, `collection`, `taxonomy`, `term`, `ancestors`, `entry`, `request`) can never be clobbered by entry fields or query parameters.

1. **`config` / `site`:** Brand settings (`config.brand.name`) and active site (`site.handle`, `site.name`, `site.locale`, `site.url`).
2. **`globals`:** All `content/globals/*.yaml` sets under `globals.<handle>.<field>` (with `globals.site` fields also merged into `site.*`, protecting routing keys).
3. **`nav` / `navs`:** Resolved navigation trees (`nav.<handle>`) with `title`, `url`, `target`, `is_current`, `is_parent`, and `children`.
4. **`collection` / `taxonomy` / `term`:** Route context metadata (`collection.handle`, `collection.title`, `collection.route`).
5. **`ancestors`:** Ordered root-to-parent entries for structured collections (`ancestors` list).
6. **`entry`:** Augmented current entry (`entry.id`, `entry.slug`, `entry.uri` — includes the site `url_prefix`, e.g. `/en/support`, `entry.local_uri` — site-local path without prefix, `entry.title`, `entry.published_at`, `entry.body_html`, `entry.<field>`, `entry.raw.<field>`). Entry fields are also promoted to top-level variables for concise access.
7. **`request`:** `{ host, path, matched_path, query }` — sanitized query params live exclusively under `request.query.<key>`.

## Template Resolution Fallback Order

- **Entry:** `entry.template` -> `collection.template` -> `{collection}/show.html` -> `default.html` (missing template is an error: HTTP `500`, `stoke validate` error, static export error)
- **Collection archive:** `{collection}/index.html` -> `default.html` (optional — falls through to custom routes / `404` when none exists, and links to it fail `stoke validate`)
- **Taxonomy term:** `taxonomy.template` -> `{taxonomy}/show.html` -> `taxonomy/show.html` -> `default.html` (optional — falls through to custom routes / `404` when none exists)
- **Taxonomy index:** `{taxonomy}/index.html` -> `taxonomy/index.html` -> `default.html` (optional — falls through to custom routes / `404` when none exists)
- **Errors:** `errors/404.html` -> `404.html` (and `errors/500.html` -> `500.html`)

## Custom Filters

| Filter | Signature & Output |
| :--- | :--- |
| `markdown` | `{{ text \| markdown }}` — renders Markdown to Ammonia-sanitized safe HTML. |
| `date_format` | `{{ entry.published_at \| date_format("%B %-d, %Y") }}` — formats RFC 3339 or `YYYY-MM-DD` via `chrono`. |
| `widont` | `{{ title \| widont }}` — replaces the final space with `\u{00A0}` to prevent orphan words. |
| `truncate_words` | `{{ excerpt \| truncate_words(24, "...") }}` — trims prose to `n` words with optional suffix. |
| `reading_time` | `{{ entry.body_markdown \| reading_time(200) }}` — integer minute estimate (default 200 WPM). |
| `slugify` | `{{ label \| slugify }}` — URL-safe lowercase ASCII slug. |
| `absolute_url` | `{{ entry.uri \| absolute_url }}` — joins site-relative path with active `site.url` (or optional base arg). |
| `image` | `{{ cover \| image(preset="card") }}` or `image(w=800, fm="webp", q=82)` — signed `/img/...` URL. |

## Global Template Functions

| Function | Signature & Behavior |
| :--- | :--- |
| `collection` | `collection(handle, sort="published_at:desc", limit=10, offset=0, page=none, per_page=10, site=none, site_fallback=false, where={...}, taxonomy=none, term=none)` — returns list of `LazyEntry` items (or paginated object `{ items, total, page, per_page, total_pages, has_prev, has_next }` when `page` is set). Drafts and future entries are hidden automatically on public requests. |
| `entry_by_id` | `entry_by_id(id)` — hydrates a single visible `LazyEntry` by ULID/ID or `none`. |
| `nav` | `nav(handle)` — returns resolved top-level navigation items for `handle`. |
| `taxonomy` | `taxonomy(handle)` — returns terms for taxonomy `handle` with counts and URIs. |
| `global` | `global(handle)` — returns the resolved global set map for `handle`. |
| `translations` | `translations(entry=none, fallback=none)` — returns sibling translations for the current page (entry, term, archive, or explicit `entry`) in `config.sites` order, each with `{ site, locale, name, uri, local_uri, url, is_current, is_default, is_fallback, exists, id, slug, title, status }`. Pass `fallback="home"` to include untranslated sites linked to their site homepage. Also available directly on any entry as `entry.translations`. |
| `picture` | `picture(asset, preset=none, w=none, h=none, fit=none, q=none, widths=[...], sizes=none, class=none, style=none, picture_class=none, loading="lazy", decoding="async", fetchpriority=none, alt=none, focal=none, sources=[...])` — emits responsive `<picture>` with AVIF/WebP `<source>` (skipping AVIF widths over `media.max_avif_pixels`), art-direction `<source media="...">` via `sources=[{ media, src, widths, sizes, preset, w, h, fit, q, focal }]`, constrained fallback `<img>` width when no preset is set, or a plain `<img>` for SVGs. See `.agents/skills/stoke-media-seo/SKILL.md`. |
| `render_blocks` | `render_blocks(blocks)` — dispatches each enabled Replicator/Aesop block to `templates/blocks/<type>.html`. In CP Live Preview, automatically injects `data-stoke-block`, `data-stoke-block-type`, and `data-stoke-block-field` onto each single-root partial's opening tag without adding wrapper `<div>`s. |
| `stoke_field` | `stoke_field(path, label=none)` — emits preview-only `data-stoke-field="<path>"` (plus optional HTML-escaped `data-stoke-label`) strictly during authenticated CP Live Preview renders; returns zero bytes on public SSR, static export, and MCP previews. |
| `stoke_block` | `stoke_block(block, field=none)` — emits preview-only `data-stoke-block="<id>" data-stoke-block-type="<type>"` (plus optional `data-stoke-block-field`) for custom block loops; returns zero bytes outside CP Live Preview. |
| `stoke_entry` | `stoke_entry(entry, label=none)` — emits preview-only `data-stoke-entry="<id>" data-stoke-entry-collection="<collection>"` (plus optional `data-stoke-label`) so cards rendered from `collection()` loops or relations click through to edit in CP Live Preview; returns zero bytes outside CP Live Preview. |
| `seo_head` | `seo_head(title=none, description=none, image=none, canonical=none, noindex=none, json_ld=none)` — emits `<title>`, meta, OG, Twitter, `hreflang`, and JSON-LD `@graph` (pass `json_ld` dict/list or set `seo_json_ld` to append custom schema nodes like `MobileApplication`). See `.agents/skills/stoke-media-seo/SKILL.md`. |
| `vite` | `vite('resources/css/site.css', 'resources/js/site.js')` — emits Vite+ HMR tags in local dev (`public/hot`) or hashed `/build/assets/*` `<link>`/`<script type="module">` tags from `public/build/manifest.json` in production and static exports. |
| `asset` | `asset('favicon.svg')` — resolves a static file path under `public/` to a safe root-relative URL (`/favicon.svg`). |
| `__` | `__("Welcome back, :Name!", name=entry.author)` — translates UI copy from `lang/<locale>.json` for the active `site.locale` (across public SSR, `stoke build --static`, Live Preview, and HTTP MCP previews) with `:name` / `:Name` / `:NAME` placeholder substitution; always HTML auto-escaped, falling back to English passthrough when no translation matches or outside a booted application context (e.g. `stoke mcp` stdio). |
| `trans_choice` | `trans_choice(count, ":count article", ":count articles", count="1,204")` — selects CLDR singular/plural wording from `lang/<locale>.json` for numeric `count` in the active `site.locale` and fills `:count` plus keyword placeholders. Run `stoke lang:publish <locale>` to initialize a site language file. |
| `form` | `form(handle, entry=none, js=false, action=none, class="")` — renders a complete WCAG 2.1 AA Zero-JS HTML form (`POST /forms/{handle}` with signed HMAC token, honeypot, PRG error/old-input recovery, and optional `entry` scoping). Set `js=true` to opt into the standalone `/vendor/stoke-forms/forms.js` progressive script (AJAX, live `show_when`, Precognition blur validation). |
| `form_open` / `form_fields` / `form_honeypot` / `form_errors` / `form_old` / `form_close` | Low-level composable helpers for custom form markup while keeping Stoke's signed HMAC token, honeypot, and PRG flash error/old-input bindings intact. |

## Forms, Automagic Standalone URLs & Static Exports

- **Automagic standalone pages (`/f/{handle}` and `/{site_prefix}/f/{handle}`):** Enable `automagic.enabled: true` on `content/forms/{handle}.yaml` to serve a ready-to-use distraction-free form page (`noindex` by default) with zero custom templates. Override globally with `templates/forms/automagic.html` or per form via `automagic.template`.
- **Custom field/wrapper partials:** Override built-in form rendering via `templates/forms/`. `stoke validate` checks that every `form("...")` reference in `templates/` resolves to an existing form.
- **Static export & caching (`stoke build --static`):** Forms stay compatible with `StaticHtmlCacheMiddleware` (bypassed only when a visitor carries the short-lived `stoke_form_flash` cookie) and static exports via stateless `GET /forms/{handle}/token` refresh.

## Visual Click-to-Edit Markers (Split-Screen Live Preview)

- Place `{{ stoke_field('title') }}` inside an element's opening HTML tag (e.g., `<h1 {{ stoke_field('title') }}>`) so editors can hover and click elements in Split-Screen Live Preview to jump directly to the matching field or Inspector sheet.
- Valid `path` values contain ASCII alphanumeric characters, `_`, `.`, and `-` (`1..=128` bytes, no leading/trailing/consecutive dots), matching Blueprint handles (`title`, `excerpt`, `author`, `seo.meta_title`) or system fields (`slug`, `status`, `published_at`, `body`).
- `render_blocks(entry.blocks)` instruments Replicator and Aesop block partials automatically during CP Live Preview by splicing `data-stoke-block` attributes onto the partial's single root opening HTML tag (zero extra wrapper `<div>`s; falls back to a wrapper `<div>` only when a partial has multiple root siblings or bare text). Use `{{ stoke_block(block) }}` only when manually iterating blocks without `render_blocks()`.
- Links (`<a href="{{ item.uri }}">`) to entries rendered from `collection()`, `entry_by_id()`, `entries` relations, or entry `link` fields automatically click through to edit that entry in a Slideout Drawer during CP Live Preview. Add `{{ stoke_entry(item) }}` on card wrappers (`<article {{ stoke_entry(item) }}>`) for full-card click-through or unrouted collections.
- **Zero public leakage:** `RenderScope.visual_edit_markers` defaults to `false` across public SSR, `stoke build --static`, and MCP `render_route_preview`, so zero `data-stoke-*` overlay bytes ever ship to production HTML.

## Block Partial Contract (`templates/blocks/<type>.html`)

Inside any block partial invoked by `render_blocks(entry.blocks)`:
- `block` is the full block envelope (`block.id`, `block.type`, `block.enabled`, `block.values`).
- `values` is the block's field map — always read fields as `values.<field>` (e.g., `values.heading`), **not** `block.<field>`.
- Parent cascade variables (`site`, `globals`, `nav`, `entry`) remain available.

## Canonical Verified Templates

### Base Layout (`templates/layouts/base.html`)

```html
<!doctype html>
<html lang="{{ site.locale | default('en') }}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" type="image/svg+xml" href="{{ asset('favicon.svg') }}">
  {{ seo_head() }}
  {{ vite('resources/css/site.css', 'resources/js/site.js') }}
</head>
<body>
  <header>
    <a href="/">{{ globals.site.site_name | default(site.name) }}</a>
    <nav aria-label="Primary">
      {% for item in nav('main') %}
        <a href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
      {% endfor %}
    </nav>
  </header>
  <main>
    {% block content %}{% endblock %}
  </main>
  <footer>
    <p>{{ globals.site.tagline | default('') }}</p>
  </footer>
</body>
</html>
```

### Collection Show (`templates/articles/show.html`)

```html
{% extends "layouts/base.html" %}

{% block content %}
<article>
  <header>
    <h1 {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
    {% if entry.published_at %}
      <time datetime="{{ entry.published_at }}" {{ stoke_field('published_at') }}>{{ entry.published_at | date_format("%B %-d, %Y") }}</time>
    {% endif %}
    {% if entry.excerpt %}<p {{ stoke_field('excerpt') }}>{{ entry.excerpt }}</p>{% endif %}
  </header>
  <div class="prose" {{ stoke_field('body') }}>
    {{ entry.body_html | safe }}
  </div>
</article>
{% endblock %}
```

### Collection Archive (`templates/articles/index.html`)

```html
{% extends "layouts/base.html" %}

{% block content %}
<section>
  <h1>{{ collection.title }}</h1>
  {% set posts = collection('articles', sort='published_at:desc', limit=20) %}
  <ul>
    {% for post in posts %}
      <li>
        <a href="{{ post.uri }}">{{ post.title }}</a>
        {% if post.excerpt %}<p>{{ post.excerpt | truncate_words(28) }}</p>{% endif %}
      </li>
    {% endfor %}
  </ul>
</section>
{% endblock %}
```

### Replicator Block Partial (`templates/blocks/hero.html`)

```html
<section class="block-hero" data-block-id="{{ block.id }}">
  <h1>{{ values.heading | widont }}</h1>
  {% if values.lead %}<p>{{ values.lead }}</p>{% endif %}
  {% if values.cta_label and values.cta_url %}
    <a href="{{ values.cta_url }}">{{ values.cta_label }}</a>
  {% endif %}
</section>
```

## MCP Workflow

1. Generate starter templates wired to a Blueprint with `scaffold_template` (`mcp:schema`), which compiles the template via `TemplateEngine::compile_check` before writing and reports `referenced_fields` and `missing_partials`.
2. Inspect rendered HTML, `<title>`, meta description, and microsecond render time without launching a server using `render_route_preview(uri=...)`.
3. Run `validate_project(scope="templates")` and `check_broken_links()` to verify zero syntax errors, zero missing partials, zero dead `href`s, and zero missing `alt` attributes.

## Anti-Patterns

- Never inject Control Panel React/Inertia bundles into `templates/layouts/base.html`; load public site CSS/JS via `vite()` or `asset()`.
- Never write `{{ block.heading }}` inside `templates/blocks/*.html`; use `{{ values.heading }}`.
- Never render raw `<img>` tags without `alt="..."` (`check_broken_links` flags missing `alt` attributes; use `alt=""` for purely decorative images or prefer `picture()`).
- Never use raw `| safe` on plain `text` or `textarea` fields; use `| markdown` for Markdown fields.
