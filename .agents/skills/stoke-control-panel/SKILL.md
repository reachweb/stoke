---
name: stoke-control-panel
description: Extend or modify Stoke CMS Control Panel pages, React 19 + Inertia v3 + shadcn/ui components, three-layer Tailwind v4 design tokens, Reverb WebSocket channels, or Durable Workflows. Use when editing resources/, src/http/handlers/cp/, src/compat/, or adding custom CP fieldtypes, live props, or editorial workflows.
---

# Stoke Control Panel, Design System & Laravel Rust Integration

The Control Panel (`/cp/*`) is a React 19 + TypeScript + Tailwind CSS v4 + `shadcn/ui` + TipTap SPA served over Laravel Rust's native Inertia v3 protocol. Public delivery stays strictly Zero-JS.

## Strict Route & Middleware Isolation

- **Control Panel (`/cp/*`):** Mounted inside `routing.web(...)` with session, CSRF (`PreventRequestForgery`, returning `403` + `X-CSRF-Error: token-mismatch`, or `303` redirect-back + flash on `X-Inertia: true` CP visits), auth/RBAC middleware, and `inertia::Middleware`.
- **Stateless routes (public delivery, `/img/*`, `/sitemap.xml`, `/robots.txt`, `/rss/*`, `/api/v1/content/*`, `/mcp`):** Mounted inside `routing.routes(...)` with **zero** session, CSRF, or Inertia overhead.
- **Routing syntax (`laravel-rust v0.7.0`):** Use `{*path}` for catch-all wildcards; path params must terminate their segment; `Router` has no `nest_service` (use `route.on(&[Method::GET, Method::POST, Method::DELETE], path, handler)`); keep `.fallback(public::resolve)` (`GET`/`HEAD`-only in `v0.3+`, preserving `public/` static file serving).

## Three-Layer Design Token Architecture (`resources/css/app.css`)

Stoke follows the **"Quiet Studio" (Ink and Coral)** visual system: cool Graphite light mode (`#FAFAFB`), near-black Obsidian dark mode (`#0D0D0F`), Ink (`#1B1B1F`) / Bone (`#F5F5F6`) primary buttons and focus rings, Coral (`#FF5A4D` light / `#FF6F62` dark, with Ink `#1B1B1F` on top — never white) strictly for selected, active, and on states, Crimson (`#A8123A` light / `#D02F5C` dark `danger-fill` with white text) for destructive actions and errors, and AI Violet (`#6D5CE7` / `#9A8DF7`) reserved exclusively for MCP/agent activity.

1. **Layer 1 — Primitives (`--p-*`):** Raw graphite, obsidian, ink, bone, coral, status, and font family scales inside `:root`.
2. **Layer 2 — Semantics:** Theme-aware variables (`--bg-surface`, `--bg-elevated`, `--fg-primary`, `--fg-muted`, `--border-subtle`, `--border-focus`, `--accent-primary`, `--signal`, `--signal-strong`, `--fg-on-signal`, `--status-danger-fill`, `--fg-on-danger`, `--status-ai`, `--logo-body`, `--logo-ember`) switched cleanly between light and `.dark`.
3. **Layer 3 — Component / Tailwind v4 (`@theme inline`):** Maps semantic tokens to Tailwind utilities (`bg-surface`, `text-ink`, `border-border`, `bg-accent` for buttons, `bg-signal` / `text-signal-strong` / `text-on-signal` for state, `bg-danger-fill` / `text-on-danger` for filled destructive buttons).
4. **White-label brand override:** Custom `config/stoke.yaml` `brand.accent_hex` (anything other than default `#1B1B1F`) injects via `<style id="stoke-brand-accent" nonce="{{ csp_nonce() }}">` in `resources/views/app.html` and overrides both `accent` and `signal` tokens (`--signal`, `--signal-strong`, `--fg-on-signal`, `--border-accent-soft`, `--bg-row-selected`) while leaving `--logo-body` and `--logo-ember` untouched.

**Token rule:** Never hardcode hex/RGB colors inside `resources/js/` React components. Always reference semantic Tailwind classes backed by Layer 2/3 tokens. Use coral (`bg-signal`) strictly for selected, active, or on states—including the 2px active tab underline on `BlueprintForm` section tabs and `/cp/ai-inbox` tabs—never for buttons, small text, badges, neutral notices, or focus outlines.

