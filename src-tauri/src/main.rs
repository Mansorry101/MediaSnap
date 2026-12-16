#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod protocol;

use mediasnap_core::config::{detect_decoders, CacheStats, DecoderStatus, ScanConfig, ScanSummary};
use mediasnap_core::installer::{install_ffmpeg, official_decoder_url, DecoderInstallResult};
use mediasnap_core::media::thumb::ThumbCache;
use mediasnap_core::{create_share_zip, run_snapshot};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::sync::OnceLock;
use tauri::{AppHandle, Emitter, Manager, State, Theme, WebviewWindow};

struct AppState {
    cancel_flag: Mutex<Option<Arc<AtomicBool>>>,
}

fn settings_path() -> PathBuf {
    // Portable-first: if executable dir is writable and already has settings, use it;
    // otherwise store under %LOCALAPPDATA%\MediaSnap\settings.json (Windows) or
    // ~/Library/Application Support/MediaSnap/settings.json (macOS).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let portable = dir.join("MediaSnap.settings.json");
            if portable.exists() {
                return portable;
            }
        }
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".config"))
        .unwrap_or_else(std::env::temp_dir);

    let dir = base.join("MediaSnap");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("settings.json")
}

fn theme_pref_path() -> PathBuf {
    let mut p = settings_path();
    p.set_file_name("theme.txt");
    p
}

fn load_saved_dark_pref() -> bool {
    std::fs::read_to_string(theme_pref_path())
        .map(|s| s.trim().eq_ignore_ascii_case("dark"))
        .unwrap_or(false)
}

fn save_dark_pref(dark: bool) {
    let _ = std::fs::write(theme_pref_path(), if dark { "dark" } else { "light" });
}

#[cfg(windows)]
static TITLEBAR_ANIM_GEN: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn titlebar_progress_store() -> &'static Mutex<f32> {
    static STORE: OnceLock<Mutex<f32>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(0.0))
}

#[cfg(windows)]
fn dwm_set_titlebar_colors(raw_hwnd: isize, t: f32, dark_chrome: bool) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_CAPTION_COLOR: u32 = 35;
    const DWMWA_TEXT_COLOR: u32 = 36;

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const std::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    let k = t.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| -> u32 { (a + (b - a) * k).round().clamp(0.0, 255.0) as u32 };

    // Light #FFFFFF (255,255,255) <-> Dark D+3 #141417 (20,20,23)
    let cr = lerp(255.0, 20.0);
    let cg = lerp(255.0, 20.0);
    let cb = lerp(255.0, 23.0);
    let caption_color: u32 = (cb << 16) | (cg << 8) | cr;

    // Light text #1D1D1F (29,29,31) <-> Dark text #E2E2E7 (226,226,231)
    let tr = lerp(29.0, 226.0);
    let tg = lerp(29.0, 226.0);
    let tb = lerp(31.0, 231.0);
    let text_color: u32 = (tb << 16) | (tg << 8) | tr;

    let use_dark: u32 = if dark_chrome { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&use_dark as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_TEXT_COLOR,
            (&text_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn apply_native_titlebar_theme(window: &WebviewWindow, dark: bool, animate: bool) {
    #[cfg(not(windows))]
    {
        let _ = animate;
        let _ = window.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
    }

    #[cfg(windows)]
    {
        let target: f32 = if dark { 1.0 } else { 0.0 };
        let gen = TITLEBAR_ANIM_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let Ok(hwnd) = window.hwnd() else {
            let _ = window.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
            return;
        };
        let raw_hwnd = hwnd.0 as isize;

        let start = titlebar_progress_store()
            .lock()
            .map(|g| *g)
            .unwrap_or(target);

        if !animate || (start - target).abs() < 0.001 {
            let _ = window.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
            dwm_set_titlebar_colors(raw_hwnd, target, dark);
            if let Ok(mut g) = titlebar_progress_store().lock() {
                *g = target;
            }
            return;
        }

        let win_clone = window.clone();
        std::thread::spawn(move || {
            let steps: u32 = 24;
            let step_dur = std::time::Duration::from_millis(15);
            for i in 1..=steps {
                if TITLEBAR_ANIM_GEN.load(Ordering::SeqCst) != gen {
                    return;
                }
                let u = (i as f32) / (steps as f32);
                // Smooth cubic ease-out matching WebView 380ms cubic-bezier(0.22, 1, 0.36, 1)
                let eased = 1.0 - (1.0 - u).powi(3);
                let cur = start + (target - start) * eased;
                let dark_chrome = cur >= 0.5;
                dwm_set_titlebar_colors(raw_hwnd, cur, dark_chrome);
                if let Ok(mut g) = titlebar_progress_store().lock() {
                    *g = cur;
                }
                if i < steps {
                    std::thread::sleep(step_dur);
                }
            }
            if TITLEBAR_ANIM_GEN.load(Ordering::SeqCst) == gen {
                let _ = win_clone.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
                dwm_set_titlebar_colors(raw_hwnd, target, dark);
                if let Ok(mut g) = titlebar_progress_store().lock() {
                    *g = target;
                }
            }
        });
    }
}

#[tauri::command]
fn set_window_theme(window: WebviewWindow, dark: bool, animate: Option<bool>) {
    save_dark_pref(dark);
    apply_native_titlebar_theme(&window, dark, animate.unwrap_or(false));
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
async fn check_decoders(
    ffmpeg_path: Option<String>,
    redline_path: Option<String>,
) -> Result<DecoderStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let ff = ffmpeg_path.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        let rl = redline_path.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        detect_decoders(ff.as_deref(), None, rl.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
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
        .setup(|app| {
            let dark = load_saved_dark_pref();
            if let Some(win) = app.get_webview_window("main") {
                apply_native_titlebar_theme(&win, dark, false);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            set_window_theme,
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
