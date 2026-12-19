# Handoff: move the Control Panel to Ink and Coral

Stoke's palette changed on 2026-12-19 from Ember and Warm Stone to **Ink and Coral**, and the "S" monogram was replaced by the robin logo. The rules are in `docs/brand-guidelines.md` (sections 1 and 3). This file says how to bring the existing Control Panel in line. It is a restyle: no layout, copy or behavior changes, with one exception, the create buttons on Home (Step 3).

## Before you start

- Work in progress comes first. If `git status` shows uncommitted changes that aren't yours, stop and ask. Don't stash, reset or overwrite them.
- Do this in its own commits, separate from feature work.
- Frames on the Paraframe board `01ma4hp9c1xcnp1pqp8j3hbcac` are the visual target. All 56 were moved to Ink and Coral on 2026-12-19, with the same ids and links. If one still shows orange, follow the brand guide and say so.

## The rules that are easy to get wrong

1. **Coral means selected, active or on.** Checked boxes, radio dots, switches, active nav, selected rows and tiles. Never buttons, small text, badges, notices or focus.
2. **Buttons stay black** (Bone in dark mode). `bg-accent` is for buttons; `bg-signal` is for state.
3. **Ink goes on coral, never white.** Use `text-on-signal`.
4. **Focus is never coral.** It would look like an error. `border-focus` is already Ink / Bone in the patch.
5. **Keep white-label accents working.** Sites can set `brand.accent_hex`. Use tokens, never hex values, and keep each site's own monogram.

## Step 1: tokens

```bash
git apply --check docs/ink-and-coral-app-css.patch && git apply docs/ink-and-coral-app-css.patch
```

The patch was tested on 2026-12-19 on top of `3d06bc8`: typecheck, build and all 87 frontend tests passed together with the two frontend edits below. If it no longer applies, make the same changes by hand. What it does:

- Renames `--p-stone-*` to `--p-graphite-*`, and replaces `--p-ember-*` with `--p-ink-*`, `--p-bone-*` and `--p-coral-*`.
- Adds `--signal`, `--signal-strong` and `--fg-on-signal`, available in Tailwind as `signal`, `signal-strong` and `on-signal`.
- Turns `accent-soft`, `border-accent-soft` and `row-selected` coral, so active nav, filters and selected rows follow without touching components.
- Moves Danger from red to crimson, and adds `danger-fill` with `on-danger` for filled Delete buttons. The other status colors don't change.

## Step 2: the default accent

The default is duplicated in several places, and they must agree. Change `#C84E1D` / `(200, 78, 29)` to `#1B1B1F` / `(27, 27, 31)` in:

| File | What |
|---|---|
| `src/http/middleware/inertia.rs` | `DEFAULT_ACCENT_RGB`, its doc comments and the "skips default" test. Also change the dark on-accent `#0C0C0E` to `#0D0D0F` and the luminance `0.0033` to `0.0041` |
| `resources/js/lib/theme.ts` | `DEFAULT_ACCENT_RGB`, and `OBSIDIAN_950_LUMINANCE` to `0.0041` |
| `resources/js/test/designTokens.test.ts` | the assertion that the default resolves to `null` |
| `crates/stoke-core/src/config.rs` | `BrandConfig` default and the two tests that assert it |
| `config/stoke.yaml` | `accent_hex` |
| `crates/stoke-core/src/scaffold/templates.rs` | the scaffolded `accent_hex`, and the starter theme's `:root` colors |
| `tests/integration/*.rs`, `crates/stoke-templates/src/cascade.rs` | fixtures that stand for the default accent |

Leave `#C84E1D` alone where it is sample content or a validation example (taxonomy colors, color-field presets, JSON Schema tests). Check the color list in `src/http/handlers/cp/entries.rs` by hand: it is a set of distinct hues, not the brand accent.

**Custom accents must replace coral too.** Extend `build_brand_accent_css` (Rust) and `resolveBrandAccentTokens` / `applyBrandAccent` (TypeScript), including the function that clears the overrides, so a custom `brand.accent_hex` also sets:

| Token | Value for a custom accent |
|---|---|
| `--signal`, `--signal-strong` | the accent |
| `--fg-on-signal` | same as `--fg-on-accent` |
| `--border-accent-soft` | the accent at 35% |
| `--bg-row-selected` | the accent at 8% |

Otherwise a site with a teal accent gets teal buttons and coral switches. Keep emitting only parsed RGB values, and add tests on both sides.

Why it matters: if the Rust and TypeScript defaults disagree with the config, the CP injects a "custom" accent and dark mode gets ink buttons on a near-black page.

## Step 3: split buttons from state

Today `bg-accent` and `text-accent` do both jobs. Keep `accent` on buttons and move state to `signal`.

**`bg-accent` → `bg-signal`** (with `text-on-accent` → `text-on-signal`, `border-accent` → `border-signal`):

