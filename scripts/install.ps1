<#
.SYNOPSIS
  Installs (or updates) Foxy from the latest GitHub release, checking its SHA-256 first.

.DESCRIPTION
  One line, in PowerShell:
      irm https://github.com/Kirazul/Foxy/releases/latest/download/install.ps1 | iex
  or from cmd / any shell:
      powershell -ExecutionPolicy Bypass -c "irm https://github.com/Kirazul/Foxy/releases/latest/download/install.ps1 | iex"

  What it does, in order:
    1. Checks this is 64-bit Windows 10 (1809) or newer.
    2. Asks GitHub for the latest release and downloads the setup (or portable) exe and SHA256SUMS.txt.
    3. Compares the download's SHA-256 with the line in SHA256SUMS.txt. On any mismatch nothing is installed.
    4. Installs for the current user only (no admin, no UAC prompt) into %LOCALAPPDATA%\Programs\Foxy, then starts Foxy.
  Your settings and API key (user environment variables) are kept on update.

  Options, as environment variables set before the line above:
    $env:FOXY_PORTABLE = '1'     portable exe only, no installer (voice models download on first use)
    $env:FOXY_VERSION  = '0.1.0' a specific release instead of the latest
    $env:FOXY_NO_START = '1'     do not start Foxy afterwards
    $env:FOXY_UNINSTALL = '1'    remove Foxy (settings and keys stay in your user environment)
    $env:FOXY_INSTALL_DIR        portable only: where to put foxy.exe (default %LOCALAPPDATA%\Programs\Foxy)
#>
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is many times faster without the progress bar.
$Repo = 'Kirazul/Foxy'
$Dest = if ($env:FOXY_INSTALL_DIR) { $env:FOXY_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\Foxy' }

function Say($m) { Write-Host "  $m" }
function Fail($m) { Write-Host "  Foxy was not installed: $m" -ForegroundColor Red; throw "foxy-install: $m" }

function Install-Foxy {
    Write-Host ''
    Write-Host '  Foxy installer' -ForegroundColor DarkYellow

    # 1. This PC.
    if (-not [Environment]::Is64BitOperatingSystem) { Fail 'Foxy needs 64-bit Windows.' }
    $build = [Environment]::OSVersion.Version.Build
    if ([Environment]::OSVersion.Version.Major -lt 10 -or $build -lt 17763) { Fail "Foxy needs Windows 10 1809 or newer (this PC is build $build)." }
    # PowerShell 5.1 may default to TLS 1.0; GitHub needs 1.2+.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    if ($env:FOXY_UNINSTALL -eq '1') { return Uninstall-Foxy }

    # 2. The release.
    $api = if ($env:FOXY_RELEASE_API) { $env:FOXY_RELEASE_API } elseif ($env:FOXY_VERSION) { "https://api.github.com/repos/$Repo/releases/tags/v$($env:FOXY_VERSION.TrimStart('v'))" } else { "https://api.github.com/repos/$Repo/releases/latest" }
    try { $rel = Invoke-RestMethod -Uri $api -Headers @{ 'User-Agent' = 'foxy-installer' } }
    catch { Fail "could not reach GitHub ($($_.Exception.Message)). Check your connection and try again." }
    $kind = if ($env:FOXY_PORTABLE -eq '1') { 'portable' } else { 'setup' }
    $asset = $rel.assets | Where-Object { $_.name -match "^Foxy-.+-$kind\.exe$" } | Select-Object -First 1
    $sums = $rel.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1
    if (-not $asset) { Fail "release $($rel.tag_name) has no $kind exe." }
    if (-not $sums) { Fail "release $($rel.tag_name) has no SHA256SUMS.txt, so the download cannot be checked." }
    Say "Version $($rel.tag_name.TrimStart('v')) ($kind, $([math]::Round($asset.size / 1MB)) MB)"

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("foxy-install-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $file = Join-Path $tmp $asset.name
        $sumFile = Join-Path $tmp 'SHA256SUMS.txt'
        Say 'Downloading...'
        try {
            Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $file -UseBasicParsing
            Invoke-WebRequest -Uri $sums.browser_download_url -OutFile $sumFile -UseBasicParsing
        } catch { Fail "download failed ($($_.Exception.Message))." }

        # 3. The checksum.
        $line = Get-Content -LiteralPath $sumFile | Where-Object { ((($_ -split '\s+', 2)[1]) -replace '^\*', '') -eq $asset.name } | Select-Object -First 1
        if (-not $line) { Fail "$($asset.name) is not listed in SHA256SUMS.txt." }
        $expected = ($line -split '\s+')[0].ToLowerInvariant()
        if ($expected -notmatch '^[0-9a-f]{64}$') { Fail 'SHA256SUMS.txt has a malformed line.' }
        $actual = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) { Fail "checksum mismatch (expected $expected, got $actual)." }
        Say 'Checksum OK'

        # 4. Install.
        Get-Process foxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($Dest, 'OrdinalIgnoreCase') } | ForEach-Object {
            Say 'Closing the running Foxy to update it...'
            $_ | Stop-Process -Force; $_.WaitForExit(5000) | Out-Null
        }
        if ($kind -eq 'setup') {
            Say 'Installing for this user (no admin needed)...'
            $p = Start-Process -FilePath $file -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', '/SP-' -PassThru -Wait
            if ($p.ExitCode -ne 0) { Fail "the setup exited with code $($p.ExitCode)." }
        } else {
            New-Item -ItemType Directory -Force -Path $Dest | Out-Null
            Copy-Item -LiteralPath $file -Destination (Join-Path $Dest 'foxy.exe') -Force
        }
        $exe = Join-Path $Dest 'foxy.exe'
        if (-not (Test-Path $exe)) { Fail "foxy.exe is missing from $Dest after install." }
        Say "Installed to $Dest"

        if ($env:FOXY_NO_START -ne '1') { Start-Process -FilePath $exe; Say 'Foxy is starting. Look for the fox at the edge of your screen.' }
        Write-Host '  Done.' -ForegroundColor Green
        Write-Host ''
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Uninstall-Foxy {
    $u = Join-Path $Dest 'unins000.exe'
    Get-Process foxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($Dest, 'OrdinalIgnoreCase') } | Stop-Process -Force
    if (Test-Path $u) {
        $p = Start-Process -FilePath $u -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -PassThru -Wait
        if ($p.ExitCode -ne 0) { Fail "the uninstaller exited with code $($p.ExitCode)." }
    } elseif (Test-Path $Dest) {
        Remove-Item -LiteralPath $Dest -Recurse -Force
    } else { Say 'Foxy is not installed.'; return }
    Write-Host '  Foxy was removed. Your settings and keys stay in your user environment.' -ForegroundColor Green
}

Install-Foxy
