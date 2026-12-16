use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimilarityMode {
    /// Disabled by default (zero extra hash/fingerprint overhead)
    Off,
    /// Fast content fingerprint: same-size head/mid/tail 64KB BLAKE3 + visual pHash
    Fast,
    /// Strict content fingerprint: full-file BLAKE3 verification on same-size collisions + visual pHash
    Strict,
}

impl Default for SimilarityMode {
    fn default() -> Self {
        Self::Off
    }
}

impl SimilarityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fast => "fast",
            Self::Strict => "strict",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum R3dDecodeQuality {
    /// 1/16 resolution (fastest)
    Fast,
    /// 1/8 resolution (balanced default)
    Balanced,
    /// 1/4 resolution (highest thumbnail detail)
    High,
}

impl Default for R3dDecodeQuality {
    fn default() -> Self {
        Self::Balanced
    }
}

impl R3dDecodeQuality {
    pub fn to_sdk(self) -> mediasnap_r3d::R3dQuality {
        match self {
            Self::Fast => mediasnap_r3d::R3dQuality::Fast,
            Self::Balanced => mediasnap_r3d::R3dQuality::Balanced,
            Self::High => mediasnap_r3d::R3dQuality::High,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskScheduleMode {
    /// Auto-detect mechanical HDD vs SSD for the scan root drive
    Auto,
    /// Spinning mechanical HDD (2-3 sequential workers to avoid actuator thrashing)
    Hdd,
    /// NVMe / SATA SSD (high concurrency 8-12 workers)
    Ssd,
}

impl Default for DiskScheduleMode {
    fn default() -> Self {
        Self::Auto
    }
}

fn default_seq_sample_threshold() -> usize {
    200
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
    #[serde(default)]
    pub similarity_mode: SimilarityMode,
    #[serde(default)]
    pub r3d_quality: R3dDecodeQuality,
    #[serde(default)]
    pub disk_schedule: DiskScheduleMode,
    /// Number of consecutive numbered image files (DNG/TIFF/EXR/DPX) in one directory
    /// above which MediaSnap samples representative thumbnails instead of decoding every single frame.
    /// Set to 0 to always decode every frame individually. Default: 200.
    #[serde(default = "default_seq_sample_threshold")]
    pub seq_sample_threshold: usize,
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
            similarity_mode: SimilarityMode::Off,
            r3d_quality: R3dDecodeQuality::Balanced,
            disk_schedule: DiskScheduleMode::Auto,
            seq_sample_threshold: default_seq_sample_threshold(),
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
    pub r3d_sdk_version: Option<String>,
    pub r3d_sdk_lib_dir: Option<String>,
    pub redline_path: Option<String>,
    pub windows_shell_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    Scanning,
    Decoding,
    Analyzing,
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

/// Detect whether `root` resides on a spinning mechanical HDD (`Some(true)` = HDD, `Some(false)` = SSD/NVMe, `None` = unknown).
pub fn detect_drive_is_hdd(root: &Path) -> Option<bool> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        // Extract drive letter `X:` from canonicalized or raw path
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let raw = canon.to_string_lossy();
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let bytes = clean.as_bytes();
        if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
            return None;
        }
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let vol_path = format!(r"\\.\{}:", drive);
        let wide: Vec<u16> = OsStr::new(&vol_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        #[repr(C)]
        struct StoragePropertyQuery {
            property_id: u32,
            query_type: u32,
            additional_parameters: [u8; 1],
        }
        #[repr(C)]
        struct DeviceSeekPenaltyDescriptor {
            version: u32,
            size: u32,
            incurs_seek_penalty: u8,
        }

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const OPEN_EXISTING: u32 = 3;
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
        const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
        const PROPERTY_STANDARD_QUERY: u32 = 0;

        extern "system" {
            fn CreateFileW(
                lp_file_name: *const u16,
                dw_desired_access: u32,
                dw_share_mode: u32,
                lp_security_attributes: *mut std::ffi::c_void,
                dw_creation_disposition: u32,
                dw_flags_and_attributes: u32,
                h_template_file: *mut std::ffi::c_void,
            ) -> isize;
            fn DeviceIoControl(
                h_device: isize,
                dw_io_control_code: u32,
                lp_in_buffer: *const std::ffi::c_void,
                n_in_buffer_size: u32,
                lp_out_buffer: *mut std::ffi::c_void,
                n_out_buffer_size: u32,
                lp_bytes_returned: *mut u32,
                lp_overlapped: *mut std::ffi::c_void,
            ) -> i32;
            fn CloseHandle(h_object: isize) -> i32;
        }

        unsafe {
            let handle = CreateFileW(
                wide.as_ptr(),
                0, // metadata-only access, requires no admin rights
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle == -1 || handle == 0 {
                return None;
            }
            let query = StoragePropertyQuery {
                property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
                query_type: PROPERTY_STANDARD_QUERY,
                additional_parameters: [0],
            };
            let mut desc = DeviceSeekPenaltyDescriptor {
                version: 0,
                size: 0,
                incurs_seek_penalty: 0,
            };
            let mut returned: u32 = 0;
            let ok = DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&query as *const StoragePropertyQuery).cast(),
                std::mem::size_of::<StoragePropertyQuery>() as u32,
                (&mut desc as *mut DeviceSeekPenaltyDescriptor).cast(),
                std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(handle);
            if ok != 0 && returned >= std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32 {
                return Some(desc.incurs_seek_penalty != 0);
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("/usr/sbin/diskutil");
        cmd.arg("info").arg(root);
        let out = run_command_output(&mut cmd, Duration::from_secs(5), None, true)?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.contains("Solid State:") {
                if line.contains("Yes") {
                    return Some(false);
                } else if line.contains("No") {
                    return Some(true);
                }
            }
        }
        None
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = root;
        None
    }
}

pub fn managed_bin_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("MediaSnap").join("bin")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".local").join("share"))
            .unwrap_or_else(std::env::temp_dir);
        base.join("MediaSnap").join("bin")
    }
}

