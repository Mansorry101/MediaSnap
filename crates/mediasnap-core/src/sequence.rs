use crate::model::{FileEntry, FrameItem, MediaKind, MediaMeta, SequenceInfo};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Matches cinema image sequence filenames like `A001_C001_000001` or `shot01.0042`
static IMAGE_SEQ_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.*?)(\d{3,8})$").unwrap());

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
    pad_width: usize,
    entry: FileEntry,
}

/// Detect and collapse CinemaDNG / EXR / DPX image sequences and multi-part RED `.R3D` clips
/// inside a single directory.
pub fn collapse_folder_entries(files: Vec<FileEntry>, scrub_frames: u8) -> Vec<FileEntry> {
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

        if ext_lower == "r3d" {
            if let Some(caps) = R3D_PART_RE.captures(stem) {
                let prefix = caps.get(1).unwrap().as_str().to_string();
                let num_str = caps.get(2).unwrap().as_str();
                if let Ok(num) = num_str.parse::<u64>() {
                    r3d_groups.entry(prefix).or_default().push(PendingFrame {
                        frame_num: num,
                        pad_width: num_str.len(),
                        entry,
                    });
                    continue;
                }
            }
        } else if is_sequence_candidate_ext(&ext_lower) {
            if let Some(caps) = IMAGE_SEQ_RE.captures(stem) {
                let prefix = caps.get(1).unwrap().as_str().to_string();
                let num_str = caps.get(2).unwrap().as_str();
                if let Ok(num) = num_str.parse::<u64>() {
                    seq_groups
                        .entry((prefix, ext_lower))
                        .or_default()
                        .push(PendingFrame {
                            frame_num: num,
                            pad_width: num_str.len(),
                            entry,
                        });
                    continue;
                }
            }
        }

        passthrough.push(entry);
    }

    // 1. Fold image sequences (>= 3 frames)
    for ((prefix, ext_lower), mut group) in seq_groups {
        if group.len() < 3 {
            for pf in group {
                passthrough.push(pf.entry);
            }
            continue;
        }
        group.sort_by_key(|f| f.frame_num);

        let start = group.first().unwrap().frame_num;
        let end = group.last().unwrap().frame_num;
        let pad = group.first().unwrap().pad_width;
        let expected = (end - start + 1) as usize;
        let actual = group.len();
        let missing = expected.saturating_sub(actual);

        // Guard against wildly sparse unrelated numbered stills (e.g. IMG_0001, IMG_4500, IMG_9999)
        // If density < 50% and missing > 50 frames, keep them as separate photos.
        if missing > 50 && (actual * 2) < expected {
            for pf in group {
                passthrough.push(pf.entry);
            }
            continue;
        }

        let total_size: u64 = group.iter().map(|f| f.entry.size).sum();
        let latest_mtime = group.iter().map(|f| f.entry.mtime).max().unwrap_or(0);
        let first_entry = &group.first().unwrap().entry;
        let ext_orig = first_entry.ext.clone();
        let first_file = first_entry.name.clone();
        let first_abs = first_entry.abs_path.clone();

        let sample_paths = pick_sample_paths(&group, scrub_frames.clamp(1, 5) as usize);

        let display_name = format!(
            "{}[{:0width$}-{:0width$}].{}",
            prefix,
            start,
            end,
            ext_orig,
            width = pad
        );

        // Cap stored individual frame metadata to 100 entries to prevent JSON bloat on 10,000+ frame shoots
        let frames: Vec<FrameItem> = group
            .iter()
            .take(100)
            .map(|f| FrameItem {
                name: f.entry.name.clone(),
                size: f.entry.size,
                mtime: f.entry.mtime,
            })
            .collect();

        let kind_label = format!("{} SEQ", ext_lower.to_ascii_uppercase());
        let codec_name = match ext_lower.as_str() {
            "dng" => "CinemaDNG Sequence",
            "exr" => "OpenEXR Sequence",
            "dpx" => "DPX Sequence",
            "ari" | "arx" => "ARRIRAW Sequence",
            _ => "Image Sequence",
        };

        passthrough.push(FileEntry {
            name: display_name,
            size: total_size,
            mtime: latest_mtime,
            ext: ext_orig,
            kind: MediaKind::Sequence,
            thumb: None,
            thumb_frames: 1,
            meta: Some(MediaMeta {
                codec: Some(codec_name.to_string()),
                ..Default::default()
            }),
            seq: Some(SequenceInfo {
                start_frame: start,
                end_frame: end,
                frame_count: actual,
                missing_frames: missing,
                first_file,
                kind_label,
                frames,
            }),
            abs_path: first_abs,
            sample_paths,
        });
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
        // Cap stored individual frame metadata to 100 entries to prevent JSON bloat on 10,000+ frame shoots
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
            abs_path: first_abs,
            sample_paths: vec![],
        });
    }

    passthrough.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    passthrough
}

fn pick_sample_paths(group: &[PendingFrame], count: usize) -> Vec<PathBuf> {
    let n = group.len();
    if n == 0 || count == 0 {
        return Vec::new();
    }
    if count == 1 || n == 1 {
        return vec![group[0].entry.abs_path.clone()];
    }
    let k = count.min(n);
    let mut out = Vec::with_capacity(k);
    for i in 0..k {
        // Sample evenly from 5% to 92% to avoid black slate frames at exact 0 or tail
        let idx = if k == 1 {
            0
        } else {
            let frac = i as f64 / (k - 1) as f64;
            ((frac * (n - 1) as f64).round() as usize).min(n - 1)
        };
        out.push(group[idx].entry.abs_path.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
            abs_path: PathBuf::from(format!("E:/footage/{}", name)),
            sample_paths: vec![],
        }
    }

    #[test]
    fn test_dng_sequence_folding_and_missing_frames() {
        let files = vec![
            mk_file("A001_C001_000001.dng", "dng", 10_000_000),
            mk_file("A001_C001_000002.dng", "dng", 10_000_000),
            mk_file("A001_C001_000003.dng", "dng", 10_000_000),
            mk_file("A001_C001_000005.dng", "dng", 10_000_000), // frame 4 missing
            mk_file("notes.txt", "txt", 128),
        ];
        let collapsed = collapse_folder_entries(files, 4);
        assert_eq!(collapsed.len(), 2);
        let seq_entry = collapsed.iter().find(|f| f.kind == MediaKind::Sequence).unwrap();
        assert_eq!(seq_entry.name, "A001_C001_[000001-000005].dng");
        assert_eq!(seq_entry.size, 40_000_000);
        let seq = seq_entry.seq.as_ref().unwrap();
        assert_eq!(seq.frame_count, 4);
        assert_eq!(seq.missing_frames, 1);
        assert_eq!(seq_entry.sample_paths.len(), 4);
    }

    #[test]
    fn test_r3d_multipart_clip_folding() {
        let files = vec![
            mk_file("A002_C004_0912AB_001.R3D", "R3D", 4_000_000_000),
            mk_file("A002_C004_0912AB_002.R3D", "R3D", 4_000_000_000),
            mk_file("A002_C004_0912AB_003.R3D", "R3D", 1_500_000_000),
        ];
        let collapsed = collapse_folder_entries(files, 4);
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0].name, "A002_C004_0912AB_[001-003].R3D");
        assert_eq!(collapsed[0].size, 9_500_000_000);
        assert_eq!(collapsed[0].kind, MediaKind::ProVideo);
    }
}
