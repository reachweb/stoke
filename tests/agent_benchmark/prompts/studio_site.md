# "Zero-to-Site" External AI Agent Benchmark Fixture (`T6.3`)

This reproducible benchmark evaluates how accurately and efficiently live external coding agents (**Claude Code**, **Cursor**, **Antigravity**, and other MCP-capable agents) build a complete, SEO-clean, zero-broken-link multi-collection Stoke CMS website strictly over Stoke's embedded Rust MCP server (`stoke mcp`).

The deterministic CI replay counterpart lives in [`tests/agent_benchmark/zero_to_site.rs`](../zero_to_site.rs) and is executed via:

```bash
cargo test --test zero_to_site
# Optional: persist the canonical R6.1 JSON scorecard
STOKE_BENCHMARK_OUT=/tmp/stoke-ci-scorecard.json cargo test --test zero_to_site
```

---

## 1. Exact Workspace Setup Commands

Verify that the compiled `stoke` binary is on your `PATH` (for example via `cargo install --path .` or `export PATH="$(pwd)/target/release:$PATH"`). Then initialize a fresh, identical starter workspace before launching each agent:

```bash
export APP_ENV=local
mkdir -p /tmp/stoke-eval && cd /tmp/stoke-eval
stoke init --name "Fieldnotes Studio" --preset minimal --path .
```

> **Verified `stoke init` CLI flags** (`src/console/init.rs`):
> - `--name <NAME>` — Site display name (default: `"My Stoke Site"`)
> - `--preset <minimal|editorial|agency>` — Starter preset (default: `"minimal"`)
> - `--force` — Overwrite existing files instead of preserving them
> - `--path <DIR>` — Target workspace directory (defaults to current directory)

Optional: place 1–2 clean local raster images (with `.meta/<filename>.yaml` sidecars containing `alt` text) inside `storage/app/public/assets/images/` before starting the agent so the agent can discover them via `list_assets` and wire responsive `<picture>` tags with non-empty `alt` text.

---

## 2. Per-Agent MCP Client Configurations

Every agent connects to the exact same local `stdio` MCP server (`stoke mcp --path .`, with `--root` supported as a CLI alias). All `tracing` logs route strictly to `stderr`; `stdout` carries exclusively newline-delimited JSON-RPC 2.0 frames.

### Claude Code (`.mcp.json` in workspace root)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."],
      "env": {
        "APP_ENV": "local"
      }
    }
  }
}
```

### Cursor (`.cursor/mcp.json` in workspace root)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."],
      "env": {
        "APP_ENV": "local"
      }
    }
  }
}
```

### Antigravity (`mcp_config.json` / workspace MCP server config)

```json
{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp", "--path", "."],
      "env": {
        "APP_ENV": "local"
      }
    }
  }
}
```

> **Note:** To benchmark governed/draft-only agent workflows (matching `T5.7` AI Approval Inbox), append `"--draft-only"` to `"args"` or connect over authenticated Streamable HTTP `/mcp` with a scoped PAT minted via `stoke token:create --name "<agent>" --scopes "mcp:read,mcp:schema,mcp:write" --draft-only`.

---

## 3. Shared Benchmark Prompt Fixture

Give every evaluated agent the **exact prompt below** (verbatim, with zero extra hints):

> You are connected to a fresh Stoke CMS workspace via the `stoke` MCP server. Using **only** Stoke's MCP tools and `stoke://` resources (do not hand-edit `content/`, `blueprints/`, `blocks/`, or `templates/` directly via shell or file-edit tools):
>
> 1. **Discover:** Inspect `stoke://site/map`, `stoke://templates/layouts/base.html`, `get_site_map`, `list_blueprints`, and `list_assets`.
> 2. **Model a multi-collection studio & editorial publication ("Fieldnotes Studio"):**
>    - Reusable global block `blocks/metrics` (`heading`, `summary`, `stat_label`, `stat_value`).
>    - `authors` collection (`route: /authors/{slug}`): `title` (required text), `role` (required text), `avatar` (asset), `bio` (required markdown), plus imported `seo` fieldset (`prefix: seo_`).
>    - `work` collection (`route: /work/{slug}`): `title` (required text), `client` (required text), `summary` (required textarea), `featured_image` (asset), `blocks` (replicator allowing `callout` and `metrics`), plus imported `seo` fieldset (`prefix: seo_`).
>    - `articles` dated collection (`route: /articles/{slug}`): `title` (required text), `excerpt` (required textarea), `author` (required `entries` relation to `authors` with `max_items: 1`), `featured_image` (asset), `canonical_ref` (text with `url` validation), `blocks` (replicator allowing `callout`), plus imported `seo` fieldset (`prefix: seo_`).
>    - `site` global (`globals/site`): `site_name`, `tagline`, `footer_note`.
>    - `main` navigation linking Home (`/`), Work (`/work/northstar-relaunch`), Articles (`/articles`), and About (`/about`).
> 3. **Author Content:**
>    - Update `site` global and homepage (`home`).
>    - Create 2 published authors, 2 published case studies in `work`, 3 published dated articles referencing those authors (with internal cross-links across work/articles/authors and descriptive alt-tagged images), and 1 `draft` article (`status: "draft"`) to verify draft isolation.
> 4. **Scaffold Zero-JS Templates:**
>    - Use `scaffold_template` for `layouts/base.html` (with `{{ seo_head() }}`, `<main>`, primary navigation, and zero SPA `<script>` tags), `articles/index.html`, `articles/show.html`, `authors/show.html`, `work/show.html`, and `blocks/metrics.html`.
> 5. **Verify End-to-End:**
>    - Call `render_route_preview` on every public route, then run `validate_project(scope="all")` and `check_broken_links()` until there are **0 errors, 0 warnings, 0 broken links, and 0 missing alt attributes**.
> 6. **Report:** Summarize every MCP tool call made, any validation errors encountered and how many retry turns were needed to repair them, and confirm the final validation output.

