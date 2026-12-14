# tools/profile_png.ps1 — профиль PNG: по строкам считает непустые пиксели и рисует профиль,
# плюс ищет вертикальные рамки (группы egui) в указанной полосе строк.
param(
    [Parameter(Mandatory = $true, Position = 0)][string] $Path,
    [int] $Y0 = 0,
    [int] $Y1 = -1,
    [int] $Step = 10
)
Add-Type -AssemblyName System.Drawing
$bmp = [System.Drawing.Bitmap]::FromFile($Path)
if ($Y1 -lt 0) { $Y1 = $bmp.Height - 1 }
$bg = $bmp.GetPixel(2, 2)
function Diff([System.Drawing.Color]$a, [System.Drawing.Color]$b) {
    [Math]::Abs($a.R - $b.R) -gt 6 -or [Math]::Abs($a.G - $b.G) -gt 6 -or [Math]::Abs($a.B - $b.B) -gt 6
}
Write-Host "$Path  $($bmp.Width)x$($bmp.Height)  bg=$($bg.R),$($bg.G),$($bg.B)"
Write-Host "y     nonbg   minx..maxx"
for ($y = $Y0; $y -le $Y1; $y += $Step) {
    $n = 0; $minx = -1; $maxx = -1
    for ($x = 0; $x -lt $bmp.Width; $x += 2) {
        if (Diff $bmp.GetPixel($x, $y) $bg) {
            $n++; if ($minx -lt 0) { $minx = $x }; $maxx = $x
        }
    }
    Write-Host ("{0,4}  {1,6}  {2}..{3}" -f $y, $n, $minx, $maxx)
}
$bmp.Dispose()
