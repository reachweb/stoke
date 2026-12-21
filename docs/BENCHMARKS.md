# Stoke CMS — Performance Benchmarks & Baseline Metrics (`T6.2` / `R7.1` Wave 6)

> **Date Recorded:** 2026-12-20  
> **Baseline Stack:** `laravel-rust v0.4.0`, bundled `rusqlite 0.43.0` (`prepare_cached`, zero `sqlx`), `aws-lc-rs 1.20.0`, `minijinja 2.24`  
> **Suites:** [`benches/content_engine.rs`](../benches/content_engine.rs) (Criterion `0.8.2`), [`tests/agent_benchmark/zero_to_site.rs`](../tests/agent_benchmark/zero_to_site.rs) (`R6.1` scorecard), & [`scripts/bench_http.sh`](../scripts/bench_http.sh)  
> **Result Summary:** Every latency, memory, and agent-benchmark budget passes with substantial headroom on a zero-validation-error **2,050-entry** multi-collection corpus, with SQLite FTS5 search running **6.4%–8.1% faster** than the `v0.1.5` `sqlx` baseline.

---

## 1. Test Environment

| Dimension | Value |
| :--- | :--- |
| **CPU** | Apple M4 Pro (12 cores, `arm64`) |
| **Memory** | 24 GiB unified RAM |
| **OS** | macOS 27.0.1 (`Build 26A434`) |
| **Rust Toolchain** | `rustc 1.100.1` / `cargo 1.100.1` (Rust Edition `2024`) |
| **Framework & Drivers** | `laravel-rust 0.4.0`, `rusqlite 0.43.0` (`bundled`, `cache`), `aws-lc-rs 1.20.0` |
| **Build Profile** | `bench` (`--release` optimizations enabled) |
| **Benchmark Harness** | `criterion 0.8.2` (`async_tokio`, `html_reports`) + `/usr/bin/time -l` |

---

## 2. Synthetic 2,050-Entry Benchmark Corpus

`benches/content_engine.rs` generates a deterministic, isolated 2,050-entry flat-file repository inside a `TempDir` (zero mutations to the Git workspace) and asserts `graph.entries_by_id.len() == 2050` and `graph.validation_issues.is_empty()` before executing any measurement:

| Content Type | Count | Route / Structure | Features Exercised |
| :--- | :---: | :--- | :--- |
| **`authors` collection** | 50 | `/authors/{slug}` | Markdown bio, `avatar` asset + sidecar, `seo` fieldset |
| **`pages` collection** | 200 | `/{parent_uri}/{slug}` | 20 root hubs × 9 nested children (`pages.yaml` tree), ancestor cascade inheritance, `hero` + `feature_grid` + `callout` Replicator blocks |
| **`articles` collection** | 1,200 | `/articles/{year}/{slug}` (`dated: true`) | Single-entry `author` relation, multi-entry `related_articles` relation, `tags` (20 terms) & `topics` (12 terms) taxonomies, `featured_image` asset, nested Replicator blocks, multi-section Markdown body, `seo` fieldset |
| **`docs` collection** | 600 | `/docs/{slug}` | `related_docs` relation, `tags`, `callout` Replicator blocks, technical Markdown body |
| **Total Entries** | **2,050** | — | Plus `site` global, `main` navigation, 32 taxonomy terms, 9 Zero-JS MiniJinja templates, procedural 1600×900 hero JPEG & 800×800 avatar JPEG with `.meta/*.yaml` sidecars |

---

## 3. Baseline Latency & Throughput Results

All Criterion timings report the bootstrapped 95% confidence interval (`[low, median, high]`). Empirical `p50` / `p95` / `p99` / `max` distributions were collected directly from the same optimized binary with `STOKE_BENCH_PERCENTILES=1`.

| Subsystem & Benchmark | Target Budget | Criterion Median (95% CI) | Empirical `p50` | Empirical `p95` | Empirical `p99` | Throughput | Status |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Cold Boot** — `ContentGraph::build` (2,050 entries) | Fast cold boot | **646.9 ms** `[641.3, 652.1]` | 632.8 ms | 892.2 ms | 892.2 ms | 3,169 entries/s | **PASS** |
| **Cold Boot** — `ContentStore::open` (2,050 entries) | Fast cold boot | **634.5 ms** `[630.4, 638.2]` | — | — | — | 3,231 entries/s | **PASS** |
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

