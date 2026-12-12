#!/usr/bin/env bash
# Compila el visor y arma los dos paquetes (con y sin ffmpeg).
set -euo pipefail
cd "$(dirname "$0")"

if [ ! -f vendor/videos/people-detection.mp4 ]; then
  echo "[ERROR] Falta vendor/videos/people-detection.mp4 (video de ejemplo)."
  echo "        Copialo ahi y volve a correr."
  exit 1
fi
if [ ! -f vendor/ffmpeg/ffmpeg.exe ]; then
  echo "[ERROR] Falta vendor/ffmpeg/ffmpeg.exe. Ver LEEME-DEV.txt."
  exit 1
fi

# Sin dependencias de Visual C++: corre en cualquier Windows 10/11 de 64 bits.
export RUSTFLAGS="-C target-feature=+crt-static"
./build.sh cargo build --release --features window --bin viewer --bin panel

PS="$(cygpath -w "$PWD/package.ps1")"
VERSION=$(grep '^version' Cargo.toml | head -1 | sed -E 's/version = "([^"]+)"/\1/')

echo "[package] version $VERSION"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$PS" -Version "$VERSION"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$PS" -Version "$VERSION" -SinFfmpeg
