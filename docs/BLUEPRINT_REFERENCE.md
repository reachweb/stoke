# Blueprint, Content Modeling & Templating Reference

Reference for Stoke's YAML 1.2 schemas, flat-file content models, Draft 2020-12 JSON Schema output, and MiniJinja public templates.

## 1. YAML 1.2 and naming rules

Stoke parses schemas, configs, and frontmatter with `serde-saphyr` (YAML 1.2):

- **Strict booleans:** Only `true` and `false` are booleans. Unquoted `yes`, `no`, `on`, and `off` remain strings.
- **Safety limits:** Duplicate mapping keys, merge keys (`<<`), non-finite floats, and files over 1 MiB are rejected. Blueprints, fieldsets, blocks, and entry frontmatter disallow YAML anchors and aliases (`max_anchors: 0`).
- **Unknown keys rejected:** Schema structs use `deny_unknown_fields` so typos fail at load time.
- **Identifiers:** Blueprint, fieldset, block, section, field, and import `prefix` handles must match `^[a-z0-9_]+$` (lowercase snake_case, no hyphens).
- **Nesting caps:** Fieldset `import:` depth and nested container depth (`group` / `replicator` / `aesop`) cap at `8`. Circular imports and circular block references fail load; diamond DAGs are allowed.

## 2. Information architecture and flat-file layout

| Primitive | Disk Path | Blueprint Path | Behavior |
| :--- | :--- | :--- | :--- |
| **Collection** | `content/collections/<handle>/collection.yaml` + `<slug>.md` | `blueprints/collections/<handle>/<bp>.yaml` | Repeatable entries with pattern `route:`, optional archive `{handle}/index.html` |
| **Homepage Collection** | `content/collections/home/collection.yaml` + `home.md` | `blueprints/collections/pages/page.yaml` | Dedicated collection with `route: /` (prevents `/home` collision) |
| **Structured Tree** | `content/trees/collections/<handle>.yaml` | Collection has `structured: true` | Exposes `{parent_uri}` route token and ordered `ancestors` cascade |
| **Dated Collection** | `content/collections/<handle>/YYYY-MM-DD.<slug>.md` | Collection has `dated: true` | Unlocks `{year}`, `{month}`, `{day}` tokens and automatic `/rss/<handle>.xml` |
| **Taxonomy & Terms** | `content/taxonomies/<handle>/taxonomy.yaml` + `<slug>.yaml` | `blueprints/taxonomies/<handle>/<bp>.yaml` | Cross-cutting classification (`/tags` index + `/tags/<slug>` term archive) |
| **Global Set** | `content/globals/<handle>.yaml` | `blueprints/globals/<handle>.yaml` | Site-wide singleton injected as `globals.<handle>` |
| **Navigation Tree** | `content/trees/navigations/<handle>.yaml` | *(Built-in tree structure)* | Resolved via `nav('<handle>')` with `is_current` / `is_parent` active flags |
| **Fieldset** | `fieldsets/<handle>.yaml` | Reusable field group | Expanded via `- import: <handle>` with optional `prefix:` |
| **Global Block** | `blocks/<handle>.yaml` | Namespace `blocks` | Shared by `replicator` and `aesop` sets; top-level `id`, `type`, `enabled` are reserved |

### Collection config (`collection.yaml`)

```yaml
title: Articles
route: /articles/{slug}          # Tokens: {parent_uri}, {slug}, {year}, {month}, {day}, {collection}, {site}, {id}
template: articles/show.html
layout: layouts/base.html
dated: true
structured: false
sort_field: published_at
sort_dir: desc                   # asc | desc
default_blueprint: collections/articles/article
taxonomies:
  - tags
sites: []                        # Empty = all configured sites
revisions: true
```

### Taxonomy config (`taxonomy.yaml`)

```yaml
title: Tags
route: /tags/{slug}              # Tokens: {slug}, {taxonomy}, {site}, {id}
template: tags/term.html
default_blueprint: taxonomies/tags/tag
```

