$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$stateDir = if ($env:FLOW_STATE_DIR) { $env:FLOW_STATE_DIR } else { Join-Path $HOME '.google-flow-obscura-mcp' }
$binDir = Join-Path $stateDir 'bin'
New-Item -ItemType Directory -Force -Path $binDir, (Join-Path $stateDir 'downloads'), (Join-Path $stateDir 'cache') | Out-Null

Write-Host "[1/4] Building google-flow-obscura-mcp release binary..."
Push-Location $repoRoot
cargo build --release -p flow-mcp
Pop-Location

$exe = Join-Path $repoRoot 'target\release\google-flow-obscura-mcp.exe'
Copy-Item -Path (Join-Path $PSScriptRoot 'update-obscura.ps1') -Destination (Join-Path $stateDir 'update-obscura.ps1') -Force

Write-Host "[2/4] Downloading latest Windows stealth Obscura runtime..."
& (Join-Path $stateDir 'update-obscura.ps1') -Force

Write-Host "[3/4] Auto-installing google-flow-mcp SKILL.md into AI agent skill directories..."
& $exe install-skill

Write-Host "[4/4] Running doctor check..."
& $exe doctor
Write-Host "Done! Next: run '$exe sync' after signing into flow.google.com in Firefox."
