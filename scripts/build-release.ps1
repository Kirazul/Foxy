<#
.SYNOPSIS
  Builds a Foxy release: the exe, the tests, a portable copy and the installer, with SHA-256 hashes.

.DESCRIPTION
  1. cargo build --release -p foxy
  2. cargo test --workspace --lib            (skip with -SkipTests)
  3. .cache\voice: the offline speech-to-text engine and the "Foxy" wake word model (pinned sherpa-onnx runtime +
     int8 models, SHA-256 verified, downloaded once and reused; skip with -NoVoice). The installer ships them; the
     portable exe fetches them on first use.
  4. dist\Foxy-<version>-portable.exe
  5. dist\Foxy-<version>-setup.exe           (needs Inno Setup 6.6+ or 7; skipped with a hint if missing)
  6. dist\SHA256SUMS.txt

  The version comes from Cargo.toml ([workspace.package] version, or app\foxy's own).
  Works in Windows PowerShell 5.1 and PowerShell 7. Stops at the first error.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -SkipTests -NoInstaller
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -SkipBuild    # package the existing exe
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -NoVoice      # smaller installer, no offline voice
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$SkipTests,
    [switch]$NoInstaller,
    [switch]$NoVoice
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Dist = Join-Path $Root 'dist'

function Write-Step([string]$Text) { Write-Host "`n==> $Text" -ForegroundColor DarkYellow }

# Runs a native command and throws if it fails. stderr is left alone (cargo prints progress there), which
# keeps Windows PowerShell 5.1 from turning it into errors.
function Invoke-Native([string]$Exe, [string[]]$Arguments) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Exe @Arguments
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($code -ne 0) { throw "'$Exe $($Arguments -join ' ')' failed with exit code $code." }
}

function Find-Cargo {
    $cmd = Get-Command cargo -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path $fallback) { return $fallback }
    throw 'cargo not found. Install Rust from https://rustup.rs and try again.'
}

# The version of app\foxy: its own `version = "..."`, else [workspace.package] in the root Cargo.toml.
function Get-FoxyVersion {
    $pattern = '^\s*version\s*=\s*"([^"]+)"'
    $own = Select-String -Path (Join-Path $Root 'app\foxy\Cargo.toml') -Pattern $pattern | Select-Object -First 1
    if ($own) { return $own.Matches[0].Groups[1].Value }
    $inSection = $false
    foreach ($line in Get-Content (Join-Path $Root 'Cargo.toml')) {
        if ($line -match '^\s*\[(.+)\]\s*$') { $inSection = ($Matches[1] -eq 'workspace.package'); continue }
        if ($inSection -and $line -match $pattern) { return $Matches[1] }
    }
    throw 'No version found in app\foxy\Cargo.toml or [workspace.package] of Cargo.toml.'
}

