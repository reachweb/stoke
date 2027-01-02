# Stoke Website Documentation Specification

- **Target docs directory:** `../stoke-website/content/collections/docs/`
- **Target releases directory:** `../stoke-website/content/collections/releases/`
- **Source codebase (truth):** current `stoke` repository root
- **Static export target:** `../stoke-website/dist/` (base URL `https://stoke.rs`)

---

## 1. Canonical 40-Page URL Ownership Map (Say Each Thing Once)

Never repeat an explanation owned by another page. Write one concise sentence and link with the exact trailing-slash URL (e.g. `[Blueprints and fieldsets](/docs/blueprints/)`).

### Start (`group: start`, `room: boiler_room`, `dark_header: false`)
- `110` `/docs/quickstart/` — Quickstart
- `120` `/docs/how-stoke-works/` — How Stoke works *(flat-file vs SQL boundary, workspace folder tour, ArcSwap ContentGraph & live reloads, SafePath atomic writes, deterministic key ordering, strict YAML 1.2 rules & DoS limits, starter presets & frontend modes)*
- `130` `/docs/install/` — Install the binary
- `140` `/docs/herd/` — Laravel Herd
- `150` `/docs/upgrading/` — Upgrade and maintain *(`stoke upgrade`, `stoke skills:sync`, `stoke validate --strict` in CI, `stoke search:reindex`, `stoke maintenance:prune` & scheduler)*
- `160` `/docs/statamic/` — Coming from Statamic *(Statamic-to-Stoke concept map and honest differences)*

### Content (`group: content`, `room: archive_room`, `dark_header: false`)
- `210` `/docs/collections/` — Collections and entries *(`collection.yaml`, route tokens, dedicated `home` collection, dated collections, structured page trees, frontmatter format, status lifecycle)*
- `220` `/docs/blueprints/` — Blueprints and fieldsets *(blueprint paths including `blueprints/forms/<handle>.yaml`, sections/placement/widths, snake_case handles, `deny_unknown_fields`, reusable fieldsets & Lucide icons, `presentation` items, all 15 `validate:` rules at `#validation`, `show_when`/`hide_when` & `root.*`, Draft 2020-12 JSON Schema)*
- `230` `/docs/fieldtypes/` — Fieldtypes *(all 20 fieldtypes: blueprint YAML, Control Panel UI, saved YAML)*
- `240` `/docs/blocks/` — Blocks, Replicator and Aesop *(`blocks/*.yaml`, reserved keys `id`/`type`/`enabled`, `replicator` vs `aesop`, ProseMirror JSON & Markdown coercion, `render_blocks()` & `templates/blocks/<type>.html`)*
- `250` `/docs/navigation-globals-taxonomies/` — Taxonomies, globals and navigation *(`taxonomy.yaml` & terms, globals & `globals.site` & private globals, navigation trees & `nav()`)*
- `260` `/docs/images/` — Images and assets *(local `/assets/*`, `.meta/*.yaml` sidecars & focal points, upload security & SVG sanitizer, `/img/{preset}/*` & HMAC `/img/custom/*`, `picture()` & `| image(...)`, S3/R2/MinIO options)*
- `270` `/docs/multi-site/` — Multi-site and localization *(`sites:` config & `fallback_site`, site-scoped folders, `origin_id` & `localizable`, origin drift tracking, `site.url_prefix`, `__(...)` & `trans_choice(...)`, reciprocal `hreflang`)*
- `280` `/docs/forms/` — Forms *(flat-file `content/forms/*.yaml` & `blueprints/forms/*.yaml`, starter presets, 11 form-safe fieldtypes & `presentation` items, `accepted`/`phone` rules, private/ephemeral file uploads, 5-layer anti-spam, caps/schedules/privacy/retention)*

