# Stoke CMS — `laravel-rust` Compatibility Layer & Adapter Contracts

> **Verified Framework Baseline:** `laravel-rust` `v0.1.5` (`inertia-laravel-rust` `v0.1.1`, `laravel-vite-rust` `v0.1.1`)  
> **Rust Toolchain:** Edition `2024`, MSRV `1.99`  
> **Primary Reference:** [R0.1_laravel_rust_api_audit.md](research/R0.1_laravel_rust_api_audit.md)  
> **Compile-Verified Smoke Suite:** [framework_smoke.rs](../tests/integration/framework_smoke.rs)

---

## 1. Verified `laravel-rust` v0.1.5 Baseline

Stoke depends on `laravel-rust = "0.1.5"` with the following Cargo features enabled in the workspace `Cargo.toml`:

- `inertia` — Inertia.js v3 integration (`laravel::inertia`)
- `minijinja` — Built-in MiniJinja view engine (`laravel::view`, used exclusively for `resources/views/app.html` and transactional mail; CMS public templates use a separate CMS-owned `Arc<RwLock<minijinja::Environment<'static>>>` in `crates/stoke-templates`)
- `database-sqlite` / `database-postgres` — SQLx v0.9 drivers (`laravel::db`, `laravel::model`, SQL workflow store `laravel::workflow::tables!()`)
- `reverb` — Local development WebSocket server (`reverb:start`)
- `s3` — S3-compatible storage backend (`S3Disk`)

### Key Baseline Facts & Architectural Invariants

1. **No `workflows` Cargo feature:** `laravel::workflow` is built-in unconditionally (and includes native `wait_for`, `inbox_for`, `Token<T>`, `resume`, `cancel`, `find`, and `waiting_for`).
2. **Routing pattern rules:**
   - Wildcard catch-all routes MUST use `{*path}` (leading `*` or `:param` fails at startup).
   - Path parameters MUST end their segment (`/rss/{collection}.xml` is a startup error; use `/rss/{collection_xml}` or handle inside `Router::fallback`).
   - `Router` has no `nest_service`; mount `rmcp` Streamable HTTP (`/mcp`) via `routing.routes(...)` + `route.on(&[Method::GET, Method::POST, Method::DELETE], "/mcp", ...)` and `tower::ServiceExt::oneshot`.
3. **Zero-JS Public vs. CP Inertia Isolation:**
   - Register public site delivery routes and `Router::fallback` inside `routing.routes(...)` (zero session, zero CSRF, zero Inertia overhead).
   - Scope `inertia::middleware(HandleInertiaRequests)` strictly to the `/cp` `RouteGroup` inside `routing.web(...)`.
4. **Inertia Reserved Prop & Testing Quirk:**
   - Never name a shared or page prop `head` (or `head.*`) — `laravel::inertia` reserves `head` and fails renders with `PropError`.
   - `AssertablePage::component(...)` checks for `.tsx`/`.jsx` page files on disk; inspect `page.page().component` or use `AssertablePage::from_body(...)` when testing backend routes before frontend pages exist.
5. **Reverb Live Preview Latency:**
   - Broadcast events default to queued delivery. All interactive CP preview events MUST specify `immediately` (e.g. `#[event(broadcast(private = "cp.preview.{token}", immediately))]`) or use `broadcast::private(...).send_now(...)`.
6. **Time Crate Boundary (`chrono` vs `jiff`):**
   - `laravel-rust` uses `jiff 1.0` (`laravel::time::Timestamp`) for `#[model]` columns, `workflow::Run::sleep_until`, and `Application::travel`.
   - Pure CMS domain crates (`stoke-core`) use `chrono::DateTime<Utc>`. Conversions cross the boundary exclusively via `src/compat/workflow.rs`.
7. **Storage 8 MiB Limit & Context Requirement:**
   - `laravel::storage::Disk::get()` rejects files larger than 8 MiB with `TooLarge`.
   - `laravel::storage::disk(...)` panics outside a booted `laravel::context::Context` (breaking standalone `stoke mcp` and unit tests).

---

## 2. Locked `src/compat/` Adapter Contracts

`laravel-rust` follows pre-1.0 SemVer (`0.1.x` patch releases are non-breaking; `0.2` may change public APIs). All Control Panel, Workflow, and Media code MUST depend on the contracts below rather than coupling directly to volatile `laravel-rust` 0.1.x internals.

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
| `live_on_event<E: Broadcast>(Prop, &E) -> laravel::Result<Prop>` | Wraps `prop.live(inertia::on(event)?)` to subscribe to all channels and broadcast name of a concrete event instance. |

