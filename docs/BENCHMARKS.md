# Performance Benchmarks & Baseline Metrics (`T6.2` / `R7.1` Wave 6)

> **Date recorded:** 2026-12-20  
> **Baseline stack:** `laravel-rust v0.4.0`, bundled `rusqlite 0.43.0` (`prepare_cached`, no `sqlx`), `aws-lc-rs 1.20.0`, `minijinja 2.24`  
> **Suites:** [`benches/content_engine.rs`](../benches/content_engine.rs) (Criterion `0.8.2`), [`tests/agent_benchmark/zero_to_site.rs`](../tests/agent_benchmark/zero_to_site.rs) (`R6.1` scorecard), and [`scripts/bench_http.sh`](../scripts/bench_http.sh)  
> **Summary:** All latency, memory, and agent-benchmark budgets pass on a 2,050-entry multi-collection corpus with zero validation errors. SQLite FTS5 search runs 6.4%–8.1% faster than the `v0.1.5` `sqlx` baseline.

## 1. Test environment

| Dimension | Value |
| :--- | :--- |
| **CPU** | Apple M4 Pro (12 cores, `arm64`) |
| **Memory** | 24 GiB unified RAM |
| **OS** | macOS 27.0.1 (`Build 26A434`) |
| **Rust Toolchain** | `rustc 1.100.1` / `cargo 1.100.1` (Rust Edition `2024`) |
| **Framework & Drivers** | `laravel-rust 0.4.0`, `rusqlite 0.43.0` (`bundled`, `cache`), `aws-lc-rs 1.20.0` |
| **Build Profile** | `bench` (`--release` optimizations enabled) |
| **Benchmark Harness** | `criterion 0.8.2` (`async_tokio`, `html_reports`) + `/usr/bin/time -l` |

## 2. Synthetic 2,050-entry corpus

`benches/content_engine.rs` generates a deterministic 2,050-entry flat-file repo inside a `TempDir` (leaving the Git workspace untouched) and asserts `graph.entries_by_id.len() == 2050` and `graph.validation_issues.is_empty()` before measuring:

| Content Type | Count | Route / Structure | Features Exercised |
| :--- | :---: | :--- | :--- |
| **`authors` collection** | 50 | `/authors/{slug}` | Markdown bio, `avatar` asset + sidecar, `seo` fieldset |
| **`pages` collection** | 200 | `/{parent_uri}/{slug}` | 20 root hubs × 9 nested children (`pages.yaml` tree), ancestor cascade inheritance, `hero` + `feature_grid` + `callout` Replicator blocks |
| **`articles` collection** | 1,200 | `/articles/{year}/{slug}` (`dated: true`) | Single-entry `author` relation, multi-entry `related_articles` relation, `tags` (20 terms) & `topics` (12 terms) taxonomies, `featured_image` asset, nested Replicator blocks, multi-section Markdown body, `seo` fieldset |
| **`docs` collection** | 600 | `/docs/{slug}` | `related_docs` relation, `tags`, `callout` Replicator blocks, technical Markdown body |
| **Total Entries** | **2,050** | — | Plus `site` global, `main` navigation, 32 taxonomy terms, 9 Zero-JS MiniJinja templates, procedural 1600×900 hero JPEG & 800×800 avatar JPEG with `.meta/*.yaml` sidecars |

## 3. Latency and throughput results

Criterion timings show bootstrapped 95% confidence intervals (`[low, median, high]`). Empirical `p50` / `p95` / `p99` values come from the same release binary run with `STOKE_BENCH_PERCENTILES=1`.

