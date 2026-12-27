# Deployment Guide

> **Framework status:** Stoke runs on `laravel-rust` `v0.5.0` (public beta). Run `cargo test --workspace` and test upgrades on staging before rolling out.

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
| `APP_KEY` | Yes | Encryption and session key (`stoke key:generate`). |
| `APP_LOCALE` / `APP_FALLBACK_LOCALE` | Optional | Default application locale and fallback locale (default `en`) used by `laravel::lang`, `stoke lang:publish <locale>`, and public template `__(...)` / `trans_choice(...)` helpers. |
| `STOKE_MEDIA_SIGNING_KEY` | Recommended | Dedicated HMAC-SHA256 key for `/img/custom/*` signed image URLs. Falls back to `APP_KEY` if unset; keeping it separate lets you rotate it without invalidating sessions. |
| `DB_CONNECTION` | Yes | `sqlite` (default single-node) or `pgsql` (multi-node). |
| `DB_DATABASE` / `DATABASE_URL` | Yes | Path to SQLite file (e.g. `/var/lib/stoke/storage/stoke.sqlite`) or Postgres connection URI. |
| `BROADCAST_CONNECTION` | Optional | `reverb` for split-screen Live Preview, co-editor presence, and `.live()` AI Inbox; `discard` to fall back to HTTP polling. |
| `REVERB_APP_ID`, `REVERB_APP_KEY`, `REVERB_APP_SECRET`, `REVERB_HOST`, `REVERB_PORT`, `REVERB_SCHEME`, `REVERB_APP_ALLOWED_ORIGINS` | When `BROADCAST_CONNECTION=reverb` | Reverb WebSocket credentials, internal server-to-Reverb endpoint (`REVERB_HOST=127.0.0.1` behind a proxy or `REVERB_HOST=reverb` in Compose), and allowed browser origins (`reverb:start` defaults `REVERB_APP_ALLOWED_ORIGINS` to `*`, so restrict it to your CP hostname in production). `REVERB_APP_SECRET` and `REVERB_APP_ID` are never sent to browsers. |
| `STOKE_REVERB_PUBLIC_URL` | Optional (Recommended with proxy/Docker) | Browser-facing Reverb origin (`ws://`, `wss://`, `http://`, or `https://`, e.g. `wss://cms.example.com` behind Caddy/Nginx or `ws://localhost:8080` in Compose). Separates browser WebSockets and CP CSP `connect-src` from internal `REVERB_HOST`. Fails closed if malformed. |
| `STOKE_REVERB_ALLOWED_ORIGINS`, `STOKE_REVERB_UPGRADE_RPM`, `STOKE_REVERB_API_RPM` | Optional | Extra comma-separated RFC 6454 origins for `ReverbHardeningMiddleware` (which ignores bare `*` in `REVERB_APP_ALLOWED_ORIGINS` and checks `Origin` on `/app/{key}`), plus per-IP upgrade (default `60`/min) and `/apps/*` API (default `600`/min) rate limits. |
| `STOKE_TRUSTED_PROXIES` | Recommended behind Caddy/Nginx/Herd TLS | Fail-closed comma-separated proxy IPs/CIDRs (e.g. `127.0.0.1` or `10.0.0.0/8`) trusted for `X-Forwarded-For` and `X-Forwarded-Proto` across HTTP (`TrustProxies`) and `ReverbHardeningMiddleware`. Unset by default (all `X-Forwarded-*` headers stripped). Required behind a TLS-terminating proxy so `Redirect::back()` keeps `https://` and Control Panel Inertia history encryption enables. |
| `STOKE_AUTH_REMEMBER_DAYS` | Optional | Override `auth.remember_days` (default `30` days, max `400`). |
| `STOKE_PRUNE_AUTOSAVES_DAYS`, `STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS`, `STOKE_PRUNE_AUDIT_LOGS_DAYS`, `STOKE_PRUNE_AI_CONVERSATIONS_DAYS` | Optional | Retention windows in days for daily `stoke maintenance:prune` (`30`, `30`, `90`, `30` by default; `0` disables pruning for that table). |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_DEFAULT_REGION`, `AWS_PREFIX`, `AWS_ENDPOINT`, `AWS_URL`, `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_CONNECT_TIMEOUT_MS`, `AWS_TIMEOUT_MS` | When `storage.disks.*.driver: s3` | S3/R2/MinIO credentials, prefix, path-style, and timeout fallbacks mapped into `S3Disk` alongside `config/stoke.yaml` (`STOKE_S3_CONNECT_TIMEOUT_MS` and `STOKE_S3_TIMEOUT_MS` also supported). |
| `STOKE_CACHE_ENABLED` / `STOKE_CACHE_TTL_SECONDS` | Optional | In-memory tag-invalidated static HTML cache (`true`, default TTL `3600` seconds). |
| `STOKE_GIT_ENABLED`, `STOKE_GIT_AUTO_COMMIT`, `STOKE_GIT_TRACK_MEDIA`, `STOKE_GIT_BRANCH` | Optional | Override `git.*` settings from `config/stoke.yaml`. `git.track_media` defaults to `true` (tracks the configured local media folder and `.meta/*.yaml` sidecars in CP Git status, diffs, commits, and auto-commits; set `false` to exclude media files from Git). Has no effect for non-local disks such as S3. |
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

### Upgrading an existing site (`stoke upgrade`)

To upgrade both the `stoke` binary and your site workspace in one step:

```bash
# Preview available binary updates, pending migrations, outdated skills, and advisories
stoke upgrade --dry-run

# Upgrade the binary (verified against SHA256SUMS.txt) and apply site upgrades
stoke upgrade
```

`stoke upgrade` checks GitHub Releases for a newer binary, verifies its SHA-256 digest against `SHA256SUMS.txt`, runs a pre-swap `--version` smoke check, atomically replaces the executable, and re-execs into the site upgrade pass:

1. Checks Git working-tree cleanliness (warns on uncommitted edits without aborting).
2. Creates a consistent, owner-only (`0600`) online SQLite backup (`VACUUM INTO`) in `storage/backups/` whenever migrations are pending (`--no-backup` skips).
3. Applies pending operational SQL migrations (`--skip-migrations` skips).
4. Synchronizes Stoke's 6 embedded `.agents/skills/stoke-*/SKILL.md` files (preserving custom skills).
5. Reports drift in editable companion files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `herd.yml`, `.env.example`) without overwriting them — pass `--sync-scaffold` to refresh them (never touches `.env`, `config/stoke.yaml`, schemas, content, or templates).
6. Checks for stale on-disk Control Panel overrides (`public/vendor/stoke-cp/`, `resources/views/app.html`), `.env` hygiene, worker queue flags, and missing Vite builds.
7. Rebuilds the operational FTS5 search index (`content_fts`, plus `--semantic` for vector embeddings; `--skip-reindex` skips).
8. Finishes with `stoke validate` (`--strict`, `--skip-links`, or `--skip-validate`).

For container, PaaS, or package-managed deployments where you swap the binary/image yourself, pass `--site-only`:

```bash
stoke upgrade --site-only --strict
```

For CI drift checks (exits `1` if a binary update, pending migration, outdated skill, or validation error exists):

```bash
stoke upgrade --check --json
```

If an older `stoke` binary rejects an unknown key in `config/stoke.yaml` written by a newer release (for example, `git.track_media`), update the binary first with `stoke upgrade --binary-only` — it skips loading the site configuration — and then run `stoke upgrade --site-only`.

> **Upgrade notes (`laravel-rust v0.1.5` -> `v0.5.0`):**
> - Run `stoke migrate --force` on deploy to apply `2026_12_20_000011_add_jobs_queue_id_index` (`jobs(queue, id)`), `2026_12_20_000012_create_webhook_deliveries` (`webhook_deliveries`), and the three `v0.5.0` AI operational migrations: `2026_12_22_000013_create_agent_conversations_tables` (`agent_conversations` and `agent_conversation_messages`), `2026_12_22_000014_create_entry_embeddings` (`entry_embeddings` — uses the optional `pgvector` extension on PostgreSQL when installed, with automatic binary `embedding_blob` cosine similarity fallback on vanilla PostgreSQL and SQLite), and `2026_12_25_000015_create_ai_proposals` (`ai_proposals`).
> - Outgoing webhooks run on the `webhooks` queue (`DeliverWebhookJob` / `DeliverDeployWebhookJob`), background AI jobs (such as `ReindexEntryEmbeddingJob` and `ReconcileSemanticEmbeddingsJob`) run on the `ai` queue, and durable workflows run on `default`. Update workers to `stoke queue:work --queue=default,workflows,webhooks,ai` so webhooks, AI jobs, and workflows all drain alongside any in-flight `v0.2.0` `workflows`-queue jobs. In `v0.5.0`, `unique_for` deploy-hook absorption returns `Ok(None)` and suppresses phantom `WebhookDispatched` events.
> - `ReverbHardeningMiddleware` ignores Reverb's `*` default on `REVERB_APP_ALLOWED_ORIGINS` and validates browser upgrade `Origin` against `sites[].url`, `APP_URL`, `STOKE_REVERB_ALLOWED_ORIGINS`, and non-wildcard `REVERB_APP_ALLOWED_ORIGINS`. Make sure Reverb containers/units can read `config/stoke.yaml` and the shared cache store (`storage/stoke.sqlite`, Postgres, or Redis).
> - Behind Caddy or Nginx, set `STOKE_TRUSTED_PROXIES=127.0.0.1` (or your proxy CIDR) so per-IP rate limits (`cp:login`, Reverb upgrades — both bucketed by IPv6 `/64` in `v0.5.0`) and `Redirect::back()` HTTPS checks see the real client IP and scheme.
> - `laravel-rust v0.5.0` enables `laravel::lang` (`APP_LOCALE` / `APP_FALLBACK_LOCALE`, `stoke lang:publish <locale>`, multi-site `__(...)` / `trans_choice(...)`) and compiles the `ai` feature lazily (zero AI keys required at boot).
> - `laravel-rust v0.4.0+` checks an `expires` timestamp on remember-me cookies; pre-`v0.4.0` remember-me cookies require a one-time re-login once the current session expires.
> - Unattended production runs of `stoke queue:clear` now prompt for confirmation unless you pass `--force`.

## 2. Single-binary VPS deployment (`systemd` + reverse proxy)

### Option A: Prebuilt release binary (recommended)

[GitHub Releases](https://github.com/reachweb/stoke/releases) ships tarballs (`stoke-<tag>-<target>.tar.gz`) and `SHA256SUMS.txt` for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`, with the Control Panel (`public/vendor/stoke-cp/` and `resources/views/app.html`) embedded in the binary.

