<#
  tools/screenshot.ps1 — снимает окно standalone-приложения в PNG.

  Использование:
    pwsh -NoProfile -File tools\screenshot.ps1                       # окно mbstrata-standalone
    pwsh -NoProfile -File tools\screenshot.ps1 -Out target\gui.png
    pwsh -NoProfile -File tools\screenshot.ps1 -ProcessName cubase14

  Окно ищется по имени процесса; берётся его клиентский прямоугольник через GetWindowRect
  (это экранные координаты, включая рамку — её видно на снимке, это удобно для проверки отступов).
#>
param(
    [string] $ProcessName = 'mbstrata-standalone',
    [string] $Out = 'K:\Strata_work_dirs\MB-Limiter-Strata\target\gui.png'
)

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Language CSharp @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public struct WRect { public int Left, Top, Right, Bottom; }
public static class Win32 {
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out WRect r);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
}
'@

$p = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
if ($p.Count -eq 0) { Write-Error "процесс '$ProcessName' не найден"; exit 1 }
$hwnd = ($p | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1).MainWindowHandle
if (-not $hwnd) { Write-Error "у процесса '$ProcessName' нет окна"; exit 1 }

if ([Win32]::IsIconic($hwnd)) { Write-Error "окно свёрнуто" ; exit 1 }
[void][Win32]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 400

# `$r` обязан существовать до [ref] — иначе PowerShell ругается и rect остаётся пустым.
$r = New-Object WRect
[void][Win32]::GetWindowRect($hwnd, [ref]$r)

$w = $r.Right - $r.Left
$h = $r.Bottom - $r.Top
$proc = $p | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
Write-Host "окно: '$($proc.MainWindowTitle)' rect=($($r.Left),$($r.Top))..($($r.Right),$($r.Bottom)) ${w}x${h}"

$screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$bmp = [System.Drawing.Bitmap]::new($w, $h)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.Left, $r.Top, 0, 0, [System.Drawing.Size]::new($w, $h))
$g.Dispose()
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
Write-Host "сохранено: $Out ($w x $h)"
