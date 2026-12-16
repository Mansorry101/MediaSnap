import { useEffect, useState, useRef } from 'react';
import { flushSync } from 'react-dom';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open, save } from '@tauri-apps/plugin-dialog';
import {
  Folder,
  FileOutput,
  Play,
  Square,
  RefreshCw,
  ExternalLink,
  Layers,
  Archive,
  Trash2,
  AlertTriangle,
  Download,
  Sun,
  Moon,
} from 'lucide-react';
import {
  LiquidGlassFilters,
  LiquidSwitch,
  LiquidSegmented,
  LiquidSlider,
  GlassButton,
} from './LiquidGlass';

interface ScanConfig {
  root_path: string;
  output_html: string;
  title: string | null;
  include_hidden: boolean;
  include_system: boolean;
  link_files: boolean;
  link_root: string;
  open_after_generate: boolean;
  enable_thumbnails: boolean;
  thumb_storage: 'embedded' | 'external_folder';
  thumb_width: number;
  thumb_quality: number;
  video_preview_mode: 'single_frame' | 'hover_scrub';
  scrub_frames: number;
  collapse_sequences: boolean;
  enable_thumb_cache: boolean;
  similarity_mode: 'off' | 'fast' | 'strict';
  r3d_quality: 'fast' | 'balanced' | 'high';
  disk_schedule: 'auto' | 'hdd' | 'ssd';
  seq_sample_threshold: number;
  max_workers: number | null;
  ffmpeg_path: string | null;
  ffprobe_path: string | null;
  redline_path: string | null;
}

interface DecoderInstallProgress {
  decoder: string;
  stage: string;
  percent: number;
  downloaded_bytes: number;
  total_bytes: number;
  message: string;
}

interface DecoderInstallResult {
  decoder: string;
  installed_path: string;
  version: string | null;
  prores_raw_supported: boolean;
  message: string;
}

interface DecoderStatus {
  libraw_version: string;
  ffmpeg_path: string | null;
  ffmpeg_version: string | null;
  prores_raw_supported: boolean;
  ffprobe_path: string | null;
  r3d_sdk_version: string | null;
  r3d_sdk_lib_dir: string | null;
  redline_path: string | null;
  windows_shell_available: boolean;
}

interface ScanProgress {
  phase: 'scanning' | 'decoding' | 'analyzing' | 'generating' | 'done' | 'cancelled';
  dirs_scanned: number;
  files_scanned: number;
  media_total: number;
  media_done: number;
  cache_hits: number;
  current_item: string;
  latest_thumb: string | null;
  elapsed_ms: number;
}

interface ScanSummary {
  output_html: string;
  thumbs_dir: string | null;
  auto_spilled?: boolean;
  share_zip?: string | null;
  total_dirs: number;
  total_files: number;
  total_sequences: number;
  total_size: number;
  thumbs_generated: number;
  cache_hits: number;
  output_bytes: number;
  elapsed_ms: number;
}

interface CacheStats {
  path: string;
  file_count: number;
  total_bytes: number;
}

const DEFAULT_CONFIG: ScanConfig = {
  root_path: '',
  output_html: '',
  title: '',
  include_hidden: false,
  include_system: false,
  link_files: true,
  link_root: '',
  open_after_generate: true,
  enable_thumbnails: true,
  thumb_storage: 'embedded',
  thumb_width: 320,
  thumb_quality: 72,
  video_preview_mode: 'hover_scrub',
  scrub_frames: 4,
  collapse_sequences: true,
  enable_thumb_cache: true,
  similarity_mode: 'off',
  r3d_quality: 'balanced',
  disk_schedule: 'auto',
  seq_sample_threshold: 200,
  max_workers: null,
  ffmpeg_path: null,
  ffprobe_path: null,
  redline_path: null,
};

function fmtBytes(b: number): string {
  if (!b || b <= 0) return '0 B';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  let v = b;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(i <= 1 ? 1 : 2)} ${u[i]}`;
}

function fmtEta(sec: number): string {
  if (!Number.isFinite(sec) || sec <= 0) return '';
  const s = Math.round(sec);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const r = s % 60;
  if (m < 60) return `${m}m ${r}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

const IS_WINDOWS =
  typeof navigator !== 'undefined' && /Win/i.test(navigator.platform || navigator.userAgent);

function pathSepFor(p: string): string {
  if (p.includes('\\') || /^[A-Za-z]:/.test(p)) return '\\';
  if (p.startsWith('/')) return '/';
  return IS_WINDOWS ? '\\' : '/';
}

