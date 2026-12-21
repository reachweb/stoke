# Stoke CMS — Deployment Guide

> **Framework status:** Stoke runs on `laravel-rust` `v0.4.0` (public beta). Test upgrades against `cargo test --workspace` and your staging environment before rolling out changes.

Stoke ships as a single compiled Rust binary (`stoke`) with the compiled Control Panel (`public/vendor/stoke-cp/`) and root Inertia shell embedded at build time (while still allowing on-disk `public/vendor/stoke-cp/` or `resources/views/app.html` overrides when desired, leaving `public/build/` and `public/hot` 100% owned by your public site). Because content lives in plain Markdown/YAML files and operational state lives in SQLite or PostgreSQL, you can deploy Stoke in four shapes:

1. **Single-binary Linux VPS** (`systemd` + Caddy or Nginx + SQLite WAL)
2. **Docker / Docker Compose** (`Dockerfile` + `docker-compose.yml` + optional Reverb & Postgres)
3. **Laravel Cloud / Managed PaaS** (container or Rust buildpack deployment)
4. **Hybrid Static Export + Headless / Private Control Panel** (`stoke build --static` -> Cloudflare Pages, Netlify, or S3)

---

## 1. Required Production Environment Variables

Never commit `.env` or bake secrets into container images. Stoke fails closed outside `APP_ENV=local` and `APP_ENV=testing` if required signing keys are missing.

