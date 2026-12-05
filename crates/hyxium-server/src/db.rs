//! SQLite persistence for `hyxium-server`.
//!
//! Privacy & security guarantees:
//! - Stores ONLY salted/peppered SHA-256 hashes of owner keys (never raw owner keys).
//! - Stores ZERO IP addresses, emails, or user accounts.
//! - Uses parameterized SQL queries everywhere.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use jiff::Timestamp;
use rand::Rng;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Unambiguous 8-character share code alphabet (excludes look-alikes: 0, O, 1, I, L).
pub const SHARE_CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
pub const SHARE_CODE_LEN: usize = 8;
pub const DEFAULT_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Public/API metadata for a stored pack (never includes owner_key_hash or raw zip bytes).
#[derive(Debug, Clone, Serialize)]
pub struct PackMetaRow {
    pub code: String,
    pub pack_id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub changelog: String,
    pub game_version: Option<String>,
    pub mod_count: u64,
    pub downloads: u64,
    pub keep: bool,
    pub is_public: bool,
    pub has_icon: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: Option<i64>,
}

/// Stored moderation report (never includes IP addresses or user accounts).
#[derive(Debug, Clone, Serialize)]
pub struct ReportRow {
    pub id: i64,
    pub code: String,
    pub reason: String,
    pub created_at: i64,
}

/// Parameters for creating a new pack row.
pub struct NewPackRecord<'a> {
    pub pack_id: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub author: &'a str,
    pub description: &'a str,
    pub changelog: &'a str,
    pub game_version: Option<&'a str>,
    pub mod_count: u64,
    pub keep: bool,
    pub is_public: bool,
    pub zip_blob: &'a [u8],
    pub icon_blob: Option<&'a [u8]>,
    pub icon_mime: Option<&'a str>,
}

/// Thread-safe SQLite database handle for `hyxium-server`.
pub struct ShareDb {
    conn: Mutex<Connection>,
}