### Structured collection tree (`content/trees/collections/pages.yaml`)

```yaml
tree:
  - entry: 01JFA000000000000000000002
    children: []
```

### Navigation tree (`content/trees/navigations/main.yaml`)

```yaml
title: Main Navigation
max_depth: 2
tree:
  - title: Home
    url: /
  - title: About
    entry_id: 01JFA000000000000000000002
    children: []
```

### Entry frontmatter and status values

Stoke writes Markdown entries with system keys first (`id`, `blueprint`, `title`, `slug`, `status`, `published_at`), then fields in Blueprint order, then an LF-normalized Markdown body.

Valid `status` values: `draft`, `in_review`, `scheduled`, `published`, `archived`.

For multi-site projects (more than one site under `sites:` in `config/stoke.yaml`), store localized files under `content/collections/<col>/<site>/<slug>.md`, `content/globals/<site>/<handle>.yaml`, and `content/trees/navigations/<site>/<handle>.yaml`. Set `origin_id: <origin_entry_id>` to link translations; fields with `localizable: false` (default) inherit from the origin entry.

## 3. Blueprint structure, sections, and fieldsets

```yaml
handle: article
title: Article
description: Long-form dated editorial entry.
icon: file-text
color: "#1B1B1F"
sections:
  main:
    display: Content
    placement: main              # main (default) | sidebar
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
        width: 100               # 25 | 33 | 50 | 66 | 75 | 100
        validate:
          - rule: max_length
            value: 140
      - handle: body
        display: Body
        type: markdown
        localizable: true
  sidebar:
    display: Metadata & SEO
    placement: sidebar
    fields:
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
      - import: seo              # Imports fieldsets/seo.yaml
        prefix: seo_             # Produces seo_title, seo_description, seo_noindex, ...
```

### Reusable fieldset (`fieldsets/seo.yaml`)

```yaml
handle: seo
title: SEO Settings
description: Search metadata and Open Graph overrides consumed by seo_head().
icon: search-check             # Optional; see the names below
fields:
  - handle: title
    display: SEO Title
    type: text
    localizable: true
    validate:
      - rule: max_length
        value: 60
  - handle: description
    display: Meta Description
    type: textarea
    localizable: true
    validate:
      - rule: max_length
        value: 160
  - handle: noindex
    display: Exclude from Search Engines
    type: toggle
    default: false
  - handle: canonical
    display: Canonical URL Override
    type: text
    show_when:
      equals:
        field: noindex
        value: false
    validate:
      - rule: url
```

`icon` sets the fieldset's icon in the Control Panel. Supported [Lucide](https://lucide.dev/icons) names: `book-open`, `briefcase`, `building-2`, `calendar`, `clock`, `code`, `credit-card`, `file-text`, `globe`, `heart`, `image`, `info`, `layout-grid`, `layout-template`, `link`, `lock`, `mail`, `map-pin`, `megaphone`, `message-square`, `palette`, `phone`, `search`, `search-check`, `settings`, `share-2`, `shield-check`, `shopping-cart`, `sparkles`, `star`, `tag`, `user`, `users`, `video`. Without one, or with any other name, the built-in `seo` fieldset keeps its own icon and every other fieldset shows a puzzle piece.

### Global block schema (`blocks/hero.yaml`)

```yaml
handle: hero
namespace: blocks
title: Hero Banner
icon: sparkles
sections:
  main:
    display: Hero Content
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: lead
        display: Lead Copy
        type: textarea
      - handle: cta_label
        display: CTA Label
        type: text
        width: 50
      - handle: cta_url
        display: CTA URL
        type: text
        width: 50
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
```

> **Reserved block keys:** Global blocks under `blocks/` cannot declare top-level fields named `id`, `type`, or `enabled` (those belong to the Replicator/Aesop block envelope).

## 4. All 18 fieldtypes

