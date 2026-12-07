#!/usr/bin/env bash
set -euo pipefail

# One-command builder for a self-contained, drag-to-Applications macOS MediaSnap.dmg
# Includes: statically linked LibRaw 0.22.3 + bundled static FFmpeg/FFprobe + native QuickLook + Finder reveal

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
RAW_ARCH="$(uname -m)"
if [ "$RAW_ARCH" = "arm64" ]; then
  ARCH="arm64"
else
  ARCH="amd64"
fi

RES_BIN="$ROOT_DIR/src-tauri/resources/bin"
mkdir -p "$RES_BIN"

echo "==> [1/4] Preparing static macOS FFmpeg & FFprobe ($ARCH)..."
if [ ! -x "$RES_BIN/ffmpeg" ] || [ ! -x "$RES_BIN/ffprobe" ]; then
  PAGE="$(curl -fsSL https://ffmpeg.martin-riedl.de/)"
  FF_PATH="$(echo "$PAGE" | grep -oE "/download/macos/${ARCH}/[^\"']+/ffmpeg\.zip" | head -n 1)"
  FP_PATH="$(echo "$PAGE" | grep -oE "/download/macos/${ARCH}/[^\"']+/ffprobe\.zip" | head -n 1)"
  TMP_DIR="$(mktemp -d)"
  curl -fL "https://ffmpeg.martin-riedl.de${FF_PATH}" -o "$TMP_DIR/ffmpeg.zip"
  curl -fL "https://ffmpeg.martin-riedl.de${FP_PATH}" -o "$TMP_DIR/ffprobe.zip"
  unzip -qo "$TMP_DIR/ffmpeg.zip" -d "$RES_BIN"
  unzip -qo "$TMP_DIR/ffprobe.zip" -d "$RES_BIN"
  chmod +x "$RES_BIN/ffmpeg" "$RES_BIN/ffprobe"
  rm -rf "$TMP_DIR"
fi

echo "==> [2/4] Ensuring LibRaw 0.22.3 source..."
if [ ! -d "$ROOT_DIR/third_party/LibRaw" ]; then
  mkdir -p "$ROOT_DIR/third_party"
  git clone --depth 1 --branch 0.22.3 https://github.com/LibRaw/LibRaw.git "$ROOT_DIR/third_party/LibRaw"
fi

echo "==> [3/4] Building desktop UI..."
cd "$ROOT_DIR/ui"
npm install
npm run build

echo "==> [4/4] Compiling MediaSnap + LibRaw 0.22.3 and packaging DMG..."
cd "$ROOT_DIR/src-tauri"
npx --yes @tauri-apps/cli@2 build --config tauri.macos.conf.json

echo ""
echo "Build complete! Your ready-to-install macOS DMG is at:"
ls -lh "$ROOT_DIR/target/release/bundle/dmg/"*.dmg
