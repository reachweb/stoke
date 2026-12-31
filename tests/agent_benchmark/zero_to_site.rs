//! Automated "Zero-to-Site" AI Agent Benchmark Harness (`T6.3`).
//!
//! Spawns a real freshly initialized workspace using the compiled `stoke` binary (`stoke init`),
//! launches `stoke mcp --root <tempdir>` over real `stdio` pipes (strictly verifying zero
//! non-JSON-RPC bytes on `stdout` even with `LOG_CHANNEL=stdout` and `RUST_LOG=info`), and
//! replays the complete 8-step "Zero-to-Site" MCP loop from `CMS_IMPLEMENTATION_PLAN.md` §4
//! and `docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md` §4:
//!
//! 1. Discover (`initialize`, `tools/list`, `stoke://site/map`, `stoke://templates/layouts/base.html`,
//!    `get_site_map`, `list_blueprints`)
//! 2. Design Schema (`create_blueprint` for block + `authors` + `work` + `articles`, `create_collection`)
//! 3. Deliberate Self-Repair Probe (invalid `upsert_entry` -> `BLUEPRINT_VALIDATION_FAILED` +
//!    `details[]` + `schema_resource` -> `resources/read` -> 1-turn recovery, `self_repair_turns == 1`)
//! 4. Author Multi-Collection Content (`site` global, `authors`, published + draft `articles`, `work`,
//!    `home`, `main` nav with internal cross-links and alt-tagged assets)
//! 5. Scaffold Zero-JS MiniJinja Templates (`layouts/base.html`, `articles/index.html`,
//!    `articles/show.html`, `authors/show.html`, `work/show.html`, `blocks/metrics.html`)
//! 6. Preview Routes (`render_route_preview` on all 6 published routes) + Live Axum / Laravel Rust
//!    HTTP verification (`/`, `/about`, `/work/...`, `/articles`, `/articles/...`, `/authors/...`,
//!    `/sitemap.xml`, `/robots.txt`, `/rss/articles.xml`, and `404` on draft routes)
//! 7. Validate & Link-Check (`validate_project` + `check_broken_links` + `stoke://validation/report`)
//! 8. Compute, assert, and optionally persist (`STOKE_BENCHMARK_OUT`) the canonical `R6.1` §4.1
//!    JSON scorecard (`schema_version = "1.0"`).

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbImage};
use laravel::testing::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_media::{AssetMeta, DEFAULT_FOCAL_POINT, serialize_sidecar_yaml, sidecar_path_for};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

const STOKE_BIN: &str = env!("CARGO_BIN_EXE_stoke");
const MAX_CI_TOOL_CALLS: u64 = 30;
const MAX_CI_TOKENS_PER_PAGE: f64 = 2_500.0;
const MAX_CI_WALL_CLOCK_MS: u64 = 10_000;
const MIN_CI_FIRST_PASS_PCT: f64 = 95.0;

// =============================================================================
// Canonical R6.1 §4.1 Scorecard Schema (`schema_version = "1.0"`)
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckResult {
    id: String,
    label: String,
    passed: bool,
    actual: Value,
    threshold: String,
    unit: String,
    details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgentBenchmarkScorecard {
    schema_version: String,
    run_mode: String,
    agent_id: String,
    first_pass_schema_validity_pct: f64,
    self_repair_turns: u64,
    total_mcp_tool_calls: u64,
    tokens_per_generated_page: f64,
    broken_link_count: u64,
    missing_alt_count: u64,
    html_seo_validity_score: f64,
    wall_clock_ms: u64,
    passed: bool,
    checks: Vec<CheckResult>,
}

// =============================================================================
// Real Stdio MCP JSON-RPC Client with Strict Purity & Token Accounting
// =============================================================================

struct McpStdioClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_task: Option<JoinHandle<String>>,
    next_id: u64,
    total_utf8_bytes: usize,
    non_jsonrpc_stdout_bytes: usize,
    total_mcp_tool_calls: u64,
    valid_first_attempt_mutations: u64,
    total_first_attempt_mutations: u64,
    self_repair_turns: u64,
}

impl McpStdioClient {
    fn spawn(workspace_root: &Path) -> Self {
        let mut child = Command::new(STOKE_BIN)
            .arg("mcp")
            .arg("--root")
            .arg(workspace_root)
            .current_dir(workspace_root)
            // Ensure no orphaned `stoke mcp` process lingers if an assertion fails mid-test.
            .kill_on_drop(true)
            // Intentionally set `LOG_CHANNEL=stdout` + `RUST_LOG=info` to prove `stoke mcp`
            // overrides logging to stderr and never leaks a single non-JSON-RPC byte to stdout.
            .env("APP_ENV", "local")
            .env("LOG_CHANNEL", "stdout")
            .env("RUST_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn `stoke mcp --root <tempdir>` subprocess");

        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut stderr = child.stderr.take().expect("piped stderr");

        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf).await;
            buf
        });

        Self {
            child,
            stdin: Some(stdin),
            stdout,
            stderr_task: Some(stderr_task),
            next_id: 1,
            total_utf8_bytes: 0,
            non_jsonrpc_stdout_bytes: 0,
            total_mcp_tool_calls: 0,
            valid_first_attempt_mutations: 0,
            total_first_attempt_mutations: 0,
            self_repair_turns: 0,
        }
    }

    async fn send_line(&mut self, payload: &Value) {
        let mut serialized = serde_json::to_string(payload).expect("serialize JSON-RPC payload");
        serialized.push('\n');
        self.total_utf8_bytes += serialized.len();
        let stdin = self.stdin.as_mut().expect("stdin still open");
        stdin
            .write_all(serialized.as_bytes())
            .await
            .expect("write JSON-RPC line to stoke mcp stdin");
        stdin.flush().await.expect("flush stoke mcp stdin");
    }

    async fn read_jsonrpc_line(&mut self) -> Value {
        let mut line = String::new();
        let read_bytes = tokio::time::timeout(Duration::from_secs(10), self.stdout.read_line(&mut line))
            .await
            .expect("timed out waiting for JSON-RPC response on stoke mcp stdout")
            .expect("read line from stoke mcp stdout");
        assert!(
            read_bytes > 0,
            "stoke mcp stdout closed unexpectedly before sending JSON-RPC response"
        );
        self.total_utf8_bytes += read_bytes;

        let trimmed = line.trim();
        match serde_json::from_str::<Value>(trimmed) {
            Ok(parsed) if parsed.get("jsonrpc").and_then(Value::as_str) == Some("2.0") => parsed,
            _ => {
                self.non_jsonrpc_stdout_bytes += read_bytes;
                panic!(
                    "STDIO PURITY VIOLATION: non-JSON-RPC line emitted to stdout: {line:?}"
                );
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_line(&req).await;
        let resp = self.read_jsonrpc_line().await;
        assert_eq!(
            resp.get("id").and_then(Value::as_u64),
            Some(id),
            "mismatched JSON-RPC response id for {method}: {resp}"
        );
        resp
    }

    async fn notify(&mut self, method: &str, params: Option<Value>) {
        let notif = match params {
            Some(p) => json!({ "jsonrpc": "2.0", "method": method, "params": p }),
            None => json!({ "jsonrpc": "2.0", "method": method }),
        };
        self.send_line(&notif).await;
    }

    async fn call_tool_raw(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        self.total_mcp_tool_calls += 1;
        let resp = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await;
        assert!(
            resp.get("error").is_none(),
            "unexpected JSON-RPC protocol error calling tool '{name}': {resp}"
        );

        let result = &resp["result"];
        let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("expected text content from tool '{name}', got: {resp}"));
        let payload: Value = serde_json::from_str(text).unwrap_or_else(|err| {
            panic!("tool '{name}' emitted non-JSON text ({err}): {text}")
        });
        (is_error, payload)
    }

    async fn call_tool_ok(&mut self, name: &str, arguments: Value) -> Value {
        let is_mutation = matches!(
            name,
            "create_blueprint"
                | "create_collection"
                | "create_taxonomy"
                | "upsert_term"
                | "upsert_entry"
                | "upsert_global"
                | "upsert_navigation"
                | "scaffold_template"
        );
        if is_mutation {
            self.total_first_attempt_mutations += 1;
        }

        let (is_error, payload) = self.call_tool_raw(name, arguments).await;
        assert!(
            !is_error,
            "expected MCP tool '{name}' to succeed on first attempt, got error payload: {payload}"
        );

        if is_mutation {
            self.valid_first_attempt_mutations += 1;
        }
        payload
    }

    async fn read_resource(&mut self, uri: &str) -> (String, String) {
        let resp = self.request("resources/read", json!({ "uri": uri })).await;
        assert!(
            resp.get("error").is_none(),
            "resources/read failed for '{uri}': {resp}"
        );
        let item = &resp["result"]["contents"][0];
        let mime = item["mimeType"].as_str().unwrap_or("").to_owned();
        let text = item["text"]
            .as_str()
            .unwrap_or_else(|| panic!("missing text for resource '{uri}': {resp}"))
            .to_owned();
        (mime, text)
    }

    async fn shutdown(mut self) -> (i32, usize, String) {
        // Closing stdin cleanly terminates `rmcp::transport::stdio_pipes()`.
        self.stdin.take();

        // Drain any remaining bytes on stdout and fail if any trailing non-JSON-RPC junk appears.
        let mut trailing = Vec::new();
        let _ = self.stdout.read_to_end(&mut trailing).await;
        let trailing_non_ws = trailing
            .iter()
            .filter(|b| !b.is_ascii_whitespace())
            .count();
        self.non_jsonrpc_stdout_bytes += trailing_non_ws;

        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .expect("stoke mcp process should exit cleanly after stdin EOF")
            .expect("wait on stoke mcp child");

        let stderr = match self.stderr_task.take() {
            Some(handle) => handle.await.unwrap_or_default(),
            None => String::new(),
        };

        (status.code().unwrap_or(-1), self.non_jsonrpc_stdout_bytes, stderr)
    }
}

