use crate::config::{create_no_window_command, managed_bin_dir};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecoderInstallProgress {
    pub decoder: String,
    pub stage: String, // "resolving" | "downloading" | "extracting" | "verifying" | "done" | "error"
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecoderInstallResult {
    pub decoder: String,
    pub installed_path: String,
    pub version: Option<String>,
    pub prores_raw_supported: bool,
    pub message: String,
}

fn find_curl() -> PathBuf {
    #[cfg(windows)]
    {
        let sys = PathBuf::from(r"C:\Windows\System32\curl.exe");
        if sys.is_file() {
            return sys;
        }
        PathBuf::from("curl.exe")
    }
    #[cfg(not(windows))]
    {
        let sys = PathBuf::from("/usr/bin/curl");
        if sys.is_file() {
            return sys;
        }
        PathBuf::from("curl")
    }
}

/// Probe remote Content-Length via `curl -fsSLI` (following redirects, taking the last Content-Length header).
fn probe_content_length(curl: &Path, url: &str) -> u64 {
    let Ok(out) = create_no_window_command(curl)
        .args(["-fsSLI", "--connect-timeout", "12", "--max-time", "20", url])
        .output()
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut len = 0u64;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            if let Ok(v) = rest.trim().parse::<u64>() {
                len = v;
            }
        }
    }
    len
}

fn download_with_progress<F>(
    curl: &Path,
    url: &str,
    dest: &Path,
    decoder: &str,
    label: &str,
    pct_start: u8,
    pct_end: u8,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(DecoderInstallProgress),
{
    let total = probe_content_length(curl, url);
    let _ = fs::remove_file(dest);

    let mut child = create_no_window_command(curl)
        .args([
            "-fSL",
            "--retry",
            "2",
            "--connect-timeout",
            "20",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动系统 curl 下载 {}", url))?;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let mut err_msg = String::new();
                    if let Some(mut se) = child.stderr.take() {
                        let _ = io::Read::read_to_string(&mut se, &mut err_msg);
                    }
                    let _ = fs::remove_file(dest);
                    bail!(
                        "下载失败（退出码 {:?}）：{}",
                        status.code(),
                        err_msg.lines().last().unwrap_or("请检查网络连接或代理设置")
                    );
                }
                break;
            }
            Ok(None) => {
                let downloaded = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                let span = (pct_end.saturating_sub(pct_start)) as f64;
                let pct = if total > 0 {
                    pct_start + ((downloaded as f64 / total as f64).clamp(0.0, 1.0) * span) as u8
                } else {
                    pct_start
                };
                let msg = if total > 0 {
                    format!(
                        "正在下载 {}（{:.1} MB / {:.1} MB）...",
                        label,
                        downloaded as f64 / (1024.0 * 1024.0),
                        total as f64 / (1024.0 * 1024.0)
                    )
                } else {
                    format!(
                        "正在下载 {}（已下载 {:.1} MB）...",
                        label,
                        downloaded as f64 / (1024.0 * 1024.0)
                    )
                };
                on_progress(DecoderInstallProgress {
                    decoder: decoder.to_string(),
                    stage: "downloading".to_string(),
                    percent: pct,
                    downloaded_bytes: downloaded,
                    total_bytes: total,
                    message: msg,
                });
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => {
                let _ = fs::remove_file(dest);
                return Err(e.into());
            }
        }
    }

    Ok(())
}

