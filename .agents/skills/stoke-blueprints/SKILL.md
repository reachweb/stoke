---
name: stoke-blueprints
description: Author or modify Stoke CMS YAML Blueprints, Fieldsets, Form schemas, and global Block schemas. Use when creating or editing files under blueprints/, fieldsets/, or blocks/, configuring any of the 20 fieldtypes or Presentation layout items, writing show_when/hide_when conditions, adding validation rules, or fixing BLUEPRINT_VALIDATION_FAILED diagnostics.
---

# Stoke Blueprints, Fieldsets & Global Blocks

Blueprints compile deterministically into **JSON Schema Draft 2020-12** at runtime (`get_blueprint_json_schema`) and drive Control Panel forms, content validation, and MCP self-healing error payloads.

## Schema File Locations & Naming Rules

| Kind | File Path | Registry Key |
| :--- | :--- | :--- |
| Collection blueprint | `blueprints/collections/<collection>/<handle>.yaml` | `collections/<collection>/<handle>` |
| Taxonomy blueprint | `blueprints/taxonomies/<taxonomy>/<handle>.yaml` | `taxonomies/<taxonomy>/<handle>` |
| Global set blueprint | `blueprints/globals/<handle>.yaml` | `globals/<handle>` |
| Form blueprint | `blueprints/forms/<handle>.yaml` | `forms/<handle>` (form-safe fieldtypes only) |
| Reusable fieldset | `fieldsets/<handle>.yaml` | `<handle>` |
| Global block schema | `blocks/<handle>.yaml` | `<handle>` (namespace `blocks`) |

### Strict Schema Invariants

- **Handles:** Blueprint, fieldset, block, section, field, and import `prefix` handles must match `^[a-z0-9_]+$` (snake_case, no hyphens or uppercase).
- **YAML 1.2 safety:** `serde-saphyr` rejects duplicate keys, merge keys (`<<`), anchors/aliases (`&`/`*`), unknown top-level/field keys (`deny_unknown_fields`), and files over 1 MiB.
- **Section placement:** `placement` is `main` (default) or `sidebar`.
- **CP field `width`:** Must be one of `25`, `33`, `50`, `66`, `75`, or `100` (default `100`).
- **Reserved block handles:** Global block schemas under `blocks/` **cannot** declare top-level fields named `id`, `type`, or `enabled` (reserved by the Replicator/Aesop block envelope).
- **Depth caps:** Maximum fieldset `import:` depth is `8`; maximum container nesting depth across `group`/`replicator`/`aesop` is `8`. Circular fieldset imports and circular block references fail load; diamond DAGs are allowed.

## All 20 Native Fieldtypes & Presentation Layout Items

| `type` | Stored Value | Supported `config:` Keys |
| :--- | :--- | :--- |
| `text` | Single-line string | `input_type: text \| email \| tel \| url \| hidden`, `placeholder`, `autocomplete`, `international`, `default_country`, `from_query` |
| `textarea` | Multi-line string | `rows`, `placeholder` |
| `markdown` | Raw Markdown string *(CMS-only)* | — |
| `aesop` | ProseMirror JSON + inline `Set` blocks *(CMS-only)* | `sets: [block_handle, ...]`, `allow_markdown_input: bool` (default `true`) |
| `replicator` | Ordered array of modular blocks *(CMS-only)* | `blocks: [block_handle, ...]`, `min_items`, `max_items` |
| `slug` | URL slug (`^[a-z0-9]+(?:-[a-z0-9]+)*$`) *(CMS-only)* | — |
| `number` | Float or integer | `integer: bool`, `step: number`, `display: number \| counter \| currency \| rating \| scale`, `currency`, `prefix`, `low_label`, `high_label` |
| `toggle` | Boolean (`true` / `false`) | `display: switch \| yes_no \| consent`, `consent_markdown` |
| `select` | Single string or string list | `display: dropdown \| combobox \| radio`, `options: { key: "Label" }` or `["a", "b"]`, `multiple: bool` (default `false`), `searchable: bool` |
| `checkboxes` | Unique string list (always multi) | `display: checkboxes \| ranking`, `options: { key: "Label" }` or `["a", "b"]` |
| `date` | `YYYY-MM-DD` or RFC 3339 date-time | `mode: single \| range`, `time_enabled: bool` (default `false`), `min_date`, `max_date` |
| `time` | Standalone wall-clock `HH:MM` or `HH:MM:SS` | `format: 12h \| 24h`, `min_time`, `max_time`, `step_minutes` |
| `file` | Untrusted visitor upload file ID(s) *(isolated from CMS assets)* | `max_files`, `max_size_mb`, `allowed_extensions`, `allowed_mimes`, `storage_mode: private \| ephemeral_email_only` |
| `asset` | Asset path string (default single) or list *(CMS-only)* | `disk: "public"`, `multiple: bool`, `min_items`, `max_items` |
| `entries` | Entry ULID/slug list (default multi) or single *(CMS-only)* | `collections: ["articles"]`, `multiple: bool`, `min_items`, `max_items` |
| `terms` | Term slug/ULID list (default multi) or single *(CMS-only)* | `taxonomies: ["tags"]`, `multiple: bool`, `min_items`, `max_items` |
| `link` | Discriminated object (`kind: url \| entry \| email`) *(CMS-only)* | `collections: ["pages"]` |
| `code` | Source code string *(CMS-only)* | `language: "rust"` |
| `color` | Hex string (`#RGB`, `#RRGGBB`, `#RRGGBBAA`) | `presets: ["#C84E1D", "#1C1917"]` |
| `group` | Nested keyed object | `fields: [...]` (inline fields or `import:` directives) |