| Variable | Required in Prod | Purpose |
| :--- | :---: | :--- |
| `APP_ENV` | Yes | Set to `production`. Disables Vite HMR CSP origins and ephemeral fallback keys. |
| `APP_DEBUG` | Yes | Set to `false`. |
| `APP_URL` | Yes | Public canonical origin (e.g. `https://cms.example.com`). Used for canonicals, cookies, and MCP `Host`/`Origin` allowlists. |
| `APP_KEY` | Yes | Application encryption/session key (`stoke key:generate`). |
| `STOKE_MEDIA_SIGNING_KEY` | Recommended | Dedicated HMAC-SHA256 key for `/img/custom/*` signed image URLs (falls back to `APP_KEY` if unset; rotating independently avoids invalidating sessions). |
| `DB_CONNECTION` | Yes | `sqlite` (default single-node) or `pgsql` (multi-node). |
| `DB_DATABASE` / `DATABASE_URL` | Yes | Path to SQLite file (e.g. `/var/lib/stoke/storage/stoke.sqlite`) or Postgres connection URI. |
| `BROADCAST_CONNECTION` | Optional | `reverb` for split-screen Live Preview, co-editor presence, and `.live()` AI Inbox; `discard` to degrade gracefully to HTTP polling. |
| `REVERB_APP_ID`, `REVERB_APP_KEY`, `REVERB_APP_SECRET`, `REVERB_HOST`, `REVERB_PORT`, `REVERB_SCHEME`, `REVERB_APP_ALLOWED_ORIGINS` | When `BROADCAST_CONNECTION=reverb` | Reverb WebSocket credentials, internal server-to-Reverb publishing endpoint (`REVERB_HOST=127.0.0.1` behind a reverse proxy or `REVERB_HOST=reverb` in Docker Compose), and allowed browser origins (`reverb:start` defaults `REVERB_APP_ALLOWED_ORIGINS` to `*`, so restrict it to your Control Panel hostname in production). `REVERB_APP_SECRET` and `REVERB_APP_ID` are never sent to browsers. |
| `STOKE_REVERB_PUBLIC_URL` | Optional (Recommended with proxy/Docker) | Browser-facing Reverb origin (`ws://` / `wss://` / `http://` / `https://`, e.g. `wss://cms.example.com` behind Caddy/Nginx or `ws://localhost:8080` in Docker Compose). Separates browser WebSockets and CP CSP `connect-src` from the internal `REVERB_HOST` publishing endpoint. Fails closed if malformed. |
| `STOKE_REVERB_ALLOWED_ORIGINS`, `STOKE_REVERB_UPGRADE_RPM`, `STOKE_REVERB_API_RPM` | Optional | Extra comma-separated RFC 6454 origins for `ReverbHardeningMiddleware` (which ignores bare `*` in `REVERB_APP_ALLOWED_ORIGINS` and enforces strict Origin matching on `/app/{key}`), plus per-IP upgrade (default `60`/min) and `/apps/*` API (default `600`/min) rate limits. |
| `STOKE_TRUSTED_PROXIES` | Recommended behind Caddy/Nginx | Fail-closed comma-separated proxy IPs/CIDRs (e.g. `127.0.0.1` or `10.0.0.0/8`) trusted for `X-Forwarded-For` / `X-Forwarded-Proto` across both HTTP (`TrustProxies`) and `ReverbHardeningMiddleware`. Unset by default (all `X-Forwarded-*` stripped). |
| `STOKE_AUTH_REMEMBER_DAYS` | Optional | Override `auth.remember_days` (default `30` days, max `400`). |
| `STOKE_PRUNE_AUTOSAVES_DAYS`, `STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS`, `STOKE_PRUNE_AUDIT_LOGS_DAYS` | Optional | Retention windows in days for daily `stoke maintenance:prune` (`30`, `30`, `90` by default; `0` disables pruning for that table). |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_DEFAULT_REGION`, `AWS_PREFIX`, `AWS_ENDPOINT`, `AWS_URL`, `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_CONNECT_TIMEOUT_MS`, `AWS_TIMEOUT_MS` | When `storage.disks.*.driver: s3` | S3/R2/MinIO credentials, prefix, path-style, and timeout fallbacks mapped into `S3Disk` alongside `config/stoke.yaml` (`STOKE_S3_CONNECT_TIMEOUT_MS` / `STOKE_S3_TIMEOUT_MS` also supported). |
| `STOKE_CACHE_ENABLED` / `STOKE_CACHE_TTL_SECONDS` | Optional | Enable in-memory tag-invalidated static HTML response cache (`true`, default TTL `3600` seconds). |
| `STOKE_MCP_ENABLED` | Optional | Enable/disable embedded MCP server (`true` / `false`). |
| `STOKE_MCP_HTTP_PATH` | Optional | Streamable HTTP mount path (default `/mcp`). |
| `STOKE_MCP_ALLOWED_ORIGINS` | When remote `/mcp` is used | Comma-separated explicit `Origin` allowlist (`https://cms.example.com,https://studio.example.com`). Never use `*`. |
| `STOKE_MCP_DRAFT_ONLY` | Recommended for public sites | Set `true` so remote MCP agents can only create/update drafts routed through the CP AI Approval Inbox (`/cp/ai-inbox`). |
| `STOKE_MCP_RATE_LIMIT_RPM` | Optional | Default per-token requests-per-minute ceiling (default `120`). |
| `SERVER_IDLE_TIMEOUT` | Optional | HTTP keep-alive idle timeout in seconds (`laravel-rust v0.3+` defaults to `75`). Keep upstream reverse-proxy keep-alive timeouts shorter (e.g., `60s`) so proxies close idle pooled connections cleanly before Stoke closes them; active requests, `/mcp` SSE streams, and WebSockets are unaffected. |

> **Upgrade rollout notes (`laravel-rust v0.1.5` -> `v0.4.0`):**
> - Run `stoke migrate --force` on deploy to apply `2026_12_20_000011_add_jobs_queue_id_index` (`jobs(queue, id)` composite index) and `2026_12_20_000012_create_webhook_deliveries` (`webhook_deliveries` telemetry table).
> - Outgoing webhooks run on the dedicated `webhooks` queue (`DeliverWebhookJob` / `DeliverDeployWebhookJob`), while durable editorial/scheduled workflows run on `default`. Update worker units to `stoke queue:work --queue=default,workflows,webhooks` so webhooks drain alongside workflows (and any in-flight `v0.2.0` `workflows`-queue jobs finish cleanly during upgrade).
> - `ReverbHardeningMiddleware` ignores Reverb's permissive `*` default on `REVERB_APP_ALLOWED_ORIGINS` and validates browser upgrade `Origin` against `sites[].url`, `APP_URL`, `STOKE_REVERB_ALLOWED_ORIGINS`, and non-wildcard `REVERB_APP_ALLOWED_ORIGINS`. Ensure Reverb containers/units have access to `config/stoke.yaml` and the shared cache store (`storage/stoke.sqlite` or Postgres/Redis).
> - Behind Caddy or Nginx, set `STOKE_TRUSTED_PROXIES=127.0.0.1` (or your proxy subnet CIDR) so per-IP rate limits (`cp:login`, Reverb upgrades) and `Redirect::back()` HTTPS origin checks see the real client IP and scheme.
> - `laravel-rust v0.4.0` validates an `expires` timestamp on remember-me cookies; pre-`v0.4.0` remember-me cookies will prompt a one-time re-login once the current session expires.
> - Unattended production invocations of `stoke queue:clear` now prompt for confirmation unless `--force` is passed.