/// Extract specified binary file names (matched by basename, case-insensitive) from a zip archive into `dest_dir`.
fn extract_binaries_from_zip(
    zip_path: &Path,
    dest_dir: &Path,
    wanted_names: &[&str],
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dest_dir).context("创建解码器安装目录失败")?;
    let file = File::open(zip_path).context("打开下载的压缩包失败")?;
    let mut archive = ZipArchive::new(file).context("解压 ZIP 文件失败，下载文件可能不完整")?;
    let mut extracted = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = Path::new(entry.name()).file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let matched = wanted_names
            .iter()
            .find(|w| w.eq_ignore_ascii_case(name))
            .copied();
        let Some(target_name) = matched else {
            continue;
        };

        let final_path = dest_dir.join(target_name);
        let tmp_path = dest_dir.join(format!("{}.part", target_name));
        {
            let mut out = File::create(&tmp_path)
                .with_context(|| format!("写入文件失败: {}", tmp_path.display()))?;
            io::copy(&mut entry, &mut out)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
        }

        // Replace existing binary cleanly
        let _ = fs::remove_file(&final_path);
        fs::rename(&tmp_path, &final_path)
            .with_context(|| format!("安装文件失败: {}", final_path.display()))?;

        #[cfg(target_os = "macos")]
        {
            let _ = create_no_window_command(Path::new("/usr/bin/xattr"))
                .args(["-d", "com.apple.quarantine"])
                .arg(&final_path)
                .output();
        }

        extracted.push(final_path);
    }

    Ok(extracted)
}