## Mandatory `src/compat/` Adapters (`laravel-rust v0.7.0`)

Isolate CP handlers and services from `0.x` beta framework churn by routing through `src/compat/`:

| Adapter | Purpose & Key Symbols |
| :--- | :--- |
| `src/compat/inertia.rs` | `FieldError`, `normalize_field_path` (converts `data.blocks[1].cta_url` -> `data.blocks.1.cta_url` for Inertia error bags), page rendering, `defer`, and Reverb live props (`live_on_private`, `live_on_event`). |
| `src/compat/workflow.rs` | `WorkflowRunStatus` (`#[derive(laravel::Enum)]`), nanosecond-exact `chrono_to_jiff` / `jiff_to_chrono`, `review_token`, and `WorkflowController` (`WorkflowController::find`, `WorkflowController::list_runs`, `WorkflowController::resume`, `WorkflowController::cancel`, `WorkflowController::retry`). |
| `src/compat/storage.rs` | `StokeDisk` async trait, `LaravelStorageDisk` (uses `get_with_limit` bypassing the 8 MiB cap and `StokeDisk::delete_many` for batched S3 deletes), and `LocalFsDisk` (context-free for `stoke-media` & `stoke mcp`). |
| `src/compat/ai/` | `AiCapability` (`to_modality()` -> `laravel::ai::Modality`), `ai_provider_supports_capability` (delegating to `Ai::supports`), `AiUnavailable` (`503 ai_not_configured` / `403 ai_capability_disabled`), `ensure_ai_capability`, `ensure_ai_alt_text_enabled`, `StokeTokenBudgetMiddleware`, per-user AI rate limiting, bounded `safe_asset_attachment`, and secret-free `AiStatusReport` (keeping `crates/stoke-*` free of `laravel::ai`). |
| `src/compat/mail.rs` | Wires `laravel::mail` (`Resend`, `Ses`, `Log`, `Failover`) and registers Stoke's custom pure-Rust `lettre` (`tokio1-rustls-tls` + `aws-lc-rs`, lazy Tokio pool) `smtp` driver via `Drivers::extend("smtp", ...)` powering queued Form Connect emails. |

### Critical Inertia & Context Invariants

- **Never name an Inertia prop `head`:** `laravel-rust`'s Inertia serializer reserves `head` for document metadata; naming a prop `head` collides with page rendering.
- **Propagate `laravel::context::Context` into spawned tasks:** Background tasks spawned via `tokio::spawn` do not inherit task-local `Context`. Capture `laravel::context::Context::current()` before spawning and execute DB/event calls inside `ctx.clone().scope(async move { ... }).await`.
- **Keep domain crates context-free:** `crates/stoke-*` must never depend on `laravel-rust` or require a booted `Context`.
- **Rate limits, localization, streams & transactions (`v0.5.0`–`v0.7.0`):** Key IP rate limiters on `request.ip_network()` (IPv6 `/64` bucketing) while preserving exact `request.ip()` in security audit logs; use `laravel::lang::choice!` / `lang::get!` for CP auth/validation text (`stoke lang:publish <locale>`); wrap standalone non-unique SQL inserts (`editorial_reviews`, `revisions`) in `db::transaction(...)` so automatic lost-connection retries cannot duplicate rows; attach `.on_error(...)` on AI SSE streams for deterministic cleanup; use `isolated_for = ...` on `#[laravel::console::command(isolated, ...)]`.

## Reverb Real-Time Channels & Events