| `type` | Rust `FieldValue` | Supported `config:` Keys |
| :--- | :--- | :--- |
| `text` | `String` | — |
| `textarea` | `String` | — |
| `markdown` | `String` | — |
| `aesop` | `Aesop(Vec<AesopNode>)` | `sets: [block_handle, ...]`, `allow_markdown_input: bool` (default `true`) |
| `replicator` | `Replicator(Vec<ReplicatorBlock>)` | `blocks: [block_handle, ...]`, `min_items`, `max_items` |
| `slug` | `String` (`^[a-z0-9]+(?:-[a-z0-9]+)*$`) | — |
| `number` | `Integer` / `Float` | `integer: bool`, `step: number` |
| `toggle` | `Bool` | — |
| `select` | `String` / `List` | `options: { key: "Label" }` or `["a", "b"]`, `multiple: bool` (default `false`) |
| `checkboxes` | `List` (unique strings) | `options: { key: "Label" }` or `["a", "b"]` |
| `date` | `Date` (`YYYY-MM-DD`) or `DateTime` (RFC 3339) | `time_enabled: bool` (default `false`) |
| `asset` | `String` (default single) or `List` | `disk: "public"`, `multiple: bool`, `min_items`, `max_items` |
| `entries` | `List` (default multi) or `String` | `collections: ["articles"]`, `multiple: bool`, `min_items`, `max_items` |
| `terms` | `List` (default multi) or `String` | `taxonomies: ["tags"]`, `multiple: bool`, `min_items`, `max_items` |
| `link` | `Map` (`kind: url \| entry \| email`, `label`, `target`, `url`/`entry_id`/`email`) | `collections: ["pages"]` |
| `code` | `String` | `language: "rust"` |
| `color` | `String` (`#RGB`, `#RRGGBB`, `#RRGGBBAA`) | `presets: ["#1B1B1F", "#FF5A4D"]` |
| `group` | `Map` | `fields: [...]` (inline definitions or `import:` directives) |

Multiplicity for `asset`, `entries`, and `terms` resolves in this order: explicit `config.multiple` -> `max_items: 1` (single) -> `max_items > 1` or `min_items` (list) -> default (`asset` is single; `entries` and `terms` are lists).

## 5. Validation rules (`validate:`)

Every rule uses tagged object syntax under `validate:`:

| Rule | Parameters | Behavior |
| :--- | :--- | :--- |
| `required` | *(none)* | Non-empty when visible (shorthand: `required: true` on field) |
| `min_length` / `max_length` | `value: <usize>` | Unicode character count bounds |
| `min` / `max` | `value: <f64>` | Numeric range bounds |
| `regex` | `pattern: "..."`, optional `message: "..."` | Compiled via Rust `regex` at schema load |
| `email` | *(none)* | Structural email validation |
| `url` | *(none)* | Accepts absolute `http(s)://` URLs or site-relative `/path` |
| `unique_in_collection` | *(none)* | Unique across sibling entries in the same `(collection, site)` |
| `allowed_values` | `values: ["a", "b"]` | Explicit string allowlist |
| `allowed_mime_types` | `types: ["image/webp", "image/*"]` | Asset MIME type constraint |
| `min_items` / `max_items` | `value: <usize>` | List, relation, or Replicator item count bounds |

## 6. Conditional visibility (`show_when` / `hide_when`)

A field is visible when `show_when` is `true` (default `true`) and `hide_when` is `false` (default `false`). Hidden fields skip `required` checks and emit a `hidden_field_has_value` warning if populated.

Operators (externally tagged snake_case):
- `equals: { field, value }` / `not_equals: { field, value }`
- `truthy: { field }` (non-coercive truthiness: `null`, `false`, `""`, `0`, `[]`, and `{}` are falsy; `"0"` and `"false"` are truthy)
- `in: { field, values: [...] }`
- `all: { conditions: [...] }` / `any: { conditions: [...] }` / `not: <expr>`

**Two-scope lookup:** Inside `group`, `replicator`, or `aesop` blocks, field paths resolve relative to the enclosing object; prefix with `root.<path>` to read top-level entry fields. Importing a fieldset with `prefix: seo_` rewrites scope-relative condition paths while leaving `root.*` unchanged.

