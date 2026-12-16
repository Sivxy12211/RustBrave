# Contributing to RustBrave

Thank you for your interest in contributing to RustBrave! We welcome bug reports, feature suggestions, documentation improvements, and code contributions.

## Core Design Principles

1. **Lightning Fast & Featherweight** — Native Rust binary over system WebView2. No bundled Chromium weight, no heavy frameworks.
2. **Private by Default** — Brave's adblock-rust engine, zero telemetry, local profiles only.
3. **Honest Limits** — We document what works and what doesn't (see `spec/SPEC.md` and `docs/`).

## Development Workflow

1. **Fork & Clone** the repository.
2. **Create a feature branch** (`git checkout -b feature/my-improvement`).
3. **Run local checks** before committing:
   ```powershell
   cargo fmt --all -- --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   node tools/check-ui.mjs
   ```
4. **Push and open a Pull Request** using our PR template.

## Code Standards
- **Safe Rust first** (`unsafe` requires rigorous safety comments and review).
- **Zero telemetry** — no tracking pixels, telemetry pings, or cloud analytics.
- **Cross-platform compliance** — Windows 11 target via WebView2 / wry / tao.
