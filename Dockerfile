# syntax=docker/dockerfile:1.7
# =============================================================================
# Stoke CMS — Multi-Stage Production Dockerfile
# =============================================================================
# Targets:
#   - `runtime` (default): minimal debian:bookworm-slim non-root image with
#     ca-certificates, curl healthcheck (/up), and optional git + openssh-client (INCLUDE_GIT=true).
#   - `runtime-distroless`: ultra-lean gcr.io/distroless/cc-debian12:nonroot
#     image (size-optimized LTO + stripped binary, zero shell/package manager;
#     use external HTTP /up probes).
#
# Notes:
#   - Never bake `.env`, `APP_KEY`, `STOKE_MEDIA_SIGNING_KEY`, or `storage/stoke.sqlite`
#     into the image. Supply secrets at runtime via environment variables or secret mounts.
#   - Setting `--build-arg INCLUDE_GIT=true` installs `git` (~35-40 MB overhead) for
#     deployments that enable in-CP flat-file commits (`git.enabled: true`).

ARG NODE_VERSION=22-alpine
ARG RUST_VERSION=1.99-bookworm

# -----------------------------------------------------------------------------
# Stage 1: Build Control Panel frontend assets (Vite + React 19 + Tailwind v4)
# -----------------------------------------------------------------------------
FROM node:${NODE_VERSION} AS frontend-builder

WORKDIR /app

COPY package.json package-lock.json tsconfig.json vite.config.ts vite.forms.config.ts ./
RUN npm ci --no-audit --no-fund

COPY resources ./resources
RUN npm run build

# -----------------------------------------------------------------------------
# Stage 2: Compile stripped Rust release binary (`stoke`)
# -----------------------------------------------------------------------------
FROM rust:${RUST_VERSION} AS rust-builder

WORKDIR /app

# Install build-only native toolchains in the builder stage (excluded from runtime images):
# - `nasm` for `ravif` x86_64 SIMD assembly.
# - `cmake` (alongside the base image's GCC/C toolchain) so `aws-lc-rs` / `aws-lc-sys` builds
#   cleanly both via its default `cc` path and whenever it falls back to CMake (e.g. `NO_ASM` or
#   non-pregenerated targets).
RUN apt-get update \
    && apt-get install -y --no-install-recommends nasm cmake \
    && rm -rf /var/lib/apt/lists/*

# Copy workspace manifests, build script, source crates, embedded migrations, brand favicon,
# embedded `.agents/skills/*/SKILL.md`, test/bench target stubs referenced in Cargo.toml,
# and compiled Control Panel assets so `build.rs` embeds them directly into `stoke`.
COPY Cargo.toml Cargo.lock build.rs ./
COPY crates ./crates
COPY src ./src
COPY database ./database
COPY resources/brand ./resources/brand
COPY resources/views ./resources/views
COPY .agents/skills ./.agents/skills
COPY tests ./tests
COPY benches ./benches
COPY --from=frontend-builder /app/public/vendor/stoke-cp ./public/vendor/stoke-cp
COPY --from=frontend-builder /app/public/vendor/stoke-forms ./public/vendor/stoke-forms

# Size-optimized stripped release build for minimal container footprint (zero effect on local dev builds).
ENV CARGO_PROFILE_RELEASE_LTO=thin \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
    CARGO_PROFILE_RELEASE_OPT_LEVEL=s \
    CARGO_PROFILE_RELEASE_STRIP=symbols

RUN cargo build --release --locked --bin stoke \
    && strip /app/target/release/stoke

# Prepare non-root writable workspace layout for distroless & slim targets.
RUN mkdir -p \
    /rootfs/app/blueprints \
    /rootfs/app/fieldsets \
    /rootfs/app/blocks \
    /rootfs/app/content \
    /rootfs/app/templates \
    /rootfs/app/storage/app/public/assets \
    /rootfs/app/storage/app/private/form-uploads \
    /rootfs/app/storage/cache/images \
    /rootfs/app/storage/cache/html \
    /rootfs/app/storage/logs

# -----------------------------------------------------------------------------
# Stage 3a: Ultra-lean Distroless Runtime (LTO + stripped binary, zero shell)
# Build with: `docker build --target runtime-distroless -t stoke:distroless .`
# -----------------------------------------------------------------------------
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime-distroless

WORKDIR /app

ENV APP_ENV=production \
    APP_DEBUG=false \
    DB_CONNECTION=sqlite \
    DB_DATABASE=/app/storage/stoke.sqlite \
    STOKE_CP_PREFIX=/cp

COPY --from=rust-builder --chown=65532:65532 /rootfs/app /app
COPY --from=rust-builder /app/target/release/stoke /usr/local/bin/stoke
COPY --from=frontend-builder --chown=65532:65532 /app/public/vendor/stoke-cp /app/public/vendor/stoke-cp
COPY --from=frontend-builder --chown=65532:65532 /app/public/vendor/stoke-forms /app/public/vendor/stoke-forms
COPY --chown=65532:65532 resources/views/app.html /app/resources/views/app.html
COPY --chown=65532:65532 config/stoke.yaml /app/config/stoke.yaml

USER 65532:65532

EXPOSE 8000

ENTRYPOINT ["/usr/local/bin/stoke"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8000"]

# -----------------------------------------------------------------------------
# Stage 3b: Minimal Debian Slim Runtime (default; includes /up HEALTHCHECK)
# Optional Git commit support: `docker build --build-arg INCLUDE_GIT=true .`
# -----------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

ARG INCLUDE_GIT=false

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && if [ "$INCLUDE_GIT" = "true" ]; then \
         apt-get install -y --no-install-recommends git openssh-client; \
       fi \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 stoke \
    && useradd --system --uid 10001 --gid 10001 --home-dir /app --shell /usr/sbin/nologin stoke

WORKDIR /app

ENV APP_ENV=production \
    APP_DEBUG=false \
    DB_CONNECTION=sqlite \
    DB_DATABASE=/app/storage/stoke.sqlite \
    STOKE_CP_PREFIX=/cp

COPY --from=rust-builder --chown=10001:10001 /rootfs/app /app
COPY --from=rust-builder /app/target/release/stoke /usr/local/bin/stoke
COPY --from=frontend-builder --chown=10001:10001 /app/public/vendor/stoke-cp /app/public/vendor/stoke-cp
COPY --from=frontend-builder --chown=10001:10001 /app/public/vendor/stoke-forms /app/public/vendor/stoke-forms
COPY --chown=10001:10001 resources/views/app.html /app/resources/views/app.html
COPY --chown=10001:10001 config/stoke.yaml /app/config/stoke.yaml

USER stoke:stoke

EXPOSE 8000

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["curl", "-fsS", "http://127.0.0.1:8000/up"]

ENTRYPOINT ["/usr/local/bin/stoke"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8000"]