## 7. Draft 2020-12 JSON Schema output

Blueprints compile via `stoke-core::schema::compile_blueprint_to_json_schema` (exposed through MCP `get_blueprint_json_schema`, `stoke://blueprints/{namespace}/{handle}/schema.json`, and the CP Blueprint preview):

- Emits `"$schema": "https://json-schema.org/draft/2020-12/schema"` and `"additionalProperties": false`.
- Maps every `FieldType` and `ValidationRule` to JSON Schema keywords (`minLength`, `maxLength`, `minimum`, `maximum`, `pattern`, `format`, `enum`, `minItems`, `maxItems`).
- Compiles `replicator` and `aesop` block sets into discriminated `oneOf` unions keyed by `"type": { "const": "<block_handle>" }`.
- Adds Stoke extension keywords (`x-stoke-field-type`, `x-stoke-conditional-required`, etc.) used by the Control Panel's `Ajv2020` form resolver (`resources/js/lib/blueprintResolver.ts`).

## 8. MiniJinja public templating and Data Cascade

Public pages render server-side from `templates/**/*.html` (or `.jinja`) with `AutoEscape::Html`, recursion limit `64`, VM instruction fuel cap `1_000_000`, block partial depth cap `8`, and relation hydration depth cap `3`.

### 7-layer Data Cascade

Merged from lowest to highest priority (protected keys `config`, `site`, `globals`, `nav`, `navs`, `collection`, `taxonomy`, `term`, `ancestors`, `entry`, `request` cannot be shadowed):

1. `config` / `site` — `config.brand.*` and active `site.*` (`handle`, `name`, `locale`, `url_prefix`, `url`).
2. `globals` — `globals.<handle>.<field>` (with `globals.site` merged into `site.*`, protecting routing keys).
3. `nav` / `navs` — Resolved navigation trees (`nav.<handle>`) with `title`, `url`, `target`, `is_current`, `is_parent`, `children`.
4. `collection` / `taxonomy` / `term` — Route metadata, default `layout`, and `template`.
5. `ancestors` — Root-to-parent chain for structured collections (non-null fields inherit down the tree).
6. `entry` — Lazy-hydrated current entry (`entry.id`, `entry.slug`, `entry.uri`, `entry.title`, `entry.published_at`, `entry.body_html`, `entry.<field>`, `entry.raw.<field>`), also promoted to top-level variables.
7. `request` — `{ host, path, matched_path, query }` with sanitized query params scoped to `request.query`.

### Template resolution fallback order

| Route Type | Resolution Precedence |
| :--- | :--- |
| **Entry** | `entry.template` -> `collection.template` -> `{collection}/show.html` -> `default.html` |
| **Collection Archive** | `{collection}/index.html` -> `default.html` |
| **Taxonomy Term** | `taxonomy.template` -> `{taxonomy}/term.html` -> `{taxonomy}/show.html` -> `default.html` |
| **Taxonomy Index** | `{taxonomy}/index.html` -> `taxonomy/index.html` -> `default.html` |
| **Errors** | `errors/404.html` -> `404.html` (and `errors/500.html` -> `500.html`) |

### Built-in filters

| Filter | Usage | Description |
| :--- | :--- | :--- |
| `markdown` | `{{ body \| markdown }}` | Renders Markdown to Ammonia-sanitized safe HTML |
| `date_format` | `{{ entry.published_at \| date_format("%B %-d, %Y") }}` | Formats RFC 3339 or `YYYY-MM-DD` dates via `chrono` |
| `widont` | `{{ title \| widont }}` | Replaces the final space with `\u{00A0}` to prevent orphan words |
| `truncate_words` | `{{ excerpt \| truncate_words(24, "...") }}` | Truncates prose to `n` words with optional suffix |
| `reading_time` | `{{ entry.body_markdown \| reading_time(200) }}` | Whole-minute reading time estimate (default 200 WPM) |
| `slugify` | `{{ label \| slugify }}` | Lowercase ASCII URL slug |
| `absolute_url` | `{{ entry.uri \| absolute_url }}` | Joins relative path with active `site.url` (or explicit base arg) |
| `image` | `{{ cover \| image(preset="card") }}` or `image(w=800, fm="webp", q=82)` | Emits preset `/img/{preset}/...` or HMAC-signed `/img/custom/...` URL |

