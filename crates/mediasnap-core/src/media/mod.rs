pub mod r3d;
pub mod raw_photo;
pub mod thumb;
pub mod video;
pub mod win_shell;

use crate::config::{
    resolve_ffmpeg, resolve_ffprobe, resolve_redline, ScanConfig, ScanPhase, ScanProgress,
    ThumbStorageMode, VideoPreviewMode,
};
use crate::media::r3d::decode_r3d_thumbnail;
use crate::media::raw_photo::decode_raw_photo;
use crate::media::thumb::{
    apply_exif_orientation, encode_webp, read_jpeg_exif_orientation, resize_for_thumb,
    stitch_scrub_strip, CachedThumbEntry, ThumbCache,
};
use crate::media::video::decode_video_thumbnail;
use crate::media::win_shell::extract_shell_thumbnail;
use crate::model::{DirEntry, FileEntry, MediaKind, MediaMeta};
use anyhow::Result;
use base64::Engine;
use image::{DynamicImage, GenericImageView};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct DecodedTaskResult {
    dir_idx: usize,
    file_idx: usize,
    thumb_ref: Option<String>,
    thumb_frames: u8,
    meta: Option<MediaMeta>,
    from_cache: bool,
}

pub struct MediaDecodeReport {
    pub thumbs_generated: usize,
    pub cache_hits: usize,
    pub thumbs_dir: Option<PathBuf>,
    pub auto_spilled: bool,
}

/// Safe maximum total raw WebP bytes to embed inside a single HTML file (~120 MB raw ≈ ~160 MB base64).
/// Beyond this threshold Chromium/Edge tabs risk hitting V8 memory limits (`STATUS_BREAKPOINT`),
/// so MediaSnap automatically spills thumbnails into a sibling `<name>_thumbs/` folder.
const MAX_SAFE_EMBEDDED_BYTES: usize = 120 * 1024 * 1024;