impl ShareDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|err| format!("Failed creating DB directory: {err}"))?;
        }
        let conn =
            Connection::open(path).map_err(|err| format!("Failed opening SQLite DB: {err}"))?;

        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS packs (
                 code TEXT PRIMARY KEY,
                 pack_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 version TEXT NOT NULL,
                 author TEXT NOT NULL,
                 description TEXT NOT NULL,
                 changelog TEXT NOT NULL,
                 game_version TEXT,
                 mod_count INTEGER NOT NULL,
                 downloads INTEGER NOT NULL DEFAULT 0,
                 keep INTEGER NOT NULL,
                 is_public INTEGER NOT NULL DEFAULT 0,
                 expires_at INTEGER,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 owner_key_hash TEXT NOT NULL,
                 zip_blob BLOB NOT NULL,
                 icon_blob BLOB,
                 icon_mime TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_packs_public ON packs(is_public, updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_packs_expires ON packs(expires_at);
             CREATE TABLE IF NOT EXISTS reports (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 code TEXT NOT NULL,
                 reason TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )
        .map_err(|err| format!("Failed initializing SQLite schema: {err}"))?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Creates a new pack with a unique 8-character share code and returns `(PackMetaRow, raw_owner_key)`.
    pub fn insert_pack(
        &self,
        rec: &NewPackRecord<'_>,
        pepper: &str,
    ) -> Result<(PackMetaRow, String), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;

        let now = now_unix();
        let expires_at = if rec.keep || rec.is_public {
            None
        } else {
            Some(now + DEFAULT_TTL_SECS)
        };
        let raw_owner_key = generate_random_hex_32();
        let owner_key_hash = hash_owner_key(pepper, &raw_owner_key);

        // Retry code generation in the ultra-rare event of a collision.
        let mut chosen_code = None;
        for _ in 0..16 {
            let candidate = generate_share_code();
            let exists: Option<String> = conn
                .query_row(
                    "SELECT code FROM packs WHERE code = ?1",
                    params![candidate],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| format!("DB lookup error: {err}"))?;
            if exists.is_none() {
                chosen_code = Some(candidate);
                break;
            }
        }
        let code = chosen_code.ok_or_else(|| "Failed to allocate unique share code".to_owned())?;

        conn.execute(
            "INSERT INTO packs (
                code, pack_id, name, version, author, description, changelog, game_version,
                mod_count, downloads, keep, is_public, expires_at, created_at, updated_at,
                owner_key_hash, zip_blob, icon_blob, icon_mime
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, 0, ?10, ?11, ?12, ?13, ?13,
                ?14, ?15, ?16, ?17
            )",
            params![
                code,
                rec.pack_id,
                rec.name,
                rec.version,
                rec.author,
                rec.description,
                rec.changelog,
                rec.game_version,
                rec.mod_count as i64,
                i64::from(rec.keep),
                i64::from(rec.is_public),
                expires_at,
                now,
                owner_key_hash,
                rec.zip_blob,
                rec.icon_blob,
                rec.icon_mime,
            ],
        )
        .map_err(|err| format!("DB insert error: {err}"))?;

        let meta = PackMetaRow {
            code,
            pack_id: rec.pack_id.to_owned(),
            name: rec.name.to_owned(),
            version: rec.version.to_owned(),
            author: rec.author.to_owned(),
            description: rec.description.to_owned(),
            changelog: rec.changelog.to_owned(),
            game_version: rec.game_version.map(ToOwned::to_owned),
            mod_count: rec.mod_count,
            downloads: 0,
            keep: rec.keep,
            is_public: rec.is_public,
            has_icon: rec.icon_blob.is_some(),
            created_at: now,
            updated_at: now,
            expires_at,
        };
        Ok((meta, raw_owner_key))
    }

    pub fn get_pack_meta(&self, code: &str) -> Result<Option<PackMetaRow>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        conn.query_row(
            "SELECT code, pack_id, name, version, author, description, changelog, game_version,
                    mod_count, downloads, keep, is_public, icon_blob IS NOT NULL,
                    created_at, updated_at, expires_at
             FROM packs
             WHERE code = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
            params![code, now],
            row_to_pack_meta,
        )
        .optional()
        .map_err(|err| format!("DB query error: {err}"))
    }

    pub fn get_pack_zip_and_bump_downloads(&self, code: &str) -> Result<Option<Vec<u8>>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        let blob: Option<Vec<u8>> = conn
            .query_row(
                "SELECT zip_blob FROM packs WHERE code = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
                params![code, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("DB query error: {err}"))?;
        if blob.is_some() {
            let _ = conn.execute(
                "UPDATE packs SET downloads = downloads + 1 WHERE code = ?1",
                params![code],
            );
        }
        Ok(blob)
    }

    pub fn get_pack_icon(&self, code: &str) -> Result<Option<(Vec<u8>, String)>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        let res: Option<(Option<Vec<u8>>, Option<String>)> = conn
            .query_row(
                "SELECT icon_blob, icon_mime FROM packs WHERE code = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
                params![code, now],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("DB query error: {err}"))?;
        Ok(match res {
            Some((Some(blob), Some(mime))) => Some((blob, mime)),
            _ => None,
        })
    }

    /// Owner-authenticated pack update (returns `Ok(Some(meta))`, `Ok(None)` if not found, or `Err("forbidden")` if key mismatches).
    pub fn update_pack_as_owner(
        &self,
        code: &str,
        provided_owner_key: &str,
        pepper: &str,
        rec: &NewPackRecord<'_>,
    ) -> Result<Option<PackMetaRow>, OwnerAuthError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OwnerAuthError::Internal("DB mutex poisoned".to_owned()))?;
        let now = now_unix();

        let existing_hash: Option<String> = conn
            .query_row(
                "SELECT owner_key_hash FROM packs WHERE code = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
                params![code, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| OwnerAuthError::Internal(format!("DB query error: {err}")))?;

        let Some(stored_hash) = existing_hash else {
            return Ok(None);
        };

        if !verify_owner_key(&stored_hash, pepper, provided_owner_key) {
            return Err(OwnerAuthError::Unauthorized);
        }

        let expires_at = if rec.keep || rec.is_public {
            None
        } else {
            Some(now + DEFAULT_TTL_SECS)
        };

        conn.execute(
            "UPDATE packs SET
                pack_id = ?2, name = ?3, version = ?4, author = ?5, description = ?6,
                changelog = ?7, game_version = ?8, mod_count = ?9, keep = ?10, is_public = ?11,
                expires_at = ?12, updated_at = ?13, zip_blob = ?14, icon_blob = ?15, icon_mime = ?16
             WHERE code = ?1",
            params![
                code,
                rec.pack_id,
                rec.name,
                rec.version,
                rec.author,
                rec.description,
                rec.changelog,
                rec.game_version,
                rec.mod_count as i64,
                i64::from(rec.keep),
                i64::from(rec.is_public),
                expires_at,
                now,
                rec.zip_blob,
                rec.icon_blob,
                rec.icon_mime,
            ],
        )
        .map_err(|err| OwnerAuthError::Internal(format!("DB update error: {err}")))?;

        let meta = conn
            .query_row(
                "SELECT code, pack_id, name, version, author, description, changelog, game_version,
                        mod_count, downloads, keep, is_public, icon_blob IS NOT NULL,
                        created_at, updated_at, expires_at
                 FROM packs WHERE code = ?1",
                params![code],
                row_to_pack_meta,
            )
            .optional()
            .map_err(|err| OwnerAuthError::Internal(format!("DB readback error: {err}")))?;

        Ok(meta)
    }

    pub fn delete_pack_as_owner(
        &self,
        code: &str,
        provided_owner_key: &str,
        pepper: &str,
    ) -> Result<bool, OwnerAuthError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OwnerAuthError::Internal("DB mutex poisoned".to_owned()))?;
        let existing_hash: Option<String> = conn
            .query_row(
                "SELECT owner_key_hash FROM packs WHERE code = ?1",
                params![code],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| OwnerAuthError::Internal(format!("DB query error: {err}")))?;
        let Some(stored_hash) = existing_hash else {
            return Ok(false);
        };
        if !verify_owner_key(&stored_hash, pepper, provided_owner_key) {
            return Err(OwnerAuthError::Unauthorized);
        }
        conn.execute("DELETE FROM packs WHERE code = ?1", params![code])
            .map_err(|err| OwnerAuthError::Internal(format!("DB delete error: {err}")))?;
        Ok(true)
    }

    pub fn admin_remove_pack(&self, code: &str) -> Result<bool, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let removed = conn
            .execute("DELETE FROM packs WHERE code = ?1", params![code])
            .map_err(|err| format!("DB delete error: {err}"))?;
        let _ = conn.execute("DELETE FROM reports WHERE code = ?1", params![code]);
        Ok(removed > 0)
    }

    pub fn dismiss_report(&self, report_id: i64) -> Result<bool, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let removed = conn
            .execute("DELETE FROM reports WHERE id = ?1", params![report_id])
            .map_err(|err| format!("DB delete report error: {err}"))?;
        Ok(removed > 0)
    }

    pub fn add_report(&self, code: &str, reason: &str) -> Result<bool, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        let exists: Option<String> = conn
            .query_row(
                "SELECT code FROM packs WHERE code = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
                params![code, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("DB lookup error: {err}"))?;
        if exists.is_none() {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO reports (code, reason, created_at) VALUES (?1, ?2, ?3)",
            params![code, reason, now],
        )
        .map_err(|err| format!("DB insert report error: {err}"))?;
        Ok(true)
    }

    pub fn list_reports(&self) -> Result<Vec<ReportRow>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let mut stmt = conn
            .prepare("SELECT id, code, reason, created_at FROM reports ORDER BY created_at DESC LIMIT 200")
            .map_err(|err| format!("DB prepare error: {err}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ReportRow {
                    id: row.get(0)?,
                    code: row.get(1)?,
                    reason: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })
            .map_err(|err| format!("DB query error: {err}"))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|err| format!("DB row error: {err}"))?);
        }
        Ok(out)
    }

    pub fn list_public_packs(
        &self,
        search_q: Option<&str>,
        game_version: Option<&str>,
        sort_by_downloads: bool,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<PackMetaRow>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        let limit_clamped = i64::from(limit.clamp(1, 50));
        let offset_i64 = i64::from(offset);

        let pattern = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_lowercase()));
        let gv_filter = game_version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let order_clause = if sort_by_downloads {
            "downloads DESC, updated_at DESC"
        } else {
            "updated_at DESC"
        };

        let sql = format!(
            "SELECT code, pack_id, name, version, author, description, changelog, game_version,
                    mod_count, downloads, keep, is_public, icon_blob IS NOT NULL,
                    created_at, updated_at, expires_at
             FROM packs
             WHERE is_public = 1
               AND (expires_at IS NULL OR expires_at > ?1)
               AND (?2 IS NULL OR LOWER(name) LIKE ?2 OR LOWER(description) LIKE ?2 OR LOWER(author) LIKE ?2)
               AND (?3 IS NULL OR game_version = ?3)
             ORDER BY {order_clause}
             LIMIT ?4 OFFSET ?5"
        );

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| format!("DB prepare error: {err}"))?;
        let rows = stmt
            .query_map(
                params![now, pattern, gv_filter, limit_clamped, offset_i64],
                row_to_pack_meta,
            )
            .map_err(|err| format!("DB query error: {err}"))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|err| format!("DB row error: {err}"))?);
        }
        Ok(out)
    }

    pub fn purge_expired(&self) -> Result<usize, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "DB mutex poisoned".to_owned())?;
        let now = now_unix();
        conn.execute(
            "DELETE FROM packs WHERE expires_at IS NOT NULL AND expires_at <= ?1",
            params![now],
        )
        .map_err(|err| format!("DB purge error: {err}"))
    }
}

