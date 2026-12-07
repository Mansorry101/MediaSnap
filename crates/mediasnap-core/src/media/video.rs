use crate::config::{create_no_window_command, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::win_shell::extract_shell_thumbnail;
use crate::model::MediaMeta;
use anyhow::Result;
use image::{DynamicImage, ImageBuffer, Rgb, RgbImage};
use serde::Deserialize;
use std::path::Path;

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
}

fn probe_video_detailed(path: &Path, ffprobe: Option<&Path>) -> VideoProbeResult {
    let empty = VideoProbeResult {
        meta: MediaMeta::default(),
        main_stream_idx: None,
        attached_pic_idx: None,
        is_linear_raw: false,
    };
    let Some(ffprobe_bin) = ffprobe else {
        return empty;
    };

    let output = create_no_window_command(ffprobe_bin)
        .args([
            "-v",
            "quiet",
            "-probesize",
            "32M",
            "-analyzeduration",
            "5M",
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
        // Identify attached_pic cover stream (e.g. DJI Inspire 3 / Ronin 4D embedded 1080p JPEG)
        for s in &streams {
            if s.codec_type.as_deref() == Some("video")
                && s.disposition.as_ref().and_then(|d| d.attached_pic) == Some(1)
            {
                attached_pic_idx = s.index;
                break;
            }
        }

        // Select the primary video stream (excluding attached_pic)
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

/// Develop a linear 16-bit RGB image decoded from Bayer ProRes RAW into balanced sRGB 8-bit:
/// 1) Per-channel black level subtraction (removes milky shadow pedestal)
/// 2) Trimmed Gray-World white balance in linear light (eliminates raw Bayer green cast)
/// 3) Highlight-safe auto-exposure gain + gentle filmic rolloff + exact sRGB gamma curve
/// 4) Subtle +18% vibrance to compensate for un-matrixed sensor RGB primaries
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

    // Clamp WB multipliers to realistic camera sensor ranges
    let wr = (mg / mr).clamp(0.70, 3.20);
    let wg = 1.0_f64;
    let wb = (mg / mb).clamp(0.70, 3.20);

    // Compute balanced linear luminance distribution for exposure gain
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
        // Soft filmic highlight rolloff before sRGB OETF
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

/// Dedicated high-quality linear 16-bit frame extractor for ProRes RAW / Bayer video streams.
fn grab_prores_raw_frame_ffmpeg(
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

fn grab_single_frame_ffmpeg(
    path: &Path,
    ffmpeg: &Path,
    stream_idx: Option<usize>,
    seek_secs: Option<f64>,
    width: u32,
) -> Option<DynamicImage> {
    let mut cmd = create_no_window_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if let Some(ss) = seek_secs {
        if ss > 0.05 {
            cmd.args(["-ss", &format!("{:.3}", ss)]);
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

    let out = cmd.output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&out.stdout).ok()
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
        let grab_frame = |ss: Option<f64>| -> Option<DynamicImage> {
            if probed.is_linear_raw {
                grab_prores_raw_frame_ffmpeg(path, ff, probed.main_stream_idx, ss, thumb_width)
            } else {
                grab_single_frame_ffmpeg(path, ff, probed.main_stream_idx, ss, thumb_width)
            }
        };

        match preview_mode {
            VideoPreviewMode::SingleFrame => {
                // For SingleFrame on linear ProRes RAW that embeds a camera-graded attached_pic (e.g. DJI Inspire 3),
                // prefer direct RAW develop or attached_pic fallback (both sharp & accurate).
                let target_ss = if dur > 2.0 { Some(dur * 0.15) } else { None };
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
                if dur > 1.2 {
                    for i in 0..count {
                        let frac = 0.08 + (0.82 * (i as f64 / (count - 1) as f64));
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

    // Fallback: Windows Shell Thumbnail / macOS QuickLook (handles BRAW, proprietary codecs)
    if let Some(shell_img) = extract_shell_thumbnail(path, thumb_width.max(320)) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    Ok((None, 1, meta))
}