| Channel | Type | Purpose / Event |
| :--- | :--- | :--- |
| `cp.ai.inbox` | Private | Broadcasts `McpActionLogged` (`mcp.action.logged`, `immediately`) on MCP tool/resource calls and `EditorialReviewUpdated` (`editorial.review.updated`, `immediately`) on editorial/AI review changes, powering `.live()` AI/MCP Inbox props. |
| `cp.ai.task.{task_id}` | Private | Streams durable `AiEditorialTaskWorkflow` events (tool calls, approval requests, step finishes, final output) to the owning CP user or AI/super administrators (`GET/POST /cp/api/ai/tasks/{task_id}*`). |
| `cp.collection.{handle}` | Private | Broadcasts `EntrySaved` (`entry.saved`) whenever an entry is created, updated, or deleted, powering `live_on_private::<EntrySaved>` real-time collection tables on `Entries/Index`. |
| `cp.git` | Private | Broadcasts `GitSyncUpdated` (`git.sync.updated`, `immediately`) whenever a Git commit, push, Pull Request, or conflict state changes, powering `.live()` sync activity on `/cp/git`. |
| `cp.forms` / `cp.forms.{handle}` | Private | Broadcasts `FormSubmitted` (`form.submitted`, `immediately`) when a public submission arrives, powering `.live()` Submissions Inbox refreshes on `/cp/forms/{handle}/submissions` (strictly gated on `submissions.view` / `submissions.manage` / `submissions.export` / `submissions.delete`). |
| `cp.preview.{token}` | Private | Pushes instant split-screen Live Preview HTML/reload notifications from editor drafts without writing to disk. |
| `cp.entry.{collection}.{id}` | Presence | Tracks active editors and soft-lock indicators on open entries. |

Authorize private and presence channels in `src/routes/channels.rs` checking authenticated CP user permissions before returning `true`. All Reverb upgrades (`/app/{key}`) and `/apps/*` API endpoints are additionally guarded by `ReverbHardeningMiddleware` (`.with_reverb(...)`), enforcing strict RFC 6454 `Origin` checks and IPv6 `/64`-bucketed `Throttle::by`.

## Precognition & CSRF Recovery

- Mutating CP forms (`/cp/setup`, `/cp/settings`, `/cp/settings/ai`, `/cp/settings/git`, `/cp/settings/tokens`, `/cp/assets/folders`, `/cp/blueprints`, `/cp/api/taxonomies/{handle}/terms`, `/cp/collections/{handle}` store/update) support Laravel Precognition (`.precognitive()`), executing validation inside `FromRequest` extractors with zero disk/DB/broadcast side effects.
- Frontend fetch helpers (`resources/js/lib/csrf.ts` `cpFetch`, `resources/js/lib/precognition.ts`) handle `403` + `X-CSRF-Error: token-mismatch` via single-flight `GET {cpPrefix}/csrf` refresh and graceful retry without clearing unsaved editor state.

## Durable Editorial & Bulk AI Workflows

- Persist editorial approval state (`in_review`, `approved`, `rejected`, `notes`, `author_id`) in the SQL `editorial_reviews` table (never in flat-file frontmatter).
- Use `src/compat/workflow.rs` (`chrono_to_jiff`) whenever passing scheduled `published_at` timestamps into `#[workflow]` `run.sleep_until(...)` or `#[model]` columns.
- Keep workflow steps idempotent: approval endpoints update `editorial_reviews` in SQL and resume or advance workflow runs through `WorkflowController`; failed runs can be retried via `POST /cp/workflows/{run_id}/retry` (`WorkflowController::retry`), and active AI workflows support cooperative cancellation via `POST /cp/ai/workflows/{run_id}/cancel`.
- **Durable bulk AI batches (`queue = "ai"`):** `AiBulkAltTextWorkflow` (`stoke.ai_bulk_alt_text`, up to 50 raster assets) and `AiBulkSeoMetaWorkflow` (`stoke.ai_bulk_seo`, up to 50 entries) run per-item memoized steps with daily budget checks and stage proposals into `ai_proposals` without mutating live files. Collection bulk `AI ▾` actions in `Entries/Index` hit `POST /cp/api/ai/entries/{collection}/seo/bulk` and `POST /cp/api/ai/entries/{collection}/translate/bulk` (up to 25 selected entries / 50 queued `AiTranslateEntryWorkflow` runs).
- **Live progress & zero-key MCP UX:** `/cp/ai-inbox` renders an **`Active workflows`** progress strip tracking `stoke.ai_editorial_task`, `stoke.ai_translate`, `stoke.ai_bulk_alt_text`, and `stoke.ai_bulk_seo` with per-item counters refreshed via Reverb `McpActionLogged`. When built-in AI keys are unconfigured (or alongside built-in AI), `resources/js/lib/mcpPrompts.ts` supplies site-prefixed `"Copy MCP prompt"` triggers across Assets (`GenerateAltTextDialog`), `LocalizationPanel`, and Entry Editor SEO tab, while `/cp/settings/tokens` emits slugified multi-project remote keys (`stoke-<brand-slug>`) in HTTP client snippets.