pub enum OwnerAuthError {
    Unauthorized,
    Internal(String),
}

fn row_to_pack_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<PackMetaRow> {
    let mod_count: i64 = row.get(8)?;
    let downloads: i64 = row.get(9)?;
    let keep: i64 = row.get(10)?;
    let is_public: i64 = row.get(11)?;
    let has_icon: i64 = row.get(12)?;
    Ok(PackMetaRow {
        code: row.get(0)?,
        pack_id: row.get(1)?,
        name: row.get(2)?,
        version: row.get(3)?,
        author: row.get(4)?,
        description: row.get(5)?,
        changelog: row.get(6)?,
        game_version: row.get(7)?,
        mod_count: mod_count.max(0) as u64,
        downloads: downloads.max(0) as u64,
        keep: keep != 0,
        is_public: is_public != 0,
        has_icon: has_icon != 0,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        expires_at: row.get(15)?,
    })
}

pub fn now_unix() -> i64 {
    Timestamp::now().as_second()
}

/// Generates an 8-character share code avoiding look-alike characters (`0`, `O`, `1`, `I`, `L`).
pub fn generate_share_code() -> String {
    let mut rng = rand::rng();
    let mut out = String::with_capacity(SHARE_CODE_LEN);
    for _ in 0..SHARE_CODE_LEN {
        let idx = rng.random_range(0..SHARE_CODE_ALPHABET.len());
        out.push(char::from(SHARE_CODE_ALPHABET[idx]));
    }
    out
}

