# Split-Screen Live Preview & Click-to-Edit

Inside the Control Panel (`/cp`), Split-Screen Live Preview renders your MiniJinja templates as you edit and lets you click fields or blocks to jump to them in the form. Public HTML stays clean, with no overlay markup or injected JavaScript.

## 1. How Split-Screen Live Preview works

Toggle Split Preview in the Entry Editor with `Cmd+Shift+P` / `Ctrl+Shift+P` or the Split Preview button in the top bar:

1. **In-memory draft overlay:** Opening Split Preview creates a preview token tied to your user and session (`POST /cp/preview/session`). Edits debounce (150ms) to `POST /cp/preview/{token}`, merging unsaved form values over `Arc<ContentGraph>` in memory and storing the rendered HTML in `PreviewStore` with a TTL. No `.md` or `.yaml` file on disk changes.
2. **DOM morphing via `Idiomorph`:** `GET /cp/preview/{token}` loads in a same-origin iframe. Updates broadcast `PreviewUpdated` over Laravel Reverb (`cp.preview.{token}`) and patch the DOM with `Idiomorph.morph`, keeping scroll position, CSS transitions, and media state intact. Only changes to `<head>` assets trigger a full iframe reload. If Reverb is off or disconnects, the pane switches to 1.5s HTTP polling and shows an amber reconnecting bar.
3. **Error recovery:** If a template has a syntax or runtime error, Live Preview keeps the last working HTML visible at 50% opacity (not blurred) under an error card with the template name, line number, error message, **Copy details**, and **Try again**.
4. **Device viewports:** Switch between Desktop (full width), Tablet (`768px`), and Mobile (`390px`) in the 40px preview toolbar, or open the preview in a new tab.

## 2. Instrumenting templates for Click-to-Edit

Click-to-Edit uses three preview-only MiniJinja helpers (`stoke_field`, `stoke_block`, and `stoke_entry`), automatic block instrumentation in `render_blocks()`, and automatic click-through on links to entries returned by `collection()`, `entry_by_id()`, `entries` relation fields, or entry `link` fields. Markers emit only when `RenderScope.visual_edit_markers` is `true` (on in authenticated CP Live Preview; `false` on public SSR, `stoke build --static`, `stoke validate`, and MCP `render_route_preview`).

### Field markers: `{{ stoke_field(path, label=none) }}`

Put `{{ stoke_field('...') }}` inside the opening HTML tag that renders a field:

```jinja
<article class="prose max-w-[68ch]">
  <h1 {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>

  <div class="text-sm text-muted">
    {% if entry.author %}
      <span {{ stoke_field('author') }}>{{ entry.author.title }}</span> ·
    {% endif %}
    {% if entry.published_at %}
      <time datetime="{{ entry.published_at }}" {{ stoke_field('published_at') }}>
        {{ entry.published_at | date_format("%B %-d, %Y") }}
      </time>
    {% endif %}
  </div>

  {% if entry.excerpt %}
    <p {{ stoke_field('excerpt', label='Lead summary') }}>{{ entry.excerpt }}</p>
  {% endif %}

  <div {{ stoke_field('body') }}>
    {{ entry.body.html | safe }}
  </div>
</article>
```

- **Public SSR / static export / MCP preview:** emits nothing (`<h1>...</h1>`).
- **CP Live Preview:** emits `data-stoke-field="title"` (and optional HTML-escaped `data-stoke-label="Lead summary"`).
- **Supported paths:**
  - Main section fields: `'title'`, `'excerpt'`, `'summary'`, `'body'`, etc.
  - Nested `group` fields: `'seo.meta_title'`, `'seo.meta_description'` (switches to the owning section tab in the editor).
  - System / Inspector fields: `'slug'`, `'status'`, `'published_at'` (or `'publishedAt'`), `'body'` / `'body_markdown'`.
  - Sidebar fields: `'author'`, `'tags'`, or any field in a `placement: sidebar` section (opens the floating right-edge `Details` sheet).
- **Path validation:** `path` must be 1–128 ASCII alphanumeric, `_`, `.`, or `-` characters with no leading, trailing, or consecutive dots, quotes, angle brackets, spaces, or control characters. Invalid paths fail closed in Live Preview.

### Automatic block instrumentation in `{{ render_blocks(...) }}`

Any block partial rendered through `{{ render_blocks(entry.blocks) }}` or `{{ render_blocks(entry.body.blocks) }}` is instrumented automatically in CP Live Preview:

- Stoke splices `data-stoke-block="<id>" data-stoke-block-type="<type>"` (plus `data-stoke-block-field="<field>"` for top-level and `group`-nested Replicator/Aesop fields) onto the partial's single root opening tag.
- Single-root partials get no wrapper `<div>`, so CSS Grid, Flexbox, and container queries keep working as written.
- Multi-root or bare-text partials fall back to a wrapping `<div data-stoke-block="...">...</div>`.
- Nested `render_blocks()` calls inside container blocks instrument both the outer container and each inner block.

### Manual block markers: `{{ stoke_block(block, field=none) }}`

For custom block loops outside `render_blocks()`, or to pin the overlay onto a specific element inside a multi-root partial:

```jinja
{% for block in entry.blocks %}
  <section class="card" {{ stoke_block(block, field='blocks') }}>
    <h2>{{ block.values.heading }}</h2>
  </section>
{% endfor %}
```