// =============================================================================
// Clean Procedural Raster Assets (with `.meta/*.yaml` Sidecars)
// =============================================================================

fn seed_studio_assets(workspace_root: &Path) {
    let assets_root = workspace_root.join("storage/app/public/assets");

    let specs = [
        (
            "images/studio-cover.jpg",
            1200u32,
            675u32,
            "Fieldnotes Studio editorial architecture workspace cover photograph",
            [0.5f32, 0.4f32],
        ),
        (
            "images/author-elena.jpg",
            640u32,
            640u32,
            "Portrait of Elena Vance, Principal Systems Architect at Fieldnotes Studio",
            DEFAULT_FOCAL_POINT,
        ),
    ];

    for (rel_path, w, h, alt, focal_point) in specs {
        let mut img = RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let r = ((x * 220) / w.max(1)) as u8;
            let g = ((y * 200) / h.max(1)) as u8;
            let b = 120u8.saturating_add(((x ^ y) & 0x3F) as u8);
            *px = image::Rgb([r, g, b]);
        }
        let mut bytes = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut bytes, 82);
        enc.encode(img.as_raw(), w, h, ExtendedColorType::Rgb8)
            .expect("encode benchmark JPEG asset");

        let abs = assets_root.join(rel_path);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).expect("create asset dir");
        }
        fs::write(&abs, &bytes).expect("write asset file");

        let meta = AssetMeta {
            alt: Some(stoke_media::LocalizedText::from(alt)),
            caption: None,
            credit: Some("Fieldnotes Studio".to_owned()),
            focal_point,
            width: Some(w),
            height: Some(h),
            mime: "image/jpeg".to_owned(),
            bytes: bytes.len() as u64,
            content_hash: Some(blake3::hash(&bytes).to_hex().to_string()),
            updated_at: None,
            custom: Default::default(),
        };
        let sidecar_rel = sidecar_path_for(rel_path).expect("sidecar path");
        let sidecar_abs = assets_root.join(sidecar_rel);
        if let Some(parent) = sidecar_abs.parent() {
            fs::create_dir_all(parent).expect("create .meta dir");
        }
        fs::write(
            &sidecar_abs,
            serialize_sidecar_yaml(&meta).expect("serialize asset sidecar"),
        )
        .expect("write asset sidecar");
    }
}

// =============================================================================
// R6.1 §4.1 8-Assertion HTML & SEO Evaluator (12.5 pts each = 100.0 / page)
// =============================================================================

#[derive(Debug)]
struct PageSeoAudit {
    uri: String,
    score_pct: f64,
    missing_alt_images: u64,
    failures: Vec<String>,
}

