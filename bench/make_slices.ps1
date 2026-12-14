# Делает ровные 60-секундные срезы для калибровки уставки.
# Читает bench\calibration.txt (label<TAB>путь<TAB>имя.raw) и пишет .raw рядом со скриптом:
# стерео, 48 кГц, f32 little-endian — тот же формат, что читает тест real_audio.rs.
# Срез берётся с 35% длины трека: вступление обычно тише и суше, а середина — то, что и надо калибровать.
$ErrorActionPreference = 'Stop'
$bench = Split-Path -Parent $MyInvocation.MyCommand.Path
Get-Content (Join-Path $bench 'calibration.txt') | Where-Object { $_ -and $_ -notmatch '^#' } | ForEach-Object {
    $cols = $_ -split "`t"
    if ($cols.Count -lt 3) { Write-Warning "строка без табов: $cols[0]"; return }
    $label = $cols[0]; $src = $cols[1]; $out = Join-Path $bench $cols[2]
    if (-not (Test-Path -LiteralPath $src)) { Write-Warning "нет исходника: $src"; return }
    $dur = [double](ffprobe -v error -show_entries format=duration -of csv=p=0 "$src")
    $start = [math]::Max(0.0, 0.35 * $dur)
    $len = [math]::Min(60.0, [math]::Max(10.0, $dur - $start - 1.0))
    ffmpeg -y -v error -ss ("{0:F3}" -f $start) -i "$src" -t ("{0:F3}" -f $len) -ac 2 -ar 48000 -c:a pcm_f32le -f f32le "$out"
    $bytes = (Get-Item -LiteralPath $out).Length
    Write-Output ("{0,-18} {1,7:F1} с  срез {2:F1} с с {3:F1} с  {4} Б" -f $label, $dur, $len, $start, $bytes)
}
