//! `stoke assets:sync [--folder <DIR>] [--dry-run] [--force] [--prune] [--path <DIR>] [--json]`
//!
//! Generates and refreshes `.meta/<filename>.yaml` sidecars for media assets copied directly
//! into the assets folder (computing intrinsic pixel dimensions for raster images and SVGs,
//! canonical MIME types, byte sizes, and BLAKE3 content hashes) while strictly preserving
//! editorial metadata (`alt`, `caption`, `credit`, `focal_point`, `custom`) and producing
//! zero-byte diffs on unchanged assets.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use laravel::console::{Console, clap};
use serde::Serialize;
use stoke_core::config::StokeConfig;
use stoke_core::fs::SafePath;
use stoke_media::{
    LocalMediaDisk, MediaDisk, MediaService, SyncMetadataOptions, SyncMetadataReport,
    SyncSkippedAsset,
};

use crate::state::AppState;

/// CLI command synchronizing `.meta/*.yaml` sidecars for media assets on disk.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "assets:sync",
    alias = "stoke:assets:sync",
    about = "Generate or refresh .meta/*.yaml sidecars for hand-copied or updated media assets"
)]
pub struct AssetsSyncCommand {
    /// Optional relative asset subfolder to scan (defaults to the entire media disk).
    #[arg(long, default_value = "")]
    pub folder: String,

    /// Preview planned sidecar changes without writing or deleting files.
    #[arg(long)]
    pub dry_run: bool,

    /// Rewrite sidecars even when intrinsic metadata already matches (editorial fields are preserved).
    #[arg(long)]
    pub force: bool,

    /// Delete orphaned `.meta/*.yaml` sidecars whose corresponding asset file no longer exists.
    #[arg(long)]
    pub prune: bool,

    /// Optional workspace root override (defaults to the current working directory).
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit a machine-readable JSON summary report.
    #[arg(long)]
    pub json: bool,
}

/// JSON report emitted by `stoke assets:sync --json`.
#[derive(Debug, Clone, Serialize)]
pub struct AssetsSyncCliReport {
    pub ok: bool,
    pub disk: String,
    pub folder: String,
    pub dry_run: bool,
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub pruned: Vec<String>,
    pub skipped: Vec<SyncSkippedAsset>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Runs asset sidecar synchronization directly against a local workspace root without requiring
/// a booted SQL database (used by both `stoke assets:sync --path` and unit/integration tests).
pub async fn run_assets_sync_at(
    workspace_root: &Path,
    options: SyncMetadataOptions,
) -> Result<(String, SyncMetadataReport), String> {
    let dotenv = crate::console::workspace_db::parse_dotenv_file(&workspace_root.join(".env"));
    let config_path = workspace_root.join("config/stoke.yaml");
    let config = StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
        std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
    })
    .map_err(|err| format!("failed to load config/stoke.yaml: {err}"))?;
    let disk_name = config.storage.default_disk.clone();
    let local_root_rel = config
        .storage
        .active_local_asset_root()
        .ok_or_else(|| {
            format!(
                "default disk '{disk_name}' is non-local; omit --path to run against the active S3/remote storage disk"
            )
        })?
        .to_owned();
    let safe_root = SafePath::resolve(workspace_root, &local_root_rel)
        .map_err(|err| format!("invalid local asset root '{local_root_rel}': {err}"))?;
    let url_prefix = config
        .storage
        .active_local_public_url_prefix()
        .unwrap_or_else(|| "/assets".to_owned());
    let disk: Arc<dyn MediaDisk> = Arc::new(
        LocalMediaDisk::new(safe_root.into_path_buf()).with_url_prefix(url_prefix),
    );
    let service = MediaService::new(&disk_name, disk, config.media.clone());
    let report = service
        .sync_metadata(options)
        .await
        .map_err(|err| format!("failed to sync asset metadata: {err}"))?;
    Ok((disk_name, report))
}

