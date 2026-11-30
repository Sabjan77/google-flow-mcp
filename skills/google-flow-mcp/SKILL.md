---
name: google-flow-mcp
description: Operate Google Flow (flow.google.com) natively via the 27-tool Rust Google Flow Obscura MCP server. Use whenever generating AI videos or images, extending/editing clips, inspecting video contact sheets or audio spectrograms, assembling multi-scene reels, switching Google accounts, or browsing/crawling Flow projects safely with strict credit guardrails.
---

# Google Flow MCP: Agent Operating Skill

You have native access to the **Google Flow MCP** (`google-flow-obscura-mcp`), a pure-Rust, 100% headless, Obscura-first MCP server exposing **27 tools across 7 domains** over `stdio` or remote Streamable HTTP (`/mcp`).

## Golden Rules (Always Enforce)

1. **Pre-Flight Quote Before Spending Credits**:
   - Always call `quote_generation(model, duration_secs, resolution)` before calling `generate_video`, `extend_clip`, or `edit_clip_v2v`.
   - Always pass an explicit `max_credits` ceiling and a unique `idempotency_key` (e.g. `proj-scene1-v1`) on every billed call.
2. **Zero Auto-Retry on Billed Calls**:
   - Never blindly retry a failed `generate_video` if `charged` is `"maybe"` or `"yes"`. Inspect the project first with `flow_snapshot` or `list_projects` to verify whether Flow already created the clip.
3. **Async `generate_video` -> `get_job` Polling Loop (Never Timeout)**:
   - `generate_video` defaults to async (`wait: false`) and returns `{ job: { job_id, status: "running" }, poll_tool: "get_job" }` in `<10ms` so remote Cloudflare/HTTP clients never hit 60s timeouts.
   - Poll `get_job(job_id)` every 15-30 seconds until `status` is `"completed"` or `"failed"`.
   - On completion, read `local_clip_path`: all generated videos download natively into `<state_dir>/downloads/` (default `~/.google-flow-obscura-mcp/downloads/`).
4. **Always Run Visual & Audio QC Before Declaring Success**:
   - After every generation or assembly, call `analyze_video_telemetry(video_path)` + `inspect_video_grid(video_path, cols=3, rows=3)` (and `inspect_audio(video_path)` when voiceover/BGM matters).
   - If a defect appears late in a clip, call `command_correction` -> `trim_and_reextend` instead of wasting credits regenerating from scratch.
5. **Multi-Account Isolation**:
   - Call `auth_status` to check the active account and synced pool.
   - Call `auth_switch_account(account="email@gmail.com")` to switch between accounts (`authuser=0, 1, ...` are automatically routed with isolated storage dirs).
   - If `flow_snapshot` reports `signed_in: false`, call `auth_sync_firefox` after refreshing `flow.google.com` in Firefox.

## Canonical Tool Workflow

### 1. Discovery & Auth (0 Credits)
- `auth_status`: Check active account, synced pool, and `--no-spend` lockout state.
- `auth_sync_firefox`: Windowless NotebookLM-style cookie sync across all local Firefox profiles.
- `auth_switch_account`: Switch active Google account by email or alias.
- `list_models` / `list_projects` / `create_project` / `list_assets`: Inspect active models (`omni-1.2-flash` 3 cr/s, `veo-3.1-lite` 2 cr/s, `nano-banana-2.1` 0 cr, `nano-banana-pro` 0 cr), list/create Flow projects, and list project assets.
- `upload_media(project_id, file_paths, attach_to_prompt=false)`: Upload local background images, character sheets, or reference videos into a Flow project's Media Library (or attach to the prompt box) via headless Chrome CDP (0 credits).
- `flow_snapshot` / `flow_crawl` / `flow_act`: Fast headless Obscura page markdown, `@eN` interactive element map, screenshots, and DOM actions.

### 2. Generation (Billed, Guarded)
- `quote_generation`: Calculate exact credit cost before running.
- `generate_video`: Required fields: `project_id`, `prompt`, `model`, `duration_secs`, `aspect_ratio` (`landscape16x9` | `portrait9x16` | `square1x1`), `ingredient_paths` (`[]` if none), plus recommended `max_credits` and `idempotency_key`.
- `get_job` / `cancel_job`: Poll async generation progress and retrieve `local_clip_path` from `downloads/`.
- `generate_image`, `extend_clip`, `edit_clip_v2v`, `upscale_clip`: Image gen (0 cr), clip extension, V2V edits, and upscaling.

### 3. Visual QC & Post-Production (0 Credits, Local FFmpeg)
- `analyze_video_telemetry`: Resolution, FPS, codec, duration, integrated LUFS, anomaly list, `pass_basic_qc`.
- `inspect_video_grid`: 3x3 (or custom) timestamped JPEG contact sheet returned as native MCP image content.
- `inspect_frame_range`: High-FPS loupe crop inspection of a specific time window.
- `inspect_audio`: Audio spectrogram + loudness inspection.
- `compare_takes`: Side-by-side A/B visual comparison of two takes.
- `command_correction` / `trim_and_reextend`: Diagnose defect timestamp and cut clean handoff frame.
- `assemble_scene`: Concatenate multiple clips into a single seamless MP4 inside `downloads/`.

## Example Multi-Scene Reel Loop
1. `auth_status` -> verify active account.
2. `quote_generation(model="omni-1.2-flash", duration_secs=4, resolution="720p")` -> confirms `12` credits.
3. `generate_video(project_id="promo-s1", model="omni-1.2-flash", duration_secs=4, aspect_ratio="portrait9x16", ingredient_paths=[], max_credits=15, idempotency_key="promo-s1-v1", prompt="...")` -> returns `job_id`.
4. Poll `get_job(job_id)` until `status == "completed"` -> grab `local_clip_path` from `downloads/`.
5. Repeat for Scene 2..N, then call `assemble_scene(clip_paths=[...], output_path="final_reel.mp4")`.
6. Run `analyze_video_telemetry` + `inspect_video_grid` on `final_reel.mp4` and report verified specs.