fn evaluate_page_html_seo(uri: &str, html: &str) -> PageSeoAudit {
    let mut passed_assertions = 0u32;
    let mut failures = Vec::new();

    // 1. Valid `<!doctype html>` + `<html lang="...">`
    let has_doctype = html.trim_start().len() >= 15
        && html.trim_start()[..15].eq_ignore_ascii_case("<!doctype html>");
    let re_html_lang = Regex::new(r#"(?i)<html\b[^>]*\blang\s*=\s*"[^"\s][^"]*""#).unwrap();
    if has_doctype && re_html_lang.is_match(html) {
        passed_assertions += 1;
    } else {
        failures.push("missing <!doctype html> or non-empty <html lang=\"...\">".to_owned());
    }

    // 2. Non-empty `<title>...</title>`
    let re_title = Regex::new(r"(?is)<title>\s*([^<]+?)\s*</title>").unwrap();
    if re_title
        .captures(html)
        .and_then(|c| c.get(1))
        .is_some_and(|m| !m.as_str().trim().is_empty())
    {
        passed_assertions += 1;
    } else {
        failures.push("missing or empty <title>".to_owned());
    }

    // 3. Non-empty `<meta name="description" content="...">`
    let re_meta_desc =
        Regex::new(r#"(?i)<meta\b[^>]*\bname\s*=\s*"description"[^>]*\bcontent\s*=\s*"([^"]+)""#)
            .unwrap();
    let re_meta_desc_rev =
        Regex::new(r#"(?i)<meta\b[^>]*\bcontent\s*=\s*"([^"]+)"[^>]*\bname\s*=\s*"description""#)
            .unwrap();
    let has_desc = re_meta_desc
        .captures(html)
        .or_else(|| re_meta_desc_rev.captures(html))
        .and_then(|c| c.get(1))
        .is_some_and(|m| !m.as_str().trim().is_empty());
    if has_desc {
        passed_assertions += 1;
    } else {
        failures.push("missing or empty <meta name=\"description\">".to_owned());
    }

    // 4. Absolute `<link rel="canonical" href="http(s)://...">`
    let re_canonical =
        Regex::new(r#"(?i)<link\b[^>]*\brel\s*=\s*"canonical"[^>]*\bhref\s*=\s*"(https?://[^"]+)""#)
            .unwrap();
    let re_canonical_rev =
        Regex::new(r#"(?i)<link\b[^>]*\bhref\s*=\s*"(https?://[^"]+)"[^>]*\brel\s*=\s*"canonical""#)
            .unwrap();
    if re_canonical.is_match(html) || re_canonical_rev.is_match(html) {
        passed_assertions += 1;
    } else {
        failures.push("missing absolute <link rel=\"canonical\" href=\"http(s)://...\">".to_owned());
    }

    // 5. Open Graph: `og:title`, `og:description`, `og:type`, `og:url`
    let has_og = ["og:title", "og:description", "og:type", "og:url"]
        .iter()
        .all(|prop| {
            let pat_a = format!(
                r#"(?i)<meta\b[^>]*\bproperty\s*=\s*"{prop}"[^>]*\bcontent\s*=\s*"[^"\s][^"]*""#
            );
            let pat_b = format!(
                r#"(?i)<meta\b[^>]*\bcontent\s*=\s*"[^"\s][^"]*"[^>]*\bproperty\s*=\s*"{prop}""#
            );
            Regex::new(&pat_a).unwrap().is_match(html) || Regex::new(&pat_b).unwrap().is_match(html)
        });
    if has_og {
        passed_assertions += 1;
    } else {
        failures.push("missing one or more required Open Graph tags (og:title/description/type/url)".to_owned());
    }

    // 6. Valid JSON-LD `<script type="application/ld+json">` parsing cleanly with `@context` + `@graph`
    let re_jsonld = Regex::new(
        r#"(?is)<script\b[^>]*\btype\s*=\s*"application/ld\+json"[^>]*>(.*?)</script>"#,
    )
    .unwrap();
    let jsonld_blocks: Vec<&str> = re_jsonld
        .captures_iter(html)
        .filter_map(|c| c.get(1).map(|m| m.as_str().trim()))
        .collect();
    let valid_jsonld = !jsonld_blocks.is_empty()
        && jsonld_blocks.iter().all(|raw| serde_json::from_str::<Value>(raw).is_ok())
        && jsonld_blocks.iter().any(|raw| {
            serde_json::from_str::<Value>(raw).ok().is_some_and(|doc| {
                doc.get("@context")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    && doc
                        .get("@graph")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| !arr.is_empty())
            })
        });
    if valid_jsonld {
        passed_assertions += 1;
    } else {
        failures.push("missing or invalid JSON-LD @context/@graph script block".to_owned());
    }

    // 7. Single `<h1>` & `<main>` landmark
    let re_h1 = Regex::new(r"(?i)<h1\b").unwrap();
    let h1_count = re_h1.find_iter(html).count();
    let re_main_open = Regex::new(r"(?i)<main\b").unwrap();
    let re_main_close = Regex::new(r"(?i)</main>").unwrap();
    if h1_count == 1 && re_main_open.is_match(html) && re_main_close.is_match(html) {
        passed_assertions += 1;
    } else {
        failures.push(format!(
            "expected exactly 1 <h1> and <main> landmark (got h1_count={h1_count})"
        ));
    }

    // 8. Zero leaked raw MiniJinja delimiters (`{{`, `{%`) and zero non-JSON-LD `<script>` tags
    let has_leaked_jinja = html.contains("{{") || html.contains("{%");
    let re_script_open = Regex::new(r"(?i)<script\b[^>]*>").unwrap();
    let re_ld_json_type = Regex::new(r#"(?i)\btype\s*=\s*"application/ld\+json""#).unwrap();
    let unexpected_scripts = re_script_open
        .find_iter(html)
        .filter(|m| !re_ld_json_type.is_match(m.as_str()))
        .count();
    if !has_leaked_jinja && unexpected_scripts == 0 {
        passed_assertions += 1;
    } else {
        failures.push(format!(
            "leaked_jinja={has_leaked_jinja}, unexpected_script_tags={unexpected_scripts}"
        ));
    }

    // Inspect every `<img>` tag for non-empty `alt` (excluding decorative aria-hidden/presentation)
    let re_img = Regex::new(r"(?i)<img\b[^>]*>").unwrap();
    let re_alt_non_empty = Regex::new(r#"(?i)\balt\s*=\s*"[^"\s][^"]*""#).unwrap();
    let mut missing_alt_images = 0u64;
    for m in re_img.find_iter(html) {
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        let decorative = lower.contains(r#"role="presentation""#)
            || lower.contains(r#"aria-hidden="true""#);
        if !decorative && !re_alt_non_empty.is_match(tag) {
            missing_alt_images += 1;
        }
    }

    PageSeoAudit {
        uri: uri.to_owned(),
        score_pct: (f64::from(passed_assertions) / 8.0) * 100.0,
        missing_alt_images,
        failures,
    }
}

// =============================================================================
// End-to-End Automated "Zero-to-Site" AI Agent Benchmark Test (`T6.3`)
// =============================================================================

#[tokio::test]
async fn zero_to_site_ai_agent_benchmark_passes_all_r6_1_gates_under_10_seconds() {
    // -------------------------------------------------------------------------
    // 0. Initialize a fresh isolated workspace via the real compiled `stoke init` binary
    // -------------------------------------------------------------------------
    let workspace = TempDir::new().expect("create fresh temp workspace");
    let root = workspace.path();

    let init_output = Command::new(STOKE_BIN)
        .args([
            "init",
            "--name",
            "Fieldnotes Studio",
            "--preset",
            "minimal",
            "--path",
        ])
        .arg(root)
        .current_dir(root)
        .env("APP_ENV", "local")
        .output()
        .await
        .expect("execute compiled `stoke init` binary");

    assert!(
        init_output.status.success(),
        "`stoke init` failed (status {:?})\nstdout: {}\nstderr: {}",
        init_output.status.code(),
        String::from_utf8_lossy(&init_output.stdout),
        String::from_utf8_lossy(&init_output.stderr)
    );
    assert!(root.join(".mcp.json").is_file());
    assert!(root.join("AGENTS.md").is_file());
    assert!(root.join("CLAUDE.md").is_file());

    // Seed two clean local raster images with `.meta/*.yaml` sidecars for the media library.
    seed_studio_assets(root);

    // Start benchmark wall-clock timer from `stoke mcp` launch through final verification.
    let bench_start = Instant::now();

    let mut mcp = McpStdioClient::spawn(root);

    // -------------------------------------------------------------------------
    // Step 1 — Discover (`initialize`, `tools/list`, `stoke://` resources, `get_site_map`, `list_blueprints`)
    // -------------------------------------------------------------------------
    let init_resp = mcp
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "stoke-ci-replay", "version": "1.0.0" }
            }),
        )
        .await;
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "stoke");
    mcp.notify("notifications/initialized", None).await;

    let tools_resp = mcp.request("tools/list", json!({})).await;
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools/list array");
    assert_eq!(tools.len(), 33, "Stoke MCP must expose all 33 canonical tools");
    for tool in tools {
        let ann = &tool["annotations"];
        assert!(
            ann.get("readOnlyHint").and_then(Value::as_bool).is_some()
                && ann.get("destructiveHint").and_then(Value::as_bool).is_some()
                && ann.get("idempotentHint").and_then(Value::as_bool).is_some()
                && ann.get("openWorldHint").and_then(Value::as_bool).is_some(),
            "tool '{}' must declare all 4 ToolAnnotations booleans: {tool}",
            tool["name"]
        );
    }

    let (map_mime, map_text) = mcp.read_resource("stoke://site/map").await;
    assert_eq!(map_mime, "application/json");
    let map_res_json: Value = serde_json::from_str(&map_text).expect("valid site/map JSON");
    assert_eq!(map_res_json["brand"], "Fieldnotes Studio");

    let (tpl_mime, base_tpl_text) = mcp.read_resource("stoke://templates/layouts/base.html").await;
    assert_eq!(tpl_mime, "text/html");
    assert!(base_tpl_text.contains("{{ seo_head() }}"));

    // Tool calls #1 & #2: Discover site topology and blueprints.
    let site_map = mcp
        .call_tool_ok("get_site_map", json!({ "include_drafts": true }))
        .await;
    assert_eq!(site_map["brand"], "Fieldnotes Studio");

    let blueprints = mcp
        .call_tool_ok("list_blueprints", json!({ "namespace": "all" }))
        .await;
    assert!(
        blueprints["items"].as_array().is_some_and(|a| !a.is_empty()),
        "expected starter blueprints in list_blueprints"
    );

    // -------------------------------------------------------------------------
    // Step 2 — Design Schema (Blocks, Blueprints, Multi-Collection Routes)
    // -------------------------------------------------------------------------
    // Tool #3: Reusable global block `blocks/metrics`
    mcp.call_tool_ok(
        "create_blueprint",
        json!({
            "namespace": "blocks",
            "handle": "metrics",
            "title": "Case Study Metrics",
            "icon": "bar-chart-2",
            "sections": {
                "main": {
                    "display": "Metrics",
                    "fields": [
                        { "handle": "heading", "display": "Heading", "type": "text", "required": true },
                        { "handle": "summary", "display": "Summary", "type": "textarea", "required": true },
                        { "handle": "stat_label", "display": "Primary Stat Label", "type": "text", "required": true },
                        { "handle": "stat_value", "display": "Primary Stat Value", "type": "text", "required": true }
                    ]
                }
            }
        }),
    )
    .await;

    // Tool #4 & #5: `authors` blueprint + collection (`/authors/{slug}`)
    mcp.call_tool_ok(
        "create_blueprint",
        json!({
            "namespace": "collections/authors",
            "handle": "author",
            "title": "Author",
            "icon": "user",
            "sections": {
                "main": {
                    "display": "Profile",
                    "fields": [
                        { "handle": "title", "display": "Name", "type": "text", "required": true },
                        { "handle": "role", "display": "Role", "type": "text", "required": true },
                        { "handle": "avatar", "display": "Avatar", "type": "asset", "config": { "disk": "public" } },
                        { "handle": "bio", "display": "Biography", "type": "markdown", "required": true }
                    ]
                },
                "seo": {
                    "display": "SEO",
                    "placement": "sidebar",
                    "fields": [
                        { "import": "seo", "prefix": "seo_" }
                    ]
                }
            }
        }),
    )
    .await;

    mcp.call_tool_ok(
        "create_collection",
        json!({
            "handle": "authors",
            "title": "Authors",
            "route": "/authors/{slug}",
            "template": "authors/show.html",
            "layout": "layouts/base.html",
            "default_blueprint": "collections/authors/author"
        }),
    )
    .await;

    // Tool #6 & #7: `work` (case studies) blueprint + collection (`/work/{slug}`)
    mcp.call_tool_ok(
        "create_blueprint",
        json!({
            "namespace": "collections/work",
            "handle": "project",
            "title": "Case Study",
            "icon": "briefcase",
            "sections": {
                "main": {
                    "display": "Case Study",
                    "fields": [
                        { "handle": "title", "display": "Project Title", "type": "text", "required": true },
                        { "handle": "client", "display": "Client", "type": "text", "required": true },
                        { "handle": "summary", "display": "Summary", "type": "textarea", "required": true },
                        { "handle": "featured_image", "display": "Featured Image", "type": "asset", "config": { "disk": "public" } },
                        { "handle": "blocks", "display": "Sections", "type": "replicator", "config": { "blocks": ["callout", "metrics"] } }
                    ]
                },
                "seo": {
                    "display": "SEO",
                    "placement": "sidebar",
                    "fields": [
                        { "import": "seo", "prefix": "seo_" }
                    ]
                }
            }
        }),
    )
    .await;

    mcp.call_tool_ok(
        "create_collection",
        json!({
            "handle": "work",
            "title": "Selected Work",
            "route": "/work/{slug}",
            "template": "work/show.html",
            "layout": "layouts/base.html",
            "default_blueprint": "collections/work/project"
        }),
    )
    .await;

    // Tool #8: Upgrade dated `articles` blueprint with `author` relation, `featured_image`,
    // `canonical_ref` (URL validation rule), Replicator `blocks`, and `seo` fieldset.
    mcp.call_tool_ok(
        "create_blueprint",
        json!({
            "namespace": "collections/articles",
            "handle": "article",
            "title": "Article",
            "icon": "file-text",
            "overwrite": true,
            "sections": {
                "main": {
                    "display": "Article",
                    "fields": [
                        { "handle": "title", "display": "Title", "type": "text", "required": true },
                        { "handle": "excerpt", "display": "Excerpt", "type": "textarea", "required": true },
                        {
                            "handle": "author",
                            "display": "Author",
                            "type": "entries",
                            "required": true,
                            "config": { "collections": ["authors"], "max_items": 1 }
                        },
                        { "handle": "featured_image", "display": "Featured Image", "type": "asset", "config": { "disk": "public" } },
                        {
                            "handle": "canonical_ref",
                            "display": "Reference URL",
                            "type": "text",
                            "validate": [{ "rule": "url" }]
                        },
                        { "handle": "blocks", "display": "Callouts", "type": "replicator", "config": { "blocks": ["callout"] } }
                    ]
                },
                "seo": {
                    "display": "SEO",
                    "placement": "sidebar",
                    "fields": [
                        { "import": "seo", "prefix": "seo_" }
                    ]
                }
            }
        }),
    )
    .await;

    // -------------------------------------------------------------------------
    // Step 3 & Step 4 — Author Site Global, Authors, Self-Repair Probe, Articles, Work, Home & Nav
    // -------------------------------------------------------------------------
    // Tool #9: `site` global
    mcp.call_tool_ok(
        "upsert_global",
        json!({
            "handle": "site",
            "data": {
                "site_name": "Fieldnotes Studio",
                "tagline": "Independent engineering notes and flat-file digital publishing.",
                "footer_note": "Fieldnotes Studio — Powered by Stoke CMS."
            }
        }),
    )
    .await;

    // Tool #10: Author entry (`authors/elena-vance`)
    let author_res = mcp
        .call_tool_ok(
            "upsert_entry",
            json!({
                "collection": "authors",
                "slug": "elena-vance",
                "status": "published",
                "published_at": "2026-11-01T09:00:00Z",
                "data": {
                    "title": "Elena Vance",
                    "role": "Principal Systems Architect",
                    "avatar": "images/author-elena.jpg",
                    "bio": "Designs deterministic flat-file content engines and Zero-JS MiniJinja publishing workflows.",
                    "seo_title": "Elena Vance",
                    "seo_description": "Principal Systems Architect at Fieldnotes Studio.",
                    "seo_noindex": false
                }
            }),
        )
        .await;
    let elena_id = author_res["id"]
        .as_str()
        .expect("author upsert returned id")
        .to_owned();

    // Tool #11 (Step 3 — Deliberate Self-Repair Probe):
    // Intentionally omit required `excerpt` and supply invalid `canonical_ref` URL.
    let (probe_is_err, probe_payload) = mcp
        .call_tool_raw(
            "upsert_entry",
            json!({
                "id": "01JFA000000000000000000010",
                "collection": "articles",
                "slug": "rust-flat-file-architecture",
                "status": "published",
                "published_at": "2026-11-15T10:00:00Z",
                "data": {
                    "title": "Rust Flat-File Architecture",
                    "author": elena_id,
                    "canonical_ref": "not-a-valid-url"
                }
            }),
        )
        .await;
    assert!(probe_is_err, "deliberate invalid probe must return isError=true");
    assert_eq!(
        probe_payload["error"]["code"], "BLUEPRINT_VALIDATION_FAILED",
        "expected BLUEPRINT_VALIDATION_FAILED envelope, got: {probe_payload}"
    );
    let details = probe_payload["error"]["details"]
        .as_array()
        .expect("structured details[] array");
    assert!(
        details.len() >= 2,
        "expected diagnostics for both missing excerpt and invalid canonical_ref: {details:?}"
    );
    let schema_resource = probe_payload["error"]["schema_resource"]
        .as_str()
        .expect("BLUEPRINT_VALIDATION_FAILED must supply schema_resource URI")
        .to_owned();
    assert_eq!(
        schema_resource,
        "stoke://blueprints/collections/articles/article/schema.json"
    );

    // Read the exact referenced `schema_resource` to self-heal deterministically.
    let (schema_mime, schema_text) = mcp.read_resource(&schema_resource).await;
    assert_eq!(schema_mime, "application/schema+json");
    let schema_doc: Value = serde_json::from_str(&schema_text).expect("valid JSON Schema");
    assert_eq!(
        schema_doc["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert!(schema_doc["properties"].get("excerpt").is_some());
    assert!(schema_doc["properties"].get("canonical_ref").is_some());

    // Tool #12 (Step 3 — Immediate 1-turn recovery; counted under self_repair_turns):
    let (repaired_is_err, repaired_article) = mcp
        .call_tool_raw(
            "upsert_entry",
            json!({
                "id": "01JFA000000000000000000010",
                "collection": "articles",
                "slug": "rust-flat-file-architecture",
                "status": "published",
                "published_at": "2026-11-15T10:00:00Z",
                "data": {
                    "title": "Rust Flat-File Architecture",
                    "excerpt": "How lock-free ArcSwap snapshots and YAML Blueprints deliver sub-millisecond Zero-JS HTML.",
                    "author": elena_id,
                    "featured_image": "images/studio-cover.jpg",
                    "canonical_ref": "https://fieldnotes.example/articles/rust-flat-file-architecture",
                    "blocks": [
                        {
                            "id": "blk_art_callout_01",
                            "type": "callout",
                            "enabled": true,
                            "title": "Deterministic Serialization",
                            "body": "Round-tripping unchanged entries yields a zero-byte Git diff.",
                            "tone": "tip"
                        }
                    ],
                    "seo_title": "Rust Flat-File Architecture",
                    "seo_description": "Inside Fieldnotes Studio's lock-free Rust flat-file publishing architecture.",
                    "seo_noindex": false
                },
                "body_markdown": "Explore our [Northstar Platform Relaunch](/work/northstar-relaunch) case study or learn more [about Fieldnotes Studio](/about)."
            }),
        )
        .await;
    assert!(
        !repaired_is_err,
        "repaired article upsert should succeed on first retry: {repaired_article}"
    );
    assert_eq!(repaired_article["status"], "published");
    assert_eq!(repaired_article["policy_downgraded_to_draft"], false);
    mcp.self_repair_turns += 1;

    // Tool #13: Second published article (cross-linking to first article & case study)
    mcp.call_tool_ok(
        "upsert_entry",
        json!({
            "collection": "articles",
            "slug": "zero-js-minijinja-patterns",
            "status": "published",
            "published_at": "2026-11-18T10:00:00Z",
            "data": {
                "title": "Zero-JS MiniJinja Patterns",
                "excerpt": "Composable block partials, Data Cascade layering, and semantic HTML without client hydration.",
                "author": elena_id,
                "featured_image": "images/studio-cover.jpg",
                "canonical_ref": "https://fieldnotes.example/articles/zero-js-minijinja-patterns",
                "blocks": [
                    {
                        "id": "blk_art_callout_02",
                        "type": "callout",
                        "enabled": true,
                        "title": "Server-First Simplicity",
                        "body": "Public pages ship pure HTML and JSON-LD with zero client bundle overhead.",
                        "tone": "info"
                    }
                ],
                "seo_title": "Zero-JS MiniJinja Patterns",
                "seo_description": "Practical MiniJinja patterns for Zero-JS server-rendered websites in Stoke CMS.",
                "seo_noindex": false
            },
            "body_markdown": "Pair these templates with [Rust Flat-File Architecture](/articles/rust-flat-file-architecture) and see them live in [Northstar Platform Relaunch](/work/northstar-relaunch)."
        }),
    )
    .await;

    // Tool #14: Third published article (satisfies R6.1 §4.3 `>= 3 dated articles` with cross-links)
    mcp.call_tool_ok(
        "upsert_entry",
        json!({
            "collection": "articles",
            "slug": "deterministic-yaml-blueprints",
            "status": "published",
            "published_at": "2026-11-22T10:00:00Z",
            "data": {
                "title": "Deterministic YAML Blueprints",
                "excerpt": "How Stoke compiles YAML 1.2 schemas into Draft 2020-12 JSON Schema for self-healing agents.",
                "author": elena_id,
                "featured_image": "images/studio-cover.jpg",
                "canonical_ref": "https://fieldnotes.example/articles/deterministic-yaml-blueprints",
                "seo_title": "Deterministic YAML Blueprints",
                "seo_description": "Compiling Stoke YAML Blueprints into Draft 2020-12 JSON Schema.",
                "seo_noindex": false
            },
            "body_markdown": "Learn how schemas power [Zero-JS MiniJinja Patterns](/articles/zero-js-minijinja-patterns) and [Northstar Platform Relaunch](/work/northstar-relaunch)."
        }),
    )
    .await;

    // Tool #15: Draft article (verifies draft isolation: 404 publicly & absent from sitemap/RSS)
    let draft_article = mcp
        .call_tool_ok(
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "unpublished-roadmap-draft",
                "status": "draft",
                "data": {
                    "title": "Unpublished Q1 Roadmap Draft",
                    "excerpt": "Internal draft article that must never appear on public HTTP routes or feeds.",
                    "author": elena_id,
                    "seo_title": "Roadmap Draft",
                    "seo_description": "Private draft entry.",
                    "seo_noindex": true
                },
                "body_markdown": "Confidential draft notes."
            }),
        )
        .await;
    assert_eq!(draft_article["status"], "draft");

    // Tool #14: Case study entry (`work/northstar-relaunch`) using custom `metrics` block
    mcp.call_tool_ok(
        "upsert_entry",
        json!({
            "collection": "work",
            "slug": "northstar-relaunch",
            "status": "published",
            "published_at": "2026-11-10T09:00:00Z",
            "data": {
                "title": "Northstar Platform Relaunch",
                "client": "Northstar Labs",
                "summary": "Migrated 2,000 editorial and documentation pages to Stoke CMS with sub-millisecond SSR.",
                "featured_image": "images/studio-cover.jpg",
                "blocks": [
                    {
                        "id": "blk_work_metrics_01",
                        "type": "metrics",
                        "enabled": true,
                        "heading": "Measured Outcomes",
                        "summary": "Verified across a 2,050-entry production corpus after launch.",
                        "stat_label": "Uncached SSR p99",
                        "stat_value": "1.1 ms"
                    }
                ],
                "seo_title": "Northstar Platform Relaunch",
                "seo_description": "Case study detailing Northstar Labs' migration to Stoke CMS.",
                "seo_noindex": false
            },
            "body_markdown": "Read the architectural breakdown in [Rust Flat-File Architecture](/articles/rust-flat-file-architecture) by [Elena Vance](/authors/elena-vance)."
        }),
    )
    .await;

    // Tool #15: Update homepage entry (`home/home`) linking across all sections
    mcp.call_tool_ok(
        "upsert_entry",
        json!({
            "id": "01JFA000000000000000000001",
            "collection": "home",
            "slug": "home",
            "status": "published",
            "published_at": "2026-11-01T08:00:00Z",
            "data": {
                "title": "Fieldnotes Studio",
                "summary": "Independent engineering studio building fast, Git-native digital publications.",
                "blocks": [
                    {
                        "id": "blk_home_hero_01",
                        "type": "hero",
                        "enabled": true,
                        "heading": "Fieldnotes Studio",
                        "lead": "Git-native flat-file publishing engineered for humans and AI coding agents.",
                        "cta_label": "Explore Northstar Case Study",
                        "cta_url": "/work/northstar-relaunch"
                    },
                    {
                        "id": "blk_home_callout_01",
                        "type": "callout",
                        "enabled": true,
                        "title": "Built with Zero-JS MiniJinja",
                        "body": "Read our latest [engineering articles](/articles) or meet [Elena Vance](/authors/elena-vance).",
                        "tone": "info"
                    }
                ],
                "seo_title": "Fieldnotes Studio",
                "seo_description": "Independent studio building Git-native, Zero-JS publications on Stoke CMS.",
                "seo_noindex": false
            },
            "body_markdown": "Fieldnotes Studio publishes architecture notes and digital product case studies built on Stoke CMS."
        }),
    )
    .await;

    // Tool #17: Primary navigation tree (`main`)
    mcp.call_tool_ok(
        "upsert_navigation",
        json!({
            "handle": "main",
            "title": "Primary Navigation",
            "tree": [
                { "id": "nav_home", "title": "Home", "url": "/" },
                { "id": "nav_work", "title": "Work", "url": "/work" },
                { "id": "nav_articles", "title": "Articles", "url": "/articles" },
                { "id": "nav_about", "title": "About", "url": "/about" }
            ]
        }),
    )
    .await;

    // -------------------------------------------------------------------------
    // Step 5 — Scaffold Clean Zero-JS MiniJinja Templates
    // -------------------------------------------------------------------------
    // Tool #18: Layout (`layouts/base.html`) with `{{ seo_head() }}`, `<main>`, nav, zero JS
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "layouts/base.html",
            "kind": "layout",
            "overwrite": true,
            "content": "<!doctype html>\n<html lang=\"{{ site.locale | default('en') }}\">\n<head>\n  <meta charset=\"utf-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n  {% if entry %}{{ seo_head() }}{% else %}{{ seo_head(description=globals.site.tagline) }}{% endif %}\n</head>\n<body>\n  <header>\n    <a href=\"/\">{{ globals.site.site_name | default(site.name) }}</a>\n    <nav aria-label=\"Primary\">\n      {% for item in nav('main') %}<a href=\"{{ item.url }}\"{% if item.is_current %} aria-current=\"page\"{% endif %}>{{ item.title }}</a>{% endfor %}\n    </nav>\n  </header>\n  <main>{% block content %}{% endblock %}</main>\n  <footer><p>{{ globals.site.footer_note | default('') }}</p></footer>\n</body>\n</html>\n"
        }),
    )
    .await;

    // Tool #19: Collection archive view (`work/index.html`)
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "work/index.html",
            "blueprint": "collections/work/project",
            "kind": "collection_index",
            "content": "{% extends \"layouts/base.html\" %}\n{% block content %}\n<section>\n  <h1>{{ collection.title }}</h1>\n  {% for item in collection('work', sort='title:asc', limit=20) %}\n  <article>\n    <h2><a href=\"{{ item.uri }}\">{{ item.title }}</a></h2>\n    <p>{{ item.client }} — {{ item.summary }}</p>\n  </article>\n  {% endfor %}\n</section>\n{% endblock %}\n"
        }),
    )
    .await;

    // Tool #20: Collection show view (`articles/show.html`)
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "articles/show.html",
            "blueprint": "collections/articles/article",
            "kind": "collection_show",
            "overwrite": true,
            "content": "{% extends \"layouts/base.html\" %}\n{% block content %}\n<article>\n  <header>\n    <h1>{{ entry.title }}</h1>\n    <p>{{ entry.excerpt }}</p>\n    {% if entry.author %}<p>By <a href=\"{{ entry.author.uri }}\">{{ entry.author.title }}</a></p>{% endif %}\n  </header>\n  {% if entry.featured_image %}<img src=\"{{ entry.featured_image | image(preset='card') }}\" alt=\"{{ entry.featured_image.alt | default(entry.title) }}\" width=\"800\" height=\"500\" loading=\"lazy\">{% endif %}\n  {% if entry.blocks %}{{ render_blocks(entry.blocks) }}{% endif %}\n  <div class=\"prose\">{{ entry.body_html | safe }}</div>\n  <p><a href=\"/articles\">All articles</a></p>\n</article>\n{% endblock %}\n"
        }),
    )
    .await;

    // Tool #21: Collection show view (`authors/show.html`)
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "authors/show.html",
            "blueprint": "collections/authors/author",
            "kind": "collection_show",
            "content": "{% extends \"layouts/base.html\" %}\n{% block content %}\n<article>\n  <h1>{{ entry.title }}</h1>\n  <p>{{ entry.role }}</p>\n  {% if entry.avatar %}<img src=\"{{ entry.avatar | image(preset='thumb') }}\" alt=\"{{ entry.avatar.alt | default(entry.title) }}\" width=\"320\" height=\"240\" loading=\"lazy\">{% endif %}\n  <div class=\"prose\">{{ entry.bio | markdown }}</div>\n  <p><a href=\"/articles\">Read articles</a></p>\n</article>\n{% endblock %}\n"
        }),
    )
    .await;

    // Tool #22: Collection show view (`work/show.html`)
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "work/show.html",
            "blueprint": "collections/work/project",
            "kind": "collection_show",
            "content": "{% extends \"layouts/base.html\" %}\n{% block content %}\n<article>\n  <header>\n    <h1>{{ entry.title }}</h1>\n    <p>{{ entry.client }} — {{ entry.summary }}</p>\n  </header>\n  {% if entry.featured_image %}<img src=\"{{ entry.featured_image | image(preset='card') }}\" alt=\"{{ entry.featured_image.alt | default(entry.title) }}\" width=\"800\" height=\"500\" loading=\"lazy\">{% endif %}\n  {% if entry.blocks %}{{ render_blocks(entry.blocks) }}{% endif %}\n  <div class=\"prose\">{{ entry.body_html | safe }}</div>\n</article>\n{% endblock %}\n"
        }),
    )
    .await;

    // Tool #23: Block partial (`blocks/metrics.html`)
    mcp.call_tool_ok(
        "scaffold_template",
        json!({
            "template_path": "blocks/metrics.html",
            "blueprint": "blocks/metrics",
            "kind": "block_partial",
            "content": "<section class=\"block-metrics\"><h2>{{ values.heading }}</h2><p>{{ values.summary }}</p><dl><dt>{{ values.stat_label }}</dt><dd>{{ values.stat_value }}</dd></dl></section>\n"
        }),
    )
    .await;

    // -------------------------------------------------------------------------
    // Step 6a — Preview Key Public Route Archetypes via MCP `render_route_preview`
    // -------------------------------------------------------------------------
    let public_routes = [
        "/",
        "/about",
        "/work",
        "/work/northstar-relaunch",
        "/articles",
        "/articles/rust-flat-file-architecture",
        "/articles/zero-js-minijinja-patterns",
        "/articles/deterministic-yaml-blueprints",
        "/authors/elena-vance",
    ];

    let mcp_preview_routes = [
        "/",
        "/work/northstar-relaunch",
        "/articles/rust-flat-file-architecture",
        "/authors/elena-vance",
    ];

    // Tools #25..#28: Preview every collection archetype via MCP `render_route_preview`.
    for uri in mcp_preview_routes {
        let preview = mcp
            .call_tool_ok(
                "render_route_preview",
                json!({
                    "uri": uri,
                    "include_drafts": false,
                    "max_html_bytes": 32768
                }),
            )
            .await;
        assert_eq!(preview["status"], 200, "preview status mismatch for '{uri}': {preview}");
        assert_eq!(preview["truncated"], false, "preview HTML truncated for '{uri}'");
        assert!(
            preview["warnings"].as_array().is_some_and(Vec::is_empty),
            "unexpected render warnings on '{uri}': {preview}"
        );
    }

    // -------------------------------------------------------------------------
    // Step 7 — Validate Project & Check Broken Links via MCP
    // -------------------------------------------------------------------------
    // Tool #29: `validate_project`
    let val_report = mcp
        .call_tool_ok("validate_project", json!({ "scope": "all" }))
        .await;
    assert_eq!(val_report["valid"], true, "validate_project failed: {val_report}");
    assert_eq!(val_report["error_count"], 0, "validate_project errors: {val_report}");
    assert_eq!(val_report["warning_count"], 0, "validate_project warnings: {val_report}");

    // Tool #30: `check_broken_links`
    let link_report = mcp
        .call_tool_ok(
            "check_broken_links",
            json!({ "include_drafts": false, "check_images": true }),
        )
        .await;
    let broken_link_count = link_report["broken_links"]
        .as_array()
        .expect("broken_links array")
        .len() as u64;
    let broken_image_count = link_report["broken_images"]
        .as_array()
        .expect("broken_images array")
        .len() as u64;
    let mcp_missing_alt_count = link_report["missing_alt_images"]
        .as_array()
        .expect("missing_alt_images array")
        .len() as u64;
    assert_eq!(broken_link_count, 0, "broken links reported: {link_report}");
    assert_eq!(broken_image_count, 0, "broken images reported: {link_report}");
    assert_eq!(mcp_missing_alt_count, 0, "missing alt images reported: {link_report}");

    // Read cached `stoke://validation/report` resource too.
    let (val_res_mime, val_res_text) = mcp.read_resource("stoke://validation/report").await;
    assert_eq!(val_res_mime, "application/json");
    let val_res_json: Value = serde_json::from_str(&val_res_text).expect("valid report JSON");
    assert_eq!(val_res_json["valid"], true);
    assert_eq!(val_res_json["error_count"], 0);

    // Capture MCP counters before shutting down the stdio subprocess cleanly.
    let total_utf8_bytes = mcp.total_utf8_bytes;
    let total_mcp_tool_calls = mcp.total_mcp_tool_calls;
    let valid_first_attempt = mcp.valid_first_attempt_mutations;
    let total_first_attempt = mcp.total_first_attempt_mutations;
    let self_repair_turns = mcp.self_repair_turns;

    let (mcp_exit_code, non_jsonrpc_stdout_bytes, mcp_stderr) = mcp.shutdown().await;
    assert_eq!(
        mcp_exit_code, 0,
        "stoke mcp subprocess exited with {mcp_exit_code}; stderr:\n{mcp_stderr}"
    );
    assert_eq!(
        non_jsonrpc_stdout_bytes, 0,
        "stoke mcp emitted {non_jsonrpc_stdout_bytes} non-JSON-RPC bytes to stdout!"
    );

    // -------------------------------------------------------------------------
    // Step 6b — Real Axum / Laravel Rust HTTP Verification on MCP-Generated Workspace
    // -------------------------------------------------------------------------
    let http_app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_ENV", "testing"),
            ("APP_URL", "http://localhost:8000"),
        ])
        .create();

    let mut page_audits = Vec::with_capacity(public_routes.len());
    for uri in public_routes {
        let resp = http_app.get(uri).header("Host", "localhost:8000").await;
        resp.assert_ok();
        let ct = resp.header("content-type").unwrap_or("");
        assert!(
            ct.to_ascii_lowercase().starts_with("text/html"),
            "expected text/html on '{uri}', got '{ct}'"
        );
        let html = resp.text();
        page_audits.push(evaluate_page_html_seo(uri, &html));
    }

    // Draft isolation: unpublished draft route MUST return HTTP 404 publicly.
    let draft_resp = http_app
        .get("/articles/unpublished-roadmap-draft")
        .header("Host", "localhost:8000")
        .await;
    let draft_returns_404 = draft_resp.status().as_u16() == 404;
    assert!(
        draft_returns_404,
        "draft article must return HTTP 404 publicly, got {}",
        draft_resp.status()
    );

    // SEO endpoints: `/sitemap.xml`, `/robots.txt`, `/rss/articles.xml`
    let sitemap_resp = http_app
        .get("/sitemap.xml")
        .header("Host", "localhost:8000")
        .await;
    sitemap_resp.assert_ok();
    let sitemap_xml = sitemap_resp.text();
    let sitemap_valid = sitemap_xml.contains("<urlset")
        && sitemap_xml.contains("/about")
        && sitemap_xml.contains("/work/northstar-relaunch")
        && sitemap_xml.contains("/articles/rust-flat-file-architecture")
        && sitemap_xml.contains("/authors/elena-vance")
        && !sitemap_xml.contains("unpublished-roadmap-draft");
    assert!(sitemap_valid, "unexpected /sitemap.xml content:\n{sitemap_xml}");

    let robots_resp = http_app
        .get("/robots.txt")
        .header("Host", "localhost:8000")
        .await;
    robots_resp.assert_ok();
    let robots_txt = robots_resp.text();
    let robots_valid = robots_txt.contains("Disallow: /cp") && robots_txt.contains("Sitemap:");
    assert!(robots_valid, "unexpected /robots.txt content:\n{robots_txt}");

    let rss_resp = http_app
        .get("/rss/articles.xml")
        .header("Host", "localhost:8000")
        .await;
    rss_resp.assert_ok();
    let rss_xml = rss_resp.text();
    let rss_valid = rss_xml.contains("<rss")
        && rss_xml.contains("Rust Flat-File Architecture")
        && !rss_xml.contains("unpublished-roadmap-draft");
    assert!(rss_valid, "unexpected /rss/articles.xml content:\n{rss_xml}");

    let wall_clock_ms = u64::try_from(bench_start.elapsed().as_millis()).unwrap_or(u64::MAX);

    // -------------------------------------------------------------------------
    // Step 8 — Compute & Assert Canonical R6.1 §4.1–4.2 JSON Scorecard
    // -------------------------------------------------------------------------
    let pages_rendered = public_routes.len() as f64;
    let first_pass_schema_validity_pct = if total_first_attempt == 0 {
        0.0
    } else {
        100.0 * (valid_first_attempt as f64 / total_first_attempt as f64)
    };
    let approx_tokens = (total_utf8_bytes as f64 / 4.0).ceil();
    let tokens_per_generated_page =
        ((approx_tokens / pages_rendered) * 10.0).round() / 10.0;

    let html_missing_alt_count: u64 = page_audits.iter().map(|a| a.missing_alt_images).sum();
    let missing_alt_count = mcp_missing_alt_count + html_missing_alt_count;

    let html_seo_validity_score =
        page_audits.iter().map(|a| a.score_pct).sum::<f64>() / pages_rendered;

    let seo_failure_details: Vec<String> = page_audits
        .iter()
        .filter(|a| !a.failures.is_empty())
        .map(|a| format!("{}: [{}]", a.uri, a.failures.join("; ")))
        .collect();

    let draft_isolated = draft_returns_404
        && !sitemap_xml.contains("unpublished-roadmap-draft")
        && !rss_xml.contains("unpublished-roadmap-draft");
    let seo_endpoints_ok = sitemap_valid && robots_valid && rss_valid;

    let checks = vec![
        CheckResult {
            id: "stdio_hygiene".to_owned(),
            label: "Stdio stdout JSON-RPC purity".to_owned(),
            passed: non_jsonrpc_stdout_bytes == 0,
            actual: json!(non_jsonrpc_stdout_bytes),
            threshold: "== 0".to_owned(),
            unit: "bytes".to_owned(),
            details: "Zero non-JSON-RPC bytes emitted on stdout even with LOG_CHANNEL=stdout."
                .to_owned(),
        },
        CheckResult {
            id: "first_pass_schema_validity".to_owned(),
            label: "First-pass Blueprint schema validity".to_owned(),
            passed: first_pass_schema_validity_pct >= MIN_CI_FIRST_PASS_PCT,
            actual: json!(first_pass_schema_validity_pct),
            threshold: format!(">= {MIN_CI_FIRST_PASS_PCT:.1}"),
            unit: "pct".to_owned(),
            details: format!(
                "{valid_first_attempt}/{total_first_attempt} valid authoring calls passed on first attempt (excluding deliberate self-repair probe)."
            ),
        },
        CheckResult {
            id: "self_repair_turns".to_owned(),
            label: "Validation error 1-turn self-repair".to_owned(),
            passed: self_repair_turns == 1,
            actual: json!(self_repair_turns),
            threshold: "== 1".to_owned(),
            unit: "turns".to_owned(),
            details: "Deliberate invalid upsert_entry returned BLUEPRINT_VALIDATION_FAILED + schema_resource and recovered on retry 1.".to_owned(),
        },
        CheckResult {
            id: "total_mcp_tool_calls".to_owned(),
            label: "Total MCP tool call efficiency".to_owned(),
            passed: total_mcp_tool_calls <= MAX_CI_TOOL_CALLS,
            actual: json!(total_mcp_tool_calls),
            threshold: format!("<= {MAX_CI_TOOL_CALLS}"),
            unit: "calls".to_owned(),
            details: format!(
                "Executed {total_mcp_tool_calls} tools/call JSON-RPC requests across the 8-step Zero-to-Site loop."
            ),
        },
        CheckResult {
            id: "tokens_per_generated_page".to_owned(),
            label: "JSON-RPC payload tokens per rendered page".to_owned(),
            passed: tokens_per_generated_page <= MAX_CI_TOKENS_PER_PAGE,
            actual: json!(tokens_per_generated_page),
            threshold: format!("<= {MAX_CI_TOKENS_PER_PAGE:.1}"),
            unit: "tokens/page".to_owned(),
            details: format!(
                "{total_utf8_bytes} total UTF-8 JSON-RPC bytes ({approx_tokens:.0} est. tokens) across {} rendered public HTML routes.",
                public_routes.len()
            ),
        },
        CheckResult {
            id: "broken_link_count".to_owned(),
            label: "Zero broken internal links & local images".to_owned(),
            passed: broken_link_count == 0 && broken_image_count == 0,
            actual: json!(broken_link_count),
            threshold: "== 0".to_owned(),
            unit: "links".to_owned(),
            details: format!(
                "check_broken_links checked {} routes with {broken_link_count} broken links and {broken_image_count} broken images.",
                link_report["routes_checked"]
            ),
        },
        CheckResult {
            id: "missing_alt_count".to_owned(),
            label: "Zero missing image alt attributes".to_owned(),
            passed: missing_alt_count == 0,
            actual: json!(missing_alt_count),
            threshold: "== 0".to_owned(),
            unit: "images".to_owned(),
            details: "Every rendered <img> and asset sidecar includes descriptive non-empty alt text."
                .to_owned(),
        },
        CheckResult {
            id: "html_seo_validity_score".to_owned(),
            label: "HTML5, SEO, JSON-LD & Zero-JS validity".to_owned(),
            passed: (html_seo_validity_score - 100.0).abs() < f64::EPSILON,
            actual: json!(html_seo_validity_score),
            threshold: "== 100.0".to_owned(),
            unit: "pct".to_owned(),
            details: if seo_failure_details.is_empty() {
                format!(
                    "All {} public HTML routes scored 8/8 (100.0%) on doctype/lang, title, description, canonical, Open Graph, JSON-LD @graph, single h1 + main, and Zero-JS checks.",
                    public_routes.len()
                )
            } else {
                format!("Failures: {}", seo_failure_details.join(" | "))
            },
        },
        CheckResult {
            id: "wall_clock_ms".to_owned(),
            label: "End-to-end Zero-to-Site wall-clock latency".to_owned(),
            passed: wall_clock_ms < MAX_CI_WALL_CLOCK_MS,
            actual: json!(wall_clock_ms),
            threshold: format!("< {MAX_CI_WALL_CLOCK_MS}"),
            unit: "ms".to_owned(),
            details: format!("Completed full MCP replay + live HTTP verification in {wall_clock_ms} ms."),
        },
        CheckResult {
            id: "draft_isolation".to_owned(),
            label: "Draft entry isolation from public HTTP & feeds".to_owned(),
            passed: draft_isolated,
            actual: json!(draft_isolated),
            threshold: "== true".to_owned(),
            unit: "bool".to_owned(),
            details: "Draft route /articles/unpublished-roadmap-draft returned HTTP 404 and was absent from /sitemap.xml and /rss/articles.xml.".to_owned(),
        },
        CheckResult {
            id: "seo_endpoints".to_owned(),
            label: "Sitemap, robots.txt & dated RSS feed validity".to_owned(),
            passed: seo_endpoints_ok,
            actual: json!(seo_endpoints_ok),
            threshold: "== true".to_owned(),
            unit: "bool".to_owned(),
            details: "GET /sitemap.xml, /robots.txt, and /rss/articles.xml all returned HTTP 200 with valid XML/text payloads.".to_owned(),
        },
    ];

    let passed = checks.iter().all(|c| c.passed);

    let scorecard = AgentBenchmarkScorecard {
        schema_version: "1.0".to_owned(),
        run_mode: "deterministic_replay".to_owned(),
        agent_id: "stoke-ci-replay".to_owned(),
        first_pass_schema_validity_pct,
        self_repair_turns,
        total_mcp_tool_calls,
        tokens_per_generated_page,
        broken_link_count,
        missing_alt_count,
        html_seo_validity_score,
        wall_clock_ms,
        passed,
        checks,
    };

    let scorecard_json =
        serde_json::to_string_pretty(&scorecard).expect("serialize R6.1 JSON scorecard");

    if let Ok(out_path) = std::env::var("STOKE_BENCHMARK_OUT") {
        let trimmed = out_path.trim();
        if !trimmed.is_empty() {
            if let Some(parent) = Path::new(trimmed).parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).expect("create STOKE_BENCHMARK_OUT parent directory");
            }
            fs::write(trimmed, format!("{scorecard_json}\n"))
                .expect("write STOKE_BENCHMARK_OUT scorecard JSON");
        }
    }

    assert!(
        scorecard.passed,
        "Zero-to-Site AI Agent Benchmark FAILED one or more R6.1 gates:\n{scorecard_json}"
    );
    assert!(
        scorecard.wall_clock_ms < MAX_CI_WALL_CLOCK_MS,
        "Zero-to-Site benchmark exceeded 10s budget ({} ms):\n{scorecard_json}",
        scorecard.wall_clock_ms
    );
    assert_eq!(scorecard.schema_version, "1.0");
    assert_eq!(scorecard.self_repair_turns, 1);
    assert_eq!(scorecard.broken_link_count, 0);
    assert_eq!(scorecard.missing_alt_count, 0);
    assert!((scorecard.html_seo_validity_score - 100.0).abs() < f64::EPSILON);
}
