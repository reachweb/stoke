# Stoke CMS — `laravel-rust` Compatibility Layer & Adapter Contracts

> **Verified Framework Baseline:** `laravel-rust` `v0.4.0` (`inertia-laravel-rust` `v0.1.2`, `laravel-vite-rust` `v0.1.1`)  
> **Rust Toolchain:** Edition `2024`, MSRV `1.99`  
> **Primary References:** [R0.1_laravel_rust_api_audit.md](research/R0.1_laravel_rust_api_audit.md), [R7.1_laravel_rust_0_4_upgrade_and_modernization_spec.md](research/R7.1_laravel_rust_0_4_upgrade_and_modernization_spec.md)  
> **Compile-Verified Smoke Suite:** [framework_smoke.rs](../tests/integration/framework_smoke.rs)

---

## 1. Verified `laravel-rust` v0.4.0 Baseline

Stoke depends on `laravel-rust = "0.4.0"` with the following Cargo features enabled in the workspace `Cargo.toml`:

- `inertia` — Inertia.js v3 integration (`laravel::inertia`)
- `minijinja` — Built-in MiniJinja view engine (`laravel::view`, used exclusively for `resources/views/app.html` and transactional mail; CMS public templates use a separate CMS-owned `Arc<RwLock<minijinja::Environment<'static>>>` in `crates/stoke-templates`)
- `database-sqlite` / `database-postgres` — Native `rusqlite` (`0.43`) and `tokio-postgres` (`0.7`) drivers (`laravel::db`, `laravel::model`, SQL workflow store `laravel::workflow::tables!()`, SQLite `BEGIN IMMEDIATE` writable transactions; `stoke-core`'s SQLite FTS5 search index uses the same bundled `rusqlite 0.43` directly with zero `sqlx` dependency in the workspace)
- `reverb` — Local development WebSocket server (`reverb:start`)
- `s3` — S3-compatible storage backend (`S3Disk`)

### Key Baseline Facts & Architectural Invariants

1. **No `workflows` Cargo feature:** `laravel::workflow` is built-in unconditionally (and includes native `wait_for`, `inbox_for`, `Token<T>`, `resume`, `cancel`, `find`, `waiting_for`, `runs`, and `retry`).
2. **Module-level migrations & native DB types:**
   - Declare migrations at module level with `laravel::db::migrations!(fn migrations = "database/migrations");` and pass `migrations()` to `.with_migrations(...)`.
   - Custom migrations accept `tx: &mut laravel::db::Transaction<'_>`, runtime connections use `laravel::db::Connection`, and typed SQLite configs use `laravel::config::database::SqliteOptions` (`opts.in_memory`, `opts.filename`).
   - `#[derive(laravel::Newtype)]` implements native DB encoding/decoding automatically (no manual `sqlx::*` impls).
3. **Routing pattern & fallback rules:**
   - Wildcard catch-all routes MUST use `{*path}` (leading `*` or `:param` fails at startup).
   - Path parameters MUST end their segment (`/rss/{collection}.xml` is a startup error; use `/rss/{collection_xml}` or handle inside `Router::fallback`).
   - `Router` has no `nest_service`; mount `rmcp` Streamable HTTP (`/mcp`) via `routing.routes(...)` + `route.on(&[Method::GET, Method::POST, Method::DELETE], "/mcp", ...)` and `tower::ServiceExt::oneshot`.
   - `Router::fallback` dispatches `GET` and `HEAD` only (returning `404 Not Found` for other methods) while keeping `public/` static file serving (`ServeDir`) ahead of `public::resolve`. Do **not** replace `.fallback(...)` with `route.any("/{*path}", ...)`.
   - Routes under `routing.api(...)` automatically return JSON `404` on unknown `/api/*` paths (`/api/{fallback}`) and JSON `405` on disallowed methods.
4. **Zero-JS Public vs. CP Inertia Isolation & CSRF (`403` / `TokenMismatch`):**
   - Register public site delivery routes and `Router::fallback` inside `routing.routes(...)` (zero session, zero CSRF, zero Inertia overhead).
   - Scope `inertia::middleware(HandleInertiaRequests)` strictly to the `/cp` `RouteGroup` inside `routing.web(...)`.
   - `PreventRequestForgery` rejects CSRF mismatches with HTTP `403 Forbidden` (`laravel::http::middleware::TokenMismatch`) and the `X-CSRF-Error: token-mismatch` response header. Stoke registers an `errors.render` handler for `TokenMismatch` that redirects expired `X-Inertia: true` CP visits back (`303 See Other`, ignoring cross-origin `Referer` and falling back inside `cp_prefix`) with a flashed `"error"` message, while preserving `403` + `X-CSRF-Error: token-mismatch` for JSON/AJAX and `/broadcasting/auth` requests.
5. **Auth Guard Signature & Remember-Me Cookies:**
   - `RequestGuard::user(&self, request: &mut Request)` takes `&mut Request`.
   - Remember-me cookies validate an `expires` timestamp (`v0.4.0`), invalidating pre-`0.4` remember-me cookies on next session expiry.
6. **Inertia Reserved Prop & Testing Quirk:**
   - Never name a shared or page prop `head` (or `head.*`) — `laravel::inertia` reserves `head` and fails renders with `PropError`.
   - `AssertablePage::component(...)` checks for `.tsx`/`.jsx` page files on disk; inspect `page.page().component` or use `AssertablePage::from_body(...)` when testing backend routes before frontend pages exist.
   - `Inertia::back()` and `Redirect::back()` ignore cross-origin `Referer` headers.
7. **Reverb Live Preview Latency:**
   - Broadcast events default to queued delivery. All interactive CP preview events MUST specify `immediately` (e.g. `#[event(broadcast(private = "cp.preview.{token}", immediately))]`) or use `broadcast::private(...).send_now(...)`.
8. **Time Crate Boundary (`chrono` vs `jiff`):**
   - `laravel-rust` uses `jiff 1.0` (`laravel::time::Timestamp`) for `#[model]` columns, `workflow::Run::sleep_until`, and `Application::travel`.
   - Pure CMS domain crates (`stoke-core`) use `chrono::DateTime<Utc>`. Conversions cross the boundary exclusively via `src/compat/workflow.rs`.
9. **Storage 8 MiB Limit & Context Requirement:**
   - `laravel::storage::Disk::get()` rejects files larger than 8 MiB with `TooLarge`.
   - `laravel::storage::disk(...)` panics outside a booted `laravel::context::Context` (breaking standalone `stoke mcp` and unit tests).
10. **TLS & ULID Alignment:**
    - `rustls` uses `features = ["aws_lc_rs", "prefer-post-quantum"]` matching `laravel-rust`'s `aws_lc_rs::default_provider()`.
    - Workspace `ulid` is aligned to `3` (`Ulid::generate()`, preserving uppercase Crockford Base32 `Display` for flat-file entry IDs).

---

## 2. Locked `src/compat/` Adapter Contracts

`laravel-rust` follows pre-1.0 SemVer (`0.4.x` patch releases are non-breaking; `0.5` may change public APIs). All Control Panel, Workflow, and Media code MUST depend on the contracts below rather than coupling directly to volatile `laravel-rust` `0.x` internals.

### 2.1 `src/compat/inertia.rs`

**Why it exists:** Isolates Inertia.js v3 rendering, dynamic Blueprint diagnostic error bags (normalizing bracketed array paths to dot notation), and Reverb live-prop channel binding (`inertia::on` / `inertia::on_channel`).

| Symbol | Contract |
| :--- | :--- |
| `FieldError` | `{ field_path: String, message: String }` — normalized CMS diagnostic convertible from `stoke-core` validation diagnostics (`FieldError::new`). |
| `normalize_field_path(&str) -> String` | Converts bracketed paths (`data.blocks[1].cta_url`, `blocks[0][2].label`, `[0].title`) into canonical dot notation (`data.blocks.1.cta_url`, `blocks.0.2.label`, `0.title`). |
| `to_inertia_errors(&[FieldError]) -> ValidationErrors` | Builds an Inertia `ValidationErrors` bag with normalized dot-notation keys, preserving multiple errors per field. |
| `to_invalid_input(&[FieldError], Option<&str>) -> InvalidInput` | Builds a `laravel::validation::InvalidInput` (optionally scoped via `.for_form(name)`). Returning `Err(to_invalid_input(...).into())` auto-flashes Inertia errors on `web` routes and returns `422` JSON on API/JSON requests. |
| `render_cp(&'static str, impl IntoProps) -> Page` | Renders a Control Panel Inertia component. Callers must never pass a `head` prop. |
| `back_with_field_errors(&Inertia, &[FieldError]) -> HttpResponse` | Redirects back with normalized Blueprint validation diagnostics flashed to Inertia's error bag. |
| `live_on_private<E: Broadcast>(Prop, &str) -> laravel::Result<Prop>` | Wraps `Channel::private(name)?` + `prop.live(inertia::on_channel::<E>(channel))` for private Reverb live props. |
| `live_on_private_pair<E1, E2>(Prop, &str, Option<u64>) -> laravel::Result<Prop>` | Attaches two private Reverb live-reload listeners with optional throttle window. |
| `live_on_event<E: Broadcast>(Prop, &E) -> laravel::Result<Prop>` | Wraps `prop.live(inertia::on(event)?)` to subscribe to all channels and broadcast name of a concrete event instance. |

### 2.2 `src/compat/workflow.rs`

**Why it exists:** Decouples Stoke editorial approvals and scheduled jobs from `#[non_exhaustive] laravel::workflow::Status`, bridges `chrono::DateTime<Utc>` <-> `laravel::time::Timestamp` (`jiff`), standardizes typed review tokens, and wraps workflow control functions (`find`, `waiting_for`, `resume`, `cancel`).

| Symbol | Contract |
| :--- | :--- |
| `WorkflowRunStatus` | Stoke-owned `#[derive(laravel::Enum)]` / `#[serde(rename_all = "snake_case")]` enum (`Pending`, `Running`, `Waiting`, `Completed`, `Failed`, `Cancelled`, `Unknown`) with `VARIANTS`, `is_terminal()`, `to_laravel_status()`, `as_str()`, and `From<laravel::workflow::Status>` mapped via `status.as_str()`. |
| `WorkflowRunFilter` | Stoke-owned builder filter (`workflow`, `status`, `attributes`, `limit`) passed to `WorkflowController::list_runs`. |
| `WorkflowRunSummary` | Stoke-owned serializable summary DTO (`id`, `workflow`, `status`, `attributes`, `wake_at`, `created_at`, `finished_at` in `chrono::DateTime<Utc>`) converted from `laravel::workflow::RunSummary`. |
| `chrono_to_jiff(DateTime<Utc>) -> laravel::Result<Timestamp>` | Lossless `i128` epoch-nanosecond conversion from `chrono::DateTime<Utc>` to `laravel::time::Timestamp` (handles pre-1970 timestamps and full subsecond precision). |
| `jiff_to_chrono(Timestamp) -> laravel::Result<DateTime<Utc>>` | Lossless Euclidean-division conversion from `laravel::time::Timestamp` back to `chrono::DateTime<Utc>`. |
| `review_token<T: Serialize + DeserializeOwned>(i64) -> Token<T>` | Constructs canonical typed approval resume tokens (`stoke.editorial_review.{review_id}`). |
| `WorkflowController::find(RunId)` | Returns `laravel::Result<Option<RunInfo>>` via `workflow::find`. |
| `WorkflowController::status(RunId)` | Returns `laravel::Result<Option<WorkflowRunStatus>>` via `workflow::find`. |
| `WorkflowController::list_runs(WorkflowRunFilter)` | Lists durable workflow run summaries newest-first via `workflow::runs()`. |
| `WorkflowController::retry(RunId)` / `retry_by_id_str(&str)` | Requeues a failed, unpurged workflow run via `workflow::retry(run_id)` while preserving completed steps. |
| `WorkflowController::waiting_for(impl AsRef<str>)` | Returns `laravel::Result<Option<RunInfo>>` for the run currently suspended on `token`. |
| `WorkflowController::resume_typed<T>(Token<T>, T)` | Delivers typed signal payload via `workflow::resume`; returns `Ok(true)` if delivered/queued, `Ok(false)` on `Resumed::NotFound`. |
| `WorkflowController::cancel(RunId, impl Into<String>)` | Cancels an active run with an audit reason via `workflow::cancel(run_id).reason(reason)`. |

### 2.3 `src/compat/storage.rs`

**Why it exists:** Solves two `laravel::storage` constraints simultaneously: (1) bypasses the 8 MiB `Disk::get()` limit using `get_with_limit(path, max_bytes)` and maps `NotFound` -> `Ok(None)`; (2) provides a context-free `LocalFsDisk` implementation of the same object-safe trait so `stoke-media`, `stoke mcp` (`stdio`), and unit tests never panic from missing `laravel::context::Context`.

| Symbol | Contract |
| :--- | :--- |
| `BoxFuture<'a, T>` | `Pin<Box<dyn Future<Output = T> + Send + 'a>>` for object-safe async trait dispatch (`Arc<dyn StokeDisk>`). |
| `StoredObjectMeta` | `{ size: u64, content_type: Option<String> }` — backend-independent object metadata. |
| `StokeDisk` (`Send + Sync`) | Object-safe async trait: `put`, `get_bytes(path, max_bytes)`, `exists`, `delete`, `list_files(dir, recursive)`, `list_directories(dir, recursive)`, `create_directory(path)`, `local_path(path)`, `metadata`, `public_url`. |
| `LaravelStorageDisk` | Wraps `laravel::storage::disk(name)` inside booted application contexts (wired into `AppState` via `StokeDiskMediaAdapter` whenever `config.storage` selects an `s3` disk). Uses `get_with_limit` (no 8 MiB cap), maps `NotFound` to `Ok(None)`, collects `EntryStream` via `TryStreamExt::try_collect`, and uses `Disk::path` strictly as an optional local fast path when `Some(path)`. |
| `LocalFsDisk` | Standalone local filesystem disk rooted at a `PathBuf` (configurable `with_url_prefix`, default `"/storage"`). Requires **no** `laravel::context::Context`. Performs atomic temp-file writes, enforces `max_bytes`, guesses common MIME types, and strictly rejects absolute paths, `..` traversal, backslashes, control characters, reserved temp prefixes, and symlink escapes. |
| `StokeDiskMediaAdapter` / `into_media_disk` | Bridges any `Arc<dyn StokeDisk>` (including `LaravelStorageDisk` / S3 and `LocalFsDisk`) into `Arc<dyn stoke_media::MediaDisk>` while preserving typed `MediaError::InvalidPath` and `MediaError::FileTooLarge` semantics. |

---

## 3. Compile-Verified Smoke Test Coverage

All audited `laravel-rust v0.4.0` APIs and `src/compat/` adapters are continuously verified by [tests/integration/framework_smoke.rs](../tests/integration/framework_smoke.rs):

1. **Routing & Stateless Endpoints:** `Router::fallback`, `{*path}` wildcard catch-all, `RouteGroup::prefix` + `.middleware(...)`, and stateless `routing.routes(...)` (`POST`/`DELETE` `/mcp` with zero CSRF/session overhead).
2. **Inertia v3 & `compat::inertia`:** `render_cp`, `props!`, `inertia::defer` + partial reload resolution, `.live(inertia::on_channel::<...>(...))`, `live_on_private`, `live_on_event`, `normalize_field_path`, `to_inertia_errors`, `to_invalid_input`, and `back_with_field_errors` redirect flashing.
3. **Validation:** `#[laravel::input]` + `#[validate(anyone)]` + `#[transform(...)]`, exercised via both `Valid<T>` and `request.validate::<T>()` (valid & `422` failure paths).
4. **Authentication:** Session `Authenticated<User>` (guest `401` rejection + `acting_as(&user)`) and stateless `RequestGuard` (`RequestGuard::user(&mut Request)` + `Authenticate::via::<...>()`, missing/invalid vs. valid bearer token).
5. **Console Commands:** `#[laravel::console::command]` + `clap::Parser`, verified via `app.command(...)` for exit code `0` and strict `stdout` (`console.line`) vs `stderr` (`console.info`) separation.
6. **Storage & `compat::storage`:** `storage::fake("public")?` + `Arc<dyn StokeDisk>` (`LaravelStorageDisk`) including >8 MiB read bypassing `TooLarge`, `NotFound` -> `Ok(None)`, recursive listing, metadata, URLs, delete; plus context-free `LocalFsDisk` CRUD, size-limit enforcement, and traversal rejection.
7. **Broadcasting:** `#[derive(Event)]` + `#[event(broadcast(private = "...", name = "...", immediately))]` verified via `broadcast::fake()`.
8. **Durable Workflows & `compat::workflow`:** `WorkflowRunStatus` mapping, `chrono_to_jiff` / `jiff_to_chrono` positive & pre-1970 round-trips, `workflow::fake()`, full `step` -> `sleep` -> `wait_for(review_token(...))` -> `WorkflowController::status/waiting_for/resume_typed` completion, and external `WorkflowController::cancel`.

---

## 4. Upgrade Checklist: `laravel-rust` `0.4.x -> 0.5`

When upgrading `laravel-rust` across a pre-1.0 minor bump (`0.4.x -> 0.5`):

1. **Review Upstream Changelog & MSRV:**
   - Read `laravel-rust`'s `docs/upgrade.md` and `CHANGELOG.md`, and verify `rust-version` / `edition` compatibility in root `Cargo.toml`.
   - Re-check transitive workspace dependency alignment (`axum`, `rusqlite`, `libsqlite3-sys`, `rustls`, `minijinja`, `tokio`, `serde_json`, `ulid`).
2. **Audit `src/compat/inertia.rs`:**
   - Check `laravel::inertia::{on, on_channel, Prop::live, ValidationErrors, Page, Inertia}` signatures.
   - Verify whether `inertia-laravel-rust` changed `AssertablePage` disk checks or `errors` / `liveProps` JSON payload shapes, and check `@inertiajs/react` minimum version requirement.
   - Confirm whether `head` remains a reserved prop name.
3. **Audit `src/compat/workflow.rs`:**
   - Check `laravel::workflow::{Status, Resumed, Token, Run, RunInfo, find, waiting_for, resume, cancel, runs, retry}` for new `Status` variants or signature changes.
   - Update `From<Status> for WorkflowRunStatus` if new status names are introduced.
   - Verify `laravel::workflow::tables!()` migration schema diff (add an idempotent forward-only migration if new columns/indexes/tables are required).
   - Confirm `laravel::time::Timestamp` (`jiff`) epoch-nanosecond conversion methods (`as_nanosecond` / `from_nanosecond`).
4. **Audit `src/compat/storage.rs`:**
   - Check `laravel::storage::{disk, Disk, NotFound, TooLarge, Metadata}` and `laravel::config::filesystems::*`.
   - Confirm whether `Disk::get()` still enforces an 8 MiB limit and whether `get_with_limit` / `read_stream` signatures changed.
   - Confirm whether `storage::disk(...)` still requires a booted `laravel::context::Context` (keep `LocalFsDisk` regardless for standalone `stoke mcp` and unit tests).
5. **Audit Framework Surfaces Outside `src/compat/`:**
   - **Routing:** Verify `Router::fallback` (`GET`/`HEAD`-only + `ServeDir`), `{*path}` syntax, `routing.routes(...)`, `/api/{fallback}`, and `PreventRequestForgery` (`TokenMismatch` `403` + `X-CSRF-Error: token-mismatch`).
   - **Database & Models:** Verify `laravel::db::migrations!(fn ... = ...)`, `Transaction::driver()`, `Connection`, `SqliteOptions`, `#[derive(laravel::Newtype)]`, `#[model]` auto-derives, and `refresh_database()` in-memory SQLite behavior.
   - **Auth & Validation:** Verify `Authenticatable`, `UserProvider`, `RequestGuard::user(&mut Request)`, `Authenticate::via`, `#[laravel::input]`, `Valid<T>`, and `InvalidInput`.
   - **Console & Broadcast:** Verify `#[laravel::console::command]` stream separation (`stdout` vs `stderr`) and `#[event(broadcast(..., immediately))]`.
6. **Run the Full Verification Gate:**
   ```bash
   cargo test --test framework_smoke --test migrations_test --test security_suite --test channels_auth --test public_delivery --test skills_consistency
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo run -- route:list
   ```
   Update this document's verified baseline version and any changed adapter contracts before merging.
