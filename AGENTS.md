# Stoke CMS — Repository Agent & Contributor Guide

> This file governs agents and engineers **developing Stoke CMS itself**. It is distinct from the starter `AGENTS.md` template scaffolded by `stoke init` (`T3.7`) for end-user sites — do not overwrite this file when working on `T3.7`.

## 1. Source of Truth & Reading Order

Before starting a task, read only what applies to your scope:

1. **Roadmap & Task Specs:** `CMS_IMPLEMENTATION_PLAN.md` — authoritative task list, file targets, dependencies, and verification commands.
2. **Framework Contracts:** `docs/LARAVEL_RUST_COMPAT.md` — verified `laravel-rust v0.5.0` behaviors and mandatory `src/compat/` adapters.
3. **Phase Research Specs:** Read the relevant `docs/research/R*.md` file before implementing any dependent `T*` task (e.g., `docs/research/R3.1_rmcp_and_agent_skills_spec.md` for all Phase 3 tasks).

Never skip a prerequisite `R*` research spike, and never check off a task in `CMS_IMPLEMENTATION_PLAN.md` (or update the Progress Dashboard) until its verification command and workspace checks pass.

## 2. Workspace Layout

- **Toolchain:** Rust Edition `2024` (`rust-version = "1.99"`), `laravel-rust v0.5.0`, React 19 + TypeScript + Tailwind CSS v4 + Vite 8 + Inertia v3.
- `src/` — Host binary (`stoke`, lib `app`): `compat/`, `console/`, `http/{handlers,middleware}`, `models/`, `routes/`, `services/`, `state.rs`.
- `crates/stoke-core/` — Flat-file domain types, YAML Blueprints/Fieldsets/Blocks, validator, Draft 2020-12 JSON Schema compiler, `SafePath`, atomic writer, `ContentStore` (`ArcSwap<ContentGraph>`), filesystem watcher, `EntryQuery`, `Augmenter`, SQLite FTS5 `SearchIndex`.
- `crates/stoke-templates/` — Multi-site URI router, Data Cascade, CMS-owned MiniJinja engine (`LazyEntry`), filters/functions, `ProjectValidator`, `html5ever` `LinkChecker`.
- `crates/stoke-media/` — Pure-Rust `MediaDisk`, `.meta/*.yaml` sidecars, HMAC URL signer, allowlist SVG sanitizer, `fast_image_resize` pipeline.
- `crates/stoke-mcp/` — Pure-Rust `rmcp v3.15.0` dual-transport (`stdio` + Streamable HTTP) MCP server.
- `crates/stoke-git/` — Git integration (`gix` reads + safe non-interactive `git` commits, Phase 5).
- `resources/` — Control Panel React/TS/Tailwind frontend (`package.json` scripts).
- `tests/integration/` — End-to-end Axum / Laravel Rust integration suites declared in root `Cargo.toml`.

## 3. Non-Negotiable Architectural & Security Invariants

### Flat-File & Serialization Rules
- **Flat files for content, SQL for operations:** Entries, Blueprints, Fieldsets, Blocks, Navigations, Globals, Taxonomies, and asset `.meta/*.yaml` sidecars live in Git-friendly Markdown/YAML. Users, sessions, RBAC roles, `mcp_tokens`, `audit_logs`, `editorial_reviews`, `revisions`, workflows, and FTS5 live in SQLite/Postgres.
- **Safe YAML 1.2 only:** Use `serde-saphyr` exclusively (never `serde_yaml` or `serde_yaml_ng`). Enforce depth/alias/budget safety.
- **Deterministic atomic I/O:** Preserve `IndexMap` key order (system keys first, Blueprint field order) and write exclusively through `SafePath` + atomic temp-file/`fsync`/`rename`. Round-tripping unchanged content must produce a zero-byte Git diff.

### `laravel-rust v0.5.0` Boundaries
- **Use `src/compat/` adapters:** Route Inertia errors/live props through `src/compat/inertia.rs`, workflows and `chrono::DateTime<Utc>` <-> `jiff` (`laravel::time::Timestamp`) conversions through `src/compat/workflow.rs`, and storage through `src/compat/storage.rs` (`StokeDisk` / `LocalFsDisk`).
- **Keep domain crates context-free:** `crates/stoke-*` must never require a booted `laravel::context::Context` so `stoke mcp` (`stdio`) and crate unit tests run standalone without the web app. Bridge `laravel::lang` (via `TemplateTranslator` in `src/state.rs`) and `laravel::ai` strictly inside `src/`.
- **Transaction & queue invariants:** Wrap non-unique state-bearing SQL inserts (`editorial_reviews`, `revisions`, etc.) in `db::transaction(...)` so `v0.5.0`'s automatic lost-connection retry cannot duplicate rows. Handle `Option<JobId>` returns from `queue::dispatch` (`Ok(None)` means a `unique_for` lock absorbed the dispatch).
- **IPv6 `/64` rate limiting:** Key IP-based rate limiters on `request.ip_network()` (or `crate::http::net::ip_rate_limit_bucket` where a raw `IpAddr` is bucketed), while keeping exact `request.ip()` in security audit logs.
- **Routing rules:** Use `{*path}` for catch-all wildcards; path params must terminate their segment; `Router` has no `nest_service` (mount Streamable HTTP `/mcp` via `routing.routes(...)` + `route.on(&[Method::GET, Method::POST, Method::DELETE], "/mcp", ...)`); keep `.fallback(public::resolve)` (`GET`/`HEAD`-only in `v0.3+`, preserving `public/` `ServeDir`).
- **Zero-JS Public vs. CP isolation:** Keep public delivery, SEO, `/img/*`, public Content API, and `/mcp` inside stateless `routing.routes(...)` (zero session/CSRF/Inertia overhead). Scope Inertia middleware strictly to `/cp` inside `routing.web(...)`. Never name an Inertia prop `head`. CSRF mismatches return `403` + `X-CSRF-Error: token-mismatch` (with `303` redirect-back + flash for `X-Inertia: true` CP visits).

