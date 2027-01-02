# Deployment Guide

> **Framework status:** Stoke runs on `laravel-rust` `v0.7.0` (public beta). Run `cargo test --workspace` and test upgrades on staging before rolling out.

Stoke ships as a single Rust binary (`stoke`) with the Control Panel (`public/vendor/stoke-cp/`) and root Inertia shell embedded at build time. You can override `public/vendor/stoke-cp/` or `resources/views/app.html` on disk if needed; `public/build/` and `public/hot` belong to your public site. Because content lives in Markdown/YAML files and operational state lives in SQLite or PostgreSQL, you can deploy Stoke four ways:

1. **Single-binary Linux VPS:** `systemd` + Caddy or Nginx + SQLite WAL
2. **Docker / Docker Compose:** `Dockerfile` + `docker-compose.yml`, with optional Reverb and Postgres
3. **Laravel Cloud / Managed PaaS:** container or Rust buildpack
4. **Static export + private Control Panel:** `stoke build --static` to Cloudflare Pages, Netlify, or S3

## 1. Production environment variables

Never commit `.env` or bake secrets into container images. Outside `APP_ENV=local` and `APP_ENV=testing`, Stoke fails closed if required signing keys are missing.

| Variable | Required in Prod | Purpose |
| :--- | :---: | :--- |
| `APP_ENV` | Yes | Set to `production`. Disables Vite HMR CSP origins and ephemeral fallback keys. |
| `APP_DEBUG` | Yes | Set to `false`. |
| `APP_URL` | Yes | Public canonical origin (e.g. `https://cms.example.com`). Used for canonicals, cookies, and MCP `Host`/`Origin` allowlists. |
| `ASSET_URL` | Optional | Optional CDN base URL (e.g. `https://cdn.example.com`) prepended to production `{{ vite(...) }}` manifest tags (`laravel-rust v0.7.0`). Upload `public/build` to your CDN as `/build` before enabling; ignored during local HMR. |
| `APP_KEY` | Yes | Encryption and session key (`stoke key:generate`). |
| `APP_LOCALE` / `APP_FALLBACK_LOCALE` | Optional | Default application locale and fallback locale (default `en`) used by `laravel::lang`, `stoke lang:publish <locale>`, and public template `__(...)` / `trans_choice(...)` helpers. |
| `STOKE_MEDIA_SIGNING_KEY` | Recommended | Dedicated HMAC-SHA256 key for `/img/custom/*` signed image URLs. Falls back to `APP_KEY` if unset; keeping it separate lets you rotate it without invalidating sessions. |
| `DB_CONNECTION` | Yes | `sqlite` (default single-node) or `pgsql` (multi-node). |
| `DB_DATABASE` / `DATABASE_URL` | Yes | Path to SQLite file (e.g. `/var/lib/stoke/storage/stoke.sqlite`) or Postgres connection URI. Split `DB_HOST`/`DB_PORT`/`DB_DATABASE`/`DB_USERNAME`/`DB_PASSWORD`/`DB_SSLMODE`/`DB_SSLROOTCERT` variables are also bridged when `DATABASE_URL` is absent. |
| `STOKE_DB_STATEMENT_CACHE_CAPACITY` / `DB_STATEMENT_CACHE_CAPACITY` | Optional | PostgreSQL prepared-statement cache capacity (set `0` when using PgBouncer / Neon transaction poolers; applies to both `DATABASE_URL` and split `DB_*` configs). |
| `STOKE_EMBEDDED_WORKER`, `STOKE_WORKER_QUEUES`, `STOKE_EMBEDDED_SCHEDULER` | Optional (Cloud / single-container) | Enable single-container supervision inside `stoke serve` (`queue:work` + `schedule:work` by default when `STOKE_EMBEDDED_WORKER=true`; default queues `default,workflows,webhooks,mail,ai,git`). Automatically skipped on `QUEUE_CONNECTION=sync` or `discard`. |
| `BROADCAST_CONNECTION` | Optional | `reverb` for split-screen Live Preview, co-editor presence, and `.live()` AI Inbox; `discard` to fall back to HTTP polling. |
| `REVERB_APP_ID`, `REVERB_APP_KEY`, `REVERB_APP_SECRET`, `REVERB_HOST`, `REVERB_PORT`, `REVERB_SCHEME`, `REVERB_APP_ALLOWED_ORIGINS` | When `BROADCAST_CONNECTION=reverb` | Reverb WebSocket credentials, internal server-to-Reverb endpoint (`REVERB_HOST=127.0.0.1` behind a proxy or `REVERB_HOST=reverb` in Compose), and allowed browser origins (`reverb:start` defaults `REVERB_APP_ALLOWED_ORIGINS` to `*`, so restrict it to your CP hostname in production). `REVERB_APP_SECRET` and `REVERB_APP_ID` are never sent to browsers. |
| `STOKE_REVERB_PUBLIC_URL` | Optional (Recommended with proxy/Docker) | Browser-facing Reverb origin (`ws://`, `wss://`, `http://`, or `https://`, e.g. `wss://cms.example.com` behind Caddy/Nginx or `ws://localhost:8080` in Compose). Separates browser WebSockets and CP CSP `connect-src` from internal `REVERB_HOST`. Fails closed if malformed. |
| `STOKE_REVERB_ALLOWED_ORIGINS`, `STOKE_REVERB_UPGRADE_RPM`, `STOKE_REVERB_API_RPM` | Optional | Extra comma-separated RFC 6454 origins for `ReverbHardeningMiddleware` (which ignores bare `*` in `REVERB_APP_ALLOWED_ORIGINS` and checks `Origin` on `/app/{key}`), plus per-IP upgrade (default `60`/min) and `/apps/*` API (default `600`/min) rate limits. |
| `STOKE_TRUSTED_PROXIES` | Recommended behind Caddy/Nginx/Herd TLS | Fail-closed comma-separated proxy IPs/CIDRs (e.g. `127.0.0.1` or `10.0.0.0/8`) trusted for `X-Forwarded-For` and `X-Forwarded-Proto` across HTTP (`TrustProxies`) and `ReverbHardeningMiddleware`. Unset by default (all `X-Forwarded-*` headers stripped). Required behind a TLS-terminating proxy so `Redirect::back()` keeps `https://` and Control Panel Inertia history encryption enables. |
| `STOKE_TRUSTED_FORWARDED_HEADERS` | Optional | Comma-separated allowlist of forwarded headers passed to `middleware.trust_forwarded_headers(...)` (`laravel-rust v0.6.0`, e.g. `X-Forwarded-For,X-Forwarded-Proto`). Restricts which `X-Forwarded-*` headers a trusted proxy may set so proxies that pass client `X-Forwarded-Host` verbatim cannot spoof request hosts. Fails closed at boot on unknown header names. |
| `STOKE_AUTH_REMEMBER_DAYS` | Optional | Override `auth.remember_days` (default `30` days, max `400`). |
| `STOKE_PRUNE_AUTOSAVES_DAYS`, `STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS`, `STOKE_PRUNE_AUDIT_LOGS_DAYS`, `STOKE_PRUNE_AI_CONVERSATIONS_DAYS`, `STOKE_PRUNE_GIT_SYNCS_DAYS` | Optional | Retention windows in days for daily `stoke maintenance:prune` (`30`, `30`, `90`, `30`, `30` by default; `0` disables pruning for that table). |
| `STOKE_STORAGE_DISK`, `STOKE_MEDIA_DISK`, `STOKE_FORMS_UPLOAD_DISK` | Optional | Select default storage disk, media disk (Laravel Cloud R2 or S3 without editing `config/stoke.yaml`), and private form uploads disk (fails closed if pointed at a public bucket). |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_DEFAULT_REGION`, `AWS_PREFIX`, `AWS_ENDPOINT`, `AWS_URL`, `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_CONNECT_TIMEOUT_MS`, `AWS_TIMEOUT_MS` | When `storage.disks.*.driver: s3` | S3/R2/MinIO credentials, prefix, path-style, and timeout fallbacks mapped into `S3Disk` alongside `config/stoke.yaml` (`STOKE_S3_CONNECT_TIMEOUT_MS` and `STOKE_S3_TIMEOUT_MS` also supported). |
| `STOKE_CACHE_ENABLED` / `STOKE_CACHE_TTL_SECONDS` | Optional | In-memory tag-invalidated static HTML cache (`true`, default TTL `3600` seconds). |
| `STOKE_GIT_ENABLED`, `STOKE_GIT_TRANSPORT`, `STOKE_GIT_REPOSITORY`, `STOKE_GIT_BRANCH`, `STOKE_GIT_REMOTE`, `STOKE_GIT_AUTO_COMMIT`, `STOKE_GIT_AUTO_PUSH`, `STOKE_GIT_TRACK_MEDIA`, `STOKE_GIT_QUEUE_ENABLED`, `STOKE_GIT_DISPATCH_DELAY_SECONDS`, `STOKE_GIT_IN_PROCESS_FALLBACK`, `STOKE_GIT_PUSH_MODE`, `STOKE_GIT_PR_BRANCH`, `STOKE_GIT_PR_BRANCH_PREFIX`, `STOKE_GIT_PR_DRAFT`, `STOKE_GIT_CONFLICT_STRATEGY`, `STOKE_GIT_COMMIT_CI_SKIP`, `STOKE_GIT_AUTH_METHOD`, `STOKE_GIT_GITHUB_APP_ID`, `STOKE_GIT_GITHUB_INSTALLATION_ID`, `STOKE_GIT_GITHUB_API_BASE_URL`, `STOKE_GIT_USERNAME`, `STOKE_GIT_BOT_NAME`, `STOKE_GIT_BOT_EMAIL`, `STOKE_GIT_SSH_KNOWN_HOSTS_PATH`, `STOKE_GIT_WEBHOOK_SECRET`, `STOKE_GIT_SYNC_ON_BOOT` | Optional | Override non-secret `git.*` settings from `config/stoke.yaml` (`STOKE_GIT_TRANSPORT=auto|local_cli|github_api`, `STOKE_GIT_REPOSITORY=owner/repo`), enable the signed inbound sync webhook (`STOKE_GIT_WEBHOOK_SECRET`), or refresh allowlisted flat files on container start (`STOKE_GIT_SYNC_ON_BOOT=true`). `git.track_media` defaults to `true` for local disks (no effect on S3). `git.auth.github_api_base_url` and `git.auth.ssh_known_hosts_path` are config/env-only (read-only in Control Panel Settings). |
| `STOKE_GIT_GITHUB_APP_PRIVATE_KEY`, `STOKE_GIT_GITHUB_APP_PRIVATE_KEY_PATH`, `STOKE_GIT_TOKEN`, `STOKE_GIT_SSH_PRIVATE_KEY`, `STOKE_GIT_SSH_PRIVATE_KEY_PATH` | When pushing to a Git remote | `.env`-only credentials for GitHub App, fine-grained PAT, or SSH deploy key authentication. Read lazily at push time and never serialized to `config/stoke.yaml`, `.git/config`, SQL, queue payloads, or CP responses. |
| `STOKE_MCP_ENABLED` | Optional | Enable or disable the embedded MCP server (`true` / `false`). |
| `STOKE_MCP_HTTP_PATH` | Optional | Streamable HTTP mount path (default `/mcp`). |
| `STOKE_MCP_ALLOWED_ORIGINS` | When remote `/mcp` is used | Comma-separated explicit `Origin` allowlist (`https://cms.example.com,https://studio.example.com`). Never use `*`. |
| `STOKE_MCP_DRAFT_ONLY` | Recommended for public sites | Set `true` so remote MCP agents can only write drafts into the CP AI Approval Inbox (`/cp/ai-inbox`). |
| `STOKE_MCP_RATE_LIMIT_RPM` | Optional | Default per-token requests-per-minute limit (default `120`). |
| `STOKE_AI_ENABLED`, `STOKE_AI_PROVIDER`, `STOKE_AI_FALLBACK_PROVIDERS`, `STOKE_AI_MODEL_TIER`, `STOKE_AI_DRAFT_ONLY` | Optional (opt-in) | Built-in AI SDK master switch (disabled / fail-closed by default; zero-config safe at boot), primary/failover provider selection, model tier (`cheapest` / `balanced` / `smartest`), and draft-only policy (`true` by default so AI writes stay in draft / approval inbox; `STOKE_AI_DRAFT_ONLY_POLICY` alias also accepted). |
| `STOKE_AI_MAX_STEPS`, `STOKE_AI_MAX_TOKENS_PER_REQUEST`, `STOKE_AI_DAILY_TOKEN_BUDGET`, `STOKE_AI_RATE_LIMIT_RPM` | Optional | Built-in AI guardrails: agent step cap (default `8`), per-request token cap (default `4096`), optional shared-cache daily token budget, and per-user requests-per-minute limit (default `30`). |
| `STOKE_AI_EMBEDDINGS_ENABLED`, `STOKE_AI_EMBEDDINGS_DIMENSIONS`, `STOKE_AI_EMBEDDINGS_CACHE_TTL_DAYS`, `STOKE_AI_EMBEDDINGS_AUTO_INDEX_ON_SAVE`, `STOKE_AI_ALT_TEXT_ENABLED`, `STOKE_AI_IMAGE_GENERATION_ENABLED`, `STOKE_AI_AUDIO_NARRATION_ENABLED`, `STOKE_AI_TRANSCRIPTION_ENABLED`, `STOKE_AI_MAX_ATTACHMENT_BYTES` | Optional | Per-capability toggles and limits for semantic vector embeddings (`1536` dims, `30`-day cache TTL) and multimodal media actions (raster alt text, image generation, audio narration, transcription, max attachment bytes defaulting to `10485760`). |
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `LARAVEL_CLOUD_MODEL_GATEWAY_API_KEY`, `TYPESAFE_API_KEY`, `ELEVENLABS_API_KEY`, `XAI_API_KEY`, `OLLAMA_URL`, `AI_*_PROVIDER` | When `STOKE_AI_ENABLED=true` | Provider API credentials and per-capability provider routing (`AI_PROVIDER`, `AI_EMBEDDINGS_PROVIDER`, `AI_CLASSIFICATION_PROVIDER`, `AI_IMAGES_PROVIDER`, `AI_AUDIO_PROVIDER`, `AI_TRANSCRIPTION_PROVIDER`). AI is opt-in and zero-config safe at boot: missing keys never block startup and are validated lazily per AI call. |
| `SERVER_IDLE_TIMEOUT` | Optional | HTTP keep-alive idle timeout in seconds (`laravel-rust v0.3+` defaults to `75`). Keep reverse-proxy upstream keep-alive shorter (e.g. `60s`) so proxies close pooled connections before Stoke does; active requests, `/mcp` SSE streams, `/cp/api/ai/*` SSE streams, and WebSockets are unaffected. |