| Subsystem & Benchmark | Target Budget | Criterion Median (95% CI) | Empirical `p50` | Empirical `p95` | Empirical `p99` | Throughput | Status |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Cold Boot** — `ContentGraph::build` (2,050 entries) † | Fast cold boot | **77.4 ms** `[72.4, 86.2]` | 62.3 ms | — | — | 26,493 entries/s | **PASS** |
| **Cold Boot** — `ContentStore::open` (2,050 entries) † | Fast cold boot | **66.7 ms** `[66.4, 67.2]` | — | — | — | 30,724 entries/s | **PASS** |
| **Uncached SSR** — Rich Article Show (`author` + `related` + `tags` + `<picture>` + Replicator + `seo_head()` + BLAKE3 ETag) | **p99 < 2.0 ms** | **778.6 µs** `[776.5, 780.8]` | 0.758 ms | 0.865 ms | **0.923 ms** | 1,284 pages/s (1 core) | **PASS** |
| **Uncached SSR** — Nested Structured Page (ancestor cascade + 3 Replicator blocks + Markdown) | **p99 < 2.0 ms** | **324.5 µs** `[323.3, 325.7]` | 0.318 ms | 0.329 ms | **0.350 ms** | 3,082 pages/s (1 core) | **PASS** |
| **Uncached SSR** — Articles Archive Index (`collection('articles', sort='published_at:desc', limit=20)` over 1,200 articles) | **p99 < 2.0 ms** | **246.6 µs** `[245.9, 247.3]` | 0.245 ms | 0.258 ms | **0.320 ms** | 4,056 pages/s (1 core) | **PASS** |
| **Cached HTML** — `StaticHtmlCache` HIT (200 OK body lookup + ETag mismatch check) | **< 0.3 ms** | **164.8 ns** `[164.1, 165.9]` | < 0.001 ms | < 0.001 ms | **< 0.001 ms** | 6.07M hits/s | **PASS** |
| **Cached HTML** — `StaticHtmlCache` HIT (`If-None-Match` -> 304 Not Modified) | **< 0.3 ms** | **166.1 ns** `[165.5, 166.7]` | < 0.001 ms | < 0.001 ms | **< 0.001 ms** | 6.02M hits/s | **PASS** |
| **Cached HTML** — Reverse Tag Invalidation (`invalidate_tag` + re-insert) | Sub-millisecond | **783.1 ns** `[780.9, 785.7]` | — | — | — | 1.28M ops/s | **PASS** |
| **SQLite FTS5 Search (`rusqlite`)** — Global BM25 + `<mark>` Snippets (2,050 entries, limit 20) | **< 5.0 ms** | **1.673 ms** `[1.662, 1.689]` | 1.688 ms | 1.815 ms | **2.111 ms** | 598 queries/s | **PASS** |
| **SQLite FTS5 Search (`rusqlite`)** — Collection-Scoped Prefix Query (`articles`, limit 20) | **< 5.0 ms** | **1.399 ms** `[1.397, 1.402]` | — | — | — | 715 queries/s | **PASS** |
| **Media Transform** — Uncached Decode + `fast_image_resize` Lanczos3 Linear-u16 SIMD + WebP `q=82` (`1600×900 -> 800×500`) | Native SIMD | **32.59 ms** `[32.45, 32.77]` | 32.49 ms | 33.78 ms | 33.78 ms | 46.4 MiB/s (~30.7 img/s) | **PASS** |
| **Media Transform** — Uncached Decode + `fast_image_resize` Lanczos3 Linear-u16 SIMD + AVIF `q=70` (`1600×900 -> 800×500`) | Pure-Rust `ravif` | **255.01 ms** `[253.63, 255.86]` | 254.65 ms | 255.48 ms | 255.48 ms | 5.93 MiB/s (~3.9 img/s) | **PASS** |
| **Media Transform** — `ImageTransformer::transform_preset("card")` Warm BLAKE3 Disk Cache HIT | Sub-millisecond | **231.3 µs** `[226.7, 235.6]` | — | — | — | 4,324 hits/s | **PASS** |

### Notes

- **† Cold boot:** Re-measured on 2026-12-30 on `laravel-rust v0.7.0`, after collection loading and entry validation moved to several threads and repeated path lookups were removed. The same machine and day gave 432.6 ms for the previous code. The corpus shares one hero image and one avatar between all entries, so a site where every entry has its own image gains less.
- **Cold boot over HTTP:** Time from launching the release binary with `stoke serve` to the last byte of the first page, median of 15 runs: 22 ms for the `editorial` starter, 96 ms with 2,050 short articles, and 303 ms when each of those articles has its own image and sidecar. `v0.4.2` took 21 ms, 230 ms and 563 ms.

- **Uncached SSR:** `ArcSwap<ContentGraph>` snapshots with `DataCascade::assemble_lazy_base_with_options` and `LazyEntry` hydrate author and related-article relations, taxonomy terms, `<picture>` sidecars, Replicator blocks, Markdown, `seo_head()` JSON-LD, and BLAKE3 ETags in 0.78 ms median / 0.92 ms p99 on one core (more than 2× under the 2.0 ms target).
- **Static HTML cache:** Lookup plus `If-None-Match` checks take ~165 ns (more than 1,800× under the 0.3 ms target); reverse-tag invalidation evicts affected routes in ~783 ns.
- **SQLite FTS5 (`rusqlite`):** BM25 search with Porter stemming and XSS-safe `<mark>` snippets runs in 1.67 ms median globally and 1.40 ms median for collection-scoped prefixes across all 2,050 entries, 6.4%–8.1% faster than the earlier `sqlx` backend while dropping `sqlx`, `sqlx-core`, `sqlx-macros`, and `sqlx-sqlite` from the workspace.
- **Image transforms:** Cold linear-light Lanczos3 WebP resizing (`1600×900 -> 800×500`) takes ~32.6 ms; warm hits from the BLAKE3 disk cache return in 231 µs.

## 4. Memory footprint (2,050-entry graph + FTS5 + cache)

Measured with `/usr/bin/time -l` on the release benchmark binary after loading the 2,050-entry `ContentStore` (`ArcSwap<ContentGraph>`), `TemplateEngine`, in-memory `SqliteFts5Search` (`rusqlite`) index, 36-route `StaticHtmlCache`, and `ImageTransformer` (including initial 1600×900 procedural JPEG, WebP, and AVIF encode buffers):

