//! Consistency & verification suite for all 6 Stoke Agent Skills (`T3.8`).
//!
//! Enforces every contract from `docs/research/R3.1_rmcp_and_agent_skills_spec.md` §5:
//! 1. All 6 `.agents/skills/<name>/SKILL.md` files exist on disk and match `EMBEDDED_SKILLS`
//!    byte-for-byte.
//! 2. Frontmatter contains ONLY `name` and `description` (zero vendor-specific keys), matches
//!    `^[a-z0-9]+(-[a-z0-9]+)*$`, equals the parent directory name, and obeys length & line-count
//!    progressive-disclosure budgets (`<= 500` lines).
//! 3. Every referenced MCP tool name exists in a real `StokeMcpServer::tool_router().list_all()`,
//!    every `stoke://` resource URI matches one of the 8 canonical MCP resources, and all 25 MCP
//!    tools are documented across the skills.
//! 4. Every fenced `yaml`, `html`/`jinja`/`minijinja`, and `json` code block across all 6 skills
//!    parses/validates/compiles cleanly against real Stoke parsers (`serde-saphyr`, `StokeConfig`,
//!    `Blueprint`, `Fieldset`, `CollectionConfig`, `TaxonomyConfig`, `AssetMeta`, and
//!    `TemplateEngine::compile_check`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use stoke_core::config::StokeConfig;
use stoke_core::models::{CollectionConfig, TaxonomyConfig};
use stoke_core::scaffold::skills::EMBEDDED_SKILLS;
use stoke_core::schema::{Blueprint, Fieldset, schema_yaml_options};
use stoke_mcp::StokeMcpServer;
use stoke_media::AssetMeta;
use stoke_templates::TemplateEngine;
use tempfile::TempDir;

const FORBIDDEN_FRONTMATTER_KEYS: &[&str] = &[
    "globs",
    "alwaysApply",
    "applyTo",
    "triggers",
    "allowed-tools",
    "model",
    "context",
    "hooks",
    "user-invocable",
    "disable-model-invocation",
    "agent",
    "version",
    "license",
    "compatibility",
    "metadata",
];

const EXPECTED_SKILLS: &[&str] = &[
    "stoke-architecture",
    "stoke-blueprints",
    "stoke-templating",
    "stoke-content-modeling",
    "stoke-media-seo",
    "stoke-control-panel",
];

const CANONICAL_RESOURCE_URIS: &[&str] = &[
    "stoke://site/map",
    "stoke://blueprints/{namespace}/{handle}",
    "stoke://blueprints/{namespace}/{handle}/schema.json",
    "stoke://content/{collection}/{slug}",
    "stoke://templates/{path}",
    "stoke://validation/report",
    "stoke://assets/missing-alt",
    "stoke://assets/{path}/meta",
    "stoke://forms/{handle}",
    "stoke://forms/{handle}/schema.json",
];

