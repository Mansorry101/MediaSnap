use crate::config::{ScanConfig, ThumbStorageMode};
use crate::model::{DirEntry, MediaKind, MediaStats};
use crate::scanner::strip_verbatim_prefix;
use anyhow::{Context, Result};
use chrono::Local;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{BufWriter, Write};

const TEMPLATE_HTML: &str = include_str!("../../../template/snapshot_template.html");
const DATA_MARKER: &str = "<!--__SNAPSHOT_DATA_CHUNKS__-->";

/// Max bytes per `<script>` data chunk (~2 MB) so V8 never allocates a single massive string
/// and can release each `<script>` DOM node immediately via `document.currentScript.remove()`.
const CHUNK_TARGET_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
struct SnapshotHeader {
    app_name: String,
    app_version: String,
    title: String,
    generated_at: String,
    source_root: String,
    link_files: bool,
    link_root: String,
    thumb_storage: String,
    similarity_mode: String,
    total_dirs: usize,
    total_files: usize,
    total_size: u64,
    stats: MediaStats,
}

fn escape_html_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Prevent `</script>` and JS line separators from breaking inline `<script>` tags.
fn escape_json_for_inline_js(json: &str) -> String {
    json.replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

pub fn generate_snapshot_html(
    dirs: &[DirEntry],
    config: &ScanConfig,
    auto_spilled: bool,
) -> Result<u64> {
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

    let thumb_storage = if auto_spilled || config.thumb_storage == ThumbStorageMode::ExternalFolder {
        "external".to_string()
    } else {
        "embedded".to_string()
    };

    let header = SnapshotHeader {
        app_name: "MediaSnap".to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        title: title.clone(),
        generated_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        source_root: source_root_str,
        link_files: config.link_files,
        link_root,
        thumb_storage,
        similarity_mode: config.similarity_mode.as_str().to_string(),
        total_dirs: dirs.len(),
        total_files,
        total_size: dirs.first().map(|d| d.tree_size).unwrap_or(0),
        stats,
    };

    let template_with_title = TEMPLATE_HTML.replace("__TITLE__", &escape_html_text(&title));
    let (prefix, suffix) = template_with_title
        .split_once(DATA_MARKER)
        .context("Template missing DATA_MARKER")?;

    if let Some(parent) = config.output_html.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).context("create output parent dir")?;
        }
    }

    let file = File::create(&config.output_html)
        .with_context(|| format!("create output HTML {}", config.output_html.display()))?;
    let mut w = BufWriter::with_capacity(512 * 1024, file);

    w.write_all(prefix.as_bytes())?;

    // 1. Emit compact header metadata
    let hdr_json = escape_json_for_inline_js(&serde_json::to_string(&header)?);
    w.write_all(b"<script>window.__MS_INIT__(")?;
    w.write_all(hdr_json.as_bytes())?;
    w.write_all(b");document.currentScript.remove();</script>\n")?;

    // 2. Stream directories in <= 2 MB script chunks (prevents V8 single-string OOM / STATUS_BREAKPOINT)
    let mut chunk_buf = String::with_capacity(CHUNK_TARGET_BYTES + 65536);
    let mut chunk_items = 0usize;

    let flush_chunk = |w: &mut BufWriter<File>, buf: &mut String, count: &mut usize| -> Result<()> {
        if *count == 0 {
            return Ok(());
        }
        w.write_all(b"<script>window.__MS_CHUNK__([")?;
        w.write_all(buf.as_bytes())?;
        w.write_all(b"]);document.currentScript.remove();</script>\n")?;
        buf.clear();
        *count = 0;
        Ok(())
    };

    for dir in dirs {
        let dir_json = escape_json_for_inline_js(&serde_json::to_string(dir)?);
        if chunk_items > 0 && chunk_buf.len() + dir_json.len() > CHUNK_TARGET_BYTES {
            flush_chunk(&mut w, &mut chunk_buf, &mut chunk_items)?;
        }
        if chunk_items > 0 {
            chunk_buf.push(',');
        }
        chunk_buf.push_str(&dir_json);
        chunk_items += 1;
    }
    flush_chunk(&mut w, &mut chunk_buf, &mut chunk_items)?;

    w.write_all(suffix.as_bytes())?;
    w.flush()?;

    let size = fs::metadata(&config.output_html)?.len();
    Ok(size)
}
