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
6. **`entry`:** Augmented current entry (`entry.id`, `entry.slug`, `entry.uri`, `entry.title`, `entry.published_at`, `entry.body_html`, `entry.<field>`, `entry.raw.<field>`). Entry fields are also promoted to top-level variables for concise access.
7. **`request`:** `{ host, path, matched_path, query }` — sanitized query params live exclusively under `request.query.<key>`.

## Template Resolution Fallback Order

- **Entry:** `entry.template` -> `collection.template` -> `{collection}/show.html` -> `default.html`
- **Collection archive:** `{collection}/index.html` -> `default.html`
- **Taxonomy term:** `taxonomy.template` -> `{taxonomy}/term.html` -> `{taxonomy}/show.html` -> `default.html`
- **Taxonomy index:** `{taxonomy}/index.html` -> `taxonomy/index.html` -> `default.html`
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
| `picture` | `picture(asset, preset="hero", sizes="100vw", class="", loading="lazy", alt=none, widths=[...])` — emits responsive `<picture>` with AVIF/WebP `<source>` and `<img>`. See `.agents/skills/stoke-media-seo/SKILL.md`. |
| `render_blocks` | `render_blocks(blocks)` — dispatches each enabled Replicator/Aesop block to `templates/blocks/<type>.html`. |
| `seo_head` | `seo_head(title=none, description=none, image=none, canonical=none, noindex=none)` — emits `<title>`, meta, OG, Twitter, `hreflang`, and JSON-LD. See `.agents/skills/stoke-media-seo/SKILL.md`. |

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
  {{ seo_head() }}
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
    <h1>{{ entry.title | widont }}</h1>
    {% if entry.published_at %}
      <time datetime="{{ entry.published_at }}">{{ entry.published_at | date_format("%B %-d, %Y") }}</time>
    {% endif %}
    {% if entry.excerpt %}<p>{{ entry.excerpt }}</p>{% endif %}
  </header>
  <div class="prose">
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

- Never inject React, Inertia, or SPA `<script>` bundles into `templates/layouts/base.html`.
- Never write `{{ block.heading }}` inside `templates/blocks/*.html`; use `{{ values.heading }}`.
- Never render raw `<img>` tags without `alt="..."` (`check_broken_links` flags missing `alt` attributes; use `alt=""` for purely decorative images or prefer `picture()`).
- Never use raw `| safe` on plain `text` or `textarea` fields; use `| markdown` for Markdown fields.
