use crate::config::{create_no_window_command, VideoPreviewMode};
use crate::media::thumb::{resize_for_thumb, stitch_scrub_strip};
use crate::media::win_shell::extract_shell_thumbnail;
use crate::model::MediaMeta;
use anyhow::Result;
use image::DynamicImage;
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    streams: Option<Vec<FfprobeStream>>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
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
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    tags: Option<serde_json::Value>,
}

pub fn probe_video(path: &Path, ffprobe: Option<&Path>) -> MediaMeta {
    let Some(ffprobe_bin) = ffprobe else {
        return MediaMeta::default();
    };

    let output = create_no_window_command(ffprobe_bin)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output();

    let Ok(out) = output else {
        return MediaMeta::default();
    };
    if !out.status.success() {
        return MediaMeta::default();
    }

    let Ok(parsed) = serde_json::from_slice::<FfprobeOutput>(&out.stdout) else {
        return MediaMeta::default();
    };

    let mut meta = MediaMeta::default();

    if let Some(ref fmt) = parsed.format {
        if let Some(ref d) = fmt.duration {
            if let Ok(sec) = d.parse::<f64>() {
                if sec.is_finite() && sec > 0.0 {
                    meta.dur = Some((sec * 100.0).round() / 100.0);
                }
            }
        }
        if let Some(ref tags) = fmt.tags {
            let model = tags
                .get("com.apple.quicktime.model")
                .or_else(|| tags.get("model"))
                .or_else(|| tags.get("camera_model"))
                .and_then(|v| v.as_str());
            if let Some(m) = model {
                meta.cam = Some(m.trim().to_string());
            }
        }
    }

    if let Some(streams) = parsed.streams {
        if let Some(vs) = streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video"))
        {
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
            meta.codec = Some(format_codec_label(
                vs.codec_name.as_deref(),
                vs.codec_tag_string.as_deref(),
                vs.profile.as_deref(),
                vs.pix_fmt.as_deref(),
            ));
        }
    }

    meta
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

fn grab_single_frame_ffmpeg(
    path: &Path,
    ffmpeg: &Path,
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
    cmd.args([
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-vf",
        &format!("scale='min({},iw)':-2:flags=fast_bilinear", width),
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "-q:v",
        "4",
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
    let meta = probe_video(path, ffprobe);
    let dur = meta.dur.unwrap_or(0.0);

    if let Some(ff) = ffmpeg {
        match preview_mode {
            VideoPreviewMode::SingleFrame => {
                let target_ss = if dur > 2.0 { Some(dur * 0.15) } else { None };
                let img = grab_single_frame_ffmpeg(path, ff, target_ss, thumb_width)
                    .or_else(|| grab_single_frame_ffmpeg(path, ff, None, thumb_width));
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
                        if let Some(f) = grab_single_frame_ffmpeg(path, ff, Some(ss), thumb_width) {
                            frames.push(f);
                        }
                    }
                }
                if frames.is_empty() {
                    if let Some(f) = grab_single_frame_ffmpeg(path, ff, None, thumb_width) {
                        frames.push(f);
                    }
                }
                if let Some((stitched, n)) = stitch_scrub_strip(&frames, thumb_width) {
                    return Ok((Some(stitched), n, meta));
                }
            }
        }
    }

    // Fallback: Windows Shell Thumbnail (handles BRAW, proprietary MOV/ProRes RAW codecs if installed)
    if let Some(shell_img) = extract_shell_thumbnail(path, thumb_width.max(320)) {
        return Ok((Some(resize_for_thumb(&shell_img, thumb_width)), 1, meta));
    }

    Ok((None, 1, meta))
}
