param(
    [switch]$Force
)
$ErrorActionPreference = 'Stop'
$stateDir = if ($env:FLOW_STATE_DIR) { $env:FLOW_STATE_DIR } else { Join-Path $HOME '.google-flow-obscura-mcp' }
$binDir = Join-Path $stateDir 'bin'
$verFile = Join-Path $binDir 'version.txt'
$stampFile = Join-Path $stateDir 'last_obscura_update_check.txt'
$logFile = Join-Path $stateDir 'obscura-updater.log'

function Write-Log($msg) {
    $ts = (Get-Date).ToString('yyyy-MM-ddTHH:mm:ssK')
    Add-Content -Path $logFile -Value "[$ts] $msg"
}

try {
    if (-not $Force -and (Test-Path $stampFile)) {
        $last = (Get-Item $stampFile).LastWriteTimeUtc
        if (((Get-Date).ToUniversalTime() - $last).TotalHours -lt 24) {
            exit 0
        }
    }
    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    Set-Content -Path $stampFile -Value (Get-Date).ToUniversalTime().ToString('o')

    $current = if (Test-Path $verFile) { (Get-Content $verFile -Raw).Trim() } else { 'none' }
    $headers = @{ 'User-Agent' = 'google-flow-obscura-mcp-updater'; 'Accept' = 'application/vnd.github+json' }
    $rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/h4ckf0r0day/obscura/releases/latest' -Headers $headers -TimeoutSec 15
    $latest = ($rel.tag_name).Trim()

    if (-not $latest -or $latest -eq $current) {
        Write-Log "Up to date: installed=$current latest=$latest"
        exit 0
    }

    $asset = $rel.assets | Where-Object { $_.name -match 'x86_64-windows.*stealth.*\.zip$' } | Select-Object -First 1
    if (-not $asset) {
        $asset = $rel.assets | Where-Object { $_.name -match 'x86_64-windows.*\.zip$' } | Select-Object -First 1
    }
    if (-not $asset) {
        Write-Log "No Windows x86_64 zip asset found in release $latest"
        exit 0
    }

    Write-Log "Upgrading Obscura $current -> $latest ($($asset.name))"
    $tmpDir = Join-Path $env:TEMP ("obscura_upgrade_" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    $zipPath = Join-Path $tmpDir $asset.name
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath -Headers $headers -TimeoutSec 120
    $extDir = Join-Path $tmpDir 'extracted'
    Expand-Archive -Path $zipPath -DestinationPath $extDir -Force

    for ($i = 0; $i -lt 15; $i++) {
        if (-not (Get-Process obscura -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Seconds 2
    }
    if (Get-Process obscura -ErrorAction SilentlyContinue) {
        Write-Log "Deferred swap for ${latest}: obscura.exe busy; will retry next cycle"
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmpDir
        exit 0
    }

    Get-ChildItem -Path $extDir -Recurse -File | Where-Object { $_.Extension -in '.exe','.dll' } | ForEach-Object {
        Copy-Item -Path $_.FullName -Destination (Join-Path $binDir $_.Name) -Force
    }
    Set-Content -Path $verFile -Value $latest
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmpDir
    Write-Log "Successfully upgraded Obscura to $latest"
} catch {
    Write-Log "Update check error: $($_.Exception.Message)"
}
