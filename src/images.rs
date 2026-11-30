use egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB safety cap
const MAX_IMAGE_DIM: u32 = 2048;

pub enum ImageLoadState {
    Loaded { texture: TextureHandle, size: Vec2 },
    RemoteBlocked(String),
    Error(String),
}

struct CachedImage {
    modified: Option<SystemTime>,
    state: ImageLoadState,
}

#[derive(Default)]
pub struct LocalImageCache {
    entries: HashMap<String, CachedImage>,
}

impl LocalImageCache {
    pub fn get_or_load(
        &mut self,
        ctx: &Context,
        raw_path: &str,
        base_dir: Option<&Path>,
    ) -> &ImageLoadState {
        let trimmed = raw_path.trim();
        let lower = trimmed.to_ascii_lowercase();

        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("data:")
            || lower.starts_with("javascript:")
        {
            let key = format!("remote:{trimmed}");
            return &self
                .entries
                .entry(key)
                .or_insert_with(|| CachedImage {
                    modified: None,
                    state: ImageLoadState::RemoteBlocked(trimmed.to_string()),
                })
                .state;
        }

        let resolved = resolve_local_path(trimmed, base_dir);
        let key = resolved.to_string_lossy().to_string();
        let current_mod = fs::metadata(&resolved).ok().and_then(|m| m.modified().ok());

        let needs_load = match self.entries.get(&key) {
            Some(cached) => cached.modified != current_mod,
            None => true,
        };

        if needs_load {
            let state = load_local_image(ctx, &resolved, &key);
            self.entries.insert(
                key.clone(),
                CachedImage {
                    modified: current_mod,
                    state,
                },
            );
        }

        &self.entries[&key].state
    }
}

pub fn resolve_local_path(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let cleaned = raw.strip_prefix("file://").unwrap_or(raw);
    let p = Path::new(cleaned);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(dir) = base_dir {
        dir.join(p)
    } else {
        p.to_path_buf()
    }
}

fn load_local_image(ctx: &Context, path: &Path, cache_key: &str) -> ImageLoadState {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return ImageLoadState::Error(format!("Image not found ({}): {e}", path.display())),
    };
    if !meta.is_file() {
        return ImageLoadState::Error(format!("Not a file: {}", path.display()));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return ImageLoadState::Error("Image exceeds 25 MiB safety limit".to_string());
    }

    let dyn_img = match image::open(path) {
        Ok(img) => img,
        Err(e) => return ImageLoadState::Error(format!("Failed to decode image: {e}")),
    };

    let resized = if dyn_img.width() > MAX_IMAGE_DIM || dyn_img.height() > MAX_IMAGE_DIM {
        dyn_img.thumbnail(MAX_IMAGE_DIM, MAX_IMAGE_DIM)
    } else {
        dyn_img
    };

    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
    let texture = ctx.load_texture(cache_key, color_img, TextureOptions::LINEAR);
    ImageLoadState::Loaded {
        texture,
        size: Vec2::new(w as f32, h as f32),
    }
}
