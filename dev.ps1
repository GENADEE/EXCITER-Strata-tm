# dev.ps1 — запуск cargo для Exciter-Strata в правильном MSVC-окружении (тот же порядок, что в
# MB-Limiter-Strata).
# Использование: pwsh -NoProfile -File dev.ps1 cargo test --release
# Аргументы берутся из $args: именованный параметр «съел» бы флаги вида --package/-p.
$Cmd = $args

$ErrorActionPreference = 'Continue'
$vcvars = 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path $vcvars)) {
    $vcvars = 'C:\Program Files\Microsoft Visual Studio\18\Community\VC\Auxiliary\Build\vcvars64.bat'
}

# 1) импортируем окружение MSVC из vcvars64.bat
$dump = cmd /c "`"$vcvars`" >NUL 2>&1 && set"
foreach ($line in $dump) {
    if ($line -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($matches[1])" -Value $matches[2] }
}

# 2) грабля: убираем C:\masm32\bin (там свой link.exe), чтобы rustc взял MSVC-ный
$env:PATH = (($env:PATH -split ';' | Where-Object { $_ -and $_ -notmatch 'masm32' }) -join ';')

Write-Host "link.exe -> $((Get-Command link.exe -ErrorAction SilentlyContinue).Source)"

Set-Location 'K:\Strata_work_dirs\Exciter-Strata'
Write-Host "cwd: $(Get-Location)"
Write-Host "run: $($Cmd -join ' ')"
$exe = $Cmd[0]
$rest = @()
if ($Cmd.Count -gt 1) { $rest = $Cmd[1..($Cmd.Count - 1)] }
& $exe @rest
exit $LASTEXITCODE
