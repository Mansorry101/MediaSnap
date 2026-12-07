use crate::config::{ScanConfig, ThumbStorageMode};
use crate::model::{DirEntry, MediaKind, MediaStats, SnapshotPayload};
use crate::scanner::strip_verbatim_prefix;
use anyhow::{Context, Result};
use chrono::Local;
use std::fs;

const TEMPLATE_HTML: &str = include_str!("../../../template/snapshot_template.html");

fn escape_html_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Prevent `</script>` inside filenames or metadata from prematurely closing the JSON script tag.
fn escape_json_for_script_tag(json: &str) -> String {
    json.replace("</", "<\\/")
}

pub fn generate_snapshot_html(dirs: &[DirEntry], config: &ScanConfig) -> Result<u64> {
    let mut stats = MediaStats::default();
    let mut total_files = 0usize;

    for d in dirs {
        for f in &d.files {
            total_files += 1;
            match f.kind {
                MediaKind::Photo => stats.photos += 1,
                MediaKind::RawPhoto => stats.raw_photos += 1,
                MediaKind::Video => stats.videos += 1,
                MediaKind::ProVideo => stats.pro_videos += 1,
                MediaKind::Sequence => stats.sequences += 1,
                MediaKind::Audio => stats.audio += 1,
                MediaKind::Other => stats.other += 1,
            }
        }
    }

    let clean_root = strip_verbatim_prefix(
        &config
            .root_path
            .canonicalize()
            .unwrap_or_else(|_| config.root_path.clone()),
    );
    let source_root_str = clean_root.to_string_lossy().to_string();

    let title = config
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Snapshot of {}", source_root_str));

    let link_root = if config.link_root.trim().is_empty() && config.link_files {
        source_root_str.clone()
    } else {
        config.link_root.clone()
    };

    let payload = SnapshotPayload {
        app_name: "MediaSnap".to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        title: title.clone(),
        generated_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        source_root: source_root_str,
        link_files: config.link_files,
        link_root,
        thumb_storage: match config.thumb_storage {
            ThumbStorageMode::Embedded => "embedded".to_string(),
            ThumbStorageMode::ExternalFolder => "external".to_string(),
        },
        total_dirs: dirs.len(),
        total_files,
        total_size: dirs.first().map(|d| d.tree_size).unwrap_or(0),
        stats,
        dirs: dirs.to_vec(),
    };

    let raw_json = serde_json::to_string(&payload).context("serialize snapshot JSON")?;
    let safe_json = escape_json_for_script_tag(&raw_json);

    let html = TEMPLATE_HTML
        .replace("__TITLE__", &escape_html_text(&title))
        .replace("__SNAPSHOT_JSON__", &safe_json);

    if let Some(parent) = config.output_html.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).context("create output parent dir")?;
        }
    }

    fs::write(&config.output_html, html.as_bytes())
        .with_context(|| format!("write output HTML to {}", config.output_html.display()))?;

    Ok(html.len() as u64)
}