export default function App() {
  const [tab, setTab] = useState<'main' | 'decoders'>('main');
  const [theme, setTheme] = useState<'light' | 'dark'>(() => {
    try {
      return localStorage.getItem('mediasnap_studio_theme') === 'dark' ? 'dark' : 'light';
    } catch {
      return 'light';
    }
  });
  const [cfg, setCfg] = useState<ScanConfig>(DEFAULT_CONFIG);
  const [decoders, setDecoders] = useState<DecoderStatus | null>(null);
  const [protocolRegistered, setProtocolRegistered] = useState(false);
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState<ScanProgress | null>(null);
  const [recentThumbs, setRecentThumbs] = useState<string[]>([]);
  const [summary, setSummary] = useState<ScanSummary | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [dragOver, setDragOver] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [cacheStats, setCacheStats] = useState<CacheStats | null>(null);
  const [packingZip, setPackingZip] = useState(false);
  const [clearingCache, setClearingCache] = useState(false);
  const [confirmClearOpen, setConfirmClearOpen] = useState(false);
  const [spillModal, setSpillModal] = useState<{ html: string; zip: string | null } | null>(null);
  const [installingDecoder, setInstallingDecoder] = useState<string | null>(null);
  const [installProgress, setInstallProgress] = useState<DecoderInstallProgress | null>(null);
  const [decoderNotice, setDecoderNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const loadedRef = useRef(false);

  const refreshCacheStats = async () => {
    try {
      const st = await invoke<CacheStats>('get_cache_stats');
      setCacheStats(st);
    } catch {
      // ignore outside Tauri
    }
  };

  const refreshDecoders = async (ffmpeg?: string | null, redline?: string | null) => {
    try {
      const st = await invoke<DecoderStatus>('check_decoders', {
        ffmpegPath: ffmpeg || null,
        redlinePath: redline || null,
      });
      setDecoders(st);
    } catch {
      // ignore outside Tauri
    }
  };

  useEffect(() => {
    (async () => {
      try {
        const saved = await invoke<ScanConfig | null>('load_settings');
        if (saved) {
          setCfg({ ...DEFAULT_CONFIG, ...saved });
          await refreshDecoders(saved.ffmpeg_path, saved.redline_path);
        } else {
          await refreshDecoders();
        }
        const proto = await invoke<boolean>('is_protocol_registered');
        setProtocolRegistered(proto);
        await refreshCacheStats();
      } catch {
        // ignore outside Tauri
      } finally {
        loadedRef.current = true;
      }
    })();

    const unlistenProgress = listen<ScanProgress>('scan-progress', (ev) => {
      const p = ev.payload;
      setProgress(p);
      if (p.latest_thumb) {
        setRecentThumbs((prev) => [p.latest_thumb!, ...prev].slice(0, 6));
      }
    });

    const unlistenInstall = listen<DecoderInstallProgress>('decoder-install-progress', (ev) => {
      setInstallProgress(ev.payload);
    });

    const unlistenDrop = listen<{ paths: string[] }>('tauri://drag-drop', (ev) => {
      setDragOver(false);
      if (ev.payload?.paths?.length) {
        applyRootFolder(ev.payload.paths[0]);
      }
    });
    const unlistenEnter = listen('tauri://drag-enter', () => setDragOver(true));
    const unlistenLeave = listen('tauri://drag-leave', () => setDragOver(false));

    const onContextMenu = (e: MouseEvent) => {
      const tag = (e.target as HTMLElement)?.tagName;
      if (tag !== 'INPUT' && tag !== 'TEXTAREA') {
        e.preventDefault();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (
        e.key === 'F5' ||
        ((e.ctrlKey || e.metaKey) && ['r', 'R', 'p', 'P'].includes(e.key))
      ) {
        e.preventDefault();
      }
    };
    window.addEventListener('contextmenu', onContextMenu);
    window.addEventListener('keydown', onKeyDown);

    return () => {
      window.removeEventListener('contextmenu', onContextMenu);
      window.removeEventListener('keydown', onKeyDown);
      unlistenProgress.then((f) => f());
      unlistenInstall.then((f) => f());
      unlistenDrop.then((f) => f());
      unlistenEnter.then((f) => f());
      unlistenLeave.then((f) => f());
    };
  }, []);

  const themeInitRef = useRef(false);
  const themeFallbackTimerRef = useRef<number | null>(null);

  const applyThemeChange = (next: 'light' | 'dark') => {
    if (next === theme) return;
    const commit = () => {
      document.documentElement.setAttribute('data-theme', next);
      flushSync(() => setTheme(next));
    };

    const docAny = document as Document & {
      startViewTransition?: (cb: () => void) => { finished: Promise<void> };
    };
    const reducedMotion =
      typeof window !== 'undefined' &&
      window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;

    if (!reducedMotion && typeof docAny.startViewTransition === 'function') {
      try {
        docAny.startViewTransition(commit);
      } catch {
        commit();
      }
    } else {
      if (!reducedMotion) {
        document.documentElement.classList.add('theme-transitioning');
        if (themeFallbackTimerRef.current) window.clearTimeout(themeFallbackTimerRef.current);
        themeFallbackTimerRef.current = window.setTimeout(() => {
          document.documentElement.classList.remove('theme-transitioning');
        }, 420);
      }
      commit();
    }
  };

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem('mediasnap_studio_theme', theme);
    } catch {
      // ignore
    }
    const animate = themeInitRef.current;
    themeInitRef.current = true;
    invoke('set_window_theme', { dark: theme === 'dark', animate }).catch(() => {});
  }, [theme]);

  useEffect(() => {
    if (!loadedRef.current) return;
    const t = setTimeout(() => {
      invoke('save_settings', { config: cfg }).catch(() => {});
    }, 300);
    return () => clearTimeout(t);
  }, [cfg]);

  const applyRootFolder = (folder: string) => {
    const sep = pathSepFor(folder);
    const cleaned = folder.replace(/[\\/]+$/, '');
    const baseName = cleaned.split(/[\\/]/).filter(Boolean).pop() || 'Drive';
    const safeName = baseName.replace(/[:*?"<>|]/g, '_');
    setCfg((prev) => ({
      ...prev,
      root_path: folder,
      link_root: folder,
      title: `Snapshot of ${folder}`,
      output_html: prev.output_html || `${cleaned || sep}${cleaned ? sep : ''}${safeName}_snapshot.html`,
    }));
  };

  const pickRootFolder = async () => {
    const selected = await open({ directory: true, multiple: false, title: '选择扫描根目录' });
    if (typeof selected === 'string') applyRootFolder(selected);
  };

  const pickOutputFile = async () => {
    const selected = await save({
      title: '输出 HTML 路径',
      defaultPath: cfg.output_html || 'snapshot.html',
      filters: [{ name: 'HTML Snapshot', extensions: ['html', 'htm'] }],
    });
    if (selected) setCfg((prev) => ({ ...prev, output_html: selected }));
  };

  const pickRedline = async () => {
    const selected = await open({
      title: IS_WINDOWS ? '选择 REDline.exe' : '选择 REDline 可执行文件',
      ...(IS_WINDOWS ? { filters: [{ name: 'REDline CLI', extensions: ['exe'] }] } : {}),
    });
    if (typeof selected === 'string') {
      setCfg((prev) => ({ ...prev, redline_path: selected }));
      refreshDecoders(cfg.ffmpeg_path, selected);
    }
  };

  const pickFfmpeg = async () => {
    const selected = await open({
      title: '选择 ffmpeg 可执行文件',
      ...(IS_WINDOWS ? { filters: [{ name: 'FFmpeg', extensions: ['exe'] }] } : {}),
    });
    if (typeof selected === 'string') {
      setCfg((prev) => ({ ...prev, ffmpeg_path: selected }));
      refreshDecoders(selected, cfg.redline_path);
    }
  };

  const handleAutoInstallFfmpeg = async () => {
    if (installingDecoder) return;
    setInstallingDecoder('ffmpeg');
    setDecoderNotice(null);
    setInstallProgress({
      decoder: 'ffmpeg',
      stage: 'resolving',
      percent: 3,
      downloaded_bytes: 0,
      total_bytes: 0,
      message: '准备下载官方静态 FFmpeg...',
    });
    try {
      const res = await invoke<DecoderInstallResult>('install_decoder', { decoder: 'ffmpeg' });
      setCfg((prev) => ({ ...prev, ffmpeg_path: res.installed_path }));
      await refreshDecoders(res.installed_path, cfg.redline_path);
      setDecoderNotice({ ok: true, text: res.message });
    } catch (e) {
      setDecoderNotice({ ok: false, text: '自动下载配置 FFmpeg 失败：' + String(e) });
    } finally {
      setInstallingDecoder(null);
    }
  };

  const handleOpenDecoderDownload = async (decoder: string, tip: string) => {
    try {
      await invoke('open_decoder_download', { decoder });
      setDecoderNotice({ ok: true, text: tip });
    } catch (e) {
      setDecoderNotice({ ok: false, text: String(e) });
    }
  };

  const toggleProtocol = async () => {
    try {
      const next = !protocolRegistered;
      await invoke('set_protocol_registration', { enable: next });
      setProtocolRegistered(next);
      setNotice(next ? '已注册 mediasnap:// 资源管理器定位协议' : '已注销定位协议');
      setTimeout(() => setNotice(null), 2600);
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const startScan = async () => {
    if (!cfg.root_path.trim()) {
      setErrorMsg('请先选择需要扫描的源目录');
      return;
    }
    const rootCleaned = cfg.root_path.replace(/[\\/]+$/, '');
    const sep = pathSepFor(cfg.root_path);
    const outPath =
      cfg.output_html.trim() || `${rootCleaned || sep}${rootCleaned ? sep : ''}snapshot.html`;
    const runCfg: ScanConfig = {
      ...cfg,
      output_html: outPath,
      title: cfg.title?.trim() ? cfg.title.trim() : null,
    };

    setTab('main');
    setErrorMsg(null);
    setSummary(null);
    setRecentThumbs([]);
    setProgress(null);
    setRunning(true);

    try {
      const res = await invoke<ScanSummary>('start_scan', { config: runCfg });
      setSummary(res);
      refreshCacheStats();
      if (res.auto_spilled) {
        setSpillModal({ html: res.output_html, zip: res.share_zip || null });
      }
      if (runCfg.open_after_generate) {
        await invoke('open_path_in_browser', { path: res.output_html });
      }
    } catch (e) {
      setErrorMsg(String(e));
    } finally {
      setRunning(false);
    }
  };

  const handlePackShareZip = async () => {
    if (!summary || packingZip) return;
    setPackingZip(true);
    setErrorMsg(null);
    try {
      const zipPath = await invoke<string>('pack_share_zip', {
        outputHtml: summary.output_html,
        thumbsDir: summary.thumbs_dir,
      });
      setSummary((prev) => (prev ? { ...prev, share_zip: zipPath } : prev));
      setNotice('已打包分享 ZIP：' + zipPath);
      setTimeout(() => setNotice(null), 4000);
    } catch (e) {
      setErrorMsg('打包 ZIP 失败：' + String(e));
    } finally {
      setPackingZip(false);
    }
  };

  const handleConfirmClearCache = async () => {
    setClearingCache(true);
    setErrorMsg(null);
    try {
      const cleared = await invoke<CacheStats>('clear_thumb_cache');
      setConfirmClearOpen(false);
      await refreshCacheStats();
      setNotice(`已清理 ${cleared.file_count.toLocaleString()} 个缓存文件（释放 ${fmtBytes(cleared.total_bytes)}）`);
      setTimeout(() => setNotice(null), 3500);
    } catch (e) {
      setErrorMsg('清理缓存失败：' + String(e));
      setConfirmClearOpen(false);
    } finally {
      setClearingCache(false);
    }
  };

  const cancelScan = async () => {
    await invoke('cancel_scan').catch(() => {});
  };

  const pct =
    progress && progress.phase === 'decoding' && progress.media_total > 0
      ? Math.round((progress.media_done / progress.media_total) * 88)
      : progress && progress.phase === 'analyzing' && progress.media_total > 0
        ? 88 + Math.round((progress.media_done / progress.media_total) * 8)
        : progress?.phase === 'generating'
          ? 97
          : progress?.phase === 'done'
            ? 100
            : running
              ? 10
              : 0;

  const phaseText = (p: ScanProgress | null) => {
    if (!p) return running ? '准备中' : '准备就绪';
    switch (p.phase) {
      case 'scanning': return '扫描目录';
      case 'decoding': return `正在解码 (${pct}%)`;
      case 'analyzing': return `相似查重 (${pct}%)`;
      case 'generating': return '写入快照';
      case 'done': return '已完成';
      case 'cancelled': return '已取消';
    }
  };

  const allowedWidths = [200, 280, 320, 480, 640];
  const snapWidth = allowedWidths.includes(cfg.thumb_width) ? cfg.thumb_width : 320;
  const allowedFrames = [2, 3, 4, 5, 6];
  const snapFrames = allowedFrames.includes(cfg.scrub_frames) ? cfg.scrub_frames : 4;

  return (
    <div className="window">
      <LiquidGlassFilters />

      <header className="topbar">
        <div className="topbar-left">
          <div className="app-id">
            <div className="app-mark"><Layers size={16} strokeWidth={2} /></div>
            <span className="app-name">MediaSnap</span>
            <span className="app-ver">v0.1</span>
          </div>

          <LiquidSegmented
            size="sm"
            value={tab}
            onChange={(v) => setTab(v)}
            options={[
              { value: 'main', label: '快照配置' },
              { value: 'decoders', label: '解码器与系统' },
            ]}
          />
        </div>

        <div className="topbar-right">
          <LiquidSegmented
            size="sm"
            value={theme}
            onChange={(v) => applyThemeChange(v)}
            options={[
              {
                value: 'light',
                label: (
                  <>
                    <Sun size={12} /> 浅色
                  </>
                ),
              },
              {
                value: 'dark',
                label: (
                  <>
                    <Moon size={12} /> 深色
                  </>
                ),
              },
            ]}
          />

          <GlassButton
            size="sm"
            disabled={running}
            onClick={() => {
              refreshCacheStats();
              setConfirmClearOpen(true);
            }}
            title="清理本地缩略图缓存（不影响任何原始素材文件）"
          >
            <Trash2 size={13} /> 清理缓存{cacheStats && cacheStats.total_bytes > 0 ? ` (${fmtBytes(cacheStats.total_bytes)})` : ''}
          </GlassButton>

          <GlassButton
            size="sm"
            onClick={toggleProtocol}
            title="注册后可在生成的 HTML 中直接点击「定位盘符」打开系统文件管理器高亮文件"
          >
            <span className={`dot ${protocolRegistered ? '' : 'warn'}`} />
            {protocolRegistered ? '定位协议：已启用' : '注册定位协议'}
          </GlassButton>
        </div>
      </header>

      {tab === 'main' ? (
        <div className="workspace">
          <div className={`form-pane ${dragOver ? 'drop-active' : ''}`}>
            {/* Card 1: Directory & Output */}
            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">目录与输出</span>
                <span className="apple-card-sub">支持直接拖放硬盘或文件夹</span>
              </div>
              <div className="apple-rows">
                <div className="apple-row">
                  <span className="apple-label">源目录</span>
                  <div className="apple-control">
                    <input
                      type="text"
                      className="lg-input"
                      placeholder="例如 E:\Shoot_Day01"
                      value={cfg.root_path}
                      onChange={(e) => setCfg({ ...cfg, root_path: e.target.value })}
                    />
                    <GlassButton size="sm" onClick={pickRootFolder} disabled={running}>
                      <Folder size={13} /> 浏览...
                    </GlassButton>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">输出文件</span>
                  <div className="apple-control">
                    <input
                      type="text"
                      className="lg-input"
                      placeholder="snapshot.html"
                      value={cfg.output_html}
                      onChange={(e) => setCfg({ ...cfg, output_html: e.target.value })}
                    />
                    <GlassButton size="sm" onClick={pickOutputFile} disabled={running}>
                      <FileOutput size={13} /> 另存为...
                    </GlassButton>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">页面标题</span>
                  <div className="apple-control">
                    <input
                      type="text"
                      className="lg-input"
                      placeholder="留空自动使用路径名称"
                      value={cfg.title || ''}
                      onChange={(e) => setCfg({ ...cfg, title: e.target.value })}
                    />
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">盘符链接</span>
                  <div className="apple-control">
                    <LiquidSwitch
                      checked={cfg.link_files}
                      onChange={(v) => setCfg({ ...cfg, link_files: v })}
                      ariaLabel="启用盘符链接"
                    />
                    <input
                      type="text"
                      className="lg-input"
                      disabled={!cfg.link_files}
                      placeholder="映射根路径，如 E:\ 或 \\NAS\Media\"
                      value={cfg.link_root}
                      onChange={(e) => setCfg({ ...cfg, link_root: e.target.value })}
                    />
                  </div>
                </div>
              </div>
            </section>

            {/* Card 2: Media Thumbnails & Decoding */}
            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">媒体缩略图与解码</span>
                <div className="apple-switch-item">
                  <span className="hint">启用预览与元数据</span>
                  <LiquidSwitch
                    checked={cfg.enable_thumbnails}
                    onChange={(v) => setCfg({ ...cfg, enable_thumbnails: v })}
                    ariaLabel="启用缩略图与元数据"
                  />
                </div>
              </div>

              <div className="apple-rows" style={{ opacity: cfg.enable_thumbnails ? 1 : 0.45 }}>
                <div className="apple-row">
                  <span className="apple-label">存储方式</span>
                  <div className="apple-control">
                    <LiquidSegmented
                      size="sm"
                      disabled={!cfg.enable_thumbnails}
                      value={cfg.thumb_storage}
                      onChange={(v) => setCfg({ ...cfg, thumb_storage: v })}
                      options={[
                        { value: 'embedded', label: '单文件内嵌' },
                        { value: 'external_folder', label: '外置目录 (_thumbs)' },
                      ]}
                    />
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">视频预览</span>
                  <div className="apple-control">
                    <LiquidSegmented
                      size="sm"
                      disabled={!cfg.enable_thumbnails}
                      value={cfg.video_preview_mode}
                      onChange={(v) => setCfg({ ...cfg, video_preview_mode: v })}
                      options={[
                        { value: 'hover_scrub', label: '多帧悬停滑帧' },
                        { value: 'single_frame', label: '单帧封面' },
                      ]}
                    />
                    {cfg.video_preview_mode === 'hover_scrub' && (
                      <LiquidSegmented
                        size="sm"
                        disabled={!cfg.enable_thumbnails}
                        value={snapFrames}
                        onChange={(v) => setCfg({ ...cfg, scrub_frames: v })}
                        options={[
                          { value: 2, label: '2 帧' },
                          { value: 3, label: '3 帧' },
                          { value: 4, label: '4 帧' },
                          { value: 5, label: '5 帧' },
                          { value: 6, label: '6 帧' },
                        ]}
                      />
                    )}
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">图像规格</span>
                  <div className="apple-control" style={{ gap: 14 }}>
                    <LiquidSegmented
                      size="sm"
                      disabled={!cfg.enable_thumbnails}
                      value={snapWidth}
                      onChange={(v) => setCfg({ ...cfg, thumb_width: v })}
                      options={[
                        { value: 200, label: '200px' },
                        { value: 280, label: '280px' },
                        { value: 320, label: '320px' },
                        { value: 480, label: '480px' },
                        { value: 640, label: '640px' },
                      ]}
                    />
                    <div className="lg-slider-wrap">
                      <span className="hint">WebP 质量</span>
                      <LiquidSlider
                        min={45}
                        max={92}
                        value={cfg.thumb_quality}
                        disabled={!cfg.enable_thumbnails}
                        width={108}
                        onChange={(v) => setCfg({ ...cfg, thumb_quality: v })}
                      />
                      <span className="lg-slider-val">{cfg.thumb_quality}%</span>
                    </div>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">R3D 档位</span>
                  <div className="apple-control">
                    <LiquidSegmented
                      size="sm"
                      disabled={!cfg.enable_thumbnails}
                      value={cfg.r3d_quality}
                      onChange={(v) => setCfg({ ...cfg, r3d_quality: v })}
                      options={[
                        { value: 'fast', label: '极速 1/16' },
                        { value: 'balanced', label: '均衡 1/8' },
                        { value: 'high', label: '高清 1/4' },
                      ]}
                    />
                    <span className="hint">
                      {cfg.r3d_quality === 'fast'
                        ? '最快速度，适合 8K 大盘快速扫图'
                        : cfg.r3d_quality === 'high'
                          ? '最高细节，适合 480–640px 大缩略图'
                          : '兼顾清晰度与解码速度'}
                    </span>
                  </div>
                </div>
              </div>
            </section>

            {/* Card 3: Scanning & Similarity */}
            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">扫描与相似文件检测</span>
                <span className="apple-card-sub">DNG/TIFF 序列折叠可在 HTML 内随时开关</span>
              </div>
              <div className="apple-rows">
                <div className="apple-row">
                  <span className="apple-label">分片与缓存</span>
                  <div className="apple-control" style={{ gap: 18 }}>
                    <div className="apple-switch-item">
                      <LiquidSwitch
                        checked={cfg.enable_thumb_cache}
                        onChange={(v) => setCfg({ ...cfg, enable_thumb_cache: v })}
                        ariaLabel="启用增量缩略图缓存"
                      />
                      <span>启用缩略图缓存</span>
                    </div>
                    <div className="apple-switch-item">
                      <LiquidSwitch
                        checked={cfg.collapse_sequences}
                        onChange={(v) => setCfg({ ...cfg, collapse_sequences: v })}
                        ariaLabel="归并 R3D 多段分片"
                      />
                      <span>归并 R3D 分片</span>
                    </div>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">相似检测</span>
                  <div className="apple-control">
                    <LiquidSegmented
                      size="sm"
                      value={cfg.similarity_mode}
                      onChange={(v) => setCfg({ ...cfg, similarity_mode: v })}
                      options={[
                        { value: 'off', label: '关闭' },
                        { value: 'fast', label: '快速相似' },
                        { value: 'strict', label: '严格校验' },
                      ]}
                    />
                    <span className="hint">
                      {cfg.similarity_mode === 'off'
                        ? '默认关闭；开启后可在离线 HTML 中全盘跨目录查重'
                        : cfg.similarity_mode === 'fast'
                          ? '同大小首/中/尾 BLAKE3 + 多帧视觉指纹'
                          : '碰撞文件补做全量 BLAKE3 校验 + 多帧视觉指纹'}
                    </span>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">文件属性</span>
                  <div className="apple-control" style={{ gap: 18 }}>
                    <div className="apple-switch-item">
                      <LiquidSwitch
                        checked={cfg.include_hidden}
                        onChange={(v) => setCfg({ ...cfg, include_hidden: v })}
                        ariaLabel="包含隐藏文件"
                      />
                      <span>包含隐藏文件</span>
                    </div>
                    <div className="apple-switch-item">
                      <LiquidSwitch
                        checked={cfg.include_system}
                        onChange={(v) => setCfg({ ...cfg, include_system: v })}
                        ariaLabel="包含系统文件"
                      />
                      <span>包含系统文件</span>
                    </div>
                  </div>
                </div>
              </div>
            </section>
          </div>

          {/* Right Monitor Rail */}
          <aside className="inspector">
            <div className="insp-head">
              <span>{phaseText(progress)}</span>
              <span style={{ fontVariantNumeric: 'tabular-nums', fontSize: 12.5, fontWeight: 400, color: 'var(--text-secondary)' }}>
                {(() => {
                  if (!progress) return '0.0s';
                  const sec = progress.elapsed_ms / 1000;
                  if (
                    running &&
                    progress.phase === 'decoding' &&
                    progress.media_done >= 3 &&
                    progress.media_total > progress.media_done &&
                    sec >= 0.8
                  ) {
                    const rate = progress.media_done / sec;
                    const rem = (progress.media_total - progress.media_done) / rate;
                    return `${rate.toFixed(1)} 项/s · 剩 ${fmtEta(rem)}`;
                  }
                  return `${sec.toFixed(1)}s`;
                })()}
              </span>
            </div>

            <div className="insp-body">
              <div>
                <div className="prog-track">
                  <div className="prog-fill" style={{ width: `${pct}%` }} />
                </div>
                <div className="prog-file" style={{ marginTop: 7 }} title={progress?.current_item || ''}>
                  {progress?.current_item || '等待开始任务'}
                </div>
              </div>

              <div className="kv-table">
                <div className="kv-cell">
                  <span className="kv-k">目录</span>
                  <span className="kv-v">{progress?.dirs_scanned ?? summary?.total_dirs ?? 0}</span>
                </div>
                <div className="kv-cell">
                  <span className="kv-k">文件条目</span>
                  <span className="kv-v">{progress?.files_scanned ?? summary?.total_files ?? 0}</span>
                </div>
                <div className="kv-cell">
                  <span className="kv-k">缩略图</span>
                  <span className="kv-v">
                    {progress && progress.media_total > 0
                      ? `${progress.media_done}/${progress.media_total}`
                      : summary?.thumbs_generated ?? 0}
                  </span>
                </div>
                <div className="kv-cell">
                  <span className="kv-k">缓存命中</span>
                  <span className="kv-v">{progress?.cache_hits ?? summary?.cache_hits ?? 0}</span>
                </div>
              </div>

              {notice && <div className="notice ok">{notice}</div>}
              {errorMsg && <div className="notice err">{errorMsg}</div>}

              {summary && (
                <div className="notice ok">
                  <div style={{ fontWeight: 600, marginBottom: 4 }}>
                    快照已生成（{(summary.elapsed_ms / 1000).toFixed(2)}s）
                  </div>
                  <div style={{ color: 'var(--text-secondary)', wordBreak: 'break-all', marginBottom: 10, fontSize: 12 }}>
                    {fmtBytes(summary.output_bytes)} · 共 {summary.total_files.toLocaleString()} 项（{summary.total_sequences} 序列），数据量 {fmtBytes(summary.total_size)}
                  </div>
                  {summary.auto_spilled && (
                    <div style={{ color: '#A66000', fontSize: 11.5, marginBottom: 8 }}>
                      缩略图超出单文件上限，已自动转外置目录{summary.share_zip ? '并打包分享 ZIP' : ''}以防浏览器崩溃。
                    </div>
                  )}
                  <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                    <GlassButton
                      size="sm"
                      variant="primary"
                      onClick={() => invoke('open_path_in_browser', { path: summary.output_html })}
                    >
                      <ExternalLink size={12} /> 打开快照
                    </GlassButton>
                    <GlassButton
                      size="sm"
                      onClick={() => invoke('reveal_in_explorer', { path: summary.output_html })}
                    >
                      定位 HTML
                    </GlassButton>
                    {summary.share_zip ? (
                      <GlassButton
                        size="sm"
                        onClick={() => invoke('reveal_in_explorer', { path: summary.share_zip! })}
                      >
                        <Archive size={12} /> 定位 ZIP
                      </GlassButton>
                    ) : summary.thumbs_dir ? (
                      <GlassButton
                        size="sm"
                        disabled={packingZip}
                        onClick={handlePackShareZip}
                      >
                        <Archive size={12} /> {packingZip ? '正在打包...' : '打包 ZIP'}
                      </GlassButton>
                    ) : null}
                  </div>
                </div>
              )}

              <div>
                <div className="hint" style={{ marginBottom: 8, fontWeight: 500 }}>最近解码预览</div>
                {recentThumbs.length > 0 ? (
                  <div className="preview-grid">
                    {recentThumbs.map((src, i) => (
                      <div className="preview-tile" key={i}>
                        <img src={src} alt="" />
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="empty-preview">
                    <span>开始扫描后将在此实时显示</span>
                    <span>RAW / 视频抽帧缩略图</span>
                  </div>
                )}
              </div>
            </div>
          </aside>
        </div>
      ) : (
        /* Decoders & System Tab */
        <div className="workspace">
          <div className="form-pane">
            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">专业格式解码引擎</span>
                <div style={{ display: 'flex', gap: 8 }}>
                  {decoders && (!decoders.ffmpeg_path || !decoders.prores_raw_supported) && (
                    <GlassButton
                      size="sm"
                      variant="primary"
                      disabled={!!installingDecoder || running}
                      onClick={handleAutoInstallFfmpeg}
                    >
                      <Download size={12} />{' '}
                      {installingDecoder === 'ffmpeg'
                        ? '正在自动下载配置...'
                        : decoders.ffmpeg_path
                          ? '一键升级 FFmpeg'
                          : '一键下载配置 FFmpeg'}
                    </GlassButton>
                  )}
                  <GlassButton
                    size="sm"
                    disabled={!!installingDecoder}
                    onClick={() => refreshDecoders(cfg.ffmpeg_path, cfg.redline_path)}
                  >
                    <RefreshCw size={12} /> 重新检测
                  </GlassButton>
                </div>
              </div>

              {decoders && (!decoders.ffmpeg_path || !decoders.prores_raw_supported) && !installingDecoder && (
                <div className="notice warn" style={{ margin: '0 18px 12px' }}>
                  {!decoders.ffmpeg_path
                    ? '当前未检测到 FFmpeg / FFprobe，视频与 ProRes RAW 缩略图将无法解码。点击右上角「一键下载配置 FFmpeg」即可自动拉取官方静态版本并完成配置（无需管理员权限）。'
                    : '当前 FFmpeg 版本暂不支持原生 ProRes RAW 解码，点击「一键升级 FFmpeg」可自动下载并配置最新静态版。'}
                </div>
              )}

              {installingDecoder && installProgress && (
                <div className="install-box">
                  <div className="install-box-head">
                    <span>{installProgress.message}</span>
                    <span className="install-pct">{installProgress.percent}%</span>
                  </div>
                  <div className="prog-track">
                    <div className="prog-fill" style={{ width: `${installProgress.percent}%` }} />
                  </div>
                </div>
              )}

              {decoderNotice && (
                <div className={`notice ${decoderNotice.ok ? 'ok' : 'err'}`} style={{ margin: '0 18px 12px' }}>
                  {decoderNotice.text}
                </div>
              )}

              <div className="decoder-list">
                <div className="decoder-item">
                  <div>
                    <div className="decoder-name">LibRaw 静态内核</div>
                    <div className="decoder-fmt">ARW · NEF · CR2 · CR3 · DNG</div>
                  </div>
                  <div className="decoder-meta">
                    <span className="tag ok">已内置</span>
                    <span className="decoder-path">v{decoders?.libraw_version || '0.22.3'}（内嵌预览 + 半尺寸解拜耳）</span>
                  </div>
                  <div className="diag-ops"><span className="hint">开箱即用</span></div>
                </div>

                <div className="decoder-item">
                  <div>
                    <div className="decoder-name">RED R3D SDK</div>
                    <div className="decoder-fmt">RED .R3D (IPP2) · Nikon .NEV</div>
                  </div>
                  <div className="decoder-meta">
                    {decoders?.r3d_sdk_version ? (
                      <span className="tag ok">原生就绪</span>
                    ) : (
                      <span className="tag warn">回退模式</span>
                    )}
                    <span className="decoder-path">
                      {decoders?.r3d_sdk_version
                        ? decoders.r3d_sdk_version.split('[')[0].trim()
                        : '未加载 REDR3D 运行库，将自动回退到 REDline / 代理 / 系统预览'}
                    </span>
                  </div>
                  <div className="diag-ops">
                    <span className="hint">{decoders?.r3d_sdk_version ? '内置原生' : '可选扩展'}</span>
                  </div>
                </div>

                <div className="decoder-item">
                  <div>
                    <div className="decoder-name">FFmpeg / FFprobe</div>
                    <div className="decoder-fmt">ProRes RAW · HEVC · MXF · DNxHR</div>
                  </div>
                  <div className="decoder-meta">
                    {decoders?.ffmpeg_path ? (
                      <span className={`tag ${decoders.prores_raw_supported ? 'ok' : 'warn'}`}>
                        {decoders.prores_raw_supported ? '含 ProRes RAW' : '版本偏旧'}
                      </span>
                    ) : (
                      <span className="tag warn">未安装</span>
                    )}
                    <span className="decoder-path">
                      {decoders?.ffmpeg_path || '未检测到，可点击右侧一键自动下载配置'}
                    </span>
                  </div>
                  <div className="diag-ops">
                    <GlassButton
                      size="sm"
                      variant={!decoders?.ffmpeg_path || !decoders?.prores_raw_supported ? 'primary' : 'default'}
                      disabled={!!installingDecoder || running}
                      onClick={handleAutoInstallFfmpeg}
                    >
                      <Download size={12} />{' '}
                      {!decoders?.ffmpeg_path ? '自动下载' : !decoders.prores_raw_supported ? '自动升级' : '重新下载'}
                    </GlassButton>
                    <GlassButton size="sm" disabled={!!installingDecoder} onClick={pickFfmpeg}>
                      指定...
                    </GlassButton>
                  </div>
                </div>

                <div className="decoder-item">
                  <div>
                    <div className="decoder-name">REDline CLI</div>
                    <div className="decoder-fmt">RED .R3D 备用命令行通道</div>
                  </div>
                  <div className="decoder-meta">
                    <span className={`tag ${decoders?.redline_path || decoders?.r3d_sdk_version ? 'ok' : 'warn'}`}>
                      {decoders?.redline_path ? '已就绪' : decoders?.r3d_sdk_version ? 'SDK 接管' : '回退模式'}
                    </span>
                    <span className="decoder-path">
                      {decoders?.redline_path ||
                        (decoders?.r3d_sdk_version
                          ? '已由原生 RED R3D SDK 直接解码，无需额外安装 REDCINE-X PRO'
                          : '未安装 REDCINE-X 时自动走：伴生代理 → 系统预览 → 元数据头')}
                    </span>
                  </div>
                  <div className="diag-ops">
                    {!decoders?.redline_path && (
                      <GlassButton
                        size="sm"
                        onClick={() =>
                          handleOpenDecoderDownload(
                            'redline',
                            '已打开 RED 官方下载页，安装 REDCINE-X PRO 后点击「重新检测」即可自动识别 REDline。',
                          )
                        }
                      >
                        官方下载
                      </GlassButton>
                    )}
                    <GlassButton size="sm" onClick={pickRedline}>指定...</GlassButton>
                  </div>
                </div>

                <div className="decoder-item">
                  <div>
                    <div className="decoder-name">
                      {decoders?.windows_shell_available ? 'Windows Shell COM' : 'macOS Quick Look'}
                    </div>
                    <div className="decoder-fmt">BRAW · HEIC · PSD 系统扩展</div>
                  </div>
                  <div className="decoder-meta">
                    <span className="tag blue">已启用</span>
                    <span className="decoder-path">
                      {decoders?.windows_shell_available
                        ? 'IShellItemImageFactory 原生回退通道（支持已安装的 BRAW / RAW 扩展）'
                        : 'qlmanage 系统原生缩略图回退通道'}
                    </span>
                  </div>
                  <div className="diag-ops">
                    <GlassButton
                      size="sm"
                      onClick={() =>
                        handleOpenDecoderDownload(
                          'braw',
                          '已打开 Blackmagic RAW 官方下载页，安装后系统可直接预览 .braw 文件。',
                        )
                      }
                    >
                      BRAW 扩展
                    </GlassButton>
                    {decoders?.windows_shell_available && (
                      <GlassButton
                        size="sm"
                        onClick={() =>
                          handleOpenDecoderDownload(
                            'win_raw',
                            '已唤起 Microsoft Store「原始图像扩展」安装页面。',
                          )
                        }
                      >
                        系统 RAW
                      </GlassButton>
                    )}
                  </div>
                </div>
              </div>
            </section>

            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">性能调度与序列抽样</span>
              </div>
              <div className="apple-rows">
                <div className="apple-row">
                  <span className="apple-label">序列抽样阈值</span>
                  <div className="apple-control">
                    <input
                      type="number"
                      className="lg-input"
                      style={{ width: 96, flex: 'none' }}
                      min={0}
                      max={10000}
                      step={50}
                      value={cfg.seq_sample_threshold}
                      onChange={(e) => {
                        const v = Math.max(0, Math.min(10000, Number(e.target.value) || 0));
                        setCfg({ ...cfg, seq_sample_threshold: v });
                      }}
                    />
                    <span className="hint">帧 / 单目录（默认 200；0 = 全部逐张解码；所有条目均保留，HTML 内可实时开关序列折叠）</span>
                  </div>
                </div>

                <div className="apple-row">
                  <span className="apple-label">磁盘 I/O 调度</span>
                  <div className="apple-control">
                    <LiquidSegmented
                      size="sm"
                      value={cfg.disk_schedule}
                      onChange={(v) => setCfg({ ...cfg, disk_schedule: v })}
                      options={[
                        { value: 'auto', label: '自动识别' },
                        { value: 'hdd', label: '机械盘 HDD' },
                        { value: 'ssd', label: '固态盘 SSD' },
                      ]}
                    />
                    <span className="hint">大容量机械盘建议选自动或 HDD，避免跨目录抢磁头掉速</span>
                  </div>
                </div>
              </div>
            </section>

            <section className="apple-card">
              <div className="apple-card-head">
                <span className="apple-card-title">缓存与系统集成</span>
              </div>
              <div className="apple-rows">
                <div className="apple-row">
                  <span className="apple-label">缩略图缓存</span>
                  <div className="apple-control">
                    <span>
                      {cacheStats
                        ? `${cacheStats.file_count.toLocaleString()} 个文件 · 占用 ${fmtBytes(cacheStats.total_bytes)}`
                        : '读取中...'}
                    </span>
                    <GlassButton
                      size="sm"
                      variant="danger"
                      disabled={running || clearingCache}
                      onClick={() => {
                        refreshCacheStats();
                        setConfirmClearOpen(true);
                      }}
                    >
                      <Trash2 size={12} /> 清理全部缓存
                    </GlassButton>
                  </div>
                </div>
                {cacheStats && (
                  <div className="apple-row">
                    <span className="apple-label">缓存位置</span>
                    <span className="hint" style={{ wordBreak: 'break-all' }}>{cacheStats.path}</span>
                  </div>
                )}
                <div className="apple-row">
                  <span className="apple-label">mediasnap://</span>
                  <div className="apple-control">
                    <GlassButton size="sm" onClick={toggleProtocol}>
                      {protocolRegistered ? '注销协议' : '注册定位协议（当前用户，无需管理员）'}
                    </GlassButton>
                    <span className="hint">在离线 HTML 快照中点击「定位盘符」可直接调起文件管理器高亮原文件</span>
                  </div>
                </div>
              </div>
            </section>
          </div>
        </div>
      )}

      <footer className="statusbar">
        <div className="status-left">
          <div className="apple-switch-item">
            <LiquidSwitch
              checked={cfg.open_after_generate}
              onChange={(v) => setCfg({ ...cfg, open_after_generate: v })}
              ariaLabel="生成后自动打开快照"
            />
            <span style={{ fontSize: 13 }}>生成后自动打开</span>
          </div>

          <button
            className="engine-summary"
            type="button"
            onClick={() => setTab('decoders')}
            title="点击查看或一键下载配置专业格式解码器"
          >
            <span className={`dot ${decoders?.ffmpeg_path && decoders?.prores_raw_supported ? '' : 'warn'}`} />
            LibRaw {decoders?.libraw_version?.split('-')[0] || '0.22.3'}
            {' · '}
            R3D SDK {decoders?.r3d_sdk_version ? '9.2 就绪' : decoders?.redline_path ? 'REDline' : '回退'}
            {' · '}
            FFmpeg {decoders?.ffmpeg_path ? (decoders.prores_raw_supported ? '就绪 (ProRes RAW)' : '需升级') : '缺失（点此下载）'}
          </button>
        </div>

        <div style={{ display: 'flex', gap: 8 }}>
          {running ? (
            <GlassButton size="lg" variant="danger" onClick={cancelScan}>
              <Square size={13} /> 取消扫描
            </GlassButton>
          ) : (
            <GlassButton size="lg" variant="primary" onClick={startScan}>
              <Play size={14} fill="currentColor" /> 开始生成快照
            </GlassButton>
          )}
        </div>
      </footer>

      {/* Modal 1: Auto-Spill + Share ZIP Notice */}
      {spillModal && (
        <div className="dialog-backdrop" onClick={() => setSpillModal(null)}>
          <div className="dialog" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-head">
              <Archive size={16} /> 已自动打包为分享 ZIP
            </div>
            <div className="dialog-body">
              <div>
                您选择了「单文件内嵌」，但本次生成的缩略图总体积超过浏览器单文件安全上限（120 MB）。为防止网页打开时内存溢出崩溃，程序已自动将缩略图存放至同级 <code>_thumbs</code> 文件夹，并打包好可直接发送给对方的 ZIP 文件：
              </div>
              {spillModal.zip && <div className="dialog-path">{spillModal.zip}</div>}
              <div className="hint">
                发给别人时直接发送此 ZIP 文件，对方解压后双击 HTML 即可完整查看全部缩略图与目录。
              </div>
            </div>
            <div className="dialog-foot">
              <GlassButton
                size="sm"
                onClick={() => {
                  invoke('open_path_in_browser', { path: spillModal.html });
                  setSpillModal(null);
                }}
              >
                <ExternalLink size={12} /> 打开快照
              </GlassButton>
              {spillModal.zip && (
                <GlassButton
                  size="sm"
                  variant="primary"
                  onClick={() => {
                    invoke('reveal_in_explorer', { path: spillModal.zip! });
                    setSpillModal(null);
                  }}
                >
                  <Archive size={12} /> 定位分享 ZIP
                </GlassButton>
              )}
              <GlassButton size="sm" onClick={() => setSpillModal(null)}>
                知道了
              </GlassButton>
            </div>
          </div>
        </div>
      )}

      {/* Modal 2: Clear Thumbnail Cache 2-Step Confirmation */}
      {confirmClearOpen && (
        <div className="dialog-backdrop" onClick={() => !clearingCache && setConfirmClearOpen(false)}>
          <div className="dialog" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-head">
              <AlertTriangle size={16} color="#FF9F0A" /> 确认清理缩略图缓存
            </div>
            <div className="dialog-body">
              <div>确定要清空 MediaSnap 的全部本地缩略图缓存吗？</div>
              {cacheStats && (
                <div className="dialog-path">
                  当前占用：{fmtBytes(cacheStats.total_bytes)}（{cacheStats.file_count.toLocaleString()} 个缓存文件）
                  <br />
                  路径：{cacheStats.path}
                </div>
              )}
              <div className="hint">
                清理缓存仅删除软件加速用的临时缩略图，不会删除或修改您硬盘上的任何原始照片、视频或已生成的 HTML 快照。
              </div>
            </div>
            <div className="dialog-foot">
              <GlassButton size="sm" disabled={clearingCache} onClick={() => setConfirmClearOpen(false)}>
                取消
              </GlassButton>
              <GlassButton size="sm" variant="danger" disabled={clearingCache} onClick={handleConfirmClearCache}>
                <Trash2 size={12} /> {clearingCache ? '正在清理...' : '确认清理缓存'}
              </GlassButton>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
