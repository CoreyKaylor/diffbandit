# DiffBandit prebuilt binary installer for Windows (x86_64).
#
# Usage:
#   irm https://raw.githubusercontent.com/CoreyKaylor/diffbandit/main/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/CoreyKaylor/diffbandit/main/install.ps1))) -Version v0.3.0

[CmdletBinding()]
param(
    [string]$Version = $env:DIFFBANDIT_VERSION,
    [string]$InstallDir = $(if ($env:DIFFBANDIT_INSTALL_DIR) { $env:DIFFBANDIT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\diffbandit\bin" }),
    [string]$Repo = $(if ($env:DIFFBANDIT_REPO) { $env:DIFFBANDIT_REPO } else { "CoreyKaylor/diffbandit" }),
    [switch]$NoVerify
)

$ErrorActionPreference = "Stop"

function Resolve-LatestVersion {
    param([string]$RepoSlug)
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$RepoSlug/releases/latest" -Headers @{ "User-Agent" = "diffbandit-installer" }
    if (-not $release.tag_name) {
        throw "Could not determine latest release tag for $RepoSlug"
    }
    return [string]$release.tag_name
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = Resolve-LatestVersion -RepoSlug $Repo
} elseif (-not $Version.StartsWith("v")) {
    $Version = "v$Version"
}

$Target = "x86_64-pc-windows-msvc"
$Archive = "diffbandit-$Version-$Target.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("diffbandit-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

try {
    $ArchivePath = Join-Path $TempDir $Archive
    Write-Host "Downloading diffbandit $Version ($Target)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath

    if (-not $NoVerify) {
        $SumsPath = Join-Path $TempDir "SHA256SUMS.txt"
        Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath
        $Expected = $null
        foreach ($line in Get-Content $SumsPath) {
            if ($line -match '^([0-9a-fA-F]{64})\s+(.+)$') {
                if ($Matches[2].Trim() -eq $Archive) {
                    $Expected = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $Expected) {
            throw "Checksum entry for $Archive not found in SHA256SUMS.txt"
        }
        $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($Actual -ne $Expected) {
            throw "SHA-256 mismatch for ${Archive}: expected $Expected, got $Actual"
        }
        Write-Host "Verified SHA-256 checksum."
    }

    $ExtractDir = Join-Path $TempDir "extracted"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    $SourceBin = Join-Path $ExtractDir "diffbandit-$Version-$Target\diffbandit.exe"
    if (-not (Test-Path $SourceBin)) {
        throw "Extracted archive missing diffbandit.exe"
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $DestBin = Join-Path $InstallDir "diffbandit.exe"
    Copy-Item -Path $SourceBin -Destination $DestBin -Force

    $InstalledVer = (& $DestBin --version 2>$null)
    if (-not $InstalledVer) { $InstalledVer = "diffbandit $Version" }
    Write-Host "Installed $InstalledVer to $DestBin"

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $InPath = ($env:Path -split ';') -contains $InstallDir -or (($UserPath -split ';') -contains $InstallDir)
    if (-not $InPath) {
        Write-Host ""
        Write-Host "Note: $InstallDir is not in your PATH."
        Write-Host "Run this to add it permanently for your user:"
        Write-Host "  [Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path', 'User') + ';$InstallDir', 'User')"
    }
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Recurse -Force $TempDir
    }
}
