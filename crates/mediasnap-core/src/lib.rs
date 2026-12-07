pub mod config;
pub mod html_gen;
pub mod media;
pub mod model;
pub mod scanner;
pub mod sequence;

use anyhow::Result;
use config::{ScanConfig, ScanPhase, ScanProgress, ScanSummary};
use model::MediaKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Execute full pipeline:
/// 1) Multi-threaded directory scan & sequence folding
/// 2) Parallel RAW/Video/R3D thumbnail & metadata extraction with incremental cache
/// 3) Offline HTML snapshot generation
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