## Custom CP Fieldtype & Form Binding Pattern

1. Every Blueprint compiles to **JSON Schema Draft 2020-12** on the server (`stoke-core::schema::json_schema`).
2. Control Panel entry forms bind `react-hook-form` + `ajv` directly to that compiled schema and render fields via a typed `FieldRegistry` keyed by the 20 `FieldType` names (see `.agents/skills/stoke-blueprints/SKILL.md`), with every fieldtype registered in `resources/js/lib/fieldTypeIcon.ts`.
3. Forms Engine CP workspace (`/cp/forms*`) provides Forms Index, 3-panel Visual Form Builder (`Builder.tsx`), Connect composer (`Connect.tsx` + Email/Slack/Webhook slideouts with `.env`-only secret keys), Settings & Automagic URL tab (`Settings.tsx`), and `.live()` Submissions Inbox (`Submissions.tsx` + Spam quarantine rescue + 560px detail slideout + CSV/JSON export).
4. Structured `aesop` fields render inline `AesopNode::Set` blocks as TipTap React NodeViews while serializing losslessly back to `Vec<AesopNode>`.
5. Server-side Blueprint validation errors map through `src/compat/inertia.rs` (`normalize_field_path`) so nested block errors (`data.blocks.1.cta_url`) highlight the exact field in `react-hook-form`.

## Split-Screen Live Preview & Visual Click-to-Edit Overlays

- **Parent-hosted overlay layer (`PreviewClickToEditOverlay.tsx` + `LivePreviewPane.tsx`):** Attaches same-origin `pointermove`, `click`, `scroll`, `resize`, `MutationObserver`, and `ResizeObserver` listeners to the preview iframe and renders hover/selected outlines, floating white/Ink pills, and block quick actions (`↑`, `↓`, `EyeOff`) strictly in the parent Control Panel DOM. Never inject `<script>` or `<style>` nodes into the preview iframe (keeping `Idiomorph` morphs flicker-free and `PREVIEW_CSP_HEADER` strict).
- **Bidirectional Editor ↔ Preview sync (`PreviewLinkContext.tsx`, `previewClickToEdit.ts`, `Entries/Edit.tsx`):** Clicking `[data-stoke-field]` or `[data-stoke-block]` switches tabs, auto-expands collapsed Replicator (`ReplicatorBuilder.tsx`) or Aesop (`AesopSetNodeView.tsx`) cards tagged with `data-block-id`, applies a 3px coral left edge accent (`stoke-linked-block` / `stoke-linked-field`), and opens a floating 336px right-edge `Details` sheet (no dimmed backdrop, no blur, `Esc` dismiss) for inspector/sidebar fields. Focusing fields or block cards in the editor mirrors the active target in the preview and scrolls it into view only when off-screen.
- **Uninstrumented templates:** When `Click to edit` is ON and zero markers exist in the loaded preview document, `LivePreviewPane` displays a dismissible two-line neutral grey notice strip with a one-click `Copy helper` button (`{{ stoke_field('title') }}`).

## Verification Commands

Always run both Rust and frontend checks when changing CP backend handlers or `resources/`:

```bash
npm run typecheck && npm run build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Anti-Patterns

- Never mount Inertia middleware globally or inside `routing.routes(...)` (leaks JS/CSRF onto public routes or `/mcp`).
- Never name an Inertia prop `head`.
- Never use raw `chrono::DateTime` directly on `#[model]` structs or `Run::sleep_until` without `src/compat/workflow.rs`.
- Never call `laravel::storage::disk(...)` inside `crates/stoke-*` or exceed the 8 MiB `Disk::get()` ceiling without `StokeDisk`.
- Never hardcode hex colors in `resources/js/` components; use Layer 2/3 semantic tokens.