### Checking site version (`stoke.lock` and `stoke version`)

Every workspace initialized with `stoke init` or `stoke new` (or upgraded via `stoke upgrade`) commits a YAML 1.2 `stoke.lock` file tracking the site's pinned Stoke version (and any locked addons, forward-compatible via `lockfile_version: 1`):

```bash
# Compare the installed binary against the site's stoke.lock and locked addons
stoke version

# Machine-readable CI check (exits 1 if stoke.lock is missing, invalid, out of sync, or incompatible)
stoke version --check --json
```

### Upgrading an existing site (`stoke upgrade`)

To upgrade both the `stoke` binary and your site workspace in one step:

```bash
# Preview available binary updates, pending migrations, outdated skills, stoke.lock changes, and advisories
stoke upgrade --dry-run

# Upgrade the binary (verified against SHA256SUMS.txt) and apply site upgrades
stoke upgrade
```

`stoke upgrade` checks GitHub Releases for a newer binary, verifies its SHA-256 digest against `SHA256SUMS.txt`, runs a pre-swap `--version` smoke check, atomically replaces the executable, and re-execs into the site upgrade pass:

1. Checks Git working-tree cleanliness (warns on uncommitted edits without aborting) and preflight-checks `stoke.lock` (failing closed if malformed, using a newer `lockfile_version`, or pinned to a Stoke release newer than the running binary).
2. Creates a consistent, owner-only (`0600`) online SQLite backup (`VACUUM INTO`) in `storage/backups/` whenever migrations are pending (`--no-backup` skips).
3. Applies pending operational SQL migrations (`--skip-migrations` skips).
4. Synchronizes Stoke's 6 embedded `.agents/skills/stoke-*/SKILL.md` files (preserving custom skills).
5. Reports drift in editable companion files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `herd.yml`, `.env.example`) without overwriting them — pass `--sync-scaffold` to refresh them (never touches `.env`, `config/stoke.yaml`, schemas, content, or templates).
6. Checks for stale on-disk Control Panel overrides (`public/vendor/stoke-cp/`, `resources/views/app.html`), `.env` hygiene, `.gitignore` rules (including warning if `stoke.lock` is ignored), locked addon compatibility, worker queue flags, and missing Vite builds.
7. Rebuilds the operational FTS5 search index (`content_fts`, plus `--semantic` for vector embeddings; `--skip-reindex` skips).
8. Creates or updates `stoke.lock` to the upgraded Stoke version while preserving locked `addons`, `stoke.constraint`, and forward-compatible extension fields verbatim (zero-byte write when already up to date).
9. Finishes with `stoke validate` (`--strict`, `--skip-links`, or `--skip-validate`).

