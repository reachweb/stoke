# Stoke CMS — Laravel Cloud One-Click Install Implementation Plan

> **Document Role:** Execution-ready research specification, architectural blueprint, code-cleanup audit, and wave-by-wave task tracker designed for autonomous `/goal` execution or wave-based engineering delivery.
> **Target Baseline:** Stoke CMS `v0.4.4+`, Rust Edition `2024` (`rust-version = "1.99"`), `laravel-rust v0.7.0`, React 19 + TypeScript + Tailwind CSS v4 + Inertia v3.
> **Target Deployment Platform:** **Laravel Cloud** (ephemeral IPv6-only Linux `arm64` pods, **Laravel Serverless Postgres** with scale-to-zero, **Laravel Cloud Object Storage** on Cloudflare R2, optional Managed Queues / Valkey / Managed Reverb).

---

## 0. Goal Statement & `/goal` Execution Contract

### Goal
Make Stoke CMS deployable as a **clean, reliable, zero-footgun One-Click Install on Laravel Cloud** where:
1. A user deploys a Stoke site template on Laravel Cloud, attaches **Laravel Serverless Postgres** (scales compute to `$0` when idle — no always-on Postgres VM) and **Laravel Cloud Object Storage**, and boots a **single Starter container** (`stoke serve --worker`) with zero manual `config/stoke.yaml` editing.
2. Live **Control Panel** and **MCP** content edits commit and push directly back to GitHub over HTTPS via **GitHub's Git Data REST API** — requiring **no local `.git` directory, no `git`/`openssh-client` binaries, and no shared disk** between web and worker containers.
3. **Media assets** and **private visitor form uploads** persist cleanly on Laravel Cloud Object Storage / S3 (with fail-closed private-bucket enforcement for PII uploads).
4. **Deploys finish in seconds** by fetching and SHA-256-verifying the pinned prebuilt `aarch64-unknown-linux-gnu` `stoke` release binary (matching `stoke.lock`) instead of compiling Rust `1.99` + Node 22 + `nasm`/`cmake` from source on every deploy.
5. Legacy duplication accumulated across storage resolution, `FormUploadService` construction, trusted-proxy env parsing, FTS5 boot pre-warming, and child-process supervision is cleaned up in the same waves.

### Non-Goals
- **No S3-backed SQLite / Litestream hack:** Laravel Cloud officially does not support SQLite or persistent volumes in production. S3-synced SQLite corrupts or split-brains as soon as a customer adds a worker cluster or second web replica. Serverless Postgres (scale-to-zero) is the canonical operational DB on Laravel Cloud.
- **No weakening of Stoke's fail-closed security invariants** (`AGENTS.md` §3): zero secrets in YAML/SQL/queue payloads/logs, zero force-push (`force: false` always), strict `SafePath` / path allowlist enforcement, strict private-bucket separation for visitor form uploads, and zero lowered frontend test coverage floors.

### Execution Protocol (for `/goal` & Autonomous Runs)
1. **Execute strictly in wave order** (`Wave 1` → `Wave 2` → `Wave 3` → `Wave 4` → `Wave 5`; `Wave 6` is optional multi-replica scale-out — include if requested or execute after Waves 1–5 are green).
2. **Before marking any task `[x]`:**
   - Run the task's targeted test command(s).
   - Run the workspace Rust gate:
     ```bash
     cargo clippy --workspace --all-targets -- -D warnings
     cargo test --workspace
     ```
   - Whenever `resources/` or `package.json` changes, also run:
     ```bash
     npm run typecheck && npm run test:coverage && npm run build
     ```
3. **Per-wave review & commit cadence:**
   - Land focused commits per task or wave (`feat(cloud): ... (T12.1)`, `refactor(forms): ... (T12.4)`, etc.).
   - After each wave, run a dedicated security & code review pass (checking fail-closed auth/policy paths, secret redaction, SSRF/DNS-pinning, race conditions, and Postgres + SQLite dual-driver compatibility) and commit any findings as `fix(review): ...`.
   - Update the checkboxes and Progress Dashboard in this file after each completed wave.
4. **Paraframe UI Rule (`AGENTS.md` §3):**
   - `T12.10` intentionally reuses existing shadcn/ui form inputs inside already-approved Paraframe frames (`frame:9ul5skf7tl`, `frame:up1fxjped7`, `frame:90bfqweucb`). Do **not** invent new screens, drawers, or modals; if a custom visual component beyond standard inputs/badges is desired, pause and use the Paraframe prompt in `§7`.

---

## Progress Dashboard

| Wave | Scope | Tasks | Status |
| :--- | :--- | :---: | :---: |
| **Wave 1** | Laravel Cloud Zero-Config Boot (Postgres, `LaravelCloudDisk`, IPv6/Proxy, FTS5 lazy boot) | `T12.1`–`T12.2` | `2 / 2` |
| **Wave 2** | Object-Storage Private Form Uploads (`StokeDisk`) & `FormUploadService` Cleanup | `T12.3`–`T12.4` | `2 / 2` |
| **Wave 3** | Pure-HTTPS GitHub Git Data API Transport & Stateless Mutation Durability | `T12.5`–`T12.7` | `3 / 3` |
| **Wave 4** | Single-Container Supervised Worker (`stoke serve --worker`) & Supervisor Cleanup | `T12.8`–`T12.9` | `2 / 2` |
| **Wave 5** | CP Git Transport Settings, One-Click Starter Template, Binary Installer & Docs | `T12.10`–`T12.11` | `2 / 2` |
| **Wave 6** *(Scale-Out)* | Multi-Replica Shared Cache (`PreviewStore` / HTML Cache Epochs) & GitHub Sync Webhook | `T12.12`–`T12.13` | `2 / 2` |

---

## 1. Verified Platform & Framework Research Findings

Every item below was verified directly against `laravel-rust v0.7.0` (`cargo doc --no-deps -p laravel-rust`), the Stoke CMS codebase (`v0.4.4`), Laravel Cloud documentation, and GitHub's Git Data REST API documentation.

### 1.1 `laravel-rust v0.7.0` Native Laravel Cloud Capabilities (Already Built In)

