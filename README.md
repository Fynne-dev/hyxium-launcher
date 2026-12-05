# Hyxium Launcher

> **An unofficial instance and modpack manager for Hytale.**

Hyxium Launcher is an open-source, 100% Rust desktop companion for Hytale. It provides isolated instances, per-instance and per-world mod management, official CurseForge mod browsing, and shareable modpacks via `.zip` files, 8-character share codes, or a Public Modpacks browser.

---

## Important Notice

- **Unofficial project:** Hyxium Launcher is an independent open-source project and is **not** affiliated with, endorsed by, or associated with Hypixel Studios.
- **Official Hytale Launcher required:** Signing in, downloading/updating the game, and launching Hytale **always** happen in the official **Hytale Launcher**. Hyxium Launcher never downloads, patches, cracks, or redistributes game files, and never reads, copies, or touches Hytale login or authentication files.
- **Building from source:** Source builds include **no built-in CurseForge API key**. You can add your own key in **Settings** (stored only in your OS credential store). Without a key, instances, local mods, `.zip` modpack export, and share codes still work.
- **Forks & redistributions:** If you fork or redistribute this project, please use your **own application name**, **own bundle identifier**, and your **own CurseForge API key**.

---

## Features

- **Isolated Instances & Safe Switching**
  - Create, rename, duplicate, customize (icon, notes, target Hytale game version), and safely delete instances (to the Recycle Bin).
  - First run backs up your existing `Mods` and `Saves` folders and imports them as a `Default` instance.
  - Activating an instance links Hytale's `UserData/Mods` and `UserData/Saves` via directory junctions on Windows (symlinks on macOS/Linux) using a crash-recoverable journal.
  - Blocks switching, updating, deleting, or restoring while Hytale (`HytaleClient.exe`, `NodeEditor.exe`, or `HytaleServer.jar`) is running.
  - Includes a one-click **Restore Original Folders** safety option in Settings.
- **Local & Per-World Mods**
  - Drag and drop `.jar` plugins or `.zip` packs; reads `manifest.json` (`Group:Name`).
  - Enable, disable, and remove mods per instance, with diagnostics for missing dependencies, duplicates, and version mismatches.
  - Per-world mod toggles that back up each world's `config.json` and preserve unknown fields.
- **CurseForge Integration**
  - Uses only the official CurseForge API (no scraping, no disk caching of CurseForge metadata or icons).
  - Search, auto-filter by instance game version, inspect plain-text descriptions, pick versions, one-click install with dependency resolution, hash verification, and **Update All**.
  - Respects authors who opt out of third-party downloads via a **Manual Download Window** that optionally watches your Downloads folder while open and matches expected files strictly by hash.
- **Modpacks & Sharing**
  - **Export `.zip`:** Works completely offline without any server. Includes an allowlist-only file picker, secret/PII scanner with copy-only redaction, and explicit permission checks before bundling local mods.
  - **8-Character Share Codes:** Upload modpack manifests and allowlisted text configs to a `hyxium-server` instance for an easy-to-share code (look-alike-safe alphabet, expires in 7 days unless **Keep** is chosen).
  - **Public Modpacks Browser:** Publish modpacks publicly, release owner-authenticated updates (owner key stored only in your OS credential store), report abusive packs, and check/apply safe updates with added/removed/updated mod diffs (never touching `Saves` or user-added mods, and backing up changed configs).

---

## Workspace Layout

| Crate | Purpose |
|---|---|
| `crates/hyxium-core` | Core instance, mod, world, CurseForge, modpack, share client, and platform abstraction (zero UI code). |
| `crates/hyxium-app` | Native `egui`/`eframe` desktop app (`HyxiumLauncher.exe`), 100% Rust. |
| `crates/hyxium-server` | Optional self-hostable modpack share server (`axum` + bundled SQLite). See [crates/hyxium-server/README.md](crates/hyxium-server/README.md). |

---

## Building & Running from Source

### Prerequisites
- Stable Rust toolchain (`rustup` / `cargo`, Rust 2024 edition)
- On Windows: MSVC build tools (Visual Studio Build Tools with C++ workload)

### Build & Test
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo build --release -p hyxium-app
```

### Safe Testing (Without Touching Your Real Hytale Folder)
Use `--data-dir` and `--hytale-dir` to run Hyxium Launcher against an isolated temporary folder:

```powershell
cargo run -p hyxium-app -- `
  --data-dir "$env:TEMP\hyxium-test-data" `
  --hytale-dir "$env:TEMP\fake-hytale\UserData"
```

### Packaging Windows Installers (Optional)
Official installers (NSIS `.exe` and WiX `.msi`) are built automatically in GitHub Actions on version tags (`v*`) using `cargo-packager` and [Packager.toml](Packager.toml). To build installers locally after installing `cargo-packager`:

```powershell
cargo build --release -p hyxium-app
cargo packager --release --formats nsis,wix
```

### CurseForge API Key Setup (Source Builds)
1. Request a personal API key at <https://console.curseforge.com>.
2. Open Hyxium Launcher → **Settings** → **CurseForge API Key** → **Add Key**.
3. Click **Test** and **Save**. The key is stored solely in your OS credential store (`HyxiumLauncher`) and is never written to config files, logs, or exported modpacks.

---

## Documentation

- [PRIVACY.md](PRIVACY.md) — Privacy guarantees, zero-telemetry policy, and network behavior.
- [SECURITY.md](SECURITY.md) — Security model, threat mitigations, and vulnerability reporting.
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development workflow, rules, and PR checklist.
- [crates/hyxium-server/README.md](crates/hyxium-server/README.md) — Hosting `hyxium-server` with HTTPS, daily backups, and moderation commands.

---

## License

MIT — see [LICENSE](LICENSE).
