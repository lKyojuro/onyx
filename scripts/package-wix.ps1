# Builds the Onyx Windows Installer (.msi) package using WiX Toolset v4+.
# Usage:
#   .\scripts\package-wix.ps1
#   .\scripts\package-wix.ps1 -SkipBuild -OutputDir dist -Version 0.1.0
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$Require,
    [string]$OutputDir = "dist",
    [string]$Version = "",
    [string]$BinaryPath = "",
    [string]$LauncherBinaryPath = "",
    [string]$CertPath = "",
    [string]$CertPassword = "",
    [string]$CertThumbprint = "",
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

$ErrorActionPreference = "Stop"

function Get-SignToolPath {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($null -ne $cmd) {
        return $cmd.Source
    }
    $sdkCandidates = Get-ChildItem -Path "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object {
            $verText = $_.Directory.Parent.Name
            $parsed = $null
            if ([version]::TryParse($verText, [ref]$parsed)) { $parsed } else { [version]"0.0.0.0" }
        } -Descending
    if ($sdkCandidates) {
        return $sdkCandidates[0].FullName
    }
    throw "Windows SDK 'signtool.exe' was not found on PATH or under Windows Kits 10."
}

function Invoke-OnyxCodeSign {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath
    )

    $signTool = Get-SignToolPath
    $signArgs = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256")
    if (-not [string]::IsNullOrWhiteSpace($CertPath)) {
        $signArgs += @("/f", $CertPath)
        if (-not [string]::IsNullOrWhiteSpace($CertPassword)) {
            $signArgs += @("/p", $CertPassword)
        }
    } elseif (-not [string]::IsNullOrWhiteSpace($CertThumbprint)) {
        $signArgs += @("/sha1", $CertThumbprint)
    } else {
        return
    }
    $signArgs += $FilePath

    Write-Host "==> Signing '$FilePath' with Authenticode (SHA-256)" -ForegroundColor Cyan
    & $signTool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed for '$FilePath' with exit code $LASTEXITCODE"
    }
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not [System.IO.Path]::IsPathRooted($OutputDir)) {
    $OutputDir = Join-Path $repoRoot $OutputDir
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content (Join-Path $repoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.0"
    }
}

$wxsPath = Join-Path $repoRoot "packaging\wix\onyx.wxs"
if (-not (Test-Path $wxsPath)) {
    throw "WiX source not found at '$wxsPath'."
}

Write-Host "==> Validating WiX XML ($wxsPath)" -ForegroundColor Cyan
[xml]$wxsXml = Get-Content $wxsPath -Raw
if ($null -eq $wxsXml.Wix -or $null -eq $wxsXml.Wix.Package) {
    throw "Invalid WiX manifest: missing <Wix> or <Package> root elements."
}
Write-Host "WiX XML validation passed (UpgradeCode=$($wxsXml.Wix.Package.UpgradeCode), Scope=$($wxsXml.Wix.Package.Scope))." -ForegroundColor Green

$wixCmd = Get-Command wix -ErrorAction SilentlyContinue
if ($null -eq $wixCmd) {
    Write-Warning "WiX Toolset v4+ ('wix' CLI) is not installed or not on PATH."
    Write-Host "To install WiX Toolset v4+, run one of:" -ForegroundColor Yellow
    Write-Host "  dotnet tool install --global wix --version 5.*"
    Write-Host "  winget install WiXToolset.WiXToolset"
    if ($Require) {
        Write-Error "WiX Toolset is required (-Require was specified), failing build." -ErrorAction Continue
        exit 1
    }
    Write-Host "Exiting cleanly without building .msi (XML validation succeeded)." -ForegroundColor Yellow
    exit 0
}

if (-not $SkipBuild) {
    Write-Host "==> cargo build --release --bin onyx --bin onyx-launch" -ForegroundColor Cyan
    Push-Location $repoRoot
    try {
        cargo build --release --bin onyx --bin onyx-launch
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
}

if (-not [string]::IsNullOrWhiteSpace($BinaryPath)) {
    $exePath = $BinaryPath
} elseif (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
    $exePath = Join-Path $env:CARGO_TARGET_DIR "release\onyx.exe"
} else {
    $exePath = Join-Path $repoRoot "target\release\onyx.exe"
}

if (-not (Test-Path $exePath)) {
    throw "Release binary not found at '$exePath'. Pass -BinaryPath, set CARGO_TARGET_DIR, or run without -SkipBuild."
}

if (-not [string]::IsNullOrWhiteSpace($LauncherBinaryPath)) {
    $launcherPath = $LauncherBinaryPath
} else {
    $launcherPath = Join-Path (Split-Path -Parent $exePath) "onyx-launch.exe"
}

if (-not (Test-Path $launcherPath)) {
    throw "Launcher binary not found at '$launcherPath'. Pass -LauncherBinaryPath or run without -SkipBuild."
}

$shouldSign = (-not [string]::IsNullOrWhiteSpace($CertPath)) -or (-not [string]::IsNullOrWhiteSpace($CertThumbprint))
if ((-not [string]::IsNullOrWhiteSpace($CertPath)) -and (-not (Test-Path $CertPath))) {
    throw "Code-signing certificate file not found at '$CertPath'."
}
if ($shouldSign) {
    Invoke-OnyxCodeSign -FilePath $exePath
    Invoke-OnyxCodeSign -FilePath $launcherPath
}

if (-not (Test-Path $OutputDir)) {
    New-Item -ItemType Directory -Path $OutputDir | Out-Null
}

$msiName = "onyx-$Version-win64.msi"
$msiPath = Join-Path $OutputDir $msiName
$iconPath = Join-Path $repoRoot "assets\branding\onyx.ico"

Write-Host "==> Building MSI package with WiX ($($wixCmd.Source))" -ForegroundColor Cyan
& $wixCmd.Source build $wxsPath `
    -arch x64 `
    -d "ProductVersion=$Version" `
    -d "ExePath=$exePath" `
    -d "LauncherExePath=$launcherPath" `
    -d "RepoRoot=$repoRoot" `
    -d "IconPath=$iconPath" `
    -o $msiPath

if ($LASTEXITCODE -ne 0) {
    throw "wix build failed with exit code $LASTEXITCODE"
}
if (-not (Test-Path $msiPath)) {
    throw "Expected MSI output was not created at '$msiPath'."
}

if ($shouldSign) {
    Invoke-OnyxCodeSign -FilePath $msiPath
}

$hash = (Get-FileHash -Path $msiPath -Algorithm SHA256).Hash
$sha256Path = "$msiPath.sha256"
"$hash  $msiName" | Out-File -FilePath $sha256Path -Encoding ascii

Write-Host ""
Write-Host "MSI package created:" -ForegroundColor Green
Write-Host "  $msiPath"
Write-Host "  $sha256Path"
Write-Host "SHA-256: $hash"