pub fn process_media_thumbnails<F>(
    dirs: &mut [DirEntry],
    config: &ScanConfig,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<MediaDecodeReport>
where
    F: FnMut(ScanProgress) + Send,
{
    if !config.enable_thumbnails {
        return Ok(MediaDecodeReport {
            thumbs_generated: 0,
            cache_hits: 0,
            thumbs_dir: None,
            auto_spilled: false,
        });
    }

    let start = Instant::now();
    let ffmpeg = resolve_ffmpeg(config.ffmpeg_path.as_deref());
    let ffprobe = resolve_ffprobe(config.ffprobe_path.as_deref(), ffmpeg.as_deref());
    let redline = resolve_redline(config.redline_path.as_deref());

    let cache = if config.enable_thumb_cache {
        ThumbCache::open_default()
    } else {
        None
    };

    // Compute sibling `<stem>_thumbs/` path upfront (created lazily if ExternalFolder OR auto-spilled)
    let stem = config
        .output_html
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("snapshot");
    let thumbs_rel_dir_name = format!("{}_thumbs", stem);
    let candidate_thumbs_dir = config
        .output_html
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&thumbs_rel_dir_name);

    let mut thumbs_dir = match config.thumb_storage {
        ThumbStorageMode::Embedded => None,
        ThumbStorageMode::ExternalFolder => {
            std::fs::create_dir_all(&candidate_thumbs_dir)?;
            Some(candidate_thumbs_dir.clone())
        }
    };

    // Collect indices of all visual media files to decode in parallel
    let mut tasks: Vec<(usize, usize)> = Vec::new();
    for (di, d) in dirs.iter().enumerate() {
        for (fi, f) in d.files.iter().enumerate() {
            if f.kind.is_visual_media() {
                tasks.push((di, fi));
            }
        }
    }

    let total_media = tasks.len();
    if total_media == 0 {
        return Ok(MediaDecodeReport {
            thumbs_generated: 0,
            cache_hits: 0,
            thumbs_dir,
            auto_spilled: false,
        });
    }

    let done_counter = AtomicUsize::new(0);
    let cache_hit_counter = AtomicUsize::new(0);
    let embedded_bytes_counter = AtomicUsize::new(0);
    let spilled_flag = AtomicBool::new(false);
    let spill_dir_lock = Mutex::new(false);
    let progress_cb = Mutex::new((on_progress, Instant::now()));
    let dirs_ref: &[DirEntry] = dirs;

    let scrub_count = match config.video_preview_mode {
        VideoPreviewMode::SingleFrame => 1,
        VideoPreviewMode::HoverScrub => config.scrub_frames.clamp(2, 6),
    };

    let worker_count = config.max_workers.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 12))
            .unwrap_or(4)
    });

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_count)
        .build()?;

    let results: Vec<DecodedTaskResult> = pool.install(|| {
        tasks
            .par_iter()
            .filter_map(|&(di, fi)| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let entry = &dirs_ref[di].files[fi];
                let cache_key = ThumbCache::make_key(
                    &entry.abs_path,
                    entry.size,
                    entry.mtime,
                    config.thumb_width,
                    config.thumb_quality,
                    scrub_count,
                );

                // 1. Check incremental cache
                let mut from_cache = false;
                let (webp_bytes_opt, thumb_frames, meta_opt) = if let Some(ref c) = cache {
                    if let Some((bytes, cached)) = c.get(&cache_key) {
                        from_cache = true;
                        cache_hit_counter.fetch_add(1, Ordering::Relaxed);
                        (Some(bytes), cached.thumb_frames, cached.meta)
                    } else {
                        decode_single_entry(
                            entry,
                            config,
                            ffmpeg.as_deref(),
                            ffprobe.as_deref(),
                            redline.as_deref(),
                        )
                    }
                } else {
                    decode_single_entry(
                        entry,
                        config,
                        ffmpeg.as_deref(),
                        ffprobe.as_deref(),
                        redline.as_deref(),
                    )
                };

                // 2. Save newly decoded WebP to cache
                if !from_cache {
                    if let (Some(ref c), Some(ref bytes)) = (&cache, &webp_bytes_opt) {
                        let _ = c.put(
                            &cache_key,
                            bytes,
                            &CachedThumbEntry {
                                thumb_frames,
                                meta: meta_opt.clone(),
                            },
                        );
                    }
                }

                // 3. Emit thumbnail reference (Embedded Data URI, or External folder if selected / auto-spilled)
                let mut preview_data_uri = None;
                let thumb_ref = webp_bytes_opt.and_then(|bytes| {
                    let use_external = match config.thumb_storage {
                        ThumbStorageMode::ExternalFolder => true,
                        ThumbStorageMode::Embedded => {
                            let prev_total =
                                embedded_bytes_counter.fetch_add(bytes.len(), Ordering::Relaxed);
                            if prev_total + bytes.len() > MAX_SAFE_EMBEDDED_BYTES {
                                if !spilled_flag.swap(true, Ordering::Relaxed) {
                                    if let Ok(mut created) = spill_dir_lock.lock() {
                                        if !*created {
                                            let _ = std::fs::create_dir_all(&candidate_thumbs_dir);
                                            *created = true;
                                        }
                                    }
                                }
                                true
                            } else {
                                spilled_flag.load(Ordering::Relaxed)
                            }
                        }
                    };

                    if use_external {
                        if !candidate_thumbs_dir.exists() {
                            if let Ok(mut created) = spill_dir_lock.lock() {
                                if !*created {
                                    let _ = std::fs::create_dir_all(&candidate_thumbs_dir);
                                    *created = true;
                                }
                            }
                        }
                        let file_name = format!("{}.webp", cache_key);
                        if std::fs::write(candidate_thumbs_dir.join(&file_name), &bytes).is_ok() {
                            return Some(format!("{}/{}", thumbs_rel_dir_name, file_name));
                        }
                        None
                    } else {
                        let uri = format!(
                            "data:image/webp;base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(&bytes)
                        );
                        preview_data_uri = Some(uri.clone());
                        Some(uri)
                    }
                });

                let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if let Ok(mut guard) = progress_cb.try_lock() {
                    if guard.1.elapsed().as_millis() >= 100 || done == total_media {
                        guard.1 = Instant::now();
                        (guard.0)(ScanProgress {
                            phase: ScanPhase::Decoding,
                            dirs_scanned: dirs_ref.len(),
                            files_scanned: dirs_ref[0].tree_files,
                            media_total: total_media,
                            media_done: done,
                            cache_hits: cache_hit_counter.load(Ordering::Relaxed),
                            current_item: entry.name.clone(),
                            latest_thumb: preview_data_uri,
                            elapsed_ms: start.elapsed().as_millis() as u64,
                        });
                    }
                }

                Some(DecodedTaskResult {
                    dir_idx: di,
                    file_idx: fi,
                    thumb_ref,
                    thumb_frames,
                    meta: meta_opt,
                    from_cache,
                })
            })
            .collect()
    });

    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Scan cancelled by user");
    }

    let auto_spilled = spilled_flag.load(Ordering::Relaxed);
    if auto_spilled {
        std::fs::create_dir_all(&candidate_thumbs_dir)?;
        thumbs_dir = Some(candidate_thumbs_dir.clone());
    }

    let mut thumbs_generated = 0usize;
    let mut cache_hits = 0usize;

    for r in results {
        let f = &mut dirs[r.dir_idx].files[r.file_idx];
        let mut final_thumb = r.thumb_ref;

        // If auto-spill triggered mid-scan, convert any earlier base64 Data URIs into external files too
        // so the generated HTML stays tiny (< 5 MB) and opens instantaneously!
        if auto_spilled {
            if let Some(ref uri) = final_thumb {
                if let Some(b64) = uri.strip_prefix("data:image/webp;base64,") {
                    if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        let hash = blake3::hash(&raw).to_hex()[..24].to_string();
                        let fname = format!("{}.webp", hash);
                        if std::fs::write(candidate_thumbs_dir.join(&fname), &raw).is_ok() {
                            final_thumb = Some(format!("{}/{}", thumbs_rel_dir_name, fname));
                        }
                    }
                }
            }
        }

        if final_thumb.is_some() {
            thumbs_generated += 1;
        }
        if r.from_cache {
            cache_hits += 1;
        }
        f.thumb = final_thumb;
        f.thumb_frames = r.thumb_frames;
        if let Some(m) = r.meta {
            // Merge with existing sequence codec info if any (keep sequence codec label when present)
            if let Some(existing) = f.meta.take() {
                f.meta = Some(MediaMeta {
                    w: m.w.or(existing.w),
                    h: m.h.or(existing.h),
                    dur: m.dur.or(existing.dur),
                    fps: m.fps.or(existing.fps),
                    codec: existing.codec.or(m.codec),
                    cam: m.cam.or(existing.cam),
                    exif: m.exif.or(existing.exif),
                    note: m.note.or(existing.note),
                });
            } else {
                f.meta = Some(m);
            }
        }
    }

    Ok(MediaDecodeReport {
        thumbs_generated,
        cache_hits,
        thumbs_dir,
        auto_spilled,
    })
}

