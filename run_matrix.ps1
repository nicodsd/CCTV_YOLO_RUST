# Corre el benchmark completo del spike y arma la tabla de perfiles.
# Uso:  powershell -NoProfile -ExecutionPolicy Bypass -File run_matrix.ps1 -Video "C:\ruta\video.mp4"
param(
    [Parameter(Mandatory = $true)][string]$Video,
    [string]$Out = "resultados_benchmark.csv",
    [int]$Frames = 480,
    [double]$PaceFps = 12,
    [string]$Device = "CPU",
    [string]$DllDir = ""
)

$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$exe = Join-Path $root "target\release\bench.exe"
if (-not (Test-Path $exe)) { $exe = Join-Path $root "bench.exe" }
$model320 = Join-Path $root "models\yolo11n_320_int8_openvino_model\yolo11n.xml"
if (-not (Test-Path $model320)) { $model320 = Join-Path $root "..\CCTV_YOLO\yolo11n_int8_openvino_model\yolo11n.xml" }
$model480 = Join-Path $root "models\yolo11n_480_int8_openvino_model\yolo11n_480.xml"
if (-not (Test-Path $model480)) { $model480 = Join-Path $root "..\CCTV_SPIKE_RUST\models\yolo11n_480_int8_openvino_model\yolo11n_480.xml" }

if (-not (Test-Path $exe)) { throw "Falta $exe. Compilalo o copia la carpeta target\release." }
if (-not (Test-Path $Video)) { throw "No existe el video: $Video" }
if (-not (Test-Path $model480)) { throw "Falta el modelo de 480: $model480" }

# Buscar openvino_c.dll si no se indico la carpeta.
if ($DllDir -eq "") {
    $candidatos = @(
        (Join-Path $root "..\CCTV_YOLO\.venv\Lib\site-packages\openvino\libs"),
        (Join-Path $root "..\..\CCTV_YOLO\.venv\Lib\site-packages\openvino\libs"),
        (Join-Path $root "..\..\..\CCTV_YOLO\.venv\Lib\site-packages\openvino\libs")
    )
    foreach ($c in $candidatos) {
        if (Test-Path (Join-Path $c "openvino_c.dll")) { $DllDir = $c; break }
    }
    if ($DllDir -eq "") {
        $hit = Get-ChildItem -Path (Split-Path $root -Parent) -Filter openvino_c.dll -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($hit) { $DllDir = $hit.DirectoryName }
    }
    if ($DllDir -eq "") {
        throw "No encontre openvino_c.dll. Pasalo con -DllDir 'C:\...\openvino\libs'."
    }
}
Write-Host "openvino_c.dll:   $DllDir"

$comun = @("--frames", "$Frames", "--device", $Device, "--pace", "$PaceFps", "--dll-dir", $DllDir)

$filas = @()
foreach ($cfg in @(@{sz = 320; model = $model320 }, @{sz = 480; model = $model480 })) {
    foreach ($n in 1, 2, 3) {
        $json = Join-Path $env:TEMP "matriz_$($cfg.sz)_$n.json"
        Write-Host "-> imgsz $($cfg.sz), 1 de cada $n frames ..."
        & $exe --video $Video --model $cfg.model --imgsz $cfg.sz --infer-every $n --json $json @comun | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Fallo la corrida imgsz=$($cfg.sz) N=$n" }
        $r = Get-Content $json -Raw | ConvertFrom-Json
        $filas += [pscustomobject]@{
            imgsz      = $cfg.sz
            cada_N     = $n
            ritmo_fps  = $PaceFps
            fps_video  = [math]::Round($r.fps, 1)
            fps_infer  = [math]::Round($r.infer_fps, 1)
            ms_infer   = [math]::Round($r.ms_avg, 1)
            ms_p95     = [math]::Round($r.ms_p95, 1)
            cpu_pct    = [math]::Round($r.cpu_pct)
            ram_mb     = [math]::Round($r.ram_mb)
            dets_frame = [math]::Round($r.dets_per_frame, 2)
        }
    }
}

$destino = Join-Path $root $Out
$filas | Export-Csv -Path $destino -NoTypeInformation -Encoding UTF8
$filas | Format-Table -AutoSize | Out-String -Width 200
Write-Host "Guardado en $destino"
