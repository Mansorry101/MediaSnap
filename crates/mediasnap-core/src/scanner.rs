use crate::config::{ScanConfig, ScanPhase, ScanProgress};
use crate::model::{DirEntry, FileEntry, MediaKind};
use crate::sequence::prepare_folder_sequences;
use anyhow::{Context, Result};
use jwalk::WalkDir;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

#[cfg(windows)]
fn is_hidden_or_system(meta: &std::fs::Metadata) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    let attrs = meta.file_attributes();
    (
        (attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
        (attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
    )
}

#[cfg(not(windows))]
fn is_hidden_or_system(_meta: &std::fs::Metadata) -> (bool, bool) {
    (false, false)
}

fn to_unix_secs(t: Result<std::time::SystemTime, std::io::Error>) -> i64 {
    t.ok()
        .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn normalize_rel_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => String::new(),
    }
}

pub fn scan_directory<F>(
    config: &ScanConfig,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<Vec<DirEntry>>
where
    F: FnMut(ScanProgress),
{
    let start = Instant::now();
    let root = config
        .root_path
        .canonicalize()
        .unwrap_or_else(|_| config.root_path.clone());
    // Strip Windows extended-length prefix `\\?\` for clean display paths
    let clean_root = strip_verbatim_prefix(&root);

    if !clean_root.is_dir() {
        anyhow::bail!("Root path is not a valid directory: {}", clean_root.display());
    }

    let root_meta = std::fs::metadata(&clean_root)
        .with_context(|| format!("Cannot read root directory: {}", clean_root.display()))?;

    let root_name = clean_root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            clean_root
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_string()
        });

    let mut dir_map: HashMap<String, usize> = HashMap::new();
    let mut dirs: Vec<DirEntry> = Vec::new();
    let mut pending_files: HashMap<String, Vec<FileEntry>> = HashMap::new();
    let mut dir_mtimes: HashMap<String, i64> = HashMap::new();

    dir_mtimes.insert(String::new(), to_unix_secs(root_meta.modified()));

    let include_hidden = config.include_hidden;
    let include_system = config.include_system;

    let mut dirs_scanned = 1usize;
    let mut files_scanned = 0usize;
    let mut last_emit = Instant::now();

    let walker = WalkDir::new(&clean_root)
        .skip_hidden(false)
        .follow_links(false)
        .sort(true)
        .process_read_dir(move |_depth, _path, _state, children| {
            children.retain(|res| {
                let Ok(entry) = res else { return false };
                let name = entry.file_name.to_string_lossy();
                if !include_hidden && name.starts_with('.') {
                    return false;
                }
                if let Ok(meta) = entry.metadata() {
                    let (hidden, system) = is_hidden_or_system(&meta);
                    if hidden && !include_hidden {
                        return false;
                    }
                    if system && !include_system {
                        return false;
                    }
                }
                true
            });
        });

    for entry_res in walker {
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("Scan cancelled by user");
        }
        let Ok(entry) = entry_res else { continue };
        let path = entry.path();
        if path == clean_root {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let mtime = to_unix_secs(meta.modified());

        if entry.file_type().is_dir() {
            let rel = normalize_rel_path(&clean_root, &path);
            dir_mtimes.insert(rel, mtime);
            dirs_scanned += 1;
        } else if entry.file_type().is_file() {
            let parent_rel = path
                .parent()
                .map(|p| normalize_rel_path(&clean_root, p))
                .unwrap_or_default();
            let name = entry.file_name().to_string_lossy().to_string();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or_default();
            let kind = MediaKind::from_extension(&ext);

            pending_files.entry(parent_rel).or_default().push(FileEntry {
                name,
                size: meta.len(),
                mtime,
                ext,
                kind,
                thumb: None,
                thumb_frames: 1,
                meta: None,
                seq: None,
                fhash: None,
                vhash: Vec::new(),
                abs_path: path,
                sample_paths: Vec::new(),
                skip_thumb: false,
            });
            files_scanned += 1;
        }

        if last_emit.elapsed().as_millis() >= 120 {
            last_emit = Instant::now();
            on_progress(ScanProgress {
                phase: ScanPhase::Scanning,
                dirs_scanned,
                files_scanned,
                media_total: 0,
                media_done: 0,
                cache_hits: 0,
                current_item: entry.file_name().to_string_lossy().to_string(),
                latest_thumb: None,
                elapsed_ms: start.elapsed().as_millis() as u64,
            });
        }
    }

    // Build deterministic directory list sorted by depth then lowercase path
    let mut rel_paths: Vec<String> = dir_mtimes.keys().cloned().collect();
    rel_paths.sort_by(|a, b| {
        let da = if a.is_empty() { 0 } else { a.matches('/').count() + 1 };
        let db = if b.is_empty() { 0 } else { b.matches('/').count() + 1 };
        da.cmp(&db).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });

    for (idx, rel) in rel_paths.iter().enumerate() {
        dir_map.insert(rel.clone(), idx);
        let name = if rel.is_empty() {
            root_name.clone()
        } else {
            rel.rsplit('/').next().unwrap_or(rel).to_string()
        };
        let mut files = pending_files.remove(rel).unwrap_or_default();
        let sample_count = match config.video_preview_mode {
            crate::config::VideoPreviewMode::SingleFrame => 1,
            crate::config::VideoPreviewMode::HoverScrub => config.scrub_frames.clamp(2, 6),
        };
        files = prepare_folder_sequences(
            files,
            config.collapse_sequences,
            config.seq_sample_threshold,
            sample_count,
        );

        let direct_size: u64 = files.iter().map(|f| f.size).sum();
        let direct_files = files.len();

        dirs.push(DirEntry {
            id: idx,
            parent: None,
            name,
            rel: rel.clone(),
            mtime: *dir_mtimes.get(rel).unwrap_or(&0),
            direct_size,
            tree_size: direct_size,
            direct_files,
            tree_files: direct_files,
            subdirs: Vec::new(),
            files,
        });
    }

    // Wire parent/child relationships
    for idx in 1..dirs.len() {
        let parent_rel = match dirs[idx].rel.rfind('/') {
            Some(pos) => dirs[idx].rel[..pos].to_string(),
            None => String::new(),
        };
        let parent_id = *dir_map.get(&parent_rel).unwrap_or(&0);
        dirs[idx].parent = Some(parent_id);
        dirs[parent_id].subdirs.push(idx);
    }

    // Sort subdirs alphabetically
    let names_lower: Vec<String> = dirs.iter().map(|d| d.name.to_lowercase()).collect();
    for d in &mut dirs {
        d.subdirs.sort_by(|&a, &b| names_lower[a].cmp(&names_lower[b]));
    }

    // Bottom-up cumulative tree_size and tree_files (since dirs are depth-sorted, reverse order is topological!)
    for idx in (1..dirs.len()).rev() {
        if let Some(pid) = dirs[idx].parent {
            let child_size = dirs[idx].tree_size;
            let child_files = dirs[idx].tree_files;
            dirs[pid].tree_size += child_size;
            dirs[pid].tree_files += child_files;
        }
    }

    on_progress(ScanProgress {
        phase: ScanPhase::Scanning,
        dirs_scanned: dirs.len(),
        files_scanned,
        media_total: 0,
        media_done: 0,
        cache_hits: 0,
        current_item: "Directory scan complete".to_string(),
        latest_thumb: None,
        elapsed_ms: start.elapsed().as_millis() as u64,
    });

    Ok(dirs)
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{}", stripped))
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}