For container, PaaS, or package-managed deployments where you swap the binary/image yourself, pass `--site-only`:

```bash
stoke upgrade --site-only --strict
```

For CI drift checks (exits `1` if a binary update, pending migration, outdated skill, or validation error exists):

```bash
stoke upgrade --check --json
```

If an older `stoke` binary rejects an unknown key in `config/stoke.yaml` written by a newer release (for example, `git.track_media`), update the binary first with `stoke upgrade --binary-only` — it skips loading the site configuration — and then run `stoke upgrade --site-only`.

On interactive TTY terminals, Stoke checks GitHub Releases at most once every 24 hours (cached in `$XDG_CACHE_HOME/stoke/update-check.json` or `~/.cache/stoke/update-check.json`, with a 1-hour backoff on network errors) and prints a non-blocking update hint on `stderr`. Set `STOKE_NO_UPDATE_NOTIFIER=1` to opt out; checks are already skipped automatically in CI, non-TTY environments, `--json`, `-q`/`--quiet`, `stoke mcp`, `stoke upgrade`, and background workers.

> **Upgrade notes (`laravel-rust v0.5.0` -> `v0.7.0`):**
> - **CDN `ASSET_URL` (`v0.7.0`):** If `ASSET_URL` is already set in your environment, `laravel-rust v0.7.0` and Stoke's public `{{ vite(...) }}` helper now load built Vite assets from that URL (earlier versions ignored it at runtime). Upload `public/build` to your CDN before deploying or remove `ASSET_URL`.
> - **Trusted forwarded headers & S3 options (`v0.6.0`):** Set `STOKE_TRUSTED_FORWARDED_HEADERS=X-Forwarded-For,X-Forwarded-Proto` if your reverse proxy forwards client `X-Forwarded-Host` headers verbatim. S3 disks in `config/stoke.yaml` now also support `server_side_encryption`, `kms_key_id`, `bucket_key_enabled`, and `storage_class`, and asset deletions batch object + sidecar removal via `Disk::delete_many`.
> - **Traditional Chinese & workflow recovery (`v0.6.0`/`v0.7.0`):** `zh_TW`/`zh_HK` visitors no longer fall back to `lang/zh.json` (add `lang/zh_Hant.json` if needed), and `stoke workflow:recover` now waits until a run is 15 minutes overdue before re-queuing it.
> - **Previous `v0.1.5` -> `v0.5.0` notes:** Run `stoke migrate --force` on deploy to apply operational, AI, and Git sync migrations (`jobs_queue_id_index`, `webhook_deliveries`, `agent_conversations`, `entry_embeddings`, `ai_proposals`, `git_pending_mutations`, `git_sync_runs`), run workers with `stoke queue:work --queue=default,workflows,webhooks,ai,git`, set `STOKE_TRUSTED_PROXIES` behind Caddy/Nginx, and pass `--force` to unattended `stoke queue:clear` runs.

