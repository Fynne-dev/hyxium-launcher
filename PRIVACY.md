# Privacy Policy

Hyxium Launcher is designed to be local-first and privacy-respecting.

## No Telemetry or Tracking

- **No telemetry, analytics, or usage tracking** of any kind.
- **No automatic crash uploads.**
- **No user accounts or emails** are collected by the desktop app or `hyxium-server`.

## What Stays Strictly on Your Computer

- **Hytale login and auth files:** Hyxium Launcher **never** reads, copies, modifies, or shares Hytale authentication or account files (such as `.keys/`, `account.dat`, or `auth.enc`). Signing in always happens exclusively inside the official Hytale Launcher.
- **Secrets and credentials:**
  - Your optional CurseForge API key and any modpack owner keys are stored **only** in your operating system's native credential store (Windows Credential Manager via `keyring`, under service name `HyxiumLauncher`).
  - Secrets are wrapped with `secrecy` in memory and are never written to `settings.json`, logs, diagnostics, error messages, or exported modpacks.
- **Logs and diagnostics:**
  - Home directory paths are redacted to `~` in logs and diagnostics.
  - Diagnostics are never sent automatically; you can inspect the exact redacted text in **Settings → Diagnostics Preview** before choosing to copy it.
- **Manual Download Window:**
  - Only watches your Downloads folder when you explicitly enable it and **only** while the Manual Download window is open.
  - Matches expected mod files strictly by cryptographic hash and ignores all other files in your Downloads folder.

## Network Requests (User-Initiated Only)

Hyxium Launcher only makes network requests when you use an online feature:

### 1. Official CurseForge API
- Contacted directly over HTTPS when browsing, installing, or checking updates for CurseForge mods.
- Your API key is sent only via the `x-api-key` header to official CurseForge hosts; cross-host redirects drop the header.
- CurseForge API metadata, descriptions, and mod icons are held only in memory for the current session and are not cached to disk.
- CurseForge requests and API keys are **never** routed through `hyxium-server`.

### 2. Share Server (`hyxium-server`, Optional)
- Contacted only if you configure a Share Server URL and choose to upload a share code, publish a public modpack, browse Public Modpacks, check shared-pack updates, or submit a pack report.
- **What is uploaded when you share:** Only `modpack.json`, an optional pack icon, and allowlisted UTF-8 text config files that you explicitly review. Before uploading or exporting, Hyxium Launcher scans text configs for tokens, passwords, webhooks, emails, IP addresses, and personal file paths and blocks sharing until each finding is redacted (on the exported copy only) or explicitly confirmed.
- **Author name:** Hyxium Launcher never auto-fills your OS computer username as the pack author name.
- **What the share server stores:**
  - Pack metadata, manifest, optional icon, allowlisted text configs, and a peppered SHA-256 hash of the owner key (never the raw owner key).
  - Unlisted share codes expire automatically after 7 days unless you choose **Keep**.
  - Owners can delete their shared or published packs at any time using their locally stored owner key.
- **IP addresses:** `hyxium-server` does **not** log IP addresses and does **not** store IP addresses in SQLite. Client IP addresses are used solely in volatile memory for temporary rate-limiting windows and are discarded automatically. Recommended reverse-proxy configs in [crates/hyxium-server/README.md](crates/hyxium-server/README.md) also disable IP logging.
- If the share server is offline or unconfigured, all local features (instances, local mods, CurseForge, and `.zip` export/import) continue to work normally.
