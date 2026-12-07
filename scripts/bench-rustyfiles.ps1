# Runs the reproducible Onyx vs. RustyFiles benchmark suite on this machine.
# Usage:
#   .\scripts\bench-rustyfiles.ps1
#   .\scripts\bench-rustyfiles.ps1 -IncludeGuiIdle
#   .\scripts\bench-rustyfiles.ps1 -RustyFilesPath "C:\Program Files\RustyFiles\rustyfiles.exe"
[CmdletBinding()]
param(
    [switch]$IncludeGuiIdle,
    [string]$RustyFilesPath = "",
    [int]$IdleSeconds = 4
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot

$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$ramGB = [math]::Round($os.TotalVisibleMemorySize / 1MB, 2)

Write-Host "=== Onyx vs. RustyFiles Local Benchmark Suite ===" -ForegroundColor Cyan
Write-Host ("Host: {0} ({1}) | {2} ({3}C/{4}T) | {5} GB RAM" -f `
    $os.Caption.Trim(), $os.Version, $cpu.Name.Trim(), $cpu.NumberOfCores, $cpu.NumberOfLogicalProcessors, $ramGB)
Write-Host ""

Push-Location $repoRoot
try {
    Write-Host "==> Running release engine benchmark (100k enumerate, 10k copy std+verified, 10k ZIP extract, 100k search)..." -ForegroundColor Cyan
    cargo run --release -p onyx-ui-gpui --example onyx_bench
    if ($LASTEXITCODE -ne 0) {
        throw "onyx_bench failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

if ($IncludeGuiIdle) {
    Write-Host ""
    Write-Host "==> Running GUI startup & idle RAM measurement..." -ForegroundColor Cyan
    $perfScript = Join-Path $PSScriptRoot "measure-perf.ps1"
    & $perfScript -Runs 3 -IdleSeconds $IdleSeconds
}

if (-not [string]::IsNullOrWhiteSpace($RustyFilesPath)) {
    if (-not (Test-Path $RustyFilesPath)) {
        throw "RustyFiles executable not found at '$RustyFilesPath'."
    }
    Write-Host ""
    Write-Host "==> Measuring local RustyFiles GUI launch & idle RAM ($RustyFilesPath)..." -ForegroundColor Cyan
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $RustyFilesPath -PassThru
    $windowMs = $null
    try {
        while ($sw.ElapsedMilliseconds -lt 15000) {
            if ($proc.HasExited) {
                throw "RustyFiles exited early with code $($proc.ExitCode)."
            }
            $proc.Refresh()
            if ($proc.MainWindowHandle -ne [IntPtr]::Zero) {
                $sw.Stop()
                $windowMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
                break
            }
            Start-Sleep -Milliseconds 5
        }
        Start-Sleep -Seconds $IdleSeconds
        $proc.Refresh()
        $wsMB = [math]::Round($proc.WorkingSet64 / 1MB, 2)
        $pmMB = [math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
        Write-Host ("  RustyFiles MainWindowHandle ready: {0} ms" -f $windowMs) -ForegroundColor Green
        Write-Host ("  RustyFiles Idle WorkingSet64:     {0} MB" -f $wsMB) -ForegroundColor Green
        Write-Host ("  RustyFiles Idle PrivateMemory64:  {0} MB" -f $pmMB) -ForegroundColor Green
    }
    finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            $null = $proc.CloseMainWindow()
            if (-not $proc.WaitForExit(3000)) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            }
        }
        if ($null -ne $proc) {
            $proc.Dispose()
        }
    }
}
