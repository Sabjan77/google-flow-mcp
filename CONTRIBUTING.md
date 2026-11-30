# Contributing

1. Fork the repository and create a feature branch (`git checkout -b feat/my-improvement`).
2. Keep credit-safety invariants intact:
   - Never add automatic retries on billed calls (`ChargeState::Maybe` or `ChargeState::Yes`).
   - Always validate `SpendPolicy` before touching browser transports.
3. Run the full test suite before opening a PR:
   ```bash
   cargo check --workspace --all-targets
   cargo test --workspace
   ```
4. Never commit cookies, tunnel tokens, personal accounts, or `.mp4` test captures.
