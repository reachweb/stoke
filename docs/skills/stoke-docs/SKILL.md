---
name: stoke-docs
description: >-
  Generate, update, humanize, and verify Stoke CMS release notes and documentation
  pages in the sibling stoke-website repository. Use when adding a new release
  changelog entry, documenting new Stoke features, capturing Gale & Daughter
  Control Panel screenshots, updating cross-referenced docs, or syncing and
  verifying the static stoke.rs export.
---

# Stoke Website Documentation & Release Authoring

Use this workflow whenever a new Stoke release or feature needs documentation in the sibling **`stoke-website`** repository (`../stoke-website`, a Stoke CMS site itself).

Read [references/website-spec.md](./references/website-spec.md) before authoring any page. It holds the canonical 40-page URL ownership map, strict `doc` and `release` YAML 1.2 contracts, screenshot catalog, CommonMark escaping traps, and the Gale & Daughter workshop voice guide.

## Core Principles

1. **Source code is truth:** Read the real Rust, TypeScript, Blueprint, migration, and skill files in `stoke` before drafting. Never invent flags, defaults, providers, routes, or env vars.
2. **Say each thing once:** Assign every new concept a single owning page in the URL map. Other pages link to it with one sentence and a trailing-slash URL (`/docs/<slug>/`).
3. **Always run the 3-stage pipeline:** Every new or substantially rewritten docs page goes through **Write → Humanize → Verify**, applying both the `humanizer` and `humanizing-writing` skills on Pass 2 and an independent code + schema audit on Pass 3.
4. **Never break the site check:** Zero `stoke.example` addresses, zero accidental `<em>` emphasis inside raw HTML `<code>` tags, zero non-trailing-slash internal links, zero horizontal overflow across all 13 viewports.

## Procedure

### 1. Plan Scope & Ownership

- **New release:** Create `../stoke-website/content/collections/releases/YYYY-MM-DD.X-Y-Z.md`, bump `version_tag` in `../stoke-website/content/globals/site.yaml`, and update `../stoke-website/STOKE_VERSION`.
- **New feature pages:** Pick group, `order`, `room`, and `dark_header` from [references/website-spec.md](./references/website-spec.md) (`dark_header: true` only for `print_room` and `post_room`). Assign each page a unique 26-char ULID (`id`) and sequential block prefix `01JFD<order>00000000000000<0001..>`.
- **Cross-references:** Audit existing overview and reference pages (`statamic.md`, `blueprints.md`, `fieldtypes.md`, `filters.md`, `how-stoke-works.md`, `cli.md`, `configuration.md`, `mcp-tools.md`, `tokens-and-scopes.md`, `deploy.md`, `docker.md`) so counts, queues, scopes, and commands stay consistent across the site.
- Never revert or overwrite unrelated uncommitted edits in `../stoke-website`.

### 2. Capture Gale & Daughter Screenshots (When UI Changes)

When a feature adds Control Panel screens or public UI:

1. Scaffold a throwaway demo site in `/tmp/gale-<feature>-shots` using the compiled `stoke` binary (`target/debug/stoke` or `~/.local/bin/stoke`) branded as **Gale & Daughter** (Dorset kite-making workshop — Ros Gale, Nell Gale, `gale.example`, Sitka spruce spars, ripstop nylon, Chesil Beach).
2. Capture screenshots in Playwright Chromium at **`1440×900` @ `2x` DPR** in light mode, then convert to WebP (`cwebp -q 88`) into `../stoke-website/public/screens/<name>.webp`.
3. Inspect every saved `.webp` visually with `read_file` to verify clean layout, readable labels, zero clipped buttons, and realistic workshop copy before referencing it in a `figure` block.

### 3. Run the 3-Stage Pipeline (Write → Humanize → Verify)

For 2+ pages (or a release + docs wave), orchestrate stages in parallel via `run_workflow` (read the `run-workflow` skill first). For a single page, run the three passes sequentially.

- **Stage 1 — Write:** Read [references/website-spec.md](./references/website-spec.md), an existing reference doc (such as `../stoke-website/content/collections/docs/git.md` or `quickstart.md`), and the exact Stoke source files. Draft the YAML 1.2 page using only schema-allowed block types (`heading`, `prose`, `command`, `output`, `note`, `rows`, `figure`) with unique 26-char IDs and `lead <= 155` chars.
- **Stage 2 — Humanize:** Read both `humanizer` and `humanizing-writing` skills plus [references/website-spec.md](./references/website-spec.md). Edit `lead`, every `prose`, `note`, `row_item` description, and `figure` caption to strip every AI tell (`not X, but Y`, `moreover/furthermore`, trailing `-ing` clauses, stock filler words, forced triads, paired em dashes, recap closers). Keep spare British English (`colours`, `behaviour`, `recognises`, `sanitised`, `localised`, `enquiry`, `millimetres`) outside code identifiers, and keep 1–2 dry, earned workshop-wit touches at most.
- **Stage 3 — Verify:** Independently audit the file against the Stoke source code and YAML 1.2 Blueprint rules. Fix any drifted flag, route, default, error message, header, permission, anchor, or non-trailing-slash link directly.

For `releases/*.md`, run the Humanize + Verify pass comparing directly against the previous two release entries (`2026-12-29.0-4-2.md`, `2026-12-30.0-4-3.md`). Never use `**bold**` inside a `release_item` `body` (`.rel li strong` CSS turns it into a 20px block heading).

### 4. Validate, Build, Check HTML & Sync `scripts/site.json`

Run from `../stoke-website` (using the upgraded `stoke` binary):

```bash
cd ../stoke-website
stoke validate --strict
stoke build --static --clean --out dist --base-url https://stoke.rs
```

Check for accidental CommonMark italics inside rendered HTML on every created or edited page (caused by unescaped `*` or `_` inside raw `<code>` tags):

```bash
grep -n '<em>' dist/docs/<slug>/index.html dist/changelog/index.html || true
```

If any `<em>` shows up inside code identifiers, escape `*` as `&#42;` and `_` as `&#95;` in the Markdown source, then re-run `stoke validate --strict` and `stoke build --static`.

Sync `scripts/site.json` (`pages`, `docs_menu`, `search_index`) from the fresh `dist/` export:

```bash
node docs/skills/stoke-docs/scripts/sync_site_json.mjs ../stoke-website
```

### 5. Run the 13-Viewport Playwright Site Check

Verify every page in `scripts/site.json` across all 13 responsive widths (`1920` down to `360`), checking HTTP status, redirects, horizontal scroll, broken images, leaked template syntax, forbidden `stoke.example` strings, canonical/title/description parity, internal links, and `#anchor` IDs:

```bash
node docs/skills/stoke-docs/scripts/verify_site.mjs ../stoke-website \
  --preview /docs/<slug>/,/changelog/
```

Inspect any captured preview PNGs with `read_file` to verify headers, figures, and typography. Fix every reported `FAIL`, rebuild `dist/`, re-sync `site.json`, and re-run until `verify_site.mjs` prints `all clear` and exits `0`.
