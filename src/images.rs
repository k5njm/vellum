use egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2};
use image::{ImageReader, Limits};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB compressed file safety cap
const MAX_IMAGE_DIM: u32 = 2048;
const MAX_DECODE_DIM: u32 = 16384;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB uncompressed raster cap
const MAX_CACHE_ENTRIES: usize = 64;
const STAT_THROTTLE: Duration = Duration::from_millis(1500);

pub enum ImageLoadState {
    Loaded { texture: TextureHandle, size: Vec2 },
    RemoteBlocked(String),
    Error(String),
}

struct CachedImage {
    modified: Option<SystemTime>,
    last_stat: Instant,
    last_used: Instant,
    state: ImageLoadState,
}

#[derive(Default)]
pub struct LocalImageCache {
    entries: HashMap<String, CachedImage>,
}

impl LocalImageCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get_or_load(
        &mut self,
        ctx: &Context,
        raw_path: &str,
        base_dir: Option<&Path>,
    ) -> &ImageLoadState {
        let trimmed = raw_path.trim();
        let now = Instant::now();

        if is_remote_or_disallowed_scheme(trimmed) {
            let key = format!("remote:{trimmed}");
            if !self.entries.contains_key(&key) {
                self.evict_if_full();
            }
            let entry = self.entries.entry(key).or_insert_with(|| CachedImage {
                modified: None,
                last_stat: now,
                last_used: now,
                state: ImageLoadState::RemoteBlocked(trimmed.to_string()),
            });
            entry.last_used = now;
            return &entry.state;
        }

        let resolved = resolve_local_path(trimmed, base_dir);
        let key = resolved.to_string_lossy().to_string();

        let needs_load = match self.entries.get_mut(&key) {
            Some(cached) => {
                cached.last_used = now;
                if cached.last_stat.elapsed() < STAT_THROTTLE {
                    false
                } else {
                    cached.last_stat = now;
                    let current_mod = fs::metadata(&resolved).ok().and_then(|m| m.modified().ok());
                    cached.modified != current_mod
                }
            }
            None => true,
        };

        if needs_load {
            self.evict_if_full();
            let current_mod = fs::metadata(&resolved).ok().and_then(|m| m.modified().ok());
            let state = load_local_image(ctx, &resolved, &key);
            self.entries.insert(
                key.clone(),
                CachedImage {
                    modified: current_mod,
                    last_stat: now,
                    last_used: now,
                    state,
                },
            );
        }

        &self.entries[&key].state
    }

    fn evict_if_full(&mut self) {
        while self.entries.len() >= MAX_CACHE_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                self.entries.remove(&k);
            } else {
                break;
            }
        }
    }
}

pub fn is_remote_or_disallowed_scheme(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ftp://")
        || lower.starts_with("data:")
        || lower.starts_with("javascript:")
        || lower.starts_with("//")
}

pub fn resolve_local_path(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let cleaned = if lower.starts_with("file://") {
        percent_decode(&trimmed[7..])
    } else {
        trimmed.to_string()
    };
    let p = Path::new(&cleaned);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(dir) = base_dir {
        dir.join(p)
    } else {
        p.to_path_buf()
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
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

    let mut reader = match ImageReader::open(path) {
        Ok(r) => r,
        Err(e) => return ImageLoadState::Error(format!("Cannot open image: {e}")),
    };
    reader = match reader.with_guessed_format() {
        Ok(r) => r,
        Err(e) => return ImageLoadState::Error(format!("Cannot detect image format: {e}")),
    };

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let dyn_img = match reader.decode() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_script_schemes_are_blocked() {
        assert!(is_remote_or_disallowed_scheme("https://example.com/a.png"));
        assert!(is_remote_or_disallowed_scheme("HTTP://example.com/a.png"));
        assert!(is_remote_or_disallowed_scheme("data:image/png;base64,AAA"));
        assert!(is_remote_or_disallowed_scheme("JavaScript:alert(1)"));
        assert!(is_remote_or_disallowed_scheme("//cdn.example.com/a.png"));
        assert!(!is_remote_or_disallowed_scheme("images/local.png"));
        assert!(!is_remote_or_disallowed_scheme("file:///tmp/my%20pic.png"));
    }

    #[test]
    fn resolve_local_path_decodes_file_uris() {
        assert_eq!(
            resolve_local_path("file:///tmp/my%20photo%20%231.png", None),
            PathBuf::from("/tmp/my photo #1.png")
        );
        assert_eq!(
            resolve_local_path("FILE:///tmp/a.png", None),
            PathBuf::from("/tmp/a.png")
        );
        assert_eq!(
            resolve_local_path("img/pic.png", Some(Path::new("/home/nick/doc"))),
            PathBuf::from("/home/nick/doc/img/pic.png")
        );
    }
}
