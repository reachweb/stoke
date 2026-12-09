use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use stoke_core::config::{ConfigError, MediaConfig, MediaFit, StokeConfig};
use stoke_core::fs::SafePath;
use stoke_media::{
    DEFAULT_TRANSFORM_QUALITY, ImageTransformer, LocalMediaDisk, MAX_SIDECAR_BYTES, MediaService,
    OutputFormat, TransformParams, parse_sidecar_yaml, preset_url, sidecar_path_for,
    signed_custom_url,
};
use stoke_templates::{
    ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta, TemplateEngine,
    TemplateEngineConfig,
};

use crate::http::handlers::media::MediaTransformState;

/// Fallback development signing key used only when neither `STOKE_MEDIA_SIGNING_KEY` nor `APP_KEY`
/// is configured in the environment.
const DEV_FALLBACK_MEDIA_SIGNING_KEY: &[u8] =
    b"stoke-dev-media-signing-key-configure-app-key-in-production";

/// Resolves the HMAC-SHA256 signing key used for `/img/custom/...` transforms.
#[must_use]
pub fn resolve_media_signing_key() -> Arc<[u8]> {
    for var in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Arc::from(trimmed.as_bytes());
            }
        }
    }
    Arc::from(DEV_FALLBACK_MEDIA_SIGNING_KEY)
}

/// Decoupled [`MediaUrlResolver`] implementation bridging `stoke-media` HMAC signing and sidecar
/// metadata lookups into `stoke-templates` without coupling the two crates directly.
#[derive(Debug, Clone)]
pub struct SignedMediaUrlResolver {
    asset_root: PathBuf,
    media_config: Arc<MediaConfig>,
    signing_key: Arc<[u8]>,
}

impl SignedMediaUrlResolver {
    /// Creates a new [`SignedMediaUrlResolver`].
    #[must_use]
    pub fn new(
        asset_root: impl Into<PathBuf>,
        media_config: Arc<MediaConfig>,
        signing_key: Arc<[u8]>,
    ) -> Self {
        Self {
            asset_root: asset_root.into(),
            media_config,
            signing_key,
        }
    }
}

impl MediaUrlResolver for SignedMediaUrlResolver {
    fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
        let has_overrides = request.width.is_some()
            || request.height.is_some()
            || request.fit.is_some()
            || request.format.is_some()
            || request.quality.is_some()
            || request.focal_point.is_some();

        if let Some(preset) = request.preset.as_deref()
            && !preset.is_empty()
            && !has_overrides
        {
            return preset_url(preset, asset_path);
        }

        let base_preset = request
            .preset
            .as_deref()
            .and_then(|name| self.media_config.presets.get(name));

        let w = request
            .width
            .or_else(|| base_preset.and_then(|p| p.width));
        let h = request
            .height
            .or_else(|| base_preset.and_then(|p| p.height));

        let fit = request
            .fit
            .as_deref()
            .and_then(parse_media_fit)
            .unwrap_or_else(|| base_preset.map_or(MediaFit::Cover, |p| p.fit));

        let fm = request
            .format
            .as_deref()
            .and_then(|s| OutputFormat::from_str(s).ok())
            .or_else(|| {
                base_preset
                    .and_then(|p| p.format.as_deref())
                    .and_then(|s| OutputFormat::from_str(s).ok())
            })
            .unwrap_or(OutputFormat::Webp);

        let q = request
            .quality
            .unwrap_or_else(|| base_preset.map_or(DEFAULT_TRANSFORM_QUALITY, |p| p.quality))
            .clamp(1, 100);

        let params = TransformParams {
            w,
            h,
            fit,
            fm,
            q,
            focal: request.focal_point,
        };

