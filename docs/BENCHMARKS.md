# Stoke CMS — Performance Benchmarks & Baseline Metrics (`T6.2`)

> **Date Recorded:** 2026-12-19  
> **Suite:** [`benches/content_engine.rs`](../benches/content_engine.rs) (Criterion `0.8.2`) & [`scripts/bench_http.sh`](../scripts/bench_http.sh)  
> **Result Summary:** Every latency and memory budget defined in `CMS_IMPLEMENTATION_PLAN.md` (`T6.2`) passes with substantial headroom on a zero-validation-error **2,050-entry** multi-collection corpus.

---

## 1. Test Environment

| Dimension | Value |
| :--- | :--- |
| **CPU** | Apple M4 Pro (12 cores, `arm64`) |
| **Memory** | 24 GiB unified RAM |
| **OS** | macOS 27.0.1 (`Build 26A434`) |
| **Rust Toolchain** | `rustc 1.100.1` / `cargo 1.100.1` (Rust Edition `2024`) |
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
| **Cold Boot** — `ContentGraph::build` (2,050 entries) | Fast cold boot | **666.6 ms** `[660.4, 672.7]` | 668.1 ms | 875.7 ms | 875.7 ms | 3,075 entries/s | **PASS** |
| **Cold Boot** — `ContentStore::open` (2,050 entries) | Fast cold boot | **660.8 ms** `[655.6, 667.4]` | — | — | — | 3,102 entries/s | **PASS** |
| **Uncached SSR** — Rich Article Show (`author` + `related` + `tags` + `<picture>` + Replicator + `seo_head()` + BLAKE3 ETag) | **p99 < 2.0 ms** | **797.0 µs** `[790.2, 804.1]` | 0.778 ms | 0.983 ms | **1.113 ms** | 1,255 pages/s (1 core) | **PASS** |
| **Uncached SSR** — Nested Structured Page (ancestor cascade + 3 Replicator blocks + Markdown) | **p99 < 2.0 ms** | **328.4 µs** `[326.7, 330.4]` | 0.320 ms | 0.363 ms | **0.378 ms** | 3,045 pages/s (1 core) | **PASS** |
| **Uncached SSR** — Articles Archive Index (`collection('articles', sort='published_at:desc', limit=20)` over 1,200 articles) | **p99 < 2.0 ms** | **246.9 µs** `[246.5, 247.3]` | 0.245 ms | 0.257 ms | **0.269 ms** | 4,050 pages/s (1 core) | **PASS** |
| **Cached HTML** — `StaticHtmlCache` HIT (200 OK body lookup + ETag mismatch check) | **< 0.3 ms** | **170.9 ns** `[170.3, 171.5]` | < 0.001 ms | < 0.001 ms | **< 0.001 ms** | 5.85M hits/s | **PASS** |
| **Cached HTML** — `StaticHtmlCache` HIT (`If-None-Match` -> 304 Not Modified) | **< 0.3 ms** | **170.2 ns** `[169.6, 170.7]` | < 0.001 ms | < 0.001 ms | **< 0.001 ms** | 5.88M hits/s | **PASS** |
| **Cached HTML** — Reverse Tag Invalidation (`invalidate_tag` + re-insert) | Sub-millisecond | **781.5 ns** `[778.4, 786.1]` | — | — | — | 1.28M ops/s | **PASS** |
| **SQLite FTS5 Search** — Global BM25 + `<mark>` Snippets (2,050 entries, limit 20) | **< 5.0 ms** | **1.787 ms** `[1.783, 1.791]` | 1.789 ms | 1.913 ms | **2.020 ms** | 560 queries/s | **PASS** |
| **SQLite FTS5 Search** — Collection-Scoped Prefix Query (`articles`, limit 20) | **< 5.0 ms** | **1.523 ms** `[1.519, 1.527]` | — | — | — | 657 queries/s | **PASS** |
| **Media Transform** — Uncached Decode + `fast_image_resize` Lanczos3 Linear-u16 SIMD + WebP `q=82` (`1600×900 -> 800×500`) | Native SIMD | **33.95 ms** `[32.31, 36.88]` | 32.52 ms | 32.60 ms | 32.60 ms | 44.5 MiB/s (~29.5 img/s) | **PASS** |
| **Media Transform** — Uncached Decode + `fast_image_resize` Lanczos3 Linear-u16 SIMD + AVIF `q=70` (`1600×900 -> 800×500`) | Pure-Rust `ravif` | **253.44 ms** `[251.70, 256.86]` | 254.88 ms | 265.41 ms | 265.41 ms | 5.96 MiB/s (~4.0 img/s) | **PASS** |
| **Media Transform** — `ImageTransformer::transform_preset("card")` Warm BLAKE3 Disk Cache HIT | Sub-millisecond | **220.8 µs** `[219.7, 222.3]` | — | — | — | 4,528 hits/s | **PASS** |