fn decode_single_entry(
    entry: &FileEntry,
    config: &ScanConfig,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    redline: Option<&Path>,
) -> (Option<Vec<u8>>, u8, Option<MediaMeta>) {
    let tw = config.thumb_width;
    let q = config.thumb_quality;
    let ext_lower = entry.ext.to_ascii_lowercase();

    match entry.kind {
        MediaKind::Sequence => {
            // Decode 1..=N sample frames from the CinemaDNG / EXR / DPX sequence
            let samples = if entry.sample_paths.is_empty() {
                vec![entry.abs_path.clone()]
            } else {
                entry.sample_paths.clone()
            };

            let mut decoded_frames = Vec::new();
            let mut first_meta: Option<MediaMeta> = None;

            for sp in &samples {
                let (img_opt, meta_opt) = decode_still_or_raw(sp, &ext_lower, ffmpeg, tw);
                if first_meta.is_none() {
                    first_meta = meta_opt;
                }
                if let Some(img) = img_opt {
                    decoded_frames.push(img);
                }
            }

            let stitched = stitch_scrub_strip(&decoded_frames, tw);
            if let Some((img, n)) = stitched {
                let bytes = encode_webp(&img, q).ok();
                (bytes, n, first_meta)
            } else {
                (None, 1, first_meta)
            }
        }

        MediaKind::RawPhoto => {
            let (img_opt, meta_opt) = decode_still_or_raw(&entry.abs_path, &ext_lower, ffmpeg, tw);
            let bytes = img_opt
                .map(|i| resize_for_thumb(&i, tw))
                .and_then(|i| encode_webp(&i, q).ok());
            (bytes, 1, meta_opt)
        }

        MediaKind::Photo => {
            let (img_opt, meta_opt) = decode_standard_photo(&entry.abs_path, &ext_lower, ffmpeg, tw);
            let bytes = img_opt
                .map(|i| resize_for_thumb(&i, tw))
                .and_then(|i| encode_webp(&i, q).ok());
            (bytes, 1, meta_opt)
        }

        MediaKind::ProVideo => {
            if ext_lower == "r3d" {
                match decode_r3d_thumbnail(
                    &entry.abs_path,
                    redline,
                    ffmpeg,
                    ffprobe,
                    tw,
                    config.video_preview_mode,
                    config.scrub_frames,
                ) {
                    Ok((img_opt, n, meta)) => {
                        let bytes = img_opt.and_then(|i| encode_webp(&i, q).ok());
                        (bytes, n, Some(meta))
                    }
                    Err(_) => (None, 1, None),
                }
            } else {
                match decode_video_thumbnail(
                    &entry.abs_path,
                    ffmpeg,
                    ffprobe,
                    tw,
                    config.video_preview_mode,
                    config.scrub_frames,
                ) {
                    Ok((img_opt, n, meta)) => {
                        let bytes = img_opt.and_then(|i| encode_webp(&i, q).ok());
                        (bytes, n, Some(meta))
                    }
                    Err(_) => (None, 1, None),
                }
            }
        }

        MediaKind::Video => {
            match decode_video_thumbnail(
                &entry.abs_path,
                ffmpeg,
                ffprobe,
                tw,
                config.video_preview_mode,
                config.scrub_frames,
            ) {
                Ok((img_opt, n, meta)) => {
                    let bytes = img_opt.and_then(|i| encode_webp(&i, q).ok());
                    (bytes, n, Some(meta))
                }
                Err(_) => (None, 1, None),
            }
        }

        _ => (None, 1, None),
    }
}

