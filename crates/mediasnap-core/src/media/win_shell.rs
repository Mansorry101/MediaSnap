use image::DynamicImage;
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub fn extract_shell_thumbnail(path: &Path, size: u32) -> Option<DynamicImage> {
    extract_shell_thumbnail_cancellable(path, size, None)
}

/// Extract Windows Explorer Shell thumbnail via `IShellItemImageFactory`.
/// Automatically leverages any installed Windows codec / Shell extension
/// (e.g., Blackmagic RAW, Apple ProRes RAW, RED Shell Extension, HEIF/HEVC, PSD).
#[cfg(windows)]
pub fn extract_shell_thumbnail_cancellable(
    path: &Path,
    size: u32,
    _cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        // Thread-local COM init (safe to call repeatedly; returns S_FALSE or RPC_E_CHANGED_MODE if already init)
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;

        let sz = SIZE {
            cx: size as i32,
            cy: size as i32,
        };

        let hbmp: HBITMAP = factory
            .GetImage(sz, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?;

        let result = hbitmap_to_image(hbmp);
        let _ = DeleteObject(hbmp);
        result
    }
}

#[cfg(windows)]
unsafe fn hbitmap_to_image(hbmp: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<DynamicImage> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS,
    };

    let mut bm = BITMAP::default();
    let got = GetObjectW(
        hbmp,
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut _),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }

    let w = bm.bmWidth as u32;
    let h = bm.bmHeight.unsigned_abs();
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let hdc = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return None;
    }

    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h,
        Some(bgra.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);

    if lines == 0 {
        return None;
    }

    // Convert BGRA -> RGB
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for chunk in bgra.chunks_exact(4) {
        rgb.push(chunk[2]); // R
        rgb.push(chunk[1]); // G
        rgb.push(chunk[0]); // B
    }

    image::RgbImage::from_raw(w, h, rgb).map(DynamicImage::ImageRgb8)
}

#[cfg(target_os = "macos")]
pub fn extract_shell_thumbnail_cancellable(
    path: &Path,
    size: u32,
    cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    use crate::config::run_command_output;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static MAC_THUMB_SEQ: AtomicU64 = AtomicU64::new(0);
    static QL_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let unique = blake3::hash(path.to_string_lossy().as_bytes()).to_hex();
    let pid = std::process::id();
    let ext_low = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // 1. Fast native macOS ImageIO path via `/usr/bin/sips` for still images (avoids qlmanage XPC hang)
    if matches!(
        ext_low.as_str(),
        "heic"
            | "heif"
            | "psd"
            | "tif"
            | "tiff"
            | "avif"
            | "jxl"
            | "jp2"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "bmp"
            | "gif"
            | "arw"
            | "cr2"
            | "cr3"
            | "nef"
            | "dng"
            | "raf"
            | "orf"
            | "rw2"
    ) {
        let seq = MAC_THUMB_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_dir = std::env::temp_dir().join(format!(
            "mediasnap_sips_{}_{}_{}",
            pid,
            seq,
            &unique[..12]
        ));
        if std::fs::create_dir_all(&tmp_dir).is_ok() {
            let _guard = TempDirGuard(tmp_dir.clone());
            let out_png = tmp_dir.join("thumb.png");
            let mut cmd = Command::new("/usr/bin/sips");
            cmd.args(["-Z", &size.to_string(), "-s", "format", "png"])
                .arg(path)
                .arg("--out")
                .arg(&out_png);
            if let Some(out) = run_command_output(&mut cmd, Duration::from_secs(5), cancel, false) {
                if out.status.success() {
                    if let Ok(img) = image::open(&out_png) {
                        return Some(img);
                    }
                }
            }
        }
    }

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    // 2. Serialized, timeout-protected `qlmanage -t` fallback for non-still / proprietary formats
    let _ql_guard = QL_LOCK.get_or_init(|| Mutex::new(())).lock().ok()?;
    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let seq = MAC_THUMB_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!(
        "mediasnap_ql_{}_{}_{}",
        pid,
        seq,
        &unique[..12]
    ));
    std::fs::create_dir_all(&tmp_dir).ok()?;
    let _guard = TempDirGuard(tmp_dir.clone());

    let mut cmd = Command::new("/usr/bin/qlmanage");
    cmd.args(["-t", "-s", &size.to_string(), "-o"])
        .arg(&tmp_dir)
        .arg(path);
    let status = run_command_output(&mut cmd, Duration::from_secs(6), cancel, false)?;

    if status.status.success() {
        if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.eq_ignore_ascii_case("png"))
                    .unwrap_or(false)
                {
                    if let Ok(img) = image::open(&p) {
                        return Some(img);
                    }
                }
            }
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn extract_shell_thumbnail_cancellable(
    _path: &Path,
    _size: u32,
    _cancel: Option<&AtomicBool>,
) -> Option<DynamicImage> {
    None
}
