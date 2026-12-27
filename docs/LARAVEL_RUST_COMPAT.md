# `laravel-rust` Compatibility Layer & Adapter Contracts

> **Verified baseline:** `laravel-rust` `v0.7.0` (`inertia-laravel-rust` `v0.1.2`, `laravel-vite-rust` `v0.1.2`)  
> **Rust toolchain:** Edition `2024`, MSRV `1.99`  
> **References:** [R0.1_laravel_rust_api_audit.md](research/R0.1_laravel_rust_api_audit.md), [R7.1_laravel_rust_0_4_upgrade_and_modernization_spec.md](research/R7.1_laravel_rust_0_4_upgrade_and_modernization_spec.md), [R8.1_laravel_rust_0_5_upgrade_and_ai_sdk_spec.md](research/R8.1_laravel_rust_0_5_upgrade_and_ai_sdk_spec.md)  
> **Smoke suite:** [framework_smoke.rs](../tests/integration/framework_smoke.rs)

## 1. Verified `laravel-rust` v0.7.0 baseline

Stoke depends on `laravel-rust = "0.7.0"` with these Cargo features enabled in root `Cargo.toml`:

- `ai` — Built-in Laravel AI SDK (`laravel::ai`, zero-config-safe at boot when provider API keys are unset; keys are checked lazily per call)
- `inertia` — Inertia.js v3 integration (`laravel::inertia`)
- `minijinja` — Built-in MiniJinja view engine (`laravel::view`, used only for `resources/views/app.html` and mail; public templates use Stoke's own `Arc<RwLock<minijinja::Environment<'static>>>` in `crates/stoke-templates`)
- `database-sqlite` / `database-postgres` — Native `rusqlite` (`0.43`) and `tokio-postgres` (`0.7`) drivers (`laravel::db`, `laravel::model`, SQL workflow store `laravel::workflow::tables!()`, SQLite `BEGIN IMMEDIATE` writable transactions; `stoke-core`'s FTS5 index uses the same bundled `rusqlite 0.43`, with no `sqlx` in the workspace)
- `reverb` — Local WebSocket server (`reverb:start`)
- `s3` — S3-compatible storage backend (`S3Disk`)

### Baseline invariants

1. **No `workflows` Cargo feature:** `laravel::workflow` is built in unconditionally, with `wait_for`, `inbox_for`, `Token<T>`, `resume`, `cancel`, `find`, `waiting_for`, `runs`, and `retry`.
2. **Module-level migrations & native DB types:**
   - Declare migrations at module level with `laravel::db::migrations!(fn migrations = "database/migrations");` and pass `migrations()` to `.with_migrations(...)`.
   - Custom migrations take `tx: &mut laravel::db::Transaction<'_>`, runtime connections use `laravel::db::Connection`, and SQLite configs use `laravel::config::database::SqliteOptions` (`opts.in_memory`, `opts.filename`).
   - `#[derive(laravel::Newtype)]` handles DB encoding/decoding without manual `sqlx::*` impls.
3. **Routing and fallback rules:**
   - Wildcard catch-alls must use `{*path}` (leading `*` or `:param` fails at startup).
   - Path params must end their segment (`/rss/{collection}.xml` fails at startup; use `/rss/{collection_xml}` or handle in `Router::fallback`).
   - `Router` has no `nest_service`; mount `rmcp` Streamable HTTP (`/mcp`) via `routing.routes(...)`, `route.on(&[Method::GET, Method::POST, Method::DELETE], "/mcp", ...)`, and `tower::ServiceExt::oneshot`.
   - `Router::fallback` dispatches `GET` and `HEAD` only (other methods get `404 Not Found`) while keeping `public/` static file serving (`ServeDir`) ahead of `public::resolve`. Do not replace `.fallback(...)` with `route.any("/{*path}", ...)`.
   - Routes under `routing.api(...)` return JSON `404` on unknown `/api/*` paths (`/api/{fallback}`) and JSON `405` on disallowed methods.
4. **Public vs. CP isolation & CSRF (`403` / `TokenMismatch`):**
   - Put public delivery routes and `Router::fallback` in `routing.routes(...)` (no session, CSRF, or Inertia overhead).
   - Scope `inertia::middleware(HandleInertiaRequests)` to the `/cp` `RouteGroup` inside `routing.web(...)`.
   - `PreventRequestForgery` rejects CSRF mismatches with HTTP `403 Forbidden` (`laravel::http::middleware::TokenMismatch`) and `X-CSRF-Error: token-mismatch`. Stoke's `errors.render` handler redirects expired `X-Inertia: true` CP visits back (`303 See Other`, ignoring cross-origin `Referer` and falling back inside `cp_prefix`) with a flashed `"error"` message, while keeping `403` + `X-CSRF-Error: token-mismatch` for JSON/AJAX and `/broadcasting/auth`.
5. **Auth guard signature & remember-me cookies:**
   - `RequestGuard::user(&self, request: &mut Request)` takes `&mut Request`.
   - Remember-me cookies validate an `expires` timestamp (`v0.4.0`), so pre-`0.4` remember-me cookies expire on the next session refresh.
6. **Inertia reserved prop, history encryption & testing notes:**
   - Never name a shared or page prop `head` (or `head.*`); `laravel::inertia` reserves it and fails renders with `PropError`.
   - `HandleInertiaRequests` leaves `encrypt_history` off by default, and `CpEncryptHistory` enables `encryptHistory` per request only on browser W3C Secure Contexts (`https://` or loopback `localhost`, `127.0.0.0/8`, `[::1]`). `@inertiajs/core` v3 requires `window.crypto.subtle` and deadlocks its history queue if `encryptHistory: true` is sent to plain-HTTP non-loopback hosts (such as `http://*.test` under Laravel Herd).
   - `AssertablePage::component(...)` checks for `.tsx`/`.jsx` files on disk; inspect `page.page().component` or use `AssertablePage::from_body(...)` when testing backend routes without frontend pages.
   - `Inertia::back()` and `Redirect::back()` ignore cross-origin `Referer` headers.
7. **Reverb Live Preview latency:**
   - Broadcast events queue by default. Interactive CP preview events must use `immediately` (e.g. `#[event(broadcast(private = "cp.preview.{token}", immediately))]`) or `broadcast::private(...).send_now(...)`.
8. **Time boundary (`chrono` vs `jiff`):**
   - `laravel-rust` uses `jiff 1.0` (`laravel::time::Timestamp`) for `#[model]` columns, `workflow::Run::sleep_until`, and `Application::travel`.
   - Domain crates (`stoke-core`) use `chrono::DateTime<Utc>`. Convert only through `src/compat/workflow.rs`.
9. **Storage 8 MiB limit & context requirement:**
   - `laravel::storage::Disk::get()` rejects files larger than 8 MiB with `TooLarge`.
   - `laravel::storage::disk(...)` panics outside a booted `laravel::context::Context` (which would break standalone `stoke mcp` and unit tests).
10. **TLS & ULID alignment:**
    - `rustls` uses `features = ["aws_lc_rs", "prefer-post-quantum"]` to match `laravel-rust`'s `aws_lc_rs::default_provider()`.
    - Workspace `ulid` is `3` (`Ulid::generate()`, keeping uppercase Crockford Base32 `Display` for flat-file entry IDs).
11. **Unique job `Option<JobId>` results (`v0.5.0`):**
    - `queue::dispatch` / `PendingDispatch` returns `Result<Option<JobId>>`, returning `Ok(None)` when a `unique_for` lock absorbs the dispatch. `WebhookDispatcher` stores `Option<JobId>` directly and emits `WebhookDispatched` only when `Ok(Some(_))` is returned, suppressing phantom cross-process events.
12. **Lost-connection auto-retry hardening (`v0.5.0`):**
    - Idle pool connections are pinged after 1s and standalone queries (including writes outside a transaction) retry once on lost connections. Wrap non-unique state-bearing SQL inserts (`SqlEditorialReviewSink::submit_for_review`, `record_entry_revision`) in `db::transaction(...)` because transactions are never auto-retried.
13. **IPv6 `/64` rate-limiting & stateless `Auth::validate` (`v0.5.0`):**
    - `request.ip_network()` preserves exact IPv4 addresses and buckets IPv6 clients by `/64` prefix. CP login throttling (`src/http/handlers/cp/auth.rs`) uses `request.ip_network()` while recording exact `request.ip()` in `LoginThrottled` audit logs; `ReverbHardeningMiddleware` applies matching IPv6 `/64` bucketing.
    - `Auth::validate` works on stateless routes without session middleware.
14. **Localization (`laravel::lang`, `v0.5.0`–`v0.7.0`):**
    - `APP_LOCALE` and `APP_FALLBACK_LOCALE` configure the default language; `stoke lang:publish <locale>` publishes framework messages into `lang/<locale>.json`. Traditional Chinese (`zh_TW`, `zh_HK`) no longer falls back to `lang/zh.json` (`v0.6.0` — use `lang/zh_Hant.json`).
    - `crates/stoke-templates` stays context-free via `TemplateTranslator` (`DefaultTemplateTranslator` English passthrough), passing the active `RenderScope` site's `locale` into `__(text, ...)` and `trans_choice(count, singular, plural, ...)` (rendering `None`/undefined placeholders as `""` to match `v0.7.0`). `AppState` binds `LaravelTemplateTranslator` to `laravel::lang` with an RAII locale restore guard, and `public::resolve` sets `laravel::lang::set_locale(&resolved_site.locale)` per request.
15. **Isolatable commands (`isolated_for`, `v0.6.0`):**
    - `#[laravel::console::command(isolated, isolated_for = ...)]` replaces `isolation_lock_expires_at` (`v0.6.0` ignores the old method name). `SkillsSyncCommand` uses `isolated_for = 5.minutes()`. Commands that support `--json` lock-contention payloads (`build`, `maintenance:prune`, `search:reindex`, `ai:alt-text`, `ai:translate`, `upgrade`) continue using explicit `laravel::cache::lock(...)` so stdout stays valid JSON.
16. **Login throttling (`v0.6.0`) & `Authenticatable` reserved names:**
    - `auth.attempt(...)` and `auth.validate(...)` enforce five attempts per minute per `(login, ip_network)` by default (`v0.6.0`), returning `429` for JSON clients and clearing the count on success. Stoke's CP login handler (`src/http/handlers/cp/auth.rs`) runs its stricter 5-attempts / 15-minute limiter first to preserve Paraframe's remaining-attempts countdown on `password` while both limiters clear together on success.
    - `#[derive(Authenticatable)]` reserves `token_can` (for `auth.tokens()` personal access tokens) and recognizes a `two_factor` field for TOTP 2FA.
17. **S3 configuration, batch deletes, proxy headers & CDN `ASSET_URL` (`v0.6.0`–`v0.7.0`):**
    - `sync_stoke_disks_to_laravel_filesystems` delegates ambient `AWS_*` env parsing to `S3Disk::from_env(env)` and maps `DiskSettings` fields including `server_side_encryption`, `kms_key_id`, `bucket_key_enabled`, and `storage_class`.
    - `LaravelStorageDisk::delete_many` delegates to `laravel::storage::Disk::delete_many` (batched S3 `DeleteObjects`), used by `MediaService::delete` to remove an asset and its `.meta/*.yaml` sidecar in one request.
    - `STOKE_TRUSTED_FORWARDED_HEADERS` maps to `middleware.trust_forwarded_headers(...)` (validated fail-closed against Laravel's 6 known forwarded headers at boot).
    - `config::app::App::asset_url` (`ASSET_URL`, `v0.7.0`) is wired into `AppState` -> `SiteViteResolver::with_asset_url(...)` so production public `{{ vite(...) }}` tags honor CDN base URLs while ignoring `ASSET_URL` in HMR mode.
18. **AI SDK `v0.6.0`–`v0.7.0` updates:**
    - `laravel::ai::tables!()` creates MySQL-safe shortened indexes (`agent_conversations_participant_index`, `agent_conversation_messages_status_index`).
    - `Ai::supports(name, Modality)` backs `ai_provider_supports_capability`.
    - `Stream::on_error` is wired into AI Studio SSE streaming (`src/http/handlers/cp/ai_studio.rs`) for immediate lock release and empty-conversation cleanup on mid-stream errors.
    - Stored conversations keep file references for `from_storage`/`from_path` attachments (`v0.7.0`); Stoke continues attaching assets exclusively through `safe_asset_attachment` (`Attachment::from_bytes`) so attachments remain self-contained and SVG/path-validated.
    - `workflow:recover` waits until a run is 15 minutes overdue before re-queuing (`v0.7.0`).

## 2. `src/compat/` adapter contracts

`laravel-rust` follows pre-1.0 SemVer (`0.7.x` patch releases are non-breaking; `0.8` may break public APIs). Control Panel, Workflow, and Media code must go through these adapters instead of coupling to `laravel-rust` `0.x` internals.

### 2.1 `src/compat/inertia.rs`

Isolates Inertia.js v3 rendering, Blueprint error-bag path normalization (bracketed arrays -> dot notation), and Reverb live-prop channel bindings (`inertia::on` / `inertia::on_channel`).

| Symbol | Contract |
| :--- | :--- |
| `FieldError` | `{ field_path: String, message: String }` — normalized CMS diagnostic built from `stoke-core` validation errors (`FieldError::new`). |
| `normalize_field_path(&str) -> String` | Converts bracketed paths (`data.blocks[1].cta_url`, `blocks[0][2].label`, `[0].title`) to dot notation (`data.blocks.1.cta_url`, `blocks.0.2.label`, `0.title`). |
| `to_inertia_errors(&[FieldError]) -> ValidationErrors` | Builds an Inertia `ValidationErrors` bag with dot-notation keys, preserving multiple errors per field. |
| `to_invalid_input(&[FieldError], Option<&str>) -> InvalidInput` | Builds a `laravel::validation::InvalidInput` (optionally scoped via `.for_form(name)`). Returning `Err(to_invalid_input(...).into())` flashes Inertia errors on `web` routes and returns `422` JSON on API/JSON requests. |
| `render_cp(&'static str, impl IntoProps) -> Page` | Renders a Control Panel Inertia page. Never pass a `head` prop. |
| `back_with_field_errors(&Inertia, &[FieldError]) -> HttpResponse` | Redirects back with normalized Blueprint validation errors flashed to Inertia. |
| `live_on_private<E: Broadcast>(Prop, &str) -> laravel::Result<Prop>` | Wraps `Channel::private(name)?` + `prop.live(inertia::on_channel::<E>(channel))` for private Reverb live props. |
| `live_on_private_pair<E1, E2>(Prop, &str, Option<u64>) -> laravel::Result<Prop>` | Attaches two private Reverb live-reload listeners with an optional throttle window. |
| `live_on_event<E: Broadcast>(Prop, &E) -> laravel::Result<Prop>` | Wraps `prop.live(inertia::on(event)?)` to subscribe to all channels and the broadcast name of an event instance. |

### 2.2 `src/compat/workflow.rs`

Decouples editorial approvals and scheduled jobs from `#[non_exhaustive] laravel::workflow::Status`, converts `chrono::DateTime<Utc>` <-> `laravel::time::Timestamp` (`jiff`), defines typed review tokens, and wraps workflow control calls (`find`, `waiting_for`, `resume`, `cancel`).

| Symbol | Contract |
| :--- | :--- |
| `WorkflowRunStatus` | Stoke-owned `#[derive(laravel::Enum)]` / `#[serde(rename_all = "snake_case")]` enum (`Pending`, `Running`, `Waiting`, `Completed`, `Failed`, `Cancelled`, `Unknown`) with `VARIANTS`, `is_terminal()`, `to_laravel_status()`, `as_str()`, and `From<laravel::workflow::Status>` via `status.as_str()`. |
| `WorkflowRunFilter` | Builder filter (`workflow`, `status`, `attributes`, `limit`) for `WorkflowController::list_runs`. |
| `WorkflowRunSummary` | Serializable summary DTO (`id`, `workflow`, `status`, `attributes`, `wake_at`, `created_at`, `finished_at` as `chrono::DateTime<Utc>`) mapped from `laravel::workflow::RunSummary`. |
| `chrono_to_jiff(DateTime<Utc>) -> laravel::Result<Timestamp>` | Lossless `i128` epoch-nanosecond conversion from `chrono::DateTime<Utc>` to `laravel::time::Timestamp` (supports pre-1970 timestamps and subsecond precision). |
| `jiff_to_chrono(Timestamp) -> laravel::Result<DateTime<Utc>>` | Lossless Euclidean-division conversion from `laravel::time::Timestamp` to `chrono::DateTime<Utc>`. |
| `review_token<T: Serialize + DeserializeOwned>(i64) -> Token<T>` | Builds typed approval resume tokens (`stoke.editorial_review.{review_id}`). |
| `WorkflowController::find(RunId)` | Returns `laravel::Result<Option<RunInfo>>` via `workflow::find`. |
| `WorkflowController::status(RunId)` | Returns `laravel::Result<Option<WorkflowRunStatus>>` via `workflow::find`. |
| `WorkflowController::list_runs(WorkflowRunFilter)` | Lists workflow run summaries newest-first via `workflow::runs()`. |
| `WorkflowController::retry(RunId)` / `retry_by_id_str(&str)` | Requeues a failed, unpurged run via `workflow::retry(run_id)`, keeping completed steps. |
| `WorkflowController::waiting_for(impl AsRef<str>)` | Returns `laravel::Result<Option<RunInfo>>` for the run suspended on `token`. |
| `WorkflowController::resume_typed<T>(Token<T>, T)` | Sends a typed signal via `workflow::resume`; returns `Ok(true)` if delivered/queued, `Ok(false)` on `Resumed::NotFound`. |
| `WorkflowController::cancel(RunId, impl Into<String>)` | Cancels an active run with an audit reason via `workflow::cancel(run_id).reason(reason)`. |

### 2.3 `src/compat/storage.rs`

Works around two `laravel::storage` constraints: bypasses the 8 MiB `Disk::get()` cap using `get_with_limit(path, max_bytes)` (mapping `NotFound` to `Ok(None)`), and supplies a context-free `LocalFsDisk` implementing the same object-safe trait so `stoke-media`, `stoke mcp` (`stdio`), and unit tests run without `laravel::context::Context`.

| Symbol | Contract |
| :--- | :--- |
| `BoxFuture<'a, T>` | `Pin<Box<dyn Future<Output = T> + Send + 'a>>` for object-safe async trait dispatch (`Arc<dyn StokeDisk>`). |
| `StoredObjectMeta` | `{ size: u64, content_type: Option<String> }` — backend-independent object metadata. |
| `StokeDisk` (`Send + Sync`) | Object-safe async trait: `put`, `get_bytes(path, max_bytes)`, `exists`, `delete`, `delete_many(paths)`, `list_files(dir, recursive)`, `list_directories(dir, recursive)`, `create_directory(path)`, `local_path(path)`, `metadata`, `public_url`. |
| `LaravelStorageDisk` | Wraps `laravel::storage::disk(name)` inside booted app contexts (wired into `AppState` via `StokeDiskMediaAdapter` when `config.storage` selects an `s3` disk). Uses `get_with_limit` (no 8 MiB cap), `delete_many` for batched S3 deletes, maps `NotFound` to `Ok(None)`, collects `EntryStream` via `TryStreamExt::try_collect`, and uses `Disk::path` as an optional local fast path when `Some(path)`. |
| `LocalFsDisk` | Standalone local filesystem disk rooted at a `PathBuf` (configurable `with_url_prefix`, default `"/storage"`), needing no `laravel::context::Context`. Uses atomic temp-file writes, enforces `max_bytes`, guesses MIME types, and rejects absolute paths, `..` traversal, backslashes, control characters, reserved temp prefixes, and symlink escapes. |
| `StokeDiskMediaAdapter` / `into_media_disk` | Adapts any `Arc<dyn StokeDisk>` (`LaravelStorageDisk` / S3 or `LocalFsDisk`) to `Arc<dyn stoke_media::MediaDisk>`, preserving `MediaError::InvalidPath` and `MediaError::FileTooLarge`. |

### 2.4 `src/compat/ai/`

Isolates `laravel::ai` `0.7.x` configuration (`config.rs`), fail-closed capability & alt-text guards, shared-cache token budget enforcement & per-user rate limiting (`budget.rs`), bounded media attachments (`attachment.rs`), and secret-free diagnostics (`status.rs`) while keeping `crates/stoke-*` 100% free of `laravel-rust`.

| Symbol | Contract |
| :--- | :--- |
| `AiCapability` | Stoke-owned capability enum (`Text`, `Embeddings`, `Classification`, `Images`, `Audio`, `Transcription`) with `ALL`, `as_str()`, `to_modality()` (`laravel::ai::Modality`), `From<AiCapability> for Modality`, and `TryFrom<Modality> for AiCapability`. |
| `ai_provider_supports_capability(&Ai, &str, AiCapability)` | Checks driver modality support via `laravel-rust v0.6.0`'s `Ai::supports(name, modality)` alongside configured default models. |
| `AiUnavailable` | Fail-closed availability error mapping to `503 ai_not_configured` (master switch off or provider credentials missing) and `403 ai_capability_disabled` (per-capability workspace toggle off), with `into_cp_response()` and `into_laravel_error()`. |
| `AiStatusReport` | Secret-free diagnostic snapshot (`enabled`, `draft_only_policy`, `alt_text_enabled`, `active_providers`, `providers`, `configured_capabilities`, `capabilities`, `token_budget`, `conversations_count`, `conversations_table_present`) built by `build_ai_status_report`. Never logs or serializes API keys. |
| `ensure_ai_capability(&StokeConfig, &Ai, AiCapability)` | Verifies master `ai.enabled`, per-capability policy flag, and provider credentials/support (delegated to `ProviderConfig::*_model()`) before any AI SDK call. |
| `ensure_ai_alt_text_enabled(&StokeConfig, &Ai)` | Verifies `ai.media.alt_text_enabled` (`403 ai_capability_disabled`) and `AiCapability::Text` readiness (`503 ai_not_configured`) before multimodal asset alt-text generation. |
| `StokeTokenBudgetMiddleware` | `impl laravel::ai::Middleware` backed by Laravel's shared cache (`ai:budget:daily:{YYYY-MM-DD}`, incremented immediately on `StepCompleted` and `StepFailed`) and per-step `max_tokens_per_request` cap; halts cleanly via `StepResult::stop()` when `persisted.max(in_run) >= daily_token_budget`. |
| `daily_token_usage` / `record_daily_token_usage` | Shared-cache daily token counter helpers anchored to `laravel::now()` UTC date (`48h` TTL). |
| `check_ai_user_rate_limit(user_id, action, rpm)` | Multi-node safe per-user AI rate limiter backed by `laravel::rate_limit::attempt`, returning `Quota` or `429 TooManyAttempts`. |
| `safe_asset_attachment(media, rel_path, max_bytes, allowed_mimes)` | Bounded read through `MediaService` + `SafePath` (with blocking resolve/sniff/base64 work offloaded via `tokio::task::spawn_blocking`) into `Attachment::from_bytes`, normalizing Apple `M4A `/`M4B ` audio-only `.mp4` containers to `audio/mp4` and unconditionally blocking SVGs, traversal, symlink escapes, sidecars, disguised scripts/executables, and oversized files. |
| `configure_laravel_ai_from_stoke` | Called in `StokeCoreProvider::config` to load `Ai::from_env(env)`, wire automatic `ProviderConfig::failover(...)` (`"stoke-default"`), map `embeddings_cache`, and route primary provider capabilities without exposing secrets. |

## 3. Smoke test coverage

Audited `laravel-rust v0.7.0` APIs and `src/compat/` adapters are tested in [tests/integration/framework_smoke.rs](../tests/integration/framework_smoke.rs):

1. **Routing & stateless endpoints:** `Router::fallback`, `{*path}` wildcard catch-all, `RouteGroup::prefix` + `.middleware(...)`, and stateless `routing.routes(...)` (`POST`/`DELETE` `/mcp` with no CSRF/session overhead).
2. **Inertia v3 & `compat::inertia`:** `render_cp`, `props!`, `inertia::defer` + partial reload resolution, `.live(inertia::on_channel::<...>(...))`, `live_on_private`, `live_on_event`, `normalize_field_path`, `to_inertia_errors`, `to_invalid_input`, and `back_with_field_errors` redirect flashing.
3. **Validation:** `#[laravel::input]` + `#[validate(anyone)]` + `#[transform(...)]` via `Valid<T>` and `request.validate::<T>()` (valid and `422` paths).
4. **Authentication:** Session `Authenticated<User>` (guest `401` + `acting_as(&user)`), stateless `RequestGuard` (`RequestGuard::user(&mut Request)` + `Authenticate::via::<...>()`, missing/invalid vs. valid bearer token), and stateless `Auth::validate` without session middleware.
5. **Console commands:** `#[laravel::console::command]` + `clap::Parser`, verified via `app.command(...)` for exit code `0` and `stdout` (`console.line`) vs `stderr` (`console.info`) separation, plus built-in `lang:publish`.
6. **Storage & `compat::storage`:** `storage::fake("public")?` + `Arc<dyn StokeDisk>` (`LaravelStorageDisk`) covering >8 MiB reads bypassing `TooLarge`, `NotFound` -> `Ok(None)`, recursive listing, metadata, URLs, delete; plus `LocalFsDisk` CRUD, size limits, and traversal rejection.
7. **Broadcasting:** `#[derive(Event)]` + `#[event(broadcast(private = "...", name = "...", immediately))]` via `broadcast::fake()`.
8. **Durable workflows & `compat::workflow`:** `WorkflowRunStatus` mapping, `chrono_to_jiff` / `jiff_to_chrono` positive and pre-1970 round-trips, `workflow::fake()`, full `step` -> `sleep` -> `wait_for(review_token(...))` -> `WorkflowController::status/waiting_for/resume_typed` completion, and `WorkflowController::cancel`.
9. **`v0.5.0` primitives:** `Option<JobId>` unique-job absorption (`Some` vs `None`), `request.ip_network()` IPv6 `/64` bucketing, `laravel::lang` (`get!`, `choice!`, `set_locale`, `lang:publish`), and `laravel::ai::fake()` prompt verification.
10. **`v0.6.0`–`v0.7.0` primitives:** `Ai::supports` + `Modality` / `ai_provider_supports_capability`, `LaravelStorageDisk::delete_many` (`Disk::delete_many`), `Stream::on_error` stream failure hooks, `middleware.trust_forwarded_headers(...)`, `config::app::App::asset_url` (`ASSET_URL`), and `#[laravel::console::command(..., isolated, isolated_for = ...)]`.

## 4. Upgrade checklist (`laravel-rust` `0.7.x -> 0.8`)

When upgrading `laravel-rust` across a minor bump (`0.7.x -> 0.8`):

1. **Upstream changelog & MSRV:**
   - Read `laravel-rust`'s `docs/upgrade.md` and `CHANGELOG.md`; check `rust-version` and `edition` in root `Cargo.toml`.
   - Re-check shared workspace dependencies (`axum`, `rusqlite`, `libsqlite3-sys`, `rustls`, `minijinja`, `tokio`, `serde_json`, `ulid`).
2. **Audit `src/compat/inertia.rs`:**
   - Check `laravel::inertia::{on, on_channel, Prop::live, ValidationErrors, Page, Inertia}` signatures.
   - Check whether `inertia-laravel-rust` changed `AssertablePage` disk checks, `errors` / `liveProps` JSON shapes, or the minimum `@inertiajs/react` version.
   - Confirm whether `head` is still a reserved prop name.
3. **Audit `src/compat/workflow.rs`:**
   - Check `laravel::workflow::{Status, Resumed, Token, Run, RunInfo, find, waiting_for, resume, cancel, runs, retry}` for new `Status` variants or signature changes.
   - Update `From<Status> for WorkflowRunStatus` if new status names appear.
   - Check `laravel::workflow::tables!()` for schema changes (add an idempotent forward-only migration if columns, indexes, or tables changed).
   - Confirm `laravel::time::Timestamp` (`jiff`) epoch-nanosecond methods (`as_nanosecond` / `from_nanosecond`).
4. **Audit `src/compat/storage.rs`:**
   - Check `laravel::storage::{disk, Disk, NotFound, TooLarge, Metadata}` and `laravel::config::filesystems::*`.
   - Confirm whether `Disk::get()` still caps at 8 MiB and whether `get_with_limit` or `read_stream` changed.
   - Confirm whether `storage::disk(...)` still needs a booted `laravel::context::Context` (keep `LocalFsDisk` either way for standalone `stoke mcp` and unit tests).
5. **Audit `src/compat/ai/` & `src/services/ai_audit.rs`:**
   - Check `laravel::config::ai::{Ai, ProviderConfig, EmbeddingsCache}`, `laravel::ai::{Middleware, PendingStep, StepResult, Attachment, StoppedBy, prune_conversations}`, `laravel::ai::tables!()`, and `laravel::ai::events::*`.
   - Verify `ProviderConfig` model accessors (`default_model`, `embedding_model`, `classification_model`, `image_model`, `audio_model`, `transcription_model`) and `Ai::supports` match `ai_provider_supports_capability` and `is_provider_configured`.
   - Run `cargo test --test ai_foundation` alongside the smoke suite.
6. **Audit framework surfaces outside `src/compat/`:**
   - **Routing:** `Router::fallback` (`GET`/`HEAD`-only + `ServeDir`), `{*path}`, `routing.routes(...)`, `/api/{fallback}`, and `PreventRequestForgery` (`TokenMismatch` `403` + `X-CSRF-Error: token-mismatch`).
   - **Database & models:** `laravel::db::migrations!(fn ... = ...)`, `Transaction::driver()`, `Connection`, `SqliteOptions`, `#[derive(laravel::Newtype)]`, `#[model]` auto-derives, lost-connection retry rules on non-transactional writes, and `refresh_database()` in-memory SQLite behavior.
   - **Auth, rate limits & validation:** `Authenticatable`, `UserProvider`, `RequestGuard::user(&mut Request)`, stateless `Auth::validate`, `request.ip_network()`, `Authenticate::via`, `#[laravel::input]`, `Valid<T>`, and `InvalidInput`.
   - **Queue, localization, AI & broadcast:** `Option<JobId>` unique-dispatch results, `laravel::lang` (`get!`, `choice!`, `set_locale`, `lang:publish`), `laravel::ai` zero-config boot & fakes, `#[laravel::console::command]` stream separation (`stdout` vs `stderr`), and `#[event(broadcast(..., immediately))]`.
7. **Run the verification gate:**
   ```bash
   cargo test --test framework_smoke --test migrations_test --test security_suite --test channels_auth --test public_delivery --test skills_consistency
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo run -- route:list
   ```
   Update the verified baseline version and any changed adapter contracts in this file before merging.
