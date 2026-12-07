use crate::config::{create_no_window_command, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::video::decode_video_thumbnail;
use crate::media::win_shell::extract_shell_thumbnail;
use crate::model::MediaMeta;
use anyhow::Result;
use image::DynamicImage;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Parse basic REDCODE R3D header metadata directly in pure Rust (zero external dependency).
/// R3D files start with an atom header containing `RED1` or `RED2`, followed by resolution & fps fields.
pub fn parse_r3d_header(path: &Path) -> MediaMeta {
    let mut meta = MediaMeta {
        codec: Some("REDCODE RAW".to_string()),
        ..Default::default()
    };

    let Ok(mut f) = File::open(path) else {
        return meta;
    };
    let mut buf = [0u8; 256];
    let Ok(n) = f.read(&mut buf) else {
        return meta;
    };
    if n < 80 {
        return meta;
    }

    // Standard R3D header starts at byte 4 with magic "RED1" or "RED2"
    if &buf[4..8] == b"RED1" || &buf[4..8] == b"RED2" {
        // Big-endian width & height at offsets 42..46 and 46..50 in RED1/RED2 header
        let w = u32::from_be_bytes([buf[42], buf[43], buf[44], buf[45]]);
        let h = u32::from_be_bytes([buf[46], buf[47], buf[48], buf[49]]);
        if (640..=16384).contains(&w) && (360..=16384).contains(&h) {
            meta.w = Some(w);
            meta.h = Some(h);
        }

        // Frame rate numerator/denominator at offsets 50..52 and 52..54
        let fps_num = u16::from_be_bytes([buf[50], buf[51]]) as f64;
        let fps_den = u16::from_be_bytes([buf[52], buf[53]]) as f64;
        if fps_num > 0.0 && fps_den > 0.0 {
            let fps = fps_num / fps_den;
            if (1.0..=300.0).contains(&fps) {
                meta.fps = Some(if (fps - fps.round()).abs() < 0.01 {
                    format!("{:.0}", fps.round())
                } else {
                    format!("{:.2}", fps)
                });
            }
        }

        // Original clip filename often stored as null-terminated ASCII starting at offset 67
        if n >= 120 {
            let raw_name = &buf[67..n.min(130)];
            if let Some(end) = raw_name.iter().position(|&b| b == 0) {
                if end >= 4 {
                    if let Ok(s) = std::str::from_utf8(&raw_name[..end]) {
                        if s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
                            meta.note = Some(format!("Clip: {}", s.trim()));
                        }
                    }
                }
            }
        }
    }

    meta
}

/// Look for a companion proxy MOV/MP4 in the same `.RDC` folder (RED cameras often write proxy sidecars).
fn find_companion_proxy(r3d_path: &Path) -> Option<PathBuf> {
    let parent = r3d_path.parent()?;
    let stem = r3d_path.file_stem()?.to_string_lossy().to_lowercase();
    // Strip trailing `_001` segment suffix if present
    let base_clip = stem.strip_suffix("_001").unwrap_or(&stem);

    let entries = std::fs::read_dir(parent).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "mov" | "mp4" | "mxf") {
            let cand_stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if cand_stem.starts_with(base_clip) || base_clip.starts_with(&cand_stem) {
                return Some(p);
            }
        }
    }
    None
}

fn decode_via_redline(
    r3d_path: &Path,
    redline: &Path,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
) -> Option<(DynamicImage, u8)> {
    let unique = blake3::hash(r3d_path.to_string_lossy().as_bytes()).to_hex();
    let tmp_dir = std::env::temp_dir().join(format!("mediasnap_r3d_{}", &unique[..16]));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let frames_to_grab: Vec<u32> = match preview_mode {
        VideoPreviewMode::SingleFrame => vec![0],
        VideoPreviewMode::HoverScrub => {
            // Grab frames 0, 24, 72, 120 (REDline clamps/skips past EOF cleanly)
            let count = scrub_frames.clamp(2, 4) as usize;
            let defaults = [0u32, 24, 72, 120];
            defaults[..count].to_vec()
        }
    };

    let mut images = Vec::new();
    for (idx, frame_idx) in frames_to_grab.iter().enumerate() {
        let out_prefix = format!("f{}", idx);
        let status = create_no_window_command(redline)
            .args([
                "--i",
                &r3d_path.to_string_lossy(),
                "--format",
                "3", // JPEG
                "--useRMD",
                "1",
                "--outDir",
                &tmp_dir.to_string_lossy(),
                "--o",
                &out_prefix,
                "--start",
                &frame_idx.to_string(),
                "--end",
                &frame_idx.to_string(),
                "--resizeX",
                &thumb_width.to_string(),
                "--resizeY",
                &thumb_width.to_string(),
                "--fit",
                "3", // Fit inside box keeping aspect ratio
                "-q",
                "2", // Half/quarter fast decode for thumbnails
            ])
            .output();

        if let Ok(o) = status {
            if o.status.success() {
                if let Ok(read_dir) = std::fs::read_dir(&tmp_dir) {
                    for f in read_dir.flatten() {
                        let name = f.file_name().to_string_lossy().to_string();
                        if name.starts_with(&out_prefix) && name.to_lowercase().ends_with(".jpg") {
                            if let Ok(img) = image::open(f.path()) {
                                images.push(img);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);

    if images.is_empty() {
        return None;
    }
    if images.len() == 1 {
        Some((resize_for_thumb(&images[0], thumb_width), 1))
    } else {
        stitch_scrub_strip(&images, thumb_width)
    }
}

/// 4-tier R3D decoding pipeline:
/// 1) Official REDline CLI (real IPP2 + RMD color)
/// 2) Companion proxy `.mov`/`.mp4` in the same `.RDC` folder
/// 3) Windows Shell Thumbnail (`IShellItemImageFactory`)
/// 4) Pure Rust binary header metadata fallback (never fails)
pub fn decode_r3d_thumbnail(
    path: &Path,
    redline: Option<&Path>,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
) -> Result<(Option<DynamicImage>, u8, MediaMeta)> {
    let mut meta = parse_r3d_header(path);

    // Tier 1: Official REDline CLI
    if let Some(rl) = redline {
        if let Some((img, n)) =
            decode_via_redline(path, rl, thumb_width, preview_mode, scrub_frames)
        {
            return Ok((Some(img), n, meta));
        }
    }

    // Tier 2: Companion proxy .mov/.mp4 inside .RDC folder
    if let Some(proxy) = find_companion_proxy(path) {
        if let Ok((Some(img), n, proxy_meta)) =
            decode_video_thumbnail(&proxy, ffmpeg, ffprobe, thumb_width, preview_mode, scrub_frames)
        {
            if meta.dur.is_none() {
                meta.dur = proxy_meta.dur;
            }
            if meta.fps.is_none() {
                meta.fps = proxy_meta.fps;
            }
            meta.note = Some(format!(
                "Preview via proxy: {}",
                proxy.file_name().unwrap_or_default().to_string_lossy()
            ));
            return Ok((Some(img), n, meta));
        }
    }

    // Tier 3: Windows Shell Thumbnail
    if let Some(shell_img) = extract_shell_thumbnail(path, thumb_width.max(320)) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    // Tier 4: Pure Rust metadata-only card
    if meta.note.is_none() {
        meta.note = Some("Install REDCINE-X (REDline) for direct R3D frame preview".to_string());
    }
    Ok((None, 1, meta))
}