```bash
VERSION="v0.3.0"
TARGET="x86_64-unknown-linux-gnu" # or aarch64-unknown-linux-gnu

curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"

sudo install -d -o stoke -g stoke /srv/stoke/bin
sudo install -m 755 -o stoke -g stoke "stoke-${VERSION}-${TARGET}/stoke" /srv/stoke/bin/stoke
```

### Option B: Build from source

Requires Rust `1.99+` (Edition `2024`), Node.js `22+` (for the embedded Control Panel), a C toolchain (`gcc`/`clang` for bundled `rusqlite` and `aws-lc-rs`), `nasm` on `x86_64` Linux (for `ravif` SIMD), and `cmake` if `aws-lc-rs` falls back to its CMake build (such as under `AWS_LC_SYS_NO_ASM=1` or custom targets).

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

For scheduled publishing, editorial workflows, outgoing webhooks, or background AI indexing, run a worker unit alongside `stoke.service`:

```ini
ExecStart=/srv/stoke/bin/stoke queue:work --queue=default,workflows,webhooks,ai
```

To run the daily `maintenance:prune` schedule (pruning expired `draft_autosaves`, old `webhook_deliveries`, and aged `audit_logs` per `STOKE_PRUNE_*_DAYS`), either run `stoke schedule:work` as a sidecar unit or invoke `stoke schedule:run` every minute via cron or a systemd timer:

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

