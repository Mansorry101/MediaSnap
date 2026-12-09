use crate::model::MediaMeta;
use anyhow::{Context, Result};
use image::{imageops::FilterType, DynamicImage, GenericImageView, RgbImage};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Apply LibRaw / EXIF orientation code to bring image upright.
/// LibRaw flip codes: 0=none, 3=180, 5=90 CCW, 6=90 CW.
/// EXIF orientation codes: 1=none, 3=180, 6=90 CW, 8=90 CCW.
pub fn apply_libraw_flip(img: DynamicImage, flip: i32) -> DynamicImage {
    match flip {
        3 => img.rotate180(),
        5 => img.rotate270(),
        6 => img.rotate90(),
        _ => img,
    }
}

/// Apply standard EXIF orientation (1..=8)
pub fn apply_exif_orientation(img: DynamicImage, orientation: u16) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// Parse EXIF Orientation tag (0x0112) from a raw JPEG byte buffer if present.
pub fn read_jpeg_exif_orientation(jpeg: &[u8]) -> Option<u16> {
    if jpeg.len() < 12 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 4 <= jpeg.len() {
        if jpeg[pos] != 0xFF {
            break;
        }
        let marker = jpeg[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > jpeg.len() {
            break;
        }
        if marker == 0xE1 && seg_len > 14 && &jpeg[pos + 4..pos + 10] == b"Exif\0\0" {
            let tiff = &jpeg[pos + 10..pos + 2 + seg_len];
            if let Some(ori) = parse_tiff_orientation(tiff) {
                return Some(ori);
            }
        }
        pos += 2 + seg_len;
    }
    None
}

fn parse_tiff_orientation(tiff: &[u8]) -> Option<u16> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let ifd_off = read_u32(4)? as usize;
    let count = read_u16(ifd_off)? as usize;
    for i in 0..count {
        let entry = ifd_off + 2 + i * 12;
        if entry + 12 > tiff.len() {
            break;
        }
        if read_u16(entry)? == 0x0112 {
            return read_u16(entry + 8);
        }
    }
    None
}

/// Resize image cleanly to fit within `max_width` (and max height 2x max_width), preserving aspect ratio.
pub fn resize_for_thumb(img: &DynamicImage, max_width: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }
    let max_h = max_width * 2;
    if w <= max_width && h <= max_h {
        return img.clone();
    }
    img.resize(max_width, max_h, FilterType::Triangle)
}

/// Stitch multiple frames horizontally into a uniform hover-scrub sprite sheet.
/// Each frame is resized/cropped to identical `(tile_w, tile_h)` matching the first frame's aspect ratio.
pub fn stitch_scrub_strip(frames: &[DynamicImage], tile_width: u32) -> Option<(DynamicImage, u8)> {
    if frames.is_empty() {
        return None;
    }
    if frames.len() == 1 {
        return Some((resize_for_thumb(&frames[0], tile_width), 1));
    }

    let (fw, fh) = frames[0].dimensions();
    if fw == 0 || fh == 0 {
        return None;
    }
    let tw = tile_width.max(64);
    let th = ((fh as f64 * tw as f64 / fw as f64).round() as u32).clamp(48, tw * 2);

    let count = frames.len().min(8);
    let mut canvas = RgbImage::new(tw * count as u32, th);

    for (idx, frame) in frames.iter().take(count).enumerate() {
        let resized = frame.resize_to_fill(tw, th, FilterType::Triangle).to_rgb8();
        let x_off = idx as u32 * tw;
        for y in 0..th {
            for x in 0..tw {
                canvas.put_pixel(x_off + x, y, *resized.get_pixel(x, y));
            }
        }
    }

    Some((DynamicImage::ImageRgb8(canvas), count as u8))
}

/// Encode `DynamicImage` into compact WebP bytes.
pub fn encode_webp(img: &DynamicImage, quality: f32) -> Result<Vec<u8>> {
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        anyhow::bail!("Cannot encode empty image");
    }
    let encoder = webp::Encoder::from_rgb(rgb.as_raw(), w, h);
    let mem = encoder.encode(quality.clamp(25.0, 98.0));
    Ok(mem.to_vec())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedThumbEntry {
    pub thumb_frames: u8,
    pub meta: Option<MediaMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vhash: Option<Vec<String>>,
}

pub struct ThumbCache {
    dir: PathBuf,
}

impl ThumbCache {
    pub fn default_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("MediaSnap").join("thumb_cache_v1")
    }

    pub fn open_default() -> Option<Self> {
        let dir = Self::default_dir();
        if fs::create_dir_all(&dir).is_ok() {
            Some(Self { dir })
        } else {
            None
        }
    }

    pub fn stats_default() -> crate::config::CacheStats {
        let dir = Self::default_dir();
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;
        if dir.is_dir() {
            for entry in jwalk::WalkDir::new(&dir).into_iter().flatten() {
                if entry.file_type().is_file() {
                    file_count += 1;
                    if let Ok(m) = entry.metadata() {
                        total_bytes += m.len();
                    }
                }
            }
        }
        crate::config::CacheStats {
            path: dir.to_string_lossy().to_string(),
            file_count,
            total_bytes,
        }
    }

    pub fn clear_default() -> Result<crate::config::CacheStats> {
        let before = Self::stats_default();
        let dir = Self::default_dir();
        if dir.exists() {
            fs::remove_dir_all(&dir).context("remove thumb cache directory")?;
        }
        fs::create_dir_all(&dir).context("recreate thumb cache directory")?;
        Ok(before)
    }

    pub fn make_key(
        abs_path: &Path,
        size: u64,
        mtime: i64,
        thumb_width: u32,
        quality: f32,
        scrub_frames: u8,
    ) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"v3_even_seek");
        hasher.update(abs_path.to_string_lossy().as_bytes());
        hasher.update(&size.to_le_bytes());
        hasher.update(&mtime.to_le_bytes());
        hasher.update(&thumb_width.to_le_bytes());
        hasher.update(&(quality.round() as u32).to_le_bytes());
        hasher.update(&[scrub_frames]);
        let hash = hasher.finalize();
        hash.to_hex()[..24].to_string()
    }

    pub fn get(&self, key: &str) -> Option<(Vec<u8>, CachedThumbEntry)> {
        let sub = &key[..2];
        let webp_path = self.dir.join(sub).join(format!("{}.webp", key));
        let meta_path = self.dir.join(sub).join(format!("{}.json", key));
        let bytes = fs::read(&webp_path).ok()?;
        let meta_str = fs::read_to_string(&meta_path).ok()?;
        let entry: CachedThumbEntry = serde_json::from_str(&meta_str).ok()?;
        Some((bytes, entry))
    }

    pub fn put(&self, key: &str, webp_bytes: &[u8], entry: &CachedThumbEntry) -> Result<()> {
        let sub_dir = self.dir.join(&key[..2]);
        fs::create_dir_all(&sub_dir).context("create cache shard dir")?;
        fs::write(sub_dir.join(format!("{}.webp", key)), webp_bytes)?;
        let meta_json = serde_json::to_string(entry)?;
        fs::write(sub_dir.join(format!("{}.json", key)), meta_json)?;
        Ok(())
    }
}