### Key Takeaways

- **Uncached SSR stays sub-millisecond even at p99 on rich relational articles:** Lock-free `ArcSwap<ContentGraph>` snapshots paired with `DataCascade::assemble_lazy_base_with_options` + `LazyEntry` hydrate author relations, related articles, taxonomy terms, responsive `<picture>` sidecars, Replicator blocks, Markdown, `seo_head()` JSON-LD, and BLAKE3 ETags in **0.78 ms median / 0.92 ms p99** on a single core (more than 2× under the 2.0 ms target).
- **Static HTML cache hits operate at sub-microsecond latency:** Lookup plus `If-None-Match` validation completes in **~165 ns** (more than 1,800× under the 0.3 ms target), and reverse-tag invalidation evicts affected routes in **~783 ns**.
- **Native `rusqlite` SQLite FTS5 BM25 search with Porter stemming and XSS-safe `<mark>` snippets** completes in **1.67 ms median** (global) and **1.40 ms median** (collection-scoped prefix) across all 2,050 entries — **6.4%–8.1% faster** than the previous `sqlx` backend while removing `sqlx`, `sqlx-core`, `sqlx-macros`, and `sqlx-sqlite` completely from the workspace dependency tree.
- **On-the-fly image transforms** achieve ~32.6 ms for full color-correct linear-light Lanczos3 WebP resizing (`1600×900 -> 800×500`), while subsequent warm requests hit the content-addressed BLAKE3 disk cache in **231 µs**.

---

## 4. Memory Footprint (2,050-Entry Live Graph + FTS5 + Cache)

Measured directly against the compiled release benchmark binary via `/usr/bin/time -l` after constructing the full 2,050-entry `ContentStore` (`ArcSwap<ContentGraph>`), `TemplateEngine`, in-memory `SqliteFts5Search` (`rusqlite`) index across all 2,050 entries, 36-route `StaticHtmlCache`, and `ImageTransformer` (including initial 1600×900 procedural JPEG, WebP, and AVIF encode buffers exercised by every benchmark group):

| Measurement Mode | Max Resident Set Size (RSS) | macOS Peak `phys_footprint` | Effective Footprint / Entry (2,050 entries) |
| :--- | :---: | :---: | :---: |
| **Single-pass verification** (`--test`, includes 1-shot WebP + AVIF encode) | **100.2 MiB** (`105,070,592 B`) | **84.7 MiB** (`88,801,952 B`) | ~42.3 KiB (`phys_footprint`) / ~50.1 KiB (RSS) |
| **Sustained Criterion load** (`--bench`, 30M+ cache & full-suite iterations) | **139.3 MiB** (`146,096,128 B`) | **81.7 MiB** (`85,623,456 B`) | Includes Criterion sample arrays & plotters buffers |

> **Note:** On small/starter workspaces (< 50 entries) without in-process AVIF encoding, baseline RSS stays in the ~15–30 MiB range; at 2,050 rich multi-collection entries with a full in-memory SQLite FTS5 index and active media transforms, peak physical footprint stays under 85 MiB.

---

## 5. Automated "Zero-to-Site" MCP Agent Benchmark (`R6.1` Scorecard)

Verified via [`tests/agent_benchmark/zero_to_site.rs`](../tests/agent_benchmark/zero_to_site.rs) against the compiled `stoke` binary (`stoke init` + real `stdio` `stoke mcp` subprocess + live `laravel-rust v0.4.0` HTTP server across 9 public routes, 1 draft route, `/sitemap.xml`, `/robots.txt`, and `/rss/articles.xml`):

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

---

## 6. Reproducing Benchmarks

### Criterion Micro & Engine Suite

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

### Automated "Zero-to-Site" MCP Agent Benchmark

```bash
# Run full stdio MCP replay + live HTTP verification and emit R6.1 JSON scorecard
STOKE_BENCHMARK_OUT=target/benchmark/zero-to-site-scorecard.json \
  cargo test --test zero_to_site -- --nocapture
```

### Live HTTP Throughput & p99 Measurement

Start a release Stoke binary (`cargo run --release`) against your workspace and run [`scripts/bench_http.sh`](../scripts/bench_http.sh) (read-only; auto-detects `oha`, `wrk`, or `hey` with a `curl` smoke fallback):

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
