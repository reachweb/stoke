# Stoke Brand Guidelines v1.3

> Last updated: 2026-12-27
> Status: Draft
> Scope: the Stoke product brand (README, docs, CLI, Control Panel chrome, launch material).
> Source of truth for color and type values: `resources/css/app.css`. This file explains them.

## Quick Reference

| Element | Value |
|---------|-------|
| Name | Stoke (never "STOKE"; say "Stoke CMS" only where the category is not obvious) |
| Primary Color | Ink `#1B1B1F` (light) / Bone `#F5F5F6` (dark) |
| Signature Color | Coral `#FF5A4D` (light) / `#FF6F62` (dark): the robin's breast, the firedog's log, and whatever is selected or on in the UI |
| Secondary Color | AI Violet `#6D5CE7` / `#9A8DF7`: reserved for AI/MCP, never decoration |
| Neutrals | Graphite, a cool near-neutral grey |
| Logo | The robin plus "Stoke", in `resources/brand/` (see [Logo Usage](#3-logo-usage)) |
| Mascot | The firedog: error pages, empty screens, docs. Never a second logo |
| Primary Font | Inter; JetBrains Mono for anything a machine reads |
| Voice | Calm, Exact, Candid, Fluent |
| One-liner | The flat-file CMS that agents and editors both understand. |

---

## 0. Who Stoke Is

### The Name

To stoke a fire is to tend it: add fuel, open the draft, keep it going. Stoke the product tends a site: content stays plain text in Git, the binary keeps it hot in memory, and agents and editors add to it without either one breaking it. The ember lives on in the logo, as the coral on the robin's breast.

Use the fire metaphor once per piece at most. "Stoke your site" is fine in a heading. "Fire up", "blazing fast", "ignite" and "hot take" stacked across a page read like a theme park. "Stoked" (the slang) is never used.

### Brand Architecture

Stoke is white-labelable: `config/stoke.yaml` overrides `brand.name` and `brand.accent_hex` in the Control Panel. So there are two layers:

| Layer | Owned by | What it covers |
|---|---|---|
| **Stoke brand** | the Stoke project | README, docs site, CLI output, `stoke init` scaffolds, release notes, default CP theme |
| **Site brand** | each install | CP name, monogram and accent once overridden; the public site entirely |

Rules that follow from this:
- CP chrome must look right with *any* accent that passes the contrast gate in `build_brand_accent_css`. Never hard-code Ink where `--accent-primary` belongs.
- The public site carries **zero** Stoke branding by default: no "Powered by" footer, no generator meta tag the user didn't ask for.
- Violet stays violet under every override: AI/MCP identification is a safety signal, not a brand color.

### Messaging Framework

**Mission.** Give developers, editors and coding agents one content system they can all read, change and verify, with plain files in Git as the shared truth.

**Positioning statement.**
For developers who build content sites and want agents to help, Stoke is a flat-file CMS shipped as a single Rust binary that agents can drive as safely as people can. Unlike Statamic, Craft or Ghost, every content model compiles to JSON Schema and an MCP server ships in the binary, so an agent can model, write and check content without guessing.

**Primary message.**
The flat-file CMS that agents and editors both understand.

**Supporting messages.**

| Message | Audience need | Proof point |
|---|---|---|
| Your content is plain Markdown and YAML in Git. | Developers who've been burned by opaque databases and lock-in | Zero-byte diffs on unchanged round-trips; `IndexMap` key order; atomic writes |
| Agents get a real interface, not a scraper. | Teams already using Claude Code, Cursor and the like | Built-in MCP server (`stoke mcp`, `/mcp`), 22 tools, Blueprint → JSON Schema 2020-12, structured self-healing errors |
| Agents draft; people publish. | Editors and leads nervous about AI touching production | Draft-only policy, scoped tokens, approval Inbox, audit log |
| A writing studio editors actually like. | Non-technical editors | Aesop editor with `/` blocks, slideouts, live preview, focal-point cropping |
| One binary, no plugin tax. | Small teams and solo developers | SEO, sitemaps, RSS, image transforms, search and MCP all in core; SQLite by default |

**Proof-point discipline.** Performance numbers in `CMS_IMPLEMENTATION_PLAN.md` (µs page reads, MB of RAM, cold-boot ms) are design targets. Don't publish them until the Phase 6 benchmark (`T6.x`) measures them; then quote the measured number with its setup. Laravel Rust is in public beta: say so wherever it matters (install docs, "production ready?" FAQs).

**Taglines (pick per context).**
- "Content as code. Editing as craft." (README hero)
- "Plain files. Real schema. Agents included." (developer-facing)
- "Tend your site." (short, for the mark lockup or a talk slide)

---

## 1. Color Palette

### How the Palette Works

Black does the work and coral marks state. Buttons are ink, surfaces are white and grey, and coral shows what is **selected, active or on**. An editor can find their place on a screen by looking for the coral.

### Primary Colors

| Name | Hex | RGB | Usage |
|------|-----|-----|-------|
| Ink | #1B1B1F | rgb(27,27,31) | Light mode: text, primary buttons, focus ring, the robin |
| Ink Soft | #3A3A42 | rgb(58,58,66) | Hover and pressed on Ink buttons |
| Bone | #F5F5F6 | rgb(245,245,246) | Dark mode: text, primary buttons, focus ring, the robin |
| Bone Soft | #D9D9DE | rgb(217,217,222) | Hover and pressed on Bone buttons |

### Signature Color

| Name | Hex | Usage |
|------|-----|-------|
| Coral | #FF5A4D (dark: #FF6F62) | Logo and firedog. Fills in the UI: checked boxes, radio dots, switches that are on, step markers, drop targets, the 3px bar beside the active nav item and selected rows |
| Coral Strong | #EE4436 (dark: #FF8075) | Coral icons and thin lines: active nav icon, link underlines, text caret, outline of a selected tile |
| Coral Soft | #FFEFEB (dark: coral at 13%) | Background of the active nav item and active filters |
| Coral Row | #FFF5F2 (dark: coral at 8%) | Background of selected table rows |

**The rules**

- **Coral means selected, active or on.** Never use it for buttons, small text, badges or notices.
- **Put Ink on coral, never white.** Ink reaches 5.58:1; white only 3.08:1.
- **Focus is Ink or Bone, never coral.** A coral outline around a field looks like an error.
- **Links are ink with a coral underline.**
- **Notices that aren't errors or warnings are grey:** "auto-saved draft", "Not pushed", "New".

### Secondary Colors

| Name | Hex | RGB | Usage |
|------|-----|-----|-------|
| AI Violet | #6D5CE7 | rgb(109,92,231) | AI/MCP only: agent badges, MCP Draft pill, Inbox count |
| AI Violet (dark) | #9A8DF7 | rgb(154,141,247) | Same, in dark mode |

Violet never marks a workflow status, a link, a selection or a decoration. If it's violet, an agent did it.

### Neutral Palette

| Name | Light | Dark | Usage |
|------|-------|------|-------|
| Canvas | #FAFAFB | #0D0D0F | Page background |
| Surface | #FFFFFF | #151518 | Cards, rail, inputs |
| Subtle | #F2F2F4 | #1D1D21 | Hover, quiet fills |
| Elevated | #FFFFFF | #26262C | Popovers, menus |
| Text | #1B1B1F | #F5F5F6 | Headings, body text |
| Text Secondary | #56565F | #B2B2BA | Secondary text |
| Text Muted | #6B6B75 | #85858F | Captions, timestamps, placeholders |
| Border | #E4E4E8 | #2A2A30 | Dividers, 1px card borders |
| Border Strong | #D3D3DA | #3B3B44 | Input borders |

### Meaning Without Color

Color never works alone. Selected nav items also get heavier weight, selected tabs an underline, selected rows a checked box, and links an underline. On the dark floating bar, the main button is white with Ink text.

### Semantic Colors

| State | Hex | Usage |
|-------|-----|-------|
| Published | #047857 | Emerald + check-circle (dark `#34D399`) |
| Draft | #B45309 | Amber + dashed circle (dark `#FBBF24`) |
| In Review | #B45309 | Amber + eye icon: not live, same family as Draft |
| Scheduled | #4F46E5 | Indigo + clock (dark `#818CF8`) |
| Danger | #A8123A | Crimson. Destructive actions and errors only (dark `#FFA3BE`; soft fill `#FBE9EF`, border `#F0C2D0`). Filled Delete buttons use white text on `#A8123A`, or on `#D02F5C` in dark mode |

Status is never color alone: always an icon or dot plus a label.

### Accessibility

Measured with WCAG 2.1 relative luminance:

| Pair | Ratio | Verdict |
|---|---|---|
| Ink `#1B1B1F` on Canvas `#FAFAFB` | 16.46:1 | AAA |
| White on Ink (filled button) | 17.17:1 | AAA |
| Canvas dark `#0D0D0F` on Bone (filled button, dark) | 17.82:1 | AAA |
| Text Muted `#6B6B75` on Canvas / Subtle | 5.05:1 / 4.71:1 | AA |
| Text Muted dark `#85858F` on Surface / Subtle | 4.99:1 / 4.60:1 | AA |
| Ink on Coral `#FF5A4D` | 5.58:1 | AA |
| White on Coral | **3.08:1** | **Fails AA for text**: always use Ink |
| Coral Strong `#EE4436` on white / Coral Soft | 3.81:1 / 3.41:1 | Icons and lines only (needs 3:1) |
| Status labels on Coral Row `#FFF5F2` | 4.52:1 or better | AA |
| AI Violet on Coral Soft `#FFEFEB` | **4.34:1** | **Fails AA for text**: keep status labels off Coral Soft |
| Danger `#A8123A` on white / its soft fill | 7.47:1 / 6.40:1 | AAA / AA |
| Danger dark `#FFA3BE` on Surface | 9.75:1 | AAA |
| White on dark Delete button `#D02F5C` | 4.95:1 | AA |
| Published / Draft / Scheduled / Violet on white | 5.48 / 5.02 / 6.29 / 4.84 | AA |

**Why Danger is crimson:** the old red (`#DC2626`) sat close to coral. Crimson doubles the distance between them, also for people with red-green color blindness, and is darker than coral, so the two differ even in greyscale.

A custom `brand.accent_hex` must clear 4.5:1 against white for filled buttons. The CP's accent override already validates this; keep that gate.

---

## 2. Typography

### Font Stack

```css
--font-heading: 'Inter Variable', 'Inter', -apple-system, BlinkMacSystemFont, sans-serif;
--font-body: 'Inter Variable', 'Inter', -apple-system, BlinkMacSystemFont, sans-serif;
--font-mono: 'JetBrains Mono Variable', 'JetBrains Mono', ui-monospace, monospace;
--font-serif: 'Newsreader', 'Source Serif 4', Georgia, serif; /* optional, editorial prose headings only */
```

Both fonts are self-hosted through `@fontsource-variable/*`: no Google Fonts request, no third-party call from the CP. Newsreader is declared in the stack but not yet bundled; add `@fontsource-variable/newsreader` before any screen relies on it.

**Mono is for things a machine reads:** slugs, handles, routes, file paths, token prefixes, keyboard shortcuts, versions, timestamps (`tabular-nums`). Never for prose, labels or headings.

### Type Scale (Control Panel)

| Element | Size | Weight | Line Height | Tracking |
|---------|------|--------|-------------|----------|
| Entry title | 30px | 700 | 1.2 | -0.025em |
| Section heading | 20px | 600 | 1.3 | — |
| Prose H2 (editor) | 26px | 700 | — | — |
| Prose body (editor) | 15.5px | 400 | ~1.7 | — |
| UI body | 14px | 400 | 1.5 | — |
| Field label | 13px | 500 | — | — |
| Micro / badge | 12px | 500 | — | — |

The editor measure is `68ch`. Tables and inputs are 36px tall.

Marketing pages (docs site, README art) may go larger: 48/36/28px headings, 600–700 weight, same families. Don't introduce a third display face.

---

## 3. Logo Usage

### The Mark

A robin standing upright, with a coral ember for a breast, beside the name "Stoke".

In an old folk tale a robin fans a dying fire with its wings to keep it alive, and the heat turns its breast red. That is stoking: small, patient work that keeps something going. Tell the story once, on an about page or in a talk. Don't explain it next to the logo.

The name is drawn from Gabarito ExtraBold (SIL Open Font License) with its own spacing, and converted to outlines. Gabarito belongs to the logo only. It is not a brand typeface, so never set headings or UI in it, and never retype the logo.

### Files

All files live in `resources/brand/`. The SVGs are the masters; export PNGs from them, never from a screenshot.

| File | Use |
|------|-----|
| `stoke-logo-light.svg` | Default logo, on white and light surfaces |
| `stoke-logo-dark.svg` | On dark surfaces |
| `stoke-logo-ink.svg` | One color on light or on Coral: print, partner pages, stamps |
| `stoke-logo-bone.svg` | One color on dark |
| `stoke-robin-{light,dark,ink,bone}.svg` | Robin alone, 24px and up: avatars, app icons, places that already say "Stoke" |
| `stoke-robin-16.svg`, `stoke-robin-16-dark.svg` | Robin alone below 24px: bigger eye, firmer beak, ember on the pixel grid |
| `favicon.svg` | The small robin, switching between light and dark with the browser |
| `stoke-firedog-{light,dark,ink,bone}.svg` | Mascot |

### Construction

Use the files as they are. These rules are here so that anyone redrawing the logo gets the same result.

- The belly rests on the baseline with the same overshoot as the "o". The tail hangs below it, like a descender.
- The top of the ember meets the top of the "o".
- The tip of the beak points along the top of the "k".
- The space from chest to "S" is half the x-height.

### Clear Space

Keep at least one ember's width free on every side. The ember is about 37% of the logo's height.

### Minimum Size

| Version | Minimum |
|---------|---------|
| Logo (digital) | 24px high (85px wide) |
| Robin, full drawing | 24px |
| Robin, small drawing | 16px |
| Firedog | 48px wide |
| Logo (print) | 25mm wide |

Logo heights of 34, 68 and 102px put the baseline exactly on a pixel.

### Colors

| Version | Robin and name | Ember |
|---------|----------------|-------|
| Light | Ink `#1B1B1F` | Coral `#FF5A4D` |
| Dark | Bone `#F5F5F6` | Coral (dark) `#FF6F62` |
| One color | Ink or Bone | Same color, set off by a ring |

On a Coral background, use the one-color Ink version. The two-color robin would lose its breast, and Bone on Coral is too faint.

### The Firedog

A firedog is the iron stand that holds logs in a hearth. Ours is a dachshund with a log on its back.

- **Use it for** "page not found", empty screens, docs, stickers and release notes.
- **Don't use it** as a logo or favicon, or locked up with the name.
- **Don't use it** where something has gone badly wrong: data loss, security warnings, destructive confirmations.
- **Don't use it** to stand for AI or an agent. Stoke's AI is a tool, not a character.
- One firedog per screen, always facing right and never given props, outfits or expressions.

### Don'ts

- Don't recolor the logo outside Coral, Ink and Bone.
- Don't flip, tilt, stretch or outline the robin, or move the ember.
- Don't redraw the robin flying, or with a swooping tail or raised wing. It starts to look like the old Twitter bird.
- Don't add glow, shadow, gradient or a flame emoji next to it.
- Don't set the name in all caps, in the serif or in another font.
- Don't put Stoke's mark on a user's public site.

---

## 4. Voice & Tone

### Brand Personality

| Trait | Description |
|-------|-------------|
| **Calm** | We never hype or shout. The product is a quiet studio, so the words are too. |
| **Exact** | We name the file, the field, the command. Specific beats impressive. |
| **Candid** | We say what's beta, what's missing and what broke. Fail loud, in copy as in code. |
| **Fluent** | We write for two readers at once: a person skimming and an agent parsing. Plain structure, stable terms. |

### Voice Chart

| Trait | We Are | We Are Not |
|-------|--------|------------|
| Calm | Unhurried, matter-of-fact | Breathless, exclamation-heavy, "🚀" |
| Exact | `content/articles/hello.md`, line 4, `title` is required | "Something went wrong" |
| Candid | "Laravel Rust is in beta; here's what that means" | Vague "enterprise-ready" claims |
| Fluent | Short sentences, one term per concept | Clever wordplay that an agent (or a non-native reader) can't parse |

### Tone by Context

| Context | Tone | Example |
|---------|------|---------|
| README / landing | Confident, concrete | "Stoke keeps your content in plain files and gives agents a schema to write against." |
| Docs | Instructional, second person | "Run `stoke validate`. Fix the first diagnostic, then run it again." |
| CLI output | Terse, machine-friendly | `✗ content/articles/hello.md:4 title: required (fix: add a title)` |
| CP success toast | Brief, past tense, no "successfully" | "Changes saved." / "Published." |
| CP error toast | What happened + what to do | "Couldn't save the page tree. Reload and try again." |
| Validation | Count + where | "3 fields need attention." |
| Empty state | One sentence + one action | "No articles yet." [New article] |
| Agent-facing (`SKILL.md`, MCP errors) | Imperative, deterministic | "Call `get_blueprint_schema` before `create_entry`." |
| Destructive confirm | Plain consequences | "Delete 'Zero-latency editorial'? This removes the file from Git on the next commit." |

### CP Microcopy Rules

- Errors start with **"Couldn't …"**, never "Unable to …" or "Failed to …". (Today the CP mixes all three; see the consistency note below.)
- No "successfully", no "Oops", no exclamation marks, no emoji in product UI.
- Buttons are verbs: "Publish", "Save draft", "Approve & publish", not "OK" or "Submit".
- Sentence case everywhere except proper nouns ("AI / MCP Inbox", "Blueprint").
- Product terms, used consistently: Entry, Collection, Blueprint, Fieldset, Block, Aesop (the editor), Replicator, Global, Navigation, Taxonomy, Asset, Inbox. Never rename them for variety.

### Prohibited Terms

| Avoid | Reason |
|-------|--------|
| Blazing fast | Hype; quote a measured number instead |
| Revolutionary | Hype |
| Seamless | Vague and overused |
| AI-powered | Stoke isn't a chatbot; say what the agent can do |
| Magic / magically | Hides the mechanism, and the mechanism is the selling point |
| Simply / just | Condescending when the reader is stuck |
| Successfully | Redundant in success messages |
| Stoked | Slang; off-voice |
| Headless (as the main pitch) | Stoke is flat-file and server-rendered first; the Content API is a side door |
| Production-ready | Not until Phase 6 ships and Laravel Rust leaves beta |

---

## 5. Imagery Guidelines

### Photography Style

Stoke's own material uses almost no photography. When it does (docs examples, the Fieldnotes Journal demo site), use natural light, warm tones, real workspaces and paper. No stock handshakes, no glowing brains, no robot hands typing.

### Illustrations

- Prefer real UI screenshots (CP in light *and* dark) and real file trees or terminal output over illustration.
- Diagrams: 1.5px strokes, Graphite neutrals, a single Coral highlight for "the thing to look at", Violet only for agent paths.
- No isometric 3D, no blobs, no purple-blue gradients.

### Icons

- Lucide, 1.5px stroke, outline only, 16px in UI (20px in empty states).
- One icon per empty state. No custom illustrated icons in the CP, with one exception: full-page "not found" and first-run empty screens may show the [firedog](#the-firedog) in place of the icon. Empty lists and panels inside a page keep the Lucide icon.

#### AI icon

AI and agent activity is marked with a quill whose barbs are two lines of text (`AiIcon`, `resources/js/components/icons/AiIcon.tsx`), not Lucide's sparkles. It says "writing" and nods to the robin without a star, a robot or a face.

- It is drawn on the Lucide 24px grid and takes the same props, so use it like any Lucide icon.
- Violet (`text-ai`) when it carries color, and always with a text label ("AI / MCP Inbox", "MCP Draft", "Generate alt text").
- Keep exactly two lines in the vane: a third blurs at 14px.
- `sparkles` stays available as a fieldset and block icon name for site authors; it no longer means AI in the CP.

---

## 6. Design Components

These summarize decisions that live in `app.css` and on the Paraframe board (`01ma4hp9c1xcnp1pqp8j3hbcac`).

### Buttons

| Type | Background | Text | Border Radius |
|------|------------|------|---------------|
| Primary | Ink / Bone (`--accent-primary`) | White (light) / `#0D0D0F` (dark) | 8px |
| Secondary | Surface + 1px Border Strong | Ink | 8px |
| Ghost | Transparent | Ink Secondary | 8px |
| Destructive | Danger | White | 8px; always behind a confirm dialog |

Every primary action is Ink in light mode and Bone in dark mode, including "Approve & publish" in the Inbox.

### Spacing & Radius

| Element | Value |
|---------|-------|
| Chips, inputs | 6px radius |
| Buttons, cards, popovers | 8px radius |
| Modals, slideouts | 12px radius |
| Rail / inspector / top bar | 248px / 336px / 52px |
| Row + input height | 36px |
| Focus ring | 2px Ink (light) or Bone (dark) outline, 2px offset |

---

## AI Image Generation

### Base Prompt Template

```
Calm editorial software aesthetic. Cool near-neutral greys (#FAFAFB, #E4E4E8, #1B1B1F) or near-black (#0D0D0F, #151518), a single coral accent (#FF5A4D, #FF6F62 on dark). Soft natural light, matte paper textures, generous negative space, precise thin lines. No gradients, no neon, no robots.
```

### Style Keywords

| Category | Keywords |
|----------|----------|
| **Lighting** | soft daylight, matte |
| **Mood** | calm, focused, crafted, quiet |
| **Composition** | centered, generous whitespace, grid-aligned |
| **Treatment** | muted, cool-neutral background with one coral highlight |
| **Aesthetic** | editorial, studio, workshop, paper and ink |

### Visual Mood Descriptors

- A tidy writing desk at dawn with one lamp on
- A banked fire: steady heat, not a blaze
- A well-kept notebook next to a terminal

### Visual Don'ts

| Avoid | Reason |
|-------|--------|
| Purple-blue gradients, glassmorphism | Generic SaaS; Violet is reserved for agents |
| Flames, explosions, rockets | Over-literal fire and hype |
| Robots, glowing brains, circuit boards | Clichéd AI imagery; Stoke's AI is a tool, not a character |
| Rust crab or gear motifs | Implies an affiliation Stoke doesn't have |

### Example Prompts

**Hero Banner:**
```
Wide editorial still life: an open paper notebook beside a laptop showing a calm light-grey writing interface, a single small coral (#FF5A4D) object as the only accent, soft morning light, lots of negative space, matte, no text.
```

**Social Media Post:**
```
Square composition on near-black (#0D0D0F): a single coral (#FF6F62) sphere centered, soft shadow, minimal, no flames, no text.
```

---

## Consistency Notes (found while writing this)

1. **Error phrasing is mixed in the CP:** 4× "Unable to …", 4× "Failed to …", 1× "Couldn't …" in `resources/js`. Standardize on "Couldn't …" plus a next step.
2. **Newsreader is referenced but not bundled.** Either add `@fontsource-variable/newsreader` or drop it from the stack.
3. **The logo has no trademark clearance.** Have it checked before a public launch, especially against other bird marks.

## Changelog

| Version | Date | Changes |
|---------|------|---------|
| 1.4 | 2026-12-27 | Replaced the sparkles AI marker with the feather-of-lines `AiIcon` |
| 1.3 | 2026-12-19 | Coral now marks selected, active and on states in the Control Panel; Danger moved from red to crimson; focus is always Ink or Bone |
| 1.2 | 2026-12-19 | Replaced the Ember and Warm Stone palette with Ink and Coral. Ember was too close to Claude, Laravel, TinaCMS and Craft, and to our own Draft and Danger colors |
| 1.1 | 2026-12-19 | Replaced the interim "S" monogram with the robin logo; added files, construction, sizes, colors and the firedog mascot |
| 1.0 | 2026-12-18 | Initial guidelines, derived from `CMS_IMPLEMENTATION_PLAN.md`, `resources/css/app.css` and the Paraframe board |
