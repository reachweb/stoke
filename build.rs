use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=resources/views/app.html");
    println!("cargo::rerun-if-changed=public/vendor/stoke-cp");
    println!("cargo::rerun-if-changed=public/vendor/stoke-cp/.vite/manifest.json");
    println!("cargo::rerun-if-changed=public/vendor/stoke-cp/manifest.json");
    println!("cargo::rerun-if-changed=public/vendor/stoke-cp/assets");
    println!("cargo::rerun-if-changed=public/vendor/stoke-forms/forms.js");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let generated_path = out_dir.join("embedded_cp_assets.rs");

    let build_dir = manifest_dir.join("public/vendor/stoke-cp");
    let manifest_path = {
        let vite_manifest = build_dir.join(".vite/manifest.json");
        if vite_manifest.is_file() {
            vite_manifest
        } else {
            build_dir.join("manifest.json")
        }
    };

    let mut out = fs::File::create(&generated_path).expect("create embedded_cp_assets.rs");
    if manifest_path.is_file() {
        let abs_manifest = fs::canonicalize(&manifest_path).expect("canonicalize manifest.json");
        writeln!(
            out,
            "pub const EMBEDDED_MANIFEST_JSON: Option<&str> = Some(include_str!({:?}));",
            abs_manifest.to_string_lossy()
        )
        .expect("write manifest constant");

        let mut files: Vec<(String, PathBuf)> = Vec::new();
        let assets_dir = build_dir.join("assets");
        if assets_dir.is_dir() {
            collect_files(&assets_dir, &assets_dir, &mut files);
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));

        writeln!(out, "pub const EMBEDDED_ASSET_FILES: &[(&str, &[u8])] = &[").expect("write start");
        for (rel, abs) in &files {
            println!("cargo::rerun-if-changed=public/vendor/stoke-cp/assets/{rel}");
            writeln!(
                out,
                "    ({rel:?}, include_bytes!({:?})),",
                abs.to_string_lossy()
            )
            .expect("write asset entry");
        }
        writeln!(out, "];").expect("write end");
    } else {
        writeln!(
            out,
            "pub const EMBEDDED_MANIFEST_JSON: Option<&str> = None;"
        )
        .expect("write empty manifest");
        writeln!(out, "pub const EMBEDDED_ASSET_FILES: &[(&str, &[u8])] = &[];")
            .expect("write empty assets");
    }

    let forms_js_path = manifest_dir.join("public/vendor/stoke-forms/forms.js");
    if forms_js_path.is_file() {
        let abs_forms_js = fs::canonicalize(&forms_js_path).expect("canonicalize forms.js");
        writeln!(
            out,
            "pub const EMBEDDED_FORMS_JS: Option<&[u8]> = Some(include_bytes!({:?}));",
            abs_forms_js.to_string_lossy()
        )
        .expect("write embedded forms js");
    } else {
        writeln!(out, "pub const EMBEDDED_FORMS_JS: Option<&[u8]> = None;")
            .expect("write empty embedded forms js");
    }

    emit_upgrade_metadata(&manifest_dir, &out_dir);
}

fn emit_upgrade_metadata(manifest_dir: &Path, out_dir: &Path) {
    let target = env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned());
    let migrations_dir = manifest_dir.join("database/migrations");
    let mut migration_names: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&migrations_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path.extension().and_then(|ext| ext.to_str()) == Some("rs")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                migration_names.push(stem.to_owned());
            }
        }
    }
    migration_names.sort();

    let meta_path = out_dir.join("upgrade_metadata.rs");
    let mut out = fs::File::create(&meta_path).expect("create upgrade_metadata.rs");
    writeln!(out, "pub const BUILD_TARGET: &str = {target:?};").expect("write BUILD_TARGET");
    writeln!(out, "pub const EMBEDDED_MIGRATIONS: &[&str] = &[").expect("write start");
    for name in &migration_names {
        writeln!(out, "    {name:?},").expect("write migration name");
    }
    writeln!(out, "];").expect("write end");
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(base, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(base)
            && let Ok(abs) = fs::canonicalize(&path)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !rel_str.starts_with('.') {
                out.push((rel_str, abs));
            }
        }
    }
}
