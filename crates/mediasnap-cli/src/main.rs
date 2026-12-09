use anyhow::{Context, Result};
use clap::Parser;
use mediasnap_core::config::{
    detect_decoders, DiskScheduleMode, R3dDecodeQuality, ScanConfig, ScanPhase, SimilarityMode,
    ThumbStorageMode, VideoPreviewMode,
};
use mediasnap_core::run_snapshot;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(
    name = "mediasnap",
    version,
    about = "High-performance media directory snapshot generator (Snap2HTML successor with RAW/Video thumbnails)"
)]
struct Args {
    /// Root folder to snapshot
    #[arg(short = 'p', long = "path")]
    path: Option<PathBuf>,

    /// Output HTML file path
    #[arg(short = 'o', long = "outfile")]
    outfile: Option<PathBuf>,

    /// Page title (defaults to "Snapshot of <path>")
    #[arg(short = 't', long = "title")]
    title: Option<String>,

    /// Link root path (e.g. "E:\\" or "http://example.com/")
    #[arg(short = 'l', long = "link")]
    link: Option<String>,

    /// Disable file linking
    #[arg(long = "no-link")]
    no_link: bool,

    /// Include hidden files and folders
    #[arg(long = "hidden")]
    hidden: bool,

    /// Include Windows system files and folders
    #[arg(long = "system")]
    system: bool,

    /// Disable thumbnail generation (directory structure only)
    #[arg(long = "no-thumbs")]
    no_thumbs: bool,

    /// Thumbnail storage mode: embedded (single HTML) or external (sibling folder)
    #[arg(long = "thumb-mode", default_value = "embedded")]
    thumb_mode: String,

    /// Thumbnail width in pixels
    #[arg(long = "thumb-width", default_value_t = 320)]
    thumb_width: u32,

    /// WebP thumbnail quality (25..98)
    #[arg(long = "thumb-quality", default_value_t = 72.0)]
    thumb_quality: f32,

    /// Video preview mode: scrub (multi-frame hover strip) or single (1 cover frame)
    #[arg(long = "video-mode", default_value = "scrub")]
    video_mode: String,

    /// Number of frames in hover scrub strip (2..6)
    #[arg(long = "scrub-frames", default_value_t = 4)]
    scrub_frames: u8,

    /// Do not collapse CinemaDNG/EXR/DPX image sequences or R3D multi-part clips
    #[arg(long = "no-collapse-sequences")]
    no_collapse_sequences: bool,

    /// Disable incremental thumbnail disk cache
    #[arg(long = "no-cache")]
    no_cache: bool,

    /// Content-based duplicate & visual similarity mode: off (default), fast, strict
    #[arg(long = "similarity", default_value = "off")]
    similarity: String,

    /// R3D SDK decode resolution tier: fast (1/16), balanced (1/8), high (1/4)
    #[arg(long = "r3d-quality", default_value = "balanced")]
    r3d_quality: String,

    /// Disk I/O scheduler: auto (default), hdd (sequential 2 workers), ssd (high concurrency)
    #[arg(long = "disk", default_value = "auto")]
    disk: String,

    /// Per-directory continuous numbered image threshold for sampled thumbnail decoding (default 200; 0 = decode all)
    #[arg(long = "seq-threshold", default_value_t = 200)]
    seq_threshold: usize,

    /// Custom FFmpeg executable path
    #[arg(long = "ffmpeg")]
    ffmpeg: Option<PathBuf>,

    /// Custom REDline executable path
    #[arg(long = "redline")]
    redline: Option<PathBuf>,

    /// Run silently without console output
    #[arg(long = "silent")]
    silent: bool,

    /// Detect available decoders (LibRaw, FFmpeg, ProRes RAW, REDline) and exit
    #[arg(long = "detect")]
    detect: bool,

    /// Handle mediasnap:// protocol URI (e.g. mediasnap://reveal?path=...)
    #[arg(long = "uri")]
    uri: Option<String>,
}

/// Preprocess legacy Snap2HTML CLI arguments like `-path:"E:\"` `-outfile:"out.html"` `-hidden` `-silent`
fn normalize_legacy_args() -> Vec<String> {
    let raw: Vec<String> = std::env::args().collect();
    let mut out = Vec::with_capacity(raw.len());
    if let Some(first) = raw.first() {
        out.push(first.clone());
    }
    for arg in raw.into_iter().skip(1) {
        if let Some(rest) = arg.strip_prefix("-path:") {
            out.push("--path".into());
            out.push(rest.trim_matches('"').to_string());
        } else if let Some(rest) = arg.strip_prefix("-outfile:") {
            out.push("--outfile".into());
            out.push(rest.trim_matches('"').to_string());
        } else if let Some(rest) = arg.strip_prefix("-link:") {
            out.push("--link".into());
            out.push(rest.trim_matches('"').to_string());
        } else if let Some(rest) = arg.strip_prefix("-title:") {
            out.push("--title".into());
            out.push(rest.trim_matches('"').to_string());
        } else if arg == "-hidden" {
            out.push("--hidden".into());
        } else if arg == "-system" {
            out.push("--system".into());
        } else if arg == "-silent" {
            out.push("--silent".into());
        } else if arg.starts_with("mediasnap://") {
            out.push("--uri".into());
            out.push(arg);
        } else {
            out.push(arg);
        }
    }
    out
}