### Templates (`group: templates`, `room: print_room`, `dark_header: true`)
- `310` `/docs/templates/` — Template basics and routing *(MiniJinja layouts/extends/includes, auto-escaping & VM/depth caps, hot reload, `SiteRouter` precedence, template fallback order, 7-layer Data Cascade & `LazyEntry`)*
- `320` `/docs/filters/` — Queries, filters and functions *(`collection()` query & pagination, `entry_by_id`, `nav`, `taxonomy`, `global`, rendering & form helpers, all 8 built-in filters)*
- `330` `/docs/css-and-javascript/` — CSS and JavaScript
- `340` `/docs/seo/` — SEO, sitemap and RSS *(`seo_head()` precedence & JSON-LD `@graph`, `seo` fieldset & `globals/seo.yaml`, `/sitemap.xml`, `/robots.txt`, `/rss/{collection}.xml`)*
- `350` `/docs/search/` — Search *(SQLite FTS5 BM25 keyword search, `<mark>` snippets, optional semantic vector embeddings & hybrid RRF search, `/api/v1/content/search`)*
- `360` `/docs/forms-templates/` — Form templates and Automagic URLs *(`form()` + 6 composable helpers, template overrides, Automagic `/f/{handle}`, stateless `_stoke_form_sig` + signed `stoke_form_flash` PRG + static cache bypass, opt-in `/vendor/stoke-forms/forms.js` & Precognition, headless `POST /api/v1/forms/{handle}` + `GET /forms/{handle}/token` + static export)*

### Control Panel (`group: control_panel`, `room: study`, `dark_header: false`)
- `410` `/docs/control-panel/` — Set up, users and roles *(`stoke migrate`, `/cp/setup` vs `user:create`, login lockout & `auth.remember_days`, CSRF/history encryption & CP/public isolation, RBAC roles & scoped wildcards, Dashboard, Settings)*
- `420` `/docs/write-an-entry/` — Write and manage entries *(Collection index & bulk actions, Entry editor, Aesop `/` slash menu, Replicator drag-and-drop, Slideout Drawers, Page Trees, Navigation Builder, Asset Manager & Focal Point Editor, Visual Blueprint Builder)*
- `430` `/docs/live-preview/` — Live preview and click-to-edit *(Split-Screen Live Preview, draft overlay, Idiomorph + Reverb/polling, Click-to-Edit markers, Block Quick Actions, floating `Details` sheet, preview CSP)*
- `440` `/docs/review-and-schedule/` — Revisions, review and scheduling *(autosaves vs immutable revisions & diffs & ETag locking, editorial review approvals, scheduled publishing workflows, Reverb presence)*
- `450` `/docs/git/` — Git and GitHub *(`git:` config, `gix` read-only status/diff/log, queued Git sync, GitHub push & Pull Request publishing, conflict recovery, allowlisted vs blocked paths)*
- `460` `/docs/brand-and-shortcuts/` — Brand and shortcuts *(white-label `brand.*`, boot-time `cp_prefix`, Command Palette `Cmd+K` & shortcuts, on-disk CP overrides, local Inertia DevTools)*
- `470` `/docs/forms-workspace/` — Form builder, Connect and Inbox *(`/cp/forms`, 3-panel Visual Form Builder, Connect Email/`lettre` SMTP/Slack/Webhooks + `mail` queue + delivery logs + spam rescue, live Submissions Inbox + slideout + CSV/JSON exports + Reverb channels, Settings tab, 6 handle-scoped RBAC permissions)*

### Agents & AI (`group: agents`, `room: post_room`, `dark_header: true`)
- `510` `/docs/connect-an-agent/` — Connect an agent
- `520` `/docs/mcp-tools/` — MCP tools and resources *(all 33 annotated MCP tools, all 10 `stoke://` resources, 4 MCP Prompts, `McpToolError` self-healing envelope, 6 embedded Agent Skills)*
- `530` `/docs/tokens-and-scopes/` — Tokens, scopes and security *(`token:create`/`revoke`, SHA-256 storage, 5 scopes including opt-in `mcp:submissions` excluded from `mcp:*`, `/mcp` DNS-rebinding `Origin`+`Host` allowlists, rate limits, audit logs, `stdio` stdout hygiene)*
- `540` `/docs/draft-only/` — Draft-only and the Inbox *(draft-only enforcement, `DRAFT_POLICY_ENFORCED`, `/cp/ai-inbox` review workflow)*
- `550` `/docs/built-in-ai/` — Built-in Control Panel AI *(opt-in fail-closed design, providers/tiers, budgets/redaction, AI Studio `Cmd+J`, entry/asset actions, CLI `ai:*`)*

