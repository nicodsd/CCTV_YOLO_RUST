# Junta la carpeta de distribucion y el zip. No compila: eso lo hace package.sh.
# Uso:
#   powershell -NoProfile -ExecutionPolicy Bypass -File package.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File package.ps1 -SinFfmpeg
param(
    [string]$Version = "0.1.0",
    [switch]$SinFfmpeg,
    [string]$OpenvinoLibs = ""
)

$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$exe = Join-Path $root "target\release\viewer.exe"
$dist = Join-Path $root "dist"
$carpeta = if ($SinFfmpeg) { "CCTVVision-sin-ffmpeg" } else { "CCTVVision" }
$dest = Join-Path $dist $carpeta

if (-not (Test-Path $exe)) { throw "Falta $exe. Compilalo primero con: ./package.sh" }

if ($OpenvinoLibs -eq "") {
    $localOv = Join-Path $root ".venv\Lib\site-packages\openvino\libs"
    if (Test-Path (Join-Path $localOv "openvino_c.dll")) {
        $OpenvinoLibs = $localOv
    } else {
        $OpenvinoLibs = Join-Path $root "..\CCTV_YOLO\.venv\Lib\site-packages\openvino\libs"
    }
}
if (-not (Test-Path (Join-Path $OpenvinoLibs "openvino_c.dll"))) { throw "No encuentro openvino_c.dll en $OpenvinoLibs" }

if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
New-Item -ItemType Directory -Path $dest | Out-Null
New-Item -ItemType Directory -Path (Join-Path $dest "openvino") | Out-Null
New-Item -ItemType Directory -Path (Join-Path $dest "models") | Out-Null

# Programa
Copy-Item $exe (Join-Path $dest "CCTVVision.exe")
$panel = Join-Path $root "target\release\panel.exe"
if (Test-Path $panel) { Copy-Item $panel (Join-Path $dest "CCTVVision-Panel.exe") }

# Solo las librerias de OpenVINO que se usan en CPU (evita 170 MB de mas)
$dlls = @(
    "openvino.dll", "openvino_c.dll", "openvino_intel_cpu_plugin.dll", "openvino_ir_frontend.dll",
    "tbb12.dll", "tbbbind_2_5.dll", "tbbmalloc.dll", "tbbmalloc_proxy.dll"
)
foreach ($d in $dlls) { Copy-Item (Join-Path $OpenvinoLibs $d) (Join-Path $dest "openvino") }

# Modelos (YOLO26n por defecto; fallback a YOLO11n si falta)
$m320 = if (Test-Path (Join-Path $root "models\yolo26n_320_int8_openvino_model")) { "yolo26n_320_int8_openvino_model" } else { "yolo11n_320_int8_openvino_model" }
$m480 = if (Test-Path (Join-Path $root "models\yolo26n_480_int8_openvino_model")) { "yolo26n_480_int8_openvino_model" } else { "yolo11n_480_int8_openvino_model" }
Copy-Item (Join-Path $root "models\$m320") (Join-Path $dest "models") -Recurse
Copy-Item (Join-Path $root "models\$m480") (Join-Path $dest "models") -Recurse
Remove-Item (Join-Path $dest "models\*\*.pt") -ErrorAction SilentlyContinue

# ffmpeg (opcional: sin esto usa el ffmpeg del sistema)
if (-not $SinFfmpeg) {
    $ff = Join-Path $root "vendor\ffmpeg"
    if (-not (Test-Path (Join-Path $ff "ffmpeg.exe"))) { throw "Falta vendor\ffmpeg. Ver LEEME-DEV.txt." }
    New-Item -ItemType Directory -Path (Join-Path $dest "ffmpeg") | Out-Null
    Copy-Item (Join-Path $ff "*") (Join-Path $dest "ffmpeg")
}

# Video de ejemplo
New-Item -ItemType Directory -Path (Join-Path $dest "videos") | Out-Null
Copy-Item (Join-Path $root "vendor\videos\people-detection.mp4") (Join-Path $dest "videos")

Copy-Item (Join-Path $root "LEEME.txt") $dest

$sufijo = if ($SinFfmpeg) { "win64-sin-ffmpeg" } else { "win64" }
$zip = Join-Path $dist "CCTVVision-$Version-$sufijo.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $dest -DestinationPath $zip -CompressionLevel Optimal

$tam = "{0:N0} MB" -f ((Get-ChildItem $dest -Recurse -File | Measure-Object Length -Sum).Sum / 1MB)
$ztam = "{0:N0} MB" -f ((Get-Item $zip).Length / 1MB)
Write-Host ""
Write-Host "Carpeta: $dest  ($tam)"
Write-Host "Zip:     $zip  ($ztam)"
