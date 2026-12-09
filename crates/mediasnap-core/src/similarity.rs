use crate::config::{ScanPhase, ScanProgress, SimilarityMode};
use crate::model::DirEntry;
use image::{imageops::FilterType, DynamicImage, GenericImageView};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const PARTIAL_CHUNK: usize = 64 * 1024;
const PARTIAL_FULL_THRESHOLD: u64 = (PARTIAL_CHUNK as u64) * 3;

/// Compute a 64-bit Dual-Axis Perceptual Gradient Hash (32-bit horizontal 9×4 + 32-bit vertical 4×9).
/// Because adjacent-cell comparisons `A > B` are invariant under any monotonic tone curve, this hash is
/// highly resilient to resolution scaling, JPEG/H.264 recompression, RAW-vs-JPG and Log-vs-Rec.709 gamma shifts.
/// Returns `None` for flat/solid-color frames (e.g. fade-to-black video frames) so black frames never falsely collide.
pub fn compute_frame_phash(img: &DynamicImage) -> Option<String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }

    // Check overall luminance variance on a compact 16×16 sample to reject solid/fade-to-black frames
    let check = img.resize_exact(16, 16, FilterType::Triangle).to_luma8();
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    for p in check.pixels() {
        let v = p.0[0] as f64;
        sum += v;
        sum_sq += v * v;
    }
    let n = 256.0;
    let mean = sum / n;
    let var = (sum_sq / n - mean * mean).max(0.0);
    if var.sqrt() < 4.5 {
        return None;
    }

    let mut bits = 0u64;
    let mut bit_idx = 0u32;

    // 32 horizontal gradient bits (9×4 luma grid -> 8×4 adjacent horizontal comparisons)
    let h_grid = img.resize_exact(9, 4, FilterType::Triangle).to_luma8();
    for y in 0..4u32 {
        for x in 0..8u32 {
            let a = h_grid.get_pixel(x, y).0[0];
            let b = h_grid.get_pixel(x + 1, y).0[0];
            if a > b {
                bits |= 1u64 << bit_idx;
            }
            bit_idx += 1;
        }
    }

    // 32 vertical gradient bits (4×9 luma grid -> 4×8 adjacent vertical comparisons)
    let v_grid = img.resize_exact(4, 9, FilterType::Triangle).to_luma8();
    for y in 0..8u32 {
        for x in 0..4u32 {
            let a = v_grid.get_pixel(x, y).0[0];
            let b = v_grid.get_pixel(x, y + 1).0[0];
            if a > b {
                bits |= 1u64 << bit_idx;
            }
            bit_idx += 1;
        }
    }

    Some(format!("{:016x}", bits))
}

/// Compute visual perceptual hashes for an image or a horizontal multi-frame scrub strip.
pub fn compute_visual_hashes(img: &DynamicImage, thumb_frames: u8) -> Vec<String> {
    let frames = thumb_frames.max(1) as u32;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    if frames == 1 || w < frames * 16 {
        return compute_frame_phash(img).into_iter().collect();
    }

    let tile_w = w / frames;
    let mut hashes = Vec::with_capacity(frames as usize);
    for i in 0..frames {
        let sub = img.crop_imm(i * tile_w, 0, tile_w, h);
        if let Some(hhex) = compute_frame_phash(&sub) {
            hashes.push(hhex);
        }
    }
    hashes
}

/// Compute visual perceptual hashes from encoded WebP thumbnail bytes (used when upgrading legacy cache hits).
pub fn compute_visual_hashes_from_webp(webp_bytes: &[u8], thumb_frames: u8) -> Vec<String> {
    match image::load_from_memory(webp_bytes) {
        Ok(img) => compute_visual_hashes(&img, thumb_frames),
        Err(_) => Vec::new(),
    }
}

