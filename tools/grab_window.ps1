# Показывает окно по подстроке заголовка, поднимает его на передний план и снимает в PNG.
# Нужен для проверки редактора плагина внутри хоста (Cubase/Reaper), где окно плагина — отдельный HWND.
param(
    [Parameter(Mandatory = $true)][string]$ProcessName,
    [Parameter(Mandatory = $true)][string]$TitleMatch,
    [Parameter(Mandatory = $true)][string]$Out,
    [switch]$Show,
    [switch]$ListOnly
)

if (-not ('Win32.GW' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Win32
{
    public static class GW
    {
        public delegate bool EnumProc(IntPtr h, IntPtr l);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
        [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
        [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
        [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
        [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
        [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
        [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
        [DllImport("user32.dll")] public static extern bool RestoreWindow(IntPtr h);
        [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
        [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);

        [StructLayout(LayoutKind.Sequential)]
        public struct RECT { public int Left, Top, Right, Bottom; }

        public static List<IntPtr> Find(uint pid, string needle)
        {
            var list = new List<IntPtr>();
            EnumProc cb = delegate(IntPtr h, IntPtr l)
            {
                uint p; GetWindowThreadProcessId(h, out p);
                if (p == pid)
                {
                    var t = new StringBuilder(512); GetWindowTextW(h, t, 512);
                    if (t.ToString().IndexOf(needle, StringComparison.OrdinalIgnoreCase) >= 0) { list.Add(h); }
                }
                return true;
            };
            EnumWindows(cb, IntPtr.Zero);
            return list;
        }

        public static string Info(IntPtr h)
        {
            var t = new StringBuilder(512); GetWindowTextW(h, t, 512);
            var c = new StringBuilder(256); GetClassNameW(h, c, 256);
            RECT r; GetWindowRect(h, out r);
            return string.Format("HWND=0x{0:X} vis={1} iconic={2} class={3} title='{4}' rect={5},{6}..{7},{8} ({9}x{10})",
                (ulong)h, IsWindowVisible(h), IsIconic(h), c, t, r.Left, r.Top, r.Right, r.Bottom,
                r.Right - r.Left, r.Bottom - r.Top);
        }
    }
}
'@
}

Add-Type -AssemblyName System.Windows.Forms, System.Drawing

$proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { "процесс '$ProcessName' не найден"; exit 1 }

$found = [Win32.GW]::Find([uint32]$proc.Id, $TitleMatch)
if (-not $found) { "окно с '$TitleMatch' у $($ProcessName) не найдено"; exit 1 }
foreach ($h in $found) { [Win32.GW]::Info($h) }
if ($ListOnly) { exit 0 }

$h = $found[0]
if ($Show) {
    [Win32.GW]::ShowWindow($h, 9) | Out-Null   # SW_RESTORE
    [Win32.GW]::ShowWindow($h, 5) | Out-Null   # SW_SHOW
    # HWND_TOPMOST (-1), без перемещения и изменения размера
    [Win32.GW]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0040) | Out-Null
    [Win32.GW]::BringWindowToTop($h) | Out-Null
    [Win32.GW]::SetForegroundWindow($h) | Out-Null
    Start-Sleep -Milliseconds 700
    "после показа: " + [Win32.GW]::Info($h)
}

$rect = New-Object Win32.GW+RECT
[Win32.GW]::GetWindowRect($h, [ref]$rect) | Out-Null
$w = $rect.Right - $rect.Left; $ht = $rect.Bottom - $rect.Top
if ($w -le 0 -or $ht -le 0) { "окно нулевого размера, снимать нечего"; exit 1 }
$bmp = New-Object System.Drawing.Bitmap $w, $ht
$g = [System.Drawing.Graphics]::FromImage($bmp)
if ($Print) {
    # PrintWindow рисует содержимое самого окна, даже если оно перекрыто другими окнами
    $g.Clear([System.Drawing.Color]::Magenta)
    $ok = [Win32.GW]::PrintWindow($h, $g.GetHdc(), 2)   # PW_RENDERFULLCONTENT
    $g.ReleaseHdc($g.GetHdc())
    "PrintWindow: $ok"
} else {
    $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size($w, $ht)))
}
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
if ($Show) {
    # снять флаг «поверх всех окон», чтобы не мешать человеку
    [Win32.GW]::SetWindowPos($h, [IntPtr](-2), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0010) | Out-Null
}
"$Out  ${w}x${ht}"