fn handle_protocol_uri(uri: &str) -> Result<()> {
    let parsed_path = uri
        .split("path=")
        .nth(1)
        .map(|s| s.split('&').next().unwrap_or(s))
        .map(percent_decode)
        .context("Missing path query parameter in mediasnap:// URI")?;

    #[cfg(windows)]
    {
        use std::process::Command;
        let target = PathBuf::from(&parsed_path);
        if target.exists() {
            Command::new("explorer.exe")
                .arg(format!("/select,{}", parsed_path))
                .spawn()?;
        } else if let Some(parent) = target.parent() {
            if parent.exists() {
                Command::new("explorer.exe").arg(parent).spawn()?;
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        let target = PathBuf::from(&parsed_path);
        if target.exists() {
            Command::new("open").args(["-R", &parsed_path]).spawn()?;
        } else if let Some(parent) = target.parent() {
            if parent.exists() {
                Command::new("open").arg(parent).spawn()?;
            }
        }
    }
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn main() -> Result<()> {
    let args = Args::parse_from(normalize_legacy_args());

    if let Some(ref uri) = args.uri {
        return handle_protocol_uri(uri);
    }

    if args.detect {
        let status = detect_decoders(args.ffmpeg.as_deref(), None, args.redline.as_deref());
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }

    let root_path = args
        .path
        .context("Please specify a root directory with --path <DIR> (or -path:\"DIR\")")?;
    let output_html = args.outfile.unwrap_or_else(|| PathBuf::from("snapshot.html"));

    let thumb_storage = match args.thumb_mode.to_ascii_lowercase().as_str() {
        "external" | "folder" => ThumbStorageMode::ExternalFolder,
        _ => ThumbStorageMode::Embedded,
    };
    let video_preview_mode = match args.video_mode.to_ascii_lowercase().as_str() {
        "single" | "cover" => VideoPreviewMode::SingleFrame,
        _ => VideoPreviewMode::HoverScrub,
    };
    let similarity_mode = match args.similarity.to_ascii_lowercase().as_str() {
        "fast" | "on" | "true" => SimilarityMode::Fast,
        "strict" | "full" => SimilarityMode::Strict,
        _ => SimilarityMode::Off,
    };
    let r3d_quality = match args.r3d_quality.to_ascii_lowercase().as_str() {
        "fast" | "16" | "1/16" => R3dDecodeQuality::Fast,
        "high" | "4" | "1/4" => R3dDecodeQuality::High,
        _ => R3dDecodeQuality::Balanced,
    };
    let disk_schedule = match args.disk.to_ascii_lowercase().as_str() {
        "hdd" | "slow" => DiskScheduleMode::Hdd,
        "ssd" | "nvme" | "fast" => DiskScheduleMode::Ssd,
        _ => DiskScheduleMode::Auto,
    };

    let config = ScanConfig {
        root_path,
        output_html,
        title: args.title,
        include_hidden: args.hidden,
        include_system: args.system,
        link_files: !args.no_link,
        link_root: args.link.unwrap_or_default(),
        open_after_generate: false,
        enable_thumbnails: !args.no_thumbs,
        thumb_storage,
        thumb_width: args.thumb_width.clamp(120, 800),
        thumb_quality: args.thumb_quality,
        video_preview_mode,
        scrub_frames: args.scrub_frames.clamp(1, 6),
        collapse_sequences: !args.no_collapse_sequences,
        enable_thumb_cache: !args.no_cache,
        similarity_mode,
        r3d_quality,
        disk_schedule,
        seq_sample_threshold: args.seq_threshold,
        max_workers: None,
        ffmpeg_path: args.ffmpeg,
        ffprobe_path: None,
        redline_path: args.redline,
    };

    let silent = args.silent;
    let cancel = Arc::new(AtomicBool::new(false));
    let summary = run_snapshot(&config, cancel, |p| {
        if silent {
            return;
        }
        match p.phase {
            ScanPhase::Scanning => {
                print!(
                    "\r[Scan] {} dirs, {} files ({:.1}s)   ",
                    p.dirs_scanned,
                    p.files_scanned,
                    p.elapsed_ms as f64 / 1000.0
                );
                let _ = std::io::stdout().flush();
            }
            ScanPhase::Decoding => {
                print!(
                    "\r[Decode] {}/{} media (cache: {}) — {:.40}   ",
                    p.media_done, p.media_total, p.cache_hits, p.current_item
                );
                let _ = std::io::stdout().flush();
            }
            ScanPhase::Analyzing => {
                print!(
                    "\r[Analyze] {}/{} — {:.44}   ",
                    p.media_done, p.media_total, p.current_item
                );
                let _ = std::io::stdout().flush();
            }
            ScanPhase::Generating => {
                println!("\n[Generate] Writing HTML snapshot...");
            }
            _ => {}
        }
    })?;

    if !silent {
        println!(
            "Done in {:.2}s!\n  Output:  {} ({:.2} MB)\n  Entries: {} files across {} dirs ({} sequences)\n  Thumbs:  {} generated ({} from cache)",
            summary.elapsed_ms as f64 / 1000.0,
            summary.output_html,
            summary.output_bytes as f64 / (1024.0 * 1024.0),
            summary.total_files,
            summary.total_dirs,
            summary.total_sequences,
            summary.thumbs_generated,
            summary.cache_hits,
        );
        if summary.auto_spilled {
            if let Some(ref td) = summary.thumbs_dir {
                println!(
                    "  Notice:  Thumbnails exceeded 120 MB single-HTML safety limit; auto-spilled to {}",
                    td
                );
            }
            if let Some(ref zp) = summary.share_zip {
                println!("  Share:   Auto-packed shareable ZIP at {}", zp);
            }
        }
    }

    Ok(())
}
