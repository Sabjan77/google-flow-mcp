# Changelog

## v0.1.0 (2026-11-30)
- Initial pure-Rust 6-crate workspace exposing 27 Google Flow MCP tools over `stdio` and Streamable HTTP (`/mcp`).
- 100% headless hybrid engine (`Obscura` primary + invisible `--headless=new` Chrome fallback for Google reCAPTCHA Enterprise).
- Async `generate_video` -> `get_job` polling eliminating 60s Cloudflare/HTTP timeouts while keeping pre-flight `--no-spend`, `max_credits`, and `idempotency_key` checks synchronous.
- Native `<state_dir>/downloads/` folder for generated and assembled `.mp4` assets (`FLOW_DOWNLOADS_DIR` override).
- NotebookLM-style multi-account Firefox cookie sync with per-account storage isolation and `AccountChooser` routing (`authuser > 0`).
- FFmpeg visual/audio QC suite (`analyze_video_telemetry`, `inspect_video_grid`, `inspect_frame_range`, `inspect_audio`, `compare_takes`, `trim_and_reextend`, `assemble_scene`).
- Embedded auto-installing `skills/google-flow-mcp/SKILL.md` (`install-skill` CLI + `scripts/install.ps1` / `scripts/install.sh`).
- 24h-throttled Obscura release auto-updater (`scripts/update-obscura.ps1`).