| Measurement Mode | Max Resident Set Size (RSS) | macOS Peak `phys_footprint` | Effective Footprint / Entry (2,050 entries) |
| :--- | :---: | :---: | :---: |
| **Single-pass verification** (`--test`, includes 1-shot WebP + AVIF encode) | **100.2 MiB** (`105,070,592 B`) | **84.7 MiB** (`88,801,952 B`) | ~42.3 KiB (`phys_footprint`) / ~50.1 KiB (RSS) |
| **Sustained Criterion load** (`--bench`, 30M+ cache & full-suite iterations) | **139.3 MiB** (`146,096,128 B`) | **81.7 MiB** (`85,623,456 B`) | Includes Criterion sample arrays & plotters buffers |

> **Note:** On small workspaces (< 50 entries) without in-process AVIF encoding, RSS stays around 15–30 MiB. At 2,050 entries with a full in-memory SQLite FTS5 index and active media transforms, peak `phys_footprint` stays under 85 MiB.

## 5. Automated "Zero-to-Site" MCP agent benchmark (`R6.1` scorecard)

Run via [`tests/agent_benchmark/zero_to_site.rs`](../tests/agent_benchmark/zero_to_site.rs) against the compiled `stoke` binary (`stoke init`, a `stdio` `stoke mcp` subprocess, and a live `laravel-rust v0.4.0` HTTP server across 9 public routes, 1 draft route, `/sitemap.xml`, `/robots.txt`, and `/rss/articles.xml`):

| Check | Actual (`v0.4.0` + `rusqlite`) | Threshold | Status |
| :--- | :---: | :---: | :---: |
| **Stdio stdout JSON-RPC purity** (with `LOG_CHANNEL=stdout`, `RUST_LOG=info`) | `0 bytes` | `== 0` | **PASS** |
| **First-pass Blueprint schema validity** (`20/20` authoring mutations) | `100.0%` | `>= 95.0%` | **PASS** |
| **Validation error 1-turn self-repair** (`BLUEPRINT_VALIDATION_FAILED` + `schema_resource`) | `1 turn` | `== 1` | **PASS** |
| **Total MCP tool call efficiency** | `30 calls` | `<= 30` | **PASS** |
| **JSON-RPC payload tokens per rendered page** (`86,198 B` across 9 routes) | `2,394.4 tokens/page` | `<= 2,500.0` | **PASS** |
| **Zero broken internal links & local images** | `0 links` | `== 0` | **PASS** |
| **Zero missing image `alt` attributes** | `0 images` | `== 0` | **PASS** |
| **HTML5, SEO, JSON-LD `@graph` & Zero-JS validity** (8 assertions × 9 routes) | `100.0%` | `== 100.0%` | **PASS** |
| **End-to-end Zero-to-Site wall-clock latency** | **`622 ms`** | `< 10,000 ms` | **PASS** |
| **Draft entry isolation from public HTTP & feeds** | `true` | `== true` | **PASS** |
| **Sitemap, `robots.txt` & dated RSS feed validity** | `true` | `== true` | **PASS** |

## 6. Reproducing benchmarks

### Criterion micro and engine suite

```bash
# Fast single-pass smoke verification (no statistical sampling)
cargo bench --bench content_engine -- --test

# Run all 5 Criterion benchmark groups with HTML reports under target/criterion/
cargo bench --bench content_engine

# Include empirical p50 / p95 / p99 percentile table at the end of the run
STOKE_BENCH_PERCENTILES=1 cargo bench --bench content_engine

# Run a single benchmark group
cargo bench --bench content_engine -- uncached_ssr
cargo bench --bench content_engine -- sqlite_fts5_search
```

### Automated "Zero-to-Site" MCP agent benchmark

```bash
# Run full stdio MCP replay + live HTTP verification and emit R6.1 JSON scorecard
STOKE_BENCHMARK_OUT=target/benchmark/zero-to-site-scorecard.json \
  cargo test --test zero_to_site -- --nocapture
```

### Live HTTP throughput and p99

Start a release binary (`cargo run --release`) against your workspace and run [`scripts/bench_http.sh`](../scripts/bench_http.sh) (read-only; auto-detects `oha`, `wrk`, or `hey`, or falls back to `curl`):

```bash
# Full HTTP load test (auto-detects oha / wrk / hey)
BASE_URL=http://127.0.0.1:8000 DURATION=10s CONCURRENCY=32 ./scripts/bench_http.sh

# Single-request curl smoke timing check (no load generator required)
./scripts/bench_http.sh --smoke
```

Endpoints covered by `scripts/bench_http.sh`:
1. Uncached HTML SSR (`GET ${ARTICLE_PATH}?_bench_uncached=1` — bypasses `StaticHtmlCacheMiddleware`)
2. Cached HTML (`GET ${ARTICLE_PATH}` — `200 OK` warm hit)
3. Conditional Cached HTML (`GET ${ARTICLE_PATH}` with `If-None-Match` — `304 Not Modified`)
4. Public Content API (`GET /api/v1/content/collections/${COLLECTION_HANDLE}`)
5. XML Sitemap (`GET /sitemap.xml`)
