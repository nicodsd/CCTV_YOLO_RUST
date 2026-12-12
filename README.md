# Spike Fase 0 (Rust + GPUI + OpenVINO)

Prueba suelta, aparte de la app: mide si Rust puede hacer el trabajo de la app Python y abrir una
ventana con GPUI. Resultados en `FASE0.md`.

## Requisitos

- Rust estable para Windows con MSVC (`rustup`).
- Visual Studio Build Tools con la carga de C++ y el Windows SDK (lo necesita GPUI y el enlazador).
- `ffmpeg` y `ffprobe` en el PATH.
- El modelo `../CCTV_YOLO/yolo11n_int8_openvino_model/` y la carpeta
  `../CCTV_YOLO/.venv/Lib/site-packages/openvino/libs/` (trae `openvino_c.dll`).

## Compilar

Desde Git Bash, siempre con `build.sh`, porque el `link` de Git Bash no es el de Visual Studio:

```bash
./build.sh cargo build --release                     # solo el benchmark
./build.sh cargo build --release --features window   # benchmark + visor con GPUI
```

## Correr

```bash
# comparar la matemática con Python (necesita ref_input.f32 y ref_sum.txt)
./target/release/bench.exe --selftest

# medir FPS, CPU y RAM
./target/release/bench.exe --video C:/ruta/video.mp4 --frames 3000 --json resultado.json

# probar la GPU integrada
./target/release/bench.exe --video C:/ruta/video.mp4 --device GPU

# abrir la ventana con el video y las cajas
./target/release/viewer.exe --video C:/ruta/video.mp4

# matriz para los perfiles (320 y 480, 1 de cada 1/2/3, con ritmo de camara)
powershell -NoProfile -ExecutionPolicy Bypass -File run_matrix.ps1 -Video C:/ruta/video.mp4 -PaceFps 12

# comparar contra la app Python actual
../CCTV_YOLO/.venv/Scripts/python.exe bench_python.py C:/ruta/video.mp4
```

## Descargar (Windows)

Las versiones publicadas están en:
https://github.com/nicodsd/CCTV_YOLO_RUST/releases

Hay dos zips: `CCTVVision-x.y.z-win64.zip` (completo, no necesita nada instalado) y
`CCTVVision-x.y.z-win64-sin-ffmpeg.zip` (más liviano, pide ffmpeg en la máquina).

## Empaquetar y distribuir (Windows)

```bash
./package.sh     # compila y deja todo en dist/
./release.sh     # compila, empaqueta, crea tag y sube el release a GitHub
```

Deja `dist/CCTVVision/` y dos zips: `CCTVVision-0.1.0-win64.zip` (completo, no necesita nada
instalado) y `CCTVVision-0.1.0-win64-sin-ffmpeg.zip` (más liviano, pide ffmpeg en la máquina).
El programa se compila con la librería de C de Windows incluida, así no pide instalar Visual C++.

El visor busca solo sus archivos al lado del `.exe`: `openvino/`, `models/`, `ffmpeg/`, `videos/`.
Si no recibe un video, abre el diálogo de Windows para elegirlo; también acepta que lo arrastren
sobre el `.exe`, o `--video ruta` y `--imgsz 480`. Repite el video solo, a su velocidad real.

Para recibir números de otra PC: `netbook_pack/` (ver `INSTRUCCIONES.txt`).
Detalle para quien compila: `LEEME-DEV.txt`.

## Archivos

- `src/ov.rs`: llamadas a la API C de OpenVINO con `libloading`.
- `src/lib.rs`: decodificación por ffmpeg, preprocesado, NMS y utilidades.
- `src/bin/bench.rs`: medición sin ventana.
- `src/bin/viewer.rs`: ventana GPUI con el video y las cajas.
- `src/dialog.rs`: diálogo nativo de Windows para elegir el video.
- `package.sh` / `package.ps1`: arman la carpeta y el zip para distribuir.
- `test_dist.ps1`: descomprime el zip en TEMP, abre el programa 20 s y saca una captura.
- `LEEME.txt`: instrucciones para quien recibe el paquete. `LEEME-DEV.txt`: cómo compilarlo.
- `run_viewer_test.ps1`: abre el visor 35 s, mide RAM/CPU y saca una captura de la ventana.
- `run_matrix.ps1`: corre la matriz completa (320/480 por 1-de-1/2/3) con ritmo real y arma el CSV.
- `netbook_pack/`: paquete listo para copiar a la netbook (programa compilado, modelos, video, script).
- `bench_python.py`: línea base con la app Python actual.
- `dump_model.py`: muestra formas de entrada/salida del modelo y guarda una salida de referencia.
