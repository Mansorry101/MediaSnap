# MediaSnap Studio

高性能专业影视与摄影素材盘 HTML 目录快照工具（Snap2HTML 全面升级版）。

## 核心产物（绿色便携，双击即用）

- `dist/MediaSnap-Studio.exe`（~15 MB）：现代影视后期暗黑风 Tauri v2 桌面端，支持拖拽文件夹、解码器自检、实时缩略图预览墙、自动保存配置、一键注册 `mediasnap://` 资源管理器定位协议。
- `dist/mediasnap.exe`（~6.2 MB）：独立命令行版，100% 兼容原版 Snap2HTML 参数格式并新增媒体缩略图选项。

## 核心能力

- **内置静态编译 LibRaw 0.22.3**：毫秒级提取 **ARW / NEF / CR2 / CR3 / DNG / RAF / ORF / RW2** 内嵌预览图与 EXIF，对无内嵌预览的裸 **CinemaDNG** 帧自动半尺寸快速解拜耳。
- **FFmpeg 9.1 原生支持 ProRes RAW**：自动识别本机或 `bin/ffmpeg.exe`，支持 **ProRes RAW / ProRes 422/4444 / DNxHR / MXF / 10-bit HEVC/H.264** 抽帧与专业编码参数探测。
- **RED R3D 四级解码管线**：自动探测 `REDline.exe`（真实 IPP2 + RMD 色彩）→ 同 `.RDC` 伴生代理 `.mov/.mp4` → Windows Shell 缩略图 → 纯 Rust 解析 `.R3D` 二进制头分辨率/帧率元数据。
- **智能序列折叠**：自动将 CinemaDNG / EXR / DPX 图像序列及 RED `_001.R3D/_002.R3D` 切片折叠为单条素材，支持缺帧告警与灯箱内展开单帧列表。
- **双模式自由切换**：
  - 缩略图存储：**单文件内嵌 WebP**（极便携）或 **外置 `_thumbs/` 文件夹**（适合数万素材超大盘）；
  - 视频/序列预览：**多帧悬停滑帧预览（Hover Scrub）** 或 **单帧封面图**。
- **动态盘符映射与定位**：生成的离线 HTML 顶部支持随时改盘符（如 `E:\` 改 `G:\`），全站链接实时更新；启用 `mediasnap://` 协议后可直接在 Windows 资源管理器中定位高亮原文件。

## 命令行快速示例

```powershell
# 现代参数（单文件内嵌 + 4帧悬停滑帧）
.\dist\mediasnap.exe --path "E:\Shoot_Day01" --outfile "D:\Day01.html" --link "E:\" --thumb-mode embedded --video-mode scrub --scrub-frames 4

# 超大素材盘（外置缩略图文件夹 + 单帧封面）
.\dist\mediasnap.exe --path "E:\Archive_16TB" --outfile "D:\Archive.html" --link "E:\" --thumb-mode external --video-mode single

# 100% 兼容原版 Snap2HTML 静默脚本语法
.\dist\mediasnap.exe -path:"E:\Shoot_Day01" -outfile:"D:\Day01.html" -link:"E:\" -title:"Day 01" -silent

# 自检专业解码器状态
.\dist\mediasnap.exe --detect
```
