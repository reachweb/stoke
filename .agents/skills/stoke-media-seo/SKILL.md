---
name: stoke-media-seo
description: Manage Stoke CMS media assets, sidecar .meta/*.yaml metadata, focal points, responsive image transforms, seo_head() metadata, JSON-LD, Open Graph, hreflang, sitemaps, and RSS feeds. Use when configuring image presets, wiring responsive pictures, overriding SEO tags, or troubleshooting /img/* 403 errors, missing alt warnings, or sitemap visibility.
---

# Stoke Media Pipeline & Zero-Plugin SEO

Stoke ships a pure-Rust responsive image transform pipeline (`fast_image_resize` + WebP/AVIF + HMAC URL signing) and a zero-plugin SEO engine directly inside the binary.

## Asset Storage & Sidecar `.meta/*.yaml` Contract

- **Disk root & S3 multi-disk:** Default local public assets live in `storage/app/public/assets/` (`storage.asset_root`, or `storage.disks.<default_disk>.root`). Setting `storage.default_disk` to a `driver: s3` disk in `config/stoke.yaml` automatically wires `LaravelStorageDisk` / `StokeDiskMediaAdapter` (`S3Disk::{prefix, path_style, connect_timeout, timeout}`) for uploads, sidecars, responsive image transforms, and MCP asset discovery.
- **Public media delivery (`stoke serve`):** Local `visibility: public` disks are served directly under the default disk's local `url` prefix (`/assets/*` by default), behind `public/` static files (including any existing `public/assets` symlink) and ahead of CMS page fallback routing — no `public/assets` symlink is required. Responses send `X-Content-Type-Options: nosniff`, BLAKE3 `ETag` / `304`, and sandbox CSP (`default-src 'none'; style-src 'unsafe-inline'; sandbox`) on SVGs and non-raster files (plus `Content-Disposition: attachment` for non-images), while strictly blocking `.meta/` sidecars, dotfiles, traversal, and symlinks.
- **Upload security:** `LimitUploads` dynamically tracks `media.max_upload_bytes` (plus multipart framing headroom), while `MediaService` inspects magic bytes against `media.allowed_mime_types`, caps dimensions (`media.max_width` / `media.max_height`), enforces `media.max_upload_bytes`, and strips scripts/event handlers from SVGs via an allowlist sanitizer.
- **Sidecar metadata:** Stored next to each asset at `<dir>/.meta/<filename>.yaml` in Git-friendly YAML 1.2 (max 64 KiB). When files are copied straight into `storage/app/public/assets/` outside the Control Panel, run `stoke assets:sync` to generate missing `.meta/*.yaml` sidecars (intrinsic raster/SVG dimensions, MIME type, size, BLAKE3 hash) while preserving existing editorial fields (`alt`, `caption`, `credit`, `focal_point`, `custom`).
- **Control Panel Git tracking (`git.track_media`):** Enabled by default (`true`, overridable via `STOKE_GIT_TRACK_MEDIA`). Includes the active local media folder and its `.meta/*.yaml` sidecars in `/cp/git` status, diffs (with binary file handling), manual commits, and `git.auto_commit` while keeping SQLite databases, caches, logs, private storage, sensitive extensions, and symlinks strictly blocked. Has no effect on remote disks (such as S3).

### Valid Sidecar Metadata Example (`storage/app/public/assets/hero/.meta/studio.webp.yaml`)

```yaml
alt: Minimalist architectural studio desk bathed in morning light
caption: Main editorial studio workspace
credit: Photo by Stoke Studio
focal_point:
  - 0.5
  - 0.35
width: 1920
height: 1280
mime_type: image/webp
bytes: 184320
```

- `alt`: Plain string (`alt: "..."`) for single-language sites, OR a per-site YAML map (`alt: { el: "...", en: "..." }`) for multi-site projects. `picture()`, augmented `AssetRef.alt`, and `seo_head()` (`og:image:alt` / `twitter:image:alt`) automatically resolve the active site's localized alt text along its fallback chain.
- `focal_point`: `[x, y]` normalized in `0.0..=1.0` (default `[0.5, 0.5]`); controls focal-aware crops for `fit: cover`.
- `mime_type`: Canonical key written by `stoke-media` (legacy `mime` alias accepted on read).
- Discover available assets, dimensions, alt text, focal points, and preset names with `list_assets`, inspect missing alt text via `stoke://assets/missing-alt` or a single sidecar via `stoke://assets/{path}/meta`, and update sidecars safely with `update_asset_meta` (`alt`, `alt_by_site`, or `site` + `alt` for per-language edits; `expected_etag` optimistic locking; stages `ai_proposals` for `/cp/ai-inbox` under `draft_only_policy` or without `mcp:publish`).

## Responsive Image Transforms (`/img/*`)

Stoke serves two transform routes backed by content-addressed BLAKE3 caching (`storage/cache/images/`, `Cache-Control: public, max-age=31536000, immutable`):

| Route | Signing Requirement | Use Case |
| :--- | :--- | :--- |
| `/img/{preset}/{path}` | Unsigned (preset locked in `config/stoke.yaml`) | Standard named presets (`thumb`, `card`, `hero`, `og`) |
| `/img/custom/{path}?w=800&fm=webp&q=82&s=<hmac>` | **Mandatory HMAC-SHA256 signature** (`403` if missing/tampered) | Ad-hoc dimensions emitted automatically by `\| image(...)` and `picture()` |

### Template Helpers (Preferred Over Raw `/storage/...` Paths)

```html
{# 1. Responsive <picture> with AVIF + WebP <source>, fallback <img>, intrinsic width/height, and sidecar alt #}
{{ picture(entry.featured_image, preset="hero", sizes="(min-width: 1024px) 1200px, 100vw", class="hero-img", loading="eager") }}

{# 2. Direct signed transform URL via the image filter #}
<img
  src="{{ entry.featured_image | image(preset='card') }}"
  alt="{{ entry.title }}"
  loading="lazy"
  decoding="async"
>
```

Never hand-construct `/img/custom/...` URLs without the `| image(...)` filter or `picture()` function — unsigned custom transforms always return `403 Forbidden`.

- **AVIF pixel-area limit (`media.max_avif_pixels`):** AVIF encoding caps output pixel area (`width * height`) at `2,073,600` pixels (`1920x1080`) by default to keep encoding fast and memory-bounded (configurable up to `16,777,216` via `media.max_avif_pixels` in `config/stoke.yaml`). `picture()` automatically omits AVIF `<source>` widths that exceed `media.max_avif_pixels` while preserving WebP/fallback widths; `stoke validate` flags explicit AVIF presets or `| image(..., fm='avif')` URLs that exceed the limit.

## Zero-Plugin SEO Engine (`seo_head()`)

Place `{{ seo_head() }}` inside `<head>` in `templates/layouts/base.html` (see `.agents/skills/stoke-templating/SKILL.md`). It automatically emits:

- `<title>` (entry title + site suffix; omits duplicate suffix on homepage `/`; supports `{% set seo_title = ... %}` in child templates; error pages like `404` automatically check `globals.seo.not_found_title` / `error_404_title` and locale translations `errors.404.title` or `"Page not found"` before falling back to `404 — Site name`)
- `<meta name="description">` (precedence: kwarg -> `seo_description` -> `excerpt` -> truncated Markdown body -> `globals.seo` default, capped at 160 chars)
- `<link rel="canonical">` (validates safe `http(s)://` or site-relative URL; rejects `javascript:`/`data:`)
- `<meta name="robots" content="noindex, nofollow">` automatically on drafts, preview sessions, 4xx/5xx error pages, and entries with `seo_noindex: true`
- **Open Graph & Twitter Cards:** `og:title`, `og:description`, `og:type`, `og:url`, `og:locale` (and `og:locale:alternate` across multi-site translations; uses optional per-site `og_locale` such as `el_GR` / `en_US` from `config/stoke.yaml` when set, falling back to `locale` so `<html lang>` and `hreflang` can stay bare `el` / `en`), `og:image` (precedence: kwarg -> `seo_image` -> `featured_image` -> `image` -> `globals.seo.default_og_image`, auto-transformed via the `1200x630` `og` preset), `twitter:card`, `twitter:site`, `twitter:creator`
- **Multi-site reciprocal `hreflang`:** Automatically links published, indexable sibling translations sharing `origin_id`, plus `x-default`
- **2026-compliant JSON-LD `@graph`:** Escaped via `serialize_json_ld_safe` (prevents `</script>` and `<!--` breakout). Emits one shared origin-anchored `Organization` (`https://example.com/#organization`) and `WebSite` (`https://example.com/#website`, with multi-locale `inLanguage` array on same-origin multi-site installs), raw uncropped `organization_logo` (never run through the 1200x630 `og` preset), plus `WebPage` (homepage), `BlogPosting`/`Article` (dated entries), `CollectionPage` (archives), and `BreadcrumbList` (structured ancestors). Extend `@graph` inside the single `<script type="application/ld+json">` tag by passing `seo_head(json_ld={...})` (single node or list of nodes, e.g. `MobileApplication`) or setting `{% set seo_json_ld = ... %}` in a child template.

### Per-Entry `seo` Fieldset & Global `seo` Overrides

Import `fieldsets/seo.yaml` with `prefix: seo_` in any Blueprint to unlock per-entry overrides read directly by `seo_head()`:

| Resolved Field Handle | Effect |
| :--- | :--- |
| `seo_title` | Overrides `<title>` and `og:title` |
| `seo_description` | Overrides `<meta name="description">` and `og:description` |
| `seo_image` | Overrides `og:image` and Twitter image |
| `seo_noindex` | Emits `robots: noindex` and excludes entry from `/sitemap.xml`, RSS, and `hreflang` clusters (inherited across sites if non-localizable) |
| `seo_canonical` | Overrides canonical URL (external canonicals auto-exclude entry from `/sitemap.xml` and `hreflang`) |
| `seo_schema_type` | Optional JSON-LD `@type` override (e.g., `Article`, `NewsArticle`, `WebPage`) |

Optional `content/globals/seo.yaml` keys recognized automatically: `default_og_image`, `organization_logo`, `same_as` (social profile URL list), `twitter_site`, `twitter_creator`.

## Built-In SEO Endpoints

| Endpoint | Behavior |
| :--- | :--- |
| `/sitemap.xml` | Lists all published, non-future, indexable entries with `lastmod` and `xhtml:link` multi-site alternates. Excludes drafts, `seo_noindex`, and external canonicals. |
| `/robots.txt` | Emits crawler rules and canonical `Sitemap:` URL for the active host. |
| `/rss/{collection}.xml` | RSS 2.0 feed for dated collections (up to 50 recent published, non-`seo_noindex` entries, safe CDATA escaping). |

## AI & MCP Bulk Alt-Text & SEO Workflows

- **MCP Prompts (`mcp:read`):** Use `generate_alt_text` (`folder`, `limit`, `locale`, `style`) to pull raster images missing alt text with dimensions, ETags, and backlinks for `update_asset_meta`, or `fill_seo_metadata` (`collection`, `entry_id`, `site`, `limit`, `overwrite`) to inspect missing SEO fields (supporting both top-level `seo_*` and nested `seo` group Blueprint handles) for ETag-safe `upsert_entry` updates.
- **Durable CP Batch Workflows (`queue = "ai"`):** `AiBulkAltTextWorkflow` (`stoke.ai_bulk_alt_text`, up to 50 raster assets) and `AiBulkSeoMetaWorkflow` (`stoke.ai_bulk_seo`, up to 50 entries) run per-item memoized steps and stage proposals in `/cp/ai-inbox` without mutating live `.meta/*.yaml` or published entries until approved.
- **Headless CLI:** Run `stoke ai:alt-text [--folder <dir>] [--missing] [--apply]` for raster sidecars and `stoke ai:seo-fill [--collection <handle>] [--entry <id>] [--site <handle>] [--missing] [--stage-review | --apply | --dry-run] [--limit <n>]` for collection entries (dry-run by default).

## Verification Workflow

- Call `render_route_preview(uri=...)` to inspect resolved `<title>`, `meta_description`, and full `seo_head()` markup.
- Call `check_broken_links(check_images=true)` to detect broken local image paths and `<img>` elements missing `alt` attributes.

## Anti-Patterns

- Never hardcode raw `<title>`, `og:*`, or hand-written JSON-LD `<script>` tags alongside `seo_head()` (causes duplicate meta tags).
- Never bypass `| image(...)` or `picture()` with unoptimized 5 MB raw uploads in hero sections.
- Never omit `alt` on `<img>` tags; populate `.meta/*.yaml` `alt` on uploaded assets and use `alt=""` only for purely decorative images.
- Never link directly to draft or `seo_noindex` assets/entries expecting them in `/sitemap.xml`.