# Inno Setup's command-line compiler: PATH, then the uninstall registry entries, then the usual folders.
function Find-Iscc {
    $cmd = Get-Command iscc -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $dirs = @()
    foreach ($name in 'Inno Setup 7_is1', 'Inno Setup 6_is1') {
        foreach ($hive in 'HKLM:\SOFTWARE', 'HKLM:\SOFTWARE\WOW6432Node', 'HKCU:\SOFTWARE') {
            $key = "$hive\Microsoft\Windows\CurrentVersion\Uninstall\$name"
            $item = Get-ItemProperty -Path $key -ErrorAction SilentlyContinue
            if ($item -and ($item.PSObject.Properties.Name -contains 'InstallLocation')) { $dirs += $item.InstallLocation }
        }
    }
    $pf86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    foreach ($v in '7', '6') {
        $dirs += (Join-Path $env:ProgramFiles "Inno Setup $v")
        if ($pf86) { $dirs += (Join-Path $pf86 "Inno Setup $v") }
        $dirs += (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup $v")
    }
    foreach ($d in $dirs) {
        if (-not $d) { continue }
        $exe = Join-Path $d 'ISCC.exe'
        if (Test-Path $exe) { return $exe }
    }
    return $null
}

$version = Get-FoxyVersion
# Windows version resources only take numbers: 1.2.3-beta.1 -> 1.2.3
$numericVersion = $version -replace '[-+].*$', ''
Write-Host "Foxy $version" -ForegroundColor White

$cargo = Find-Cargo
Push-Location $Root
try {
    if ($SkipBuild) {
        Write-Step 'Build skipped (-SkipBuild): packaging the existing release foxy.exe'
    } else {
        Write-Step 'Building foxy.exe (release)'
        Invoke-Native $cargo @('build', '--release', '-p', 'foxy')
    }
    # Where cargo put it: CARGO_TARGET_DIR when set, else the workspace's target folder.
    $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
    $exe = Join-Path $targetDir 'release\foxy.exe'
    if (-not (Test-Path $exe)) { throw "$exe is missing. Build it first (run without -SkipBuild)." }

    if ($SkipTests) {
        Write-Step 'Tests skipped (-SkipTests)'
    } else {
        Write-Step 'Running tests (cargo test --workspace --lib)'
        Invoke-Native $cargo @('test', '--workspace', '--lib')
    }

    $voice = Join-Path $Root '.cache\voice'
    if ($NoVoice) {
        Write-Step 'Offline voice skipped (-NoVoice): the installer will download it on first use'
    } else {
        # The pinned URLs and SHA-256 hashes live in crates\foxy-voice\src\local.rs; this reuses that code.
        Write-Step 'Fetching the offline voice engine into .cache\voice (pinned, SHA-256 verified)'
        Invoke-Native $cargo @('run', '--release', '-q', '-p', 'foxy-voice', '--example', 'local_voice', '--', '--fetch', $voice)
    }

    Write-Step 'Writing dist\'
    New-Item -ItemType Directory -Force -Path $Dist | Out-Null
    # Only this version's outputs are replaced; older releases in dist\ are left alone.
    $portable = Join-Path $Dist "Foxy-$version-portable.exe"
    $setup = Join-Path $Dist "Foxy-$version-setup.exe"
    foreach ($f in $portable, $setup) { if (Test-Path $f) { Remove-Item -LiteralPath $f -Force } }
    Copy-Item -LiteralPath $exe -Destination $portable
    Write-Host "  $portable"

    $outputs = @($portable)
    # The one-line installer (irm .../releases/latest/download/install.ps1 | iex) ships next to the exes.
    $installer = Join-Path $Dist 'install.ps1'
    Copy-Item -LiteralPath (Join-Path $Root 'scripts\install.ps1') -Destination $installer -Force
    Write-Host "  $installer"
    if ($NoInstaller) {
        Write-Step 'Installer skipped (-NoInstaller)'
    } else {
        $iscc = Find-Iscc
        if (-not $iscc) {
            Write-Step 'Installer skipped: Inno Setup is not installed'
            Write-Host '  Install it (per-user or admin), then run this script again:' -ForegroundColor Yellow
            Write-Host '    winget install --id JRSoftware.InnoSetup.7 -e' -ForegroundColor Yellow
            Write-Host '  (Inno Setup 6.6 or newer also works: winget install --id JRSoftware.InnoSetup -e)' -ForegroundColor Yellow
        } else {
            $art = Join-Path $Root 'brand\foxy\installer\wizard-100.png'
            if (-not (Test-Path $art)) {
                throw "Installer art is missing. Generate it: python brand\foxy\tools\installer_art.py"
            }
            Write-Step "Compiling the installer ($iscc)"
            $isccArgs = @(
                '/Qp',
                "/DAppVersion=$version",
                "/DAppNumericVersion=$numericVersion",
                "/DSourceExe=$exe",
                "/DOutputDir=$Dist"
            )
            if ($NoVoice) { $isccArgs += '/DNoVoice' } else { $isccArgs += "/DVoiceDir=$voice" }
            Invoke-Native $iscc ($isccArgs + @(Join-Path $Root 'installer\foxy.iss'))
            if (-not (Test-Path $setup)) { throw "ISCC reported success but $setup is missing." }
            Write-Host "  $setup"
            $outputs += $setup
        }
    }

    Write-Step 'SHA-256'
    $lines = foreach ($f in $outputs) {
        $hash = (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash.ToLowerInvariant()
        $size = '{0:N1} MB' -f ((Get-Item -LiteralPath $f).Length / 1MB)
        Write-Host ("  {0}  {1}  ({2})" -f $hash, (Split-Path -Leaf $f), $size)
        '{0}  {1}' -f $hash, (Split-Path -Leaf $f)
    }
    $sums = Join-Path $Dist 'SHA256SUMS.txt'
    # ASCII so `sha256sum -c` and GitHub release pages read it as-is.
    $lines | Set-Content -LiteralPath $sums -Encoding Ascii
    Write-Host "  $sums"
    Write-Host "`nDone." -ForegroundColor Green
} finally {
    Pop-Location
}