### Ship (`group: ship`, `room: boathouse`, `dark_header: false`)
- `610` `/docs/deploy/` — Deploy to a server
- `620` `/docs/docker/` — Docker and Compose *(GHCR multi-arch images, `INCLUDE_GIT`, volume mounts, Compose profiles, multi-node Postgres + S3)*
- `630` `/docs/static-export/` — Static export *(`stoke build --static`, draft/schedule isolation, pre-rendered images, exclusions, static hosts)*
- `640` `/docs/caching-and-webhooks/` — Caching and webhooks *(`StaticHtmlCache`, image cache, `config/webhooks.yaml`, SSRF defense, HMAC-SHA256 signing, retries & coalescing)*
- `650` `/docs/benchmarks/` — Benchmarks

### Reference (`group: reference`, `room: darkroom`, `dark_header: false`)
- `710` `/docs/cli/` — Command line *(complete lookup table and flags for every `stoke` CLI command and runtime queue/workflow/cache/route command)*
- `720` `/docs/configuration/` — Configuration *(complete annotated `config/stoke.yaml` reference + complete `.env` variable tables)*
- `730` `/docs/content-api/` — Content API *(all `/api/v1/content/*`, `/api/version`, `/up` endpoints, response shapes, caching, draft/private isolation)*

---

## 2. Verified Screenshots (`public/screens/*.webp`)

Reference via `figure` block (`image: screens/<name>.webp`):

- **Core Control Panel:** `cp-dashboard.webp`, `cp-collections.webp`, `cp-page-tree.webp`, `cp-blueprint-builder.webp`, `cp-blocks-editor.webp`, `cp-nav-tree.webp`, `cp-assets-focal.webp`, `cp-multisite.webp`, `cp-live-preview-blocks.webp`, `cp-revisions.webp`, `cp-git.webp`, `cp-settings.webp`, `cp-ai-settings.webp`, `cp-ai-studio.webp`, `cp-command-palette.webp`
- **Existing feature shots:** `click-to-edit.webp`, `mcp-inbox.webp`, `mcp-tokens.webp`
- **Forms (`v0.4.3`):** `forms-automagic.webp`, `cp-forms-index.webp`, `cp-forms-builder.webp`, `cp-forms-connect.webp`, `cp-forms-submissions.webp`

### Capturing New Screenshots
- Brand the temporary demo site as **Gale & Daughter** (never use generic placeholder copy).
- Viewport `1440×900`, `deviceScaleFactor: 2`, light mode, wait for `document.fonts.ready` and `networkidle`.
- Convert PNG → WebP via `cwebp -quiet -q 88`.
- Visually inspect every generated `.webp` with `read_file` before referencing it.

---

## 3. Strict YAML 1.2 & Blueprint Contracts

### Doc Entry (`content/collections/docs/<slug>.md`)

```yaml
---
id: 01JFA000000000000000000XXX   # unique 26-char Crockford Base32 ULID
blueprint: collections/docs/doc
title: Page Title
slug: <slug>
status: published
published_at: "2026-12-30T17:00:00Z"
lead: One concise sentence used as subtitle and meta description (<= 155 chars).
group: start | content | templates | control_panel | agents | ship | reference
order: <integer>
written: true
room: boiler_room | archive_room | print_room | study | post_room | boathouse | darkroom
dark_header: true | false       # true ONLY for print_room and post_room
blocks:
  ...
---
```

Allowed `doc` block types (`deny_unknown_fields` enforced by `stoke validate --strict`):
- `heading`: `id`, `type: heading`, `enabled: true`, `anchor_id` (`^[a-z0-9]+(?:-[a-z0-9]+)*$`, unique on page), `title`, optional `code_token`, `level: h2 | h3`, optional `step_number`, optional `toc_label`, `in_search: true | false` (`true` for `h2`, `false` for `h3`; `false` for final `Where to go next` with `anchor_id: next` and `extra_top: true`), `extra_top: true | false`
- `prose`: `id`, `type: prose`, `enabled: true`, `style: normal | ask`, `body` (Markdown; supports `{stoke_version}`, `{stoke_tag}`, `{stoke_install}`)
- `command`: `id`, `type: command`, `enabled: true`, optional `label`, `code`, `copyable: true | false`, `tall: true | false`, `diff: true | false`
- `output`: `id`, `type: output`, `enabled: true`, optional `label`, `output`, optional `bold_text`
- `note`: `id`, `type: note`, `enabled: true`, `title`, `body` (Markdown)
- `rows`: `id`, `type: rows`, `enabled: true`, `items:` list of `row_item` (`id`, `type: row_item`, `enabled: true`, `term`, `description`)
- `figure`: `id`, `type: figure`, `enabled: true`, `image: screens/<file>.webp`, `alt`, optional `caption` (Markdown), `crop: none | tight | tight_left | tight_tall`

