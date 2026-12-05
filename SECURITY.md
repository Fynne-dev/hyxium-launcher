# Security Policy

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities, credential leaks, or exploitable bugs.

Instead, report vulnerabilities privately through GitHub's **Security → Advisories → Report a vulnerability** page on this repository, including:
- A clear description of the issue and potential impact.
- Steps to reproduce or a minimal proof of concept.
- Affected crate(s) (`hyxium-core`, `hyxium-app`, or `hyxium-server`) and version.

We will acknowledge reports promptly and coordinate a fix before public disclosure.

---

## Security Architecture

### Desktop Application (`hyxium-core` & `hyxium-app`)
- **100% Rust, memory-safe core:** Workspace Clippy lints deny `unwrap_used` and `expect_used` so untrusted files, archives, and network responses are handled explicitly rather than panicking.
- **Secret hygiene:** API keys and pack owner keys use `secrecy::SecretString` and are persisted solely in the OS credential store (`keyring`). Source code, test fixtures, config files, logs, and modpacks never store real keys.
- **Safe instance switching:**
  - Only directory junctions/symlinks are unlinked—never real directories or junction targets.
  - Real `Mods` and `Saves` folders are backed up before first import, and switches are journaled so an interrupted switch can be recovered safely.
  - Switching, updating, deleting, and restoring are blocked while Hytale processes are running.
- **Untrusted modpack imports:**
  - All `.zip` archives and share-server responses are treated as untrusted input.
  - Archive extraction enforces strict path canonicalization (blocking zip-slip / path traversal), file-count limits, and decompressed-size limits, writing strictly inside the newly created instance directory.
  - Downloaded mod files are verified against expected hashes.
  - Import previews warn users that `.jar` mods contain executable code; Hyxium Launcher itself never executes mod code.
- **Export secret/PII scanner:**
  - Only allowlisted file types can be packaged; login files, logs, backups, API keys, and `published_pack.json` are explicitly denied.
  - Text files are scanned for API keys, tokens, passwords, Discord/Slack webhooks, emails, IP addresses, and local user paths before export or upload. Redaction modifies only the exported copy, never the original instance files.

### Share Server (`hyxium-server`)
- **Strict content policy:** Accepts only `modpack.json` (with no bundled local mods), an optional magic-byte-validated image icon, and allowlisted UTF-8 text config files outside `Mods/` and `Saves/`. Rejects `.jar` files, executables, nested archives, and worlds.
- **Secret configuration:** Reads `HYXIUM_ADMIN_TOKEN` and `HYXIUM_OWNER_KEY_PEPPER` from environment variables and refuses to start if either is missing, too short, or still uses an example placeholder.
- **Owner authentication:** Owner keys are stored only as peppered SHA-256 hashes and verified in constant time (`subtle::ConstantTimeEq`).
- **Abuse controls:** Enforces request/archive size limits, in-memory rate limits, user reporting, and local/admin moderation commands (`admin list-reports`, `admin dismiss-report`, `admin remove`).

### CI & Release Supply Chain
- **CI checks (`.github/workflows/ci.yml`):** Runs `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `gitleaks`, `cargo audit`, and `cargo deny`. Pull requests (including from forks) never receive repository secrets.
- **Tag-only releases (`.github/workflows/release.yml`):**
  - Runs strictly on `v*` tags—never on PRs or branch pushes.
  - Builds with `--remap-path-prefix` and verifies that no build-machine username or local workspace paths appear in `HyxiumLauncher.exe`.
  - Injects `CURSEFORGE_API_KEY` only from a protected repository secret during the tag release build step, never printing it to logs.
  - Publishes SHA-256 checksums (`SHA256SUMS.txt`) alongside all release artifacts.