fn decode_still_or_raw(
    path: &Path,
    ext_lower: &str,
    ffmpeg: Option<&Path>,
    thumb_width: u32,
) -> (Option<DynamicImage>, Option<MediaMeta>) {
    if matches!(ext_lower, "exr" | "dpx" | "cin" | "tif" | "tiff") {
        return decode_standard_photo(path, ext_lower, ffmpeg, thumb_width);
    }

    // Primary: LibRaw 0.22.3 (embedded JPEG preview first, automatic half-size demosaic fallback for bare CinemaDNG)
    if let Ok((img_opt, meta)) = decode_raw_photo(path, ext_lower) {
        if img_opt.is_some() {
            return (img_opt, Some(meta));
        }
        // Fallback to Windows Shell Thumbnail if LibRaw parsed metadata but produced no image
        let shell = extract_shell_thumbnail(path, thumb_width.max(320));
        return (shell, Some(meta));
    }

    // Final fallback: Windows Shell Thumbnail
    let shell = extract_shell_thumbnail(path, thumb_width.max(320));
    (shell, None)
}

fn decode_standard_photo(
    path: &Path,
    ext_lower: &str,
    ffmpeg: Option<&Path>,
    thumb_width: u32,
) -> (Option<DynamicImage>, Option<MediaMeta>) {
    // Fast native Rust decode for JPG/PNG/WebP/TIFF/BMP/GIF
    if matches!(
        ext_lower,
        "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" | "bmp" | "gif"
    ) {
        if let Ok(bytes) = std::fs::read(path) {
            let ori = if matches!(ext_lower, "jpg" | "jpeg") {
                read_jpeg_exif_orientation(&bytes)
            } else {
                None
            };
            if let Ok(mut img) = image::load_from_memory(&bytes) {
                if let Some(o) = ori {
                    img = apply_exif_orientation(img, o);
                }
                let (w, h) = img.dimensions();
                let meta = MediaMeta {
                    w: Some(w),
                    h: Some(h),
                    codec: Some(ext_lower.to_ascii_uppercase()),
                    ..Default::default()
                };
                return (Some(img), Some(meta));
            }
        }
    }

    // EXR / DPX / HEIC / AVIF / JXL / PSD: try FFmpeg single-frame image decode, then Windows Shell
    if let Some(ff) = ffmpeg {
        if let Ok((Some(img), _, mut meta)) = decode_video_thumbnail(
            path,
            Some(ff),
            None,
            thumb_width,
            VideoPreviewMode::SingleFrame,
            1,
        ) {
            if meta.w.is_none() || meta.h.is_none() {
                let (w, h) = img.dimensions();
                meta.w = Some(w);
                meta.h = Some(h);
            }
            return (Some(img), Some(meta));
        }
    }

    if let Some(shell_img) = extract_shell_thumbnail(path, thumb_width.max(320)) {
        let (w, h) = shell_img.dimensions();
        let meta = MediaMeta {
            w: Some(w),
            h: Some(h),
            codec: Some(ext_lower.to_ascii_uppercase()),
            ..Default::default()
        };
        return (Some(shell_img), Some(meta));
    }

    (None, None)
}
