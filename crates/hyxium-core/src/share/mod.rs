//! Client for `hyxium-server` (share codes, public modpack browser, updates, and reports).
//!
//! Security guarantee: This client is completely isolated from CurseForge and NEVER holds,
//! reads, or transmits any CurseForge API key!

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

/// Unambiguous 8-character share code alphabet (no 0, O, 1, I, L).
pub const SHARE_CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
pub const SHARE_CODE_LEN: usize = 8;
pub const OWNER_KEY_HEADER: &str = "x-hyxium-owner-key";
const MAX_DOWNLOADED_SHARE_ZIP_BYTES: usize = 8 * 1024 * 1024;

/// Normalizes and validates an 8-character share code (accepts optional hyphens/spaces/lowercase).
pub fn normalize_share_code(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() != SHARE_CODE_LEN || !cleaned.bytes().all(|b| SHARE_CODE_ALPHABET.contains(&b))
    {
        return Err(HyxiumError::InvalidShareCode(
            "Share code must be 8 characters (letters/digits, excluding 0, O, 1, I, L).".to_owned(),
        ));
    }
    Ok(cleaned)
}

/// Metadata for a shared modpack returned by `hyxium-server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedPackInfo {
    pub code: String,
    pub pack_id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub game_version: Option<String>,
    #[serde(default)]
    pub mod_count: u64,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub keep: bool,
    #[serde(default)]
    pub is_public: bool,
    #[serde(default)]
    pub has_icon: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// Returned once when creating a new share code or publishing a pack.
pub struct CreatedSharePack {
    pub pack: SharedPackInfo,
    pub owner_key: SecretString,
}

#[derive(Deserialize)]
struct RawCreateResponse {
    #[serde(flatten)]
    pack: SharedPackInfo,
    owner_key: String,
}

#[derive(Deserialize)]
struct PublicListEnvelope {
    packs: Vec<SharedPackInfo>,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: String,
}

/// HTTP client talking strictly to the configured `hyxium-server` URL.
/// Never sends any CurseForge API key!
pub struct ShareClient {
    base_url: Url,
    http: reqwest::Client,
}

impl ShareClient {
    /// Builds a client for `base_url_str`.
    /// Allows `http://` ONLY for localhost / loopback (`127.0.0.1`, `::1`, `localhost`) during
    /// local development; requires `https://` for any remote server.
    pub fn new(base_url_str: &str) -> Result<Self> {
        let trimmed = base_url_str.trim().trim_end_matches('/');
        let parsed = Url::parse(trimmed).map_err(|_| {
            HyxiumError::ShareServerApi(format!("Invalid share server URL: {trimmed}"))
        })?;

        let host = parsed.host_str().unwrap_or("");
        let is_local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
        if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_local) {
            return Err(HyxiumError::ShareServerApi(
                "Remote share server URLs must use HTTPS (http:// is allowed only for localhost)."
                    .to_owned(),
            ));
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("HyxiumLauncher/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;

        Ok(Self {
            base_url: parsed,
            http,
        })
    }

    fn endpoint(&self, path: &str) -> Result<Url> {
        let full = format!("{}{}", self.base_url.as_str().trim_end_matches('/'), path);
        Url::parse(&full)
            .map_err(|err| HyxiumError::ShareServerApi(format!("Invalid endpoint URL: {err}")))
    }

    /// Uploads a validated config-only `.zip` pack and returns the new 8-character share code + secret owner key.
    pub async fn upload_pack(
        &self,
        zip_bytes: Vec<u8>,
        keep: bool,
        is_public: bool,
    ) -> Result<CreatedSharePack> {
        let mut url = self.endpoint("/v1/packs")?;
        url.query_pairs_mut()
            .append_pair("keep", if keep { "true" } else { "false" })
            .append_pair("public", if is_public { "true" } else { "false" });

        let resp = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/zip")
            .body(zip_bytes)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;

        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }

        let raw: RawCreateResponse = resp
            .json()
            .await
            .map_err(|err| HyxiumError::ShareServerApi(format!("Invalid response JSON: {err}")))?;
        Ok(CreatedSharePack {
            pack: raw.pack,
            owner_key: SecretString::from(raw.owner_key),
        })
    }

    /// Fetches metadata for a share code.
    pub async fn get_pack_info(&self, raw_code: &str) -> Result<SharedPackInfo> {
        let code = normalize_share_code(raw_code)?;
        let url = self.endpoint(&format!("/v1/packs/{code}"))?;
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;

        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }

