use std::path::{Path, PathBuf};

/// 3-tier R3D SDK decode resolution presets:
/// - Fast (0): 1/16 resolution (fastest; ~512px for 8K clips)
/// - Balanced (1): 1/8 resolution (recommended default; ~1024px for 8K / ~512px for 4K)
/// - High (2): 1/4 resolution (highest thumbnail sharpness)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum R3dQuality {
    Fast = 0,
    Balanced = 1,
    High = 2,
}

#[derive(Debug, Clone)]
pub struct R3dDecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct R3dClipData {
    pub orig_width: u32,
    pub orig_height: u32,
    pub frame_count: u64,
    pub fps: f64,
    pub duration_sec: f64,
    pub camera: Option<String>,
    pub sensor: Option<String>,
    pub redcode: Option<String>,
    pub lens: Option<String>,
    pub iso: u32,
    pub kelvin: u32,
    pub has_rmd: bool,
    pub frames: Vec<R3dDecodedFrame>,
}

#[derive(Debug, Clone)]
pub struct R3dSdkInfo {
    pub compiled_in: bool,
    pub initialized: bool,
    pub version: Option<String>,
    pub lib_dir: Option<String>,
}

#[cfg(has_r3d_sdk)]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int};
    use std::sync::OnceLock;

    #[repr(C)]
    struct MsR3dFrame {
        width: u32,
        height: u32,
        rgb_data: *mut u8,
        rgb_len: usize,
    }

    #[repr(C)]
    struct MsR3dClipResult {
        status: c_int,
        orig_width: u32,
        orig_height: u32,
        frame_count: u64,
        fps: f64,
        duration_sec: f64,
        camera: [c_char; 128],
        sensor: [c_char; 128],
        redcode: [c_char; 128],
        lens: [c_char; 128],
        iso: u32,
        kelvin: u32,
        has_rmd: c_int,
        frames: *mut MsR3dFrame,
        decoded_frames: usize,
    }

    extern "C" {
        fn ms_r3d_init(lib_dir_utf8: *const c_char) -> c_int;
        fn ms_r3d_version() -> *const c_char;
        fn ms_r3d_decode_clip(
            path_utf8: *const c_char,
            quality_tier: c_int,
            max_frames: c_int,
            out: *mut MsR3dClipResult,
        ) -> c_int;
        fn ms_r3d_free_result(res: *mut MsR3dClipResult);
    }

    static SDK_STATE: OnceLock<R3dSdkInfo> = OnceLock::new();

    fn cbuf_to_opt(buf: &[c_char]) -> Option<String> {
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    fn runtime_lib_filename() -> &'static str {
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            "REDR3D-x64.dll"
        }
        #[cfg(all(windows, target_arch = "aarch64"))]
        {
            "REDR3D-a64.dll"
        }
        #[cfg(target_os = "macos")]
        {
            "REDR3D.dylib"
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            "REDR3D-x64.so"
        }
    }

    fn candidate_lib_dirs(extra_dirs: &[PathBuf]) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for d in extra_dirs {
            dirs.push(d.clone());
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                dirs.push(dir.join("bin"));
                dirs.push(dir.to_path_buf());
                if let Some(contents) = dir.parent() {
                    dirs.push(contents.join("Resources").join("bin"));
                }
            }
        }
        // User-managed decoder bin directory
        #[cfg(windows)]
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("MediaSnap").join("bin"));
        }
        #[cfg(not(windows))]
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(home).join(".local").join("share").join("MediaSnap").join("bin"));
        }
        // Dev fallback inside workspace third_party/R3DSDK*/Redistributable/{win|mac|linux}
        let manifest_third_party = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("third_party");
        if let Ok(entries) = std::fs::read_dir(&manifest_third_party) {
            let sub = if cfg!(windows) {
                "win"
            } else if cfg!(target_os = "macos") {
                "mac"
            } else {
                "linux"
            };
            for e in entries.flatten() {
                let p = e.path().join("Redistributable").join(sub);
                if p.is_dir() {
                    dirs.push(p);
                }
            }
        }
        dirs
    }

    pub fn init_or_get(extra_dirs: &[PathBuf]) -> &'static R3dSdkInfo {
        SDK_STATE.get_or_init(|| {
            let lib_name = runtime_lib_filename();
            for dir in candidate_lib_dirs(extra_dirs) {
                if !dir.join(lib_name).is_file() {
                    continue;
                }
                let dir_str = dir.to_string_lossy().to_string();
                let Ok(c_dir) = CString::new(dir_str.as_str()) else {
                    continue;
                };
                let status = unsafe { ms_r3d_init(c_dir.as_ptr()) };
                let ver_ptr = unsafe { ms_r3d_version() };
                let version = if !ver_ptr.is_null() {
                    let s = unsafe { CStr::from_ptr(ver_ptr) }
                        .to_string_lossy()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if s.is_empty() { None } else { Some(s) }
                } else {
                    None
                };

                if status == 0 {
                    return R3dSdkInfo {
                        compiled_in: true,
                        initialized: true,
                        version,
                        lib_dir: Some(dir_str),
                    };
                }
            }

            R3dSdkInfo {
                compiled_in: true,
                initialized: false,
                version: None,
                lib_dir: None,
            }
        })
    }

    pub fn decode_clip(
        path: &Path,
        quality: R3dQuality,
        max_frames: u8,
        extra_dirs: &[PathBuf],
    ) -> Result<R3dClipData, String> {
        let info = init_or_get(extra_dirs);
        if !info.initialized {
            return Err("R3D SDK runtime library not loaded".to_string());
        }

        // Strip Windows verbatim prefix `\\?\` if present so R3DSDK opens cleanly
        let raw_str = path.to_string_lossy().to_string();
        let clean = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
        let c_path = CString::new(clean).map_err(|e| format!("invalid path: {e}"))?;

        let mut res: MsR3dClipResult = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            ms_r3d_decode_clip(
                c_path.as_ptr(),
                quality as c_int,
                max_frames.clamp(1, 8) as c_int,
                &mut res,
            )
        };

        if rc != 0 {
            unsafe { ms_r3d_free_result(&mut res) };
            return Err(format!("R3D SDK decode failed (code {rc})"));
        }

        let mut frames = Vec::with_capacity(res.decoded_frames);
        if !res.frames.is_null() && res.decoded_frames > 0 {
            let slice = unsafe { std::slice::from_raw_parts(res.frames, res.decoded_frames) };
            for fr in slice {
                if !fr.rgb_data.is_null() && fr.rgb_len > 0 {
                    let bytes = unsafe { std::slice::from_raw_parts(fr.rgb_data, fr.rgb_len) };
                    frames.push(R3dDecodedFrame {
                        width: fr.width,
                        height: fr.height,
                        rgb: bytes.to_vec(),
                    });
                }
            }
        }

        let clip = R3dClipData {
            orig_width: res.orig_width,
            orig_height: res.orig_height,
            frame_count: res.frame_count,
            fps: res.fps,
            duration_sec: res.duration_sec,
            camera: cbuf_to_opt(&res.camera),
            sensor: cbuf_to_opt(&res.sensor),
            redcode: cbuf_to_opt(&res.redcode),
            lens: cbuf_to_opt(&res.lens),
            iso: res.iso,
            kelvin: res.kelvin,
            has_rmd: res.has_rmd != 0,
            frames,
        };

        unsafe { ms_r3d_free_result(&mut res) };
        Ok(clip)
    }
}

