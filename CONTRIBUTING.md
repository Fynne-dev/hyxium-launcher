# Contributing to Hyxium Launcher

Thanks for your interest in contributing to Hyxium Launcher!

## Project Ground Rules

Please make sure every contribution respects these core rules:

1. **100% Rust:** Both the desktop app (`egui`/`eframe`) and share server (`axum` + SQLite) are pure Rust. Do not introduce JavaScript, TypeScript, HTML UI, webviews, Electron, or Tauri.
2. **Companion only:** Never add game downloading, cracking, patching, or Hytale login/token handling. Never read, copy, or transmit Hytale auth files.
3. **Never lose user data:** Back up before modifying user files, unlink only junctions/symlinks (never targets), and block destructive instance actions while Hytale is running.
4. **No `unwrap()` or `expect()`:** Workspace Clippy lints deny `unwrap_used` and `expect_used`. Handle errors cleanly with `Result` and clear user-facing messages.
5. **No secrets or personal data:** Never commit `.env` files, real API keys, tokens, databases, logs, backups, certificates, personal paths, or anything from a real Hytale folder. Tests must use made-up data, fake keys, and local mock servers.
6. **Original assets only:** Never commit Hytale game files, game art, or official logos, and never copy code or API keys from other launchers.

---

## Development Setup

### 1. Run the Test Suite
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

### 2. Test Safely with a Fake Hytale Folder
Always test against temporary folders during development rather than your real `%APPDATA%\Hytale` directory:

```powershell
cargo run -p hyxium-app -- `
  --data-dir "$env:TEMP\hyxium-dev-data" `
  --hytale-dir "$env:TEMP\hyxium-dev-hytale\UserData"
```

### 3. Run the Share Server Locally
See `.env.example` and [crates/hyxium-server/README.md](crates/hyxium-server/README.md) for local `hyxium-server` environment variables and commands. Never commit your local `.env` or `.db` files.

---

## Before Opening a Pull Request

Run all local quality and security checks (the same checks enforced in CI):

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo audit
cargo deny check
gitleaks dir --no-banner --config .gitleaks.toml .
```

- Keep PRs focused and include unit/integration tests for new logic in `hyxium-core` or `hyxium-server`.
- Pull requests (especially from forks) do not receive repository secrets; all tests must pass without `CURSEFORGE_API_KEY`.

---

## Forking Guidelines

Hyxium Launcher is MIT-licensed. If you maintain a public fork or distribute your own builds:
- Please use your **own application name** and **own bundle identifier** (`Packager.toml` and `crates/hyxium-app/build.rs`).
- Please obtain and use your **own CurseForge API key** in accordance with CurseForge's Third-Party API Terms.