        resp.json()
            .await
            .map_err(|err| HyxiumError::ShareServerApi(format!("Invalid pack metadata: {err}")))
    }

    /// Downloads the pack `.zip` for a share code to `dest_zip_path`.
    pub async fn download_pack_zip(&self, raw_code: &str, dest_zip_path: &Path) -> Result<PathBuf> {
        let code = normalize_share_code(raw_code)?;
        let url = self.endpoint(&format!("/v1/packs/{code}/download"))?;
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;

        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        if bytes.len() > MAX_DOWNLOADED_SHARE_ZIP_BYTES {
            return Err(HyxiumError::ArchiveLimitExceeded(
                "Downloaded share pack exceeded 8 MiB safety limit.".to_owned(),
            ));
        }

        if let Some(parent) = dest_zip_path.parent() {
            fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
                context: format!("Creating {}", redact_home_path(parent)),
                source,
            })?;
        }
        fs::write(dest_zip_path, &bytes).map_err(|source| HyxiumError::Io {
            context: format!("Writing {}", redact_home_path(dest_zip_path)),
            source,
        })?;
        Ok(dest_zip_path.to_path_buf())
    }

    /// Fetches the optional pack icon bytes (in-memory only).
    pub async fn fetch_pack_icon(&self, raw_code: &str) -> Result<Vec<u8>> {
        let code = normalize_share_code(raw_code)?;
        let url = self.endpoint(&format!("/v1/packs/{code}/icon"))?;
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        Ok(bytes.to_vec())
    }

    /// Owner-authenticated update of an existing shared/published pack.
    pub async fn update_pack(
        &self,
        raw_code: &str,
        owner_key: &SecretString,
        zip_bytes: Vec<u8>,
        keep: bool,
        is_public: bool,
    ) -> Result<SharedPackInfo> {
        let code = normalize_share_code(raw_code)?;
        let mut url = self.endpoint(&format!("/v1/packs/{code}"))?;
        url.query_pairs_mut()
            .append_pair("keep", if keep { "true" } else { "false" })
            .append_pair("public", if is_public { "true" } else { "false" });

        let resp = self
            .http
            .put(url)
            .header(OWNER_KEY_HEADER, owner_key.expose_secret())
            .header(reqwest::header::CONTENT_TYPE, "application/zip")
            .body(zip_bytes)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;

        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }
        resp.json()
            .await
            .map_err(|err| HyxiumError::ShareServerApi(format!("Invalid update response: {err}")))
    }

    /// Owner-authenticated deletion of a shared/published pack.
    pub async fn delete_pack(&self, raw_code: &str, owner_key: &SecretString) -> Result<()> {
        let code = normalize_share_code(raw_code)?;
        let url = self.endpoint(&format!("/v1/packs/{code}"))?;
        let resp = self
            .http
            .delete(url)
            .header(OWNER_KEY_HEADER, owner_key.expose_secret())
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }
        Ok(())
    }

    /// Submits an anonymous moderation report for a pack.
    pub async fn report_pack(&self, raw_code: &str, reason: &str) -> Result<()> {
        let code = normalize_share_code(raw_code)?;
        let url = self.endpoint(&format!("/v1/packs/{code}/report"))?;
        let resp = self
            .http
            .post(url)
            .json(&serde_json::json!({ "reason": reason.trim() }))
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }
        Ok(())
    }

    /// Lists publicly published modpacks (used in Phase 6 Public Modpacks browser).
    pub async fn list_public_packs(
        &self,
        query_text: Option<&str>,
        game_version: Option<&str>,
        sort_by_downloads: bool,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<SharedPackInfo>> {
        let mut url = self.endpoint("/v1/public/packs")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(q) = query_text.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("q", q);
            }
            if let Some(gv) = game_version.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("game_version", gv);
            }
            pairs.append_pair(
                "sort",
                if sort_by_downloads {
                    "downloads"
                } else {
                    "recent"
                },
            );
            pairs.append_pair("limit", &limit.to_string());
            pairs.append_pair("offset", &offset.to_string());
        }
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| HyxiumError::ShareServerOffline(err.to_string()))?;
        if !resp.status().is_success() {
            return Err(parse_server_error(resp).await);
        }
        let env: PublicListEnvelope = resp.json().await.map_err(|err| {
            HyxiumError::ShareServerApi(format!("Invalid public list JSON: {err}"))
        })?;
        Ok(env.packs)
    }
}

async fn parse_server_error(resp: reqwest::Response) -> HyxiumError {
    let status = resp.status();
    if let Ok(env) = resp.json::<ErrorEnvelope>().await
        && !env.error.trim().is_empty()
    {
        return HyxiumError::ShareServerApi(format!("{} (HTTP {})", env.error, status.as_u16()));
    }
    HyxiumError::ShareServerApi(format!("Share server returned HTTP {}", status.as_u16()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_code_normalization_rejects_lookalikes() {
        assert_eq!(
            normalize_share_code("ab23-cd45").ok().as_deref(),
            Some("AB23CD45")
        );
        // Rejects 0, O, 1, I, L
        assert!(normalize_share_code("00000000").is_err());
        assert!(normalize_share_code("OOOOOOOO").is_err());
        assert!(normalize_share_code("11111111").is_err());
        assert!(normalize_share_code("IIIIIIII").is_err());
        assert!(normalize_share_code("LLLLLLLL").is_err());
        assert!(normalize_share_code("SHORT").is_err());
    }

    #[test]
    fn share_client_requires_https_for_remote_hosts() {
        assert!(ShareClient::new("http://127.0.0.1:8080").is_ok());
        assert!(ShareClient::new("http://localhost:8080").is_ok());
        assert!(ShareClient::new("https://share.example.com").is_ok());
        assert!(ShareClient::new("http://share.example.com").is_err());
    }
}
