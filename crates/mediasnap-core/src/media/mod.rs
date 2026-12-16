pub mod r3d;
pub mod raw_photo;
pub mod thumb;
pub mod video;
pub mod win_shell;

use crate::config::{
    detect_drive_is_hdd, resolve_ffmpeg, resolve_ffprobe, resolve_redline, DiskScheduleMode,
    ScanConfig, ScanPhase, ScanProgress, SimilarityMode, ThumbStorageMode, VideoPreviewMode,
};
use crate::media::r3d::decode_r3d_thumbnail_cancellable;
use crate::media::raw_photo::decode_raw_photo;
use crate::media::thumb::{
    apply_exif_orientation, encode_webp, read_jpeg_exif_orientation, resize_for_thumb,
    stitch_scrub_strip, CachedThumbEntry, ThumbCache,
};
use crate::media::video::decode_video_thumbnail_cancellable;
use crate::media::win_shell::extract_shell_thumbnail_cancellable;
use crate::model::{DirEntry, FileEntry, MediaKind, MediaMeta};
use crate::similarity::{compute_visual_hashes, compute_visual_hashes_from_webp};
use anyhow::Result;
use base64::Engine;
use image::{DynamicImage, GenericImageView};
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
    vhash: Vec<String>,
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

    // Collect indices of all visual media files to decode in directory-sequential order
    // (skipping interior frames of huge >= seq_sample_threshold image sequences)
    let mut tasks: Vec<(usize, usize)> = Vec::new();
    for (di, d) in dirs.iter().enumerate() {
        for (fi, f) in d.files.iter().enumerate() {
            if f.kind.is_visual_media() && !f.skip_thumb {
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
    let want_vhash = config.similarity_mode != SimilarityMode::Off;

    let is_hdd = match config.disk_schedule {
        DiskScheduleMode::Hdd => true,
        DiskScheduleMode::Ssd => false,
        DiskScheduleMode::Auto => detect_drive_is_hdd(&config.root_path).unwrap_or(false),
    };

    let worker_count = config.max_workers.unwrap_or_else(|| {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8);
        if is_hdd {
            // Video/RAW decoding is heavily CPU-bound (100-2000ms CPU vs 5-20ms HDD read).
            // Use moderate concurrency (4..8 workers) with a strict directory-sequential cursor
            // so modern multi-core CPUs stay productive without 24-thread platter thrashing!
            (cpus / 3).clamp(4, 8)
        } else {
            (cpus * 2 / 3).clamp(6, 16)
        }
    }).min(total_media.max(1));

    // Sequential atomic cursor across scoped workers (unlike Rayon par_iter which bisects tasks[0..N/2]
    // and [N/2..N], sequential cursor keeps all active workers inside the same directory / adjacent sectors!)
    let next_task = AtomicUsize::new(0);
    let results_lock: Mutex<Vec<DecodedTaskResult>> = Mutex::new(Vec::with_capacity(total_media));

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                let mut local_results = Vec::new();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let task_idx = next_task.fetch_add(1, Ordering::Relaxed);
                    if task_idx >= total_media {
                        break;
                    }
                    let (di, fi) = tasks[task_idx];
                    let entry = &dirs_ref[di].files[fi];
                    let mut cache_key = ThumbCache::make_key(
                        &entry.abs_path,
                        entry.size,
                        entry.mtime,
                        config.thumb_width,
                        config.thumb_quality,
                        scrub_count,
                    );
                    if matches!(entry.ext.to_ascii_lowercase().as_str(), "r3d" | "nev") {
                        cache_key.push_str(&format!("_r{}", config.r3d_quality.to_sdk() as u8));
                    }

                    // 1. Check incremental cache
                    let mut from_cache = false;
                    let (webp_bytes_opt, thumb_frames, meta_opt, vhash_opt) = if let Some(ref c) = cache {
                        if let Some((bytes, mut cached)) = c.get(&cache_key) {
                            from_cache = true;
                            cache_hit_counter.fetch_add(1, Ordering::Relaxed);
                            let vh = if want_vhash {
                                if let Some(existing_vh) = cached.vhash.take() {
                                    Some(existing_vh)
                                } else {
                                    let computed =
                                        compute_visual_hashes_from_webp(&bytes, cached.thumb_frames);
                                    cached.vhash = Some(computed.clone());
                                    let _ = c.put(&cache_key, &bytes, &cached);
                                    Some(computed)
                                }
                            } else {
                                None
                            };
                            (Some(bytes), cached.thumb_frames, cached.meta, vh)
                        } else {
                            decode_single_entry(
                                entry,
                                config,
                                ffmpeg.as_deref(),
                                ffprobe.as_deref(),
                                redline.as_deref(),
                                want_vhash,
                                Some(cancel.as_ref()),
                            )
                        }
                    } else {
                        decode_single_entry(
                            entry,
                            config,
                            ffmpeg.as_deref(),
                            ffprobe.as_deref(),
                            redline.as_deref(),
                            want_vhash,
                            Some(cancel.as_ref()),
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
                                    vhash: vhash_opt.clone(),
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

                    local_results.push(DecodedTaskResult {
                        dir_idx: di,
                        file_idx: fi,
                        thumb_ref,
                        thumb_frames,
                        meta: meta_opt,
                        vhash: if want_vhash {
                            vhash_opt.unwrap_or_default()
                        } else {
                            Vec::new()
                        },
                        from_cache,
                    });
                }

                if let Ok(mut all) = results_lock.lock() {
                    all.extend(local_results);
                }
            });
        }
    });

    let results = results_lock.into_inner().unwrap_or_default();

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
        if want_vhash && !r.vhash.is_empty() {
            f.vhash = r.vhash;
        }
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
    want_vhash: bool,
    cancel: Option<&AtomicBool>,
) -> (Option<Vec<u8>>, u8, Option<MediaMeta>, Option<Vec<String>>) {
    let tw = config.thumb_width;
    let q = config.thumb_quality;
    let ext_lower = entry.ext.to_ascii_lowercase();

    let finalize = |img_opt: Option<DynamicImage>, n: u8, meta: Option<MediaMeta>| {
        if let Some(img) = img_opt {
            let vh = if want_vhash {
                Some(compute_visual_hashes(&img, n))
            } else {
                None
            };
            let bytes = encode_webp(&img, q).ok();
            (bytes, n, meta, vh)
        } else {
            (None, 1, meta, None)
        }
    };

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
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    break;
                }
                let (img_opt, meta_opt) = decode_still_or_raw(sp, &ext_lower, ffmpeg, tw, cancel);
                if first_meta.is_none() {
                    first_meta = meta_opt;
                }
                if let Some(img) = img_opt {
                    decoded_frames.push(img);
                }
            }

            let stitched = stitch_scrub_strip(&decoded_frames, tw);
            if let Some((img, n)) = stitched {
                finalize(Some(img), n, first_meta)
            } else {
                (None, 1, first_meta, None)
            }
        }

        MediaKind::RawPhoto => {
            let (img_opt, meta_opt) =
                decode_still_or_raw(&entry.abs_path, &ext_lower, ffmpeg, tw, cancel);
            finalize(img_opt.map(|i| resize_for_thumb(&i, tw)), 1, meta_opt)
        }

        MediaKind::Photo => {
            let (img_opt, meta_opt) =
                decode_standard_photo(&entry.abs_path, &ext_lower, ffmpeg, tw, cancel);
            finalize(img_opt.map(|i| resize_for_thumb(&i, tw)), 1, meta_opt)
        }

        MediaKind::ProVideo => {
            if matches!(ext_lower.as_str(), "r3d" | "nev") {
                match decode_r3d_thumbnail_cancellable(
                    &entry.abs_path,
                    redline,
                    ffmpeg,
                    ffprobe,
                    tw,
                    config.video_preview_mode,
                    config.scrub_frames,
                    config.r3d_quality,
                    cancel,
                ) {
                    Ok((img_opt, n, meta)) => finalize(img_opt, n, Some(meta)),
                    Err(_) => (None, 1, None, None),
                }
            } else {
                match decode_video_thumbnail_cancellable(
                    &entry.abs_path,
                    ffmpeg,
                    ffprobe,
                    tw,
                    config.video_preview_mode,
                    config.scrub_frames,
                    cancel,
                ) {
                    Ok((img_opt, n, meta)) => finalize(img_opt, n, Some(meta)),
                    Err(_) => (None, 1, None, None),
                }
            }
        }

        MediaKind::Video => {
            match decode_video_thumbnail_cancellable(
                &entry.abs_path,
                ffmpeg,
                ffprobe,
                tw,
                config.video_preview_mode,
                config.scrub_frames,
                cancel,
            ) {
                Ok((img_opt, n, meta)) => finalize(img_opt, n, Some(meta)),
                Err(_) => (None, 1, None, None),
            }
        }

        _ => (None, 1, None, None),
    }
}

