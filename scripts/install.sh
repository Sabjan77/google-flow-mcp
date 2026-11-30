#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STATE_DIR="${FLOW_STATE_DIR:-$HOME/.google-flow-obscura-mcp}"
mkdir -p "$STATE_DIR/bin" "$STATE_DIR/downloads" "$STATE_DIR/cache"

echo "[1/3] Building google-flow-obscura-mcp release binary..."
(cd "$REPO_ROOT" && cargo build --release -p flow-mcp)

BIN="$REPO_ROOT/target/release/google-flow-obscura-mcp"

echo "[2/3] Auto-installing google-flow-mcp SKILL.md into AI agent skill directories..."
"$BIN" install-skill

echo "[3/3] Running doctor check..."
"$BIN" doctor
echo "Done! Download the latest Obscura release for your OS from https://github.com/h4ckf0r0day/obscura/releases into $STATE_DIR/bin/ and run '$BIN sync'."