/// Fast partial BLAKE3 hash: file size + head 64KB + middle 64KB + tail 64KB (or full file if <= 192KB).
fn compute_partial_blake3(path: &Path, size: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());

    if size <= PARTIAL_FULL_THRESHOLD {
        let mut buf = vec![0u8; size as usize];
        file.read_exact(&mut buf).ok()?;
        hasher.update(&buf);
    } else {
        let mut buf = vec![0u8; PARTIAL_CHUNK];
        // Head 64KB
        file.read_exact(&mut buf).ok()?;
        hasher.update(&buf);
        // Middle 64KB
        let mid_off = (size / 2).saturating_sub((PARTIAL_CHUNK / 2) as u64);
        file.seek(SeekFrom::Start(mid_off)).ok()?;
        file.read_exact(&mut buf).ok()?;
        hasher.update(&buf);
        // Tail 64KB
        let tail_off = size.saturating_sub(PARTIAL_CHUNK as u64);
        file.seek(SeekFrom::Start(tail_off)).ok()?;
        file.read_exact(&mut buf).ok()?;
        hasher.update(&buf);
    }

    Some(hasher.finalize().to_hex()[..32].to_string())
}

/// Streaming full-file BLAKE3 hash for Strict duplicate verification.
fn compute_full_blake3(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().to_hex()[..32].to_string())
}