---

## 2. Single-Binary VPS Deployment (`systemd` + Reverse Proxy)

### Option A: Download a Prebuilt Release Binary (Recommended)

Tagged releases publish stripped, self-contained tarballs (`stoke-<tag>-<target>.tar.gz`) plus `SHA256SUMS.txt` on [GitHub Releases](https://github.com/reachweb/stoke/releases) for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`. Each binary embeds the compiled Control Panel bundle (`public/vendor/stoke-cp/`) and `resources/views/app.html` shell so no separate CP asset sync is required.

```bash
VERSION="v0.2.1"
TARGET="x86_64-unknown-linux-gnu" # or aarch64-unknown-linux-gnu

curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/stoke-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "https://github.com/reachweb/stoke/releases/download/${VERSION}/SHA256SUMS.txt"
grep "stoke-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | sha256sum -c -
tar -xzf "stoke-${VERSION}-${TARGET}.tar.gz"

sudo install -d -o stoke -g stoke /srv/stoke/bin
sudo install -m 755 -o stoke -g stoke "stoke-${VERSION}-${TARGET}/stoke" /srv/stoke/bin/stoke
```

### Option B: Build Release Artifacts from Source

Prerequisites: Rust `1.99+` (Edition `2024`), Node.js `22+` (for compiling the embedded Control Panel bundle), a C compiler toolchain (`gcc`/`clang` for bundled `rusqlite`/SQLite and `aws-lc-rs`), `nasm` (on `x86_64` Linux for `ravif` SIMD assembly), and `cmake` (if `aws-lc-rs` falls back to its CMake builder, e.g. under `AWS_LC_SYS_NO_ASM=1` or custom targets).

```bash
# Build Control Panel assets first so `build.rs` embeds `public/vendor/stoke-cp/` into `stoke`
npm ci && npm run build

# Build stripped release binary (outputs target/release/stoke)
cargo build --release --locked --bin stoke
strip target/release/stoke
```

### Server Directory Layout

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

### `systemd` Units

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

If you use durable scheduled publishing, editorial workflows, or outgoing webhooks, run a worker unit alongside `stoke.service` polling `default`, `workflows`, and `webhooks` queues:

```ini
ExecStart=/srv/stoke/bin/stoke queue:work --queue=default,workflows,webhooks
```

To run Stoke's daily `maintenance:prune` schedule (cleaning expired `draft_autosaves`, old `webhook_deliveries`, and aged `audit_logs` per `STOKE_PRUNE_*_DAYS`), either run `stoke schedule:work` as a lightweight sidecar unit or invoke `stoke schedule:run` every minute via cron/systemd timer:

```cron
* * * * * stoke cd /srv/stoke && /srv/stoke/bin/stoke schedule:run >> /srv/stoke/storage/logs/schedule.log 2>&1
```

Enable and verify:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now stoke stoke-reverb
curl -fsS http://127.0.0.1:8000/up
```

### Reverse Proxy (Caddy)

Caddy handles TLS automatically and proxies both HTTP traffic and Reverb WebSocket upgrades (`/app/*`). Set `REVERB_HOST=127.0.0.1`, `REVERB_PORT=8080`, `REVERB_SCHEME=http` (for internal publishing), `STOKE_REVERB_PUBLIC_URL=wss://example.com` (for browser WebSockets and CP CSP `connect-src`), and `REVERB_APP_ALLOWED_ORIGINS=example.com` in `.env`:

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

### Reverse Proxy (Nginx)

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

### SQLite WAL Backups

Flat-file content (`content/`, `blueprints/`, `fieldsets/`, `blocks/`, `templates/`, `config/`, and asset `.meta/*.yaml` sidecars) is backed up naturally via Git. For the operational SQLite database (`users`, `roles`, `mcp_tokens`, `audit_logs`, `editorial_reviews`, `revisions`), use SQLite's online backup command rather than raw `cp` so WAL frames are captured consistently:

```bash
sqlite3 /srv/stoke/storage/stoke.sqlite ".backup '/var/backups/stoke/stoke-$(date -u +%Y%m%dT%H%M%SZ).sqlite'"
```

---

## 3. Docker & Docker Compose Deployment

### Prebuilt Multi-Arch Container Images (GHCR)

Every tagged release publishes multi-architecture (`linux/amd64` and `linux/arm64`) images to GitHub Container Registry (`ghcr.io/reachweb/stoke`) directly from [`Dockerfile`](../Dockerfile), with Control Panel assets both served from `/app/public/vendor/stoke-cp` and embedded inside `/usr/local/bin/stoke`:

- **Default slim runtime (`runtime`)**: `ghcr.io/reachweb/stoke:0.2.1`, `ghcr.io/reachweb/stoke:0.2`, `ghcr.io/reachweb/stoke:latest`
- **Distroless runtime (`runtime-distroless`)**: `ghcr.io/reachweb/stoke:0.2.1-distroless`, `ghcr.io/reachweb/stoke:0.2-distroless`, `ghcr.io/reachweb/stoke:distroless`

```bash
# Pull the slim runtime (or :0.2.1-distroless for distroless)
docker pull ghcr.io/reachweb/stoke:0.2.1

# Run migrations and start Stoke against your site directory
docker run --rm --env-file .env \
  -v "$(pwd)/storage:/app/storage" \
  ghcr.io/reachweb/stoke:0.2.1 migrate --force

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
  ghcr.io/reachweb/stoke:0.2.1
```

To use the prebuilt GHCR image with `docker-compose.yml` instead of building locally, replace `image: stoke-cms:local` (or add a `docker-compose.override.yml`) pointing at `ghcr.io/reachweb/stoke:0.2.1` and run `docker compose up -d`.

### Multi-Stage Image Targets (`Dockerfile`)

The ephemeral `rust-builder` stage (`rust:1.99-bookworm`) installs `nasm` (for `ravif` x86_64 SIMD) and `cmake` alongside the base C toolchain so `aws-lc-rs` (TLS/post-quantum crypto, with `OPENSSL_SMALL` under `opt-level=s`) and bundled SQLite (`rusqlite`) build cleanly for both `linux/amd64` and `linux/arm64` without leaking any build tools into the runtime images.

- **`runtime` (default, `debian:bookworm-slim`)**: Runs as non-root `stoke` (UID `10001`), includes `ca-certificates` and `curl` for built-in `/up` `HEALTHCHECK`. Pass `--build-arg INCLUDE_GIT=true` only if you need in-CP Git commits (`git.enabled: true`); note that installing `git` adds roughly 35–40 MB to the runtime image.
- **`runtime-distroless` (`gcr.io/distroless/cc-debian12:nonroot`)**: Runs as UID `65532` with zero shell or package manager, built with `LTO=thin`, `opt-level=s`, and stripped symbols to keep the single-binary + `public/vendor/stoke-cp/` + distroless runtime image compact (typically ~45–60 MB depending on architecture, bundling SQLite, PostgreSQL, S3, SIMD WebP/AVIF, `gix`, and `rmcp`). Pair with orchestrator HTTP health probes against `GET /up`.

```bash
# Default slim runtime (with /up HEALTHCHECK)
docker build -t stoke-cms:latest .

# Ultra-lean distroless runtime
docker build --target runtime-distroless -t stoke-cms:distroless .
```

### Self-Hosted Compose Stack (`docker-compose.yml`)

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

---

## 4. Laravel Cloud & Managed PaaS Notes

Stoke follows the standard `laravel-rust` root crate layout (`Cargo.toml`, `src/main.rs`, `src/app.rs`, `database/migrations/`, `public/vendor/stoke-cp/` for the CP and `public/build/` for your site frontend, health endpoint `/up`). When deploying to Laravel Cloud, Fly.io, Railway, or Render:

- **Build command:** `npm ci && npm run build && cargo build --release --locked --bin stoke` (or deploy directly via the provided `Dockerfile`).
- **Release / pre-deploy command:** `stoke migrate --force`.
- **Start command:** `stoke serve --host 0.0.0.0 --port ${PORT:-8000}`.
- **Health check path:** `GET /up` (returns `200 OK` without session or database overhead).
- **Persistent storage / multi-replica note:** On ephemeral container filesystems (e.g. horizontal replicas), treat Git as the source of truth for flat-file content, attach PostgreSQL (`DB_CONNECTION=pgsql`) for operational tables, and configure an S3-compatible disk (`storage.disks.*.driver: s3`) for uploaded assets.

---

## 5. Hybrid Static Export (`stoke build --static`) + Headless / Private CP

Stoke can run its Control Panel and MCP server privately (locally, behind VPN, or on an internal admin host) while publishing a 100% static, zero-JS bundle to an edge CDN (Cloudflare Pages, Netlify, Vercel static output, or S3 + CloudFront).

### Generate the Static Bundle

```bash
# Validate first (fails on broken links, schema violations, or warnings)
stoke validate --strict

# Export all published routes, sitemap.xml, robots.txt, rss/*.xml, 404.html,
# and pre-rendered /img/* WebP/AVIF/JPEG derivatives into ./dist
stoke build --static --clean --out dist --base-url https://example.com
```

What `stoke build --static` guarantees:
- **Draft & schedule isolation:** Only `status: published` entries with `published_at <= now` are exported. `draft`, `in_review`, `scheduled`, `archived`, and future-dated entries are never written to `dist/`, `sitemap.xml`, or `rss/*.xml`.
- **Clean static URLs:** `/` -> `index.html`, `/about` -> `about/index.html`, `/articles/hello` -> `articles/hello/index.html`, `/404.html` -> `404.html`.
- **Pre-rendered images with static-host-safe paths:** Named presets (`/img/thumb/...`, `/img/og/...`) are written directly to `dist/img/{preset}/{path}`. Signed custom responsive transforms (`/img/custom/...?...`) emitted by `picture()` or `| image(...)` are pre-rendered into deterministic query-free files (`dist/img/custom/...-<hash>.webp`/`.avif`) and rewritten across `src`, `srcset`, `<source>`, and Open Graph meta tags.
- **Post-export integrity check:** Every exported HTML page is re-parsed from disk to confirm zero broken internal links or missing static image files inside `dist/`.

### Deploy `dist/` to Static Hosts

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

### Automated Rebuild Loop via Webhooks

Pair a private Stoke CP instance with `config/webhooks.yaml` (`entry.published`, `entry.updated`, `entry.deleted`) pointing at your CI deploy hook (Cloudflare Pages Deploy Hook, Netlify Build Hook, or GitHub Actions `repository_dispatch`) so every editorial publish triggers `stoke validate --strict && stoke build --static --clean --out dist --base-url https://example.com` automatically.

- Run a queue worker polling the `default`, `workflows`, and `webhooks` queues (`stoke queue:work --queue=default,workflows,webhooks` or `docker compose --profile worker up -d`) so queued `DeliverWebhookJob` / `DeliverDeployWebhookJob` dispatches drain reliably with delivery history recorded in `webhook_deliveries`.
- Set `coalesce_seconds` (e.g. `30`–`300`) on deploy-hook endpoints in `config/webhooks.yaml` to coalesce rapid multi-entry editorial or MCP batches into a single deploy trigger while automatically scheduling a follow-up rebuild if an edit lands mid-delivery.