- **Slim runtime (`runtime`):** `ghcr.io/reachweb/stoke:0.3.0`, `ghcr.io/reachweb/stoke:0.3`, `ghcr.io/reachweb/stoke:latest`
- **Distroless runtime (`runtime-distroless`):** `ghcr.io/reachweb/stoke:0.3.0-distroless`, `ghcr.io/reachweb/stoke:0.3-distroless`, `ghcr.io/reachweb/stoke:distroless`

```bash
# Pull the slim runtime (or :0.3.0-distroless for distroless)
docker pull ghcr.io/reachweb/stoke:0.3.0

# Run migrations and start Stoke against your site directory
docker run --rm --env-file .env \
  -v "$(pwd)/storage:/app/storage" \
  ghcr.io/reachweb/stoke:0.3.0 migrate --force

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
  ghcr.io/reachweb/stoke:0.3.0
```

To use the GHCR image with `docker-compose.yml` instead of building locally, point `image:` (or `docker-compose.override.yml`) at `ghcr.io/reachweb/stoke:0.3.0` and run `docker compose up -d`.

### Image targets (`Dockerfile`)

The `rust-builder` stage (`rust:1.99-bookworm`) installs `nasm` (for `ravif` x86_64 SIMD) and `cmake` so `aws-lc-rs` (with `OPENSSL_SMALL` under `opt-level=s`) and bundled `rusqlite` build for `linux/amd64` and `linux/arm64` without leaking build tools into the runtime images.

