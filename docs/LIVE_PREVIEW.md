# Stoke CMS — Split-Screen Live Preview & Visual Click-to-Edit Guide

Stoke pairs its server-rendered MiniJinja public engine with a real-time **Split-Screen Live Preview** and **Visual Click-to-Edit Overlays** inside the Control Panel (`/cp`) — giving editors instant visual feedback and one-click field/block jumping while keeping **zero overlay markup and zero JavaScript** in production public HTML.

---

## 1. How Split-Screen Live Preview Works

Toggle Split Preview in the Entry Editor with **`Cmd+Shift+P` / `Ctrl+Shift+P`** (or the **Split Preview** button in the top bar):

1. **Transient Draft Overlay (Disk Never Touched):** Opening Split Preview mints a user- and session-bound preview token (`POST /cp/preview/session`). Every keystroke or block edit debounces (150ms) to `POST /cp/preview/{token}`, merging unsaved form values as an in-memory overlay onto `Arc<ContentGraph>` and storing the rendered HTML in the TTL-evicting `PreviewStore` without mutating any `.md` or `.yaml` file on disk.
2. **Zero-Flicker `Idiomorph` DOM Morphing:** `GET /cp/preview/{token}` renders inside a same-origin iframe. Subsequent updates broadcast `PreviewUpdated` over Laravel Reverb (`cp.preview.{token}`) and apply DOM diffs via `Idiomorph.morph` — preserving scroll position, CSS transitions, and media state (falling back to a full iframe reload only when layout `<head>` assets change). If Reverb is disabled or temporarily disconnects, the pane falls back automatically to 1.5s HTTP polling and shows a quiet amber reconnecting bar.
3. **Calm Error Recovery:** If a template edit introduces a syntax or runtime error, Live Preview keeps the last working HTML visible (faded to 50% opacity, never blurred) below a compact error card showing the template name, line number, error message, **Copy details**, and **Try again**.
4. **Device Viewports:** Switch between **Desktop** (full width), **Tablet** (`768px`), and **Mobile** (`390px`) in the 40px preview toolbar, or pop the preview out in a new tab.

---

## 2. Instrumenting Templates for Visual Click-to-Edit

Click-to-Edit uses two preview-only MiniJinja helpers plus automatic block instrumentation. All markers are gated behind `RenderScope.visual_edit_markers` (strictly `false` on public SSR, `stoke build --static`, `stoke validate`, and MCP `render_route_preview`; enabled strictly inside authenticated CP Live Preview renders).

### Field Markers: `{{ stoke_field(path, label=none) }}`

Place `{{ stoke_field('...') }}` directly inside the opening HTML tag that displays a field:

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

- **Public SSR / static export / MCP preview:** emits zero bytes (`<h1>...</h1>`).
- **CP Live Preview:** emits `data-stoke-field="title"` (and optional HTML-escaped `data-stoke-label="Lead summary"`).
- **Supported paths:**
  - Main section fields: `'title'`, `'excerpt'`, `'summary'`, `'body'`, etc.
  - Nested `group` fields: `'seo.meta_title'`, `'seo.meta_description'` (automatically switches to the owning section tab in the editor).
  - System / Inspector fields: `'slug'`, `'status'`, `'published_at'` (or `'publishedAt'`), `'body'` / `'body_markdown'`.
  - Sidebar fields: `'author'`, `'tags'`, or any field placed in a `placement: sidebar` section (automatically opens the floating right-edge `Details` sheet).
- **Strict validation:** `path` must be 1–128 ASCII alphanumeric, `_`, `.`, or `-` characters without leading, trailing, or consecutive dots, quotes, angle brackets, spaces, or control characters. Invalid paths fail closed in Live Preview.

### Automatic Block Instrumentation in `{{ render_blocks(...) }}`

Any block partial rendered through `{{ render_blocks(entry.blocks) }}` or `{{ render_blocks(entry.body.blocks) }}` is **automatically instrumented** during CP Live Preview:

- Stoke splices `data-stoke-block="<id>" data-stoke-block-type="<type>"` (plus `data-stoke-block-field="<field>"` for top-level and `group`-nested Replicator/Aesop fields) directly onto the partial's single root opening HTML element tag.
- **Zero wrapper `<div>`s** are inserted on single-root partials, so CSS Grid, Flexbox, and container queries stay completely intact.
- Only multi-root or bare-text partials fall back to a wrapping `<div data-stoke-block="...">...</div>`.
- Nested `render_blocks()` calls inside container blocks instrument both the outer container and each inner block cleanly.

