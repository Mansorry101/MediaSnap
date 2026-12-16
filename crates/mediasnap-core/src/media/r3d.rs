use crate::config::{create_no_window_command, run_command_output, R3dDecodeQuality, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::video::decode_video_thumbnail_cancellable;
use crate::media::win_shell::extract_shell_thumbnail_cancellable;
use crate::model::MediaMeta;
use anyhow::Result;
use image::{DynamicImage, RgbImage};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
}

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
    cancel: Option<&AtomicBool>,
) -> Option<(DynamicImage, u8)> {
    if is_cancelled(cancel) {
        return None;
    }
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
        if is_cancelled(cancel) {
            break;
        }
        let out_prefix = format!("f{}", idx);
        let mut cmd = create_no_window_command(redline);
        cmd.args([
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
        ]);
        let status = run_command_output(&mut cmd, Duration::from_secs(20), cancel, false);

        if let Some(o) = status {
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

/// Tier 1: Direct in-process decode via official RED R3D SDK v9.2 (IPP2 Rec.709 + RMD + multi-frame + Nikon N-RAW).
fn decode_via_r3d_sdk(
    path: &Path,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
    r3d_quality: R3dDecodeQuality,
) -> Option<(Option<DynamicImage>, u8, MediaMeta)> {
    let want_frames = match preview_mode {
        VideoPreviewMode::SingleFrame => 1,
        VideoPreviewMode::HoverScrub => scrub_frames.clamp(2, 6),
    };

    let clip = mediasnap_r3d::decode_r3d_clip(path, r3d_quality.to_sdk(), want_frames, &[]).ok()?;

    let is_nev = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("nev"))
        .unwrap_or(false);

    let codec = match clip.redcode {
        Some(ref rc) if !rc.is_empty() => Some(if is_nev {
            format!("Nikon N-RAW ({})", rc)
        } else {
            format!("REDCODE RAW ({})", rc)
        }),
        _ => Some(if is_nev {
            "Nikon N-RAW".to_string()
        } else {
            "REDCODE RAW".to_string()
        }),
    };

    let fps_str = if clip.fps > 0.1 {
        Some(if (clip.fps - clip.fps.round()).abs() < 0.01 {
            format!("{:.0}", clip.fps.round())
        } else {
            format!("{:.2}", clip.fps)
        })
    } else {
        None
    };

    let mut exif_parts = Vec::new();
    if clip.iso > 0 {
        exif_parts.push(format!("ISO {}", clip.iso));
    }
    if clip.kelvin > 0 {
        exif_parts.push(format!("{}K", clip.kelvin));
    }
    if let Some(ref lens) = clip.lens {
        exif_parts.push(lens.clone());
    }
    if clip.has_rmd {
        exif_parts.push("RMD".to_string());
    }

    let cam = match (clip.camera, clip.sensor) {
        (Some(c), Some(s)) if !c.eq_ignore_ascii_case(&s) && !c.contains(&s) => {
            Some(format!("{} ({})", c, s))
        }
        (Some(c), _) => Some(c),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };

    let meta = MediaMeta {
        w: if clip.orig_width > 0 { Some(clip.orig_width) } else { None },
        h: if clip.orig_height > 0 { Some(clip.orig_height) } else { None },
        dur: if clip.duration_sec > 0.0 { Some(clip.duration_sec) } else { None },
        fps: fps_str,
        codec,
        cam,
        exif: if exif_parts.is_empty() { None } else { Some(exif_parts.join(" · ")) },
        note: None,
    };

    let mut images = Vec::with_capacity(clip.frames.len());
    for fr in clip.frames {
        if let Some(rgb) = RgbImage::from_raw(fr.width, fr.height, fr.rgb) {
            images.push(DynamicImage::ImageRgb8(rgb));
        }
    }

    if images.is_empty() {
        return Some((None, 1, meta));
    }
    if images.len() == 1 {
        Some((Some(resize_for_thumb(&images[0], thumb_width)), 1, meta))
    } else if let Some((stitched, n)) = stitch_scrub_strip(&images, thumb_width) {
        Some((Some(stitched), n, meta))
    } else {
        Some((Some(resize_for_thumb(&images[0], thumb_width)), 1, meta))
    }
}

/// 5-tier R3D / Nikon N-RAW decoding pipeline:
/// 1) Official RED R3D SDK v9.2 in-process (IPP2 + RMD + 3-tier 1/16|1/8|1/4 + even multi-frame)
/// 2) Official REDline CLI fallback
/// 3) Companion proxy `.mov`/`.mp4` in the same `.RDC` folder
/// 4) OS Shell / Quick Look thumbnail
/// 5) Pure Rust binary header metadata fallback (never fails)
pub fn decode_r3d_thumbnail(
    path: &Path,
    redline: Option<&Path>,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
    r3d_quality: R3dDecodeQuality,
) -> Result<(Option<DynamicImage>, u8, MediaMeta)> {
    decode_r3d_thumbnail_cancellable(
        path,
        redline,
        ffmpeg,
        ffprobe,
        thumb_width,
        preview_mode,
        scrub_frames,
        r3d_quality,
        None,
    )
}

pub(crate) fn decode_r3d_thumbnail_cancellable(
    path: &Path,
    redline: Option<&Path>,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
    r3d_quality: R3dDecodeQuality,
    cancel: Option<&AtomicBool>,
) -> Result<(Option<DynamicImage>, u8, MediaMeta)> {
    // Tier 1: Native RED R3D SDK v9.2
    if let Some((img_opt, n, sdk_meta)) =
        decode_via_r3d_sdk(path, thumb_width, preview_mode, scrub_frames, r3d_quality)
    {
        if img_opt.is_some() {
            return Ok((img_opt, n, sdk_meta));
        }
    }

    let mut meta = parse_r3d_header(path);

    if is_cancelled(cancel) {
        return Ok((None, 1, meta));
    }

    // Tier 2: Official REDline CLI
    if let Some(rl) = redline {
        if let Some((img, n)) =
            decode_via_redline(path, rl, thumb_width, preview_mode, scrub_frames, cancel)
        {
            return Ok((Some(img), n, meta));
        }
    }

    if is_cancelled(cancel) {
        return Ok((None, 1, meta));
    }

    // Tier 3: Companion proxy .mov/.mp4 inside .RDC folder
    if let Some(proxy) = find_companion_proxy(path) {
        if let Ok((Some(img), n, proxy_meta)) = decode_video_thumbnail_cancellable(
            &proxy,
            ffmpeg,
            ffprobe,
            thumb_width,
            preview_mode,
            scrub_frames,
            cancel,
        ) {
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

    if is_cancelled(cancel) {
        return Ok((None, 1, meta));
    }

    // Tier 4: OS Shell / Quick Look Thumbnail
    if let Some(shell_img) = extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    // Tier 5: Pure Rust metadata-only card
    if meta.note.is_none() {
        meta.note = Some("Install R3D SDK runtime or REDCINE-X for direct R3D frame preview".to_string());
    }
    Ok((None, 1, meta))
}
