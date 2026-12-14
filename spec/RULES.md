# Rules

Behavior the app must keep, learned from corrections. Add one with `rust-anything rules --add`.

- Also use REA reverse-engineering alongside rust-anything: REA evidence from the shipped target shapes RustBrave behaviour; do not blindly translate a Chromium binary into Rust.
- Order of work: REA on the shipped Brave artifact first, then rust-anything (RA) spec and build for the next RustBrave iteration.
