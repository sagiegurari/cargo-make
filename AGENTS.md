# AGENTS.md

## Project
cargo-make — Rust task runner and build tool. Language: Rust, version: 0.38.2.

## Commands
- Prerequisite: if `cargo make` is missing, install it first: `cargo install cargo-make`
- Build, test and lint: `cargo make ci-flow` (full flow: build, tests, clippy, format check; zero warnings)
- Quick test only: `cargo make test-flow`

## Rules
- No workarounds, fix root cause. Add regression tests.
- All CI green before merge; skipped job = not green. CI cancels only PR runs, ignores tags; publish never cancels.
- Changelog entry for every change; thanks only PR contributors, never issue authors.
- Badges: dynamic only, single line. No static badges.
- Generated files: edit template/source, not generated output.
- Dependencies: latest compatible; audit runtime and dev separately.
- Verify issue is real before fixing; comment fixed-in version and close fixed issues. Report before closing any PR.

## Release
Branch named by target version. Changelog in CHANGELOG.md dated, no version bump in PR. Version bump and publishing are manual maintainer steps, not done in PRs or automation: after merge, the maintainer bumps the version in Cargo.toml, then runs `COMMIT_MSG=release GITHUB_REPO_NAME=<owner>/<repo> GITHUB_API_TOKEN=$GITHUB_TOKEN cargo run --bin cargo-make -- make build-publish-flow` (requires crates.io token in CARGO_REGISTRY_TOKEN), which commits, tags, creates the GitHub release and publishes to crates.io. GitHub release notes = changelog bullets.

## Repo specifics
README generated via md-inc templates where present — edit template/source, not generated README. Internal dependency order: update lower crates first.
