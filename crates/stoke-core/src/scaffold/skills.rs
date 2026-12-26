//! Compile-time embedded Stoke CMS Agent Skills (`.agents/skills/stoke-*/SKILL.md`, `T3.8`).
//!
//! All 6 skills are compiled directly into the `stoke` binary via `include_str!` so `stoke init`
//! and `stoke skills:sync` work offline and deterministically across platforms.

use std::path::Path;

use crate::fs::atomic_write_string;
use crate::scaffold::{ScaffoldError, ScaffoldReport, resolve_non_symlink_scaffold_path};

/// Metadata and verbatim Markdown content of an embedded Stoke Agent Skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSkill {
    /// Skill name matching `^[a-z0-9]+(-[a-z0-9]+)*$` and the parent directory name.
    pub name: &'static str,
    /// Workspace-relative POSIX path (`.agents/skills/<name>/SKILL.md`).
    pub rel_path: &'static str,
    /// Full UTF-8 `SKILL.md` contents including portable `name` + `description` frontmatter.
    pub content: &'static str,
}

/// All 6 modular Stoke Agent Skills embedded at compile time.
pub const EMBEDDED_SKILLS: &[EmbeddedSkill] = &[
    EmbeddedSkill {
        name: "stoke-architecture",
        rel_path: ".agents/skills/stoke-architecture/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-architecture/SKILL.md"),
    },
    EmbeddedSkill {
        name: "stoke-blueprints",
        rel_path: ".agents/skills/stoke-blueprints/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-blueprints/SKILL.md"),
    },
    EmbeddedSkill {
        name: "stoke-templating",
        rel_path: ".agents/skills/stoke-templating/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-templating/SKILL.md"),
    },
    EmbeddedSkill {
        name: "stoke-content-modeling",
        rel_path: ".agents/skills/stoke-content-modeling/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-content-modeling/SKILL.md"),
    },
    EmbeddedSkill {
        name: "stoke-media-seo",
        rel_path: ".agents/skills/stoke-media-seo/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-media-seo/SKILL.md"),
    },
    EmbeddedSkill {
        name: "stoke-control-panel",
        rel_path: ".agents/skills/stoke-control-panel/SKILL.md",
        content: include_str!("../../../../.agents/skills/stoke-control-panel/SKILL.md"),
    },
];

/// Writes or refreshes all 6 embedded Stoke Agent Skills under `<root>/.agents/skills/`.
///
/// - Missing files are always created (unless `dry_run` is `true`, in which case they are recorded
///   in `report.created` without touching disk).
/// - Existing files with identical byte contents are recorded in `report.unchanged`.
/// - Existing files with different contents are overwritten when `overwrite_existing` is `true`
///   (recorded in `report.overwritten`) or preserved when `overwrite_existing` is `false`
///   (recorded in `report.skipped`).
/// - User-authored skills in sibling `.agents/skills/<custom>/` folders are never touched.
pub fn sync_skills(
    root: &Path,
    overwrite_existing: bool,
    dry_run: bool,
) -> Result<ScaffoldReport, ScaffoldError> {
    let mut report = ScaffoldReport::default();

    for skill in EMBEDDED_SKILLS {
        let safe = resolve_non_symlink_scaffold_path(root, skill.rel_path)?;
        let path = safe.as_path();

        if path.exists() {
            let existing = std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            if existing == skill.content {
                report.unchanged.push(skill.rel_path.to_owned());
            } else if overwrite_existing {
                if !dry_run {
                    atomic_write_string(safe.as_path(), skill.content)?;
                }
                report.overwritten.push(skill.rel_path.to_owned());
            } else {
                report.skipped.push(skill.rel_path.to_owned());
            }
        } else {
            if !dry_run {
                atomic_write_string(safe.as_path(), skill.content)?;
            }
            report.created.push(skill.rel_path.to_owned());
        }
    }

    Ok(report)
}