## 2. Single-binary VPS deployment (`systemd` + reverse proxy)

### Option A: Prebuilt release binary (recommended)

[GitHub Releases](https://github.com/reachweb/stoke/releases) ships tarballs (`stoke-<tag>-<target>.tar.gz`) and `SHA256SUMS.txt` for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`, with the Control Panel (`public/vendor/stoke-cp/` and `resources/views/app.html`) embedded in the binary.

```bash
VERSION="v0.4.5"
TARGET="x86_64-unknown-linux-gnu" # or aarch64-unknown-linux-gnu

curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"

sudo install -d -o stoke -g stoke /srv/stoke/bin
sudo install -m 755 -o stoke -g stoke "stoke-${VERSION}-${TARGET}/stoke" /srv/stoke/bin/stoke
```

### Option B: Build from source

Requires Rust `1.99+` (Edition `2024`), Node.js `22.18+` (or `24.11+` / `26+`, for the embedded Control Panel and Vite+ starter), a C toolchain (`gcc`/`clang` for bundled `rusqlite` and `aws-lc-rs`), `nasm` on `x86_64` Linux (for `ravif` SIMD), and `cmake` if `aws-lc-rs` falls back to its CMake build (such as under `AWS_LC_SYS_NO_ASM=1` or custom targets).

```bash
# Build Control Panel assets first so `build.rs` embeds `public/vendor/stoke-cp/` into `stoke`
npm ci && npm run build

# Build stripped release binary (outputs target/release/stoke)
cargo build --release --locked --bin stoke
strip target/release/stoke
```

### Server directory layout

```text
/srv/stoke/
├── bin/stoke                  # Self-contained release binary (chmod 755)
├── config/stoke.yaml          # Brand, sites, media presets, cache, MCP policy
├── blueprints/                # Git-tracked YAML Blueprints
├── fieldsets/                 # Git-tracked reusable Fieldsets
├── blocks/                    # Git-tracked global Block schemas
├── content/                   # Git-tracked Markdown/YAML content
├── templates/                 # Git-tracked MiniJinja public templates
├── resources/                 # Site Tailwind CSS v4 & progressive JS sources (`--frontend vite`)
├── resources/views/app.html   # Optional CP override (embedded in release binary)
├── public/build/              # Public site Vite+ build output (`npm run build`)
├── public/vendor/stoke-cp/    # Optional CP override (embedded in release binary)
├── storage/
│   ├── app/public/assets/     # Uploaded media + .meta/*.yaml sidecars
│   ├── cache/images/          # Content-addressed BLAKE3 image derivatives
│   └── stoke.sqlite           # Operational SQLite DB (WAL mode)
└── .env                       # chmod 600, owned by stoke:stoke
```

Initialize the database and create the first super-admin (or open `/cp/setup` on first visit):

```bash
sudo -u stoke /srv/stoke/bin/stoke migrate --force
sudo -u stoke /srv/stoke/bin/stoke user:create \
  --name "Site Admin" \
  --email "admin@example.com" \
  --password "<at-least-12-chars>" \
  --super
```

### `systemd` units

`/etc/systemd/system/stoke.service`:

```ini
[Unit]
Description=Stoke CMS Web Server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=stoke
Group=stoke
WorkingDirectory=/srv/stoke
EnvironmentFile=/srv/stoke/.env
ExecStart=/srv/stoke/bin/stoke serve --host 127.0.0.1 --port 8000
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/srv/stoke/config /srv/stoke/content /srv/stoke/blueprints /srv/stoke/fieldsets /srv/stoke/blocks /srv/stoke/templates /srv/stoke/storage
# Omit `/srv/stoke/config` above if you manage `config/stoke.yaml` strictly through Git and want CP Brand/MCP settings read-only.

[Install]
WantedBy=multi-user.target
```

Optional Reverb WebSocket sidecar (`/etc/systemd/system/stoke-reverb.service`):

```ini
[Unit]
Description=Stoke CMS Reverb WebSocket Server
After=network-online.target stoke.service

[Service]
Type=simple
User=stoke
Group=stoke
WorkingDirectory=/srv/stoke
EnvironmentFile=/srv/stoke/.env
ExecStart=/srv/stoke/bin/stoke reverb:start --host 127.0.0.1 --port 8080
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=multi-user.target
```

For scheduled publishing, editorial workflows, outgoing webhooks, background AI indexing, or queued Git automation, run a worker unit alongside `stoke.service`:

```ini
ExecStart=/srv/stoke/bin/stoke queue:work --queue=default,workflows,webhooks,mail,ai,git
```

To run the daily `maintenance:prune` schedule (pruning expired `draft_autosaves`, old `webhook_deliveries`, `audit_logs`, `agent_conversations`, and `git_sync_runs` per `STOKE_PRUNE_*_DAYS`), either run `stoke schedule:work` as a sidecar unit or invoke `stoke schedule:run` every minute via cron or a systemd timer:

```cron
* * * * * stoke cd /srv/stoke && /srv/stoke/bin/stoke schedule:run >> /srv/stoke/storage/logs/schedule.log 2>&1
```

Enable and verify:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now stoke stoke-reverb
curl -fsS http://127.0.0.1:8000/up
```

### Reverse proxy (Caddy)

Caddy handles TLS and proxies both HTTP and Reverb WebSockets (`/app/*`). Set `STOKE_TRUSTED_PROXIES=127.0.0.1` in `.env` so Stoke trusts Caddy's `X-Forwarded-Proto: https` and `X-Forwarded-For` headers (keeping form redirects on `https://` and enabling Control Panel Inertia history encryption). If Reverb is enabled, also set `REVERB_HOST=127.0.0.1`, `REVERB_PORT=8080`, `REVERB_SCHEME=http` (internal publishing), `STOKE_REVERB_PUBLIC_URL=wss://example.com` (browser WebSockets and CP CSP `connect-src`), and `REVERB_APP_ALLOWED_ORIGINS=example.com`:

```caddyfile
example.com {
    encode zstd gzip

    # Reverb WebSocket endpoint (matches Pusher/Reverb protocol path)
    @reverb path /app/*
    handle @reverb {
        reverse_proxy 127.0.0.1:8080
    }

    # Stoke HTTP app (public site, /img/*, /cp/*, /api/v1/*, /mcp, /up)
    handle {
        reverse_proxy 127.0.0.1:8000 {
            header_up Host {host}
            header_up X-Forwarded-Proto {scheme}
            header_up X-Forwarded-For {remote_host}
        }
    }
}
```

### Reverse proxy (Nginx)

Set `STOKE_TRUSTED_PROXIES=127.0.0.1` (or your Nginx host IP/CIDR) in `.env` so Stoke honors `X-Forwarded-Proto` and `X-Forwarded-For` from Nginx:

```nginx
server {
    listen 443 ssl http2;
    server_name example.com;

    client_max_body_size 32m;

    # Reverb WebSocket upgrade
    location /app/ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 60s;
    }

    # Streamable HTTP MCP endpoint (disable response buffering for SSE streams)
    location = /mcp {
        proxy_pass http://127.0.0.1:8000;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 300s;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    # Control Panel AI SSE streaming endpoints (disable response buffering for token streams)
    location ^~ /cp/api/ai/ {
        proxy_pass http://127.0.0.1:8000;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 300s;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    # Public delivery, /img/*, /api/v1/*, /cp/*, /up
    location / {
        proxy_pass http://127.0.0.1:8000;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

### SQLite WAL backups

Git tracks your flat-file content (`content/`, `blueprints/`, `fieldsets/`, `blocks/`, `templates/`, `config/`) and, when using a local media disk with `git.track_media: true` (the default), your configured local media folder (such as `storage/app/public/assets/`) together with its `.meta/*.yaml` sidecars. Other files under `storage/` (the SQLite database, caches, logs, and private storage) always remain excluded from Git; non-local disks such as S3 are untouched by Git. To stop tracking local media in Git, set `git.track_media: false` in `config/stoke.yaml` (or `STOKE_GIT_TRACK_MEDIA=false`).

For the operational SQLite database (`users`, `roles`, `mcp_tokens`, `audit_logs`, `editorial_reviews`, `revisions`), use SQLite's online `.backup` command instead of `cp` so WAL frames are captured consistently:

```bash
sqlite3 /srv/stoke/storage/stoke.sqlite ".backup '/var/backups/stoke/stoke-$(date -u +%Y%m%dT%H%M%SZ).sqlite'"
```

## 3. Docker & Docker Compose

### Prebuilt multi-arch images (GHCR)

Tagged releases publish `linux/amd64` and `linux/arm64` images to `ghcr.io/reachweb/stoke` from [`Dockerfile`](../Dockerfile), with Control Panel assets in `/app/public/vendor/stoke-cp` and embedded in `/usr/local/bin/stoke`:

- **Slim runtime (`runtime`):** `ghcr.io/reachweb/stoke:0.4.5`, `ghcr.io/reachweb/stoke:0.4`, `ghcr.io/reachweb/stoke:latest`
- **Distroless runtime (`runtime-distroless`):** `ghcr.io/reachweb/stoke:0.4.5-distroless`, `ghcr.io/reachweb/stoke:0.4-distroless`, `ghcr.io/reachweb/stoke:distroless`

```bash
# Pull the slim runtime (or :0.4.5-distroless for distroless)
docker pull ghcr.io/reachweb/stoke:0.4.5

# Run migrations and start Stoke against your site directory
docker run --rm --env-file .env \
  -v "$(pwd)/storage:/app/storage" \
  ghcr.io/reachweb/stoke:0.4.5 migrate --force

docker run -d --name stoke --restart unless-stopped --env-file .env \
  -p 8000:8000 \
  -v "$(pwd)/config:/app/config" \
  -v "$(pwd)/blueprints:/app/blueprints" \
  -v "$(pwd)/fieldsets:/app/fieldsets" \
  -v "$(pwd)/blocks:/app/blocks" \
  -v "$(pwd)/content:/app/content" \
  -v "$(pwd)/templates:/app/templates" \
  -v "$(pwd)/public/build:/app/public/build:ro" \
  -v "$(pwd)/storage:/app/storage" \
  ghcr.io/reachweb/stoke:0.4.5
```

To use the GHCR image with `docker-compose.yml` instead of building locally, point `image:` (or `docker-compose.override.yml`) at `ghcr.io/reachweb/stoke:0.4.5` and run `docker compose up -d`.

### Image targets (`Dockerfile`)

The `rust-builder` stage (`rust:1.99-bookworm`) installs `nasm` (for `ravif` x86_64 SIMD) and `cmake` so `aws-lc-rs` (with `OPENSSL_SMALL` under `opt-level=s`) and bundled `rusqlite` build for `linux/amd64` and `linux/arm64` without leaking build tools into the runtime images.

- **`runtime` (default, `debian:bookworm-slim`):** Runs as non-root `stoke` (UID `10001`) with `ca-certificates` and `curl` for the `/up` `HEALTHCHECK`. Pass `--build-arg INCLUDE_GIT=true` if you need in-CP Git commits or remote pushes (`git.enabled: true`); this installs `git` and `openssh-client` (~40 MB overhead).
- **`runtime-distroless` (`gcr.io/distroless/cc-debian12:nonroot`):** Runs as UID `65532` with no shell or package manager, compiled with `LTO=thin`, `opt-level=s`, and stripped symbols (~45–60 MB depending on architecture, including SQLite, PostgreSQL, S3, WebP/AVIF, `gix`, and `rmcp`). Pair with orchestrator HTTP health probes against `GET /up`.

```bash
# Default slim runtime (with /up HEALTHCHECK)
docker build -t stoke-cms:latest .

# Ultra-lean distroless runtime
docker build --target runtime-distroless -t stoke-cms:distroless .
```

### Self-hosted Compose stack (`docker-compose.yml`)

```bash
cp .env.example .env
# Edit .env: set APP_ENV=production, APP_DEBUG=false, strong APP_KEY and STOKE_MEDIA_SIGNING_KEY

# Single-node SQLite stack
docker compose up -d --build
docker compose exec stoke stoke migrate --force

# Add Reverb live preview & presence sidecar
# In .env set: REVERB_HOST=reverb, REVERB_PORT=8080, REVERB_SCHEME=http,
# and STOKE_REVERB_PUBLIC_URL=ws://127.0.0.1:8080 (or wss://cms.example.com behind TLS)
BROADCAST_CONNECTION=reverb docker compose --profile reverb up -d --build

# Multi-node operational database with PostgreSQL + Reverb
DB_CONNECTION=pgsql \
DATABASE_URL=postgres://stoke:strong-password@postgres:5432/stoke \
POSTGRES_PASSWORD=strong-password \
BROADCAST_CONNECTION=reverb \
  docker compose --profile postgres --profile reverb up -d --build
```

## 4. Laravel Cloud & managed PaaS

### One-Click Deployment on Laravel Cloud

Stoke integrates natively with `laravel-rust v0.7.0`'s Laravel Cloud runtime detection (`LARAVEL_CLOUD=1`) so you can deploy a Stoke site repo directly onto a single **Starter container** with **Laravel Serverless Postgres** (scales compute to `$0` when idle) and **Laravel Cloud Object Storage** (Cloudflare R2) — without installing Rust in your build container, without local `.git` / `openssh-client` binaries, and without hand-editing `config/stoke.yaml`.

Every new workspace scaffolded with `stoke new` or `stoke init` is **Laravel Cloud-ready out of the box** (pass `--deploy none` to opt out). To add the Laravel Cloud helpers to an older existing site without touching your content, blueprints, templates, or frontend setup, run:

```bash
# New sites are Laravel Cloud-ready automatically:
stoke new my-site

# Add Laravel Cloud helpers surgically to an existing site:
stoke init --deploy laravel-cloud
```

This ensures the repository root has `scripts/install-stoke.sh` (which downloads and SHA-256-verifies the prebuilt `aarch64-unknown-linux-gnu` / `x86_64-unknown-linux-gnu` `stoke` binary matching `stoke.lock` into `./bin/stoke`), a root `package.json` with `"build:cloud"` and `"start"` (plus `"build"` and a zero-dependency `package-lock.json` on `--frontend none` sites so Laravel Cloud auto-detects `/` cleanly as JavaScript without prompting for an application directory and `npm ci --audit false` succeeds immediately), `/bin/stoke` in `.gitignore`, and `docs/LARAVEL_CLOUD.md`.

**Laravel Cloud Application Commands:**

- **Prerequisite (Vite frontend sites):** Run `npm install` locally and commit `package-lock.json` before your first deploy so `npm ci` has a lockfile (or use `npm install && npm run build:cloud` if you do not commit a lockfile). Sites scaffolded with `--frontend none` include a zero-dependency `package-lock.json`, so both `npm run build:cloud` and Laravel Cloud's default `npm ci --audit false && npm run build` work immediately.
- **Build command:** `npm ci && npm run build:cloud` *(or `npm run build:cloud` for `--frontend none`; fetches + verifies `./bin/stoke` in seconds and compiles Vite/Tailwind site assets without Rust/`nasm`/`cmake`)*
- **Deploy command:** `./bin/stoke migrate --force`
- **Start command:** `./bin/stoke serve --worker` *(supervises HTTP + `queue:work` + `schedule:work` inside one container with coordinated `SIGTERM` draining)*
- **Health check path:** `/up` (`200 OK`, zero session or DB overhead)

> **Existing repos without a root `package.json`:** If you import an older repository before running `stoke init --deploy laravel-cloud`, Laravel Cloud may show *"We couldn't find a supported framework at the root"*. Either run `stoke init --deploy laravel-cloud` and push first (recommended), or click **Custom directory >** and select `/`.

> **CRITICAL — Do NOT pass `--host 0.0.0.0` on Laravel Cloud:** Laravel Cloud pods are **IPv6-only**, and platform health probes connect over IPv6. When `LARAVEL_CLOUD=1` is set, `laravel-rust` automatically binds `::` on `$PORT`, trusts Laravel Cloud proxy headers (`X-Forwarded-Proto` / `X-Forwarded-For`), and allows Cloud-routed hosts without needing `STOKE_TRUSTED_PROXIES`.

**Recommended Laravel Cloud Canvas Resources:**

1. **Laravel Serverless Postgres** — Operational tables (`users`, `sessions`, `jobs`, `revisions`, `git_pending_mutations`, `git_sync_runs`, `form_submissions`). Stoke bridges both `DATABASE_URL` and split `DB_HOST`/`DB_PORT`/`DB_DATABASE`/`DB_USERNAME`/`DB_PASSWORD` variables with `sslmode=require` (set `STOKE_DB_STATEMENT_CACHE_CAPACITY=0` if using a PgBouncer transaction pooler without prepared-statement support). SQLite is not supported on ephemeral Cloud disks.
2. **Laravel Cloud Object Storage (`LaravelCloudDisk`)** — Attach a **Public bucket** for CMS media assets; Stoke auto-detects `LARAVEL_CLOUD_DISK_CONFIG`, switches media storage to `LaravelStorageDisk` automatically, and appends the bucket's public origin to Control Panel CSP `img-src` / `media-src`. If your site accepts private visitor form uploads (`storage_mode: private`), attach a separate **Private bucket** and set `STOKE_FORMS_UPLOAD_DISK=<private-disk-name>` — Stoke fails closed (`503`) rather than storing private PII uploads on a public bucket or ephemeral local disk.
3. **Pure-HTTPS GitHub API Content Sync (`git.transport: github_api`)** — Set `STOKE_GIT_ENABLED=true`, `STOKE_GIT_TRANSPORT=github_api`, `STOKE_GIT_REPOSITORY=owner/repo`, `STOKE_GIT_AUTO_COMMIT=true`, `STOKE_GIT_AUTO_PUSH=true`, and GitHub App or fine-grained PAT credentials (`STOKE_GIT_AUTH_METHOD=github_app` or `pat`). Edits snapshot allowlisted files durably into Postgres (`git_pending_mutations`) and commit atomically via GitHub's Git Data REST API with `"force": false`, `Co-authored-by:` trailers, and zero `.git` directory or shared volume needed between web and worker pods. *(If your repo enforces "Require signed commits" on `main`, set `STOKE_GIT_PUSH_MODE=pull_request` and squash-merge from GitHub.)*
4. **Optional Managed Add-ons** — Attach **Managed Reverb** (`BROADCAST_CONNECTION=reverb`), **Managed Queues** (`QUEUE_CONNECTION=cloud`), or **Valkey / Redis** (`CACHE_STORE=redis`) when scaling out to `>= 2` web replicas.
5. **Multi-Replica Scale-Out (`>= 2` Web Replicas)** — When `CACHE_STORE` is `redis` or `database`, Stoke automatically mirrors Split-Screen Live Preview snapshots (`stoke:preview:{token_id}`) in the shared cache (preserving owner & session constant-time verification) and synchronizes static HTML cache invalidations across replicas via a lightweight `stoke:html_cache:epoch` token. For zero-rebuild content sync into a running instance after GitHub commits, set `STOKE_GIT_WEBHOOK_SECRET` and point a GitHub `push` webhook at `POST /api/v1/webhooks/github-content-sync`, and set `STOKE_GIT_SYNC_ON_BOOT=true` so newly scaled replicas refresh allowlisted flat files on container start. *(Topology note: on ephemeral-disk multi-replica clusters without shared content storage, a single GitHub webhook POST updates the receiving replica's local disk only; rely on platform rolling redeploys triggered by GitHub push — or shared content storage — so every replica serves identical flat-file content.)*

### Other managed PaaS (Fly.io, Railway, Render)

For container-based PaaS providers using [`Dockerfile`](../Dockerfile) or `ghcr.io/reachweb/stoke`:

- **Pre-deploy command:** `stoke migrate --force`
- **Start command:** `stoke serve --worker --host 0.0.0.0 --port ${PORT:-8000}`
- **Health check:** `GET /up`
- **Multi-replica / ephemeral disks:** Use PostgreSQL (`DB_CONNECTION=pgsql`), an S3/R2 disk (`storage.disks.*.driver: s3`), and `STOKE_GIT_TRANSPORT=github_api`.

## 5. Static export (`stoke build --static`) + private Control Panel

You can run the Control Panel and MCP server privately (locally, behind a VPN, or on an internal host) and publish a static bundle to Cloudflare Pages, Netlify, Vercel, or S3 + CloudFront.

### Generate the static bundle

```bash
# Validate first (fails on broken links, schema violations, or warnings)
stoke validate --strict

# Export all published routes, sitemap.xml, robots.txt, rss/*.xml, 404.html,
# and pre-rendered /img/* WebP/AVIF/JPEG derivatives into ./dist
stoke build --static --clean --out dist --base-url https://example.com
```

What `stoke build --static` does:
- **Draft & schedule isolation:** Exports only `status: published` entries with `published_at <= now`. `draft`, `in_review`, `scheduled`, `archived`, and future-dated entries never appear in `dist/`, `sitemap.xml`, or `rss/*.xml`.
- **Clean static URLs:** `/` -> `index.html`, `/about` -> `about/index.html`, `/articles/hello` -> `articles/hello/index.html`, `/404.html` -> `404.html`.
- **Pre-rendered images:** Named presets (`/img/thumb/...`, `/img/og/...`) write to `dist/img/{preset}/{path}`. Signed custom transforms (`/img/custom/...?...`) from `picture()` or `| image(...)` render to query-free files (`dist/img/custom/...-<hash>.webp`/`.avif`) and rewrite `src`, `srcset`, `<source>`, and Open Graph meta tags.
- **Post-export check:** Re-parses every exported HTML page from disk to verify zero broken internal links or missing images in `dist/`.

### Deploy `dist/` to static hosts

- **Cloudflare Pages:**
  ```bash
  wrangler pages deploy dist --project-name my-stoke-site
  ```
- **Netlify:**
  ```bash
  netlify deploy --prod --dir=dist
  ```
- **AWS S3 + CloudFront:**
  ```bash
  aws s3 sync dist/ s3://my-stoke-bucket/ --delete \
    --exclude "img/*" --cache-control "public, max-age=300"
  aws s3 sync dist/img/ s3://my-stoke-bucket/img/ --delete \
    --cache-control "public, max-age=31536000, immutable"
  ```

### Automated rebuilds via webhooks

Point `config/webhooks.yaml` (`entry.published`, `entry.updated`, `entry.deleted`) from a private CP instance at your CI deploy hook (Cloudflare Pages Deploy Hook, Netlify Build Hook, or GitHub Actions `repository_dispatch`) so publishes run `stoke validate --strict && stoke build --static --clean --out dist --base-url https://example.com`.

- Run a queue worker polling `default`, `mail`, `workflows`, `webhooks`, `ai`, and `git` (`stoke queue:work --queue=default,workflows,webhooks,mail,ai,git` or `docker compose --profile worker up -d`) so `DeliverFormEmailJob`, `DeliverWebhookJob`, `DeliverDeployWebhookJob`, background AI jobs, and `GitSyncJob` / `GitManualPushJob` all drain cleanly.
- Set `coalesce_seconds` (e.g. `30`–`300`) on deploy hooks in `config/webhooks.yaml` to batch rapid multi-entry editorial or MCP edits into one deploy trigger, scheduling a follow-up rebuild if another edit arrives mid-delivery.

## 6. Git automation & GitHub push

Stoke supports both manual Control Panel pushes (`/cp/git`) and queued, debounced background Git sync (`git.queue.enabled: true`). Rapid editorial or MCP saves record attribution in `git_pending_mutations` and coalesce into a single commit after `git.queue.dispatch_delay_seconds` (default `60`s), preserving the primary editor as `GIT_AUTHOR_*`, adding GitHub `Co-authored-by:` trailers when multiple people or MCP agents contributed, and setting the GitHub App bot (or configured bot) as `GIT_COMMITTER_*`.

### Queue worker requirement

In production (`QUEUE_CONNECTION=database`), include `mail` and `git` in your queue worker subscription:

```bash
stoke queue:work --queue=default,workflows,webhooks,mail,ai,git
```

Locally, pass `--worker` to `stoke dev`:

```bash
stoke dev --worker
```

If you run a single-process VPS without a dedicated `queue:work` unit (`QUEUE_CONNECTION=sync`), you can opt into `git.queue.in_process_fallback: true` (single-node only — never enable across multi-replica deployments). For cron/CI operators, Stoke also provides `stoke git:status [--json]`, `stoke git:sync [--commit-only | --push-only] [--json]`, and `stoke git:push [--remote <name>] [--branch <name>] [--json]`.

### Authentication methods (`.env`-only secrets)

Never store tokens or private keys in `config/stoke.yaml` or `.git/config` remote URLs (Stoke fails closed if a remote URL contains embedded credentials). Configure non-secret metadata in `config/stoke.yaml` (or `/cp/settings/git`) and secrets exclusively in `.env`:

1. **GitHub App (recommended for teams & production):**
   - Create a GitHub App with repository permissions **Contents: Read and write** and (when using `push_mode: pull_request` or `conflict_strategy: rebase_then_pr`) **Pull requests: Read and write**. Never grant **Workflows: write**.
   - Install the app on your repository, then set `git.auth.method: github_app`, `git.auth.github_app_id`, and `git.auth.github_installation_id` in `config/stoke.yaml` (or `/cp/settings/git`).
   - Provide the RSA PEM private key in `.env` via `STOKE_GIT_GITHUB_APP_PRIVATE_KEY` (inline PEM, double-quoted `\n`-escaped string, or base64 PEM) or `STOKE_GIT_GITHUB_APP_PRIVATE_KEY_PATH` (mode `0600`).
   - Stoke signs 10-minute RS256 JWTs in pure Rust, caches 1-hour installation access tokens in memory, and injects them via a host- and path-pinned ephemeral `credential.helper` (`stoke __git-cred`, mode `0600` temp file wiped on drop).

2. **Fine-grained Personal Access Token (`pat`):**
   - Create a repository-scoped fine-grained PAT with **Contents: Read and write** (and **Pull requests: Read and write** if using PR mode or conflict-PR recovery).
   - Set `git.auth.method: pat` (and `git.auth.username: x-access-token`, or `oauth2` for GitLab/Gitea/Forgejo HTTPS remotes) in `config/stoke.yaml`, and set `STOKE_GIT_TOKEN` in `.env`.

3. **SSH Deploy Key (`ssh_deploy_key`):**
   - Add a write-enabled Ed25519 deploy key on your repository and point the `origin` remote at `git@github.com:<owner>/<repo>.git`.
   - Set `git.auth.method: ssh_deploy_key` in `config/stoke.yaml`, and set `STOKE_GIT_SSH_PRIVATE_KEY` or `STOKE_GIT_SSH_PRIVATE_KEY_PATH` (`chmod 600`) in `.env`.
   - Stoke runs OpenSSH isolated from ambient config (`-F /dev/null`, `GlobalKnownHostsFile=/dev/null`, `IdentitiesOnly=yes`, `StrictHostKeyChecking=yes`, `BatchMode=yes`, `ForwardAgent=no`) against embedded official GitHub SSH host keys (`Ed25519`/`ECDSA`/`RSA`). For non-GitHub SSH hosts, configure `git.auth.ssh_known_hosts_path` in `config/stoke.yaml` or `STOKE_GIT_SSH_KNOWN_HOSTS_PATH` in `.env` (read-only from HTTP; `none` and `/dev/null` are rejected). Note that SSH deploy keys cannot call the GitHub Pull Requests API.

4. **GitHub Enterprise Server (`github_api_base_url`):**
   - Configure `git.auth.github_api_base_url` in `config/stoke.yaml` or `STOKE_GIT_GITHUB_API_BASE_URL` in `.env` (must be `https://`, SSRF-checked and DNS-pinned). This setting is read-only in the Control Panel so `.env` credentials can never be redirected over HTTP.

### Protected branches, conflicts & CI loop safety

- **No force-push:** Stoke pushes strictly with `git push --atomic --porcelain` and never uses `--force` or `--force-with-lease`.
- **Protected branches (`GH006` / `GH013`):** Set `git.push_mode: pull_request` (`git.pr_branch: stoke/content`, optional `git.pr_draft: true`) so editorial updates push to a CMS branch and open or update a Pull Request against `git.branch` without relaxing branch protection rules.
- **Conflict recovery (`conflict_strategy`):** Choose `fail_fast`, `rebase_or_fail`, or `rebase_then_pr`. Any rebase conflict immediately runs `git rebase --abort` so conflict markers are never left in Markdown/YAML; with `rebase_then_pr` (or the one-click **Push to branch & open PR** button in `/cp/git`), Stoke pushes `HEAD` to `<pr_branch_prefix>conflict-<ulid>` and opens a PR listing conflicted files.
- **CI loop prevention:** `git.commit_ci_skip` defaults to `false` because GitHub Actions skips required status checks on `[skip ci]` commits, leaving Pull Requests permanently stuck in `"Pending"`. Enable `commit_ci_skip: true` only for direct-push workflows without required PR checks; otherwise filter workflows in `.github/workflows/*.yml` with `if: github.actor != 'stoke-cms[bot]'` (matching your App slug) or `paths-ignore: ['content/**']`.

### Persistent working-tree & multi-node caveats (`git.transport: local_cli`)

Local working-tree Git automation (`git.transport: local_cli`) requires a persistent `.git` directory writable by both `stoke serve` and `stoke queue:work` on a single writer node. When running with Docker Compose, build with `STOKE_DOCKER_INCLUDE_GIT=true` and layer `docker-compose.git.yml` so `./.git` is mounted into both `stoke` and `worker` (`STOKE_DOCKER_INCLUDE_GIT=true docker compose -f docker-compose.yml -f docker-compose.git.yml --profile worker up -d --build`) and ensure `./.git` is writable by the runtime UID (`10001`). On zero-downtime symlinked deploy setups (timestamped `releases/` folders), keep the Git working tree in a persistent directory outside ephemeral release snapshots. On multi-replica or ephemeral-disk PaaS environments (such as Laravel Cloud or horizontally scaled containers), use **`git.transport: github_api`** (see §4 above) instead of `local_cli`, as it commits durably from PostgreSQL via GitHub's Git Data REST API without requiring a local `.git` directory or shared disk.

## 7. Forms Engine, Connect mailers, anti-spam & retention

Stoke stores form definitions (`content/forms/*.yaml`) and form-safe Blueprints (`blueprints/forms/*.yaml`) in Git, while visitor submissions, Connect delivery logs, internal notes, and private upload records live in SQLite/PostgreSQL (`storage/app/private/form-uploads/` stays strictly outside `public/` and Git).

### Mail, Slack, Webhook & CAPTCHA environment variables

All credentials and webhook secrets live strictly in `.env` — `content/forms/*.yaml` references only environment variable names (`*_env`):

- **Email delivery (`laravel::mail` + custom pure-Rust `lettre` SMTP):**
  - `MAIL_MAILER=smtp|resend|ses|log|failover` (`MAIL_FROM_ADDRESS`, `MAIL_FROM_NAME`)
  - **SMTP (`lettre`, `rustls`, zero OpenSSL):** `MAIL_HOST`, `MAIL_PORT` (`587` STARTTLS or `465` TLS), `MAIL_USERNAME`, `MAIL_PASSWORD`, `MAIL_ENCRYPTION=starttls|tls|none`
  - **Resend / SES:** `RESEND_API_KEY` or `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_DEFAULT_REGION`
- **Slack Connect:** Per-rule `.env` webhook URL (for example `STOKE_SLACK_EDITORIAL_WEBHOOK=https://hooks.slack.com/services/...`) or `SLACK_BOT_TOKEN` for channel delivery.
- **Form Webhooks:** Per-rule HMAC signing secret env var (for example `STOKE_FORM_CRM_SECRET`).
- **Anti-Spam CAPTCHA providers (optional, fail-closed):**
  - Cloudflare Turnstile: `TURNSTILE_SITE_KEY`, `TURNSTILE_SECRET_KEY`
  - hCaptcha: `HCAPTCHA_SITE_KEY`, `HCAPTCHA_SECRET_KEY`
  - Self-hosted Altcha (zero third-party network calls): `ALTCHA_HMAC_KEY`

### Queue workers & retention pruning

- **Queue subscription:** Run `stoke queue:work --queue=default,workflows,webhooks,mail,ai,git` so `DeliverFormEmailJob`, `DeliverFormSlackJob`, and `DeliverFormWebhookJob` execute asynchronously with retries, delivery receipts, and automatic cleanup of `ephemeral_email_only` attachments once all email jobs settle.
- **CLI operations:** Inspect forms with `stoke forms:list [--json]`, export formula-safe submissions with `stoke forms:export <handle> --format csv|json [--redact-pii]`, and prune expired submissions/spam/ephemeral uploads with `stoke forms:prune [--form <handle>] [--dry-run]` (also executed daily by `stoke maintenance:prune`).