#[laravel::console::command]
impl AssetsSyncCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let options = SyncMetadataOptions {
            folder: self.folder.clone(),
            dry_run: self.dry_run,
            force: self.force,
            prune: self.prune,
        };

        let result: Result<(String, SyncMetadataReport), String> = if let Some(ref dir) = self.path
        {
            run_assets_sync_at(dir, options).await
        } else if let Ok(state) = laravel::resolve::<AppState>().await {
            let disk_name = state.media_service.disk_name().to_owned();
            match state.media_service.sync_metadata(options).await {
                Ok(report) => {
                    if !self.dry_run && report.has_changes() {
                        state.invalidate_assets_count_cache();
                        state.invalidate_media_metadata_cache(None);
                    }
                    Ok((disk_name, report))
                }
                Err(err) => Err(format!("failed to sync asset metadata: {err}")),
            }
        } else {
            let cwd = std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?;
            run_assets_sync_at(&cwd, options).await
        };

        match result {
            Ok((disk, report)) => {
                if self.json {
                    let payload = AssetsSyncCliReport {
                        ok: report.skipped.is_empty(),
                        disk,
                        folder: self.folder,
                        dry_run: self.dry_run,
                        created: report.created,
                        updated: report.updated,
                        unchanged: report.unchanged,
                        pruned: report.pruned,
                        skipped: report.skipped,
                        error: None,
                    };
                    let serialized = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| "{\"ok\":false}".to_owned());
                    console.line(serialized);
                    return Ok(u8::from(!payload.ok));
                }

                let mode = if self.dry_run { " (dry-run)" } else { "" };
                console.info(format!(
                    "Synced media sidecars on disk '{disk}'{mode}: {} created, {} updated, {} unchanged, {} pruned, {} skipped.",
                    report.created.len(),
                    report.updated.len(),
                    report.unchanged.len(),
                    report.pruned.len(),
                    report.skipped.len(),
                ));
                for path in &report.created {
                    console.line(format!("  + {path}"));
                }
                for path in &report.updated {
                    console.line(format!("  ~ {path}"));
                }
                for path in &report.pruned {
                    console.line(format!("  - {path}"));
                }
                for skipped in &report.skipped {
                    console.warn(format!("  ! {} ({})", skipped.path, skipped.reason));
                }
                Ok(u8::from(!report.skipped.is_empty()))
            }
            Err(err) => {
                if self.json {
                    let payload = AssetsSyncCliReport {
                        ok: false,
                        disk: String::new(),
                        folder: self.folder,
                        dry_run: self.dry_run,
                        created: Vec::new(),
                        updated: Vec::new(),
                        unchanged: Vec::new(),
                        pruned: Vec::new(),
                        skipped: Vec::new(),
                        error: Some(err),
                    };
                    let serialized = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| "{\"ok\":false}".to_owned());
                    console.line(serialized);
                } else {
                    console.error(format!("stoke assets:sync failed: {err}"));
                }
                Ok(1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([20, 80, 160, 255]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode png");
        buf
    }

    #[tokio::test]
    async fn assets_sync_creates_sidecars_for_hand_copied_png_svg_m4a_preserves_alt_and_prunes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(
            root.join("config/stoke.yaml"),
            "sites:\n  - handle: el\n    name: Syllaboom\n    locale: el\n    url_prefix: /\n    url: https://syllaboom.example\n    default: true\n",
        )
        .unwrap();

        let assets = root.join("storage/app/public/assets");
        fs::create_dir_all(assets.join("heroes")).unwrap();
        fs::create_dir_all(assets.join("audio")).unwrap();
        fs::create_dir_all(assets.join("icons")).unwrap();
        fs::create_dir_all(assets.join("heroes/.meta")).unwrap();

        fs::write(assets.join("heroes/banner.png"), make_png(640, 360)).unwrap();
        fs::write(
            assets.join("icons/mark.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 48"><rect width="120" height="48"/></svg>"#,
        )
        .unwrap();
        // Minimal valid ISO-BMFF ftyp box for `.m4a`
        fs::write(
            assets.join("audio/clip.m4a"),
            b"\x00\x00\x00\x14ftypM4A \x00\x00\x00\x00M4A ",
        )
        .unwrap();
        // Hidden macOS file must be ignored completely
        fs::write(assets.join(".DS_Store"), b"finder").unwrap();
        // Orphaned sidecar whose asset was removed
        fs::write(
            assets.join("heroes/.meta/deleted.png.yaml"),
            "mime_type: image/png\nbytes: 10\n",
        )
        .unwrap();

        // 1. Dry-run reports creations & prune without touching disk.
        let (_, dry) = run_assets_sync_at(
            root,
            SyncMetadataOptions {
                dry_run: true,
                prune: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(dry.created.len(), 3);
        assert_eq!(dry.pruned, vec!["heroes/.meta/deleted.png.yaml"]);
        assert!(!assets.join("heroes/.meta/banner.png.yaml").exists());
        assert!(assets.join("heroes/.meta/deleted.png.yaml").exists());

        // 2. Real sync creates sidecars with dimensions and prunes orphan.
        let (_, first) = run_assets_sync_at(
            root,
            SyncMetadataOptions {
                prune: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(first.created.len(), 3);
        assert_eq!(first.pruned, vec!["heroes/.meta/deleted.png.yaml"]);
        assert!(first.skipped.is_empty());
        assert!(!assets.join("heroes/.meta/deleted.png.yaml").exists());
        assert!(!assets.join(".meta/.DS_Store.yaml").exists());

        let png_yaml = fs::read_to_string(assets.join("heroes/.meta/banner.png.yaml")).unwrap();
        let png_meta = stoke_media::parse_sidecar_yaml(&png_yaml).unwrap();
        assert_eq!(png_meta.width, Some(640));
        assert_eq!(png_meta.height, Some(360));
        assert_eq!(png_meta.mime, "image/png");

        let svg_yaml = fs::read_to_string(assets.join("icons/.meta/mark.svg.yaml")).unwrap();
        let svg_meta = stoke_media::parse_sidecar_yaml(&svg_yaml).unwrap();
        assert_eq!(svg_meta.width, Some(120));
        assert_eq!(svg_meta.height, Some(48));
        assert_eq!(svg_meta.mime, "image/svg+xml");

        let m4a_yaml = fs::read_to_string(assets.join("audio/.meta/clip.m4a.yaml")).unwrap();
        let m4a_meta = stoke_media::parse_sidecar_yaml(&m4a_yaml).unwrap();
        assert_eq!(m4a_meta.mime, "audio/mp4");

        // 3. Add localized alt text and re-run sync -> zero-byte diff (unchanged).
        let with_alt = format!("alt:\n  el: Πανό\n  en: Banner\n{png_yaml}");
        fs::write(assets.join("heroes/.meta/banner.png.yaml"), &with_alt).unwrap();
        let (_, second) = run_assets_sync_at(root, SyncMetadataOptions::default())
            .await
            .unwrap();
        assert!(second.created.is_empty());
        assert!(second.updated.is_empty());
        assert_eq!(second.unchanged.len(), 3);
        assert_eq!(
            fs::read_to_string(assets.join("heroes/.meta/banner.png.yaml")).unwrap(),
            with_alt
        );

        // 4. Replace PNG with new dimensions -> updates width/height while preserving localized alt!
        fs::write(assets.join("heroes/banner.png"), make_png(800, 450)).unwrap();
        let (_, third) = run_assets_sync_at(root, SyncMetadataOptions::default())
            .await
            .unwrap();
        assert_eq!(third.updated, vec!["heroes/banner.png"]);
        let refreshed_yaml =
            fs::read_to_string(assets.join("heroes/.meta/banner.png.yaml")).unwrap();
        let refreshed = stoke_media::parse_sidecar_yaml(&refreshed_yaml).unwrap();
        assert_eq!(refreshed.width, Some(800));
        assert_eq!(refreshed.height, Some(450));
        assert_eq!(refreshed.alt_for_exact_site("el"), Some("Πανό"));
        assert_eq!(refreshed.alt_for_exact_site("en"), Some("Banner"));
    }
}