| Capability | Verified `laravel-rust v0.7.0` API | Current Gap / Bug in Stoke CMS |
| :--- | :--- | :--- |
| **Cloud Runtime Detection** | `config.app.laravel_cloud: bool` (set from `LARAVEL_CLOUD=1`). Automatically trusts Cloud LBs as proxies and trusts all Cloud-routed hosts **unless** overridden by app middleware. | `src/http/middleware/trailing_slash.rs:43-112` ignores `config.app.laravel_cloud` and re-parses `STOKE_TRUSTED_PROXIES`; `src/app.rs:1006` calls `middleware.trust_hosts(...)` which overrides Cloud host trust on multi-site; `src/console/upgrade/checks.rs:176` emits false-positive warnings when `STOKE_TRUSTED_PROXIES` is unset. |
| **IPv6-Only Pod Binding** | `laravel::config::server::Server::from_env` automatically defaults `host = "::"` and `port = PORT` when `LARAVEL_CLOUD=1` (Laravel Cloud pods are **IPv6-only**; health probes connect over IPv6). | `ServeCommand` (`src/console/serve.rs`) already uses `server_cfg.{host,port}` when flags are omitted, **but `docs/DEPLOYMENT.md` §4 tells users to pass `--host 0.0.0.0 --port ${PORT:-8000}`**, which breaks IPv6-only health probes on Laravel Cloud! |
| **Object Storage (`LaravelCloudDisk`)** | `Filesystems::from_env` automatically parses `LARAVEL_CLOUD_DISK_CONFIG` and registers a `DiskConfig::LaravelCloud(LaravelCloudDisk)` per attached Cloudflare R2 bucket (sets `default`, uses path-style URLs, `region = "auto"`, sends **no ACLs**, sets `public_url = Some(...)` for public buckets and `None` for private buckets — needs **no `s3` Cargo feature**). | `AppState` (`src/state.rs:1786-1805`) and `sync_stoke_disks_to_laravel_filesystems` (`src/app.rs:215-285`) **completely ignore** `config.filesystems` and only inspect `config/stoke.yaml`'s `storage.disks` (defaulting to local `storage/app/public/assets`). `StokeSecurityHeaders` also ignores `LaravelCloudDisk::public_url` in CSP `img-src`/`media-src`. |
| **Database Env Parsing** | `Database::from_env` / `apply_env` defaults `DB_CONNECTION=postgres` and **only reads `DATABASE_URL`** (plus `DB_MAX_CONNECTIONS`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`). It does **not** assemble a connection from split `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD`, `DB_SSLMODE`, nor does it treat `DB_CONNECTION=pgsql` as `postgres` if `DATABASE_URL` is absent. | `src/app.rs:155` only bridges SQLite (`ensure_sqlite_connection_from_db_database`). If Laravel Cloud injects split `DB_HOST`/`DB_PORT`/`DB_DATABASE`/`DB_USERNAME`/`DB_PASSWORD` (and `DB_CONNECTION=pgsql`), Stoke fails to connect unless we add `ensure_postgres_connection_from_db_vars` (mirroring the SQLite bridge) and expose `PostgresOptions::statement_cache_capacity` for Neon/PgBouncer transaction poolers. |
| **Managed Queues & Valkey/Redis** | `Queue::from_env` reads `LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG` into the `cloud` connection (`CloudQueue`, requires `sqs` Cargo feature); `Redis::from_env` reads `REDIS_URL` (`redis` Cargo feature). | Root `Cargo.toml` enables `ai`, `inertia`, `minijinja`, `database-sqlite`, `database-postgres`, `reverb`, `s3` — **missing `sqs` and `redis`** features. |
| **Cloud Logging & Error Monitoring** | `laravel::config::cloud::Cloud` reads `LARAVEL_CLOUD_LOG_SOCKET`, `LARAVEL_CLOUD_ERROR_MONITORING`, `LARAVEL_CLOUD_COMMAND_UUID`. | Works automatically as long as `stoke` doesn't override logging channels in server mode. |
| **Ephemeral FTS5 Search** | `SqliteFts5Search::ephemeral_wal()` (`crates/stoke-core/src/search/sqlite_fts5.rs:525`) already creates a temp WAL index in `/tmp` and hydrates from `ContentGraph`. | Already cloud-safe, **except** `src/app.rs:633` pre-warms it on *every* non-keyless command (including `migrate`, `queue:work`, `schedule:run`), wasting memory and cold-start latency on worker/deploy pods. |

### 1.2 GitHub Git Data REST API Contracts & Pitfalls

1. **Multi-file atomic commit sequence** (over existing SSRF-safe, DNS-pinned `GitHubClient` in `crates/stoke-git/src/github.rs`):
   - `GET /repos/{owner}/{repo}/git/ref/heads/{branch}` → `tip_commit_sha`
   - `GET /repos/{owner}/{repo}/git/commits/{tip_commit_sha}` → `base_tree_sha`
   - `GET /repos/{owner}/{repo}/git/trees/{base_tree_sha}?recursive=1` → existing repo paths + blob SHAs (capped & paginated/truncated-checked)
   - For each upserted file: `POST /repos/{owner}/{repo}/git/blobs` with `{"content": "<base64>", "encoding": "base64"}` → `blob_sha` (lossless for both UTF-8 Markdown/YAML and binary media; deduplicate by SHA-256 / skip upload if blob already matches remote Git blob OID!)
   - `POST /repos/{owner}/{repo}/git/trees` with `{"base_tree": base_tree_sha, "tree": [...]}`:
     - Upserts: `{"path": p, "mode": "100644", "type": "blob", "sha": blob_sha}`
     - Deletes: `{"path": p, "mode": "100644", "type": "blob", "sha": null}`
     - **CRITICAL PITFALL:** GitHub returns `422 Unprocessable Entity` if `sha: null` is sent for a path that does **not** exist in `base_tree`. Always verify existence against the fetched remote tree (or per-path check if tree response has `truncated: true`) before emitting a delete entry!
   - **No-op commit guard:** If `new_tree_sha == base_tree_sha`, skip creating an empty commit and report `PushOutcome::UpToDate`.
   - `POST /repos/{owner}/{repo}/git/commits` with `message` (including `Co-authored-by:` trailers), `tree: new_tree_sha`, `parents: [tip_commit_sha]`, `author: { name, email, date }`, and optional `committer: { name, email, date }`.
   - `PATCH /repos/{owner}/{repo}/git/refs/heads/{target_branch}` with `{"sha": new_commit_sha, "force": false}` (**NEVER `force: true`** — preserves Stoke's force-push ban!).
   - Creating a new PR or conflict branch (`pr_branch` or `<prefix>conflict-<ulid>`): `POST /repos/{owner}/{repo}/git/refs` with `{"ref": "refs/heads/<branch>", "sha": new_commit_sha}`.
2. **Non-fast-forward `422` handling:**
   - When `PATCH /git/refs/...` returns `422` (*"Update is not a fast forward"*), apply `git.conflict_strategy`:
     - `fail_fast`: fail with `GitRemoteError::NonFastForward`.
     - `rebase_or_fail`: re-fetch the updated remote `tip_commit_sha` (max 2 retries); check `GET /repos/{owner}/{repo}/compare/{prev_tip}...{new_tip}` to verify none of the mutated paths were touched concurrently on the remote; if disjoint, replay the tree/commit onto `new_tip`; if overlapping, fail with `GitRemoteError::RebaseConflict { files }`.
     - `rebase_then_pr`: same safe disjoint replay check; if overlapping (or retries exhausted), create `<pr_branch_prefix>conflict-<ulid>` via `POST /git/refs` anchored at `prev_tip` (or `new_tip` if base vanished) with the CMS commit and open a Pull Request via `GitHubClient::create_or_update_pull_request`.
3. **Commit signing nuance:**
   - REST `POST /git/commits` with custom `author`/`committer` creates unsigned commits (`verified: false`) unless a PGP signature is supplied. Document this clearly for repos with GitHub's *"Require signed commits"* ruleset (recommend `push_mode: pull_request` with squash-merge, or note future optional GraphQL `createCommitOnBranch` mode where GitHub App auto-signs commits and human editors appear via `Co-authored-by:`).
4. **Permissions required:**
   - GitHub App: **Contents: Read and write** (+ **Pull requests: Read and write** for `pull_request` / `rebase_then_pr`). Never grant **Workflows: write**.
   - Fine-grained PAT: same repository-scoped permissions.
   - `ssh_deploy_key` is incompatible with `transport: github_api` (reject fail-closed during config validation!).

---

## 2. Architecture Overview (Target One-Click State)

```mermaid
flowchart LR
    Editor["CP Editor / Remote MCP"] -->|HTTPS| CloudWeb["Laravel Cloud Pod (IPv6 ::$PORT)\nstoke serve --worker"]
    CloudWeb -->|Operational SQL| Pg["Laravel Serverless Postgres\n(scale-to-zero)"]
    CloudWeb -->|Media + Private Form Uploads| R2["Laravel Cloud Object Storage\n(Cloudflare R2 via LaravelCloudDisk)"]
    CloudWeb -->|Durable git_pending_mutations\nwith payload snapshot| Pg
    CloudWeb -->|Supervised Child Process\nstoke queue:work + schedule:work| Worker["In-Pod Worker\n(or Cloud Managed Queue)"]
    Worker -->|GitHub Git Data REST API\nno .git / no git CLI| GitHub["User's GitHub Repo"]
    GitHub -->|Zero-downtime auto-deploy\nor PR merge| CloudWeb
```

---

## 3. Detailed Wave-by-Wave Implementation Plan

---

### Wave 1 — Laravel Cloud Zero-Config Boot, `LaravelCloudDisk`, Postgres Bridge & IPv6/Proxy Alignment

#### - [x] `T12.1` — Extract Cloud/Env Config Bridge (`src/compat/cloud.rs`), Auto-Wire `LaravelCloudDisk` & Postgres Split Env Vars, and Enable Optional Cloud Cargo Features
- **Depends on:** None
- **Files:**
  - `Cargo.toml`
  - `src/compat/mod.rs`
  - `src/compat/cloud.rs` *(new)*
  - `src/app.rs`
  - `src/state.rs`
  - `src/http/middleware/security_headers.rs`
  - `crates/stoke-core/src/config.rs`
  - `tests/integration/cloud_boot.rs` *(new)*
- **Steps:**
  1. **Evaluate & enable Cloud Cargo features in `Cargo.toml`:**
     - Add `"sqs"` (enables `laravel::config::queue::CloudQueue` for `LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG` / `QUEUE_CONNECTION=cloud`) and `"redis"` (enables Valkey/Redis `CACHE_STORE=redis`, `SESSION_DRIVER=redis`, `QUEUE_CONNECTION=redis`) to `laravel-rust` features in workspace `Cargo.toml`. Verify zero dependency conflicts and check release binary delta.
  2. **Create `src/compat/cloud.rs` and move DB/storage/proxy env bridging out of `src/app.rs`:**
     - Move `ensure_sqlite_connection_from_db_database` and `sync_stoke_disks_to_laravel_filesystems` into `src/compat/cloud.rs` (cleanup: shrinks `src/app.rs` and centralizes all `laravel-rust` env-bridging contracts).
     - Add **`ensure_postgres_connection_from_db_vars(config: &mut Config, env: &Env)`**:
       - Normalize `DB_CONNECTION=pgsql` → `"pgsql"` connection registration (and also ensure `"postgres"` works seamlessly).
       - When `config.database.connections` does **not** already have the default connection (i.e. `DATABASE_URL` was not set) and `DB_CONNECTION` is `"pgsql"` or `"postgres"` and `DB_HOST` is non-empty, build a `PostgresOptions`-backed `ConnectionConfig` from `DB_HOST`, `DB_PORT` (default `5432`), `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD`, and `DB_SSLMODE` (defaulting to `SslMode::Require` when `config.app.laravel_cloud` is `true`, otherwise `SslMode::Prefer`).
       - Honor optional `STOKE_DB_STATEMENT_CACHE_CAPACITY` / `DB_STATEMENT_CACHE_CAPACITY` (setting `PostgresOptions::statement_cache_capacity`, critical when users point at Neon/PgBouncer transaction poolers where prepared statements must be disabled via `0`).
       - Re-apply `config.database.apply_env(env)` for pool tuning (`DB_MAX_CONNECTIONS`, `DB_STICKY`, etc.).
  3. **Introduce `ResolvedStorageTopology` in `src/compat/cloud.rs` and wire into `AppState` & `StokeSecurityHeaders`:**
     - Inspect `config.filesystems` (already populated by `laravel-rust`'s `Filesystems::from_env` from `LARAVEL_CLOUD_DISK_CONFIG` + `FILESYSTEM_DISK` + `S3Disk::from_env`) alongside `stoke_config.storage`:
       - **Media disk resolution priority:**
         1. If `config/stoke.yaml` explicitly defines a non-local `default_disk` (`driver: s3` or new `driver: laravel_cloud`), use `LaravelStorageDisk` for that disk name.
         2. Else if `config.filesystems.disks` contains a `DiskConfig::LaravelCloud(cloud_disk)` matching `config.filesystems.default` (or an explicit `STOKE_MEDIA_DISK` / first public `LaravelCloudDisk` with `public_url.is_some()`, falling back to `default` if all are private), automatically select `LaravelStorageDisk` targeting that Laravel Cloud disk — **zero `config/stoke.yaml` edits required**!
         3. Else if `STOKE_STORAGE_DISK=s3` (or `FILESYSTEM_DISK=s3`) and `AWS_BUCKET` is non-empty, register/select the `s3` disk from `S3Disk::from_env` (also falling back to `AWS_ENDPOINT_URL` and `AWS_REGION` if `AWS_ENDPOINT` / `AWS_DEFAULT_REGION` are unset).
         4. Otherwise fall back to existing `LocalFsDisk` (`storage/app/public/assets`).
       - **Private form uploads disk resolution priority (consumed by Wave 2):**
         1. Explicit `STOKE_FORMS_UPLOAD_DISK` (or `storage.private_uploads_disk` in `config/stoke.yaml`) — **fail closed at boot if the named disk is public** (`visibility != "private"` or `LaravelCloudDisk.public_url.is_some()`).
         2. Else if `config.filesystems.disks` contains a **private** `DiskConfig::LaravelCloud` (`public_url.is_none()`), auto-select it with prefix `_private/form-uploads/` (or `form-uploads/`).
         3. Else if `config.app.laravel_cloud` is `false`, use `LocalFsDisk` rooted at `storage/app/private/form-uploads` with `0o600` private permissions.
         4. Else (`config.app.laravel_cloud == true` with **no** private disk attached): mark `private_uploads_disk` as `UnavailableOnEphemeralCloud` so `storage_mode: private` uploads fail closed with an actionable configuration diagnostic instead of silently writing PII to a public bucket or ephemeral disk!
       - **Public URL & CSP alignment:**
         - Populate `raw_url_prefix` from `LaravelCloudDisk::public_url` (when present) or S3 `public_url` or local `/assets`.
         - Feed any remote media origin (`https://...` from `LaravelCloudDisk::public_url` or S3 `url`) into `StokeSecurityHeaders` so Control Panel CSP `img-src` and `media-src` permit rendering asset thumbnails and audio/video previews hosted on Cloudflare R2 / Laravel Cloud Object Storage without CSP violations!
     - Store `storage_topology: Arc<ResolvedStorageTopology>` on `AppState` and simplify `AppState::uses_remote_storage()` to read `self.storage_topology.media_is_remote`.
     - Ensure `StokeCoreProvider::boot` attaches `Context` to `AppState` whenever `media_is_remote || private_uploads_is_remote`.
  4. **Support `storage.disks[].driver: "laravel_cloud"` and optional `storage.private_uploads_disk` in `crates/stoke-core/src/config.rs`** (with `STOKE_STORAGE_DISK` and `STOKE_FORMS_UPLOAD_DISK` env overrides and strict validation).
- **Verification:**
  - `cargo test --test cloud_boot` verifying:
    1. Split Postgres env vars (`DB_CONNECTION=pgsql`, `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD`) synthesize a valid Postgres `ConnectionConfig` with `SslMode::Require` on `LARAVEL_CLOUD=1`.
    2. Explicit `DATABASE_URL` takes precedence over split `DB_*` vars.
    3. `LARAVEL_CLOUD_DISK_CONFIG` JSON auto-wires a public `LaravelCloudDisk` for media (including CSP `img-src` / `media-src` origin) and a separate private `LaravelCloudDisk` (`public_url: None`) for private form uploads without editing `config/stoke.yaml`.
    4. Fail-closed: pointing `STOKE_FORMS_UPLOAD_DISK` at a public disk fails validation at boot; `LARAVEL_CLOUD=1` with only a public bucket never leaks private form uploads into the public bucket.
    5. Local default sites without Cloud env vars behave 100% identically to `v0.4.4`.

#### - [x] `T12.2` — Align `config.app.laravel_cloud` Proxy/Host Trust, IPv6 Bind Diagnostics & Lazy FTS5 Boot
- **Depends on:** `T12.1`
- **Files:**
  - `src/app.rs`
  - `src/http/middleware/trailing_slash.rs`
  - `src/console/upgrade/checks.rs`
  - `src/console/serve.rs`
  - `tests/integration/cloud_boot.rs`
- **Steps:**
  1. **Honor `config.app.laravel_cloud` in `TrustHosts` (`src/app.rs`):**
     - In `compute_multi_site_trusted_hosts`: when `config.app.laravel_cloud` is `true` and the user has **not** explicitly locked down hosts, do **not** call `middleware.trust_hosts(...)` (or merge with Cloud's routing expectations) — wait: verify whether `laravel-rust`'s `TrustHosts` trusts all Cloud-routed hosts when `trust_hosts` is NOT overridden, AND verify how multi-site domain matching works. Document exact behavior: on `LARAVEL_CLOUD=1`, Laravel Cloud's ingress router already enforces host allowlisting (`app.laravel_cloud == true` trusts routed hosts unless overridden), so skipping `middleware.trust_hosts(...)` when `config.app.laravel_cloud == true` prevents breaking `*.laravel.cloud` preview/vanity domains before a custom domain is attached!
  2. **Honor `config.app.laravel_cloud` in `TrailingSlashLayerState` (`src/http/middleware/trailing_slash.rs`):**
     - When `cfg.app.laravel_cloud` is `true` and `STOKE_TRUSTED_PROXIES` is unset: trust proxy `X-Forwarded-Host` (mirroring `laravel-rust`'s native Cloud LB proxy trust) and allow routed hosts (matching `TrustHosts` on Cloud) so canonical trailing-slash `301` redirects work seamlessly on `*.laravel.cloud` and custom domains.
     - **Cleanup:** Remove the duplicated `std::env::var("STOKE_TRUSTED_PROXIES")` / `STOKE_TRUSTED_FORWARDED_HEADERS` fallback reads in `TrailingSlashLayerState::from_state` (`src/http/middleware/trailing_slash.rs:81-112`) and read solely from `AppState::trusted_proxy_settings()` + `app_config.app.laravel_cloud`.
  3. **Fix false-positive `STOKE_TRUSTED_PROXIES` check in `src/console/upgrade/checks.rs`:**
     - Skip the "`APP_URL` uses `https://` while `STOKE_TRUSTED_PROXIES` is unset" warning when `LARAVEL_CLOUD=1` is present in the environment (since `laravel-rust` natively trusts Cloud's LBs).
  4. **Gate FTS5 pre-warming strictly to `is_serve` (`src/app.rs:633`):**
     - Move `state.search_index().await` inside `if is_serve { ... }` so `stoke migrate`, `stoke queue:work`, `stoke schedule:run`, and `stoke forms:prune` don't allocate a temp SQLite WAL file and index the entire content graph on boot (callers that need search still hydrate lazily on first `state.search_index().await`).
  5. **Verify `stoke serve` IPv6 formatting & `PORT` behavior (`src/console/serve.rs`):**
     - Confirm bare `stoke serve` binds `app.config().server.host` (`::` on `LARAVEL_CLOUD=1`) and `app.config().server.port` (`PORT` on `LARAVEL_CLOUD=1`). Add a unit/integration test asserting `Server::from_env` with `LARAVEL_CLOUD=1` + `PORT=8080` resolves `("::", 8080)`.
- **Verification:**
  - `cargo test --test cloud_boot --test security_suite`
  - `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`

---

### Wave 2 — Object-Storage Private Form Uploads (`StokeDisk`) & `FormUploadService` Cleanup

#### - [x] `T12.3` — Refactor `FormUploadService` onto `Arc<dyn StokeDisk>` with `0o600` Local Parity & Private-Bucket Fail-Closed Guard
- **Depends on:** `T12.1`
- **Files:**
  - `src/compat/storage.rs`
  - `src/services/form_uploads.rs`
  - `tests/integration/form_submissions_store.rs`
  - `tests/integration/form_connect.rs`
  - `tests/integration/cp_form_submissions.rs`
- **Steps:**
  1. **Add private-permission mode to `LocalFsDisk` (`src/compat/storage.rs`):**
     - Add `private_permissions: bool` (builder `.with_private_permissions(true)`) to `LocalFsDisk`.
     - When `true`, `LocalFsDisk::put` writes via `stoke_core::fs::atomic_write_bytes_private` (`0o600` on Unix) instead of default atomic write, preserving `R11.1 §5.3` owner-only security invariants identically.
  2. **Refactor `FormUploadService` (`src/services/form_uploads.rs`) to wrap an `UploadStorageBackend`:**
     - ```rust
       pub enum FormUploadBackend {
           /// Local (`LocalFsDisk` with `0o600` private permissions) or remote private (`LaravelStorageDisk` / `S3Disk` / private `LaravelCloudDisk`).
           Disk {
               disk: Arc<dyn StokeDisk>,
               key_prefix: String, // "" for dedicated local root; "_private/form-uploads/" for shared private bucket
               is_remote: bool,
           },
           /// Fail-closed state on ephemeral cloud when no private bucket is attached.
           UnconfiguredPrivateCloud,
       }
       ```
     - Keep `FormUploadService::new(workspace_root)` as a thin convenience constructor for unit tests (creating a `LocalFsDisk` rooted at `storage/app/private/form-uploads` with `.with_private_permissions(true)`), and add `FormUploadService::from_backend(backend)`.
     - Route `store_upload`, `read_upload_bytes`, and `remove_physical_file_only` through `StokeDisk::{put, get_bytes, delete}`:
       - Keep **all** existing validation untouched: `validate_form_handle`, `sanitize_original_filename`, `sniff_safe_upload_mime`, OOXML ZIP central directory inspection, executable/HTML/SVG/script rejection, `allowed_extensions`, `allowed_mimes`, MIME-derived storage extension, SHA-256 hashing, and `max_bytes` enforcement (via `disk.get_bytes(&key, max_bytes)`).
       - Keep `stored_path` in SQL relative (`{form}/{YYYY-MM}/{file_id}.{ext}` or `_ephemeral/{file_id}.{ext}`) — apply `key_prefix` strictly inside the backend adapter so DB records stay portable and traversal-validated (`stoke_media::normalize_asset_rel_path` / strict relative segment validator rejecting `..`, leading `/`, `\`, NUL, and control chars).
       - On `UnconfiguredPrivateCloud`:
         - Reject `FormUploadStorageMode::Private` fail-closed with a new `FormUploadError::PrivateStorageUnavailable` (mapped to `503` / clear operator log instructing to attach a private Object Storage bucket on Laravel Cloud).
         - For `FormUploadStorageMode::EphemeralEmailOnly`: reject cleanly when `QUEUE_CONNECTION != sync` (because a separate worker container cannot read ephemeral local disk), or allow only if a private disk is configured.
       - On DB insert failure after `disk.put`, roll back via `disk.delete(&key)` (matching previous `fs::remove_file` rollback).
     - **Cleanup inside `src/services/form_uploads.rs`:** Delete duplicated raw `fs::File` / `SafePath` read/write/delete `spawn_blocking` blocks (`resolve_stored_file_sync`, `ensure_private_root_sync` file I/O) now handled cleanly by `StokeDisk` (`LocalFsDisk` / `LaravelStorageDisk`).
- **Verification:**
  - Add tests using `laravel::storage::fake("private_cloud")` (and a mock `StokeDisk`) proving:
    1. `store_upload` → `read_upload_bytes` → `delete_upload_file` works end-to-end across a remote `LaravelStorageDisk` (including `DeliverFormEmailJob` attachment reading and `ephemeral_email_only` cleanup!).
    2. Local `LocalFsDisk` backend still creates `0o600` files on Unix and rejects `..`/symlink escapes.
    3. `UnconfiguredPrivateCloud` fails closed on private uploads without touching disk or public buckets.

#### - [x] `T12.4` — Mount `Arc<FormUploadService>` on `AppState` and Eliminate 15+ Ad-Hoc Instantiations
- **Depends on:** `T12.3`
- **Files:**
  - `src/state.rs`
  - `src/http/handlers/forms/mod.rs`
  - `src/http/handlers/cp/form_submissions/downloads.rs`
  - `src/jobs/deliver_form_connect.rs`
  - `src/services/form_connect.rs`
  - `src/services/form_submissions/repository.rs`
  - `src/services/form_submissions/prune.rs`
  - `src/console/forms.rs`
  - `src/console/prune.rs`
- **Steps:**
  1. Add `pub form_uploads: Arc<FormUploadService>` to `AppState` (constructed once from `ResolvedStorageTopology`).
  2. Replace all 15+ ad-hoc `FormUploadService::new(state.root_dir.as_ref())` / `FormUploadService::new(workspace_root)` calls with `&state.form_uploads` (updating helper signatures in `form_submissions/repository.rs` and `form_submissions/prune.rs` to accept `&FormUploadService` instead of `&Path`).
  3. Verify `stoke forms:prune` and `stoke maintenance:prune` resolve `AppState` so pruning sweeps remote private S3/R2 buckets as well as local disk!
- **Verification:**
  - `grep -rn "FormUploadService::new" src/` returns only `AppState` construction and unit tests.
  - `cargo test --test form_submissions_store --test public_forms --test form_connect --test cp_form_submissions --test security_suite`
  - `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`

---

### Wave 3 — Pure-HTTPS GitHub Git Data API Transport & Stateless Mutation Durability

#### - [x] `T12.5` — Add `git.transport` (`auto | local_cli | github_api`) and `git.repository` (`owner/repo`) to `StokeConfig`
- **Depends on:** Wave 1
- **Files:**
  - `crates/stoke-core/src/config.rs`
  - `.env.example`
- **Steps:**
  1. Add `GitTransport` enum (`Auto` [default], `LocalCli`, `GithubApi`) with `#[serde(rename_all = "snake_case")]`, `as_str()`, and strict parser (`STOKE_GIT_TRANSPORT`).
  2. Add `transport: GitTransport` (default `Auto`) and `repository: Option<String>` (`STOKE_GIT_REPOSITORY`, format `owner/repo`) to `GitConfig`, preserving full backward compatibility with existing `config/stoke.yaml` files (`#[serde(default)]` + updated `GIT_KEYS` allowlist for raw YAML validation).
  3. Enforce fail-closed config validation rules in `StokeConfig::validate_all()`:
     - If `git.repository` is `Some(slug)`: validate strict `owner/repo` syntax (alphanumeric, `-`, `_`, `.`; no `..`, no scheme/userinfo/query/fragment, no leading `-`, max 200 chars).
     - If `git.transport == GitTransport::GithubApi`:
       - Require `git.repository.is_some()` when `git.enabled == true`.
       - Reject `git.auth.method == GitAuthMethod::SshDeployKey` with a clear actionable error (*"SSH deploy keys cannot be used with `git.transport: github_api`; use `github_app` or `pat`"*).
  4. Document `STOKE_GIT_TRANSPORT` and `STOKE_GIT_REPOSITORY` in `.env.example`.
- **Verification:**
  - Unit tests in `crates/stoke-core/src/config.rs` covering YAML round-trip, env overrides, `owner/repo` injection rejection, and `github_api` + `ssh_deploy_key` fail-closed validation.

#### - [x] `T12.6` — Implement Atomic Multi-File GitHub Git Data API Backend in `crates/stoke-git`
- **Depends on:** `T12.5`
- **Files:**
  - `crates/stoke-git/src/github.rs`
  - `crates/stoke-git/src/github_api_sync.rs` *(new)*
  - `crates/stoke-git/src/remote.rs`
  - `crates/stoke-git/src/lib.rs`
- **Steps:**
  1. **Extend `GitHubClient` (`crates/stoke-git/src/github.rs`)** reusing its existing SSRF-safe, DNS-pinned HTTP client, redirect blocking (`Policy::none()`), response size bounds, and secret-redacted error classifier:
     - `get_ref(&self, token, repo, branch) -> Result<Option<String>, GitRemoteError>` (`GET /repos/{owner}/{repo}/git/ref/heads/{branch}`, mapping `404` → `Ok(None)`).
     - `create_ref(&self, token, repo, branch, sha) -> Result<(), GitRemoteError>` (`POST /repos/{owner}/{repo}/git/refs`).
     - `update_ref_fast_forward(&self, token, repo, branch, sha) -> Result<(), GitRemoteError>` (`PATCH /repos/{owner}/{repo}/git/refs/heads/{branch}` with **`"force": false` hardcoded**; maps `422` non-fast-forward to `GitRemoteError::NonFastForward` and `422`/`403` rule rejection to `GitRemoteError::ProtectedBranch`).
     - `get_commit(&self, token, repo, sha) -> Result<GitHubCommitObject, GitRemoteError>` (`GET /repos/{owner}/{repo}/git/commits/{sha}` → `tree.sha`, `parents`, `message`, `author`).
     - `get_tree_recursive(&self, token, repo, tree_sha) -> Result<GitHubTreeResponse, GitRemoteError>` (`GET /repos/{owner}/{repo}/git/trees/{tree_sha}?recursive=1`; increase response limit safely to 8 MiB for large sites and handle `truncated: true` via targeted `GET /repos/{owner}/{repo}/contents/{path}?ref={sha}` fallback for delete existence checks).
     - `create_blob_base64(&self, token, repo, bytes: &[u8]) -> Result<String, GitRemoteError>` (`POST /repos/{owner}/{repo}/git/blobs`, base64-encoded, bounded by `MAX_API_BLOB_BYTES = 10 MiB` fail-closed).
     - `create_tree(&self, token, repo, base_tree_sha, entries: &[GitHubTreeEntryInput]) -> Result<String, GitRemoteError>` (`POST /repos/{owner}/{repo}/git/trees`).
     - `create_commit(&self, token, repo, message, tree_sha, parents: &[String], author: &GitAuthor, committer: Option<&GitAuthor>) -> Result<String, GitRemoteError>` (`POST /repos/{owner}/{repo}/git/commits`).
     - `compare_changed_files(&self, token, repo, base, head) -> Result<Vec<String>, GitRemoteError>` (`GET /repos/{owner}/{repo}/compare/{base}...{head}` — used for disjoint-path safe retry on `422` non-fast-forward!).
     - `list_commits(&self, token, repo, branch, limit) -> Result<Vec<CommitRecord>, GitRemoteError>` (`GET /repos/{owner}/{repo}/commits?sha={branch}&per_page={limit}` — powers `/cp/git` commit history when `.git` is absent!).
  2. **Implement `crates/stoke-git/src/github_api_sync.rs`:**
     - Define `ApiFileMutation`:
       ```rust
       pub enum ApiFileChange {
           Upsert { bytes: Vec<u8> },
           Delete,
       }
       pub struct ApiFileMutation {
           pub path: String,
           pub change: ApiFileChange,
       }
       ```
     - Re-validate every mutation path against `validate_allowlisted_path_with_media` (never trust caller or SQL rows blindly!).
     - Deduplicate/coalesce multiple mutations to the same path (last write wins).
     - Compute standard Git blob SHA-1 (`sha1("blob <len>\0<bytes>")` — wait: check if `sha1` crate or `gix` hash helper is already in `crates/stoke-git`! Use `gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)` — **zero new crates!**) to skip uploading unchanged blobs when the remote tree already has that exact OID!
     - Filter `Delete` entries strictly to paths verified present in remote `base_tree` so GitHub never rejects with `422` on non-existent deletions.
     - If effective tree entries are empty (all changes are no-ops or delete-of-absent), return `PushOutcome::UpToDate` without creating an empty commit.
     - Support both `GitPushMode::Direct` and `GitPushMode::PullRequest` (if `pr_branch` does not exist yet on remote, branch it from `git.branch` tip via `create_ref`, commit onto `pr_branch`, and call `GitHubClient::create_or_update_pull_request`).
     - Handle `422` non-fast-forward according to `GitConflictStrategy`:
       - `FailFast` → `Err(GitRemoteError::NonFastForward { .. })`.
       - `RebaseOrFail` → up to 2 retries: fetch updated tip, call `compare_changed_files(prev_tip, new_tip)`, if any concurrent remote path overlaps our mutated paths return `Err(GitRemoteError::RebaseConflict { files })`; otherwise rebuild tree & commit on `new_tip` and retry `update_ref_fast_forward`.
       - `RebaseThenPr` → same disjoint retry; on path conflict (or retry exhaustion), create `<pr_branch_prefix>conflict-<ulid>` from `prev_tip` with the CMS commit and open a conflict PR listing the overlapping files, returning `PushOutcome::ConflictPullRequestCreated { .. }`.
     - Implement API-mode `test_remote_connection_api(opts)` (calling existing `GitHubClient::test_connection`, requiring `can_push == true` and zero local `.git` dependency) and API-mode `summary_api` (returning branch, latest commit timestamp/author, `is_repo: false`, `transport: "github_api"`).
  3. **Add `resolve_effective_transport(root: &Path, git_cfg: &GitConfig) -> EffectiveGitTransport`:**
     - `GitTransport::LocalCli` → `LocalCli`
     - `GitTransport::GithubApi` → `GithubApi`
     - `GitTransport::Auto` → `LocalCli` if `open_repo_exact(root).is_ok()`, else `GithubApi` if `git_cfg.repository.is_some()`, else `LocalCli` (gracefully reporting not a Git repo).
- **Verification:**
  - Comprehensive unit tests in `crates/stoke-git/src/github_api_sync.rs` with a local mocked Axum/HTTP GitHub API server covering:
    1. Multi-file upsert + delete in one atomic commit (verifying `force: false`, `author`, `committer`, `Co-authored-by:`).
    2. Delete of a non-existent remote path is skipped cleanly (zero 422).
    3. Unchanged file content skips blob upload and avoids empty commits (`UpToDate`).
    4. `push_mode: pull_request` creates missing `pr_branch` and opens/updates PR.
    5. Concurrent remote push touching a *different* file auto-replays cleanly under `rebase_or_fail` / `rebase_then_pr`.
    6. Concurrent remote push touching the *same* file triggers `RebaseConflict` (`rebase_or_fail`) or opens a conflict PR (`rebase_then_pr`) with zero force-push.
    7. Path traversal / non-allowlisted path (`.env`, `storage/stoke.sqlite`) is rejected fail-closed before any HTTP call.
    8. Secrets are redacted from every error path.

#### - [x] `T12.7` — Persist Stateless Mutation Payloads in `git_pending_mutations` & Wire `GithubApi` into `GitAutomationService`
- **Depends on:** `T12.3`, `T12.6`
- **Files:**
  - `database/migrations/2027_01_01_000019_add_git_mutation_payloads.rs` *(new)*
  - `src/models/git_pending_mutation.rs`
  - `src/services/git_automation.rs`
  - `src/app.rs`
  - `src/console/git.rs`
  - `tests/integration/git_automation.rs`
- **Steps:**
  1. **Forward-only additive migration `2027_01_01_000019_add_git_mutation_payloads.rs`:**
     - Idempotent (`has_column` guards across SQLite & Postgres) adding nullable columns to `git_pending_mutations`:
       - `operation TEXT` (`"upsert"` | `"delete"`, nullable for backward compatibility with existing rows)
       - `content_base64 TEXT` (inline base64 snapshot for text/small files up to `512 KiB`)
       - `content_storage_key TEXT` (optional private `StokeDisk` staging key for payloads between `512 KiB` and `10 MiB`, cleaned up after commit)
       - `content_sha256 TEXT` (hex SHA-256 integrity check)
     - Update `src/models/git_pending_mutation.rs` accordingly.
  2. **Capture durable file snapshots at write time in `GitAutomationService::enqueue_auto_mutation`:**
     - Whenever effective transport is `GithubApi` (or `config.app.laravel_cloud == true`), for each allowlisted `path`:
       - Resolve via `SafePath::resolve(state.root(), path)` on `spawn_blocking`.
       - If file exists on disk: read bytes (capped at `10 MiB`), compute SHA-256; if `<= 512 KiB`, store base64 inline in `content_base64`; if `> 512 KiB`, stage on private `StokeDisk` (if available) under `_private/git-staging/{ulid}` and store key in `content_storage_key`. Set `operation = Some("upsert")`.
       - If file does not exist on disk (deleted entry/blueprint/global/nav/form): set `operation = Some("delete")`.
     - **Why this matters:** Even if a Laravel Cloud web pod restarts 2 seconds after returning HTTP 200 to an editor, or a completely separate worker pod picks up `GitSyncJob` 60 seconds later, the exact mutated file bytes live durably in Postgres and commit cleanly to GitHub!
  3. **Dispatch `execute_sync_run` cleanly by `EffectiveGitTransport`:**
     - `LocalCli`: existing `gix` + `git` CLI flow unchanged.
     - `GithubApi`:
       - Build `ApiFileMutation` list directly from the claimed `git_pending_mutations` rows (latest row per path wins; verify `content_sha256` before upload; fall back to local disk read only if a legacy row has `operation: None`).
       - Execute `sync_via_github_api(...)` via `crates/stoke-git/src/github_api_sync.rs`.
       - Delete claimed rows + any staged `content_storage_key` blobs strictly on success (or release on retryable transient error; drop non-retryable poison rows identically to `LocalCli`).
     - Update `GitAutomationService::test_remote_connection` and `stoke git:status` / `stoke git:sync` / `stoke git:push` (`src/console/git.rs`) to work cleanly in `GithubApi` mode without `.git`.
  4. **Cleanup in `src/app.rs:693-700`:**
     - Stop unconditionally spawning `spawn_in_process_git_worker` on every `stoke serve`! Only spawn it when `is_sync_queue_connection()` AND `config.git.queue.in_process_fallback` is `true` (eliminates an idle background task + channel on every database/cloud-queue server).
- **Verification:**
  - Integration tests in `tests/integration/git_automation.rs` (no `.git` directory in test workspace!):
    1. Enqueue entry create → edit → delete burst across separate `AppState` instances (simulating isolated web + worker pods where the worker pod does NOT have the edited file on its disk!) → assert `GitSyncJob` commits exact final bytes to mocked GitHub API.
    2. Verify `push_mode: pull_request`, `rebase_then_pr` conflict recovery, and `test_remote_connection` all pass with zero `.git` directory and zero `git` binary calls.
  - `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`

---

### Wave 4 — Single-Container Supervised Worker (`stoke serve --worker`) & Supervisor Cleanup

#### - [x] `T12.8` — Extract Shared Child-Process Supervisor (`src/console/supervisor.rs`) & Refactor `stoke dev`
- **Depends on:** None (can run in parallel with Wave 2/3, logically ordered as Wave 4)
- **Files:**
  - `src/console/supervisor.rs` *(new)*
  - `src/console/mod.rs`
  - `src/console/dev.rs`
- **Steps:**
  1. Extract reusable child-process supervision primitives into `src/console/supervisor.rs`:
     - `SupervisedChildSpec` (label, program, args, env, inherit vs prefixed pipe logging, restart policy with exponential backoff `1s → 2s → 4s → 8s → 30s` capped, rapid-crash circuit breaker: if child exits non-zero within `3s` of start `>= 5` consecutive times, stop restarting and log fatal diagnostic instead of hot-looping).
     - `ChildSupervisor` with `CancellationToken` / shutdown channel: spawns children with `kill_on_drop(true)`, forwards `SIGTERM` cleanly on Unix (`libc::kill(pid, SIGTERM)` — `libc` is already in `Cargo.toml`!) during graceful shutdown, and waits up to the configured grace deadline before `SIGKILL`.
  2. Refactor `src/console/dev.rs` child process management to reuse `src/console/supervisor.rs` (cleanup: removes duplicated stdout/stderr piping and Unix signal teardown logic).
- **Verification:**
  - Unit tests in `src/console/supervisor.rs` verifying crash backoff restart, rapid-startup circuit breaker, and graceful `SIGTERM` shutdown within deadline.
  - Existing `stoke dev` tests pass unchanged.

#### - [x] `T12.9` — Add `stoke serve --worker` (`STOKE_EMBEDDED_WORKER`) & Embedded Scheduler Support
- **Depends on:** `T12.2`, `T12.8`
- **Files:**
  - `src/console/serve.rs`
  - `src/services/git_automation.rs`
  - `src/console/upgrade/checks.rs`
  - `tests/integration/serve_worker.rs` *(new)*
- **Steps:**
  1. Extend `ServeCommand` (`src/console/serve.rs`) with:
     - `--worker` (bool, also enabled via `STOKE_EMBEDDED_WORKER=true|1`) — supervises `stoke queue:work --queue=<queues>` inside the same container.
     - `--worker-queues <LIST>` (env `STOKE_WORKER_QUEUES`, default `"default,workflows,webhooks,mail,ai,git"`).
     - `--scheduler` / `--no-scheduler` (env `STOKE_EMBEDDED_SCHEDULER`, defaults to `true` when `--worker` is active, `false` otherwise) — supervises `stoke schedule:work` for daily `maintenance:prune` + `workflow:recover`.
  2. **Smart connection guard:**
     - If `QUEUE_CONNECTION` is `"sync"` or `"discard"`, log a concise info/warn note and skip spawning `queue:work` (because `laravel-rust`'s `queue:work` exits with an error on `sync`/`discard`).
     - Pass `STOKE_NO_UPDATE_NOTIFIER=1` and `STOKE_EMBEDDED_WORKER=0` to child processes so children never recurse or spawn update checks!
  3. **Coordinated graceful shutdown (Kubernetes / Laravel Cloud 30s SIGTERM budget):**
     - On `SIGTERM` / `SIGINT`, simultaneously initiate HTTP server graceful drain AND send `SIGTERM` to supervised worker/scheduler children, waiting up to `server.shutdown_timeout` (defaulting safely below Kubernetes' 30s grace period) for both to finish cleanly.
  4. **Update worker health & upgrade diagnostics:**
     - Update `check_git_worker_health` (`src/services/git_automation.rs`) to also recognize `QUEUE_CONNECTION=cloud` (Laravel Cloud Managed Queues) and mention `stoke serve --worker` alongside standalone `stoke queue:work` in remediation hints.
     - Update `src/console/upgrade/checks.rs` to treat `STOKE_EMBEDDED_WORKER=true` / `serve --worker` cleanly.
  5. **Soft-deprecate `git.queue.in_process_fallback`:**
     - Keep YAML deserialization & runtime behavior intact for existing sites, but log a one-time deprecation note if enabled alongside `--worker` and document `stoke serve --worker` as the replacement that drains *all* queues (`default`, `workflows`, `webhooks`, `mail`, `ai`, `git`).
- **Verification:**
  - `cargo test --test serve_worker` verifying `--worker` flag & `STOKE_EMBEDDED_WORKER=true` parsing, child non-recursion guard, `sync` queue skip, and coordinated shutdown.
  - `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`

---

### Wave 5 — CP Git Transport UI, One-Click Laravel Cloud Starter Template, Binary Installer & Docs

#### - [x] `T12.10` — Expose `transport` & `repository` in `/cp/settings/git` and Support API-Only Mode in `/cp/git`
- **Depends on:** `T12.5`, `T12.6`, `T12.7`
- **Paraframe Reference:** Reuses existing approved frames `frame:9ul5skf7tl` (Settings: Git), `frame:up1fxjped7` (Git: changes), and `frame:90bfqweucb` (Git: push & sync activity). No new screens/modals/drawers.
- **Files:**
  - `src/http/handlers/cp/git.rs`
  - `src/http/handlers/cp/settings.rs`
  - `resources/js/types/git.ts`
  - `resources/js/pages/Settings/Git.tsx`
  - `resources/js/pages/Git/Index.tsx` (or relevant Git page components under `resources/js/pages/Git/`)
  - `resources/js/test/wave4GitPushAndSettings.test.tsx`
  - `tests/integration/cp_git_push.rs`
- **Steps:**
  1. **Extend CP wire DTOs (`src/http/handlers/cp/git.rs`, `settings.rs`):**
     - Add `transport: String`, `resolvedTransport: String`, and `repository: Option<String>` to `GitPushConfigDto` and `GitSummaryDto`.
     - Update `UpdateGitSettingsPayload` / `GitSettingsPatch` / Precognition validation in `PUT /cp/settings/git` to accept `transport` (`auto` | `local_cli` | `github_api`) and `repository` (`Option<String>`), checking `STOKE_GIT_TRANSPORT` and `STOKE_GIT_REPOSITORY` in `env_overrides`.
     - When `resolvedTransport == "github_api"`:
       - `GET /cp/git` renders pending SQL `git_pending_mutations` as the pending changes list, fetches recent commits via `GitHubClient::list_commits` (deferred prop), and enables **Push / Sync now** and **Test connection** even though `.git` is absent (`is_repo: false`).
       - `POST /cp/git/commit` and `POST /cp/git/push` dispatch through `GitAutomationService` (`GithubApi` mode) instead of failing with `NotARepository`.
  2. **Update `resources/js/pages/Settings/Git.tsx` & `resources/js/types/git.ts`:**
     - Add **Transport** `<NativeSelect>` (`Auto (local Git or GitHub API)`, `Local Git CLI`, `GitHub API (Cloud / Serverless)`) and **GitHub Repository (`owner/repo`)** `<Input>` (visible when `transport !== 'local_cli'`), wired to existing `precognitiveValidate` and `buildDiffUpdatePayload`.
     - Disable/hide `SSH Deploy Key` option (with clear helper text) when `transport === 'github_api'`.
     - Update the `inProcessFallback` Advanced toggle helper copy to note that `stoke serve --worker` is preferred for single-container deployments.
  3. **Update `/cp/git` frontend page:**
     - When `summary.resolvedTransport === 'github_api'`, show a crisp `GitHub API` transport badge and render pending SQL mutations + Sync Activity + **Sync now** button instead of the "Initialize Git repository" empty state.
- **Verification:**
  - `cargo test --test cp_git_push`
  - `npm run typecheck && npm run test:coverage && npm run build` (verify coverage floors remain met or raised; never lower `vitest.config.ts`).

#### - [x] `T12.11` — One-Click Laravel Cloud Starter Scaffolding, Verified Prebuilt Binary Installer & Documentation Overhaul
- **Depends on:** Waves 1–4 (`T12.1`–`T12.9`)
- **Files:**
  - `crates/stoke-core/src/scaffold/templates.rs`
  - `crates/stoke-core/src/scaffold/mod.rs`
  - `crates/stoke-core/src/scaffold/upgrade.rs`
  - `src/console/new.rs`
  - `src/console/init.rs`
  - `docs/DEPLOYMENT.md`
  - `.env.example`
  - `README.md`
  - `.agents/skills/stoke-architecture/SKILL.md`
  - `tests/integration/stoke_init_test.rs`
  - `tests/integration/skills_consistency.rs`
- **Steps:**
  1. **Add `--deploy laravel-cloud` option to `stoke new` and `stoke init` (and ship canonical installer template):**
     - Generates **`scripts/install-stoke.sh`** (POSIX `sh`, `set -eu`, zero external tools beyond `curl`/`tar`/`sha256sum` or `shasum`):
       - Parses pinned `version:` under `stoke:` from `stoke.lock` (fail-closed if missing or malformed semver).
       - Detects Linux arch (`aarch64`/`arm64` → `aarch64-unknown-linux-gnu`; `x86_64` → `x86_64-unknown-linux-gnu`).
       - Checks if `./bin/stoke --version` already matches the pinned version (fast no-op cache hit on repeat builds!).
       - Downloads `stoke-v${VERSION}-${TARGET}.tar.gz` and `SHA256SUMS.txt` from `https://github.com/reachweb/stoke/releases/download/v${VERSION}/` (overridable via `STOKE_RELEASE_BASE_URL` for mirrors/tests).
       - Verifies SHA-256 digest before extracting strictly `stoke-v${VERSION}-${TARGET}/stoke` to `./bin/stoke` (`chmod 755`) and runs `./bin/stoke --version` smoke check.
     - Adds `"build:cloud": "sh scripts/install-stoke.sh && npm run build"` to scaffolded `package.json` (when Vite frontend is enabled; or `"build:cloud": "sh scripts/install-stoke.sh"` when no-frontend) so Laravel Cloud detects the Node runtime automatically, fetches the prebuilt `arm64` binary in ~2 seconds, and compiles site Tailwind/JS assets without installing Rust/`nasm`/`cmake`!
     - Generates **`docs/LARAVEL_CLOUD.md`** (or `.env.cloud.example` comments) inside the scaffolded site with the exact One-Click Laravel Cloud recipe:
       - **Build Command:** `npm ci && npm run build:cloud`
       - **Deploy Command:** `./bin/stoke migrate --force`
       - **Start Command:** `./bin/stoke serve --worker` *(no `--host 0.0.0.0`! Automatically binds IPv6 `::` + `$PORT` via `laravel-rust`)*
       - **Health Check Path:** `/up`
       - **Resources on Canvas:**
         1. **Laravel Serverless Postgres** (auto-scales compute to `$0` when idle; auto-injects DB env vars)
         2. **Laravel Cloud Object Storage** — Public bucket for media (auto-detected via `LARAVEL_CLOUD_DISK_CONFIG`) + optional Private bucket for private visitor form uploads
         3. *(Optional)* **Laravel Cloud Managed Reverb** (for live preview & co-editor presence) / **Managed Queues** (`QUEUE_CONNECTION=cloud`) / **Valkey** (`CACHE_STORE=redis`)
       - **Environment Variables:** `APP_ENV=production`, `APP_DEBUG=false`, `APP_KEY` (generated), `STOKE_GIT_ENABLED=true`, `STOKE_GIT_TRANSPORT=github_api`, `STOKE_GIT_REPOSITORY=owner/repo`, `STOKE_GIT_AUTO_COMMIT=true`, `STOKE_GIT_AUTO_PUSH=true`, `STOKE_GIT_AUTH_METHOD=github_app` (or `pat`) + GitHub secret env vars.
  2. **Fix and expand `docs/DEPLOYMENT.md` §4 ("Laravel Cloud & managed PaaS"):**
     - **CRITICAL FIX:** Remove `--host 0.0.0.0 --port ${PORT:-8000}` for Laravel Cloud and document bare `./bin/stoke serve --worker` (explaining Laravel Cloud's IPv6-only pod probes and `laravel-rust`'s native `LARAVEL_CLOUD=1` `::` + `PORT` binding).
     - Document `LaravelCloudDisk` auto-detection, Serverless Postgres scale-to-zero, private bucket requirement for PII form uploads, `git.transport: github_api`, and the one-click starter repo structure.
  3. **Sync embedded `.agents/skills/stoke-architecture/SKILL.md` and `README.md`** and verify `skills_consistency` tests pass.
- **Verification:**
  - Shell test for `scripts/install-stoke.sh` against a local fixture tarball + `SHA256SUMS.txt` (including tamper/bad-checksum fail-closed test and version-match cache-hit test).
  - `cargo test --test stoke_init_test --test skills_consistency`
  - Full workspace gate:
    - `cargo clippy --workspace --all-targets -- -D warnings`
    - `cargo test --workspace`
    - `npm run typecheck && npm run test:coverage && npm run build`
    - `cargo build --bin stoke && npm run test:e2e`

---

### Wave 6 *(Optional Scale-Out)* — Multi-Replica Coherence (`>= 2` Web Replicas)

> Waves 1–5 deliver a complete, production-ready One-Click Laravel Cloud install on a single Starter container (plus optional dedicated worker cluster). Implement Wave 6 to support horizontal autoscaling across `>= 2` web replicas with zero Live Preview or cache skew.

#### - [x] `T12.12` — Shared-Cache Backing for `PreviewStore` & Distributed `StaticHtmlCache` Invalidation Epochs
- **Depends on:** Wave 1
- **Files:**
  - `src/services/preview_store.rs`
  - `src/http/middleware/html_cache.rs`
  - `src/state.rs`
  - `tests/integration/live_preview.rs`
  - `tests/integration/content_api_and_cache.rs`
- **Steps:**
  1. When `CACHE_STORE` is shared (`redis` or `database`), mirror serialized `PreviewSnapshot` payloads (`stoke:preview:{token_id}`, TTL 30 min, preserving `owner_user_id` and `owner_session_hash` constant-time checks) in `laravel::cache` so an editor whose Live Preview iframe hits Replica B still loads the snapshot rendered on Replica A.
  2. Maintain a lightweight global/per-tag invalidation epoch counter in `laravel::cache` (`stoke:html_cache:epoch`, polled/checked cheaply with a short local memo TTL e.g. 2s or on Reverb event) so a publish on Replica A invalidates cached HTML on Replica B cleanly.
- **Verification:**
  - Integration tests simulating two independent `AppState` instances sharing a cache store verifying cross-replica preview reads and HTML cache invalidation.

#### - [x] `T12.13` — Signed GitHub Content-Sync Webhook & Boot Refresh (Zero-Rebuild Multi-Replica Content Sync)
- **Depends on:** `T12.6`, `T12.7`
- **Files:**
  - `crates/stoke-git/src/github_api_sync.rs`
  - `src/http/handlers/webhooks_inbound.rs` *(new)*
  - `src/routes/api.rs`
  - `docs/DEPLOYMENT.md`
  - `tests/integration/git_automation.rs`
- **Steps:**
  1. Add an opt-in, fail-closed `POST /api/v1/webhooks/github-content-sync` route gated on `STOKE_GIT_WEBHOOK_SECRET` (`X-Hub-Signature-256` constant-time HMAC-SHA256 verification, replay/size cap, branch filter matching `git.branch`).
  2. On verified push events (or optional `STOKE_GIT_SYNC_ON_BOOT=true`), fetch only the changed allowlisted flat files (`content/`, `blueprints/`, `fieldsets/`, `blocks/`, `templates/`, `config/stoke.yaml`) from GitHub API via `SafePath` + atomic write, triggering `ContentStore` reload + HTML cache invalidation without waiting for a full container rebuild.
- **Verification:**
  - Adversarial tests verifying invalid/missing HMAC signatures return `401/403`, non-allowlisted paths in webhook payloads are ignored, and valid push webhooks atomically update `ContentStore`.

---

## 4. Code Cleanup & Simplification Ledger

All cleanup items below are integrated directly into Waves 1–4 rather than left as follow-up tech debt:

| # | Current Debt / Duplication | Cleanup Action | Wave |
| :---: | :--- | :--- | :---: |
| **C1** | **`FormUploadService::new(...)` instantiated ad-hoc in 15+ locations** (`forms/mod.rs` ×7, `downloads.rs`, `deliver_form_connect.rs`, `form_connect.rs` ×2, `repository.rs` ×4, `prune.rs`) | Construct `Arc<FormUploadService>` once on `AppState` and pass `&FormUploadService` everywhere. | Wave 2 (`T12.4`) |
| **C2** | **Duplicated raw local-FS file I/O in `form_uploads.rs`** (`resolve_stored_file_sync`, `fs::File::open`, `fs::remove_file`, `spawn_blocking` boilerplate duplicating `LocalFsDisk`) | Reuse `StokeDisk` (`LocalFsDisk` with `.with_private_permissions(true)` `0o600` + `LaravelStorageDisk`), deleting duplicate file-I/O plumbing. | Wave 2 (`T12.3`) |
| **C3** | **Fragmented remote-storage detection across 4 modules** (`src/state.rs:1786`, `src/app.rs:215`, `src/http/middleware/security_headers.rs:118`, `src/console/assets.rs`) | Consolidate into a single boot-time `ResolvedStorageTopology` struct in `src/compat/cloud.rs` covering `LaravelCloudDisk`, `S3Disk`, `LocalFsDisk`, public URLs, and CSP origins. | Wave 1 (`T12.1`) |
| **C4** | **`src/app.rs` bloat (2,016 lines) with DB/S3/proxy env bridges inline** | Extract DB + storage + proxy env bridging into `src/compat/cloud.rs` (keeping `src/app.rs` focused on app wiring). | Wave 1 (`T12.1`) |
| **C5** | **Duplicated `STOKE_TRUSTED_PROXIES` / `STOKE_TRUSTED_FORWARDED_HEADERS` `std::env::var` fallback reads** in `src/http/middleware/trailing_slash.rs:81-112` | Read exclusively from `AppState::trusted_proxy_settings()` + `config.app.laravel_cloud`. | Wave 1 (`T12.2`) |
| **C6** | **Unnecessary FTS5 index pre-warming on non-HTTP CLI commands** (`src/app.rs:633` runs on `migrate`, `queue:work`, `schedule:run`, `forms:prune`) | Gate FTS5 pre-warming strictly to `is_serve`; other commands still hydrate lazily if `state.search_index().await` is called. Cuts worker RAM and cold-start latency. | Wave 1 (`T12.2`) |
| **C7** | **Always-spawned idle `spawn_in_process_git_worker` task on every `stoke serve`** (`src/app.rs:693-700`, even when `QUEUE_CONNECTION=database` and `in_process_fallback=false`) | Spawn only when `is_sync_queue_connection() && git.queue.in_process_fallback`; soft-deprecate `in_process_fallback` in favor of `stoke serve --worker`. | Wave 3 (`T12.7`) & Wave 4 (`T12.9`) |
| **C8** | **Duplicated child-process supervision logic** between `src/console/dev.rs` and new `stoke serve --worker` | Extract `src/console/supervisor.rs` shared by both `dev` and `serve --worker`. | Wave 4 (`T12.8`) |
| **C9** | **Stale Laravel Cloud guidance in `docs/DEPLOYMENT.md` §4** (`--host 0.0.0.0` breaks IPv6-only pods; misses `LaravelCloudDisk` & `github_api` transport) | Rewrite `docs/DEPLOYMENT.md` §4 with verified `laravel-rust v0.7.0` + Laravel Cloud commands. | Wave 5 (`T12.11`) |

---

## 5. Security & Fail-Closed Verification Checklist

Every wave review pass must explicitly verify:

1. **Zero Secret Leakage:** `STOKE_GIT_TOKEN`, `STOKE_GIT_GITHUB_APP_PRIVATE_KEY`, `DB_PASSWORD`, `DATABASE_URL`, `AWS_SECRET_ACCESS_KEY`, and `LARAVEL_CLOUD_DISK_CONFIG` credentials must never appear in `config/stoke.yaml`, `git_pending_mutations`, `git_sync_runs`, `audit_logs`, HTTP responses, or tracing logs.
2. **Strict Force-Push Ban:** `GitHubClient::update_ref_fast_forward` must hardcode `"force": false` with no escape hatch.
3. **Private Visitor Upload Isolation:** `FormUploadService` must fail closed if configured to store `storage_mode: private` files on any bucket with `public_url.is_some()` or `visibility != "private"`. Local fallback must retain `0o600` file mode.
4. **Path Allowlist & Traversal Defense:** `github_api_sync` must re-validate every path from `git_pending_mutations` against `validate_allowlisted_path_with_media` before uploading blobs or mutating trees — `.env`, `storage/stoke.sqlite`, and `storage/app/private/**` must never be committed.
5. **SSRF & DNS Pinning:** All new `GitHubClient` Git Data API methods must go through the existing SSRF-checked, DNS-pinned client with `redirect::Policy::none()` and bounded response sizes.
6. **Binary Installer Supply-Chain Integrity:** `scripts/install-stoke.sh` must fail closed if `stoke.lock` has no valid semver, if `SHA256SUMS.txt` download fails, if the tarball digest does not match, or if `./bin/stoke --version` fails.
7. **Transaction Retry Safety (`laravel-rust v0.5+`):** All new SQL inserts/updates (`git_pending_mutations` with payload snapshots) must remain wrapped in `db::transaction(...)`.

---

## 6. Definition of Done (Exit Criteria for `/goal`)

Waves 1–5 are complete when ALL of the following are true:
- [x] All tasks `T12.1` through `T12.11` are checked off `[x]` (plus Wave 6 scale-out tasks `T12.12`–`T12.13`).
- [x] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
- [x] `cargo test --workspace` passes 100% (including new `cloud_boot`, `serve_worker`, `github_api_sync`, S3/Cloud `form_uploads`, and `install-stoke.sh` tests).
- [x] `npm run typecheck && npm run test:coverage && npm run build` passes without lowering any coverage thresholds in `vitest.config.ts`.
- [x] `cargo build --bin stoke && npm run test:e2e` passes cleanly.
- [x] Code & security review pass completed for every wave (`§5` checklist verified with zero open P0/P1 findings).
- [x] `docs/DEPLOYMENT.md`, `.env.example`, `README.md`, and `.agents/skills/stoke-architecture/SKILL.md` reflect the verified Laravel Cloud one-click workflow.

---

## 7. Optional Paraframe Prompt (Only If Designing a Dedicated Cloud Status Card Later)

`T12.10` intentionally stays within already-approved Paraframe frames (`frame:9ul5skf7tl`, `frame:up1fxjped7`, `frame:90bfqweucb`) using existing `NativeSelect`, `Input`, and badge primitives. If you later want a dedicated **"Cloud Deployment & GitHub API Status"** card on `/cp/git`, pause and generate it first on Paraframe board **`Stoke`** (`board_id: 01ma4hp9c1xcnp1pqp8j3hbcac`):

> Design a compact status panel state inside the existing Stoke Control Panel **Git: push & sync activity** screen (`frame:90bfqweucb`, desktop `1440×900` + mobile `390×844`) for the **GitHub API (Serverless / Laravel Cloud)** transport mode where no local `.git` working tree exists. Follow the Stoke board Design Guide tokens (warm editorial light surface, Hairline borders, 14px Lucide icons, monochrome ink + subtle emerald/amber status pills). Show: (1) a `GitHub API` transport badge with target `fieldnotes/journal` repo + `main` (or `stoke/content` PR) branch, (2) a pending-sync queue list sourced from durable SQL mutations (showing 3 sample Fieldnotes Journal entries with author initials and "Upsert" / "Delete" pills, no local diff viewer), (3) the existing Sync Activity table and primary **Sync now** button, and (4) an amber warning banner variant when a conflict PR (`stoke/conflict-01J...`) was opened.