### Built-in global functions

| Function | Signature | Description |
| :--- | :--- | :--- |
| `collection` | `collection(handle, sort="published_at:desc", limit=10, offset=0, page=none, per_page=10, site=none, site_fallback=false, where={...}, taxonomy=none, term=none)` | Queries visible `LazyEntry` items (or `{ items, total, page, per_page, total_pages, has_prev, has_next }` when `page` is set) |
| `entry_by_id` | `entry_by_id(id)` | Hydrates a single visible `LazyEntry` by ULID or `none` |
| `nav` | `nav(handle)` | Returns resolved navigation nodes with `is_current` / `is_parent` |
| `taxonomy` | `taxonomy(handle)` | Returns taxonomy metadata and terms with visible entry counts |
| `global` | `global(handle)` | Returns the resolved global set map |
| `picture` | `picture(asset, preset="hero", sizes="100vw", class="", loading="lazy", alt=none, widths=[...])` | Emits responsive `<picture>` with AVIF & WebP `<source>`, fallback `<img>`, intrinsic dimensions, and sidecar `alt` |
| `render_blocks` | `render_blocks(entry.blocks)` | Dispatches enabled Replicator/Aesop blocks to `templates/blocks/<type>.html` (read block fields as `values.<field>`); auto-instruments root tags during CP Live Preview |
| `stoke_field` | `stoke_field(path, label=none)` | Emits preview-only `data-stoke-field` (and optional `data-stoke-label`) in CP Live Preview; nothing on public SSR, static export, or MCP previews |
| `stoke_block` | `stoke_block(block, field=none)` | Emits preview-only `data-stoke-block` / `data-stoke-block-type` for custom block loops in CP Live Preview; nothing outside CP Live Preview |
| `seo_head` | `seo_head(title=none, description=none, image=none, canonical=none, noindex=none)` | Emits `<title>`, meta description, canonical, robots, Open Graph, Twitter Cards, reciprocal `hreflang`, RSS link, and `</script>`-safe JSON-LD `@graph` |
| `vite` | `vite('resources/css/site.css', 'resources/js/site.js')` or `vite([...])` | Emits local Vite+ HMR tags in `APP_ENV=local` when `public/hot` is active, or hashed `/build/assets/*` tags (with `modulepreload` & SRI) from `public/build/manifest.json` in production, `stoke validate`, and `stoke build --static`. See [docs/FRONTEND.md](FRONTEND.md). |
| `asset` | `asset('favicon.svg')` | Resolves a file under `public/` to a percent-encoded root-relative URL (`/favicon.svg`) |

### Click-to-Edit markers (`stoke_field` & `stoke_block`)

Put `{{ stoke_field('...') }}` inside an opening HTML tag to make that field clickable in Split-Screen Live Preview (`Cmd+Shift+P` / `Cmd+Shift+E`):

```jinja
<h1 {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
<span {{ stoke_field('author') }}>{{ entry.author.title }}</span>
<p {{ stoke_field('seo.meta_title', label='SEO Title') }}>{{ entry.seo.meta_title }}</p>
{{ render_blocks(entry.blocks) }}
```

Both helpers emit nothing on public SSR, `stoke build --static`, and MCP `render_route_preview`. `render_blocks()` adds `data-stoke-block` / `data-stoke-block-type` onto each single-root partial's opening tag during Live Preview without extra wrapper `<div>`s; use `{{ stoke_block(block, field='blocks') }}` for custom loops or multi-root partials. See [`docs/LIVE_PREVIEW.md`](LIVE_PREVIEW.md) for path mapping, block quick actions, and security rules.
