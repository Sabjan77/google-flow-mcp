# Architecture Deep Dive

`google-flow-obscura-mcp` is organized as a 6-crate Rust workspace so business logic, auth, browser transport, FFmpeg media inspection, HTTP control plane, and MCP protocol framing remain cleanly decoupled.

## 1. Crate Breakdown

| Crate | Responsibility |
| --- | --- |
| `flow-core` | Canonical `ModelCatalog` (`omni-1.2-flash`, `veo-3.1-lite`, `nano-banana-2.1`, `nano-banana-pro`), `CreditQuote`, `SpendPolicy` (`--no-spend`, `max_credits`), `CorrectionPlan`, and structured `FlowError` (`code`, `charged`, `next_action`). |
| `flow-auth` | Read-only SQLite copier/harvester for local Firefox `cookies.sqlite` profiles, `ListAccounts` email + `authuser` index mapper, `AccountRegistry` (`accounts.json` + per-account `profiles/<email>/cookies.json`), and `SessionLock` (`session.lock`). |
| `flow-engine` | `FlowTransport` trait, `ObscuraFlowBridge` (raw CDP WebSocket + `LP.getMarkdown` + `@eN` interactive map + `Worker` `importScripts` shim), `CdpFlowBridge` (`--headless=new` clean Chrome CDP), `ResilientObscuraMutator`, `HybridFlowEngine`, and async `JobManager`. |
| `flow-vision` | Local FFmpeg/FFprobe pipeline: `analyze_video_telemetry`, `inspect_video_grid` (3x3 timestamped contact sheets), `inspect_frame_range` (high-FPS loupe crop), `inspect_audio` (spectrogram), `compare_takes`, `trim_and_extract_frame`, and `concat_clips`. |
| `flow-web` | Axum Control Plane (`/`, `/health`, `/api/accounts`, `/api/accounts/sync`) with permissive CORS. |
| `flow-mcp` | Binary entrypoint (`google-flow-obscura-mcp`), CLI subcommands (`stdio`, `serve`, `sync`, `accounts`, `switch`, `login`, `doctor`, `install-skill`), Streamable HTTP `/mcp` router, embedded `SKILL.md` auto-installer, and 24h-throttled Obscura auto-updater trigger. |

## 2. Why Hybrid Headless (`Obscura` Primary + Invisible `--headless=new` Fallback)?

1. **Obscura (`v0.2.7`) Strengths**:
   - Fast cold startup, low memory footprint, native `LP.getMarkdown` extraction, `@eN` interactive element indexing, and stealth TLS without Chrome binary overhead.
   - Handles `flow_snapshot`, `flow_crawl`, `flow_act`, `list_projects`, and `list_assets` cleanly in ~8-10s with full multi-account isolation (`--storage-dir <state_dir>/obscura-storage/<email_slug>`).
2. **Google reCAPTCHA Enterprise Limitation in Obscura `v0.2.7`**:
   - When submitting a generation on `flow.google.com`, Flow invokes `grecaptcha.enterprise.execute()` inside a cross-origin `recaptcha/enterprise/anchor` iframe worker (`webworker.js`).
   - Obscura `v0.2.7`'s V8 worker sandbox lacks native `importScripts()` inside cross-origin iframe workers, causing `reCAPTCHA Timeout (C)/(z)`.
3. **How `ResilientObscuraMutator` Solves This Safely**:
   - `obscura_bridge.rs` sets `OBSCURA_BLOCK_TRACKERS=0`, injects a `window.Worker` `importScripts` polyfill, and monitors for `reCAPTCHA Timeout` or a 20s pre-modal timeout.
   - If Obscura fails **before** Flow's `Approve` modal (`ChargeState::No`), `ResilientObscuraMutator` hands off to `CdpFlowBridge` running invisible `--headless=new` Chrome on an isolated port (`9246`) and per-account profile (`cdp-profile/<email_slug>`).
   - Once a future Obscura release natively passes reCAPTCHA Enterprise (automatically installed by `update-obscura.ps1`), `ObscuraFlowBridge` succeeds on the first try and Chrome is never invoked.

## 3. Async Job Lifecycle (Zero Cloudflare / HTTP Timeouts)

```text
Remote MCP Client (e.g. Claude / Gemini over Cloudflare Tunnel)
   │
   ├── POST /mcp  tools/call generate_video (wait=false default)
   │     ├── 1. Sync Idempotency Check (returns existing job_id if duplicate)
   │     ├── 2. Sync SpendPolicy Check (--no-spend, model, quote <= max_credits)
   │     ├── 3. Spawns background Tokio task (single-shot, zero auto-retry)
   │     └── Returns { job: { job_id, status: "running" } } in < 10ms
   │
   └── POST /mcp  tools/call get_job(job_id)  [polled every 15-30s]
         ├── status: "running"  (while Flow renders & auto-downloads MP4)
         └── status: "completed", local_clip_path: "<state_dir>/downloads/<clip>.mp4"
```

## 4. Storage Layout (`<state_dir>`, default `~/.google-flow-obscura-mcp`)

- `bin/`: `obscura.exe`, `obscura-worker.exe`, runtime DLLs, `version.txt`.
- `downloads/`: **Native video output folder** for all generated and assembled `.mp4` files (override with `FLOW_DOWNLOADS_DIR`).
- `cache/`: Ephemeral inspection artifacts (`contact_sheet.jpg`, `spectrogram.png`, `snapshot_*.png`, `handoff/`).
- `profiles/<email>/cookies.json`: Per-account synced Firefox `CookieRecord` jars with `authuser` index.
- `obscura-storage/<email_slug>/` & `cdp-profile/<email_slug>/`: Isolated per-account browser state.
- `skills/google-flow-mcp/SKILL.md`: Local copy of the embedded agent skill.
