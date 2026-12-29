# Control Panel Design System & Extension Guide

The Control Panel (`/cp/*`) uses the Quiet Studio (Ink and Coral) system, built with React 19, TypeScript, Tailwind CSS v4, Inertia v3, and source-owned `shadcn/ui` (Radix UI) primitives.

CSS token values live in [`resources/css/app.css`](../resources/css/app.css). Product brand voice and logo rules live in [`docs/brand-guidelines.md`](brand-guidelines.md).

## 1. Three-layer CSS token architecture (`resources/css/app.css`)

React components under `resources/js/` consume Layer 2/3 semantic Tailwind classes and CSS variables, never hardcoded hex or RGB values.

1. **Layer 1 — Primitives (`--p-*`):** Graphite neutral scale (`#FAFAFB`–`#0D0D0F`), Obsidian dark surfaces (`#0D0D0F`–`#32323C`), Ink/Bone primary tokens, Coral signal ramp, semantic status colors, self-hosted variable fonts (`@fontsource-variable/inter` and `@fontsource-variable/jetbrains-mono`), radii (`6px` / `8px` / `12px`), and motion timings (`120ms` / `200ms`, collapsing to `0ms` under `prefers-reduced-motion: reduce`).
2. **Layer 2 — Semantic tokens (`:root` light default, `.dark` override):** Surface, text, border, accent, signal, status, elevation, and focus tokens for light and dark themes.
3. **Layer 3 — Component tokens & Tailwind v4 `@theme inline`:** Maps semantic CSS variables to Tailwind utilities (`bg-canvas`, `bg-surface`, `text-ink`, `border-border`, `bg-accent`, `bg-signal`, `text-signal-strong`, `text-on-signal`, `bg-danger-fill`, `text-on-danger`, `text-ai`, `bg-ai-soft`) and layout dimensions (`--sidebar-width: 15.5rem`, `--inspector-width: 21rem`, `--topbar-height: 3.25rem`, `--editor-prose-max: 68ch`, `--row-height-compact: 2.25rem`, `--input-height: 2.25rem`).

### Color semantics and contrast rules

| Role | Light Token | Dark Token | Usage rule |
| :--- | :---: | :---: | :--- |
| **Primary action & focus (`--accent-primary`, `--border-focus`)** | Ink `#1B1B1F` (text `#FFFFFF`, 17.17:1) | Bone `#F5F5F6` (text `#0D0D0F`, 17.82:1) | Primary buttons (`Publish`, `Save`, `Approve & publish`) and 2px focus rings |
| **Active / selected signal (`--signal`, `--signal-strong`)** | Coral `#FF5A4D` / Strong `#EE4436` (text Ink `#1B1B1F`, 5.58:1) | Coral `#FF6F62` / Strong `#FF8075` (text Ink `#1B1B1F`) | Active nav indicator, checked controls, switches that are on, selected row wash (`--bg-row-selected`), link underlines, text caret. Never use for buttons, small text, badges, neutral notices, or focus rings; never put white text on Coral (3.08:1 fails AA). |
| **AI / MCP activity (`--status-ai`)** | AI Violet `#6D5CE7` | AI Violet `#9A8DF7` | Reserved for MCP/agent badges, `MCP Draft` pills, and AI Inbox counters. Never use for human editorial status or decoration. |
| **Published (`--status-published`)** | Emerald `#047857` | Emerald `#34D399` | Live entries (paired with check-circle icon + label) |
| **Draft & In Review (`--status-draft`, `--status-review`)** | Amber `#B45309` | Amber `#FBBF24` | Draft (dashed circle) and In Review (eye icon); same amber family since neither is live |
| **Scheduled (`--status-scheduled`)** | Indigo `#4F46E5` | Indigo `#818CF8` | Scheduled future publish (paired with clock icon + label) |
| **Danger (`--status-danger`, `--status-danger-fill`)** | Crimson `#A8123A` (text `#FFFFFF`, 7.47:1) | Text `#FFA3BE`, filled Delete `#D02F5C` (text `#FFFFFF`, 4.95:1) | Errors and destructive confirmations only; kept distinct from Coral |

## 2. White-label brand accent (`config/stoke.yaml`)

Sites can white-label the Control Panel without editing CSS by setting `brand.name`, `brand.accent_hex`, `brand.logo_svg`, and `brand.cp_prefix` in `config/stoke.yaml` (or `STOKE_BRAND_NAME`, `STOKE_BRAND_ACCENT_HEX`, `STOKE_CP_PREFIX`).

When `brand.accent_hex` differs from default Ink (`#1B1B1F`), `HandleInertiaRequests::root_view` (`src/http/middleware/inertia.rs`) validates the `#RGB`/`#RRGGBB` hex through `parse_strict_hex_rgb`, picks an accessible foreground (`#FFFFFF` or `#0D0D0F`), and injects `<style id="stoke-brand-accent" nonce="{{ csp_nonce() }}">` into `resources/views/app.html` on the initial response:

