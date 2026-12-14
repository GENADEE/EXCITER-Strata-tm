# Перечисляет окна процесса: сначала верхнеуровневые, потом дочерние у каждого.
# Нужен, чтобы найти окно редактора плагина внутри хоста (Cubase/Reaper) и узнать его координаты.
param(
    [Parameter(Mandatory = $true)][string]$ProcessName,
    [switch]$Children
)

if (-not ('Win32.EW' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Win32
{
    public static class EW
    {
        public delegate bool EnumProc(IntPtr h, IntPtr l);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumChildWindows(IntPtr p, EnumProc cb, IntPtr l);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
        [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
        [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
        [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr h);

        [StructLayout(LayoutKind.Sequential)]
        public struct RECT { public int Left, Top, Right, Bottom; }

        static string Line(IntPtr h, string pad)
        {
            var t = new StringBuilder(512); GetWindowTextW(h, t, 512);
            var c = new StringBuilder(256); GetClassNameW(h, c, 256);
            RECT r; GetWindowRect(h, out r);
            return string.Format("{0}HWND=0x{1:X} vis={2} class={3} title='{4}' rect={5},{6}..{7},{8} ({9}x{10})",
                pad, (ulong)h, IsWindowVisible(h), c, t, r.Left, r.Top, r.Right, r.Bottom,
                r.Right - r.Left, r.Bottom - r.Top);
        }

        public static List<string> Top(uint target)
        {
            var list = new List<string>();
            EnumProc cb = delegate(IntPtr h, IntPtr l)
            {
                uint pid; GetWindowThreadProcessId(h, out pid);
                if (pid == target) { list.Add(Line(h, "")); }
                return true;
            };
            EnumWindows(cb, IntPtr.Zero);
            return list;
        }

        public static List<string> Kids(IntPtr top)
        {
            var list = new List<string>();
            EnumProc cb = delegate(IntPtr h, IntPtr l)
            {
                list.Add(Line(h, "  "));
                return true;
            };
            EnumChildWindows(top, cb, IntPtr.Zero);
            return list;
        }
    }
}
'@
}

$procs = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue
if (-not $procs) { "процесс '$ProcessName' не найден"; exit 1 }
foreach ($p in $procs) {
    "=== $($p.ProcessName) pid $($p.Id) ==="
    $top = [Win32.EW]::Top([uint32]$p.Id)
    foreach ($line in $top) {
        $line
        if ($Children) {
            if ($line -match 'HWND=0x([0-9A-F]+)') {
                $h = [IntPtr][Int64]::Parse($matches[1], [System.Globalization.NumberStyles]::HexNumber)
                foreach ($k in [Win32.EW]::Kids($h)) { $k }
            }
        }
    }
}
