use crate::media::thumb::{apply_exif_orientation, apply_libraw_flip, read_jpeg_exif_orientation};
use crate::model::MediaMeta;
use anyhow::Result;
use image::{DynamicImage, RgbImage};
use mediasnap_libraw::{extract_raw, RawImageData, RawMetadata};
use std::path::Path;

pub fn decode_raw_photo(path: &Path, ext: &str) -> Result<(Option<DynamicImage>, MediaMeta)> {
    // Use LibRaw 0.22.3:
    // 1. First attempts instant embedded JPEG/bitmap thumbnail extraction (1-3ms for ARW/NEF/CR2/CR3/DNG)
    // 2. Automatically falls back to half-size fast LibRaw demosaicing for bare CinemaDNG / RAW frames
    let out = extract_raw(path, true, true).map_err(|e| anyhow::anyhow!(e))?;
    let meta = build_raw_meta(&out.meta, ext);

    let img = match out.image {
        RawImageData::Jpeg(bytes) => {
            let jpeg_ori = read_jpeg_exif_orientation(&bytes);
            let mut decoded = image::load_from_memory(&bytes)?;
            if let Some(ori) = jpeg_ori {
                decoded = apply_exif_orientation(decoded, ori);
            } else if out.meta.flip != 0 {
                // Only apply LibRaw flip when the embedded JPEG lacked its own EXIF orientation
                // and its dimensions appear unrotated relative to flip.
                decoded = apply_libraw_flip(decoded, out.meta.flip);
            }
            Some(decoded)
        }
        RawImageData::Rgb8 {
            width,
            height,
            data,
        } => {
            // Note: dcraw_make_mem_image already rotates RGB output according to flip.
            RgbImage::from_raw(width, height, data).map(DynamicImage::ImageRgb8)
        }
        RawImageData::None => None,
    };

    Ok((img, meta))
}

fn build_raw_meta(raw: &RawMetadata, ext: &str) -> MediaMeta {
    let codec = match ext.to_ascii_lowercase().as_str() {
        "arw" | "srf" | "sr2" => "Sony ARW RAW",
        "nef" | "nrw" => "Nikon NEF RAW",
        "cr2" => "Canon CR2 RAW",
        "cr3" => "Canon CR3 RAW",
        "dng" => "Adobe/Cinema DNG",
        "raf" => "Fujifilm RAF",
        "orf" => "Olympus ORF",
        "rw2" => "Panasonic RW2",
        "pef" => "Pentax PEF",
        "iiq" => "Phase One IIQ",
        "3fr" | "fff" => "Hasselblad RAW",
        _ => "Camera RAW",
    };

    let cam = match (&raw.make, &raw.model) {
        (Some(make), Some(model)) => {
            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                Some(model.clone())
            } else {
                Some(format!("{} {}", make, model))
            }
        }
        (None, Some(model)) => Some(model.clone()),
        (Some(make), None) => Some(make.clone()),
        (None, None) => None,
    };

    let mut exif_parts = Vec::new();
    if let Some(fl) = raw.focal_length {
        exif_parts.push(format!("{:.0}mm", fl));
    }
    if let Some(ap) = raw.aperture {
        exif_parts.push(format!("f/{:.1}", ap));
    }
    if let Some(sh) = raw.shutter {
        if sh >= 1.0 {
            exif_parts.push(format!("{:.1}s", sh));
        } else if sh > 0.0 {
            exif_parts.push(format!("1/{:.0}s", (1.0 / sh).round()));
        }
    }
    if let Some(iso) = raw.iso {
        exif_parts.push(format!("ISO {}", iso));
    }
    if let Some(ref lens) = raw.lens {
        if !lens.is_empty() && lens.len() <= 48 {
            exif_parts.push(lens.clone());
        }
    }

    // Account for 90-degree rotation in reported pixel dimensions
    let (w, h) = if raw.flip == 5 || raw.flip == 6 {
        (raw.height, raw.width)
    } else {
        (raw.width, raw.height)
    };

    MediaMeta {
        w: if w > 0 { Some(w) } else { None },
        h: if h > 0 { Some(h) } else { None },
        dur: None,
        fps: None,
        codec: Some(codec.to_string()),
        cam,
        exif: if exif_parts.is_empty() {
            None
        } else {
            Some(exif_parts.join(" · "))
        },
        note: None,
    }
}
