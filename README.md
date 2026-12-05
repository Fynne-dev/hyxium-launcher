# Hyxium Launcher

> **An unofficial instance and modpack manager for Hytale.**

Hyxium Launcher is a 100% Rust desktop companion for Hytale that provides isolated instances, per-instance mods and worlds, and shareable modpacks.

## Important Notice

- **Unofficial project:** Hyxium Launcher is an independent open-source project and is **not** affiliated with or endorsed by Hypixel Studios.
- **Official launcher required:** Signing in, game updates, and playing always happen in the official **Hytale Launcher**. Hyxium Launcher never downloads, patches, or distributes game files, and never reads, copies, or touches Hytale login or token files.
- **Building from source:** Builds from source contain **no built-in CurseForge API key**. You can enter your own key in **Settings** (stored only in your OS credential store).
- **Forks:** If you fork or redistribute this project, please use your own application name and your own CurseForge API key.

## Workspace Layout

- `crates/hyxium-core` — Core instance, mod, modpack, and platform logic (no UI code).
- `crates/hyxium-app` — Native `egui`/`eframe` desktop interface (`HyxiumLauncher.exe`).
- `crates/hyxium-server` — Modpack share server (`axum` + SQLite).

## Building & Testing

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

To try the app safely against a temporary fake Hytale folder without touching your real `%APPDATA%\Hytale` installation:

```powershell
cargo run -p hyxium-app -- --data-dir C:\Temp\hyxium-test-data --hytale-dir C:\Temp\fake-hytale\UserData
```

## License

MIT — see [LICENSE](LICENSE).