### 2.2 `src/compat/workflow.rs`

**Why it exists:** Decouples Stoke editorial approvals and scheduled jobs from `#[non_exhaustive] laravel::workflow::Status`, bridges `chrono::DateTime<Utc>` <-> `laravel::time::Timestamp` (`jiff`), standardizes typed review tokens, and wraps workflow control functions (`find`, `waiting_for`, `resume`, `cancel`).

| Symbol | Contract |
| :--- | :--- |
| `WorkflowRunStatus` | Stoke-owned `#[serde(rename_all = "snake_case")]` enum (`Pending`, `Running`, `Waiting`, `Completed`, `Failed`, `Cancelled`, `Unknown`) with `is_terminal()` and `From<laravel::workflow::Status>` mapped via `status.as_str()`. |
| `chrono_to_jiff(DateTime<Utc>) -> laravel::Result<Timestamp>` | Lossless `i128` epoch-nanosecond conversion from `chrono::DateTime<Utc>` to `laravel::time::Timestamp` (handles pre-1970 timestamps and full subsecond precision). |
| `jiff_to_chrono(Timestamp) -> laravel::Result<DateTime<Utc>>` | Lossless Euclidean-division conversion from `laravel::time::Timestamp` back to `chrono::DateTime<Utc>`. |
| `review_token<T: Serialize + DeserializeOwned>(i64) -> Token<T>` | Constructs canonical typed approval resume tokens (`stoke.editorial_review.{review_id}`). |
| `WorkflowController::status(RunId)` | Returns `laravel::Result<Option<WorkflowRunStatus>>` via `workflow::find`. |
| `WorkflowController::waiting_for(impl AsRef<str>)` | Returns `laravel::Result<Option<RunInfo>>` for the run currently suspended on `token`. |
| `WorkflowController::resume_typed<T>(Token<T>, T)` | Delivers typed signal payload via `workflow::resume`; returns `Ok(true)` if delivered/queued, `Ok(false)` on `Resumed::NotFound`. |
| `WorkflowController::cancel(RunId, impl Into<String>)` | Cancels an active run with an audit reason via `workflow::cancel(run_id).reason(reason)`. |

### 2.3 `src/compat/storage.rs`

**Why it exists:** Solves two `laravel::storage` constraints simultaneously: (1) bypasses the 8 MiB `Disk::get()` limit using `get_with_limit(path, max_bytes)` and maps `NotFound` -> `Ok(None)`; (2) provides a context-free `LocalFsDisk` implementation of the same object-safe trait so `stoke-media`, `stoke mcp` (`stdio`), and unit tests never panic from missing `laravel::context::Context`.

| Symbol | Contract |
| :--- | :--- |
| `BoxFuture<'a, T>` | `Pin<Box<dyn Future<Output = T> + Send + 'a>>` for object-safe async trait dispatch (`Arc<dyn StokeDisk>`). |
| `StoredObjectMeta` | `{ size: u64, content_type: Option<String> }` — backend-independent object metadata. |
| `StokeDisk` (`Send + Sync`) | Object-safe async trait: `put`, `get_bytes(path, max_bytes)`, `exists`, `delete`, `list_files(dir, recursive)`, `metadata`, `public_url`. |
| `LaravelStorageDisk` | Wraps `laravel::storage::disk(name)` inside booted application contexts. Uses `get_with_limit` (no 8 MiB cap), maps `NotFound` to `Ok(None)`, collects `EntryStream` via `TryStreamExt::try_collect`. |
| `LocalFsDisk` | Standalone local filesystem disk rooted at a `PathBuf` (configurable `with_url_prefix`, default `"/storage"`). Requires **no** `laravel::context::Context`. Performs atomic temp-file writes, enforces `max_bytes`, guesses common MIME types, and strictly rejects absolute paths, `..` traversal, backslashes, control characters, reserved temp prefixes, and symlink escapes. |

---

## 3. Compile-Verified Smoke Test Coverage

All audited `laravel-rust v0.1.5` APIs and `src/compat/` adapters are continuously verified by [tests/integration/framework_smoke.rs](../tests/integration/framework_smoke.rs):