### Manual Block Markers: `{{ stoke_block(block, field=none) }}`

For custom block loops (not using `render_blocks()`) or when you want to pin the overlay box onto a specific element inside a multi-root partial:

```jinja
{% for block in entry.blocks %}
  <section class="card" {{ stoke_block(block, field='blocks') }}>
    <h2>{{ block.values.heading }}</h2>
  </section>
{% endfor %}
```

When a partial's root tag already carries `data-stoke-block`, `render_blocks()` detects it and skips duplicate injection.

---

## 3. Editor ↔ Preview Interaction Model

| Interaction | Behavior |
| :--- | :--- |
| **Toggle Click-to-Edit** | Click **Click to edit** in the 40px preview toolbar or press **`Cmd+Shift+E` / `Ctrl+Shift+E`** (works from both the editor and inside the preview iframe). Preference persists in `localStorage` (default ON). |
| **Hover in preview** | Renders a 1.5px dashed coral outline and a floating white (`bg-surface`) tag pill (`[icon] Label handle \| Click to edit`) in a parent-hosted React layer aligned over the iframe. |
| **Click a main-tab field** | Selects the element (1.5px solid coral outline + faint wash + dark Ink pill), switches to the owning section tab if needed, scrolls smoothly into view, focuses the field, and applies a 3px coral left-edge accent. |
| **Click a sidebar / inspector field** | Selects the element (automatically flipping the pill **below** inline elements like bylines so it never obscures headings above), clears any prior block accent, and opens the floating **336px right-edge `Details` sheet** (`aria-modal="false"`, no backdrop dimming or blur, `Esc` to close) focused straight on that field with a 3px coral left edge and 2px Ink/Bone focus ring. |
| **Click a Replicator or Aesop block** | Auto-expands the block card if collapsed, switches tabs or opens `Details` if placed in a sidebar section, focuses its primary input, links it with a 3px coral left edge, and shows inline **Block Quick Actions** (`↑` Move up, `↓` Move down, `EyeOff` Hide) directly in the dark Ink preview pill. |
| **Block Quick Actions (`↑`, `↓`, `EyeOff`)** | Reorder or non-destructively disable (`enabled: false`) both Replicator blocks (form state) and Aesop inline sets (ProseMirror transactions), immediately feeding into the 150ms debounced Live Preview morph. |
| **Editor → Preview focus sync** | Focusing any field or block card in the left editor or floating `Details` sheet highlights the matching target in the right preview and scrolls it into view if off-screen. |
| **Links inside preview** | While Click-to-Edit is ON, unmodified primary clicks on both annotated and unannotated `<a href>` links prevent accidental navigation away from `/cp/preview/{token}`. Hold `Cmd+Click` / `Ctrl+Click` or toggle Click-to-Edit OFF to follow links normally. |
| **Uninstrumented template notice** | If a rendered preview contains zero `[data-stoke-field]` and `[data-stoke-block]` markers while Click-to-Edit is ON, a slim dismissible neutral-grey notice strip appears directly under the toolbar with a one-click **Copy helper** button (`{{ stoke_field('title') }}`). It clears automatically once markers appear or on reload. |

---

## 4. Security & Architectural Invariants

- **Zero public leakage:** `RenderScope::new(...)` defaults `visual_edit_markers = false`. Public SSR (`src/http/handlers/public.rs`), static exports (`stoke build --static`), `LinkChecker`, and MCP `render_route_preview` never emit `data-stoke-*` markers or internal `_stoke_field` hydration keys.
- **Zero iframe DOM injection:** Overlays render strictly in the parent Control Panel React tree (`PreviewClickToEditOverlay.tsx`) aligned over the same-origin preview iframe — never injecting `<script>` or `<style>` elements into the preview document, preserving `Idiomorph` compatibility and strict CSP.
- **Strict preview CSP:** `GET /cp/preview/{token}` enforces `frame-ancestors 'self'`, `script-src 'self'`, `object-src 'none'`, `form-action 'none'`, `X-Frame-Options: SAMEORIGIN`, `X-Robots-Tag: noindex, nofollow`, and `Cache-Control: private, no-store` (extending CSP with the validated local `public/hot` Vite+ HMR origin strictly when `APP_ENV=local`).
- **Session & RBAC isolation:** Preview tokens are bound to both the authenticated CP user ID and session ID; cross-user or expired tokens fail closed with HTTP `403`.
