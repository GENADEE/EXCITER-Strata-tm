# tools/measure_png.ps1 — замеры по PNG: размер, цвет углов, габарит содержимого,
# позиции горизонтальных разделителей и диаметр ручек по строке.
param(
    [Parameter(Mandatory = $true, Position = 0)][string] $Path,
    [int] $Row = -1,          # строка, по которой искать вертикальные границы (по умолчанию — середина)
    [switch] $FindKnobs
)
Add-Type -AssemblyName System.Drawing
$bmp = [System.Drawing.Bitmap]::FromFile($Path)
Write-Host "файл: $Path"
Write-Host "размер: $($bmp.Width) x $($bmp.Height)"

$corner = $bmp.GetPixel(2, 2)
Write-Host "цвет угла (2,2): R=$($corner.R) G=$($corner.G) B=$($corner.B)"

function Same([System.Drawing.Color]$a, [System.Drawing.Color]$b, [int]$tol = 6) {
    [Math]::Abs($a.R - $b.R) -le $tol -and [Math]::Abs($a.G - $b.G) -le $tol -and [Math]::Abs($a.B - $b.B) -le $tol
}

# 1) Габарит содержимого, отличного от цвета фона (угла).
$minX = $bmp.Width; $maxX = -1; $minY = $bmp.Height; $maxY = -1
for ($y = 0; $y -lt $bmp.Height; $y += 3) {
    for ($x = 0; $x -lt $bmp.Width; $x += 3) {
        if (-not (Same $bmp.GetPixel($x, $y) $corner)) {
            if ($x -lt $minX) { $minX = $x }; if ($x -gt $maxX) { $maxX = $x }
            if ($y -lt $minY) { $minY = $y }; if ($y -gt $maxY) { $maxY = $y }
        }
    }
}
Write-Host "содержимое отличное от фона: x $minX..$maxX, y $minY..$maxY"

# 2) Горизонтальные линии (разделители панелей): строки, где почти все пиксели темнее фона+мало отличаются,
#    но при этом вся строка одного цвета, отличного от фона.
Write-Host "--- сплошные горизонтальные линии (вся строка одного цвета, не фон) ---"
for ($y = 0; $y -lt $bmp.Height; $y++) {
    $c = $bmp.GetPixel(40, $y)
    if (Same $c $corner) { continue }
    $ok = $true
    for ($x = 60; $x -lt $bmp.Width - 40; $x += 37) {
        if (-not (Same $bmp.GetPixel($x, $y) $c)) { $ok = $false; break }
    }
    if ($ok) { Write-Host ("  y={0}  R={1} G={2} B={3}" -f $y, $c.R, $c.G, $c.B) }
}

# 3) Вертикальные границы на выбранной строке: где цвет меняется.
if ($Row -lt 0) { $Row = [int]($bmp.Height * 0.78) }
Write-Host "--- переходы цвета на строке y=$Row ---"
$prev = $bmp.GetPixel(0, $Row); $runs = @()
$start = 0
for ($x = 1; $x -lt $bmp.Width; $x++) {
    $c = $bmp.GetPixel($x, $Row)
    if (-not (Same $c $prev 10)) { $runs += "x=$start..$($x-1)"; $prev = $c; $start = $x }
}
$runs += "x=$start..$($bmp.Width-1)"
Write-Host ("  " + ($runs -join ' | '))

$bmp.Dispose()