/// Layer 1: Cross-directory exact binary duplicate detection using a multi-stage funnel:
/// 1) Group non-sequence files by exact byte size (skipping unique sizes and 0-byte files)
/// 2) Compute fast head/mid/tail 64KB BLAKE3 on same-size candidates
/// 3) In `Strict` mode, verify colliding large candidates with full-file streaming BLAKE3
/// Only files belonging to a duplicate group (>= 2 files) receive `fhash`.
pub fn populate_binary_duplicate_hashes<F>(
    dirs: &mut [DirEntry],
    mode: SimilarityMode,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) where
    F: FnMut(ScanProgress) + Send,
{
    if mode == SimilarityMode::Off {
        return;
    }

    let start = Instant::now();
    let mut size_buckets: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    for (di, d) in dirs.iter().enumerate() {
        for (fi, f) in d.files.iter().enumerate() {
            // Skip folded sequences (multiple files) and 0-byte placeholder files
            if f.seq.is_some() || f.size == 0 {
                continue;
            }
            size_buckets.entry(f.size).or_default().push((di, fi));
        }
    }

    let candidates: Vec<(usize, usize, u64)> = size_buckets
        .into_iter()
        .filter(|(_, items)| items.len() >= 2)
        .flat_map(|(sz, items)| items.into_iter().map(move |(di, fi)| (di, fi, sz)))
        .collect();

    if candidates.is_empty() {
        return;
    }

    let total_candidates = candidates.len();
    let done_counter = AtomicUsize::new(0);
    let progress_cb = Mutex::new((on_progress, Instant::now()));
    let dirs_ref: &[DirEntry] = dirs;

    // Stage 2: Partial BLAKE3 (head + mid + tail 64KB)
    let partial_results: Vec<((usize, usize), u64, String)> = candidates
        .par_iter()
        .filter_map(|&(di, fi, sz)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let entry = &dirs_ref[di].files[fi];
            let hash = compute_partial_blake3(&entry.abs_path, sz);
            let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut guard) = progress_cb.try_lock() {
                if guard.1.elapsed().as_millis() >= 100 || done == total_candidates {
                    guard.1 = Instant::now();
                    (guard.0)(ScanProgress {
                        phase: ScanPhase::Analyzing,
                        dirs_scanned: dirs_ref.len(),
                        files_scanned: dirs_ref.first().map(|d| d.tree_files).unwrap_or(0),
                        media_total: total_candidates,
                        media_done: done,
                        cache_hits: 0,
                        current_item: format!("内容指纹校验: {}", entry.name),
                        latest_thumb: None,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                }
            }
            hash.map(|h| ((di, fi), sz, h))
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let mut partial_groups: HashMap<(u64, String), Vec<(usize, usize)>> = HashMap::new();
    for (idx, sz, h) in partial_results {
        partial_groups.entry((sz, h)).or_default().push(idx);
    }

    if mode == SimilarityMode::Fast {
        for ((_sz, hash), group) in partial_groups {
            if group.len() < 2 {
                continue;
            }
            for (di, fi) in group {
                dirs[di].files[fi].fhash = Some(hash.clone());
            }
        }
        return;
    }

    // Stage 3 (Strict mode): Full-file BLAKE3 verification on colliding groups > 192KB
    let mut strict_verify: Vec<(usize, usize)> = Vec::new();
    for ((sz, hash), group) in partial_groups {
        if group.len() < 2 {
            continue;
        }
        if sz <= PARTIAL_FULL_THRESHOLD {
            // Already hashed full file in stage 2
            for (di, fi) in group {
                dirs[di].files[fi].fhash = Some(hash.clone());
            }
        } else {
            strict_verify.extend(group);
        }
    }

    if strict_verify.is_empty() {
        return;
    }

    let verify_total = strict_verify.len();
    let verify_done = AtomicUsize::new(0);
    let dirs_ref2: &[DirEntry] = dirs;

    let full_results: Vec<((usize, usize), String)> = strict_verify
        .par_iter()
        .filter_map(|&(di, fi)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let entry = &dirs_ref2[di].files[fi];
            let hash = compute_full_blake3(&entry.abs_path);
            let done = verify_done.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut guard) = progress_cb.try_lock() {
                if guard.1.elapsed().as_millis() >= 120 || done == verify_total {
                    guard.1 = Instant::now();
                    (guard.0)(ScanProgress {
                        phase: ScanPhase::Analyzing,
                        dirs_scanned: dirs_ref2.len(),
                        files_scanned: dirs_ref2.first().map(|d| d.tree_files).unwrap_or(0),
                        media_total: verify_total,
                        media_done: done,
                        cache_hits: 0,
                        current_item: format!("全量 BLAKE3 校验: {}", entry.name),
                        latest_thumb: None,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                }
            }
            hash.map(|h| ((di, fi), h))
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let mut full_groups: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    for (idx, h) in full_results {
        full_groups.entry(h).or_default().push(idx);
    }

    for (hash, group) in full_groups {
        if group.len() < 2 {
            continue;
        }
        for (di, fi) in group {
            dirs[di].files[fi].fhash = Some(hash.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn make_pattern_image(w: u32, h: u32, brightness_scale: f32) -> DynamicImage {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let val = ((fx * 6.0).sin() * 0.5 + (fy * 4.0).cos() * 0.5 + 1.0) * 100.0;
                let c = (val * brightness_scale).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, Rgb([c, c, c]));
            }
        }
        DynamicImage::ImageRgb8(img)
    }

    fn hamming_hex(a: &str, b: &str) -> u32 {
        let ua = u64::from_str_radix(a, 16).unwrap();
        let ub = u64::from_str_radix(b, 16).unwrap();
        (ua ^ ub).count_ones()
    }

    #[test]
    fn test_phash_invariant_to_resize_and_brightness() {
        let img_a = make_pattern_image(320, 180, 1.0);
        let img_b = make_pattern_image(160, 90, 0.72); // scaled down & darker (like RAW vs JPG / Proxy)
        let ha = compute_frame_phash(&img_a).expect("non-flat image A");
        let hb = compute_frame_phash(&img_b).expect("non-flat image B");
        let dist = hamming_hex(&ha, &hb);
        assert!(dist <= 4, "expected similar visual hash (dist <= 4), got {}", dist);
    }

    #[test]
    fn test_phash_separates_different_scenes() {
        let img_a = make_pattern_image(320, 180, 1.0);
        // Inverted / completely different diagonal scene
        let mut img_b_buf = RgbImage::new(320, 180);
        for y in 0..180u32 {
            for x in 0..320u32 {
                let v = (((x as f32 / 320.0) - (y as f32 / 180.0)) * 9.0).cos();
                let c = ((v * 0.5 + 0.5) * 230.0) as u8;
                img_b_buf.put_pixel(x, y, Rgb([c, c, c]));
            }
        }
        let img_b = DynamicImage::ImageRgb8(img_b_buf);
        let ha = compute_frame_phash(&img_a).unwrap();
        let hb = compute_frame_phash(&img_b).unwrap();
        let dist = hamming_hex(&ha, &hb);
        assert!(dist >= 16, "expected different scenes (dist >= 16), got {}", dist);
    }

    #[test]
    fn test_phash_rejects_flat_black_frame() {
        let black = DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 64, Rgb([2, 2, 2])));
        assert!(compute_frame_phash(&black).is_none());
    }
}
