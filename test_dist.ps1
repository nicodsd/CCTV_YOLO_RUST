# Prueba del paquete: descomprime el zip en TEMP, abre el programa, mide RAM/CPU,
# saca una captura de la ventana y lo cierra. Sirve para verificar el zip distribuible.
param([string]$Zip = "")
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class Win {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
}
"@

$root = $PSScriptRoot
$zip = if ($Zip -ne "") { $Zip } else { Join-Path $root "dist\CCTVVision-0.1.0-win64.zip" }
$test = Join-Path $env:TEMP "disttest"
$log = Join-Path $env:TEMP "dist_test.log"
$png = Join-Path $env:TEMP "dist.png"

if (Test-Path $test) { Remove-Item $test -Recurse -Force }
Expand-Archive -Path $zip -DestinationPath $test
$dir = (Get-ChildItem $test -Directory | Select-Object -First 1).FullName
"paquete: $dir" | Out-File $log
Get-ChildItem $dir | Select-Object Name | Out-File $log -Append

$exe = Join-Path $dir "CCTVVision.exe"
$video = Join-Path $dir "videos\people-detection.mp4"
$p = Start-Process -FilePath $exe -ArgumentList "`"$video`"" -PassThru
"pid: $($p.Id)" | Out-File $log -Append

for ($i = 1; $i -le 3; $i++) {
    Start-Sleep -Seconds 8
    $q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
    if (-not $q) { "t=$($i*8)s PROCESO CERRADO" | Out-File $log -Append; break }
    "t=$($i*8)s ram_mb={0} cpu_s={1} ventana='{2}'" -f [int]($q.WorkingSet64 / 1MB), [int]$q.CPU, $q.MainWindowTitle | Out-File $log -Append
}

$q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
if ($q -and $q.MainWindowHandle -ne 0) {
    [Win]::ShowWindow($q.MainWindowHandle, 9) | Out-Null
    [Win]::SetForegroundWindow($q.MainWindowHandle) | Out-Null
    Start-Sleep -Milliseconds 900
    $r = New-Object Win+RECT
    [Win]::GetWindowRect($q.MainWindowHandle, [ref]$r) | Out-Null
    $w = $r.Right - $r.Left; $h = $r.Bottom - $r.Top
    "ventana ${w}x${h}" | Out-File $log -Append
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    $ok = [Win]::PrintWindow($q.MainWindowHandle, $hdc, 2)
    $g.ReleaseHdc($hdc)
    "printwindow: $ok" | Out-File $log -Append
    $bmp.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    "captura: $png" | Out-File $log -Append
} else {
    "sin ventana" | Out-File $log -Append
}

$q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
if ($q) { "ram_final_mb: {0} cpu_final_s: {1}" -f [int]($q.WorkingSet64 / 1MB), [int]$q.CPU | Out-File $log -Append }
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
Get-Process CCTVVision -ErrorAction SilentlyContinue | Stop-Process -Force
"listo" | Out-File $log -Append
Get-Content $log