#[allow(unused_mut)]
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

#[allow(unused_variables)]
pub fn run_command_output(
    cmd: &mut Command,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    capture_stdout: bool,
) -> Option<Output> {
    #[cfg(target_os = "macos")]
    {
        use std::io::Read;
        use std::process::Stdio;
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return None;
        }

        cmd.stdin(Stdio::null());
        cmd.stderr(Stdio::null());
        if capture_stdout {
            cmd.stdout(Stdio::piped());
        } else {
            cmd.stdout(Stdio::null());
        }

        let mut child = cmd.spawn().ok()?;
        let stdout_reader = if capture_stdout {
            child.stdout.take().map(|mut pipe| {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let _ = pipe.read_to_end(&mut buf);
                    buf
                })
            })
        } else {
            None
        };

        let deadline = Instant::now() + timeout;
        let mut poll_ms = 5u64;
        loop {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
                || Instant::now() >= deadline
            {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(handle) = stdout_reader {
                    let _ = handle.join();
                }
                return None;
            }

            match child.try_wait() {
                Ok(Some(status)) => {
                    let stdout = stdout_reader
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    return Some(Output {
                        status,
                        stdout,
                        stderr: Vec::new(),
                    });
                }
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(poll_ms));
                    poll_ms = (poll_ms * 2).min(25);
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(handle) = stdout_reader {
                        let _ = handle.join();
                    }
                    return None;
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        cmd.output().ok()
    }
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

    // 1.5 Check MediaSnap managed user-downloaded decoder directory
    let managed = managed_bin_dir();
    for name in names {
        let candidate = managed.join(name);
        if candidate.is_file() {
            return Some(candidate);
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
    let mut extras = vec![
        PathBuf::from(r"C:\Program Files\REDCINE-X PRO 64-bit\REDline.exe"),
        PathBuf::from(r"C:\Program Files\RED\REDCINE-X PRO\REDline.exe"),
        PathBuf::from(r"C:\Program Files\REDCINE-X PRO\REDline.exe"),
        PathBuf::from("/Applications/REDCINE-X PRO/REDCINE-X PRO.app/Contents/MacOS/REDline"),
        PathBuf::from("/usr/local/bin/REDline"),
        PathBuf::from("/opt/homebrew/bin/REDline"),
    ];
    // Dynamically scan Program Files / Applications for any versioned REDCINE-X PRO install directory
    #[cfg(windows)]
    if let Ok(entries) = std::fs::read_dir(r"C:\Program Files") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("redcine") || name == "red" {
                extras.push(e.path().join("REDline.exe"));
                extras.push(e.path().join("REDCINE-X PRO").join("REDline.exe"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(entries) = std::fs::read_dir("/Applications") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("redcine") {
                extras.push(e.path().join("Contents/MacOS/REDline"));
                extras.push(e.path().join("REDCINE-X PRO.app/Contents/MacOS/REDline"));
            }
        }
    }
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
        let mut ver_cmd = create_no_window_command(ff);
        ver_cmd.arg("-version");
        if let Some(out) = run_command_output(&mut ver_cmd, Duration::from_secs(8), None, true) {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(first_line) = text.lines().next() {
                ffmpeg_version = Some(first_line.trim().to_string());
            }
        }
        let mut dec_cmd = create_no_window_command(ff);
        dec_cmd.args(["-hide_banner", "-decoders"]);
        if let Some(out) = run_command_output(&mut dec_cmd, Duration::from_secs(8), None, true) {
            let text = String::from_utf8_lossy(&out.stdout);
            prores_raw_supported = text.contains("prores_raw");
        }
    }

    let r3d_sdk = mediasnap_r3d::sdk_status(&[]);

    DecoderStatus {
        libraw_version: mediasnap_libraw::version().to_string(),
        ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().to_string()),
        ffmpeg_version,
        prores_raw_supported,
        ffprobe_path: ffprobe.map(|p| p.to_string_lossy().to_string()),
        r3d_sdk_version: if r3d_sdk.initialized {
            r3d_sdk.version
        } else {
            None
        },
        r3d_sdk_lib_dir: r3d_sdk.lib_dir,
        redline_path: redline.map(|p| p.to_string_lossy().to_string()),
        windows_shell_available: cfg!(windows),
    }
}
