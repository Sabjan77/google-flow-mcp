# Google Flow MCP (`google-flow-obscura-mcp`)

A pure-Rust, 100% headless **Model Context Protocol (MCP)** server for [Google Flow](https://flow.google.com) powered by [Obscura](https://github.com/h4ckf0r0day/obscura) + invisible `--headless=new` fallback, exposing **27 tools across 7 domains** over `stdio` and Streamable HTTP (`/mcp`) with multi-account Firefox cookie sync, native `downloads/` storage, FFmpeg visual/audio QC, hard credit guardrails, automatic Obscura self-updating, and an auto-installing agent `SKILL.md`.

---

## Why This Exists (What / Why / When / Which / How)

| Question | Answer |
| --- | --- |
| **What is it?** | A production Rust MCP workspace (`flow-core`, `flow-auth`, `flow-engine`, `flow-vision`, `flow-web`, `flow-mcp`) that lets AI agents (Claude Code, Cursor, Gemini CLI, Codex, Antigravity) browse, generate, inspect, trim, and assemble Google Flow videos and images end-to-end. |
| **Why build it?** | Google Flow has no public video-generation API, enforces Google reCAPTCHA Enterprise on generation, rotates session cookies, and bills per-second credits. Standard browser MCPs (Playwright/Chrome) open visible windows, bloat context with raw DOM trees, and risk accidental double-billing on retries. |
| **When to use it?** | Whenever an agent needs to generate AI videos/images in Google Flow, switch across multiple Google AI Pro/Free accounts, inspect generated frames/audio with FFmpeg contact sheets before delivery, or run remotely behind a Cloudflare Tunnel without 60s HTTP timeouts. |
| **Which engine mode to pick?** | **`hybrid` (Default — 100% Headless)**: Uses [Obscura](https://github.com/h4ckf0r0day/obscura) for all fast reads/snapshots/crawls and first-try generation, automatically falling back to invisible `--headless=new` Chrome **only** if Obscura fails pre-charge (`charged=No`) on reCAPTCHA Enterprise. **`obscura_only`**: Strict zero-Chrome mode. **`chrome`**: Headless Chrome CDP only. |
| **How does it stay safe?** | Synchronous pre-flight credit quoting (`quote_generation`), hard `max_credits` caps, `--no-spend` read-only lockout, `idempotency_key` deduplication, zero automatic retries on billed calls (`charged=Maybe|Yes`), and single-process session locking. |

---

## Key Capabilities

- **27 MCP Tools across 7 Domains**: Auth & multi-account switching, project discovery, credit-guarded async generation, FFmpeg visual/audio inspection (3×3 contact sheets, loupe frame ranges, LUFS telemetry, audio spectrograms, A/B take comparison), surgical trim/re-extend, multi-clip scene assembly, and Obscura agent-browser primitives (`flow_snapshot`, `flow_crawl`, `flow_act`).
- **100% Headless & Zero-Timeout Async Pipeline**: `generate_video` runs all spend guardrails synchronously (`<5ms`), then spawns generation asynchronously and returns `job_id` immediately so remote Cloudflare / Streamable HTTP clients never hit 60s request timeouts. Poll progress via `get_job(job_id)`.
- **Native `downloads/` Folder**: Every generated or assembled `.mp4` saves directly into `<state_dir>/downloads/` (default `~/.google-flow-obscura-mcp/downloads/`, overridable via `FLOW_DOWNLOADS_DIR`), keeping `cache/` strictly for temporary contact sheets, spectrograms, and screenshots.
- **NotebookLM-Style Multi-Account Firefox Sync**: Windowlessly harvests Google auth cookies across all local Firefox profiles, extracts exact `authuser` indices (`0, 1, ...`), isolates per-account storage directories, and routes `authuser > 0` via `AccountChooser` so switching accounts takes one tool call.
- **Auto-Installing Agent `SKILL.md`**: Embedded directly into the Rust binary (`skills/google-flow-mcp/SKILL.md`). Running `install.ps1`, `install.sh`, `google-flow-obscura-mcp install-skill`, or starting `stdio`/`serve` automatically installs `SKILL.md` into `~/.claude/skills/`, `~/.cursor/skills/`, `~/.gemini/skills/`, and `~/.codex/skills/` so every agent knows how to operate all 27 tools natively.
- **Automatic Obscura Self-Updater**: Checks [Obscura GitHub Releases](https://github.com/h4ckf0r0day/obscura/releases) at most once every 24h in the background (on startup and on MCP calls, `0ms` latency impact) and atomically upgrades `obscura.exe` / `obscura-worker.exe` when idle.

---

## Repository Structure

```text
google-flow-mcp/
├── Cargo.toml                         # Rust workspace manifest
├── crates/
│   ├── flow-core/                     # Model catalog, credit quotes, SpendPolicy, error taxonomy
│   ├── flow-auth/                     # Multi-account Firefox SQLite cookie harvester, AccountRegistry, SessionLock
│   ├── flow-engine/                   # ObscuraFlowBridge, CdpFlowBridge (--headless=new), ResilientObscuraMutator, async JobManager
│   ├── flow-vision/                   # FFmpeg/FFprobe telemetry, 3x3 contact sheets, loupe crop, audio spectrograms, concat
│   ├── flow-web/                      # Axum Control Plane UI + /health + /api/accounts
│   └── flow-mcp/                      # CLI + stdio JSON-RPC + Streamable HTTP /mcp + embedded SKILL.md installer
├── skills/
│   └── google-flow-mcp/SKILL.md       # Agent operating manual (auto-installed into ~/.claude, ~/.cursor, ~/.gemini, ~/.codex)
├── scripts/
│   ├── install.ps1                    # Windows one-command build + Obscura + SKILL.md installer
│   ├── install.sh                     # Linux/macOS one-command build + Obscura + SKILL.md installer
│   ├── start-remote-mcp.template.ps1  # Idempotent background server + Cloudflare Tunnel launcher template
│   └── update-obscura.ps1             # 24h-throttled Obscura release auto-updater
├── docs/
│   ├── ARCHITECTURE.md                # Crate boundaries, Obscura vs Chrome hybrid flow, reCAPTCHA Worker analysis
│   ├── SETUP_AND_DEPLOYMENT.md        # Local stdio, remote /mcp, Cloudflare Tunnel, Windows auto-start, Firefox persistence
│   ├── TOOLS_REFERENCE.md             # Complete A-Z reference for all 27 MCP tools
│   └── TROUBLESHOOTING.md             # Cookie rotation, credit caps, ports, session locks, FFmpeg checks
├── .github/workflows/ci.yml           # GitHub Actions CI (cargo check + cargo test --workspace)
├── CONTRIBUTING.md
├── CHANGELOG.md
└── LICENSE
```

---

## Quick Start

### Prerequisites
- **Rust** (`1.80+`, `cargo`)
- **FFmpeg & FFprobe** on `PATH` (required for `flow-vision` telemetry, contact sheets, and `assemble_scene`)
- **Firefox** signed into one or more Google accounts with access to [flow.google.com](https://flow.google.com)
- **Google Chrome** (optional, used invisibly via `--headless=new` in `hybrid` mode if Obscura hits reCAPTCHA Enterprise)

### 1. One-Command Install (Builds Binary, Downloads Obscura, Installs `SKILL.md`)

**Windows (PowerShell):**
```powershell
git clone https://github.com/Sabjan77/google-flow-mcp.git
cd google-flow-mcp
.\scripts\install.ps1
```

**Linux / macOS:**
```bash
git clone https://github.com/Sabjan77/google-flow-mcp.git
cd google-flow-mcp
chmod +x scripts/install.sh && ./scripts/install.sh
```

### 2. Sync Google Accounts & Verify Health
```bash
google-flow-obscura-mcp sync
google-flow-obscura-mcp accounts
google-flow-obscura-mcp doctor
```

### 3. Connect Your AI Agent

**Local `stdio` (Claude Code, Cursor, Gemini CLI, Codex):**
```json
{
  "mcpServers": {
    "google-flow-mcp": {
      "command": "google-flow-obscura-mcp",
      "args": ["stdio"],
      "env": {
        "FLOW_ENGINE": "hybrid",
        "FLOW_MAX_CREDITS_DEFAULT": "30"
      }
    }
  }
}
```

**Remote Streamable HTTP (`/mcp` behind Cloudflare Tunnel):**
```bash
google-flow-obscura-mcp serve --bind 127.0.0.1:8771
```
Then point any remote MCP client to `https://<your-subdomain>/mcp`. See [`docs/SETUP_AND_DEPLOYMENT.md`](docs/SETUP_AND_DEPLOYMENT.md) for the complete Cloudflare Tunnel and Windows boot auto-start guide.

---

## Credit Safety & Reliability Guarantees

1. **`--no-spend` Lockout**: Blocks all billed mutations (`SPEND_LOCKOUT`, `charged: "no"`) while keeping 0-credit read/QC tools active.
2. **Pre-Flight + Live Modal Credit Cap**: Checks `quote <= max_credits` before launching any browser AND re-verifies Flow's live `"costing N credits"` approval modal before clicking `Approve`.
3. **Idempotency Keys**: Duplicate `generate_video` calls with the same `idempotency_key` return the existing `JobRecord` without spawning a second generation.
4. **Zero Auto-Retry on Billed Calls**: Pre-charge fallback (`Obscura -> headless Chrome`) triggers **strictly** when `charged == ChargeState::No`. Once a request reaches `Maybe` or `Yes`, the server never auto-retries.

---

## Documentation Index

- [Architecture & Engine Deep Dive](docs/ARCHITECTURE.md)
- [Setup, Cloudflare Tunnel & Auto-Start Guide](docs/SETUP_AND_DEPLOYMENT.md)
- [Complete 27-Tool Reference](docs/TOOLS_REFERENCE.md)
- [Troubleshooting & Cookie Persistence](docs/TROUBLESHOOTING.md)
- [Agent Skill Specification (`SKILL.md`)](skills/google-flow-mcp/SKILL.md)

## License

[MIT](LICENSE)