1. **Routing & Stateless Endpoints:** `Router::fallback`, `{*path}` wildcard catch-all, `RouteGroup::prefix` + `.middleware(...)`, and stateless `routing.routes(...)` (`POST`/`DELETE` `/mcp` with zero CSRF/session overhead).
2. **Inertia v3 & `compat::inertia`:** `render_cp`, `props!`, `inertia::defer` + partial reload resolution, `.live(inertia::on_channel::<...>(...))`, `live_on_private`, `live_on_event`, `normalize_field_path`, `to_inertia_errors`, `to_invalid_input`, and `back_with_field_errors` redirect flashing.
3. **Validation:** `#[laravel::input]` + `#[validate(anyone)]` + `#[transform(...)]`, exercised via both `Valid<T>` and `request.validate::<T>()` (valid & `422` failure paths).
4. **Authentication:** Session `Authenticated<User>` (guest `401` rejection + `acting_as(&user)`) and stateless `RequestGuard` (`Authenticate::via::<...>()`, missing/invalid vs. valid bearer token).
5. **Console Commands:** `#[laravel::console::command]` + `clap::Parser`, verified via `app.command(...)` for exit code `0` and strict `stdout` (`console.line`) vs `stderr` (`console.info`) separation.
6. **Storage & `compat::storage`:** `storage::fake("public")?` + `Arc<dyn StokeDisk>` (`LaravelStorageDisk`) including >8 MiB read bypassing `TooLarge`, `NotFound` -> `Ok(None)`, recursive listing, metadata, URLs, delete; plus context-free `LocalFsDisk` CRUD, size-limit enforcement, and traversal rejection.
7. **Broadcasting:** `#[derive(Event)]` + `#[event(broadcast(private = "...", name = "...", immediately))]` verified via `broadcast::fake()`.
8. **Durable Workflows & `compat::workflow`:** `WorkflowRunStatus` mapping, `chrono_to_jiff` / `jiff_to_chrono` positive & pre-1970 round-trips, `workflow::fake()`, full `step` -> `sleep` -> `wait_for(review_token(...))` -> `WorkflowController::status/waiting_for/resume_typed` completion, and external `WorkflowController::cancel`.

---

## 4. Upgrade Checklist: `laravel-rust` `0.1.x -> 0.2`

When upgrading `laravel-rust` across a pre-1.0 minor bump (`0.1.x -> 0.2`):

1. **Review Upstream Changelog & MSRV:**
   - Read `laravel-rust`'s `UPGRADE.md` and verify `rust-version` / `edition` compatibility in root `Cargo.toml`.
   - Re-check transitive workspace dependency alignment (`axum`, `sqlx`, `minijinja`, `tokio`, `serde_json`, `ulid`).
2. **Audit `src/compat/inertia.rs`:**
   - Check `laravel::inertia::{on, on_channel, Prop::live, ValidationErrors, Page, Inertia}` signatures.
   - Verify whether `inertia-laravel-rust` changed `AssertablePage` disk checks or `errors` / `liveProps` JSON payload shapes, and check `@inertiajs/react` minimum version requirement.
   - Confirm whether `head` remains a reserved prop name.
3. **Audit `src/compat/workflow.rs`:**
   - Check `laravel::workflow::{Status, Resumed, Token, Run, RunInfo, find, waiting_for, resume, cancel}` for new `Status` variants or signature changes.
   - Update `From<Status> for WorkflowRunStatus` if new status names are introduced.
   - Verify `laravel::workflow::tables!()` migration schema diff (add a forward-only migration if new columns/tables are required).
   - Confirm `laravel::time::Timestamp` (`jiff`) epoch-nanosecond conversion methods (`as_nanosecond` / `from_nanosecond`).
4. **Audit `src/compat/storage.rs`:**
   - Check `laravel::storage::{disk, Disk, NotFound, TooLarge, Metadata}` and `laravel::config::filesystems::*`.
   - Confirm whether `Disk::get()` still enforces an 8 MiB limit and whether `get_with_limit` / `read_stream` signatures changed.
   - Confirm whether `storage::disk(...)` still requires a booted `laravel::context::Context` (keep `LocalFsDisk` regardless for standalone `stoke mcp` and unit tests).
5. **Audit Framework Surfaces Outside `src/compat/`:**
   - **Routing:** Verify `Router::fallback`, `{*path}` syntax, `routing.routes(...)`, and `PreventRequestForgery` configuration.
   - **Database & Models:** Verify `laravel::db::migrations!()`, `AnyTransaction::driver()`, `#[model]` auto-derives, and `refresh_database()` in-memory SQLite behavior.
   - **Auth & Validation:** Verify `Authenticatable`, `UserProvider`, `RequestGuard`, `Authenticate::via`, `#[laravel::input]`, `Valid<T>`, and `InvalidInput`.
   - **Console & Broadcast:** Verify `#[laravel::console::command]` stream separation (`stdout` vs `stderr`) and `#[event(broadcast(..., immediately))]`.
6. **Run the Full Verification Gate:**
   ```bash
   cargo test --test framework_smoke
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
   Update this document's verified baseline version and any changed adapter contracts before merging.