        signed_custom_url(&self.signing_key, asset_path, &params)
    }

    fn resolve_metadata(&self, asset_path: &str) -> Option<ResolvedImageMeta> {
        let sidecar_rel = sidecar_path_for(asset_path).ok()?;
        let resolved = SafePath::resolve(&self.asset_root, &sidecar_rel).ok()?;
        let meta_fs = fs::metadata(resolved.as_path()).ok()?;
        if !meta_fs.is_file() || meta_fs.len() > MAX_SIDECAR_BYTES as u64 {
            return None;
        }
        let raw_yaml = fs::read_to_string(resolved.as_path()).ok()?;
        let asset_meta = parse_sidecar_yaml(&raw_yaml).ok()?;
        Some(ResolvedImageMeta {
            width: asset_meta.width,
            height: asset_meta.height,
            alt: asset_meta.alt,
            focal_point: Some(asset_meta.focal_point),
        })
    }
}

fn parse_media_fit(raw: &str) -> Option<MediaFit> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cover" => Some(MediaFit::Cover),
        "contain" | "scale" => Some(MediaFit::Contain),
        "crop" => Some(MediaFit::Crop),
        "inside" => Some(MediaFit::Inside),
        _ => None,
    }
}

/// Shared CMS application state registered in the Laravel Rust service container.
///
/// Handlers extract this via `laravel::container::Inject<AppState>` (or resolve it
/// programmatically via `laravel::resolve::<AppState>()`).
#[derive(Debug, Clone)]
pub struct AppState {
    /// Root path of the Stoke workspace/content repository.
    pub root_dir: Arc<PathBuf>,
    /// Loaded and validated CMS configuration (loaded once at boot).
    pub config: Arc<StokeConfig>,
    /// Brand name synced from `config.brand.name`.
    pub brand_name: Arc<str>,
    /// Asset storage and sidecar metadata service.
    pub media_service: Arc<MediaService>,
    /// On-the-fly responsive image transform & BLAKE3 disk cache pipeline.
    pub image_transformer: Arc<ImageTransformer>,
    /// Stateless `/img/{preset}/{*path}` HTTP handler state (transformer + HMAC key).
    pub media_transform_state: MediaTransformState,
    /// CMS-owned MiniJinja template engine wired with [`SignedMediaUrlResolver`].
    pub templates: Arc<TemplateEngine>,
}

impl AppState {
    /// Load configuration from `<cwd>/config/stoke.yaml` (or defaults) and build state.
    pub fn new() -> Self {
        let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::load_from_root(root_dir).unwrap_or_else(|err| {
            panic!("failed to load Stoke configuration: {err}");
        })
    }

    /// Load and validate `config/stoke.yaml` (or zero-config defaults) anchored at `root_dir`.
    pub fn load_from_root(root_dir: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let root_dir = root_dir.into();
        let config_path = root_dir.join("config/stoke.yaml");
        let config = StokeConfig::load_from_file_or_default(&config_path)?;
        Ok(Self::from_config(root_dir, config))
    }

    /// Build application state from an already-loaded [`StokeConfig`].
    pub fn from_config(root_dir: impl Into<PathBuf>, config: StokeConfig) -> Self {
        let root_dir = root_dir.into();
        let brand_name: Arc<str> = Arc::from(config.brand.name.as_str());
        let signing_key = resolve_media_signing_key();

        let asset_root = root_dir.join(&config.storage.asset_root);
        let cache_dir = root_dir.join(&config.storage.image_cache_dir);
        let url_prefix = config
            .storage
            .disks
            .get(&config.storage.default_disk)
            .and_then(|d| d.url.clone())
            .unwrap_or_else(|| "/assets".to_owned());

        let disk = Arc::new(LocalMediaDisk::new(&asset_root).with_url_prefix(url_prefix));
        let media_service = Arc::new(MediaService::new(
            config.storage.default_disk.clone(),
            disk,
            config.media.clone(),
        ));
        let image_transformer = Arc::new(ImageTransformer::new(
            Arc::clone(&media_service),
            cache_dir,
            config.media.clone(),
        ));
        let media_transform_state =
            MediaTransformState::new(Arc::clone(&image_transformer), signing_key.as_ref());

        let media_resolver = Arc::new(SignedMediaUrlResolver::new(
            asset_root,
            Arc::new(config.media.clone()),
            signing_key,
        ));
        let template_config = TemplateEngineConfig::default().with_media_resolver(media_resolver);
        let templates = Arc::new(
            TemplateEngine::with_config(root_dir.join("templates"), template_config)
                .unwrap_or_else(|err| {
                    panic!("failed to initialize Stoke template engine: {err}");
                }),
        );

        Self {
            root_dir: Arc::new(root_dir),
            config: Arc::new(config),
            brand_name,
            media_service,
            image_transformer,
            media_transform_state,
            templates,
        }
    }

