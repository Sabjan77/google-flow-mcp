# Troubleshooting Guide

## 1. `signed_in: false` or Redirect to `flow.google.com/about`
- **Cause**: Google rotates `__Secure-1PSIDTS` / `__Secure-3PSIDTS` cookies every ~12–24 hours.
- **Fix**: Open [flow.google.com](https://flow.google.com) once in Firefox, then call `auth_sync_firefox` (or run `google-flow-obscura-mcp sync`). Add the persistent `user.js` from [`docs/SETUP_AND_DEPLOYMENT.md`](SETUP_AND_DEPLOYMENT.md) to stop Firefox from clearing cookies on shutdown.

## 2. `CREDIT_CAP_EXCEEDED` (`charged: "no"`)
- **Cause**: Either the pre-flight model quote or Flow's live `"costing N credits"` approval modal exceeded `max_credits`.
- **Fix**: Zero credits were spent. Either shorten `duration_secs`, switch to `veo-3.1-lite` (2 credits/sec), or raise `max_credits` explicitly.

## 3. `reCAPTCHA Timeout (C)` in `FLOW_ENGINE=obscura_only`
- **Cause**: Google's cross-origin reCAPTCHA Enterprise iframe worker times out inside Obscura `v0.2.7`.
- **Fix**: Use the default `FLOW_ENGINE=hybrid` (100% headless Obscura primary + invisible `--headless=new` Chrome fallback for generation only). `update-obscura.ps1` will automatically upgrade Obscura as new releases land.

## 4. `SESSION_LOCKED`
- **Cause**: Another `google-flow-obscura-mcp` instance (`stdio` or `serve`) holds `<state_dir>/session.lock`.
- **Fix**: Only run one instance per `FLOW_STATE_DIR` (or point a second instance at a different `FLOW_STATE_DIR`).

## 5. Where Are My Downloaded Videos?
- Every generated and assembled `.mp4` lands in `<state_dir>/downloads/` (default `~/.google-flow-obscura-mcp/downloads/`). Override with `FLOW_DOWNLOADS_DIR`. Run `google-flow-obscura-mcp doctor` to print the active path.