### Key Takeaways

- **Uncached SSR stays well under 2 ms at p99 even on rich relational articles:** Lock-free `ArcSwap<ContentGraph>` snapshots paired with `DataCascade::assemble_lazy_base_with_options` + `LazyEntry` hydrate author relations, related articles, taxonomy terms, responsive `<picture>` sidecars, Replicator blocks, Markdown, `seo_head()` JSON-LD, and BLAKE3 ETags in **0.78 ms median / 1.11 ms p99** on a single core.
- **Static HTML cache hits operate at sub-microsecond latency:** Lookup plus `If-None-Match` validation completes in **~170 ns** (more than 1,700× under the 0.3 ms target), and reverse-tag invalidation evicts affected routes in **~781 ns**.
- **SQLite FTS5 BM25 search with Porter stemming and XSS-safe `<mark>` snippets** finishes in **1.79 ms median / 2.02 ms p99** across all 2,050 entries — 60% below the 5.0 ms target.
- **On-the-fly image transforms** achieve ~34 ms for full color-correct linear-light Lanczos3 WebP resizing (`1600×900 -> 800×500`), while subsequent warm requests hit the content-addressed BLAKE3 disk cache in **221 µs**.

---

## 4. Memory Footprint (2,050-Entry Live Graph + FTS5 + Cache)

Measured directly against the compiled release benchmark binary via `/usr/bin/time -l` after constructing the full 2,050-entry `ContentStore` (`ArcSwap<ContentGraph>`), `TemplateEngine`, in-memory `SqliteFts5Search` index across all 2,050 entries, 36-route `StaticHtmlCache`, and `ImageTransformer` (including initial 1600×900 procedural JPEG + WebP encode buffers):

| Measurement Mode | Max Resident Set Size (RSS) | macOS `phys_footprint` | Effective Footprint / Entry (2,050 entries) |
| :--- | :---: | :---: | :---: |
| **Post-boot steady state** (`--test` single-pass verification) | **73.0 MiB** (`76,562,432 B`) | **58.5 MiB** (`61,309,576 B`) | ~29.2 KiB (`phys_footprint`) / ~36.5 KiB (RSS) |
| **Sustained Criterion load** (`--bench`, 5.9M iterations) | **86.0 MiB** (`90,144,768 B`) | **70.8 MiB** (`74,203,784 B`) | Includes Criterion sample arrays & plotters buffers |

> **Note:** On small/starter workspaces (< 50 entries), baseline RSS stays in the ~15–30 MiB range; at 2,050 rich multi-collection entries with a full in-memory SQLite FTS5 index, total physical footprint remains under 60 MiB.

---

## 5. Reproducing Benchmarks

### Criterion Micro & Engine Suite

```bash
# Run all 5 Criterion benchmark groups with HTML reports under target/criterion/
cargo bench --bench content_engine

# Include empirical p50 / p95 / p99 percentile table at the end of the run
STOKE_BENCH_PERCENTILES=1 cargo bench --bench content_engine

# Run a single benchmark group
cargo bench --bench content_engine -- uncached_ssr
cargo bench --bench content_engine -- sqlite_fts5_search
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