- **`runtime` (default, `debian:bookworm-slim`):** Runs as non-root `stoke` (UID `10001`) with `ca-certificates` and `curl` for the `/up` `HEALTHCHECK`. Pass `--build-arg INCLUDE_GIT=true` only if you need in-CP Git commits (`git.enabled: true`); `git` adds about 35–40 MB to the image.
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

Stoke uses the standard `laravel-rust` crate layout (`Cargo.toml`, `src/main.rs`, `src/app.rs`, `database/migrations/`, `public/vendor/stoke-cp/` for the CP, `public/build/` for your site frontend, and `/up` for health checks). For Laravel Cloud, Fly.io, Railway, or Render:

- **Build command:** `npm ci && npm run build && cargo build --release --locked --bin stoke` (or build from `Dockerfile`).
- **Pre-deploy command:** `stoke migrate --force`.
- **Start command:** `stoke serve --host 0.0.0.0 --port ${PORT:-8000}`.
- **Health check:** `GET /up` (`200 OK`, no session or DB overhead).
- **Multi-replica / ephemeral disks:** Keep flat-file content in Git, use PostgreSQL (`DB_CONNECTION=pgsql`) for operational tables, and configure an S3-compatible disk (`storage.disks.*.driver: s3`) for uploads.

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

- Run a queue worker polling `default`, `workflows`, `webhooks`, and `ai` (`stoke queue:work --queue=default,workflows,webhooks,ai` or `docker compose --profile worker up -d`) so `DeliverWebhookJob`, `DeliverDeployWebhookJob`, and background AI jobs drain and log delivery history to `webhook_deliveries`.
- Set `coalesce_seconds` (e.g. `30`–`300`) on deploy hooks in `config/webhooks.yaml` to batch rapid multi-entry editorial or MCP edits into one deploy trigger, scheduling a follow-up rebuild if another edit arrives mid-delivery.
