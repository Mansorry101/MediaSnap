use crate::model::{FileEntry, FrameItem, MediaKind, MediaMeta, SequenceInfo};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};

/// Matches cinema/photo numbered image filenames like `A001_C001_000001` or `shot01.0042`
static IMAGE_SEQ_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.*?)(\d{3,8})$").unwrap());

/// Matches Windows/Lightroom batch-renamed numbered stills/timelapse frames like `ZTH03385 (1)` .. `ZTH03385 (630)`
static IMAGE_PAREN_SEQ_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.+?\s*\()(\d{1,7})\)$").unwrap());

/// Matches RED multi-segment R3D clip parts like `A001_C001_0101AB_001`
static R3D_PART_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.+)_(\d{3})$").unwrap());

fn is_sequence_candidate_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "dng" | "exr" | "dpx" | "cin" | "ari" | "arx" | "tif" | "tiff"
    )
}

struct PendingFrame {
    frame_num: u64,
    entry: FileEntry,
}

/// Prepare folder entries for HTML dynamic sequence toggling:
/// 1) Image sequence candidates (DNG/TIFF/EXR/DPX/etc.) are ALWAYS kept as individual `FileEntry` items
///    so the HTML viewer can dynamically toggle sequence folding ON/OFF without losing any files.
/// 2) When a single folder has a contiguous numbered run of `>= seq_sample_threshold` (default 200)
///    image frames (e.g., a 3,000-frame CinemaDNG shot), only `sample_count` evenly spaced representative
///    frames are decoded for thumbnails (`skip_thumb = true` on the rest) to keep large-drive scans blazing fast.
/// 3) Multi-segment RED `.R3D` continuation chunks (`_001.R3D`, `_002.R3D`) are folded into 1 clip entry
///    when `fold_r3d_parts` is true.
pub fn prepare_folder_sequences(
    files: Vec<FileEntry>,
    fold_r3d_parts: bool,
    seq_sample_threshold: usize,
    sample_count: u8,
) -> Vec<FileEntry> {
    let mut seq_groups: BTreeMap<(String, String), Vec<PendingFrame>> = BTreeMap::new();
    let mut r3d_groups: BTreeMap<String, Vec<PendingFrame>> = BTreeMap::new();
    let mut passthrough: Vec<FileEntry> = Vec::with_capacity(files.len());

    for entry in files {
        let ext_lower = entry.ext.to_ascii_lowercase();
        let stem = entry
            .abs_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&entry.name);

        if fold_r3d_parts && ext_lower == "r3d" {
            if let Some(caps) = R3D_PART_RE.captures(stem) {
                let prefix = caps.get(1).unwrap().as_str().to_string();
                let num_str = caps.get(2).unwrap().as_str();
                if let Ok(num) = num_str.parse::<u64>() {
                    r3d_groups.entry(prefix).or_default().push(PendingFrame {
                        frame_num: num,
                        entry,
                    });
                    continue;
                }
            }
        } else if is_sequence_candidate_ext(&ext_lower) {
            let matched = IMAGE_SEQ_RE
                .captures(stem)
                .map(|c| (c.get(1).unwrap().as_str().to_string(), c.get(2).unwrap().as_str()))
                .or_else(|| {
                    IMAGE_PAREN_SEQ_RE
                        .captures(stem)
                        .map(|c| (c.get(1).unwrap().as_str().to_string(), c.get(2).unwrap().as_str()))
                });
            if let Some((prefix, num_str)) = matched {
                if let Ok(num) = num_str.parse::<u64>() {
                    seq_groups
                        .entry((prefix, ext_lower))
                        .or_default()
                        .push(PendingFrame {
                            frame_num: num,
                            entry,
                        });
                    continue;
                }
            }
        }

        passthrough.push(entry);
    }

    // 1. Keep ALL numbered image files individually, applying smart thumbnail sampling only when
    //    `seq_sample_threshold > 0` and the contiguous run meets or exceeds the threshold.
    for ((_prefix, _ext_lower), mut group) in seq_groups {
        group.sort_by_key(|f| f.frame_num);

        let should_sample = if seq_sample_threshold > 0 && group.len() >= seq_sample_threshold {
            let start = group.first().unwrap().frame_num;
            let end = group.last().unwrap().frame_num;
            let expected = (end - start + 1) as usize;
            let actual = group.len();
            let missing = expected.saturating_sub(actual);
            // Only treat as a real cinema sequence if reasonably contiguous
            !(missing > 50 && (actual * 2) < expected)
        } else {
            false
        };

        if should_sample {
            let n = group.len();
            let k = (sample_count.clamp(1, 6) as usize).min(n);
            let mut keep_indices = HashSet::with_capacity(k);
            if k == 1 {
                keep_indices.insert(n / 2);
            } else {
                for i in 0..k {
                    let frac = (i as f64 + 0.5) / k as f64;
                    let idx = ((frac * n as f64).floor() as usize).min(n - 1);
                    keep_indices.insert(idx);
                }
            }
            for (idx, mut pf) in group.into_iter().enumerate() {
                pf.entry.skip_thumb = !keep_indices.contains(&idx);
                passthrough.push(pf.entry);
            }
        } else {
            for pf in group {
                passthrough.push(pf.entry);
            }
        }
    }

    // 2. Fold RED multi-part R3D clips (>= 2 segments like _001.R3D, _002.R3D)
    for (prefix, mut group) in r3d_groups {
        if group.len() < 2 {
            for pf in group {
                passthrough.push(pf.entry);
            }
            continue;
        }
        group.sort_by_key(|f| f.frame_num);

        let start = group.first().unwrap().frame_num;
        let end = group.last().unwrap().frame_num;
        let total_size: u64 = group.iter().map(|f| f.entry.size).sum();
        let latest_mtime = group.iter().map(|f| f.entry.mtime).max().unwrap_or(0);
        let first_entry = &group.first().unwrap().entry;
        let ext_orig = first_entry.ext.clone();
        let first_file = first_entry.name.clone();
        let first_abs = first_entry.abs_path.clone();

        let display_name = format!("{}_[{:03}-{:03}].{}", prefix, start, end, ext_orig);
        let frames: Vec<FrameItem> = group
            .iter()
            .take(100)
            .map(|f| FrameItem {
                name: f.entry.name.clone(),
                size: f.entry.size,
                mtime: f.entry.mtime,
            })
            .collect();

        passthrough.push(FileEntry {
            name: display_name,
            size: total_size,
            mtime: latest_mtime,
            ext: ext_orig,
            kind: MediaKind::ProVideo,
            thumb: None,
            thumb_frames: 1,
            meta: Some(MediaMeta {
                codec: Some("REDCODE RAW".to_string()),
                ..Default::default()
            }),
            seq: Some(SequenceInfo {
                start_frame: start,
                end_frame: end,
                frame_count: group.len(),
                missing_frames: ((end - start + 1) as usize).saturating_sub(group.len()),
                first_file,
                kind_label: format!("R3D ×{}", group.len()),
                frames,
            }),
            fhash: None,
            vhash: Vec::new(),
            abs_path: first_abs,
            sample_paths: vec![],
            skip_thumb: false,
        });
    }

    passthrough.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    passthrough
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn mk_file(name: &str, ext: &str, size: u64) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            size,
            mtime: 1700000000,
            ext: ext.to_string(),
            kind: MediaKind::from_extension(ext),
            thumb: None,
            thumb_frames: 1,
            meta: None,
            seq: None,
            fhash: None,
            vhash: Vec::new(),
            abs_path: PathBuf::from(format!("E:/footage/{}", name)),
            sample_paths: vec![],
            skip_thumb: false,
        }
    }

    #[test]
    fn test_image_sequence_preserves_files_and_samples_above_threshold() {
        // Below threshold (10 files, threshold 200): all keep skip_thumb = false
        let small: Vec<FileEntry> = (1..=10)
            .map(|i| mk_file(&format!("IMG_{:04}.tif", i), "tif", 5_000_000))
            .collect();
        let res_small = prepare_folder_sequences(small, true, 200, 5);
        assert_eq!(res_small.len(), 10);
        assert_eq!(res_small.iter().filter(|f| !f.skip_thumb).count(), 10);

        // Above threshold (250 files, threshold 200): all 250 files kept, exactly 5 sampled for thumbs
        let large: Vec<FileEntry> = (1..=250)
            .map(|i| mk_file(&format!("A001_C001_{:06}.dng", i), "dng", 10_000_000))
            .collect();
        let res_large = prepare_folder_sequences(large, true, 200, 5);
        assert_eq!(res_large.len(), 250);
        assert_eq!(res_large.iter().filter(|f| !f.skip_thumb).count(), 5);
    }

    #[test]
    fn test_r3d_multipart_clip_folding() {
        let files = vec![
            mk_file("A001_C002_0101AB_001.R3D", "R3D", 4_000_000_000),
            mk_file("A001_C002_0101AB_002.R3D", "R3D", 4_000_000_000),
            mk_file("A001_C002_0101AB_003.R3D", "R3D", 1_500_000_000),
        ];
        let collapsed = prepare_folder_sequences(files, true, 200, 4);
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0].name, "A001_C002_0101AB_[001-003].R3D");
        assert_eq!(collapsed[0].size, 9_500_000_000);
        assert_eq!(collapsed[0].seq.as_ref().unwrap().frame_count, 3);
    }
}