| Where | What |
|---|---|
| `components/ui/checkbox.tsx`, `components/ui/switch.tsx` | checked, indeterminate and on |
| `components/fields/DateField.tsx` | the selected day |
| `components/media/MediaPickerModal.tsx`, `pages/Assets/Index.tsx` | selected tiles and their check marks (outline: `signal-strong`) |
| `components/media/FocalPointEditor.tsx` | crosshair and point |
| `components/editor/TreeBuilder.tsx` | the drop line and its label |
| `layouts/SplitPreviewLayout.tsx` | the resize handle while hovered or dragged |
| `pages/Auth/Setup.tsx` | the current step |
| every `h-1.5 w-1.5 rounded-full bg-accent` | the "unsaved changes" dot |
| radio dots, e.g. in `PublishPopover.tsx` | the selected option |

**Stay `bg-accent`:** `components/ui/button.tsx`, the toast action in `app.tsx`, the round "+" button in `pages/Entries/Index.tsx`, and any other button.

**`text-accent`:**

| Used on | Change to |
|---|---|
| Icons, spinners and check marks that show an active state | `text-signal-strong` |
| Links and text buttons, e.g. "Clear filters" | `text-ink underline decoration-signal-strong underline-offset-2` |
| `hover:text-accent` on ink text | `hover:underline hover:decoration-signal-strong` |
| Labels on `bg-accent-soft` (active nav, filters, folders) | `text-ink font-medium` |
| `bg-accent/15 text-accent` badges in `Tree.tsx` and `Navigations/Edit.tsx` | `bg-subtle text-ink-secondary` |

**Also:**

- Active nav item and selected table row: a 3px `bg-signal` bar on the left edge.
- Dark floating bulk bar: the main button is white with Ink text, in both themes.
- Neutral notices ("auto-saved draft", "Not pushed", "New") use `bg-subtle` and `border-border`, not `accent-soft`.
- Filled Delete buttons and the error count badge: `bg-danger text-on-accent` → `bg-danger-fill text-on-danger` (and `hover:bg-danger-fill/90`). In dark mode plain `bg-danger` is a pale pink meant for text. Places: `components/ui/button.tsx`, `BlueprintForm.tsx`, `TreeBuilder.tsx`, `FocalPointEditor.tsx`, `pages/Assets/Index.tsx`.
- Status labels don't go on `bg-accent-soft`: AI Violet falls to 4.34:1 there.
- Links in editor prose and the text caret use `signal-strong`.

**The one layout change: Home** (`pages/Dashboard.tsx`, frame "Home: overview", `01ma4jnc5719gkxxrnkxtnxctp`)

The three create buttons used to look the same. Now the screen has one main action:

- The first item in `resolvedQuickCreate` becomes the primary button, with a plus icon and the label "New Article". It sits last, at the right edge.
- The others become ghost buttons before it, with their own icon: "New Page", "New Changelog entry".
- Remove the small "Create" label. Build labels as "New " plus the existing label, so it works for any collection.
- With only one collection, show just the primary button. With none, show nothing, as today.
- On Home, no item in the rail is highlighted.
- Update the Dashboard tests that look for the old labels.

Line numbers move, so find the rest with:

```bash
grep -rnE '(text|bg|border|ring|decoration)-accent([^-]|$)' resources/js --include='*.tsx' | grep -v /test/
```

## Step 4: logo and favicon

Files are in `resources/brand/`. Don't redraw or recolor them.

- Add a small `StokeLogo` component with `variant: 'logo' | 'robin'`, drawn inline. Use the light artwork by default and the dark artwork under `.dark`. No hex values in TSX: the token test forbids them, so map the two logo colors to CSS variables.
- Replace the "S" tile and the name beside it in `StudioLayout.tsx` (rail, collapsed rail, mobile drawer) and in the setup header of `AuthLayout.tsx`. The logo is 28px high in the rail. A collapsed rail shows the robin alone.
- Show the Stoke logo only while `brand.name` is the default "Stoke" and `brand.logo_svg` is empty. Otherwise keep today's monogram and name.
- Keep an accessible name ("Stoke") on the link.
- Serve `resources/brand/favicon.svg` and link it in `resources/views/app.html`. Keep the link valid under the current CSP.

## Step 5: documents

- `CMS_IMPLEMENTATION_PLAN.md`: the design section (around lines 847 to 965) and the locked alignments note (around line 1466).
- `.agents/skills/stoke-control-panel/SKILL.md` and the config example in `.agents/skills/stoke-architecture/SKILL.md`.
- `docs/brand-guidelines.md`: remove Consistency Notes 2 and 4, and the rollout exception at the top, once this is done.

## Done when

```bash
npm run typecheck && npm run test && npm run build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
grep -rniE 'ember|f07542|a63d14' resources/css resources/js src --include='*' | grep -v /test/   # nothing left that means the brand color
```

Then compare these screens with their frames in **light and dark**: Articles with 2 selected, the delete dialog, Home, the entry editor, the publish popover, the page builder, the media picker, the AI / MCP Inbox, Settings > General, sign in (focused and with an error), and a phone width. Also set `brand.accent_hex` to `#0F766E` once and confirm that buttons **and** switches, checkboxes and selected rows all turn teal, with no coral left outside the logo.