/// Normalizes and validates an incoming 8-character share code.
pub fn normalize_share_code(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() != SHARE_CODE_LEN || !cleaned.bytes().all(|b| SHARE_CODE_ALPHABET.contains(&b))
    {
        return Err(
            "Share code must be 8 characters using unambiguous letters/digits (no 0, O, 1, I, or L)."
                .to_owned(),
        );
    }
    Ok(cleaned)
}

fn generate_random_hex_32() -> String {
    let mut buf = [0u8; 32];
    rand::rng().fill(&mut buf);
    bytes_to_hex(&buf)
}

/// Computes `SHA-256(pepper || ":" || owner_key)` hex digest.
pub fn hash_owner_key(pepper: &str, owner_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pepper.as_bytes());
    hasher.update(b":");
    hasher.update(owner_key.as_bytes());
    bytes_to_hex(&hasher.finalize())
}

/// Verifies an owner key against a stored hash using constant-time equality.
pub fn verify_owner_key(stored_hash: &str, pepper: &str, provided: &str) -> bool {
    let computed = hash_owner_key(pepper, provided);
    constant_time_eq(stored_hash.as_bytes(), computed.as_bytes())
}

/// Constant-time byte slice comparison (returns `false` on length mismatch).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    bool::from(a.ct_eq(b))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
