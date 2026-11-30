# Google Flow Rust MCP - Engineering Guidelines

## Agent skills

### Issue tracker

Local markdown issue tracker under `.scratch/<feature>/` (or GitHub Issues once remote is pushed). See `docs/agents/issue-tracker.md`.

### Triage labels

Canonical 5-role triage vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context workspace (`CONTEXT.md` + `docs/adr/` at repo root). See `docs/agents/domain.md`.

## Core Invariants (Never Violate)

1. **Zero silent credit burn**: Every billed video generation call MUST pass `SpendPolicy::check()` (dry-run quote + `max_credits` ceiling + `--no-spend` lockout).
2. **Never auto-retry billed mutations**: If `submit_generation` returns an ambiguous network or 5xx error, mark `charged: ChargeState::Maybe` and `next_action: NextAction::Reconcile`.
3. **Single session owner**: Only one process may hold `session.lock` and rotate Google cookies at a time.
4. **Progressive visual disclosure**: Return a stamped 3x3 JPEG contact sheet first (`inspect_video_grid`) before pulling high-res loupe crops (`inspect_frame_range`).
5. **Dynamic model discovery**: Never hardcode retiring model IDs (`Omni 1.1`, `Veo 3.1 Fast/Quality` retire 2026-12-05). Resolve aliases against live catalog.
