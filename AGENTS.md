# Cremlyn — Project Rules

Cremlyn is a CLI-first Linux System Observatory and Personal Development Environment Manager targeting Fedora Workstation.

## Architecture
- `crates/cremlyn-core`: All system collection, local storage, dev-environment orchestration, and AI gateway logic. Must not depend on `clap` or write directly to `stdout`/`stderr`.
- `crates/cremlyn-cli`: Thin `clap` CLI binary (`cremlyn`). Parses arguments, calls `cremlyn-core`, maps errors to exit codes, and renders human-readable or `--json` output.

## CLI Contract
- Write primary command output (human summaries and `--json`) to `stdout`; write diagnostics, warnings, and progress to `stderr`.
- Every read-only command must support `--json` with stable, `serde`-derived structs.
- Follow XDG directories: config in `~/.config/cremlyn/`, persistent data (SQLite) in `~/.local/share/cremlyn/`.

## Security & Trust Boundaries
- Read-only commands must never require `root`.
- Any mutating maintenance or cleanup action must preview its impact and require explicit confirmation (or `--yes`).
- Every diagnostic payload sent to the Gemini API must pass through secret/env-var redaction before leaving the machine.
- Never auto-execute shell commands returned by an LLM.

## Rust Standards
- Follow `.agents/skills/rust-skills/SKILL.md` and `.agents/rules/ponytail.md`.
- Use `thiserror` in `cremlyn-core` and `anyhow` in `cremlyn-cli`.
- Never use `.unwrap()` in production paths (`clippy::unwrap_used` is denied workspace-wide).
- Keep implementations concrete; do not introduce traits, async runtimes, or dependencies until a real feature needs them.
