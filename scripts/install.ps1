# One-line installer for HyperCode (Windows PowerShell 5.1+).
#
#   irm https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.ps1 | iex
#
# Direct invocation with parameters:
#   ./install.ps1 [-Version 0.3.0] [-BinDir C:\bin] [-AddToPath]
#
# Environment overrides (also work through `iex`, where parameters cannot
# be passed): HYPERCODE_VERSION, HYPERCODE_RELEASE_BASE, HYPERCODE_API_BASE.
param(
    [string]$Version = "",
    [string]$BinDir = "",
    [switch]$AddToPath
)

$prevErrorAction = $ErrorActionPreference
$ErrorActionPreference = "Stop"
try {

$Repo = "AndroZa0812/HyperInfer"
$BinName = "hypercode"
$UserAgent = "hypercode-installer"

# TLS 1.2 for Windows PowerShell 5.1 defaults.
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}

if (-not $Version) { $Version = if ($env:HYPERCODE_VERSION) { $env:HYPERCODE_VERSION } else { "" } }
if (-not $BinDir) { $BinDir = if ($env:HYPERCODE_BIN_DIR) { $env:HYPERCODE_BIN_DIR } else { Join-Path $env:USERPROFILE ".hypercode\bin" } }
$ReleaseBase = if ($env:HYPERCODE_RELEASE_BASE) { $env:HYPERCODE_RELEASE_BASE } else { "https://github.com/$Repo/releases" }
$ApiBase = if ($env:HYPERCODE_API_BASE) { $env:HYPERCODE_API_BASE } else { "https://api.github.com" }

function Fail([string]$Message) {
    # `throw`, not `exit`: under `irm | iex` the script runs in the caller's
    # session, and `exit` would close the user's entire console before the
    # message could be read. A terminating error surfaces the message and,
    # when run as a script file, still fails with a non-zero exit.
    throw "install.ps1: error: $Message"
}

# --- OS / arch detection ----------------------------------------------------
# PROCESSOR_ARCHITEW6432 is set when 32-bit PowerShell runs on 64-bit Windows
# (WoW64). Prefer it so the correct binary is selected.
$arch = $env:PROCESSOR_ARCHITECTURE
if ($env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }
$target = $null
switch ($arch) {
    "AMD64" { $target = "x86_64-pc-windows-msvc" }
    "ARM64" { Fail "no ARM64 build is published yet (open an issue if you need one)" }
    default { Fail "unsupported architecture: $arch" }
}

# --- Resolve version --------------------------------------------------------
if (-not $Version) {
    try {
        $latest = Invoke-RestMethod -Uri "$ApiBase/repos/$Repo/releases/latest" -UserAgent $UserAgent
        $Version = ($latest.tag_name -replace '^v', '')
    } catch {
        Fail "could not resolve the latest release from $ApiBase (set -Version or `$env:HYPERCODE_VERSION to pin a version)"
    }
}

$asset = "$BinName-v$Version-$target.zip"
$downloadUrl = "$ReleaseBase/download/v$Version/$asset"

Write-Host "Installing $BinName v$Version ($target)"

# --- Download ---------------------------------------------------------------
$tempDir = Join-Path ([IO.Path]::GetTempPath()) ("hypercode-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tempDir | Out-Null

try {
    try {
        Invoke-WebRequest -Uri $downloadUrl -OutFile (Join-Path $tempDir $asset) -UseBasicParsing -UserAgent $UserAgent
    } catch {
        Fail "download failed: $downloadUrl"
    }
    try {
        Invoke-WebRequest -Uri "$ReleaseBase/download/v$Version/SHA256SUMS" -OutFile (Join-Path $tempDir "SHA256SUMS") -UseBasicParsing -UserAgent $UserAgent
    } catch {
        Fail "download failed: $ReleaseBase/download/v$Version/SHA256SUMS"
    }

    # --- Verify SHA-256 -------------------------------------------------------
    $expected = $null
    foreach ($line in Get-Content (Join-Path $tempDir "SHA256SUMS")) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s\s(.+)$' -and $Matches[2].Trim() -eq $asset) {
            $expected = $Matches[1].ToLowerInvariant()
            break
        }
    }
    if (-not $expected) { Fail "no checksum for $asset in SHA256SUMS" }

    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $tempDir $asset)).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Fail "checksum mismatch for ${asset}: expected $expected, got $actual"
    }
    Write-Host "Checksum verified."

    # --- Extract and install --------------------------------------------------
    Expand-Archive -Path (Join-Path $tempDir $asset) -DestinationPath $tempDir -Force
    $exe = Join-Path $tempDir "$BinName.exe"
    if (-not (Test-Path $exe)) { Fail "$asset did not contain a '$BinName.exe' binary" }

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    $dest = Join-Path $BinDir "$BinName.exe"
    Copy-Item $exe "$dest.new" -Force
    Move-Item "$dest.new" $dest -Force

    Write-Host "Installed $dest"

    # --- PATH guidance --------------------------------------------------------
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $pathEntries = if ($userPath) { $userPath.Split(';') } else { @() }
    $alreadyOnPath = $pathEntries | Where-Object { $_.Trim().TrimEnd('\') -ieq $BinDir.Trim().TrimEnd('\') }
    if (-not $alreadyOnPath) {
        if ($AddToPath) {
            [Environment]::SetEnvironmentVariable("Path", "$userPath;$BinDir", "User")
            Write-Host "Added $BinDir to your user PATH (restart terminals to pick it up)."
        } else {
            Write-Host ""
            Write-Host "Add $BinName to your PATH, or re-run with -AddToPath."
        }
    }

    Write-Host "Run '$BinName --help' to get started."
} finally {
    Remove-Item -Recurse -Force $tempDir -ErrorAction SilentlyContinue
}
} finally {
    $ErrorActionPreference = $prevErrorAction
}