### Fail-Closed Security & MCP Rules
- **Stdio hygiene:** In `stoke mcp` (`stdio`), configure `tracing_subscriber` strictly to `std::io::stderr` — zero non-JSON-RPC bytes may hit `stdout`.
- **Fail-closed MCP auth & policy:**
  - HTTP `/mcp` must enforce `Origin`/`Host` allowlist validation (DNS-rebinding defense), constant-time SHA-256 Bearer PAT lookup against `mcp_tokens` (checking expiry & revocation), and per-token sliding-window rate limits.
  - Every tool and `stoke://` resource must enforce required `McpScope` (`mcp:read`, `mcp:schema`, `mcp:write`, `mcp:publish`) and declare all 4 `ToolAnnotations` booleans.
  - When `draft_only_policy` is enabled or `mcp:publish` is missing, downgrade `published` writes to draft/in-review, set `policy_downgraded_to_draft: true`, and record an editorial review via `EditorialReviewSink`.
  - Structured self-healing errors must emit machine-parseable `McpToolError` JSON (`code`, `message`, `details`, `schema_resource`).
- **Defense in depth:** Preserve `SafePath` symlink/traversal guards, allowlist SVG sanitization, HMAC media signing & pixel-count caps, SSRF IP blocking on webhooks, draft isolation in public delivery/links/cache, and backlink guards on destructive deletes.

### Control Panel Design-First Rule (Paraframe)
- **Paraframe source of truth:** All Control Panel UI follows board **`Stoke`** (`board_id: 01ma4hp9c1xcnp1pqp8j3hbcac`) and the frame refs pinned per task in `CMS_IMPLEMENTATION_PLAN.md`. Call `paraframe::get_instructions`, `get_design_guide`, and `get_frame_guide` before implementing a screen, build with Stoke's real `shadcn/ui` + 3-layer CSS token stack (never copy raw mockup HTML), and verify visual parity.
- **Pause on undesigned UI:** Whenever implementing a Control Panel screen, drawer, modal, or significant UI state that is **not yet on Paraframe**, **pause before coding that UI** and give the user a self-contained, copy-pasteable Paraframe prompt (referencing the board's Design Guide, viewport size, states, and Fieldnotes Journal content) so they can design it first.

### Fieldtype & Fieldset Icons
- **Every new fieldtype and every new built-in fieldset ships with an icon, in the same change.** Pick a Lucide icon that no other entry uses and that stays legible at 14px, and register it in `resources/js/lib/fieldTypeIcon.ts`: fieldtypes in `FIELD_TYPE_ICONS` (typecheck fails if one is missing), built-in fieldsets in `FIELDSET_ICONS` by handle (`Puzzle` is only the fallback). Site-defined fieldsets set `icon:` in their YAML from the names in `FIELDSET_ICONS_BY_NAME`; when you add a name there, add it to `docs/BLUEPRINT_REFERENCE.md` too.
- Render them through `<FieldTypeIcon>` / `<FieldsetIcon>` (`resources/js/components/fields/FieldTypeIcon.tsx`), never a second type-to-icon map. New field components pass `fieldType={field.type}` to `FieldWrapper`, or render `<FieldTypeIcon>` beside the label when they draw their own.

## 4. Verification & Delivery Workflow

Run the task's specific verification test(s) from `CMS_IMPLEMENTATION_PLAN.md`, plus the workspace quality gate before finishing a wave:

```bash
# Rust checks (always run before marking tasks complete)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Frontend checks (whenever resources/ or package.json changes)
npm run typecheck && npm run test:coverage && npm run build

# Control Panel end-to-end (real browser against a fresh `stoke serve` site;
# needs a binary built after `npm run build`, plus `npx playwright install chromium` once)
cargo build --bin stoke && npm run test:e2e
```

`npm run test:coverage` enforces the floors in `vitest.config.ts`; raise them when coverage improves, never lower them to land a change. `scripts/e2e-serve.sh` scaffolds the `editorial` preset into a throwaway `stoke-e2e-*` temp directory, so e2e specs share one site and run serially: keep each spec's edits on content the others don't assert on.

### Commit & Review Cadence
1. Work in small, dependency-aligned waves (2–3 tasks per wave).
2. Keep commits focused (`feat(<scope>): ... (T#.#)`, `docs(research): ... (R#.#)`), followed by a plan checkpoint commit (`docs(plan): mark Phase X Part Y (...) complete`).
3. Run a dedicated code & security review pass after each wave (checking auth fail-closed paths, scope guards, race conditions, and edge cases) and land findings as `fix(review): ...`.