struct CodeFence {
    lang: String,
    body: String,
    start_line: usize,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn split_frontmatter(raw: &str) -> (&str, &str) {
    let rest = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
        .expect("SKILL.md must start with YAML frontmatter fence `---`");
    let end = rest
        .find("\n---\n")
        .or_else(|| rest.find("\r\n---\r\n"))
        .expect("SKILL.md must have closing frontmatter fence `---`");
    let fm = &rest[..end];
    let body_start = end + if rest[end..].starts_with("\r\n") { 7 } else { 5 };
    (fm, &rest[body_start..])
}

fn extract_code_fences(markdown: &str) -> Vec<CodeFence> {
    let mut fences = Vec::new();
    let mut in_fence = false;
    let mut lang = String::new();
    let mut body = String::new();
    let mut start_line = 0usize;

    for (idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim();
        if !in_fence {
            if let Some(after) = trimmed.strip_prefix("```") {
                in_fence = true;
                lang = after
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                body.clear();
                start_line = idx + 1;
            }
        } else if trimmed == "```" {
            fences.push(CodeFence {
                lang: lang.clone(),
                body: body.clone(),
                start_line,
            });
            in_fence = false;
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }

    assert!(!in_fence, "unclosed fenced code block starting at line {start_line}");
    fences
}

fn strip_code_fences(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if line.trim().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

async fn build_live_mcp_server() -> (TempDir, StokeMcpServer) {
    let dir = TempDir::new().expect("temp dir");
    let server = app::console::build_mcp_server_for_workspace(dir.path(), false, false)
        .await
        .expect("build live StokeMcpServer");
    (dir, server)
}

#[test]
fn all_six_skills_exist_match_embedded_bytes_and_obey_frontmatter_and_budget_rules() {
    let root = repo_root();
    assert_eq!(EMBEDDED_SKILLS.len(), EXPECTED_SKILLS.len());

    let name_re = Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap();

    for expected_name in EXPECTED_SKILLS {
        let embedded = EMBEDDED_SKILLS
            .iter()
            .find(|s| s.name == *expected_name)
            .unwrap_or_else(|| panic!("missing embedded skill '{expected_name}'"));

        let expected_rel = format!(".agents/skills/{expected_name}/SKILL.md");
        assert_eq!(embedded.rel_path, expected_rel);

        let disk_path = root.join(&expected_rel);
        assert!(
            disk_path.is_file(),
            "missing skill file on disk: {}",
            disk_path.display()
        );
        let disk_content = fs::read_to_string(&disk_path).expect("read SKILL.md");
        assert_eq!(
            disk_content, embedded.content,
            "EMBEDDED_SKILLS content drifted from {}",
            disk_path.display()
        );

        let line_count = disk_content.lines().count();
        assert!(
            line_count <= 500,
            "{expected_rel} exceeds 500-line ceiling ({line_count} lines)"
        );

        let (fm_yaml, body) = split_frontmatter(&disk_content);
        assert!(
            !body.trim().is_empty(),
            "{expected_rel} body must not be empty"
        );

        let fm_map: IndexMap<String, Value> =
            serde_saphyr::from_str_with_options(fm_yaml, schema_yaml_options())
                .unwrap_or_else(|err| panic!("{expected_rel} frontmatter parse failed: {err}"));

        // Enforce ONLY `name` and `description` keys (`R3.1 §5.2`).
        for forbidden in FORBIDDEN_FRONTMATTER_KEYS {
            assert!(
                !fm_map.contains_key(*forbidden),
                "{expected_rel} contains forbidden frontmatter key '{forbidden}'"
            );
        }
        let keys: BTreeSet<&str> = fm_map.keys().map(String::as_str).collect();
        let allowed: BTreeSet<&str> = ["name", "description"].into_iter().collect();
        assert_eq!(
            keys, allowed,
            "{expected_rel} frontmatter must contain ONLY `name` and `description`, got: {keys:?}"
        );

        let name = fm_map["name"]
            .as_str()
            .expect("frontmatter `name` must be a string");
        assert_eq!(
            name, *expected_name,
            "{expected_rel} frontmatter `name` must match parent directory name"
        );
        assert!(
            !name.is_empty() && name.len() <= 64 && name_re.is_match(name),
            "{expected_rel} frontmatter `name` '{name}' violates ^[a-z0-9]+(-[a-z0-9]+)*$"
        );

        let description = fm_map["description"]
            .as_str()
            .expect("frontmatter `description` must be a string");
        assert!(
            !description.trim().is_empty() && description.chars().count() <= 1024,
            "{expected_rel} frontmatter `description` invalid length"
        );
        assert!(
            description.contains("Use when"),
            "{expected_rel} frontmatter `description` must state explicit 'Use when...' trigger boundary"
        );
    }

    // Also confirm no stray unembedded skill directories exist under `.agents/skills/`.
    let skills_root = root.join(".agents/skills");
    let mut disk_dirs: Vec<String> = fs::read_dir(&skills_root)
        .expect("read .agents/skills")
        .filter_map(|entry| {
            let e = entry.ok()?;
            e.file_type().ok()?.is_dir().then(|| e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    disk_dirs.sort();
    let mut expected_sorted: Vec<String> =
        EXPECTED_SKILLS.iter().map(|s| (*s).to_owned()).collect();
    expected_sorted.sort();
    assert_eq!(disk_dirs, expected_sorted);
}

#[tokio::test]
async fn all_referenced_mcp_tools_and_resources_exist_in_live_stoke_mcp_server() {
    let (_tmp, server) = build_live_mcp_server().await;
    let live_tools: BTreeSet<String> = server
        .tool_router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    assert_eq!(
        live_tools.len(),
        33,
        "expected all 33 MCP tools registered in StokeMcpServer, got: {live_tools:?}"
    );

    let canonical_resources: BTreeSet<&str> = CANONICAL_RESOURCE_URIS.iter().copied().collect();

    // Matches backticked snake_case MCP tool invocations/names (e.g., `upsert_entry` or `render_route_preview(...)`)
    let tool_ref_re = Regex::new(
        r"`((?:get|list|query|search|semantic|create|upsert|update|delete|scaffold|validate|render|check|triage|summarize)_[a-z0-9_]+)(?:\([^`]*\))?`",
    )
    .unwrap();
    let resource_ref_re = Regex::new(r"`(stoke://[^`]+)`").unwrap();

    let mut documented_tools = BTreeSet::new();
    let mut documented_resources = BTreeSet::new();

    for skill in EMBEDDED_SKILLS {
        let (_, body) = split_frontmatter(skill.content);
        let prose = strip_code_fences(body);

        for cap in tool_ref_re.captures_iter(&prose) {
            let candidate = &cap[1];
            // Ignore non-tool Rust/MiniJinja identifiers like `render_blocks` or `get_with_limit`.
            if matches!(candidate, "render_blocks" | "get_with_limit") {
                continue;
            }
            assert!(
                live_tools.contains(candidate),
                "skill '{}' references unknown MCP tool `{candidate}`; registered tools: {live_tools:?}",
                skill.name
            );
            documented_tools.insert(candidate.to_owned());
        }

        for cap in resource_ref_re.captures_iter(&prose) {
            let uri = &cap[1];
            assert!(
                canonical_resources.contains(uri),
                "skill '{}' references unknown MCP resource URI `{uri}`; registered URIs: {canonical_resources:?}",
                skill.name
            );
            documented_resources.insert(uri.to_owned());
        }
    }

    // Verify all 25 live MCP tools and all 8 canonical resources are covered across the skills.
    assert_eq!(
        documented_tools, live_tools,
        "mismatch between documented tools across skills and live StokeMcpServer tools"
    );
    let expected_res_owned: BTreeSet<String> =
        CANONICAL_RESOURCE_URIS.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        documented_resources, expected_res_owned,
        "mismatch between documented stoke:// resources and canonical resource catalog"
    );
}

#[test]
fn all_embedded_yaml_minijinja_and_json_snippets_parse_validate_and_compile_cleanly() {
    let tmp = TempDir::new().expect("temp template dir");
    let engine = TemplateEngine::new(tmp.path().join("templates")).expect("init TemplateEngine");

    let mut yaml_blocks_checked = 0usize;
    let mut template_blocks_checked = 0usize;
    let mut json_blocks_checked = 0usize;

    for skill in EMBEDDED_SKILLS {
        let (_, body) = split_frontmatter(skill.content);
        for fence in extract_code_fences(body) {
            match fence.lang.as_str() {
                "yaml" | "yml" => {
                    validate_yaml_snippet(skill.name, fence.start_line, &fence.body);
                    yaml_blocks_checked += 1;
                }
                "html" | "jinja" | "minijinja" => {
                    let template_name = format!("{}_line_{}.html", skill.name, fence.start_line);
                    engine
                        .compile_check(&template_name, &fence.body)
                        .unwrap_or_else(|err| {
                            panic!(
                                "MiniJinja compile_check failed in '{}' (line {}): {err}\n---\n{}",
                                skill.name, fence.start_line, fence.body
                            )
                        });
                    template_blocks_checked += 1;
                }
                "json" => {
                    serde_json::from_str::<Value>(&fence.body).unwrap_or_else(|err| {
                        panic!(
                            "JSON parse failed in '{}' (line {}): {err}\n---\n{}",
                            skill.name, fence.start_line, fence.body
                        )
                    });
                    json_blocks_checked += 1;
                }
                _ => {}
            }
        }
    }

    assert!(
        yaml_blocks_checked >= 9,
        "expected >= 9 YAML snippets across skills, found {yaml_blocks_checked}"
    );
    assert!(
        template_blocks_checked >= 5,
        "expected >= 5 MiniJinja snippets across skills, found {template_blocks_checked}"
    );
    assert!(
        json_blocks_checked >= 1,
        "expected >= 1 JSON snippet across skills, found {json_blocks_checked}"
    );
}

fn validate_yaml_snippet(skill_name: &str, line: usize, yaml: &str) {
    // 1. Every YAML snippet must parse under strict YAML 1.2 rules (zero anchors, zero dup keys).
    let parsed: IndexMap<String, Value> = serde_saphyr::from_str_with_options(yaml, schema_yaml_options())
        .unwrap_or_else(|err| {
            panic!(
                "YAML 1.2 parse failed in '{skill_name}' (line {line}): {err}\n---\n{yaml}"
            )
        });

    // 2. Validate domain-specific snippets against their authoritative Rust structs!
    if parsed.contains_key("brand") && parsed.contains_key("sites") {
        StokeConfig::load_from_str(yaml).unwrap_or_else(|err| {
            panic!("StokeConfig validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("sections") && parsed.contains_key("handle") {
        Blueprint::from_yaml_str(yaml).unwrap_or_else(|err| {
            panic!("Blueprint validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("fields") && parsed.contains_key("handle") {
        Fieldset::from_yaml_str(yaml).unwrap_or_else(|err| {
            panic!("Fieldset validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("route") && parsed.contains_key("dated") {
        CollectionConfig::from_yaml_str(yaml).unwrap_or_else(|err| {
            panic!("CollectionConfig validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("route")
        && parsed
            .get("default_blueprint")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("taxonomies/"))
    {
        TaxonomyConfig::from_yaml_str(yaml).unwrap_or_else(|err| {
            panic!("TaxonomyConfig validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("mime_type") && parsed.contains_key("focal_point") {
        let meta: AssetMeta = serde_saphyr::from_str_with_options(yaml, schema_yaml_options())
            .unwrap_or_else(|err| {
                panic!("AssetMeta parse failed in '{skill_name}' (line {line}): {err}")
            });
        meta.validate().unwrap_or_else(|err| {
            panic!("AssetMeta validation failed in '{skill_name}' (line {line}): {err}")
        });
    } else if parsed.contains_key("tree") {
        // Navigation or Collection tree snippet — verify list of mappings.
        assert!(
            parsed["tree"].is_array(),
            "tree snippet in '{skill_name}' (line {line}) must have array `tree`"
        );
    } else if parsed.contains_key("blueprint") {
        // Entry frontmatter or global set snippet — verify clean frontmatter round-trip.
        let doc_str = format!("---\n{yaml}---\nBody\n");
        stoke_core::codec::parse_frontmatter(&doc_str).unwrap_or_else(|err| {
            panic!("frontmatter parse failed in '{skill_name}' (line {line}): {err}")
        });
    }
}

#[test]
fn starter_agents_md_and_repo_agents_md_stay_distinct() {
    let repo_agents = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("AGENTS.md"))
        .expect("repository AGENTS.md should still exist");
    assert!(
        repo_agents.contains("developing Stoke CMS itself"),
        "repository root AGENTS.md must NEVER be overwritten by starter template"
    );
}