- Overrides `--accent-primary`, `--accent-primary-hover`, `--accent-soft`, `--border-accent-soft`, `--bg-row-selected`, `--border-focus`, `--fg-on-accent`, `--signal`, `--signal-strong`, and `--fg-on-signal`.
- Leaves `--status-ai` (AI Violet) untouched so agent signals stay recognizable under any brand theme.
- Public templates stay unbranded unless you add branding yourself.

## 3. UI primitives and studio components

- **`shadcn/ui` primitives** (`resources/js/components/ui/`): `alert-dialog`, `badge`, `button`, `checkbox`, `command`, `dialog`, `dropdown-menu`, `input`, `kbd`, `label`, `popover`, `scroll-area`, `select`, `separator`, `sheet`, `switch`, `table`, `tabs`, `textarea`, `tooltip`.
- **Studio chrome** (`resources/js/layouts/` and `resources/js/components/studio/`): `StudioLayout` (248px collapsible rail, 52px sticky top bar, 336px Meta Inspector drawer), `SplitPreviewLayout` (`react-resizable-panels` + `Idiomorph` preview iframe), `LivePreviewPane` / `PreviewClickToEditOverlay` / `PreviewLinkContext` (Click-to-Edit hover/selected outlines, block quick actions, empty-template notice, and floating 336px non-modal `Details` sheet), `CommandPalette` (`cmdk`), `SlideoutDrawer` (up to 3 stacked drawers), `ElementCard` / `ElementChip`, `StatusChip`, `DataTable` (`@tanstack/react-table`), `PublishPopover`, `RevisionsDrawer`, `FieldDiffViewer`, `LocalizationPanel`, and `SiteSwitcher`.
- **Rich editors and media** (`resources/js/components/editor/` and `resources/js/components/media/`): `AesopEditor` (TipTap v3, `/` slash menu, bubble toolbar, inline `stokeSet` React NodeViews), `ReplicatorBuilder` and `TreeBuilder` (`@dnd-kit`), `MediaPickerModal`, `AssetDetailsPanel` (shared between the Assets inspector sidebar and the 480px Image field details slideout), `FocalPointDialog`, `FocalCropPreview`, and `CropImageDialog`.

## 4. Keyboard shortcuts (`resources/js/hooks/useHotkeys.ts`)

| Shortcut | Action | Scope / Behavior |
| :--- | :--- | :--- |
| `Cmd+K` / `Ctrl+K` | Open / close Command Palette | Active everywhere (including inside inputs) |
| `Cmd+S` / `Ctrl+S` | Save current editor or topmost Slideout Drawer | Dispatched via LIFO `SaveScopeRegistry` (stacked Slideouts take priority `10 + depth` over main editor `0`) |
| `Cmd+Shift+P` / `Ctrl+Shift+P` | Toggle split-screen Live Preview | Entry Editor |
| `Cmd+Shift+E` / `Ctrl+Shift+E` | Toggle Click-to-Edit overlays | Split-Screen Live Preview (works in editor and preview iframe) |
| `Cmd+\` / `Ctrl+\` | Toggle Meta Inspector drawer | Entry Editor |
| `Cmd+.` / `Ctrl+.` | Toggle distraction-free Focus Mode | Entry Editor |
| `G` then `C` | Jump to Collections | Ignored while typing in inputs or `contenteditable` |
| `G` then `H` | Jump to Dashboard (Home) | Ignored while typing |
| `G` then `I` | Jump to AI / MCP Inbox | Ignored while typing |

## 5. Adding a custom fieldtype

To add a fieldtype across Rust schemas, JSON Schema, validation, and the React CP:

1. **Rust schema & validator (`crates/stoke-core`):**
   - Add the variant to `FieldType` in `crates/stoke-core/src/schema/blueprint.rs`.
   - Handle coercion in `crates/stoke-core/src/schema/field_value.rs`, validation in `crates/stoke-core/src/validation/validator.rs`, and Draft 2020-12 compilation in `crates/stoke-core/src/schema/json_schema.rs`.
2. **TypeScript contract (`resources/js/types/blueprint.ts`):**
   - Add the snake_case type literal to `FieldType` and update any `config` typing.
3. **React component (`resources/js/components/fields/`):**
   - Create `MyCustomField.tsx` implementing `FieldComponentProps<T>` with Layer 2/3 semantic tokens and `shadcn/ui` primitives.
   - Register it in the `switch (field.type)` dispatcher in [`resources/js/components/fields/FieldRenderer.tsx`](../resources/js/components/fields/FieldRenderer.tsx).
4. **Verify:**
   ```bash
   npm run typecheck && npm test && npm run build
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
