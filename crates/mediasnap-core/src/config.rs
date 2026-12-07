use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThumbStorageMode {
    /// Embed WebP thumbnails directly as Data URIs inside the single HTML file
    Embedded,
    /// Save WebP thumbnails into a sibling `<name>_thumbs/` folder
    ExternalFolder,
}

impl Default for ThumbStorageMode {
    fn default() -> Self {
        Self::Embedded
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoPreviewMode {
    /// Extract 1 representative frame per video (smallest & fastest)
    SingleFrame,
    /// Extract multiple frames stitched into a horizontal WebP strip for hover scrubbing
    HoverScrub,
}

impl Default for VideoPreviewMode {
    fn default() -> Self {
        Self::HoverScrub
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanConfig {
    pub root_path: PathBuf,
    pub output_html: PathBuf,
    pub title: Option<String>,
    pub include_hidden: bool,
    pub include_system: bool,
    pub link_files: bool,
    pub link_root: String,
    pub open_after_generate: bool,

    // Media & thumbnail options
    pub enable_thumbnails: bool,
    pub thumb_storage: ThumbStorageMode,
    pub thumb_width: u32,
    pub thumb_quality: f32,
    pub video_preview_mode: VideoPreviewMode,
    pub scrub_frames: u8,
    pub collapse_sequences: bool,
    pub enable_thumb_cache: bool,
    pub max_workers: Option<usize>,

    // Optional external tool overrides
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub redline_path: Option<PathBuf>,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            root_path: PathBuf::new(),
            output_html: PathBuf::from("snapshot.html"),
            title: None,
            include_hidden: false,
            include_system: false,
            link_files: true,
            link_root: String::new(),
            open_after_generate: true,
            enable_thumbnails: true,
            thumb_storage: ThumbStorageMode::Embedded,
            thumb_width: 320,
            thumb_quality: 72.0,
            video_preview_mode: VideoPreviewMode::HoverScrub,
            scrub_frames: 4,
            collapse_sequences: true,
            enable_thumb_cache: true,
            max_workers: None,
            ffmpeg_path: None,
            ffprobe_path: None,
            redline_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecoderStatus {
    pub libraw_version: String,
    pub ffmpeg_path: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub prores_raw_supported: bool,
    pub ffprobe_path: Option<String>,
    pub redline_path: Option<String>,
    pub windows_shell_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    Scanning,
    Decoding,
    Generating,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    pub dirs_scanned: usize,
    pub files_scanned: usize,
    pub media_total: usize,
    pub media_done: usize,
    pub cache_hits: usize,
    pub current_item: String,
    pub latest_thumb: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSummary {
    pub output_html: String,
    pub thumbs_dir: Option<String>,
    #[serde(default)]
    pub auto_spilled: bool,
    #[serde(default)]
    pub share_zip: Option<String>,
    pub total_dirs: usize,
    pub total_files: usize,
    pub total_sequences: usize,
    pub total_size: u64,
    pub thumbs_generated: usize,
    pub cache_hits: usize,
    pub output_bytes: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub path: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

pub fn create_no_window_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn find_executable(override_path: Option<&Path>, names: &[&str], extra_paths: &[PathBuf]) -> Option<PathBuf> {
    if let Some(p) = override_path {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }

    // 1. Check executable's own directory, `bin/` subfolder (Windows portable),
    // and macOS `.app/Contents/Resources/bin/` bundle directory
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in names {
                let direct = dir.join(name);
                if direct.is_file() {
                    return Some(direct);
                }
                let in_bin = dir.join("bin").join(name);
                if in_bin.is_file() {
                    return Some(in_bin);
                }
                // macOS MediaSnap.app/Contents/MacOS/<exe> -> ../Resources/bin/<name>
                if let Some(contents_dir) = dir.parent() {
                    let mac_res = contents_dir.join("Resources").join("bin").join(name);
                    if mac_res.is_file() {
                        return Some(mac_res);
                    }
                }
            }
        }
    }

    // 2. Check extra well-known install directories
    for path in extra_paths {
        if path.is_file() {
            return Some(path.clone());
        }
    }

    // 3. Check PATH (and refresh from Windows registry if needed)
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    // 4. Windows WinGet Links fallback
    #[cfg(windows)]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let winget_links = PathBuf::from(&local_app_data)
            .join("Microsoft")
            .join("WinGet")
            .join("Links");
        for name in names {
            let candidate = winget_links.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn resolve_ffmpeg(override_path: Option<&Path>) -> Option<PathBuf> {
    let extras = vec![
        PathBuf::from("/opt/homebrew/bin/ffmpeg"),
        PathBuf::from("/usr/local/bin/ffmpeg"),
    ];
    find_executable(override_path, &["ffmpeg.exe", "ffmpeg"], &extras)
}

pub fn resolve_ffprobe(override_path: Option<&Path>, ffmpeg: Option<&Path>) -> Option<PathBuf> {
    let mut extras = vec![
        PathBuf::from("/opt/homebrew/bin/ffprobe"),
        PathBuf::from("/usr/local/bin/ffprobe"),
    ];
    if let Some(ff) = ffmpeg {
        if let Some(dir) = ff.parent() {
            extras.insert(0, dir.join("ffprobe.exe"));
            extras.insert(1, dir.join("ffprobe"));
        }
    }
    find_executable(override_path, &["ffprobe.exe", "ffprobe"], &extras)
}

pub fn resolve_redline(override_path: Option<&Path>) -> Option<PathBuf> {
    let extras = vec![
        PathBuf::from(r"C:\Program Files\REDCINE-X PRO 64-bit\REDline.exe"),
        PathBuf::from(r"C:\Program Files\RED\REDCINE-X PRO\REDline.exe"),
        PathBuf::from(r"C:\Program Files\REDCINE-X PRO\REDline.exe"),
        PathBuf::from("/Applications/REDCINE-X PRO/REDCINE-X PRO.app/Contents/MacOS/REDline"),
        PathBuf::from("/usr/local/bin/REDline"),
        PathBuf::from("/opt/homebrew/bin/REDline"),
    ];
    find_executable(override_path, &["REDline.exe", "REDline"], &extras)
}

pub fn detect_decoders(
    ffmpeg_override: Option<&Path>,
    ffprobe_override: Option<&Path>,
    redline_override: Option<&Path>,
) -> DecoderStatus {
    let ffmpeg = resolve_ffmpeg(ffmpeg_override);
    let ffprobe = resolve_ffprobe(ffprobe_override, ffmpeg.as_deref());
    let redline = resolve_redline(redline_override);

    let mut ffmpeg_version = None;
    let mut prores_raw_supported = false;

    if let Some(ref ff) = ffmpeg {
        if let Ok(out) = create_no_window_command(ff).arg("-version").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(first_line) = text.lines().next() {
                ffmpeg_version = Some(first_line.trim().to_string());
            }
        }
        if let Ok(out) = create_no_window_command(ff)
            .args(["-hide_banner", "-decoders"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            prores_raw_supported = text.contains("prores_raw");
        }
    }

    DecoderStatus {
        libraw_version: mediasnap_libraw::version().to_string(),
        ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().to_string()),
        ffmpeg_version,
        prores_raw_supported,
        ffprobe_path: ffprobe.map(|p| p.to_string_lossy().to_string()),
        redline_path: redline.map(|p| p.to_string_lossy().to_string()),
        windows_shell_available: cfg!(windows),
    }
}
