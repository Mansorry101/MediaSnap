import { useEffect, useState, useRef } from 'react';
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
  SlidersHorizontal,
  Cpu,
  Layers,
  Archive,
  Trash2,
  AlertTriangle,
  Download,
} from 'lucide-react';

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

export default function App() {
  const [tab, setTab] = useState<'main' | 'decoders'>('main');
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

  useEffect(() => {
    if (!loadedRef.current) return;
    const t = setTimeout(() => {
      invoke('save_settings', { config: cfg }).catch(() => {});
    }, 300);
    return () => clearTimeout(t);
  }, [cfg]);

  const applyRootFolder = (folder: string) => {
    const cleaned = folder.replace(/[\\/]+$/, '');
    const baseName = cleaned.split(/[\\/]/).filter(Boolean).pop() || 'Drive';
    const safeName = baseName.replace(/[:*?"<>|]/g, '_');
    setCfg((prev) => ({
      ...prev,
      root_path: folder,
      link_root: folder,
      title: `Snapshot of ${folder}`,
      output_html: prev.output_html || `${cleaned}\\${safeName}_snapshot.html`,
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
      title: '选择 REDline.exe',
      filters: [{ name: 'REDline CLI', extensions: ['exe'] }],
    });
    if (typeof selected === 'string') {
      setCfg((prev) => ({ ...prev, redline_path: selected }));
      refreshDecoders(cfg.ffmpeg_path, selected);
    }
  };

  const pickFfmpeg = async () => {
    const selected = await open({
      title: '选择 ffmpeg 可执行文件',
      filters: [{ name: 'FFmpeg', extensions: ['exe'] }],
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
    const outPath = cfg.output_html.trim() || `${cfg.root_path.replace(/[\\/]+$/, '')}\\snapshot.html`;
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
    if (!p) return running ? '准备中' : '就绪';
    switch (p.phase) {
      case 'scanning': return '扫描目录';
      case 'decoding': return `解码媒体 (${pct}%)`;
      case 'analyzing': return `内容查重 (${pct}%)`;
      case 'generating': return '写入 HTML';
      case 'done': return '已完成';
      case 'cancelled': return '已取消';
    }
  };

  return (
    <div className="window">
      <header className="topbar">
        <div className="topbar-left">
          <div className="app-id">
            <div className="app-mark"><Layers size={12} strokeWidth={1.8} /></div>
            <span className="app-name">MediaSnap</span>
            <span className="app-ver">v0.1</span>
          </div>
          <nav className="nav-tabs">
            <button
              className={`nav-tab ${tab === 'main' ? 'active' : ''}`}
              onClick={() => setTab('main')}
            >
              <SlidersHorizontal size={13} strokeWidth={1.7} /> 快照配置
            </button>
            <button
              className={`nav-tab ${tab === 'decoders' ? 'active' : ''}`}
              onClick={() => setTab('decoders')}
            >
              <Cpu size={13} strokeWidth={1.7} /> 解码器与系统
            </button>
          </nav>
        </div>

        <div className="topbar-right">
          <button
            className="btn btn-sm"
            disabled={running}
            onClick={() => {
              refreshCacheStats();
              setConfirmClearOpen(true);
            }}
            title="清理本地缩略图缓存（不影响任何原始素材文件）"
          >
            <Trash2 size={12} /> 清理缓存{cacheStats && cacheStats.total_bytes > 0 ? ` (${fmtBytes(cacheStats.total_bytes)})` : ''}
          </button>
          <button
            className="btn btn-sm"
            onClick={toggleProtocol}
            title="注册后可在生成的 HTML 中直接点击「定位盘符」打开 Windows 资源管理器高亮文件"
          >
            <span className={`dot ${protocolRegistered ? '' : 'warn'}`} />
            {protocolRegistered ? '定位协议：已启用' : '注册定位协议'}
          </button>
        </div>
      </header>

      {tab === 'main' ? (
        <div className="workspace">
          {/* Left: Structured Native Form */}
          <div className={`form-pane ${dragOver ? 'drop-active' : ''}`}>
            <section className="section">
              <div className="section-title">
                <span>目录与输出</span>
                <span className="hint">可直接拖放文件夹至此窗口</span>
              </div>
              <div className="form-rows">
                <div className="form-row">
                  <label className="form-label">源目录</label>
                  <div className="control-group">
                    <input
                      type="text"
                      className="input mono"
                      placeholder="例如 E:\Shoot_Day01"
                      value={cfg.root_path}
                      onChange={(e) => setCfg({ ...cfg, root_path: e.target.value })}
                    />
                    <button className="btn" onClick={pickRootFolder} disabled={running}>
                      <Folder size={13} /> 浏览...
                    </button>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">输出文件</label>
                  <div className="control-group">
                    <input
                      type="text"
                      className="input mono"
                      placeholder="snapshot.html"
                      value={cfg.output_html}
                      onChange={(e) => setCfg({ ...cfg, output_html: e.target.value })}
                    />
                    <button className="btn" onClick={pickOutputFile} disabled={running}>
                      <FileOutput size={13} /> 另存为...
                    </button>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">页面标题</label>
                  <div className="control-group">
                    <input
                      type="text"
                      className="input"
                      placeholder="留空自动使用路径名称"
                      value={cfg.title || ''}
                      onChange={(e) => setCfg({ ...cfg, title: e.target.value })}
                    />
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">盘符链接</label>
                  <div className="control-group">
                    <label className="chk" style={{ marginRight: 6 }}>
                      <input
                        type="checkbox"
                        checked={cfg.link_files}
                        onChange={(e) => setCfg({ ...cfg, link_files: e.target.checked })}
                      />
                      启用
                    </label>
                    <input
                      type="text"
                      className="input mono"
                      disabled={!cfg.link_files}
                      placeholder="映射根路径，如 E:\ 或 \\NAS\Media\"
                      value={cfg.link_root}
                      onChange={(e) => setCfg({ ...cfg, link_root: e.target.value })}
                    />
                  </div>
                </div>
              </div>
            </section>

            <section className="section">
              <div className="section-title">
                <span>媒体缩略图与预览</span>
                <label className="chk">
                  <input
                    type="checkbox"
                    checked={cfg.enable_thumbnails}
                    onChange={(e) => setCfg({ ...cfg, enable_thumbnails: e.target.checked })}
                  />
                  启用缩略图与元数据
                </label>
              </div>

              <div className="form-rows" style={{ opacity: cfg.enable_thumbnails ? 1 : 0.45 }}>
                <div className="form-row">
                  <label className="form-label">存储方式</label>
                  <div className="control-inline">
                    <div className="seg">
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.thumb_storage === 'embedded' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, thumb_storage: 'embedded' })}
                      >
                        单文件内嵌 (WebP)
                      </button>
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.thumb_storage === 'external_folder' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, thumb_storage: 'external_folder' })}
                      >
                        外置目录 (_thumbs/)
                      </button>
                    </div>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">视频预览</label>
                  <div className="control-inline">
                    <div className="seg">
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.video_preview_mode === 'hover_scrub' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, video_preview_mode: 'hover_scrub' })}
                      >
                        多帧悬停滑帧
                      </button>
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.video_preview_mode === 'single_frame' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, video_preview_mode: 'single_frame' })}
                      >
                        单帧封面
                      </button>
                    </div>

                    {cfg.video_preview_mode === 'hover_scrub' && (
                      <div className="control-group">
                        <span className="hint">抽帧数</span>
                        <select
                          className="select"
                          disabled={!cfg.enable_thumbnails}
                          value={cfg.scrub_frames}
                          onChange={(e) => setCfg({ ...cfg, scrub_frames: Number(e.target.value) })}
                        >
                          <option value={2}>2 帧</option>
                          <option value={3}>3 帧</option>
                          <option value={4}>4 帧</option>
                          <option value={5}>5 帧</option>
                          <option value={6}>6 帧</option>
                        </select>
                      </div>
                    )}
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">图像规格</label>
                  <div className="control-inline">
                    <div className="control-group">
                      <span className="hint">宽度</span>
                      <select
                        className="select"
                        disabled={!cfg.enable_thumbnails}
                        value={cfg.thumb_width}
                        onChange={(e) => setCfg({ ...cfg, thumb_width: Number(e.target.value) })}
                      >
                        <option value={200}>200 px（极简）</option>
                        <option value={280}>280 px（紧凑）</option>
                        <option value={320}>320 px（标准）</option>
                        <option value={480}>480 px（高清）</option>
                        <option value={640}>640 px（大图）</option>
                      </select>
                    </div>
                    <div className="range-wrap">
                      <span className="hint">WebP 质量</span>
                      <input
                        type="range"
                        disabled={!cfg.enable_thumbnails}
                        min={45}
                        max={92}
                        value={cfg.thumb_quality}
                        onChange={(e) => setCfg({ ...cfg, thumb_quality: Number(e.target.value) })}
                      />
                      <span className="range-val">{cfg.thumb_quality}%</span>
                    </div>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">R3D 档位</label>
                  <div className="control-inline">
                    <div className="seg">
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.r3d_quality === 'fast' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, r3d_quality: 'fast' })}
                      >
                        极速 (1/16)
                      </button>
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.r3d_quality === 'balanced' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, r3d_quality: 'balanced' })}
                      >
                        均衡 (1/8)
                      </button>
                      <button
                        type="button"
                        disabled={!cfg.enable_thumbnails}
                        className={`seg-btn ${cfg.r3d_quality === 'high' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, r3d_quality: 'high' })}
                      >
                        高清 (1/4)
                      </button>
                    </div>
                    <span className="hint">
                      {cfg.r3d_quality === 'fast'
                        ? '最快速度，适合 8K 大盘快速扫图'
                        : cfg.r3d_quality === 'high'
                          ? '最高细节，适合 480–640px 大缩略图'
                          : '默认推荐，兼顾清晰度与解码速度'}
                    </span>
                  </div>
                </div>
              </div>
            </section>

            <section className="section">
              <div className="section-title">
                <span>扫描与归并规则</span>
              </div>
              <div className="form-rows">
                <div className="form-row">
                  <label className="form-label">分片与缓存</label>
                  <div className="control-inline">
                    <label className="chk">
                      <input
                        type="checkbox"
                        checked={cfg.collapse_sequences}
                        onChange={(e) => setCfg({ ...cfg, collapse_sequences: e.target.checked })}
                      />
                      归并 R3D 多段分片
                    </label>
                    <label className="chk">
                      <input
                        type="checkbox"
                        checked={cfg.enable_thumb_cache}
                        onChange={(e) => setCfg({ ...cfg, enable_thumb_cache: e.target.checked })}
                      />
                      启用增量缩略图缓存
                    </label>
                    <span className="hint">DNG/TIFF 序列折叠可在生成的 HTML 内实时开关</span>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">相似检测</label>
                  <div className="control-inline">
                    <select
                      className="select"
                      value={cfg.similarity_mode}
                      onChange={(e) =>
                        setCfg({
                          ...cfg,
                          similarity_mode: e.target.value as 'off' | 'fast' | 'strict',
                        })
                      }
                    >
                      <option value="off">关闭（默认）</option>
                      <option value="fast">快速内容查重与视觉相似（推荐）</option>
                      <option value="strict">严格全量校验 + 视觉相似</option>
                    </select>
                    <span className="hint">
                      {cfg.similarity_mode === 'off'
                        ? '开启后可在离线 HTML 中跨目录全盘查找重复与相似画面'
                        : cfg.similarity_mode === 'fast'
                          ? '同大小首/中/尾 BLAKE3 + 照片/RAW/视频多帧视觉指纹'
                          : '碰撞文件补做全量 BLAKE3 校验 + 多帧视觉指纹（最严谨）'}
                    </span>
                  </div>
                </div>

                <div className="form-row">
                  <label className="form-label">文件属性</label>
                  <div className="control-inline">
                    <label className="chk">
                      <input
                        type="checkbox"
                        checked={cfg.include_hidden}
                        onChange={(e) => setCfg({ ...cfg, include_hidden: e.target.checked })}
                      />
                      包含隐藏文件
                    </label>
                    <label className="chk">
                      <input
                        type="checkbox"
                        checked={cfg.include_system}
                        onChange={(e) => setCfg({ ...cfg, include_system: e.target.checked })}
                      />
                      包含系统文件
                    </label>
                  </div>
                </div>
              </div>
            </section>
          </div>

          {/* Right: Fixed Telemetry & Preview Inspector */}
          <aside className="inspector">
            <div className="insp-head">
              <span>{phaseText(progress)}</span>
              <span style={{ fontVariantNumeric: 'tabular-nums', color: 'var(--text-muted)' }}>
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
                <div className="prog-file" style={{ marginTop: 6 }} title={progress?.current_item || ''}>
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
                  <div style={{ fontWeight: 600, color: 'var(--text-strong)', marginBottom: 4 }}>
                    快照已生成（{(summary.elapsed_ms / 1000).toFixed(2)}s）
                  </div>
                  <div style={{ color: 'var(--text-dim)', wordBreak: 'break-all', marginBottom: 8 }}>
                    {fmtBytes(summary.output_bytes)} · 共 {summary.total_files.toLocaleString()} 项（{summary.total_sequences} 序列），数据量 {fmtBytes(summary.total_size)}
                  </div>
                  {summary.auto_spilled && (
                    <div style={{ color: '#cfb584', fontSize: 11, marginBottom: 8 }}>
                      缩略图超出单文件上限，已自动转外置目录{summary.share_zip ? '并打包分享 ZIP' : ''}以防浏览器崩溃。
                    </div>
                  )}
                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                    <button
                      className="btn btn-sm"
                      onClick={() => invoke('open_path_in_browser', { path: summary.output_html })}
                    >
                      <ExternalLink size={12} /> 打开快照
                    </button>
                    <button
                      className="btn btn-sm"
                      onClick={() => invoke('reveal_in_explorer', { path: summary.output_html })}
                    >
                      定位 HTML
                    </button>
                    {summary.share_zip ? (
                      <button
                        className="btn btn-sm"
                        onClick={() => invoke('reveal_in_explorer', { path: summary.share_zip! })}
                      >
                        <Archive size={12} /> 定位分享 ZIP
                      </button>
                    ) : summary.thumbs_dir ? (
                      <button
                        className="btn btn-sm"
                        disabled={packingZip}
                        onClick={handlePackShareZip}
                      >
                        <Archive size={12} /> {packingZip ? '正在打包...' : '打包分享 ZIP'}
                      </button>
                    ) : null}
                  </div>
                </div>
              )}

              <div>
                <div className="section-title" style={{ marginBottom: 6 }}>最近解码预览</div>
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
            <section className="section">
              <div className="section-title">
                <span>专业格式解码器状态</span>
                <div style={{ display: 'flex', gap: 6 }}>
                  {decoders && (!decoders.ffmpeg_path || !decoders.prores_raw_supported) && (
                    <button
                      className="btn btn-sm btn-primary"
                      style={{ height: 25, padding: '0 10px' }}
                      disabled={!!installingDecoder || running}
                      onClick={handleAutoInstallFfmpeg}
                    >
                      <Download size={12} />{' '}
                      {installingDecoder === 'ffmpeg'
                        ? '正在自动下载配置...'
                        : decoders.ffmpeg_path
                          ? '一键升级 FFmpeg (支持 ProRes RAW)'
                          : '一键下载并配置 FFmpeg'}
                    </button>
                  )}
                  <button
                    className="btn btn-sm"
                    disabled={!!installingDecoder}
                    onClick={() => refreshDecoders(cfg.ffmpeg_path, cfg.redline_path)}
                  >
                    <RefreshCw size={12} /> 重新检测
                  </button>
                </div>
              </div>

              {decoders && (!decoders.ffmpeg_path || !decoders.prores_raw_supported) && !installingDecoder && (
                <div className="notice warn" style={{ marginBottom: 10 }}>
                  {!decoders.ffmpeg_path
                    ? '当前未检测到 FFmpeg / FFprobe，视频与 ProRes RAW 缩略图将无法解码。点击右上角「一键下载并配置 FFmpeg」即可自动拉取官方静态版本并完成配置（无需管理员权限）。'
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
                <div
                  className={`notice ${decoderNotice.ok ? 'ok' : 'err'}`}
                  style={{ marginBottom: 10 }}
                >
                  {decoderNotice.text}
                </div>
              )}

              <table className="diag-table">
                <thead>
                  <tr>
                    <th style={{ width: '20%' }}>解码引擎</th>
                    <th style={{ width: '24%' }}>覆盖格式</th>
                    <th style={{ width: '15%' }}>状态</th>
                    <th>路径 / 说明</th>
                    <th style={{ width: '158px' }}>配置与安装</th>
                  </tr>
                </thead>
                <tbody>
                  <tr>
                    <td style={{ fontWeight: 500, color: 'var(--text-strong)' }}>LibRaw 静态内核</td>
                    <td style={{ color: 'var(--text-dim)' }}>ARW, NEF, CR2, CR3, DNG, CinemaDNG</td>
                    <td><span className="tag ok">已内置</span></td>
                    <td style={{ color: 'var(--text-dim)' }}>v{decoders?.libraw_version || '0.22.3'}（内嵌预览 + 半尺寸解拜耳）</td>
                    <td style={{ color: 'var(--text-muted)' }}>内置无需安装</td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 500, color: 'var(--text-strong)' }}>RED R3D SDK 内核</td>
                    <td style={{ color: 'var(--text-dim)' }}>RED .R3D (IPP2 + RMD), Nikon N-RAW .NEV</td>
                    <td>
                      {decoders?.r3d_sdk_version ? (
                        <span className="tag ok">原生就绪</span>
                      ) : (
                        <span className="tag warn">未加载</span>
                      )}
                    </td>
                    <td style={{ color: 'var(--text-dim)', wordBreak: 'break-all', fontFamily: 'Consolas, monospace', fontSize: 11 }}>
                      {decoders?.r3d_sdk_version
                        ? decoders.r3d_sdk_version.split('[')[0].trim()
                        : '未找到运行时动态库（REDR3D-x64.dll / REDR3D.dylib），将自动回退到 REDline/代理'}
                    </td>
                    <td style={{ color: 'var(--text-muted)' }}>
                      {decoders?.r3d_sdk_version ? '内置原生' : '缺失动态库'}
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 500, color: 'var(--text-strong)' }}>FFmpeg / FFprobe</td>
                    <td style={{ color: 'var(--text-dim)' }}>ProRes RAW, ProRes, MXF, DNxHR, HEVC</td>
                    <td>
                      {decoders?.ffmpeg_path ? (
                        <span className={`tag ${decoders.prores_raw_supported ? 'ok' : 'warn'}`}>
                          {decoders.prores_raw_supported ? '含 ProRes RAW' : '版本偏旧'}
                        </span>
                      ) : (
                        <span className="tag warn">未安装</span>
                      )}
                    </td>
                    <td style={{ color: 'var(--text-dim)', wordBreak: 'break-all', fontFamily: 'Consolas, monospace', fontSize: 11 }}>
                      {decoders?.ffmpeg_path || '未检测到，可点击右侧一键自动下载配置'}
                    </td>
                    <td>
                      <div className="diag-ops">
                        <button
                          className={`btn btn-sm ${!decoders?.ffmpeg_path || !decoders?.prores_raw_supported ? 'btn-primary' : ''}`}
                          style={{ height: 25, padding: '0 8px' }}
                          disabled={!!installingDecoder || running}
                          onClick={handleAutoInstallFfmpeg}
                          title="自动从官方源下载静态 FFmpeg & FFprobe 并自动配置路径"
                        >
                          <Download size={11} />{' '}
                          {!decoders?.ffmpeg_path
                            ? '自动下载'
                            : !decoders.prores_raw_supported
                              ? '自动升级'
                              : '重新下载'}
                        </button>
                        <button className="btn btn-sm" disabled={!!installingDecoder} onClick={pickFfmpeg}>
                          指定...
                        </button>
                      </div>
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 500, color: 'var(--text-strong)' }}>REDline CLI</td>
                    <td style={{ color: 'var(--text-dim)' }}>RED .R3D 备用命令行通道</td>
                    <td>
                      <span className={`tag ${decoders?.redline_path || decoders?.r3d_sdk_version ? 'ok' : 'warn'}`}>
                        {decoders?.redline_path ? '已就绪' : decoders?.r3d_sdk_version ? 'SDK 接管' : '回退模式'}
                      </span>
                    </td>
                    <td style={{ color: 'var(--text-dim)', wordBreak: 'break-all', fontSize: 11.5 }}>
                      {decoders?.redline_path ||
                        (decoders?.r3d_sdk_version
                          ? '已由原生 RED R3D SDK 直接解码，无需额外安装 REDCINE-X PRO'
                          : '未安装 REDCINE-X 时自动走：伴生代理 → 系统预览 → 纯 Rust 元数据头')}
                    </td>
                    <td>
                      <div className="diag-ops">
                        {!decoders?.redline_path && (
                          <button
                            className="btn btn-sm"
                            onClick={() =>
                              handleOpenDecoderDownload(
                                'redline',
                                '已打开 RED 官方下载页，安装 REDCINE-X PRO 后点击「重新检测」即可自动识别 REDline。'
                              )
                            }
                            title="前往 RED 官网下载 REDCINE-X PRO（内含 REDline）"
                          >
                            <Download size={11} /> 官方下载
                          </button>
                        )}
                        <button className="btn btn-sm" onClick={pickRedline}>指定...</button>
                      </div>
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 500, color: 'var(--text-strong)' }}>
                      {decoders?.windows_shell_available ? 'Windows Shell COM' : 'macOS Quick Look'}
                    </td>
                    <td style={{ color: 'var(--text-dim)' }}>BRAW, HEIC, PSD 及系统解码扩展</td>
                    <td><span className="tag ok">已启用</span></td>
                    <td style={{ color: 'var(--text-dim)' }}>
                      {decoders?.windows_shell_available
                        ? 'IShellItemImageFactory 原生回退通道（支持已安装的 BRAW / RAW 扩展）'
                        : 'qlmanage 系统原生缩略图回退通道'}
                    </td>
                    <td>
                      <div className="diag-ops">
                        <button
                          className="btn btn-sm"
                          onClick={() =>
                            handleOpenDecoderDownload(
                              'braw',
                              '已打开 Blackmagic RAW 官方下载页，安装后系统可直接预览 .braw 文件。'
                            )
                          }
                          title="下载官方 Blackmagic RAW Player 以支持 .braw 预览"
                        >
                          BRAW 扩展
                        </button>
                        {decoders?.windows_shell_available && (
                          <button
                            className="btn btn-sm"
                            onClick={() =>
                              handleOpenDecoderDownload(
                                'win_raw',
                                '已唤起 Microsoft Store「原始图像扩展」安装页面。'
                              )
                            }
                            title="打开 Microsoft Store 安装系统 RAW 图像扩展"
                          >
                            系统 RAW
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                </tbody>
              </table>
            </section>

            <section className="section">
              <div className="section-title">
                <span>性能调度与序列抽样规则</span>
              </div>
              <div className="form-rows">
                <div className="form-row">
                  <label className="form-label">序列抽样阈值</label>
                  <div className="control-inline">
                    <div className="control-group">
                      <input
                        type="number"
                        className="input mono"
                        style={{ width: 86, flex: 'none' }}
                        min={0}
                        max={10000}
                        step={50}
                        value={cfg.seq_sample_threshold}
                        onChange={(e) => {
                          const v = Math.max(0, Math.min(10000, Number(e.target.value) || 0));
                          setCfg({ ...cfg, seq_sample_threshold: v });
                        }}
                      />
                      <span className="hint">帧 / 单目录（默认 200；0 = 全部逐张解码）</span>
                    </div>
                  </div>
                </div>
                <div className="form-row">
                  <label className="form-label" />
                  <span className="hint">
                    同目录连续编号 DNG / TIFF / EXR 少于此数量时逐张生成独立缩略图；达到或超过此数量自动均匀抽样解码以加速大盘扫描。所有文件条目都会保留，可在 HTML 内随时开关「序列折叠」。
                  </span>
                </div>

                <div className="form-row" style={{ marginTop: 4 }}>
                  <label className="form-label">磁盘 I/O 调度</label>
                  <div className="control-inline">
                    <div className="seg">
                      <button
                        type="button"
                        className={`seg-btn ${cfg.disk_schedule === 'auto' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, disk_schedule: 'auto' })}
                      >
                        自动识别（推荐）
                      </button>
                      <button
                        type="button"
                        className={`seg-btn ${cfg.disk_schedule === 'hdd' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, disk_schedule: 'hdd' })}
                      >
                        机械硬盘 HDD（均衡顺序）
                      </button>
                      <button
                        type="button"
                        className={`seg-btn ${cfg.disk_schedule === 'ssd' ? 'active' : ''}`}
                        onClick={() => setCfg({ ...cfg, disk_schedule: 'ssd' })}
                      >
                        固态盘 SSD（高并发）
                      </button>
                    </div>
                    <span className="hint">
                      16TB 机械硬盘建议选自动或 HDD 模式，避免多线程跨目录抢磁头导致掉速
                    </span>
                  </div>
                </div>
              </div>
            </section>

            <section className="section">
              <div className="section-title">
                <span>本地缩略图缓存</span>
              </div>
              <div className="form-rows">
                <div className="form-row">
                  <label className="form-label">缓存状态</label>
                  <div className="control-inline">
                    <span>
                      {cacheStats
                        ? `${cacheStats.file_count.toLocaleString()} 个文件 · 占用 ${fmtBytes(cacheStats.total_bytes)}`
                        : '读取中...'}
                    </span>
                    <button
                      className="btn btn-sm btn-danger"
                      disabled={running || clearingCache}
                      onClick={() => {
                        refreshCacheStats();
                        setConfirmClearOpen(true);
                      }}
                    >
                      <Trash2 size={12} /> 清理全部缓存
                    </button>
                  </div>
                </div>
                {cacheStats && (
                  <div className="form-row">
                    <label className="form-label">缓存位置</label>
                    <span className="hint" style={{ fontFamily: 'Consolas, monospace', wordBreak: 'break-all' }}>
                      {cacheStats.path}
                    </span>
                  </div>
                )}
              </div>
            </section>

            <section className="section">
              <div className="section-title">
                <span>本地文件定位协议</span>
              </div>
              <div className="form-rows">
                <div className="form-row">
                  <label className="form-label">mediasnap://</label>
                  <div className="control-inline">
                    <button className="btn" onClick={toggleProtocol}>
                      {protocolRegistered ? '注销协议' : '注册定位协议（当前用户，无需管理员）'}
                    </button>
                    <span className="hint">
                      启用后，在离线 HTML 快照中点击「定位盘符」可直接调起资源管理器高亮选中原文件
                    </span>
                  </div>
                </div>
              </div>
            </section>
          </div>
        </div>
      )}

      <footer className="statusbar">
        <div className="status-left">
          <label className="chk">
            <input
              type="checkbox"
              checked={cfg.open_after_generate}
              onChange={(e) => setCfg({ ...cfg, open_after_generate: e.target.checked })}
            />
            生成后自动打开快照
          </label>
          <button
            className="engine-summary"
            onClick={() => setTab('decoders')}
            title="点击查看或一键下载配置专业格式解码器"
          >
            <span className={`dot ${decoders?.ffmpeg_path && decoders?.prores_raw_supported ? '' : 'warn'}`} />
            LibRaw {decoders?.libraw_version?.split('-')[0] || '0.22.3'}
            {' · '}
            R3D SDK {decoders?.r3d_sdk_version ? '9.2 就绪' : (decoders?.redline_path ? 'REDline' : '回退')}
            {' · '}
            FFmpeg {decoders?.ffmpeg_path ? (decoders.prores_raw_supported ? '就绪 (ProRes RAW)' : '需升级') : '缺失（点此自动下载）'}
          </button>
        </div>

        <div style={{ display: 'flex', gap: 8 }}>
          {running ? (
            <button className="btn btn-danger" onClick={cancelScan}>
              <Square size={12} /> 取消
            </button>
          ) : (
            <button className="btn btn-primary" onClick={startScan}>
              <Play size={12} /> 开始生成快照
            </button>
          )}
        </div>
      </footer>

      {/* Modal 1: Auto-Spill + Share ZIP Notice */}
      {spillModal && (
        <div className="dialog-backdrop" onClick={() => setSpillModal(null)}>
          <div className="dialog" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-head">
              <Archive size={15} /> 已自动打包为 ZIP 分享包
            </div>
            <div className="dialog-body">
              <div>
                您选择了「单文件内嵌」，但本次生成的缩略图总体积超过浏览器单文件安全上限（120 MB）。为防止网页打开时内存溢出崩溃，程序已自动将缩略图存放至同级 <code style={{ color: 'var(--text-strong)' }}>_thumbs</code> 文件夹，并已为您打包好可直接分享给别人的 ZIP 文件：
              </div>
              {spillModal.zip && <div className="dialog-path">{spillModal.zip}</div>}
              <div className="hint">
                发给别人时直接发送此 ZIP 文件，对方解压后双击 HTML 即可完整查看全部缩略图与目录。
              </div>
            </div>
            <div className="dialog-foot">
              <button
                className="btn"
                onClick={() => {
                  invoke('open_path_in_browser', { path: spillModal.html });
                  setSpillModal(null);
                }}
              >
                <ExternalLink size={12} /> 打开快照
              </button>
              {spillModal.zip && (
                <button
                  className="btn btn-primary"
                  onClick={() => {
                    invoke('reveal_in_explorer', { path: spillModal.zip! });
                    setSpillModal(null);
                  }}
                >
                  <Archive size={12} /> 定位分享 ZIP
                </button>
              )}
              <button className="btn" onClick={() => setSpillModal(null)}>
                知道了
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Modal 2: Clear Thumbnail Cache 2-Step Confirmation */}
      {confirmClearOpen && (
        <div className="dialog-backdrop" onClick={() => !clearingCache && setConfirmClearOpen(false)}>
          <div className="dialog" onClick={(e) => e.stopPropagation()}>
            <div className="dialog-head">
              <AlertTriangle size={15} color="#cfb584" /> 确认清理缩略图缓存
            </div>
            <div className="dialog-body">
              <div>
                确定要清空 MediaSnap 的全部本地缩略图缓存吗？
              </div>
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
              <button
                className="btn"
                disabled={clearingCache}
                onClick={() => setConfirmClearOpen(false)}
              >
                取消
              </button>
              <button
                className="btn btn-danger"
                disabled={clearingCache}
                onClick={handleConfirmClearCache}
              >
                <Trash2 size={12} /> {clearingCache ? '正在清理...' : '确认清理缓存'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