### Release Entry (`content/collections/releases/YYYY-MM-DD.X-Y-Z.md`)

```yaml
---
id: 01JFA000000000000000000XXX
blueprint: collections/releases/release
title: "0.4.X"
slug: 0-4-x
status: published
published_at: "2026-12-30T16:48:00Z"
excerpt: "Short 1-sentence summary (~140–175 chars, no Oxford comma in short lists)."
unreleased: false
sections:
  - id: 01JFA000000000000000009X01
    type: release_group
    enabled: true
    heading: New                # New | Changed | Fixed | Removed
    items:
      - id: 01JFA000000000000000009X02
        type: release_item
        enabled: true
        title: Feature title
        body: 'Concise British-English description with <code class="nb">tokens</code> and [trailing-slash links](/docs/slug/).'
        has_image: false
---
```

---

## 4. Hard Formatting & Build Traps (Never Violate)

1. **Unique 26-char ULIDs everywhere:** Use `01JFD<3-digit-order>00000000000000<4-digit-seq>` for every block AND every `row_item`. Zero duplicates.
2. **Never write `stoke.example`:** `scripts/check-site.mjs` fails on `/stoke\.example/`. Use `gale.example` or `gale.test`.
3. **Trailing slashes on all internal links:** Always link `/docs/<slug>/`, `/changelog/`, or `/docs/<slug>/#<verified-anchor>`. Non-trailing links trigger 301/308 failures in `check-site.mjs`.
4. **CommonMark emphasis inside raw HTML `<code>` tags:** CommonMark parses `*` and `_` inside raw HTML `<code class="nb">...</code>` spans! Whenever a paragraph or `row_item` contains wildcards or leading/trailing underscores inside raw `<code>` tags (such as `*_env`, `STOKE_SLACK_*`, `STOKE_FORM_*_SECRET`, `_stoke_`), escape `*` as `&#42;` and `_` adjacent to `&#42;` or at word edges as `&#95;`. Always run `grep -n '<em>'` on the built `dist/` HTML after building.
5. **No `**bold**` inside `release_item` `body`:** `templates/releases/*.html` styles `.rel li strong` as a `display: block; font-size: 20px` item heading. Bold inside `body` breaks layout.
6. **Strict YAML 1.2 quoting:** Quote any single-line scalar containing `: `, `#`, `{`, `}`, `[`, `]`, `*`, `&`, `@`, or leading quotes. Prefer `|-` block scalars for multiline prose and code.
7. **Prefer `rows` over wide Markdown tables:** `rows` (`<dl class="dl">`) is the site's native responsive two-column reference layout and never causes horizontal scroll on 360px viewports.
8. **Inline code wrapping:** Use `<code class="nb">short_token</code>` for short identifiers and `<code>long/<wbr>file/<wbr>path.yaml</code>` for long paths/env vars so mobile viewports never overflow.

---

## 5. Voice, British English & Humanizer Standards

- **British English** throughout prose (`colours`, `behaviour`, `recognises`, `sanitised`, `localised`, `organise`, `enquiry`, `millimetres`), except when quoting American-spelled config/code keys (`color`, `localizable`, `accent_hex`, `sanitize`).
- **Gale & Daughter workshop universe:** Keep examples anchored in one Dorset kite-making workshop (Ros Gale, Nell Gale, `ros@gale.example`, `gale.example`, box kites, Hargrave kites, ripstop nylon, Sitka spruce spars, Chesil Beach, occasional seagull).
- **Spare, concrete, zero AI tells (enforced via `humanizer` + `humanizing-writing`):**
  - Ban "not X, but Y" / "not just X, but Y", "not only X but also Y", "moreover/furthermore/additionally", trailing `-ing` significance clauses ("..., ensuring..."), buzzwords ("robust", "seamless", "streamline", "leverage", "powerful", "comprehensive", "effortless", "delve", "crucial", "quietly"), forced triads, paired em dashes, bold-label bullet padding, and recap closing lines.
  - Short paragraphs (1–3 sentences), plain active verbs (`is`, `has`, `uses`, `runs`, `writes`), concrete paths and commands.
  - 1–2 dry, understated workshop touches per page at most — never puns, never cheerleading, never chatty.
