# Prueba del visor GPUI: lo abre, mide RAM/CPU durante 30 s, saca una captura y lo cierra.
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
}
"@

$root = $PSScriptRoot
$exe = Join-Path $root "target\release\viewer.exe"
$log = Join-Path $env:TEMP "viewer_test.log"
$png = Join-Path $env:TEMP "viewer.png"

Get-Process viewer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500

$p = Start-Process -FilePath $exe -ArgumentList "--video", "$env:TEMP\long.mp4" -PassThru `
    -RedirectStandardOutput "$env:TEMP\viewer_stdout.log" -RedirectStandardError "$env:TEMP\viewer_stderr.log"
"pid: $($p.Id)" | Out-File $log

for ($i = 1; $i -le 7; $i++) {
  Start-Sleep -Seconds 5
  $q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
  if (-not $q) { "t=$($i*5)s PROCESO CERRADO" | Out-File $log -Append; break }
  $line = "t=$($i*5)s ram_mb={0} cpu_s={1} ventana='{2}'" -f [int]($q.WorkingSet64 / 1MB), [int]$q.CPU, $q.MainWindowTitle
  $line | Out-File $log -Append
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
  $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
  $bmp.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
  $g.Dispose(); $bmp.Dispose()
  "captura: $png" | Out-File $log -Append
} else {
  "sin ventana" | Out-File $log -Append
}

$q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
if ($q) { "ram_final_mb: {0} cpu_final_s: {1}" -f [int]($q.WorkingSet64 / 1MB), [int]$q.CPU | Out-File $log -Append }
Get-Process viewer -ErrorAction SilentlyContinue | Stop-Process -Force
"listo" | Out-File $log -Append