If a partial's root tag already has `data-stoke-block`, `render_blocks()` skips adding a duplicate.

### Entry markers & `collection()` click-through: `{{ stoke_entry(item, label=none) }}`

When a page renders entries from other collections (via `collection()`, `entry_by_id()`, `entries` relation fields, or entry `link` fields), Live Preview automatically lets editors hover and click `<a href="{{ item.uri }}">` links to open that entry in a Control Panel Slideout Drawer (and refreshes the preview in place on save).

To make an entire card clickable — or to enable click-through on entries from unrouted collections — add `{{ stoke_entry(item) }}` to the card's opening tag:

```jinja
{% for post in collection('articles', sort='published_at:desc', limit=3) %}
  <article {{ stoke_entry(post) }}>
    <h3><a href="{{ post.uri }}">{{ post.title }}</a></h3>
  </article>
{% endfor %}
```

- **Public SSR / static export / MCP preview:** emits nothing (`<article>...</article>`).
- **CP Live Preview:** emits `data-stoke-entry="<id>" data-stoke-entry-collection="<collection>"` (plus optional HTML-escaped `data-stoke-label`) and verifies collection view permissions server-side before enabling click-through.

## 3. Editor and preview interactions

| Interaction | Behavior |
| :--- | :--- |
| **Toggle Click-to-Edit** | Click **Click to edit** in the 40px preview toolbar or press `Cmd+Shift+E` / `Ctrl+Shift+E` (works in both the editor and preview iframe). Saved in `localStorage` (on by default). |
| **Hover in preview** | Draws a 1.5px dashed coral outline and a white (`bg-surface`) tag pill (`[icon] Label handle \| Click to edit`) in a parent React layer aligned over the iframe. |
| **Click a main-tab field** | Selects the element (1.5px solid coral outline, faint wash, dark Ink pill), switches to its section tab if needed, scrolls it into view, focuses the field, and adds a 3px coral left edge. |
| **Click a sidebar / inspector field** | Selects the element (placing the pill below inline elements like bylines so it doesn't cover headings above) and clears any prior block accent. Opens the floating 336px right-edge `Details` sheet (`aria-modal="false"`, no backdrop dim or blur, `Esc` to close) focused on that field with a 3px coral left edge and 2px Ink/Bone focus ring. |
| **Click a Replicator or Aesop block** | Expands the block card if collapsed, switches tabs or opens `Details` if it lives in a sidebar section, focuses its primary input with a 3px coral left edge, and shows inline **Block Quick Actions** (`↑` Move up, `↓` Move down, `EyeOff` Hide) in the dark Ink preview pill. |
| **Block Quick Actions (`↑`, `↓`, `EyeOff`)** | Reorder or disable (`enabled: false`) Replicator blocks (form state) and Aesop inline sets (ProseMirror transactions), feeding straight into the 150ms debounced preview update. |
| **Editor -> Preview focus sync** | Focusing a field or block card in the editor or `Details` sheet highlights the matching target in the preview and scrolls it into view if off-screen. |
| **Click an entry from `collection()` / `stoke_entry()`** | Opens the target entry directly in a stacked `SlideoutDrawer` (with full Blueprint fields, source path, and an **Open in full editor** button) and refreshes the Live Preview via `Idiomorph` when saved. Only entries in collections the current user can view are exposed. |
| **Links inside preview** | While Click-to-Edit is on, `<a href>` links pointing to entries rendered by `collection()`, `entry_by_id()`, `entries` relations, or entry `link` fields click through to edit that entry (outside `<nav>` and `[data-stoke-field]`). Other `<a href>` links are intercepted so you don't navigate away from `/cp/preview/{token}`. Hold `Cmd+Click` / `Ctrl+Click` or turn Click-to-Edit off to follow links. |
| **Uninstrumented template notice** | If a rendered preview has no `[data-stoke-field]`, `[data-stoke-block]`, or clickable `collection()`/`[data-stoke-entry]` targets while Click-to-Edit is on, a dismissible grey strip appears under the toolbar with a **Copy helper** button (`{{ stoke_field('title') }}`). It clears once markers appear or on reload. |

## 4. Security and architecture

- **No public leakage:** `RenderScope::new(...)` defaults `visual_edit_markers` to `false`. Public SSR (`src/http/handlers/public.rs`), static exports (`stoke build --static`), `LinkChecker`, and MCP `render_route_preview` never emit `data-stoke-*` attributes or internal `_stoke_field` hydration keys.
- **No iframe DOM injection:** Overlays render in the parent Control Panel React tree (`PreviewClickToEditOverlay.tsx`) aligned over the same-origin iframe. Nothing injects `<script>` or `<style>` tags into the preview document, keeping `Idiomorph` and CSP intact.
- **Preview CSP:** `GET /cp/preview/{token}` enforces `frame-ancestors 'self'`, `script-src 'self'`, `object-src 'none'`, `form-action 'none'`, `X-Frame-Options: SAMEORIGIN`, `X-Robots-Tag: noindex, nofollow`, and `Cache-Control: private, no-store` (adding the validated local `public/hot` Vite+ HMR origin only when `APP_ENV=local`).
- **Session and RBAC isolation:** Preview tokens are bound to both the authenticated CP user ID and session ID. Cross-user or expired tokens fail closed with HTTP `403`.
