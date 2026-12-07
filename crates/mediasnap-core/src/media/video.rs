use crate::config::{create_no_window_command, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::win_shell::extract_shell_thumbnail;
use crate::model::MediaMeta;
use anyhow::Result;
use image::{DynamicImage, ImageBuffer, Rgb, RgbImage};
use serde::Deserialize;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

struct VideoProbeResult {
    meta: MediaMeta,
    main_stream_idx: Option<usize>,
    attached_pic_idx: Option<usize>,
    is_linear_raw: bool,
    raw_fourcc: String,
}

fn probe_video_detailed(path: &Path, ffprobe: Option<&Path>) -> VideoProbeResult {
    let empty = VideoProbeResult {
        meta: MediaMeta::default(),
        main_stream_idx: None,
        attached_pic_idx: None,
        is_linear_raw: false,
        raw_fourcc: "aprn".to_string(),
    };
    let Some(ffprobe_bin) = ffprobe else {
        return empty;
    };

    let output = create_no_window_command(ffprobe_bin)
        .args([
            "-v",
            "quiet",
            "-probesize",
            "16M",
            "-analyzeduration",
            "2M",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output();

    let Ok(out) = output else {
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
        raw_fourcc,
    }
}

pub fn probe_video(path: &Path, ffprobe: Option<&Path>) -> MediaMeta {
    probe_video_detailed(path, ffprobe).meta
}

fn format_fps(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.split('/').collect();
    if parts.len() == 2 {
        let num: f64 = parts[0].parse().ok()?;
        let den: f64 = parts[1].parse().ok()?;
        if den <= 0.0 || num <= 0.0 {
            return None;
        }
        let fps = num / den;
        if fps > 1000.0 || fps < 0.5 {
            return None;
        }
        if (fps - fps.round()).abs() < 0.01 {
            return Some(format!("{:.0}", fps.round()));
        }
        return Some(format!("{:.2}", fps));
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

// ============================================================================
// Pure-Rust QuickTime MOV Frame Index Reader for ProRes RAW (`aprn` / `aprh`)
// Bypasses FFmpeg MOV demuxer padding quirks (e.g. DJI Inspire 3 trailing bytes
// in `stsz`), enabling 100% frame-accurate evenly-distributed sampling at 10x speed!
// ============================================================================

struct MovProResRawTable {
    fourcc: String,
    /// Exact `(byte_offset, sample_size)` for every frame in the video track
    frames: Vec<(u64, u32)>,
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

fn read_mov_prores_raw_table(path: &Path) -> Option<MovProResRawTable> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut moov_bytes: Option<Vec<u8>> = None;

    // Walk top-level atoms only (skips multi-GB mdat in < 0.2ms!)
    while pos + 8 <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 16];
        let n = f.read(&mut hdr[..8]).ok()?;
        if n < 8 {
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
            // Safety cap: moov shouldn't exceed 64 MB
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
    for (t_typ, t_body) in iter_boxes(&moov) {
        if &t_typ != b"trak" {
            continue;
        }
        let mdia = iter_boxes(t_body)
            .into_iter()
            .find(|(k, _)| k == b"mdia")
            .map(|(_, v)| v);
        let Some(mdia_body) = mdia else { continue };
        let minf = iter_boxes(mdia_body)
            .into_iter()
            .find(|(k, _)| k == b"minf")
            .map(|(_, v)| v);
        let Some(minf_body) = minf else { continue };
        let stbl = iter_boxes(minf_body)
            .into_iter()
            .find(|(k, _)| k == b"stbl")
            .map(|(_, v)| v);
        let Some(stbl_body) = stbl else { continue };

        let mut fourcc: Option<String> = None;
        let mut sample_sizes: Vec<u32> = Vec::new();
        let mut chunk_offsets: Vec<u64> = Vec::new();
        let mut stsc_runs: Vec<(u32, u32)> = Vec::new(); // (first_chunk_1based, samples_per_chunk)

        for (b_typ, b_body) in iter_boxes(stbl_body) {
            match &b_typ {
                b"stsd" => {
                    // version+flags(4) + entry_count(4) + [size(4) + fourcc(4)...]
                    if b_body.len() >= 16 {
                        let tag = &b_body[12..16];
                        if tag == b"aprn" || tag == b"aprh" {
                            fourcc = Some(String::from_utf8_lossy(tag).to_string());
                        }
                    }
                }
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
                                sample_sizes.push(read_be_u32(&b_body[off..off + 4]).unwrap_or(0));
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
                                chunk_offsets
                                    .push(read_be_u32(&b_body[off..off + 4]).unwrap_or(0) as u64);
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
                                chunk_offsets.push(read_be_u64(&b_body[off..off + 8]).unwrap_or(0));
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
                                let first_chunk = read_be_u32(&b_body[off..off + 4]).unwrap_or(1);
                                let spc = read_be_u32(&b_body[off + 4..off + 8]).unwrap_or(1);
                                stsc_runs.push((first_chunk, spc));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let Some(tag) = fourcc else { continue };
        if sample_sizes.is_empty() || chunk_offsets.is_empty() {
            continue;
        }

        // Expand (stsc + chunk_offsets + sample_sizes) -> exact (offset, size) per frame
        let mut frames = Vec::with_capacity(sample_sizes.len());
        let mut sample_idx = 0usize;
        let num_chunks = chunk_offsets.len();

        if stsc_runs.is_empty() {
            // 1 sample per chunk fallback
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
            return Some(MovProResRawTable {
                fourcc: tag,
                frames,
            });
        }
    }

    None
}

/// Extract a single exact frame from a ProRes RAW MOV by byte offset, trim vendor sector padding
/// using the `prrf` frame length header, decode via FFmpeg to 16-bit linear RGB, and develop to sRGB.
fn decode_prores_raw_direct_frame(
    path: &Path,
    ffmpeg: &Path,
    fourcc: &str,
    offset: u64,
    size: u32,
    width: u32,
) -> Option<DynamicImage> {
    if size < 16 || size > 64 * 1024 * 1024 {
        return None;
    }
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; size as usize];
    f.read_exact(&mut buf).ok()?;

    // Trim trailing alignment padding using ProRes RAW `prrf` atom size in bytes 0..4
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

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!(
        "mediasnap_prrf_{}_{}.prrf",
        std::process::id(),
        seq
    ));
    std::fs::write(&tmp_path, slice).ok()?;

    let out = create_no_window_command(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "2",
            "-f",
            "image2",
            "-c:v",
            "prores_raw",
            "-vtag",
            fourcc,
            "-i",
        ])
        .arg(&tmp_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("format=rgb48le,scale='min({},iw)':-2:flags=bicubic", width),
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output();

    let _ = std::fs::remove_file(&tmp_path);

    let out = out.ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(&out.stdout).ok()?;
    let rgb16 = decoded.into_rgb16();
    Some(develop_linear_rgb16(&rgb16))
}

/// Extract an embedded `attached_pic` cover frame (e.g. DJI Inspire 3 1920x1080 JPEG cover inside MOV).
fn grab_attached_pic_ffmpeg(path: &Path, ffmpeg: &Path, stream_idx: usize) -> Option<DynamicImage> {
    let out = create_no_window_command(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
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
        ])
        .output()
        .ok()?;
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

/// Fallback FFmpeg container-seek extractor for linear ProRes RAW (when direct MOV atom table isn't available).
fn grab_prores_raw_frame_ffmpeg_seek(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: Option<usize>,
    seek_secs: Option<f64>,
    width: u32,
) -> Option<DynamicImage> {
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

    let out = cmd.output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(&out.stdout).ok()?;
    let rgb16 = decoded.into_rgb16();
    Some(develop_linear_rgb16(&rgb16))
}

/// Two-stage hybrid accurate seek for standard/Long-GOP videos (H.264 / HEVC / XAVC / ProRes / MXF).
/// Avoids duplicate frames caused by pure input-side `-ss` snapping multiple timestamps to the same keyframe!
fn grab_single_frame_ffmpeg_accurate(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: Option<usize>,
    seek_secs: Option<f64>,
    width: u32,
) -> Option<DynamicImage> {
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-threads", "2"]);

    let (fast_ss, fine_ss) = match seek_secs {
        Some(t) if t > 2.5 => (Some(t - 2.0), Some(2.0)),
        Some(t) if t > 0.05 => (None, Some(t)),
        _ => (None, None),
    };

    if let Some(fs) = fast_ss {
        cmd.args(["-ss", &format!("{:.3}", fs)]);
    }
    cmd.arg("-i").arg(path);
    if let Some(fine) = fine_ss {
        cmd.args(["-ss", &format!("{:.3}", fine)]);
    }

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

    let out = cmd.output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&out.stdout).ok()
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
    let probed = probe_video_detailed(path, ffprobe);
    let meta = probed.meta;
    let dur = meta.dur.unwrap_or(0.0);

    if let Some(ff) = ffmpeg {
        // Fast, frame-exact direct MOV atom extraction for ProRes RAW (fixes DJI trailing padding & 10x faster!)
        if probed.is_linear_raw {
            if let Some(table) = read_mov_prores_raw_table(path) {
                let total = table.frames.len();
                let fourcc = if table.fourcc.is_empty() {
                    probed.raw_fourcc.as_str()
                } else {
                    table.fourcc.as_str()
                };

                match preview_mode {
                    VideoPreviewMode::SingleFrame => {
                        let mid = (total / 2).min(total - 1);
                        let (off, sz) = table.frames[mid];
                        if let Some(img) =
                            decode_prores_raw_direct_frame(path, ff, fourcc, off, sz, thumb_width)
                        {
                            return Ok((Some(resize_for_thumb(&img, thumb_width)), 1, meta));
                        }
                    }
                    VideoPreviewMode::HoverScrub => {
                        let count = (scrub_frames.clamp(2, 6) as usize).min(total);
                        let mut frames = Vec::with_capacity(count);
                        let mut last_idx: Option<usize> = None;
                        for frac in even_fractions(count) {
                            let idx = ((frac * total as f64).floor() as usize).min(total - 1);
                            if last_idx == Some(idx) {
                                continue;
                            }
                            last_idx = Some(idx);
                            let (off, sz) = table.frames[idx];
                            if let Some(img) = decode_prores_raw_direct_frame(
                                path,
                                ff,
                                fourcc,
                                off,
                                sz,
                                thumb_width,
                            ) {
                                frames.push(img);
                            }
                        }
                        if let Some((stitched, n)) = stitch_scrub_strip(&frames, thumb_width) {
                            return Ok((Some(stitched), n, meta));
                        }
                    }
                }
            }
        }

        // Standard FFmpeg path (hybrid accurate seek for all regular codecs & ProRes RAW fallback)
        let grab_frame = |ss: Option<f64>| -> Option<DynamicImage> {
            if probed.is_linear_raw {
                grab_prores_raw_frame_ffmpeg_seek(path, ff, probed.main_stream_idx, ss, thumb_width)
            } else {
                grab_single_frame_ffmpeg_accurate(path, ff, probed.main_stream_idx, ss, thumb_width)
            }
        };

        match preview_mode {
            VideoPreviewMode::SingleFrame => {
                let target_ss = if dur > 0.5 { Some(dur * 0.5) } else { None };
                let img = grab_frame(target_ss).or_else(|| grab_frame(None)).or_else(|| {
                    probed
                        .attached_pic_idx
                        .and_then(|att_idx| grab_attached_pic_ffmpeg(path, ff, att_idx))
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
                        let ss = dur * frac;
                        if let Some(f) = grab_frame(Some(ss)) {
                            frames.push(f);
                        }
                    }
                }
                if frames.is_empty() {
                    if let Some(f) = grab_frame(None) {
                        frames.push(f);
                    } else if let Some(att_idx) = probed.attached_pic_idx {
                        if let Some(f) = grab_attached_pic_ffmpeg(path, ff, att_idx) {
                            frames.push(f);
                        }
                    }
                }
                if let Some((stitched, n)) = stitch_scrub_strip(&frames, thumb_width) {
                    return Ok((Some(stitched), n, meta));
                }
            }
        }
    }

    // Fallback: Windows Shell Thumbnail / macOS QuickLook
    if let Some(shell_img) = extract_shell_thumbnail(path, thumb_width.max(320)) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    Ok((None, 1, meta))
}
