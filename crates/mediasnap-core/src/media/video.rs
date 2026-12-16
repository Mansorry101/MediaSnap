use crate::config::{create_no_window_command, run_command_output, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::win_shell::extract_shell_thumbnail_cancellable;
use crate::model::MediaMeta;
use anyhow::Result;
use image::{DynamicImage, GenericImageView, ImageBuffer, Rgb, RgbImage};
use serde::Deserialize;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static CUDA_AVAILABLE: OnceLock<bool> = OnceLock::new();

#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
}

/// Detect once whether FFmpeg + NVIDIA CUDA (`scale_cuda` / NVDEC) is available on this machine.
fn has_cuda_hwaccel(ffmpeg: &Path) -> bool {
    *CUDA_AVAILABLE.get_or_init(|| {
        // Quick check for NVIDIA driver DLL on Windows (avoids probing CUDA on non-NVIDIA PCs)
        #[cfg(windows)]
        {
            if !Path::new(r"C:\Windows\System32\nvcuda.dll").is_file() {
                return false;
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = ffmpeg;
            false
        }
        #[cfg(not(target_os = "macos"))]
        {
            create_no_window_command(ffmpeg)
                .args(["-hide_banner", "-hwaccels"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("cuda"))
                .unwrap_or(false)
        }
    })
}

/// Find an exact matching low-res camera proxy file sitting alongside a high-bitrate 4K/8K master
/// (e.g. DJI `DJI_xxx.MOV` -> `DJI_xxx.LRF`, Insta360/Action `VID_xxx.mp4` -> `LRV_xxx.lrv`,
/// GoPro `GX01xxxx.MP4` / `GH01xxxx.MP4` -> `GL01xxxx.LRV`).
/// Thumbnail extraction uses the tiny proxy (6x-35x faster!), while keeping the master's true metadata!
fn find_video_companion_proxy(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let stem = path.file_stem()?.to_str()?;
    let ext_low = path.extension()?.to_str()?.to_ascii_lowercase();
    if matches!(ext_low.as_str(), "lrf" | "lrv") {
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::with_capacity(8);
    // 1. DJI / Osmo: same stem with .LRF / .lrf / .LRV / .lrv
    candidates.push(parent.join(format!("{}.LRF", stem)));
    candidates.push(parent.join(format!("{}.lrf", stem)));
    candidates.push(parent.join(format!("{}.LRV", stem)));
    candidates.push(parent.join(format!("{}.lrv", stem)));

    // 2. Insta360 / Osmo Action: `VID_...` -> `LRV_....lrv`, `PRO_VID_...` -> `PRO_LRV_....lrv`
    if let Some(rest) = stem.strip_prefix("VID_") {
        candidates.push(parent.join(format!("LRV_{}.lrv", rest)));
        candidates.push(parent.join(format!("LRV_{}.LRV", rest)));
    } else if let Some(rest) = stem.strip_prefix("PRO_VID_") {
        candidates.push(parent.join(format!("PRO_LRV_{}.lrv", rest)));
        candidates.push(parent.join(format!("PRO_LRV_{}.LRV", rest)));
    }

    // 3. GoPro: `GX01xxxx.MP4` or `GH01xxxx.MP4` -> `GL01xxxx.LRV`
    if stem.len() > 2 && (stem.starts_with("GX") || stem.starts_with("GH")) {
        let gl = format!("GL{}", &stem[2..]);
        candidates.push(parent.join(format!("{}.LRV", gl)));
        candidates.push(parent.join(format!("{}.lrv", gl)));
    }

    let master_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    for c in candidates {
        if let Ok(md) = std::fs::metadata(&c) {
            if md.is_file() && md.len() > 16 * 1024 && (master_len == 0 || md.len() < master_len) {
                return Some(c);
            }
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    streams: Option<Vec<FfprobeStream>>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeDisposition {
    attached_pic: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    index: Option<usize>,
    codec_type: Option<String>,
    codec_name: Option<String>,
    codec_tag_string: Option<String>,
    profile: Option<String>,
    pix_fmt: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    duration: Option<String>,
    disposition: Option<FfprobeDisposition>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    tags: Option<serde_json::Value>,
}

struct MovProResRawTable {
    fourcc: String,
    /// Exact `(byte_offset, sample_size)` for every frame in the video track
    frames: Vec<(u64, u32)>,
}

struct VideoProbeResult {
    meta: MediaMeta,
    main_stream_idx: Option<usize>,
    attached_pic_idx: Option<usize>,
    is_linear_raw: bool,
    is_intra: bool,
    keyframe_count: u32,
    raw_fourcc: String,
    prores_raw_table: Option<MovProResRawTable>,
}

fn read_be_u16(slice: &[u8]) -> Option<u16> {
    if slice.len() < 2 {
        None
    } else {
        Some(u16::from_be_bytes([slice[0], slice[1]]))
    }
}

fn read_be_u32(slice: &[u8]) -> Option<u32> {
    if slice.len() < 4 {
        None
    } else {
        Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }
}

fn read_be_u64(slice: &[u8]) -> Option<u64> {
    if slice.len() < 8 {
        None
    } else {
        Some(u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }
}

fn iter_boxes(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let sz32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
        let typ = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let (hdr, total) = if sz32 == 1 {
            if pos + 16 > buf.len() {
                break;
            }
            let sz64 = read_be_u64(&buf[pos + 8..pos + 16]).unwrap_or(0);
            (16usize, sz64 as usize)
        } else if sz32 == 0 {
            (8usize, buf.len() - pos)
        } else {
            (8usize, sz32 as usize)
        };
        if total < hdr || pos + total > buf.len() {
            break;
        }
        out.push((typ, &buf[pos + hdr..pos + total]));
        pos += total;
    }
    out
}

fn is_intra_codec_name(name: &str, tag: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let t = tag.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "prores" | "prores_raw" | "dnxhd" | "mjpeg" | "v210" | "rawvideo" | "cfhd" | "r210"
    ) || matches!(
        t.as_str(),
        "aprn"
            | "aprh"
            | "ap4h"
            | "ap4x"
            | "apch"
            | "apcn"
            | "apcs"
            | "apco"
            | "avdn"
            | "avdh"
            | "mjpg"
            | "jpeg"
            | "dmb1"
            | "v210"
    )
}

fn format_fourcc_label(tag: &str) -> (String, bool, bool) {
    let t = tag.to_ascii_lowercase();
    match t.as_str() {
        "aprn" => ("ProRes RAW".to_string(), true, true),
        "aprh" => ("ProRes RAW HQ".to_string(), true, true),
        "ap4h" => ("ProRes 4444".to_string(), false, true),
        "ap4x" => ("ProRes 4444 XQ".to_string(), false, true),
        "apch" => ("ProRes 422 HQ".to_string(), false, true),
        "apcn" => ("ProRes 422".to_string(), false, true),
        "apcs" => ("ProRes 422 LT".to_string(), false, true),
        "apco" => ("ProRes 422 Proxy".to_string(), false, true),
        "avdn" | "avdh" => ("DNxHD/HR".to_string(), false, true),
        "avc1" | "avc3" => ("H.264 / AVC".to_string(), false, false),
        "hvc1" | "hev1" => ("H.265 / HEVC".to_string(), false, false),
        "av01" => ("AV1".to_string(), false, false),
        "vp09" => ("VP9".to_string(), false, false),
        "mjpg" | "jpeg" | "dmb1" => ("Motion JPEG".to_string(), false, true),
        "v210" => ("Uncompressed 10-bit".to_string(), false, true),
        "mp4v" => ("MPEG-4".to_string(), false, false),
        _ => (tag.to_ascii_uppercase(), false, false),
    }
}

fn format_fps_val(fps: f64) -> Option<String> {
    if !fps.is_finite() || !(0.5..=1000.0).contains(&fps) {
        return None;
    }
    if (fps - fps.round()).abs() < 0.01 {
        Some(format!("{:.0}", fps.round()))
    } else {
        Some(format!("{:.2}", fps))
    }
}

/// Extract optional QuickTime metadata tags (`com.apple.proapps.manufacturer` / `modelname`) from `moov/meta`.
fn extract_mov_camera_tag(moov: &[u8]) -> Option<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut mfg: Option<String> = None;
    let mut model: Option<String> = None;

    for (typ, body) in iter_boxes(moov) {
        if &typ != b"meta" {
            continue;
        }
        // QuickTime `meta` may be direct boxes or a FullBox (4-byte version/flags header)
        let children = {
            let direct = iter_boxes(body);
            if direct.iter().any(|(k, _)| k == b"keys" || k == b"ilst") {
                direct
            } else if body.len() > 4 {
                iter_boxes(&body[4..])
            } else {
                Vec::new()
            }
        };
        for (mt, mb) in &children {
            if mt == b"keys" && mb.len() >= 8 {
                let count = read_be_u32(&mb[4..8]).unwrap_or(0) as usize;
                let mut p = 8usize;
                for _ in 0..count.min(256) {
                    if p + 8 > mb.len() {
                        break;
                    }
                    let ksz = read_be_u32(&mb[p..p + 4]).unwrap_or(0) as usize;
                    if ksz < 8 || p + ksz > mb.len() {
                        break;
                    }
                    let s = String::from_utf8_lossy(&mb[p + 8..p + ksz]).trim().to_string();
                    keys.push(s);
                    p += ksz;
                }
            }
        }
        for (mt, mb) in &children {
            if mt == b"ilst" {
                for (it, ib) in iter_boxes(mb) {
                    let idx = u32::from_be_bytes(it) as usize;
                    if idx == 0 || idx > keys.len() {
                        continue;
                    }
                    let key_name = keys[idx - 1].to_ascii_lowercase();
                    for (dt, db) in iter_boxes(ib) {
                        if &dt == b"data" && db.len() > 8 {
                            let val = String::from_utf8_lossy(&db[8..]).trim().to_string();
                            if val.is_empty() {
                                continue;
                            }
                            if key_name == "com.apple.proapps.manufacturer" {
                                mfg = Some(val);
                            } else if key_name == "com.apple.proapps.modelname"
                                || key_name == "com.apple.quicktime.model"
                            {
                                model = Some(val);
                            }
                        }
                    }
                }
            }
        }
    }

    match (mfg, model) {
        (Some(mk), Some(md)) => {
            if md.to_lowercase().starts_with(&mk.to_lowercase()) {
                Some(md)
            } else {
                Some(format!("{} {}", mk, md))
            }
        }
        (None, Some(md)) => Some(md),
        (Some(mk), None) => Some(mk),
        (None, None) => None,
    }
}

/// Pure-Rust ultra-fast MP4/MOV header & frame-index reader (< 0.5 ms, skips multi-GB `mdat` via seek).
/// Eliminates spawning `ffprobe.exe` on 90%+ of `.mp4` / `.mov` / `.m4v` files AND builds the exact
/// ProRes RAW (`aprn` / `aprh`) byte-offset frame table in the same single pass.
fn probe_mov_fast(path: &Path) -> Option<VideoProbeResult> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "mov" | "mp4" | "m4v" | "3gp" | "insv" | "lrv") {
        return None;
    }

    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut moov_bytes: Option<Vec<u8>> = None;

    while pos + 8 <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 16];
        if f.read(&mut hdr[..8]).ok()? < 8 {
            break;
        }
        let sz32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (hsz, total) = if sz32 == 1 {
            if f.read(&mut hdr[8..16]).ok()? < 8 {
                break;
            }
            let sz64 = u64::from_be_bytes([
                hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
            ]);
            (16u64, sz64)
        } else if sz32 == 0 {
            (8u64, file_len - pos)
        } else {
            (8u64, sz32)
        };
        if total < hsz || pos + total > file_len {
            break;
        }
        if &typ == b"moov" {
            let payload_len = (total - hsz) as usize;
            if payload_len <= 64 * 1024 * 1024 {
                let mut buf = vec![0u8; payload_len];
                f.read_exact(&mut buf).ok()?;
                moov_bytes = Some(buf);
            }
            break;
        }
        pos += total;
    }

    let moov = moov_bytes?;
    let mut movie_dur_sec: Option<f64> = None;

    for (typ, body) in iter_boxes(&moov) {
        if &typ == b"mvhd" && body.len() >= 20 {
            let ver = body[0];
            if ver == 0 && body.len() >= 20 {
                let ts = read_be_u32(&body[12..16]).unwrap_or(0) as f64;
                let dur = read_be_u32(&body[16..20]).unwrap_or(0) as f64;
                if ts > 0.0 && dur > 0.0 {
                    movie_dur_sec = Some(((dur / ts) * 100.0).round() / 100.0);
                }
            } else if ver == 1 && body.len() >= 32 {
                let ts = read_be_u32(&body[20..24]).unwrap_or(0) as f64;
                let dur = read_be_u64(&body[24..32]).unwrap_or(0) as f64;
                if ts > 0.0 && dur > 0.0 {
                    movie_dur_sec = Some(((dur / ts) * 100.0).round() / 100.0);
                }
            }
        }
    }

    let cam = extract_mov_camera_tag(&moov);
    let mut track_idx = 0usize;

    for (t_typ, t_body) in iter_boxes(&moov) {
        if &t_typ != b"trak" {
            continue;
        }
        let cur_idx = track_idx;
        track_idx += 1;

        let t_children = iter_boxes(t_body);
        let mdia = t_children.iter().find(|(k, _)| k == b"mdia").map(|(_, v)| *v);
        let Some(mdia_body) = mdia else { continue };
        let mdia_children = iter_boxes(mdia_body);

        // Check handler type == "vide"
        let is_video = mdia_children
            .iter()
            .find(|(k, _)| k == b"hdlr")
            .and_then(|(_, b)| b.get(8..12))
            .map(|h| h == b"vide")
            .unwrap_or(false);
        if !is_video {
            continue;
        }

        // Media header timescale & duration
        let mut md_ts = 0.0f64;
        let mut md_dur = 0.0f64;
        if let Some((_, mb)) = mdia_children.iter().find(|(k, _)| k == b"mdhd") {
            if !mb.is_empty() {
                if mb[0] == 0 && mb.len() >= 20 {
                    md_ts = read_be_u32(&mb[12..16]).unwrap_or(0) as f64;
                    md_dur = read_be_u32(&mb[16..20]).unwrap_or(0) as f64;
                } else if mb[0] == 1 && mb.len() >= 32 {
                    md_ts = read_be_u32(&mb[20..24]).unwrap_or(0) as f64;
                    md_dur = read_be_u64(&mb[24..32]).unwrap_or(0) as f64;
                }
            }
        }

        let Some((_, minf_body)) = mdia_children.iter().find(|(k, _)| k == b"minf") else {
            continue;
        };
        let Some((_, stbl_body)) = iter_boxes(minf_body).into_iter().find(|(k, _)| k == b"stbl")
        else {
            continue;
        };

        let mut fourcc = String::new();
        let mut stsd_w = 0u32;
        let mut stsd_h = 0u32;
        let mut total_samples: u64 = 0;
        let mut total_delta: u64 = 0;
        let mut has_stss = false;
        let mut keyframe_count: u32 = 0;
        let mut sample_sizes: Vec<u32> = Vec::new();
        let mut chunk_offsets: Vec<u64> = Vec::new();
        let mut stsc_runs: Vec<(u32, u32)> = Vec::new();

        let stbl_boxes = iter_boxes(stbl_body);
        for &(b_typ, b_body) in &stbl_boxes {
            match &b_typ {
                b"stsd" => {
                    // version+flags(4) + entry_count(4) + VisualSampleEntry(size 4 + fourcc 4 + reserved 6 + data_ref 2 + pre_def 16 + w 2 + h 2)
                    if b_body.len() >= 16 {
                        fourcc = String::from_utf8_lossy(&b_body[12..16]).to_string();
                    }
                    if b_body.len() >= 44 {
                        stsd_w = read_be_u16(&b_body[40..42]).unwrap_or(0) as u32;
                        stsd_h = read_be_u16(&b_body[42..44]).unwrap_or(0) as u32;
                    }
                }
                b"stts" => {
                    if b_body.len() >= 8 {
                        let cnt = read_be_u32(&b_body[4..8]).unwrap_or(0) as usize;
                        for i in 0..cnt {
                            let off = 8 + i * 8;
                            if off + 8 > b_body.len() {
                                break;
                            }
                            let sc = read_be_u32(&b_body[off..off + 4]).unwrap_or(0) as u64;
                            let sd = read_be_u32(&b_body[off + 4..off + 8]).unwrap_or(0) as u64;
                            total_samples += sc;
                            total_delta += sc.saturating_mul(sd);
                        }
                    }
                }
                b"stss" => {
                    has_stss = true;
                    if b_body.len() >= 8 {
                        keyframe_count = read_be_u32(&b_body[4..8]).unwrap_or(0);
                    }
                }
                _ => {}
            }
        }

        // Skip 1-frame attached_pic cover track (e.g. DJI MOV cover jpeg track) and keep scanning for the real video track
        if total_samples <= 1 && matches!(fourcc.to_ascii_lowercase().as_str(), "jpeg" | "png " | "mjpg")
        {
            continue;
        }

        if fourcc.is_empty() || stsd_w == 0 || stsd_h == 0 {
            continue;
        }

        let (codec_label, is_linear_raw, codec_is_intra) = format_fourcc_label(&fourcc);
        let is_intra = codec_is_intra || (!has_stss && total_samples > 1);

        // If ProRes RAW, parse frame byte table in the same pass (zero extra file open!)
        let mut prores_raw_table = None;
        if is_linear_raw {
            for &(b_typ, b_body) in &stbl_boxes {
                match &b_typ {
                    b"stsz" => {
                        if b_body.len() >= 12 {
                            let uniform_sz = read_be_u32(&b_body[4..8]).unwrap_or(0);
                            let cnt = read_be_u32(&b_body[8..12]).unwrap_or(0) as usize;
                            if uniform_sz > 0 {
                                sample_sizes = vec![uniform_sz; cnt];
                            } else if b_body.len() >= 12 + cnt * 4 {
                                sample_sizes.reserve(cnt);
                                for i in 0..cnt {
                                    let off = 12 + i * 4;
                                    sample_sizes
                                        .push(read_be_u32(&b_body[off..off + 4]).unwrap_or(0));
                                }
                            }
                        }
                    }
                    b"stco" => {
                        if b_body.len() >= 8 {
                            let cnt = read_be_u32(&b_body[4..8]).unwrap_or(0) as usize;
                            if b_body.len() >= 8 + cnt * 4 {
                                chunk_offsets.reserve(cnt);
                                for i in 0..cnt {
                                    let off = 8 + i * 4;
                                    chunk_offsets.push(
                                        read_be_u32(&b_body[off..off + 4]).unwrap_or(0) as u64,
                                    );
                                }
                            }
                        }
                    }
                    b"co64" => {
                        if b_body.len() >= 8 {
                            let cnt = read_be_u32(&b_body[4..8]).unwrap_or(0) as usize;
                            if b_body.len() >= 8 + cnt * 8 {
                                chunk_offsets.reserve(cnt);
                                for i in 0..cnt {
                                    let off = 8 + i * 8;
                                    chunk_offsets
                                        .push(read_be_u64(&b_body[off..off + 8]).unwrap_or(0));
                                }
                            }
                        }
                    }
                    b"stsc" => {
                        if b_body.len() >= 8 {
                            let cnt = read_be_u32(&b_body[4..8]).unwrap_or(0) as usize;
                            if b_body.len() >= 8 + cnt * 12 {
                                stsc_runs.reserve(cnt);
                                for i in 0..cnt {
                                    let off = 8 + i * 12;
                                    let first_chunk =
                                        read_be_u32(&b_body[off..off + 4]).unwrap_or(1);
                                    let spc =
                                        read_be_u32(&b_body[off + 4..off + 8]).unwrap_or(1);
                                    stsc_runs.push((first_chunk, spc));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if !sample_sizes.is_empty() && !chunk_offsets.is_empty() {
                let mut frames = Vec::with_capacity(sample_sizes.len());
                let mut sample_idx = 0usize;
                let num_chunks = chunk_offsets.len();
                if stsc_runs.is_empty() {
                    for (c_idx, &c_off) in chunk_offsets.iter().enumerate() {
                        if let Some(&sz) = sample_sizes.get(c_idx) {
                            frames.push((c_off, sz));
                        }
                    }
                } else {
                    for (r_idx, &(first_chunk_1b, spc)) in stsc_runs.iter().enumerate() {
                        let start_c = (first_chunk_1b.saturating_sub(1)) as usize;
                        let end_c = stsc_runs
                            .get(r_idx + 1)
                            .map(|&(next_1b, _)| (next_1b.saturating_sub(1)) as usize)
                            .unwrap_or(num_chunks)
                            .min(num_chunks);
                        for c in start_c..end_c {
                            let mut cur_off = chunk_offsets[c];
                            for _ in 0..spc {
                                if sample_idx >= sample_sizes.len() {
                                    break;
                                }
                                let sz = sample_sizes[sample_idx];
                                frames.push((cur_off, sz));
                                cur_off = cur_off.saturating_add(sz as u64);
                                sample_idx += 1;
                            }
                        }
                    }
                }
                if !frames.is_empty() {
                    prores_raw_table = Some(MovProResRawTable {
                        fourcc: fourcc.to_ascii_lowercase(),
                        frames,
                    });
                }
            }
        }

        let track_dur = if md_ts > 0.0 && md_dur > 0.0 {
            Some(((md_dur / md_ts) * 100.0).round() / 100.0)
        } else {
            None
        };
        let dur = track_dur.or(movie_dur_sec);

        let fps = if md_ts > 0.0 && total_samples > 0 && total_delta > 0 {
            format_fps_val((total_samples as f64 * md_ts) / total_delta as f64)
        } else {
            None
        };

        let meta = MediaMeta {
            w: Some(stsd_w),
            h: Some(stsd_h),
            dur,
            fps,
            codec: Some(codec_label),
            cam,
            exif: None,
            note: None,
        };

        return Some(VideoProbeResult {
            meta,
            main_stream_idx: Some(cur_idx),
            attached_pic_idx: None,
            is_linear_raw,
            is_intra,
            keyframe_count: if is_intra {
                total_samples.min(u32::MAX as u64) as u32
            } else {
                keyframe_count
            },
            raw_fourcc: if is_linear_raw {
                fourcc.to_ascii_lowercase()
            } else {
                "aprn".to_string()
            },
            prores_raw_table,
        });
    }

    None
}

fn probe_video_detailed(
    path: &Path,
    ffprobe: Option<&Path>,
    cancel: Option<&AtomicBool>,
) -> VideoProbeResult {
    // 1. Ultra-fast pure-Rust MP4/MOV header probe (< 0.5 ms, skips spawning ffprobe.exe completely!)
    if let Some(fast) = probe_mov_fast(path) {
        if fast.meta.w.is_some() && fast.meta.h.is_some() && (fast.meta.dur.is_some() || fast.prores_raw_table.is_some()) {
            return fast;
        }
    }

    let empty = VideoProbeResult {
        meta: MediaMeta::default(),
        main_stream_idx: None,
        attached_pic_idx: None,
        is_linear_raw: false,
        is_intra: false,
        keyframe_count: 0,
        raw_fourcc: "aprn".to_string(),
        prores_raw_table: None,
    };
    if is_cancelled(cancel) {
        return empty;
    }
    let Some(ffprobe_bin) = ffprobe else {
        return empty;
    };

    // 2. Fallback ffprobe with compact 2M probesize for non-MOV containers (MXF, MKV, AVI, MTS, etc.)
    let mut cmd = create_no_window_command(ffprobe_bin);
    cmd.args([
        "-v",
        "quiet",
        "-probesize",
        "2M",
        "-analyzeduration",
        "1M",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(path);
    let Some(out) = run_command_output(&mut cmd, Duration::from_secs(10), cancel, true) else {
        return empty;
    };
    if !out.status.success() {
        return empty;
    }

    let Ok(parsed) = serde_json::from_slice::<FfprobeOutput>(&out.stdout) else {
        return empty;
    };

    let mut meta = MediaMeta::default();
    let mut main_stream_idx = None;
    let mut attached_pic_idx = None;
    let mut is_linear_raw = false;
    let mut is_intra = false;
    let mut raw_fourcc = "aprn".to_string();

    if let Some(ref fmt) = parsed.format {
        if let Some(ref d) = fmt.duration {
            if let Ok(sec) = d.parse::<f64>() {
                if sec.is_finite() && sec > 0.0 {
                    meta.dur = Some((sec * 100.0).round() / 100.0);
                }
            }
        }
        if let Some(ref tags) = fmt.tags {
            let mfg = tags
                .get("com.apple.proapps.manufacturer")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let model = tags
                .get("com.apple.proapps.modelname")
                .or_else(|| tags.get("com.apple.quicktime.model"))
                .or_else(|| tags.get("model"))
                .or_else(|| tags.get("camera_model"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            meta.cam = match (mfg, model) {
                (Some(mk), Some(md)) => {
                    if md.to_lowercase().starts_with(&mk.to_lowercase()) {
                        Some(md.to_string())
                    } else {
                        Some(format!("{} {}", mk, md))
                    }
                }
                (None, Some(md)) => Some(md.to_string()),
                (Some(mk), None) => Some(mk.to_string()),
                (None, None) => None,
            };
        }
    }

    if let Some(streams) = parsed.streams {
        for s in &streams {
            if s.codec_type.as_deref() == Some("video")
                && s.disposition.as_ref().and_then(|d| d.attached_pic) == Some(1)
            {
                attached_pic_idx = s.index;
                break;
            }
        }

        let main_vs = streams
            .iter()
            .find(|s| {
                s.codec_type.as_deref() == Some("video")
                    && s.disposition.as_ref().and_then(|d| d.attached_pic) != Some(1)
            })
            .or_else(|| {
                streams
                    .iter()
                    .find(|s| s.codec_type.as_deref() == Some("video"))
            });

        if let Some(vs) = main_vs {
            main_stream_idx = vs.index;
            meta.w = vs.width;
            meta.h = vs.height;
            if meta.dur.is_none() {
                if let Some(ref d) = vs.duration {
                    if let Ok(sec) = d.parse::<f64>() {
                        if sec.is_finite() && sec > 0.0 {
                            meta.dur = Some((sec * 100.0).round() / 100.0);
                        }
                    }
                }
            }
            meta.fps = vs
                .avg_frame_rate
                .as_deref()
                .and_then(format_fps)
                .or_else(|| vs.r_frame_rate.as_deref().and_then(format_fps));

            let cname = vs.codec_name.as_deref().unwrap_or("").to_ascii_lowercase();
            let ctag = vs
                .codec_tag_string
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let pfmt = vs.pix_fmt.as_deref().unwrap_or("").to_ascii_lowercase();

            if ctag == "aprh" || ctag == "aprn" {
                raw_fourcc = ctag.clone();
            }

            is_linear_raw = cname == "prores_raw"
                || ctag == "aprn"
                || ctag == "aprh"
                || pfmt.starts_with("bayer_");
            is_intra = is_intra_codec_name(&cname, &ctag);

            meta.codec = Some(format_codec_label(
                vs.codec_name.as_deref(),
                vs.codec_tag_string.as_deref(),
                vs.profile.as_deref(),
                vs.pix_fmt.as_deref(),
            ));
        }
    }

    VideoProbeResult {
        meta,
        main_stream_idx,
        attached_pic_idx,
        is_linear_raw,
        is_intra,
        keyframe_count: 0,
        raw_fourcc,
        prores_raw_table: None,
    }
}

pub fn probe_video(path: &Path, ffprobe: Option<&Path>) -> MediaMeta {
    probe_video_detailed(path, ffprobe, None).meta
}

fn format_fps(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.split('/').collect();
    if parts.len() == 2 {
        let num: f64 = parts[0].parse().ok()?;
        let den: f64 = parts[1].parse().ok()?;
        if den <= 0.0 || num <= 0.0 {
            return None;
        }
        return format_fps_val(num / den);
    }
    None
}

fn format_codec_label(
    name: Option<&str>,
    tag: Option<&str>,
    profile: Option<&str>,
    pix_fmt: Option<&str>,
) -> String {
    let n = name.unwrap_or("").to_ascii_lowercase();
    let t = tag.unwrap_or("").to_ascii_lowercase();

    if n == "prores_raw" || t == "aprn" || t == "aprh" {
        return if t == "aprh" {
            "ProRes RAW HQ".to_string()
        } else {
            "ProRes RAW".to_string()
        };
    }

    let base = match n.as_str() {
        "prores" => match profile.unwrap_or("") {
            p if !p.is_empty() => format!("ProRes {}", p),
            _ => "Apple ProRes".to_string(),
        },
        "dnxhd" => match profile.unwrap_or("") {
            p if !p.is_empty() => p.to_string(),
            _ => "DNxHD/HR".to_string(),
        },
        "hevc" => "H.265 / HEVC".to_string(),
        "h264" => "H.264 / AVC".to_string(),
        "av1" => "AV1".to_string(),
        "vp9" => "VP9".to_string(),
        "mjpeg" => "Motion JPEG".to_string(),
        "mpeg2video" => "MPEG-2".to_string(),
        "v210" => "Uncompressed 10-bit".to_string(),
        other if !other.is_empty() => other.to_ascii_uppercase(),
        _ => "Video".to_string(),
    };

    if let Some(pf) = pix_fmt {
        if pf.contains("10le") || pf.contains("10be") || pf.contains("p010") {
            return format!("{} 10-bit", base);
        } else if pf.contains("12le") || pf.contains("12be") {
            return format!("{} 12-bit", base);
        }
    }
    base
}

/// Batch-extract K exact frames from a ProRes RAW MOV in ONE file handle + ONE single `ffmpeg` invocation!
/// Cuts ProRes RAW multi-frame overhead from 6 process spawns down to 1 while preserving exact 16-bit color.
fn decode_prores_raw_direct_batch(
    path: &Path,
    ffmpeg: &Path,
    fourcc: &str,
    selected: &[(u64, u32)],
    width: u32,
    cancel: Option<&AtomicBool>,
) -> Vec<DynamicImage> {
    if selected.is_empty() || is_cancelled(cancel) {
        return Vec::new();
    }
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!("mediasnap_prb_{}_{}", std::process::id(), seq));
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return Vec::new();
    }

    let mut written = 0usize;
    for &(offset, size) in selected {
        if size < 16 || size > 64 * 1024 * 1024 {
            continue;
        }
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut buf = vec![0u8; size as usize];
        if f.read_exact(&mut buf).is_err() {
            continue;
        }
        let slice: &[u8] = if buf.len() >= 8 && &buf[4..8] == b"prrf" {
            let prrf_sz = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if prrf_sz >= 16 && prrf_sz <= buf.len() {
                &buf[..prrf_sz]
            } else {
                &buf[..]
            }
        } else {
            &buf[..]
        };

        let in_file = tmp_dir.join(format!("f{:02}.prrf", written));
        if std::fs::write(&in_file, slice).is_ok() {
            written += 1;
        }
    }

    if written == 0 {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Vec::new();
    }

    let in_pattern = tmp_dir.join("f%02d.prrf");
    let out_pattern = tmp_dir.join("out_%02d.png");

    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-threads",
        "2",
        "-f",
        "image2",
        "-start_number",
        "0",
        "-c:v",
        "prores_raw",
        "-vtag",
        fourcc,
        "-i",
    ])
    .arg(&in_pattern)
    .args([
        "-vf",
        &format!("format=rgb48le,scale='min({},iw)':-2:flags=bicubic", width),
        "-f",
        "image2",
        "-start_number",
        "0",
        "-vcodec",
        "png",
    ])
    .arg(&out_pattern);

    let status = run_command_output(&mut cmd, Duration::from_secs(25), cancel, false);

    let mut frames = Vec::with_capacity(written);
    if let Some(out) = status {
        if out.status.success() {
            for i in 0..written {
                let p = tmp_dir.join(format!("out_{:02}.png", i));
                if let Ok(bytes) = std::fs::read(&p) {
                    if let Ok(decoded) = image::load_from_memory(&bytes) {
                        let rgb16 = decoded.into_rgb16();
                        frames.push(develop_linear_rgb16(&rgb16));
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    frames
}

/// Extract an embedded `attached_pic` cover frame (e.g. DJI Inspire 3 1920x1080 JPEG cover inside MOV).
fn grab_attached_pic_ffmpeg(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: usize,
    cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            &format!("0:{}", stream_idx),
            "-c:v",
            "copy",
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
    let out = run_command_output(&mut cmd, Duration::from_secs(15), cancel, true)?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&out.stdout).ok()
}

/// Develop a linear 16-bit RGB image decoded from Bayer ProRes RAW into balanced sRGB 8-bit.
fn develop_linear_rgb16(img: &ImageBuffer<Rgb<u16>, Vec<u16>>) -> DynamicImage {
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let n = (w as usize) * (h as usize);
    if n == 0 {
        return DynamicImage::ImageRgb8(RgbImage::new(w, h));
    }

    let step = (n / 12000).max(1);
    let mut sr = Vec::with_capacity(n / step + 1);
    let mut sg = Vec::with_capacity(n / step + 1);
    let mut sb = Vec::with_capacity(n / step + 1);

    let mut i = 0usize;
    while i < n {
        let p = i * 3;
        sr.push(raw[p]);
        sg.push(raw[p + 1]);
        sb.push(raw[p + 2]);
        i += step;
    }
    sr.sort_unstable();
    sg.sort_unstable();
    sb.sort_unstable();

    let m = sr.len().max(1);
    let p_blk = (m as f64 * 0.005) as usize;
    let br = sr[p_blk] as f64 * 0.85;
    let bg = sg[p_blk] as f64 * 0.85;
    let bb = sb[p_blk] as f64 * 0.85;

    let lo = (m as f64 * 0.05) as usize;
    let hi = ((m as f64 * 0.95) as usize).max(lo + 1).min(m);
    let count = (hi - lo) as f64;

    let mr = (sr[lo..hi].iter().map(|&v| v as f64).sum::<f64>() / count - br).max(1.0);
    let mg = (sg[lo..hi].iter().map(|&v| v as f64).sum::<f64>() / count - bg).max(1.0);
    let mb = (sb[lo..hi].iter().map(|&v| v as f64).sum::<f64>() / count - bb).max(1.0);

    let wr = (mg / mr).clamp(0.70, 3.20);
    let wg = 1.0_f64;
    let wb = (mg / mb).clamp(0.70, 3.20);

    let mut lums = Vec::with_capacity(m);
    let mut j = 0usize;
    while j < n {
        let p = j * 3;
        let r = (raw[p] as f64 - br).max(0.0) * wr;
        let g = (raw[p + 1] as f64 - bg).max(0.0) * wg;
        let b = (raw[p + 2] as f64 - bb).max(0.0) * wb;
        lums.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
        j += step;
    }
    lums.sort_by(|a, b| a.total_cmp(b));

    let lm = lums.len().max(1);
    let p50 = lums[lm / 2].max(1.0);
    let p99 = lums[((lm as f64 * 0.99) as usize).min(lm - 1)].max(1.0);

    let gain_hi = 1.15 / (p99 / 65535.0);
    let gain_mid = 0.20 / (p50 / 65535.0);
    let exp_gain = (gain_hi * gain_mid)
        .sqrt()
        .clamp(gain_hi * 0.65, gain_hi * 1.40)
        / 65535.0;

    #[inline]
    fn lin_to_srgb_u8(x: f64) -> u8 {
        if x <= 0.0 {
            return 0;
        }
        let rolled = x / (1.0 + 0.18 * x);
        if rolled >= 1.0 {
            return 255;
        }
        let v = if rolled <= 0.0031308 {
            12.92 * rolled
        } else {
            1.055 * rolled.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
    }

    let mut out_rgb = vec![0u8; n * 3];
    const SAT: f64 = 1.18;

    for idx in 0..n {
        let p = idx * 3;
        let r = (raw[p] as f64 - br).max(0.0) * wr * exp_gain;
        let g = (raw[p + 1] as f64 - bg).max(0.0) * wg * exp_gain;
        let b = (raw[p + 2] as f64 - bb).max(0.0) * wb * exp_gain;
        let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        out_rgb[p] = lin_to_srgb_u8(l + (r - l) * SAT);
        out_rgb[p + 1] = lin_to_srgb_u8(l + (g - l) * SAT);
        out_rgb[p + 2] = lin_to_srgb_u8(l + (b - l) * SAT);
    }

    DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, out_rgb).unwrap())
}

/// Compute even tile `(tw, th)` for single-process FFmpeg `hstack` stitching.
fn compute_tile_dims(meta: &MediaMeta, thumb_width: u32) -> (u32, u32) {
    let tw = (thumb_width.max(64)) & !1;
    let (mw, mh) = match (meta.w, meta.h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as f64, h as f64),
        _ => (16.0, 9.0),
    };
    let mut th = ((mh * tw as f64 / mw).round() as u32).clamp(48, tw * 2);
    th &= !1;
    (tw.max(64), th.max(48))
}

/// Fast single-process multi-frame extraction + horizontal stitching (`hstack`) via ONE `ffmpeg` call!
/// - Uses `-threads 1 -skip_frame nokey -noaccurate_seek` + `flags=fast_bilinear` per input when
///   `fast_keyframe_seek` is true, preventing 6-input frame-threading readahead (5.6x faster on 8K HEVC!).
/// - For 4K H.264/HEVC on NVIDIA GPUs (when `use_cuda` is true), uses NVDEC + GPU `scale_cuda` (3x faster!).
fn grab_strip_ffmpeg_single_process(
    path: &Path,
    ffmpeg: &Path,
    meta: &MediaMeta,
    fast_keyframe_seek: bool,
    use_cuda: bool,
    timestamps: &[f64],
    thumb_width: u32,
    cancel: Option<&AtomicBool>,
) -> Option<(DynamicImage, u8)> {
    let count = timestamps.len();
    if count < 2 || is_cancelled(cancel) {
        return None;
    }

    let (tw, th) = compute_tile_dims(meta, thumb_width);

    // Optional GPU NVDEC + scale_cuda path for 4K H.264/HEVC (3x faster on RTX GPUs!)
    if use_cuda && fast_keyframe_seek {
        let mut cmd = create_no_window_command(ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        for &t in timestamps {
            cmd.args([
                "-hwaccel",
                "cuda",
                "-hwaccel_output_format",
                "cuda",
                "-probesize",
                "64K",
                "-analyzeduration",
                "0",
                "-skip_frame",
                "nokey",
                "-noaccurate_seek",
            ]);
            if t > 0.05 {
                cmd.args(["-ss", &format!("{:.3}", t)]);
            }
            cmd.arg("-i").arg(path);
        }
        let mut filter = String::with_capacity(count * 80);
        for i in 0..count {
            filter.push_str(&format!(
                "[{i}:v:0]scale_cuda={tw}:{th}:format=nv12,hwdownload,format=nv12[v{i}];"
            ));
        }
        for i in 0..count {
            filter.push_str(&format!("[v{i}]"));
        }
        filter.push_str(&format!("hstack=inputs={count}[out]"));
        cmd.args([
            "-filter_complex",
            &filter,
            "-map",
            "[out]",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-q:v",
            "3",
            "pipe:1",
        ]);
        if let Ok(out) = cmd.output() {
            if out.status.success() && !out.stdout.is_empty() {
                if let Ok(img) = image::load_from_memory(&out.stdout) {
                    let (iw, ih) = img.dimensions();
                    if iw >= tw * count as u32 / 2 && ih >= 32 {
                        return Some((img, count as u8));
                    }
                }
            }
        }
    }

    // Ultra-fast CPU path: `-threads 1 -skip_frame nokey -noaccurate_seek` + `flags=fast_bilinear`
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);

    for &t in timestamps {
        cmd.args(["-threads", "1", "-probesize", "64K", "-analyzeduration", "0"]);
        if fast_keyframe_seek {
            cmd.args(["-skip_frame", "nokey", "-noaccurate_seek"]);
        }
        if t > 0.05 {
            cmd.args(["-ss", &format!("{:.3}", t)]);
        }
        cmd.arg("-i").arg(path);
    }

    let mut filter = String::with_capacity(count * 120);
    for i in 0..count {
        filter.push_str(&format!(
            "[{i}:v:0]scale={tw}:{th}:force_original_aspect_ratio=increase:flags=fast_bilinear,crop={tw}:{th},setsar=1[v{i}];"
        ));
    }
    for i in 0..count {
        filter.push_str(&format!("[v{i}]"));
    }
    filter.push_str(&format!("hstack=inputs={count}[out]"));

    cmd.args([
        "-filter_complex",
        &filter,
        "-map",
        "[out]",
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "-q:v",
        "3",
        "pipe:1",
    ]);

    let out = run_command_output(&mut cmd, Duration::from_secs(25), cancel, true)?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let img = image::load_from_memory(&out.stdout).ok()?;
    let (iw, ih) = img.dimensions();
    if iw < tw * count as u32 / 2 || ih < 32 {
        return None;
    }
    Some((img, count as u8))
}

/// Fast single-pass linear decode for short Long-GOP clips (`dur < 10s`): reads the clip ONCE in 1 `ffmpeg`
/// process and evenly selects `count` distinct frames without risking keyframe duplicates or black tiles.
fn grab_strip_short_clip_single_pass(
    path: &Path,
    ffmpeg: &Path,
    dur: f64,
    count: usize,
    thumb_width: u32,
    cancel: Option<&AtomicBool>,
) -> Option<(DynamicImage, u8)> {
    if dur <= 0.4 || count < 2 || is_cancelled(cancel) {
        return None;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!("mediasnap_sh_{}_{}", std::process::id(), seq));
    std::fs::create_dir_all(&tmp_dir).ok()?;

    // Oversample slightly (~2x) across the short clip in 1 linear pass, then pick exact even midpoints
    let target_fps = ((count as f64 * 2.0) / dur).clamp(0.5, 12.0);
    let out_pattern = tmp_dir.join("f_%03d.jpg");

    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-threads", "2"])
        .arg("-i")
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &format!(
                "fps={:.3},scale='min({},iw)':-2:flags=bicubic",
                target_fps, thumb_width
            ),
            "-q:v",
            "3",
            "-f",
            "image2",
            "-start_number",
            "0",
        ])
        .arg(&out_pattern);
    let res = run_command_output(&mut cmd, Duration::from_secs(25), cancel, false);

    let mut all_paths = Vec::new();
    if let Some(out) = res {
        if out.status.success() {
            if let Ok(rd) = std::fs::read_dir(&tmp_dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|x| x.to_str()) == Some("jpg") {
                        all_paths.push(p);
                    }
                }
            }
        }
    }
    all_paths.sort();

    let mut frames = Vec::new();
    if !all_paths.is_empty() {
        let total = all_paths.len();
        let k = count.min(total);
        let mut last_idx = None;
        for frac in even_fractions(k) {
            let idx = ((frac * total as f64).floor() as usize).min(total - 1);
            if last_idx == Some(idx) {
                continue;
            }
            last_idx = Some(idx);
            if let Ok(img) = image::open(&all_paths[idx]) {
                frames.push(img);
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    stitch_scrub_strip(&frames, thumb_width)
}

/// Fast single-frame extractor: uses `-noaccurate_seek` so Long-GOP clips decode literally 1 I-frame.
fn grab_single_frame_fast(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: Option<usize>,
    seek_secs: Option<f64>,
    _is_intra: bool,
    width: u32,
    cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    if is_cancelled(cancel) {
        return None;
    }
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-threads", "2"]);

    if let Some(t) = seek_secs {
        if t > 0.05 {
            cmd.args(["-noaccurate_seek", "-ss", &format!("{:.3}", t)]);
        }
    }
    cmd.arg("-i").arg(path);
    if let Some(idx) = stream_idx {
        cmd.args(["-map", &format!("0:{}", idx)]);
    } else {
        cmd.args(["-map", "0:v:0"]);
    }
    cmd.args([
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-vf",
        &format!("scale='min({},iw)':-2:flags=bicubic", width),
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "-q:v",
        "3",
        "pipe:1",
    ]);

    let out = run_command_output(&mut cmd, Duration::from_secs(15), cancel, true)?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&out.stdout).ok()
}

/// Fallback FFmpeg container-seek extractor for linear ProRes RAW (when direct MOV atom table isn't available).
fn grab_prores_raw_frame_ffmpeg_seek(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: Option<usize>,
    seek_secs: Option<f64>,
    width: u32,
    cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    if is_cancelled(cancel) {
        return None;
    }
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-threads",
        "2",
        "-probesize",
        "16M",
        "-analyzeduration",
        "2M",
    ]);
    if let Some(ss) = seek_secs {
        if ss > 0.05 {
            cmd.args(["-ss", &format!("{:.3}", ss)]);
        }
    }
    cmd.arg("-i").arg(path);
    let map_spec = match stream_idx {
        Some(idx) => format!("0:{}", idx),
        None => "0:v:0".to_string(),
    };
    cmd.args([
        "-map",
        &map_spec,
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-vf",
        &format!("format=rgb48le,scale='min({},iw)':-2:flags=bicubic", width),
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "pipe:1",
    ]);

    let out = run_command_output(&mut cmd, Duration::from_secs(20), cancel, true)?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(&out.stdout).ok()?;
    let rgb16 = decoded.into_rgb16();
    Some(develop_linear_rgb16(&rgb16))
}

/// Strictly even midpoint sampling across `[0, 1)`:
/// e.g. count=5 -> [0.10, 0.30, 0.50, 0.70, 0.90]
fn even_fractions(count: usize) -> Vec<f64> {
    (0..count)
        .map(|i| (i as f64 + 0.5) / count as f64)
        .collect()
}

pub fn decode_video_thumbnail(
    path: &Path,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
) -> Result<(Option<DynamicImage>, u8, MediaMeta)> {
    decode_video_thumbnail_cancellable(path, ffmpeg, ffprobe, thumb_width, preview_mode, scrub_frames, None)
}

pub(crate) fn decode_video_thumbnail_cancellable(
    path: &Path,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    thumb_width: u32,
    preview_mode: VideoPreviewMode,
    scrub_frames: u8,
    cancel: Option<&AtomicBool>,
) -> Result<(Option<DynamicImage>, u8, MediaMeta)> {
    let probed = probe_video_detailed(path, ffprobe, cancel);
    let meta = probed.meta;
    let dur = meta.dur.unwrap_or(0.0);

    if is_cancelled(cancel) {
        return Ok((None, 1, meta));
    }

    if let Some(ff) = ffmpeg {
        // 1. ProRes RAW (`aprn`/`aprh`): single-process batch decode from pure-Rust MOV frame table
        if probed.is_linear_raw {
            if let Some(ref table) = probed.prores_raw_table {
                let total = table.frames.len();
                let fourcc = if table.fourcc.is_empty() {
                    probed.raw_fourcc.as_str()
                } else {
                    table.fourcc.as_str()
                };

                let selected: Vec<(u64, u32)> = match preview_mode {
                    VideoPreviewMode::SingleFrame => {
                        let mid = (total / 2).min(total - 1);
                        vec![table.frames[mid]]
                    }
                    VideoPreviewMode::HoverScrub => {
                        let count = (scrub_frames.clamp(2, 6) as usize).min(total);
                        let mut out = Vec::with_capacity(count);
                        let mut last_idx = None;
                        for frac in even_fractions(count) {
                            let idx = ((frac * total as f64).floor() as usize).min(total - 1);
                            if last_idx == Some(idx) {
                                continue;
                            }
                            last_idx = Some(idx);
                            out.push(table.frames[idx]);
                        }
                        out
                    }
                };

                let frames = decode_prores_raw_direct_batch(path, ff, fourcc, &selected, thumb_width, cancel);
                if frames.len() == 1 {
                    return Ok((Some(resize_for_thumb(&frames[0], thumb_width)), 1, meta));
                } else if let Some((stitched, n)) = stitch_scrub_strip(&frames, thumb_width) {
                    return Ok((Some(stitched), n, meta));
                }
            }

            if is_cancelled(cancel) {
                return Ok((None, 1, meta));
            }

            // Fallback container-seek for linear ProRes RAW without MOV table
            match preview_mode {
                VideoPreviewMode::SingleFrame => {
                    let target_ss = if dur > 0.5 { Some(dur * 0.5) } else { None };
                    let img = grab_prores_raw_frame_ffmpeg_seek(
                        path,
                        ff,
                        probed.main_stream_idx,
                        target_ss,
                        thumb_width,
                        cancel,
                    )
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        grab_prores_raw_frame_ffmpeg_seek(
                            path,
                            ff,
                            probed.main_stream_idx,
                            None,
                            thumb_width,
                            cancel,
                        )
                    })
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        probed
                            .attached_pic_idx
                            .and_then(|att_idx| grab_attached_pic_ffmpeg(path, ff, att_idx, cancel))
                    });
                    if let Some(frame) = img {
                        return Ok((Some(resize_for_thumb(&frame, thumb_width)), 1, meta));
                    }
                }
                VideoPreviewMode::HoverScrub => {
                    let count = scrub_frames.clamp(2, 6) as usize;
                    let mut frames = Vec::with_capacity(count);
                    if dur > 0.6 {
                        for frac in even_fractions(count) {
                            if is_cancelled(cancel) {
                                break;
                            }
                            if let Some(fr) = grab_prores_raw_frame_ffmpeg_seek(
                                path,
                                ff,
                                probed.main_stream_idx,
                                Some(dur * frac),
                                thumb_width,
                                cancel,
                            ) {
                                frames.push(fr);
                            }
                        }
                    }
                    if let Some((stitched, n)) = stitch_scrub_strip(&frames, thumb_width) {
                        return Ok((Some(stitched), n, meta));
                    }
                }
            }
        } else {
            // 2. Standard & Pro Video (ProRes 422/4444, DNxHR, H.264, HEVC, MXF, MKV...)
            // Companion proxy acceleration: if DJI `.LRF` or Insta360/GoPro `.LRV` sits right next to a
            // heavy 4K/8K master, decode thumbnails from the tiny proxy (6x-35x faster!) while preserving
            // the master's true resolution/codec/duration metadata!
            let proxy_opt = find_video_companion_proxy(path);
            let decode_src: &Path = proxy_opt.as_deref().unwrap_or(path);
            let using_proxy = proxy_opt.is_some();

            // Use NVIDIA CUDA + scale_cuda for high-res 4K HEVC/H.264 when no companion proxy exists
            // (measured 2.9x faster on 4K 10-bit HEVC; skip for 8K where CPU nokey is faster than 6x CUDA init)
            let codec_low = meta.codec.as_deref().unwrap_or("").to_ascii_lowercase();
            let is_hw_codec = codec_low.contains("hevc")
                || codec_low.contains("h.265")
                || codec_low.contains("h.264")
                || codec_low.contains("avc");
            let w_px = meta.w.unwrap_or(0);
            let use_cuda = !using_proxy
                && is_hw_codec
                && (2560..=4608).contains(&w_px)
                && has_cuda_hwaccel(ff);

            match preview_mode {
                VideoPreviewMode::SingleFrame => {
                    let target_ss = if dur > 0.5 { Some(dur * 0.5) } else { None };
                    let img = grab_single_frame_fast(
                        decode_src,
                        ff,
                        if using_proxy { None } else { probed.main_stream_idx },
                        target_ss,
                        probed.is_intra,
                        thumb_width,
                        cancel,
                    )
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        grab_single_frame_fast(
                            path,
                            ff,
                            probed.main_stream_idx,
                            None,
                            true,
                            thumb_width,
                            cancel,
                        )
                    })
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        probed
                            .attached_pic_idx
                            .and_then(|att_idx| grab_attached_pic_ffmpeg(path, ff, att_idx, cancel))
                    });
                    if let Some(frame) = img {
                        return Ok((Some(resize_for_thumb(&frame, thumb_width)), 1, meta));
                    }
                }
                VideoPreviewMode::HoverScrub => {
                    let count = scrub_frames.clamp(2, 6) as usize;
                    if dur > 0.6 {
                        if using_proxy || probed.is_intra || dur >= 8.0 {
                            let dense_keyframes = using_proxy
                                || probed.is_intra
                                || (probed.keyframe_count > 0
                                    && (probed.keyframe_count as usize) >= count)
                                || (probed.keyframe_count == 0 && dur >= 12.0);
                            let ts: Vec<f64> =
                                even_fractions(count).into_iter().map(|f| dur * f).collect();
                            if let Some((stitched, n)) = grab_strip_ffmpeg_single_process(
                                decode_src,
                                ff,
                                &meta,
                                dense_keyframes,
                                use_cuda,
                                &ts,
                                thumb_width,
                                cancel,
                            ) {
                                return Ok((Some(stitched), n, meta));
                            }
                        } else {
                            // Short Long-GOP clip (< 8s): 1 linear pass, zero duplicate keyframes
                            if let Some((stitched, n)) = grab_strip_short_clip_single_pass(
                                decode_src,
                                ff,
                                dur,
                                count,
                                thumb_width,
                                cancel,
                            ) {
                                return Ok((Some(stitched), n, meta));
                            }
                        }
                    }

                    if is_cancelled(cancel) {
                        return Ok((None, 1, meta));
                    }

                    // Fallback single-frame if multi-frame path couldn't decode
                    if let Some(f) = grab_single_frame_fast(
                        decode_src,
                        ff,
                        if using_proxy { None } else { probed.main_stream_idx },
                        if dur > 0.5 { Some(dur * 0.5) } else { None },
                        true,
                        thumb_width,
                        cancel,
                    )
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        grab_single_frame_fast(
                            path,
                            ff,
                            probed.main_stream_idx,
                            None,
                            true,
                            thumb_width,
                            cancel,
                        )
                    })
                    .or_else(|| {
                        if is_cancelled(cancel) {
                            return None;
                        }
                        probed
                            .attached_pic_idx
                            .and_then(|att_idx| grab_attached_pic_ffmpeg(path, ff, att_idx, cancel))
                    }) {
                        return Ok((Some(resize_for_thumb(&f, thumb_width)), 1, meta));
                    }
                }
            }
        }
    }

    if is_cancelled(cancel) {
        return Ok((None, 1, meta));
    }

    // Fallback: Windows Shell Thumbnail / macOS QuickLook
    if let Some(shell_img) = extract_shell_thumbnail_cancellable(path, thumb_width.max(320), cancel) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    Ok((None, 1, meta))
}
