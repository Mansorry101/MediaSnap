pub mod config;
pub mod html_gen;
pub mod installer;
pub mod media;
pub mod model;
pub mod scanner;
pub mod sequence;
pub mod similarity;

use anyhow::{Context, Result};
use config::{ScanConfig, ScanPhase, ScanProgress, ScanSummary};
use model::MediaKind;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Pack `output_html` and its sibling `thumbs_dir` (if present) into `<stem>_share.zip`.
/// HTML is Deflate-compressed; already-compressed `.webp` thumbnails are Stored without recompression for maximum speed.
pub fn create_share_zip(output_html: &Path, thumbs_dir: Option<&Path>) -> Result<PathBuf> {
    let stem = output_html
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("snapshot");
    let zip_path = output_html
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{}_share.zip", stem));

    let file = File::create(&zip_path)
        .with_context(|| format!("create share zip {}", zip_path.display()))?;
    let mut zip = ZipWriter::new(BufWriter::with_capacity(512 * 1024, file));

    // 1. Add HTML file (Deflate compressed)
    let html_name = output_html
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("snapshot.html");
    let deflate_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(html_name, deflate_opts)?;
    let mut html_file = File::open(output_html)?;
    io::copy(&mut html_file, &mut zip)?;

    // 2. Add external thumbnails folder if present (Stored for instant speed since WebP is already compressed)
    if let Some(dir) = thumbs_dir {
        if dir.is_dir() {
            let folder_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("thumbs");
            let stored_opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for entry in std::fs::read_dir(dir)? {
                let Ok(e) = entry else { continue };
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                let fname = e.file_name().to_string_lossy().to_string();
                zip.start_file(format!("{}/{}", folder_name, fname), stored_opts)?;
                let mut f = File::open(&p)?;
                io::copy(&mut f, &mut zip)?;
            }
        }
    }

    zip.finish()?;
    Ok(zip_path)
}

/// Execute full pipeline:
/// 1) Multi-threaded directory scan & sequence folding
/// 2) Parallel RAW/Video/R3D thumbnail & metadata extraction with incremental cache
/// 3) Offline HTML snapshot generation (+ automatic share ZIP when auto-spilled)
pub fn run_snapshot<F>(
    config: &ScanConfig,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<ScanSummary>
where
    F: FnMut(ScanProgress) + Send,
{
    let start = Instant::now();

    let mut dirs = scanner::scan_directory(config, &cancel, |p| on_progress(p))?;

    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Scan cancelled by user");
    }

    let decode_report = media::process_media_thumbnails(&mut dirs, config, &cancel, |p| {
        on_progress(p);
    })?;

    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Scan cancelled by user");
    }

    if config.similarity_mode != config::SimilarityMode::Off {
        similarity::populate_binary_duplicate_hashes(
            &mut dirs,
            config.similarity_mode,
            &cancel,
            |p| on_progress(p),
        );
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("Scan cancelled by user");
        }
    }

    on_progress(ScanProgress {
        phase: ScanPhase::Generating,
        dirs_scanned: dirs.len(),
        files_scanned: dirs.first().map(|d| d.tree_files).unwrap_or(0),
        media_total: decode_report.thumbs_generated,
        media_done: decode_report.thumbs_generated,
        cache_hits: decode_report.cache_hits,
        current_item: "Writing HTML snapshot...".to_string(),
        latest_thumb: None,
        elapsed_ms: start.elapsed().as_millis() as u64,
    });

    let output_bytes = html_gen::generate_snapshot_html(&dirs, config, decode_report.auto_spilled)?;

    // When user requested single-file Embedded mode but thumbnails exceeded browser safety limit,
    // automatically pack the HTML + sibling `_thumbs/` folder into `<stem>_share.zip` for 1-file sharing!
    let mut share_zip = None;
    if decode_report.auto_spilled {
        on_progress(ScanProgress {
            phase: ScanPhase::Generating,
            dirs_scanned: dirs.len(),
            files_scanned: dirs.first().map(|d| d.tree_files).unwrap_or(0),
            media_total: decode_report.thumbs_generated,
            media_done: decode_report.thumbs_generated,
            cache_hits: decode_report.cache_hits,
            current_item: "缩略图体积超单文件上限，正在自动打包分享 ZIP...".to_string(),
            latest_thumb: None,
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
        if let Ok(zip_path) =
            create_share_zip(&config.output_html, decode_report.thumbs_dir.as_deref())
        {
            share_zip = Some(zip_path.to_string_lossy().to_string());
        }
    }

    let total_sequences: usize = dirs
        .iter()
        .flat_map(|d| d.files.iter())
        .filter(|f| f.kind == MediaKind::Sequence)
        .count();

    let summary = ScanSummary {
        output_html: config.output_html.to_string_lossy().to_string(),
        thumbs_dir: decode_report
            .thumbs_dir
            .map(|p| p.to_string_lossy().to_string()),
        auto_spilled: decode_report.auto_spilled,
        share_zip,
        total_dirs: dirs.len(),
        total_files: dirs.first().map(|d| d.tree_files).unwrap_or(0),
        total_sequences,
        total_size: dirs.first().map(|d| d.tree_size).unwrap_or(0),
        thumbs_generated: decode_report.thumbs_generated,
        cache_hits: decode_report.cache_hits,
        output_bytes,
        elapsed_ms: start.elapsed().as_millis() as u64,
    };

    on_progress(ScanProgress {
        phase: ScanPhase::Done,
        dirs_scanned: summary.total_dirs,
        files_scanned: summary.total_files,
        media_total: summary.thumbs_generated,
        media_done: summary.thumbs_generated,
        cache_hits: summary.cache_hits,
        current_item: "Completed".to_string(),
        latest_thumb: None,
        elapsed_ms: summary.elapsed_ms,
    });

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_share_zip_contains_html_and_thumbs() {
        let tmp = std::env::temp_dir().join("mediasnap_zip_unit_test");
        let _ = std::fs::remove_dir_all(&tmp);
        let thumbs = tmp.join("demo_thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let html = tmp.join("demo.html");
        std::fs::write(&html, b"<html>hello</html>").unwrap();
        std::fs::write(thumbs.join("a.webp"), b"RIFFWEBP").unwrap();

        let zip_path = create_share_zip(&html, Some(&thumbs)).unwrap();
        assert!(zip_path.is_file());
        let f = File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(f).unwrap();
        assert_eq!(archive.len(), 2);
        assert!(archive.by_name("demo.html").is_ok());
        assert!(archive.by_name("demo_thumbs/a.webp").is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