#[cfg(not(has_r3d_sdk))]
mod imp {
    use super::*;
    use std::sync::OnceLock;

    static FALLBACK_STATE: OnceLock<R3dSdkInfo> = OnceLock::new();

    pub fn init_or_get(_extra_dirs: &[PathBuf]) -> &'static R3dSdkInfo {
        FALLBACK_STATE.get_or_init(|| R3dSdkInfo {
            compiled_in: false,
            initialized: false,
            version: None,
            lib_dir: None,
        })
    }

    pub fn decode_clip(
        _path: &Path,
        _quality: R3dQuality,
        _max_frames: u8,
        _extra_dirs: &[PathBuf],
    ) -> Result<R3dClipData, String> {
        Err("R3D SDK was not compiled into this build".to_string())
    }
}

pub fn sdk_status(extra_dirs: &[PathBuf]) -> R3dSdkInfo {
    imp::init_or_get(extra_dirs).clone()
}

pub fn decode_r3d_clip(
    path: &Path,
    quality: R3dQuality,
    max_frames: u8,
    extra_dirs: &[PathBuf],
) -> Result<R3dClipData, String> {
    imp::decode_clip(path, quality, max_frames, extra_dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_r3d_sdk_init() {
        let st = sdk_status(&[]);
        println!("R3D SDK status: {:?}", st);
        if st.compiled_in {
            assert!(
                st.initialized,
                "R3D SDK compiled in but failed to load runtime REDR3D library"
            );
            assert!(st.version.is_some(), "expected SDK version string");
        }
    }
}
