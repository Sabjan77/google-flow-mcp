# Template: Copy to ~/.google-flow-obscura-mcp/start-remote-mcp.ps1
# Save your Cloudflare Tunnel connector token to ~/.google-flow-obscura-mcp/tunnel.token (never commit tokens!)
$ErrorActionPreference = 'Stop'
$stateDir = Join-Path $HOME '.google-flow-obscura-mcp'
$mcpBin = '<PATH_TO_REPO>\target\release\google-flow-obscura-mcp.exe'
$cfBin = 'C:\Program Files (x86)\cloudflared\cloudflared.exe'
$token = (Get-Content "$stateDir\tunnel.token" -Raw).Trim()

$env:FLOW_ENGINE = 'hybrid'

$updater = Join-Path $stateDir 'update-obscura.ps1'
if (Test-Path $updater) {
    Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-WindowStyle','Hidden','-File',$updater -WindowStyle Hidden
}

$mcpRunning = Get-CimInstance Win32_Process | Where-Object {
    $_.Name -eq 'google-flow-obscura-mcp.exe' -and $_.CommandLine -match 'serve'
}
if (-not $mcpRunning) {
    Start-Process -FilePath $mcpBin -ArgumentList 'serve','--bind','127.0.0.1:8771' -WindowStyle Hidden -RedirectStandardOutput "$stateDir\serve.out.log" -RedirectStandardError "$stateDir\serve.err.log"
    Start-Sleep -Seconds 1
}

$cfRunning = Get-CimInstance Win32_Process | Where-Object {
    $_.Name -eq 'cloudflared.exe' -and $_.CommandLine -match [regex]::Escape($token.Substring(0, 24))
}
if (-not $cfRunning) {
    Start-Process -FilePath $cfBin -ArgumentList 'tunnel','--no-autoupdate','run','--token',$token -WindowStyle Hidden -RedirectStandardOutput "$stateDir\tunnel.out.log" -RedirectStandardError "$stateDir\tunnel.err.log"
}