/// Automatically download, extract, configure, and verify static FFmpeg + FFprobe (with ProRes RAW support)
/// into MediaSnap's managed user directory (`%LOCALAPPDATA%\MediaSnap\bin` or `~/.local/share/MediaSnap/bin`).
pub fn install_ffmpeg<F>(mut on_progress: F) -> Result<DecoderInstallResult>
where
    F: FnMut(DecoderInstallProgress),
{
    let curl = find_curl();
    let bin_dir = managed_bin_dir();
    fs::create_dir_all(&bin_dir).context("创建解码器目录失败")?;

    on_progress(DecoderInstallProgress {
        decoder: "ffmpeg".to_string(),
        stage: "resolving".to_string(),
        percent: 5,
        downloaded_bytes: 0,
        total_bytes: 0,
        message: "正在获取官方静态 FFmpeg 最新下载地址...".to_string(),
    });

    #[cfg(windows)]
    let ffmpeg_bin = {
        let tmp_zip = bin_dir.join("ffmpeg_download.zip");
        // Official Gyan.dev release essentials build (FFmpeg 8+/9.1+, includes native prores_raw, ~95MB)
        let primary_url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
        let fallback_url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-full.zip";

        if let Err(primary_err) = download_with_progress(
            &curl,
            primary_url,
            &tmp_zip,
            "ffmpeg",
            "FFmpeg + FFprobe (Windows x64)",
            10,
            78,
            &mut on_progress,
        ) {
            on_progress(DecoderInstallProgress {
                decoder: "ffmpeg".to_string(),
                stage: "downloading".to_string(),
                percent: 10,
                downloaded_bytes: 0,
                total_bytes: 0,
                message: format!("主源连接失败（{}），正在尝试备用镜像...", primary_err),
            });
            download_with_progress(
                &curl,
                fallback_url,
                &tmp_zip,
                "ffmpeg",
                "FFmpeg Full (Windows x64)",
                10,
                78,
                &mut on_progress,
            )?;
        }

        on_progress(DecoderInstallProgress {
            decoder: "ffmpeg".to_string(),
            stage: "extracting".to_string(),
            percent: 82,
            downloaded_bytes: 0,
            total_bytes: 0,
            message: "正在解压配置 ffmpeg.exe 与 ffprobe.exe...".to_string(),
        });

        let extracted = extract_binaries_from_zip(&tmp_zip, &bin_dir, &["ffmpeg.exe", "ffprobe.exe"])?;
        let _ = fs::remove_file(&tmp_zip);

        if extracted.is_empty() || !bin_dir.join("ffmpeg.exe").is_file() {
            bail!("压缩包中未找到 ffmpeg.exe");
        }
        bin_dir.join("ffmpeg.exe")
    };

    #[cfg(target_os = "macos")]
    let ffmpeg_bin = {
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        let page_out = create_no_window_command(&curl)
            .args(["-fsSL", "--connect-timeout", "15", "https://ffmpeg.martin-riedl.de/"])
            .output()
            .context("无法连接 macOS FFmpeg 下载源")?;
        if !page_out.status.success() {
            bail!("获取 macOS FFmpeg 下载列表失败，请检查网络连接");
        }
        let html = String::from_utf8_lossy(&page_out.stdout);
        let ff_re = regex::Regex::new(&format!(r#"/download/macos/{}/[^"']+/ffmpeg\.zip"#, arch))?;
        let fp_re = regex::Regex::new(&format!(r#"/download/macos/{}/[^"']+/ffprobe\.zip"#, arch))?;
        let ff_path = ff_re
            .find(&html)
            .map(|m| m.as_str().to_string())
            .context("未解析到 macOS FFmpeg 下载链接")?;
        let fp_path = fp_re
            .find(&html)
            .map(|m| m.as_str().to_string())
            .context("未解析到 macOS FFprobe 下载链接")?;

        let ff_zip = bin_dir.join("ffmpeg_macos.zip");
        let fp_zip = bin_dir.join("ffprobe_macos.zip");

        download_with_progress(
            &curl,
            &format!("https://ffmpeg.martin-riedl.de{}", ff_path),
            &ff_zip,
            "ffmpeg",
            &format!("FFmpeg (macOS {})", arch),
            10,
            45,
            &mut on_progress,
        )?;
        download_with_progress(
            &curl,
            &format!("https://ffmpeg.martin-riedl.de{}", fp_path),
            &fp_zip,
            "ffmpeg",
            &format!("FFprobe (macOS {})", arch),
            45,
            78,
            &mut on_progress,
        )?;

        on_progress(DecoderInstallProgress {
            decoder: "ffmpeg".to_string(),
            stage: "extracting".to_string(),
            percent: 82,
            downloaded_bytes: 0,
            total_bytes: 0,
            message: "正在解压并配置可执行权限...".to_string(),
        });

        let _ = extract_binaries_from_zip(&ff_zip, &bin_dir, &["ffmpeg"])?;
        let _ = extract_binaries_from_zip(&fp_zip, &bin_dir, &["ffprobe"])?;
        let _ = fs::remove_file(&ff_zip);
        let _ = fs::remove_file(&fp_zip);

        if !bin_dir.join("ffmpeg").is_file() {
            bail!("解压后未找到 ffmpeg 可执行文件");
        }
        bin_dir.join("ffmpeg")
    };

    #[cfg(all(not(windows), not(target_os = "macos")))]
    let ffmpeg_bin: PathBuf = {
        bail!("当前操作系统请通过系统包管理器安装 ffmpeg");
    };

    on_progress(DecoderInstallProgress {
        decoder: "ffmpeg".to_string(),
        stage: "verifying".to_string(),
        percent: 92,
        downloaded_bytes: 0,
        total_bytes: 0,
        message: "正在校验 FFmpeg 版本与 ProRes RAW 解码能力...".to_string(),
    });

    let version = create_no_window_command(&ffmpeg_bin)
        .arg("-version")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
        });

    let prores_raw_supported = create_no_window_command(&ffmpeg_bin)
        .args(["-hide_banner", "-decoders"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("prores_raw"))
        .unwrap_or(false);

    let installed_str = ffmpeg_bin.to_string_lossy().to_string();
    let summary_msg = if prores_raw_supported {
        format!("已安装并配置 FFmpeg（支持 ProRes RAW）：{}", installed_str)
    } else {
        format!("已安装并配置 FFmpeg：{}", installed_str)
    };

    on_progress(DecoderInstallProgress {
        decoder: "ffmpeg".to_string(),
        stage: "done".to_string(),
        percent: 100,
        downloaded_bytes: 0,
        total_bytes: 0,
        message: summary_msg.clone(),
    });

    Ok(DecoderInstallResult {
        decoder: "ffmpeg".to_string(),
        installed_path: installed_str,
        version,
        prores_raw_supported,
        message: summary_msg,
    })
}

/// Return official installer/download URL for optional proprietary vendor tools (REDline, BRAW, Windows RAW Extension).
pub fn official_decoder_url(decoder: &str) -> Option<&'static str> {
    match decoder {
        "redline" => Some("https://www.red.com/downloads"),
        "braw" => Some("https://www.blackmagicdesign.com/products/blackmagicraw"),
        #[cfg(windows)]
        "win_raw" => Some("ms-windows-store://pdp/?productid=9NCTDW2W1BH8"),
        _ => None,
    }
}