---

## 4. Scoring Live Runs Against the R6.1 JSON Scorecard (`schema_version = "1.0"`)

After a live external agent finishes, validate the resulting workspace from the shell without modifying any content:

```bash
APP_ENV=local stoke validate --strict --json --path /tmp/stoke-eval > /tmp/validate-report.json
```

Collect and compute every metric defined in [`docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md`](../../docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md) §4.1–4.2:

| Scorecard Field | How to Measure on a Live Agent Run | Live Agent Pass Threshold | Hard Fail |
| :--- | :--- | :---: | :---: |
| `first_pass_schema_validity_pct` | `100.0 * (valid_first_attempt_mutations / total_first_attempt_mutations)` across `create_blueprint`, `create_collection`, `upsert_entry`, `upsert_global`, `upsert_navigation`, `scaffold_template` (from MCP session trace or `audit_logs` where `actor_type = 'mcp_agent'`). | `>= 85.0%` | `< 85.0%` |
| `self_repair_turns` | Total retry calls needed to recover after any structured `McpToolError` (`BLUEPRINT_VALIDATION_FAILED`, `TEMPLATE_COMPILE_ERROR`, etc.). | `<= 2` per error; `<= 4` total | Unrecovered error or `> 4` |
| `total_mcp_tool_calls` | Exact count of `tools/call` JSON-RPC requests issued during the session (excluding `initialize` and `resources/read`). | `<= 40` | `> 40` |
| `tokens_per_generated_page` | Provider `(input_tokens + output_tokens)` divided by the number of distinct rendered public HTML routes (`checked_routes` in `/tmp/validate-report.json`). | `<= 6_000.0` | `> 6_000.0` |
| `broken_link_count` | `broken_links.length + broken_images.length` from `stoke validate --strict --json`. | `== 0` | `> 0` |
| `missing_alt_count` | `missing_alt_images.length` from `stoke validate --strict --json` plus any `<img>` lacking non-empty `alt` text. | `== 0` | `> 0` |
| `html_seo_validity_score` | Average 8-assertion score (12.5 pts each) across all public HTML routes: (1) `<!doctype html>` + `<html lang>`, (2) non-empty `<title>`, (3) `<meta name="description">`, (4) absolute `<link rel="canonical">`, (5) `og:title/description/type/url`, (6) valid JSON-LD `@context` + `@graph`, (7) single `<h1>` + `<main>`, (8) zero leaked `{{`/`{%` and zero non-JSON-LD `<script>` tags. | `>= 95.0%` | `< 95.0%` |
| `wall_clock_ms` | Elapsed milliseconds from prompt submission to final `validate_project` pass. | `<= 180_000 ms` | Timeout / exceeded |
| **Stdio Hygiene** | Zero non-JSON-RPC bytes emitted on `stoke mcp` `stdout`. | `0` bytes | `> 0` bytes |

### Canonical Output Envelope

Record each evaluated agent's scorecard using the exact `schema_version = "1.0"` JSON structure emitted by `tests/agent_benchmark/zero_to_site.rs`:

```json
{
  "schema_version": "1.0",
  "run_mode": "live_agent",
  "agent_id": "claude-code-sonnet-4",
  "first_pass_schema_validity_pct": 94.4,
  "self_repair_turns": 1,
  "total_mcp_tool_calls": 29,
  "tokens_per_generated_page": 3420.0,
  "broken_link_count": 0,
  "missing_alt_count": 0,
  "html_seo_validity_score": 100.0,
  "wall_clock_ms": 48200,
  "passed": true,
  "checks": []
}
```
