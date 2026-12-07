use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::path::Path;

#[repr(C)]
struct MsLibRawResult {
    status: i32,
    kind: i32,
    img_width: u32,
    img_height: u32,
    data: *mut u8,
    data_len: usize,

    raw_width: u32,
    raw_height: u32,
    flip: i32,
    iso_speed: f32,
    shutter: f32,
    aperture: f32,
    focal_len: f32,
    timestamp: i64,
    make: [c_char; 64],
    model: [c_char; 64],
    lens: [c_char; 128],
}

impl Default for MsLibRawResult {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

extern "C" {
    #[cfg(windows)]
    fn ms_libraw_extract_w(
        wpath: *const u16,
        prefer_thumb: c_int,
        allow_demosaic: c_int,
        out: *mut MsLibRawResult,
    ) -> c_int;

    #[cfg(not(windows))]
    fn ms_libraw_extract_utf8(
        path: *const c_char,
        prefer_thumb: c_int,
        allow_demosaic: c_int,
        out: *mut MsLibRawResult,
    ) -> c_int;

    fn ms_libraw_free(out: *mut MsLibRawResult);
    fn ms_libraw_version() -> *const c_char;
}

#[derive(Debug, Clone)]
pub enum RawImageData {
    None,
    Jpeg(Vec<u8>),
    Rgb8 {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct RawMetadata {
    pub width: u32,
    pub height: u32,
    pub flip: i32,
    pub iso: Option<u32>,
    pub shutter: Option<f32>,
    pub aperture: Option<f32>,
    pub focal_length: Option<f32>,
    pub timestamp: Option<i64>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LibRawOutput {
    pub image: RawImageData,
    pub meta: RawMetadata,
}

pub fn version() -> &'static str {
    unsafe {
        let p = ms_libraw_version();
        if p.is_null() {
            "unknown"
        } else {
            CStr::from_ptr(p).to_str().unwrap_or("unknown")
        }
    }
}

fn cstr_opt(buf: &[c_char]) -> Option<String> {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    let s = String::from_utf8_lossy(&bytes).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Extract embedded thumbnail or half-size demosaiced RGB8 via LibRaw 0.22.3.
/// Supports Windows Unicode paths (Chinese/Japanese/spaces) natively.
pub fn extract_raw(
    path: &Path,
    prefer_thumb: bool,
    allow_demosaic: bool,
) -> Result<LibRawOutput, String> {
    let mut raw_res = MsLibRawResult::default();

    let rc = {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                ms_libraw_extract_w(
                    wide.as_ptr(),
                    prefer_thumb as c_int,
                    allow_demosaic as c_int,
                    &mut raw_res,
                )
            }
        }
        #[cfg(not(windows))]
        {
            use std::ffi::CString;
            let cpath = CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| "Invalid path bytes".to_string())?;
            unsafe {
                ms_libraw_extract_utf8(
                    cpath.as_ptr(),
                    prefer_thumb as c_int,
                    allow_demosaic as c_int,
                    &mut raw_res,
                )
            }
        }
    };

    if rc != 0 {
        unsafe { ms_libraw_free(&mut raw_res) };
        return Err(format!("LibRaw error code: {}", rc));
    }

    let image = if !raw_res.data.is_null() && raw_res.data_len > 0 {
        let slice = unsafe { std::slice::from_raw_parts(raw_res.data, raw_res.data_len) };
        let vec = slice.to_vec();
        match raw_res.kind {
            1 => RawImageData::Jpeg(vec),
            2 => RawImageData::Rgb8 {
                width: raw_res.img_width,
                height: raw_res.img_height,
                data: vec,
            },
            _ => RawImageData::None,
        }
    } else {
        RawImageData::None
    };

    let meta = RawMetadata {
        width: raw_res.raw_width,
        height: raw_res.raw_height,
        flip: raw_res.flip,
        iso: if raw_res.iso_speed > 0.0 {
            Some(raw_res.iso_speed.round() as u32)
        } else {
            None
        },
        shutter: if raw_res.shutter > 0.0 {
            Some(raw_res.shutter)
        } else {
            None
        },
        aperture: if raw_res.aperture > 0.0 {
            Some(raw_res.aperture)
        } else {
            None
        },
        focal_length: if raw_res.focal_len > 0.0 {
            Some(raw_res.focal_len)
        } else {
            None
        },
        timestamp: if raw_res.timestamp > 0 {
            Some(raw_res.timestamp)
        } else {
            None
        },
        make: cstr_opt(&raw_res.make),
        model: cstr_opt(&raw_res.model),
        lens: cstr_opt(&raw_res.lens),
    };

    unsafe { ms_libraw_free(&mut raw_res) };

    Ok(LibRawOutput { image, meta })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_libraw_linked_version() {
        let v = version();
        assert!(v.starts_with("0.22"), "Unexpected LibRaw version: {}", v);
    }
}
