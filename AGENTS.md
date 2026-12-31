# AGENTS.md

## Project
cargo-make — Rust task runner and build tool. Language: Rust, version: 0.38.2.

## Commands
- Build: `cargo build`
- Test: `cargo test`
- Lint/format: `cargo clippy --all-targets -- -D warnings && cargo fmt --check` (zero warnings)

## Rules
- No workarounds, fix root cause. Add regression tests.
- All CI green before merge; skipped job = not green. CI cancels only PR runs, ignores tags; publish never cancels.
- Changelog entry for every change; thanks only PR contributors, never issue authors.
- Badges: dynamic only, single line. No static badges.
- Generated files: edit template/source, not generated output.
- Dependencies: latest compatible; audit runtime and dev separately.
- Verify issue is real before fixing; comment fixed-in version and close fixed issues. Report before closing any PR.

## Release
Branch named by target version. Changelog in CHANGELOG.md dated, no version bump in PR; Sagie bumps Cargo.toml and publishes to crates.io himself (build-publish-flow). GitHub release notes = changelog bullets.

## Repo specifics
README generated via md-inc templates where present — edit template/source, not generated README. Internal dependency order: update lower crates first.