- **Form-safe allowlist (`blueprints/forms/*.yaml`):** Forms reject admin-only CMS fieldtypes (`aesop`, `replicator`, `entries`, `terms`, `asset`, `slug`, `code`, `markdown`, `link`).
- **Non-data `Presentation` layout items:** Add `- presentation: heading | paragraph | divider | spacer` (with `text`, `level`, optional `show_when`/`hide_when`) inside any section `fields:` array. Presentation items carry no submitted value and are omitted from JSON Schema `properties` and submission rows.

Multiplicity precedence for `asset`, `entries`, and `terms`: explicit `config.multiple` wins -> `max_items: 1` forces single -> `max_items > 1` or `min_items` forces list -> defaults (`asset` = single, `entries`/`terms` = list).

## Declarative Validation Rules (`validate:`)

Every rule uses tagged object syntax (`- rule: <name>`):

- `required` — non-empty when visible (shorthand: `required: true` on field)
- `accepted` — explicit boolean `true` (GDPR / consent toggles)
- `min_length: { value: N }` / `max_length: { value: N }` — Unicode character bounds
- `min: { value: N }` / `max: { value: N }` — numeric bounds
- `regex: { pattern: "...", message: "..." }` — compiled with Rust `regex` at schema load
- `email` — structural email check
- `phone` — 7–15 ASCII digits with optional leading `+` and standard phone separators
- `url` — absolute `http(s)://` URL or site-relative `/path`
- `unique_in_collection` — unique across sibling entries in the same `(collection, site)`
- `allowed_values: { values: ["a", "b"] }` — explicit string allowlist
- `allowed_mime_types: { types: ["image/webp", "image/*"] }` — asset MIME constraint
- `min_items: { value: N }` / `max_items: { value: N }` — list/relation/replicator count bounds

## Conditional Visibility (`show_when` / `hide_when`)

Visibility evaluates `show_when && !hide_when`. Hidden fields skip `required` checks and emit a `hidden_field_has_value` warning if populated.

Operators (externally tagged snake_case):
- `equals: { field, value }` / `not_equals: { field, value }`
- `truthy: { field }`
- `in: { field, values: [...] }`
- `all: { conditions: [...] }` / `any: { conditions: [...] }` / `not: <expr>`

**Two-scope resolution:** Inside `group`, `replicator`, or `aesop` sets, field paths resolve relative to the enclosing local object; prefix with `root.<path>` to inspect top-level entry fields. When a fieldset is imported with `prefix: seo_`, Stoke automatically rewrites scope-relative condition paths (e.g., `noindex` -> `seo_noindex`) while preserving `root.*` paths.

## Canonical Verified Examples

### Reusable Fieldset (`fieldsets/seo.yaml`)

```yaml
handle: seo
title: SEO Settings
description: Search metadata and social card overrides.
fields:
  - handle: title
    display: SEO Title
    type: text
    localizable: true
    validate:
      - rule: max_length
        value: 60
  - handle: description
    display: Meta Description
    type: textarea
    localizable: true
    validate:
      - rule: max_length
        value: 160
  - handle: noindex
    display: Hide from Search Engines
    type: toggle
    default: false
  - handle: canonical
    display: Canonical URL
    type: text
    show_when:
      equals:
        field: noindex
        value: false
    validate:
      - rule: url
```

### Global Block Schema (`blocks/hero.yaml`)

```yaml
handle: hero
namespace: blocks
title: Hero Banner
icon: sparkles
sections:
  main:
    display: Hero Content
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: lead
        display: Lead Copy
        type: textarea
      - handle: cta_label
        display: Primary CTA Label
        type: text
        width: 50
      - handle: cta_url
        display: Primary CTA URL
        type: text
        width: 50
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
```

### Collection Blueprint (`blueprints/collections/articles/article.yaml`)

```yaml
handle: article
title: Article
icon: file-text
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
        validate:
          - rule: max_length
            value: 140
      - handle: excerpt
        display: Excerpt
        type: textarea
        required: true
        localizable: true
        validate:
          - rule: max_length
            value: 220
      - handle: body
        display: Body
        type: markdown
        localizable: true
  sidebar:
    display: Metadata & SEO
    placement: sidebar
    fields:
      - handle: featured
        display: Featured Article
        type: toggle
        default: false
        width: 50
      - handle: category
        display: Category
        type: select
        width: 50
        config:
          options:
            engineering: Engineering
            design: Design
            company: Company
      - import: seo
        prefix: seo_
```

## MCP Workflow & Self-Healing Diagnostics

1. Call `list_blueprints` to check existing schemas before creating duplicates.
2. Call `create_blueprint` (`mcp:schema`) to write validated Blueprints, Fieldsets (`namespace: "fieldsets"`), or Blocks (`namespace: "blocks"`). It compiles and returns the Draft 2020-12 JSON Schema immediately.
3. Call `get_blueprint_json_schema` (or read `stoke://blueprints/{namespace}/{handle}/schema.json`) before constructing `upsert_entry` payloads.
4. Run `validate_project` (`scope: "blueprints"` or `"all"`). Fix `unused_blueprint_field` warnings in `--strict` mode by populating unconditional fields on at least one entry or gating optional fields behind `show_when`.

## Anti-Patterns

- Never use hyphens in handles (`my-field` fails `InvalidHandle`; use `my_field`).
- Never use YAML anchors (`&base`) or merge keys (`<<: *base`); use `import:` fieldsets instead.
- Never declare `id`, `type`, or `enabled` inside `blocks/*.yaml`; Stoke owns those Replicator envelope keys.
- Never invent undocumented keys on fields or blueprints (`deny_unknown_fields` rejects them).