fn decode_still_or_raw(
    path: &Path,
    ext_lower: &str,
    ffmpeg: Option<&Path>,
    thumb_width: u32,
    cancel: Option<&AtomicBool>,
) -> (Option<DynamicImage>, Option<MediaMeta>) {
    if matches!(ext_lower, "exr" | "dpx" | "cin" | "tif" | "tiff") {
        return decode_standard_photo(path, ext_lower, ffmpeg, thumb_width, cancel);
    }

    // Primary: LibRaw 0.22.3 (embedded JPEG preview first, automatic half-size demosaic fallback for bare CinemaDNG)
    if let Ok((img_opt, meta)) = decode_raw_photo(path, ext_lower) {
        if img_opt.is_some() {
            return (img_opt, Some(meta));
        }
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return (None, Some(meta));
        }
        // Fallback to Windows Shell / macOS QuickLook Thumbnail if LibRaw parsed metadata but produced no image
        let shell = extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel);
        return (shell, Some(meta));
    }

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return (None, None);
    }

    // Final fallback: Windows Shell / macOS QuickLook Thumbnail
    let shell = extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel);
    (shell, None)
}

/// Fast preview & strided-row extractor for huge TIFFs (> 30 MB):
/// 1) Direct IFD JPEG preview (`JPEGInterchangeFormat`) or Photoshop `8BIM` JPEG (< 1 ms, ~5 KB read)
/// 2) For uncompressed chunky RGB TIFFs (`Compression == 1`, 8-bit or 16-bit, e.g. 254 MB timelapse TIFFs
///    with no embedded preview): stride-reads ONLY `out_h` evenly spaced scanlines via `File::seek`
///    (~20x faster than reading 254 MB through WIC/full decode, with razor-sharp native resolution!).
fn extract_tiff_fast_preview(path: &Path, thumb_width: u32) -> Option<(DynamicImage, u32, u32)> {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = std::fs::File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut hdr = [0u8; 16];
    f.read_exact(&mut hdr[..8]).ok()?;
    let le = match &hdr[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |b: &[u8], off: usize| -> u16 {
        if le {
            u16::from_le_bytes([b[off], b[off + 1]])
        } else {
            u16::from_be_bytes([b[off], b[off + 1]])
        }
    };
    let u32_at = |b: &[u8], off: usize| -> u32 {
        if le {
            u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
        } else {
            u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
        }
    };
    let magic = u16_at(&hdr, 2);
    if magic != 42 {
        return None;
    }

    let mut ifd_off = u32_at(&hdr, 4) as u64;
    let mut orig_w = 0u32;
    let mut orig_h = 0u32;
    let mut compression = 0u32;
    let mut samples_per_pixel = 3u32;
    let mut planar_config = 1u32;
    let mut photometric = 2u32; // 2 = RGB
    let mut rows_per_strip = 0u32;
    let mut bps_tag: Option<(u16, usize, u32)> = None;
    let mut strip_offs_tag: Option<(u16, usize, u32)> = None;
    let mut bim_loc: Option<(u64, usize)> = None;
    let mut jpeg_loc: Option<(u64, usize)> = None;

    for ifd_idx in 0..4 {
        if ifd_off == 0 || ifd_off + 2 > file_len {
            break;
        }
        f.seek(SeekFrom::Start(ifd_off)).ok()?;
        let mut cnt_buf = [0u8; 2];
        f.read_exact(&mut cnt_buf).ok()?;
        let cnt = u16_at(&cnt_buf, 0) as usize;
        if cnt == 0 || cnt > 512 {
            break;
        }
        let mut entries = vec![0u8; cnt * 12 + 4];
        f.read_exact(&mut entries).ok()?;

        let mut cur_joff = 0u64;
        let mut cur_jlen = 0usize;

        for i in 0..cnt {
            let e = &entries[i * 12..(i + 1) * 12];
            let tag = u16_at(e, 0);
            let typ = u16_at(e, 2);
            let num = u32_at(e, 4) as usize;
            let val_u32 = u32_at(e, 8);
            let val_scalar = if typ == 3 && num == 1 {
                u16_at(e, 8) as u32
            } else {
                val_u32
            };

            if ifd_idx == 0 {
                match tag {
                    256 => orig_w = val_scalar,
                    257 => orig_h = val_scalar,
                    258 => bps_tag = Some((typ, num, val_u32)),
                    259 => compression = val_scalar,
                    262 => photometric = val_scalar,
                    273 => strip_offs_tag = Some((typ, num, val_u32)),
                    277 => samples_per_pixel = val_scalar,
                    278 => rows_per_strip = val_scalar,
                    284 => planar_config = val_scalar,
                    34377 if num > 64 && num <= 8 * 1024 * 1024 => {
                        bim_loc = Some((val_u32 as u64, num));
                    }
                    _ => {}
                }
            }
            if tag == 513 {
                cur_joff = val_u32 as u64;
            } else if tag == 514 {
                cur_jlen = val_u32 as usize;
            }
        }

        if cur_joff > 0 && cur_jlen > 256 && cur_jlen <= 8 * 1024 * 1024 {
            jpeg_loc = Some((cur_joff, cur_jlen));
        }

        ifd_off = u32_at(&entries, cnt * 12) as u64;
    }

    // 1. Prefer direct IFD JPEG preview if present
    if let Some((off, len)) = jpeg_loc {
        if off + len as u64 <= file_len && f.seek(SeekFrom::Start(off)).is_ok() {
            let mut buf = vec![0u8; len];
            if f.read_exact(&mut buf).is_ok() {
                if let Ok(img) = image::load_from_memory(&buf) {
                    let (dw, dh) = img.dimensions();
                    return Some((img, orig_w.max(dw), orig_h.max(dh)));
                }
            }
        }
    }

    // 2. Photoshop 8BIM Image Resource Block JPEG thumbnail (tag 34377)
    if let Some((off, len)) = bim_loc {
        if off + len as u64 <= file_len && f.seek(SeekFrom::Start(off)).is_ok() {
            let mut buf = vec![0u8; len];
            if f.read_exact(&mut buf).is_ok() {
                if let Some(start) = buf.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]) {
                    if let Some(end_rel) = buf[start + 3..]
                        .windows(2)
                        .rposition(|w| w == [0xFF, 0xD9])
                    {
                        let jpeg = &buf[start..start + 3 + end_rel + 2];
                        if let Ok(img) = image::load_from_memory(jpeg) {
                            let (dw, dh) = img.dimensions();
                            return Some((img, orig_w.max(dw), orig_h.max(dh)));
                        }
                    }
                }
            }
        }
    }

    // 3. Strided scanline reader for uncompressed chunky RGB/RGBA TIFFs (Compression=1, PlanarConfig=1)
    if compression == 1
        && planar_config == 1
        && photometric == 2
        && (samples_per_pixel == 3 || samples_per_pixel == 4)
        && orig_w >= 64
        && orig_h >= 64
    {
        let bps: u16 = match bps_tag {
            Some((3, 1, v)) => (v & 0xFFFF) as u16,
            Some((3, n, off)) if n >= 3 && (off as u64) + 2 <= file_len => {
                if f.seek(SeekFrom::Start(off as u64)).is_ok() {
                    let mut b2 = [0u8; 2];
                    if f.read_exact(&mut b2).is_ok() {
                        u16_at(&b2, 0)
                    } else {
                        0
                    }
                } else {
                    0
                }
            }
            _ => 0,
        };

        if bps == 8 || bps == 16 {
            let (st_typ, st_num, st_val) = strip_offs_tag?;
            let rps = if rows_per_strip == 0 {
                orig_h
            } else {
                rows_per_strip
            };
            let mut strip_offsets: Vec<u64> = Vec::with_capacity(st_num.min(65536));
            if st_num == 1 {
                strip_offsets.push(st_val as u64);
            } else if st_num <= 65536 {
                let elem_sz = if st_typ == 3 { 2 } else { 4 };
                let total_b = st_num * elem_sz;
                if (st_val as u64) + (total_b as u64) <= file_len
                    && f.seek(SeekFrom::Start(st_val as u64)).is_ok()
                {
                    let mut raw = vec![0u8; total_b];
                    if f.read_exact(&mut raw).is_ok() {
                        for i in 0..st_num {
                            let v = if st_typ == 3 {
                                u16_at(&raw, i * 2) as u64
                            } else {
                                u32_at(&raw, i * 4) as u64
                            };
                            strip_offsets.push(v);
                        }
                    }
                }
            }

            if !strip_offsets.is_empty() {
                let bpc = (bps / 8) as usize;
                let spp = samples_per_pixel as usize;
                let row_bytes = (orig_w as usize) * spp * bpc;

                let out_w = thumb_width.clamp(160, 640).min(orig_w);
                let out_h = ((orig_h as f64 * out_w as f64 / orig_w as f64).round() as u32)
                    .clamp(64, out_w * 2)
                    .min(orig_h);

                let mut rgb = image::RgbImage::new(out_w, out_h);
                let mut row_buf = vec![0u8; row_bytes];
                let mut ok_rows = 0u32;

                for oy in 0..out_h {
                    let sy = ((oy as u64 * orig_h as u64) / out_h as u64) as u32;
                    let strip_idx = (sy / rps) as usize;
                    let in_strip_row = (sy % rps) as u64;
                    let Some(&strip_base) = strip_offsets.get(strip_idx) else {
                        continue;
                    };
                    let row_off = strip_base + in_strip_row * (row_bytes as u64);
                    if row_off + (row_bytes as u64) > file_len {
                        continue;
                    }
                    if f.seek(SeekFrom::Start(row_off)).is_err() || f.read_exact(&mut row_buf).is_err()
                    {
                        continue;
                    }
                    ok_rows += 1;

                    for ox in 0..out_w {
                        let sx = ((ox as u64 * orig_w as u64) / out_w as u64) as usize;
                        let base = sx * spp * bpc;
                        let (r, g, b) = if bps == 8 {
                            (row_buf[base], row_buf[base + 1], row_buf[base + 2])
                        } else if le {
                            (row_buf[base + 1], row_buf[base + 3], row_buf[base + 5])
                        } else {
                            (row_buf[base], row_buf[base + 2], row_buf[base + 4])
                        };
                        rgb.put_pixel(ox, oy, image::Rgb([r, g, b]));
                    }
                }

                if ok_rows >= out_h / 2 {
                    return Some((DynamicImage::ImageRgb8(rgb), orig_w, orig_h));
                }
            }
        }
    }

    None
}

