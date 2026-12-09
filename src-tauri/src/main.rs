#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod protocol;

use mediasnap_core::config::{detect_decoders, CacheStats, DecoderStatus, ScanConfig, ScanSummary};
use mediasnap_core::installer::{install_ffmpeg, official_decoder_url, DecoderInstallResult};
use mediasnap_core::media::thumb::ThumbCache;
use mediasnap_core::{create_share_zip, run_snapshot};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

struct AppState {
    cancel_flag: Mutex<Option<Arc<AtomicBool>>>,
}

fn settings_path() -> PathBuf {
    // Portable-first: if executable dir is writable and already has settings, use it;
    // otherwise store under %LOCALAPPDATA%\MediaSnap\settings.json.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let portable = dir.join("MediaSnap.settings.json");
            if portable.exists() {
                return portable;
            }
        }
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("MediaSnap");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("settings.json")
}

#[tauri::command]
fn load_settings() -> Option<ScanConfig> {
    let p = settings_path();
    let content = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&content).ok()
}

#[tauri::command]
fn save_settings(config: ScanConfig) -> Result<(), String> {
    let p = settings_path();
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    std::fs::write(p, text).map_err(|e| e.to_string())
}

#[tauri::command]
fn check_decoders(
    ffmpeg_path: Option<String>,
    redline_path: Option<String>,
) -> DecoderStatus {
    let ff = ffmpeg_path.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
    let rl = redline_path.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
    detect_decoders(ff.as_deref(), None, rl.as_deref())
}

#[tauri::command]
async fn install_decoder(
    app: AppHandle,
    decoder: String,
) -> Result<DecoderInstallResult, String> {
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || match decoder.as_str() {
        "ffmpeg" => install_ffmpeg(|p| {
            let _ = app_clone.emit("decoder-install-progress", &p);
        })
        .map_err(|e| e.to_string()),
        other => Err(format!("不支持自动下载的解码器类型: {}", other)),
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_decoder_download(decoder: String) -> Result<(), String> {
    let url = official_decoder_url(&decoder)
        .ok_or_else(|| format!("未找到 {} 的官方下载地址", decoder))?;
    protocol::open_in_default_app(url).map_err(|e| e.to_string())
}

#[tauri::command]
fn is_protocol_registered() -> bool {
    protocol::is_registered()
}

#[tauri::command]
fn set_protocol_registration(enable: bool) -> Result<(), String> {
    protocol::set_registered(enable).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_path_in_browser(path: String) -> Result<(), String> {
    protocol::open_in_default_app(&path).map_err(|e| e.to_string())
}

#[tauri::command]
fn reveal_in_explorer(path: String) -> Result<(), String> {
    protocol::reveal_path(&path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn pack_share_zip(
    output_html: String,
    thumbs_dir: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let html = PathBuf::from(&output_html);
        let td = thumbs_dir.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        create_share_zip(&html, td.as_deref())
            .map(|p| p.to_string_lossy().to_string())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_cache_stats() -> Result<CacheStats, String> {
    tauri::async_runtime::spawn_blocking(ThumbCache::stats_default)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_thumb_cache() -> Result<CacheStats, String> {
    tauri::async_runtime::spawn_blocking(ThumbCache::clear_default)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_scan(state: State<'_, AppState>) {
    if let Ok(guard) = state.cancel_flag.lock() {
        if let Some(ref flag) = *guard {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

#[tauri::command]
async fn start_scan(
    app: AppHandle,
    state: State<'_, AppState>,
    config: ScanConfig,
) -> Result<ScanSummary, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = state.cancel_flag.lock().map_err(|e| e.to_string())?;
        *guard = Some(cancel.clone());
    }

    let app_clone = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        run_snapshot(&config, cancel, |progress| {
            let _ = app_clone.emit("scan-progress", &progress);
        })
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Ok(mut guard) = state.cancel_flag.lock() {
        *guard = None;
    }

    res.map_err(|e| e.to_string())
}

fn main() {
    // Handle `mediasnap://reveal?path=...` silently without launching the GUI window
    let args: Vec<String> = std::env::args().collect();
    for (idx, a) in args.iter().enumerate() {
        if a == "--uri" {
            if let Some(uri) = args.get(idx + 1) {
                let _ = protocol::handle_uri(uri);
                return;
            }
        } else if a.starts_with("mediasnap://") {
            let _ = protocol::handle_uri(a);
            return;
        }
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            cancel_flag: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            check_decoders,
            install_decoder,
            open_decoder_download,
            is_protocol_registered,
            set_protocol_registration,
            open_path_in_browser,
            reveal_in_explorer,
            pack_share_zip,
            get_cache_stats,
            clear_thumb_cache,
            start_scan,
            cancel_scan,
        ])
        .build(tauri::generate_context!())
        .expect("error while building MediaSnap");

    app.run(|_app_handle, event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = event {
            for u in urls {
                let s = u.as_str();
                if s.starts_with("mediasnap://") {
                    let _ = protocol::handle_uri(s);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = event;
    });
}
