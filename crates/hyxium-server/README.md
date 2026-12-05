# Hyxium Share Server (`hyxium-server`)

Self-hostable Rust (`axum` + SQLite) modpack share server for **Hyxium Launcher**.

## Security & Privacy Guarantees

- Accepts **only** `modpack.json`, an optional validated icon (`.png`/`.jpg`/`.webp`), and allowlisted UTF-8 text config files.
- Rejects `.jar` files, executables, nested archives (`.zip`), worlds (`Saves/`), and login/token/log/backup files.
- Stores **only** peppered SHA-256 hashes of owner keys (never raw owner keys).
- **No user accounts, no emails, and zero IP logging** — client IPs are used strictly in volatile in-memory rate-limit windows and never written to logs or SQLite.
- Never accepts or proxies CurseForge API keys.
- Refuses to start if required secrets are missing, shorter than 32 characters, or still set to example values.

---

## Local Development

Generate two random 32-byte hex secrets (PowerShell example — never commit them):

```powershell
$admin  = -join ((1..32) | ForEach-Object { "{0:x2}" -f (Get-Random -Maximum 256) })
$pepper = -join ((1..32) | ForEach-Object { "{0:x2}" -f (Get-Random -Maximum 256) })

$env:HYXIUM_SERVER_BIND      = "127.0.0.1:8080"
$env:HYXIUM_DB_PATH          = "$env:TEMP\hyxium-server-dev.db"
$env:HYXIUM_ADMIN_TOKEN      = $admin
$env:HYXIUM_OWNER_KEY_PEPPER = $pepper

cargo run -p hyxium-server
```

Then set `Share Server URL` in Hyxium Launcher **Settings** to `http://127.0.0.1:8080`.

---

## Production Hosting with HTTPS & Zero IP Logging

### Prebuilt Linux Binaries (GitHub Releases)

Tagged releases publish prebuilt `hyxium-server` tarballs for both `linux-x86_64` and `linux-aarch64` (Oracle Ampere ARM), so you don't need to compile Rust on a small VPS:

```bash
ARCH="$(uname -m)" # x86_64 or aarch64
TAG="v0.1.0"
curl -fLO "https://github.com/Fynne-dev/hyxium-launcher/releases/download/${TAG}/hyxium-server-${TAG}-linux-${ARCH}.tar.gz"
tar -xzf "hyxium-server-${TAG}-linux-${ARCH}.tar.gz"
sudo install -m 755 hyxium-server /usr/local/bin/hyxium-server
sudo systemctl restart hyxium-server
```

Run `hyxium-server` bound to localhost (`HYXIUM_SERVER_BIND=127.0.0.1:8080`) behind a TLS-terminating reverse proxy.

### Option A: Caddy (automatic HTTPS, access logs disabled)

```caddyfile
share.example.com {
    log {
        output discard
    }
    reverse_proxy 127.0.0.1:8080 {
        header_up X-Forwarded-For {remote_host}
    }
}
```

Set `HYXIUM_TRUST_PROXY=true` only when `hyxium-server` is strictly reachable through your local reverse proxy (`127.0.0.1`).

### Option B: Nginx (HTTPS + `access_log off`)

```nginx
server {
    listen 443 ssl http2;
    server_name share.example.com;

    ssl_certificate     /etc/letsencrypt/live/share.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/share.example.com/privkey.pem;

    # Do NOT log client IP addresses
    access_log off;
    error_log  /var/log/nginx/hyxium-error.log crit;

    client_max_body_size 5M;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header X-Forwarded-For $remote_addr;
    }
}
```

---

## Daily SQLite Backups

Use SQLite's online `.backup` command so WAL-mode writes are backed up safely without stopping the server:

```bash
#!/usr/bin/env bash
set -euo pipefail
mkdir -p /var/backups/hyxium-server
STAMP="$(date -u +%Y%m%d)"
sqlite3 /var/lib/hyxium-server/hyxium-server.db ".backup '/var/backups/hyxium-server/hyxium-${STAMP}.db'"
# Keep 14 days of daily backups
find /var/backups/hyxium-server -name 'hyxium-*.db' -mtime +14 -delete
```

Schedule via cron (`0 3 * * * /usr/local/bin/backup-hyxium-db.sh`) or a `systemd` timer.

---

## Admin Moderation CLI

Remove a pack directly from the SQLite database:

```bash
hyxium-server admin remove ABCD2345 --db /var/lib/hyxium-server/hyxium-server.db
```

List abuse reports:

```bash
hyxium-server admin list-reports --db /var/lib/hyxium-server/hyxium-server.db
```

Dismiss a false-alarm report without removing the pack:

```bash
hyxium-server admin dismiss-report 1 --db /var/lib/hyxium-server/hyxium-server.db
```

Or remove over HTTP using your `HYXIUM_ADMIN_TOKEN`:

```bash
curl -X DELETE https://share.example.com/v1/admin/packs/ABCD2345 \
  -H "Authorization: Bearer $HYXIUM_ADMIN_TOKEN"
```
