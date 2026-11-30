# Complete 27-Tool Reference

All 27 tools are exposed identically over `stdio` JSON-RPC 2.0 and Streamable HTTP (`POST /mcp`).

## 1. Auth & Accounts (4 Tools — 0 Credits)

| Tool | Arguments | Description |
| --- | --- | --- |
| `auth_status` | `{}` | Returns `active_account`, full synced `accounts` registry, and `no_spend` status. |
| `auth_sync_firefox` | `{}` | Scans all local Firefox profiles, extracts Google cookies + `authuser` indices, and updates `profiles/<email>/cookies.json`. |
| `auth_switch_account` | `{ "account": "email-or-alias" }` | Switches the active Google account immediately for subsequent calls. |
| `get_credits` | `{ "account": "default" }` | Returns account tier and credit balance metadata. |

## 2. Discovery & Projects (4 Tools — 0 Credits)

| Tool | Arguments | Description |
| --- | --- | --- |
| `list_models` | `{}` | Lists active Flow models (`omni-1.2-flash`, `veo-3.1-lite`, `nano-banana-2.1`, `nano-banana-pro`) with per-second credit rates and limits. |
| `list_projects` | `{}` | Crawls `flow.google.com` via Obscura and returns project IDs/links. |
| `create_project` | `{ "title": "..." }` | Clicks `New project` in Flow via Obscura and returns the new project ID. |
| `list_assets` | `{ "project_id": "..." }` | Lists video/image asset URLs inside a Flow project. |

## 3. Generation & Quote (5 Tools — Billed Mutations Guarded)

| Tool | Arguments | Description |
| --- | --- | --- |
| `quote_generation` | `{ "model": "omni-1.2-flash", "duration_secs": 4, "resolution": "720p" }` | Calculates exact credit quote (0 credits spent). |
| `generate_video` | `{ "project_id": "...", "prompt": "...", "model": "omni-1.2-flash", "duration_secs": 4, "aspect_ratio": "portrait9x16", "ingredient_paths": [], "max_credits": 15, "idempotency_key": "...", "wait": false }` | Runs sync spend/idempotency checks, launches async generation, returns `job_id` immediately (`wait: true` blocks). Downloads MP4 natively into `downloads/`. |
| `generate_image` | `{ "project_id": "...", "prompt": "...", "model": "nano-banana-2.1" }` | Generates images (0 credits on Nano Banana models). |
| `extend_clip` | `{ "source_clip_id": "...", "prompt": "...", "max_credits": 20 }` | Extends an existing clip in Flow. |
| `edit_clip_v2v` | `{ "source_clip_id": "...", "edit_prompt": "...", "max_credits": 20 }` | Video-to-video edit on an existing clip. |

## 4. Visual & Audio Inspection (5 Tools — 0 Credits, Local FFmpeg)

| Tool | Arguments | Description |
| --- | --- | --- |
| `analyze_video_telemetry` | `{ "video_path": "..." }` | Returns `width`, `height`, `fps`, `duration_secs`, `video_codec`, `has_audio`, `integrated_lufs`, `anomalies`, and `pass_basic_qc`. |
| `inspect_video_grid` | `{ "video_path": "...", "cols": 3, "rows": 3, "scene_change": false }` | Renders a timestamped contact sheet JPEG (`cache/contact_sheet.jpg`) and returns it inline as MCP image content. |
| `inspect_frame_range` | `{ "video_path": "...", "start_sec": 1.0, "end_sec": 2.5, "fps": 4.0 }` | High-FPS loupe inspection over a specific time window. |
| `inspect_audio` | `{ "video_path": "..." }` | Generates an audio spectrogram (`cache/spectrogram.png`). |
| `compare_takes` | `{ "take_a_path": "...", "take_b_path": "..." }` | Side-by-side visual A/B comparison image. |

## 5. Correction & Scene Assembly (4 Tools)

| Tool | Arguments | Description |
| --- | --- | --- |
| `command_correction` | `{ "clip_id": "...", "total_duration_secs": 8.0, "defect": {...} }` | Recommends surgical trim-and-reextend vs full regeneration based on defect timing. |
| `trim_and_reextend` | `{ "video_path": "...", "cut_at_sec": 3.2 }` | Trims the clip cleanly at `cut_at_sec` and extracts the handoff frame. |
| `assemble_scene` | `{ "clip_paths": ["a.mp4", "b.mp4"], "output_path": "final.mp4" }` | Concatenates clips seamlessly via FFmpeg (relative `output_path` saves inside `downloads/`). |
| `upscale_clip` | `{ "clip_id": "...", "target": "1080p" }` | Queues clip upscaling. |

## 6. Async Jobs (2 Tools — 0 Credits)

| Tool | Arguments | Description |
| --- | --- | --- |
| `get_job` | `{ "job_id": "job_..." }` | Polls async job state (`running` -> `completed` with `local_clip_path` in `downloads/`, or `failed` with `error` + `charged`). |
| `cancel_job` | `{ "job_id": "job_..." }` | Marks a job `cancelled` so late updates are ignored. |

## 7. Obscura Agent-Browser Primitives (3 Tools — 0 Credits)

| Tool | Arguments | Description |
| --- | --- | --- |
| `flow_snapshot` | `{ "url": "https://flow.google.com/", "screenshot": false }` | Returns clean Markdown, `@eN` interactive element coordinates/labels, `signed_in` status, and optional PNG screenshot. |
| `flow_crawl` | `{ "url": "https://flow.google.com/" }` | Extracts page Markdown, project links, media cards, videos, and images. |
| `flow_act` | `{ "url": "...", "action": "click|fill|press|snapshot", "target": "@e12", "value": "..." }` | Executes targeted DOM actions inside headless Obscura. |