    /// Build application state with an explicit workspace root directory and brand name (tests).
    pub fn with_root(root_dir: impl Into<PathBuf>, brand_name: impl Into<Arc<str>>) -> Self {
        let root_dir = root_dir.into();
        let brand_name = brand_name.into();
        let mut config = StokeConfig::default();
        config.brand.name = brand_name.to_string();

        Self::from_config(root_dir, config)
    }

    /// Convenience accessor for the workspace root path.
    pub fn root(&self) -> &Path {
        self.root_dir.as_path()
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use stoke_media::{AssetMeta, DEFAULT_FOCAL_POINT, serialize_sidecar_yaml, sidecar_path_for};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn signed_media_url_resolver_bridges_templates_and_media_hmac_without_coupling() {
        let dir = TempDir::new().unwrap();
        let asset_root = dir.path().join("storage/app/public/assets");
        let tpl_root = dir.path().join("templates");
        fs::create_dir_all(&asset_root).unwrap();
        fs::create_dir_all(&tpl_root).unwrap();

        // Write a sidecar `.meta/cover.jpg.yaml` so `resolve_metadata` supplies intrinsic dims & alt.
        let sidecar_rel = sidecar_path_for("heroes/cover.jpg").unwrap();
        let sidecar_abs = asset_root.join(sidecar_rel);
        fs::create_dir_all(sidecar_abs.parent().unwrap()).unwrap();
        let meta = AssetMeta {
            alt: Some("Mountain sunrise".to_owned()),
            caption: None,
            credit: None,
            focal_point: DEFAULT_FOCAL_POINT,
            width: Some(1600),
            height: Some(900),
            mime: "image/jpeg".to_owned(),
            bytes: 12345,
            content_hash: None,
            updated_at: None,
            custom: Default::default(),
        };
        fs::write(&sidecar_abs, serialize_sidecar_yaml(&meta).unwrap()).unwrap();

        fs::write(
            tpl_root.join("media.html"),
            "PRESET={{ 'heroes/cover.jpg' | image(preset='hero') }}\nCUSTOM={{ 'heroes/cover.jpg' | image(w=400, fm='webp', q=80) }}\nPIC={{ picture('heroes/cover.jpg', preset='card') }}",
        )
        .unwrap();

        let state = AppState::with_root(dir.path(), "Stoke");
        let rendered = state
            .templates
            .render_template("media.html", json!({}))
            .unwrap();

        assert!(
            rendered.contains("PRESET=&#x2f;img&#x2f;hero&#x2f;heroes&#x2f;cover.jpg"),
            "got: {rendered}"
        );
        assert!(
            rendered.contains("CUSTOM=&#x2f;img&#x2f;custom&#x2f;heroes&#x2f;cover.jpg?"),
            "got: {rendered}"
        );
        assert!(rendered.contains("&amp;s="), "expected signed URL: {rendered}");
        assert!(
            rendered.contains(r#"type="image/avif""#)
                && rendered.contains(r#"type="image/webp""#)
                && rendered.contains(r#"alt="Mountain sunrise""#)
                && rendered.contains(r#"width="1600""#)
                && rendered.contains(r#"height="900""#),
            "expected picture with AVIF/WebP and sidecar metadata: {rendered}"
        );
    }
}
