# Handoff: move the Control Panel to Ink and Coral

Stoke's palette changed on 2026-12-19 from Ember and Warm Stone to **Ink and Coral**, and the "S" monogram was replaced by the robin logo. The rules are in `docs/brand-guidelines.md` (sections 1 and 3). This file says how to bring the existing Control Panel in line. It is a restyle: no layout, copy or behavior changes.

## Before you start

- Work in progress comes first. If `git status` shows uncommitted changes that aren't yours, stop and ask. Don't stash, reset or overwrite them.
- Do this in its own commits, separate from feature work.
- Frames on the Paraframe board `01ma4hp9c1xcnp1pqp8j3hbcac` are the visual target. All 56 were moved to Ink and Coral on 2026-12-19, with the same ids and links. If one still shows orange, follow the brand guide and say so.

## The three rules that are easy to get wrong

1. **Coral is for the robin logo and the firedog only.** Never a button, link, badge, focus ring, selection or tint. In dark mode it is almost the same color as Danger.
2. **The accent is now the same color as text**, so anything that relied on orange to stand out needs a shape: underline, weight, soft fill or icon.
3. **Keep white-label accents working.** Sites can set `brand.accent_hex`. Use `--accent-primary` and friends, never Ink directly, and keep each site's own monogram.

## Step 1: tokens

```bash
git apply --check docs/ink-and-coral-app-css.patch && git apply docs/ink-and-coral-app-css.patch
```

The patch was tested against `resources/css/app.css` on 2026-12-19: on top of `3d06bc8`: typecheck, build and all 87 frontend tests passed together with the two frontend edits below. If it no longer applies, make the same changes by hand. It renames `--p-stone-*` to `--p-graphite-*`, replaces `--p-ember-*` with `--p-ink-*` and `--p-bone-*`, and adds `--p-coral-*`. Status colors don't change.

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

Why it matters: if the Rust and TypeScript defaults disagree with the config, the CP injects a "custom" accent and dark mode gets ink buttons on a near-black page.

## Step 3: places that relied on orange

```bash
grep -rnE 'text-accent|bg-accent|border-accent|accent-soft' resources/js --include='*.tsx' | grep -v /test/
```

| Pattern | Change |
|---|---|
| `text-accent` on a link or text button (e.g. "Clear filters") | add `underline underline-offset-2`. Skip it where there is already a border or fill |
| `hover:text-accent` on ink text (titles in tables and lists) | now invisible: use `hover:underline` |
| `text-accent` on icons, spinners, checks | fine as is |
| `bg-accent-soft text-accent` (active nav, filters, folders) | fine, but make sure it is also `font-medium` |
| `bg-accent` inside the dark floating bulk bar (`bg-floating-bar`) | black on black: use `bg-white text-[var(--p-ink-900)]`, in both themes |
| Status labels on `bg-accent-soft` | Danger and Violet fall to about 4.2:1. Use `bg-row-selected` or `bg-surface` behind them |
| Text selection, drop zones, diff highlights | check by eye in both themes |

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

Then compare these screens with their frames in **light and dark**: Articles with 2 selected, the entry editor, the publish popover, the AI / MCP Inbox, Settings > General, sign in, and a phone width. Also set `brand.accent_hex` to `#0F766E` once and confirm the CP still looks right.