fn decode_standard_photo(
    path: &Path,
    ext_lower: &str,
    ffmpeg: Option<&Path>,
    thumb_width: u32,
    cancel: Option<&AtomicBool>,
) -> (Option<DynamicImage>, Option<MediaMeta>) {
    // Fast path for huge TIFFs (> 30 MB, e.g. 90-550 MB medium-format/timelapse/Photoshop TIFFs):
    // 1) Direct IFD/8BIM embedded JPEG preview (< 1 ms) or strided row-seek uncompressed decode (~30 ms)
    // 2) Fallback to OS Shell / QuickLook preview before ever loading 500 MB into RAM
    if matches!(ext_lower, "tif" | "tiff") {
        if let Ok(md) = std::fs::metadata(path) {
            if md.len() > 30 * 1024 * 1024 {
                if let Some((img, real_w, real_h)) = extract_tiff_fast_preview(path, thumb_width) {
                    let meta = MediaMeta {
                        w: Some(real_w),
                        h: Some(real_h),
                        codec: Some("TIFF".to_string()),
                        ..Default::default()
                    };
                    return (Some(img), Some(meta));
                }
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return (None, None);
                }
                if let Some(shell_img) =
                    extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel)
                {
                    let (sw, sh) = shell_img.dimensions();
                    let meta = MediaMeta {
                        w: Some(sw),
                        h: Some(sh),
                        codec: Some("TIFF".to_string()),
                        ..Default::default()
                    };
                    return (Some(shell_img), Some(meta));
                }
            }
        }
    }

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

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return (None, None);
    }

    // EXR / DPX / HEIC / AVIF / JXL / PSD: try FFmpeg single-frame image decode, then Windows Shell / QuickLook
    if let Some(ff) = ffmpeg {
        if let Ok((Some(img), _, mut meta)) = decode_video_thumbnail_cancellable(
            path,
            Some(ff),
            None,
            thumb_width,
            VideoPreviewMode::SingleFrame,
            1,
            cancel,
        ) {
            if meta.w.is_none() || meta.h.is_none() {
                let (w, h) = img.dimensions();
                meta.w = Some(w);
                meta.h = Some(h);
            }
            return (Some(img), Some(meta));
        }
    }

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return (None, None);
    }

    if let Some(shell_img) = extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel)
    {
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
