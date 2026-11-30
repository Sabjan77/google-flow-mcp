# Setup, Deployment & Operations Guide

## 1. Automated Installation

### Windows (PowerShell)
```powershell
.\scripts\install.ps1
```
This script:
1. Checks `cargo` and `ffmpeg`.
2. Compiles the optimized release binary (`cargo build --release -p flow-mcp`).
3. Downloads the latest Windows stealth [Obscura](https://github.com/h4ckf0r0day/obscura/releases) build into `~/.google-flow-obscura-mcp/bin/`.
4. Runs `google-flow-obscura-mcp install-skill` to auto-install `SKILL.md` into `~/.claude/skills/`, `~/.cursor/skills/`, `~/.gemini/skills/`, and `~/.codex/skills/`.
5. Copies `scripts/update-obscura.ps1` into `~/.google-flow-obscura-mcp/`.

### Linux / macOS
```bash
chmod +x scripts/install.sh && ./scripts/install.sh
```

## 2. Multi-Account Firefox Sync & Preventing Auto-Signout

1. Sign into one or more Google accounts in **Firefox** and open [flow.google.com](https://flow.google.com) once.
2. Run:
   ```bash
   google-flow-obscura-mcp sync
   google-flow-obscura-mcp accounts
   google-flow-obscura-mcp switch your-account@gmail.com
   ```
3. **Prevent Firefox from wiping Google cookies on shutdown**: Add a `user.js` file inside your Firefox profile folder (`%APPDATA%\Mozilla\Firefox\Profiles\<profile>\user.js`):
   ```js
   user_pref("privacy.sanitize.sanitizeOnShutdown", false);
   user_pref("privacy.clearOnShutdown.cookies", false);
   user_pref("privacy.clearOnShutdown.sessions", false);
   user_pref("privacy.clearOnShutdown_v2.cookiesAndStorage", false);
   user_pref("network.cookie.lifetimePolicy", 0);
   user_pref("network.cookie.cookieBehavior", 4);
   user_pref("browser.startup.page", 3);
   user_pref("browser.privatebrowsing.autostart", false);
   ```

## 3. Exposing as a Remote MCP Endpoint via Cloudflare Tunnel

1. Start the local HTTP + Streamable HTTP `/mcp` server:
   ```bash
   FLOW_ENGINE=hybrid google-flow-obscura-mcp serve --bind 127.0.0.1:8771
   ```
2. Verify local health:
   ```bash
   curl http://127.0.0.1:8771/health
   curl http://127.0.0.1:8771/mcp
   ```
3. Create a dedicated remotely-managed Cloudflare Tunnel pointing `https://<your-subdomain>` -> `http://127.0.0.1:8771` and save the connector token to `~/.google-flow-obscura-mcp/tunnel.token` (never commit this file).
4. Copy `scripts/start-remote-mcp.template.ps1` to `~/.google-flow-obscura-mcp/start-remote-mcp.ps1` and run it.
5. **Windows Silent Boot Auto-Start**: Place a `.vbs` launcher in `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\google-flow-obscura-mcp-startup.vbs`:
   ```vbscript
   Dim shell
   Set shell = CreateObject("WScript.Shell")
   shell.Run "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""C:\Users\<YOU>\.google-flow-obscura-mcp\start-remote-mcp.ps1""", 0, False
   ```

## 4. Environment Variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `FLOW_STATE_DIR` | `~/.google-flow-obscura-mcp` | Root state directory (`bin/`, `downloads/`, `cache/`, `profiles/`). |
| `FLOW_DOWNLOADS_DIR` | `<state_dir>/downloads` | Custom directory where generated & assembled MP4s are saved. |
| `FLOW_ENGINE` | `hybrid` | `hybrid` (100% headless Obscura + invisible Chrome fallback), `obscura_only`, or `chrome`. |
| `FLOW_NO_SPEND` | `false` | Read-only lockout blocking all billed mutations. |
| `FLOW_MAX_CREDITS_DEFAULT` | `30` | Default credit cap per generation call. |
