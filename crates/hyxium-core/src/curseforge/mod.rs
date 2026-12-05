//! Official CurseForge Core API (v1) client, mod installer, update checker, and manual download
//! matcher.
//!
//! Security & API Terms compliance:
//! - Uses ONLY the official `https://api.curseforge.com/v1` API (no scraping).
//! - Sends `x-api-key` ONLY over HTTPS to `api.curseforge.com` and NEVER forwards it across
//!   redirects or to CDN/icon download URLs.
//! - NEVER saves CurseForge API metadata, descriptions, or icons to disk.

pub mod install;
pub mod manual;

#[cfg(test)]
mod tests;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use md5::Md5;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, StatusCode, redirect};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

pub const CURSEFORGE_API_BASE: &str = "https://api.curseforge.com";
pub const CURSEFORGE_CONSOLE_URL: &str = "https://console.curseforge.com";

const OFFICIAL_API_HOST: &str = "api.curseforge.com";
const MAX_ICON_BYTES: usize = 2 * 1024 * 1024; // 2 MiB
const MAX_MOD_FILE_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB safety cap

/// Sort options supported by CurseForge `/v1/mods/search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CfSortField {
    Featured = 1,
    #[default]
    Popularity = 2,
    LastUpdated = 3,
    Name = 4,
    TotalDownloads = 6,
}

impl CfSortField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Featured => "Featured",
            Self::Popularity => "Popularity",
            Self::LastUpdated => "Last Updated",
            Self::Name => "Name",
            Self::TotalDownloads => "Total Downloads",
        }
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::Popularity,
            Self::TotalDownloads,
            Self::LastUpdated,
            Self::Featured,
            Self::Name,
        ]
    }
}

/// Parameters for searching Hytale mods on CurseForge.
#[derive(Debug, Clone, Default)]
pub struct CfSearchQuery {
    pub game_id: u64,
    pub search_filter: String,
    pub game_version: Option<String>,
    pub class_id: Option<u64>,
    pub category_id: Option<u64>,
    pub sort_field: CfSortField,
    pub index: u32,
    pub page_size: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfGameVersionGroup {
    #[serde(default)]
    versions: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiResponse<T> {
    data: T,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiPagedResponse<T> {
    data: Vec<T>,
    pagination: CfPagination,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfPagination {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub page_size: u32,
    #[serde(default)]
    pub result_count: u32,
    #[serde(default)]
    pub total_count: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfGame {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfCategory {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub is_class: Option<bool>,
    #[serde(default)]
    pub class_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfAuthor {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfModLogo {
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfModLinks {
    #[serde(default)]
    pub website_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfMod {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub download_count: u64,
    #[serde(default)]
    pub authors: Vec<CfAuthor>,
    #[serde(default)]
    pub logo: Option<CfModLogo>,
    #[serde(default)]
    pub links: CfModLinks,
    #[serde(default)]
    pub allow_mod_distribution: Option<bool>,
    #[serde(default)]
    pub latest_files: Vec<CfModFile>,
}

impl CfMod {
    pub fn author_names(&self) -> String {
        if self.authors.is_empty() {
            "Unknown".to_owned()
        } else {
            self.authors
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    pub fn website_url(&self) -> String {
        self.links
            .website_url
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if self.slug.is_empty() {
                    format!("https://www.curseforge.com/projects/{}", self.id)
                } else {
                    format!("https://www.curseforge.com/hytale/mods/{}", self.slug)
                }
            })
    }

    pub fn logo_url(&self) -> Option<&str> {
        let logo = self.logo.as_ref()?;
        logo.thumbnail_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| logo.url.as_deref().filter(|s| !s.trim().is_empty()))
    }

    pub fn allows_third_party_download(&self) -> bool {
        self.allow_mod_distribution != Some(false)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CfFileHash {
    pub value: String,
    /// `1` = SHA-1, `2` = MD5 in the CurseForge API.
    pub algo: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfFileDependency {
    pub mod_id: u64,
    /// `3` = RequiredDependency, `2` = OptionalDependency, `1` = EmbeddedLibrary.
    pub relation_type: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfModFile {
    pub id: u64,
    pub mod_id: u64,
    #[serde(default)]
    pub display_name: String,
    pub file_name: String,
    #[serde(default)]
    pub release_type: u32,
    #[serde(default)]
    pub file_length: u64,
    #[serde(default)]
    pub file_date: String,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub hashes: Vec<CfFileHash>,
    #[serde(default)]
    pub dependencies: Vec<CfFileDependency>,
}

impl CfModFile {
    pub fn sha1_hex(&self) -> Option<&str> {
        self.hashes
            .iter()
            .find(|h| h.algo == 1 && !h.value.trim().is_empty())
            .map(|h| h.value.as_str())
    }

    pub fn md5_hex(&self) -> Option<&str> {
        self.hashes
            .iter()
            .find(|h| h.algo == 2 && !h.value.trim().is_empty())
            .map(|h| h.value.as_str())
    }

    pub fn required_dependency_ids(&self) -> Vec<u64> {
        self.dependencies
            .iter()
            .filter(|d| d.relation_type == 3)
            .map(|d| d.mod_id)
            .collect()
    }

    pub fn release_label(&self) -> &'static str {
        match self.release_type {
            1 => "Release",
            2 => "Beta",
            3 => "Alpha",
            _ => "File",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CfSearchResult {
    pub mods: Vec<CfMod>,
    pub pagination: CfPagination,
}

/// Official CurseForge API v1 client.
#[derive(Clone)]
pub struct CurseForgeClient {
    base_url: String,
    api_key: SecretString,
    api_client: Client,
    download_client: Client,
    require_https: bool,
}

impl CurseForgeClient {
    /// Creates a production client locked strictly to `https://api.curseforge.com`.
    pub fn new(api_key: SecretString) -> Result<Self> {
        Self::build(CURSEFORGE_API_BASE.to_owned(), api_key, true)
    }

    /// Creates a localhost client for automated tests against a mock CurseForge server.
    #[cfg(test)]
    pub(crate) fn new_for_test(base_url: String, api_key: SecretString) -> Result<Self> {
        Self::build(base_url, api_key, false)
    }

    fn build(base_url: String, api_key: SecretString, require_https: bool) -> Result<Self> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        default_headers.insert(
            USER_AGENT,
            HeaderValue::from_static("HyxiumLauncher/0.1 (unofficial Hytale companion)"),
        );

        // API client NEVER follows redirects automatically so `x-api-key` can never be leaked to
        // a different host on redirect.
        let api_client = Client::builder()
            .default_headers(default_headers.clone())
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|err| HyxiumError::CurseForgeOffline(err.to_string()))?;

        // Separate download client for CDN files & icons: NEVER sends `x-api-key`.
        let download_client = Client::builder()
            .default_headers(default_headers)
            .redirect(redirect::Policy::limited(5))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|err| HyxiumError::CurseForgeOffline(err.to_string()))?;

        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key,
            api_client,
            download_client,
            require_https,
        })
    }

    fn validate_api_url(&self, url: &str) -> Result<reqwest::Url> {
        let parsed = reqwest::Url::parse(url).map_err(|_| HyxiumError::InsecureUrl)?;
        if self.require_https {
            if parsed.scheme() != "https" {
                return Err(HyxiumError::InsecureUrl);
            }
            if parsed.host_str() != Some(OFFICIAL_API_HOST) {
                return Err(HyxiumError::InsecureUrl);
            }
        }
        Ok(parsed)
    }

    fn validate_download_url(&self, url: &str) -> Result<reqwest::Url> {
        let parsed = reqwest::Url::parse(url).map_err(|_| HyxiumError::InsecureUrl)?;
        if self.require_https && parsed.scheme() != "https" {
            return Err(HyxiumError::InsecureUrl);
        }
        Ok(parsed)
    }

    /// Performs an authenticated GET against the CurseForge API.
    ///
    /// If the server responds with a redirect, any redirect to a different host is followed
    /// WITHOUT the `x-api-key` header (guaranteeing the key is never sent to non-official hosts).
    async fn api_get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let full_url = format!("{}{}", self.base_url, path);
        let parsed = self.validate_api_url(&full_url)?;

        let mut req = self.api_client.get(parsed.clone());
        if !query.is_empty() {
            req = req.query(query);
        }
        req = req.header("x-api-key", self.api_key.expose_secret());

        let resp = req
            .send()
            .await
            .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?;

        // Handle redirects safely: if redirected to another host, DROP `x-api-key`.
        let final_resp = if resp.status().is_redirection() {
            let Some(loc) = resp.headers().get(reqwest::header::LOCATION) else {
                return Err(HyxiumError::CurseForgeApi(
                    "Redirect without Location header.".to_owned(),
                ));
            };
            let loc_str = loc
                .to_str()
                .map_err(|_| HyxiumError::CurseForgeApi("Invalid redirect Location.".to_owned()))?;
            let target = parsed.join(loc_str).map_err(|_| HyxiumError::InsecureUrl)?;
            if self.require_https && target.scheme() != "https" {
                return Err(HyxiumError::InsecureUrl);
            }

            let same_host =
                target.host_str() == parsed.host_str() && target.port() == parsed.port();
            let mut follow = self.api_client.get(target);
            if same_host {
                follow = follow.header("x-api-key", self.api_key.expose_secret());
            }
            follow
                .send()
                .await
                .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?
        } else {
            resp
        };

        let status = final_resp.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(HyxiumError::CurseForgeKeyRejected);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = final_resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);
            return Err(HyxiumError::CurseForgeRateLimited {
                retry_after_secs: retry_after,
            });
        }
        if !status.is_success() {
            return Err(HyxiumError::CurseForgeApi(format!(
                "HTTP {} from {}",
                status.as_u16(),
                path
            )));
        }

        final_resp
            .json::<T>()
            .await
            .map_err(|err| HyxiumError::CurseForgeApi(format!("Invalid JSON response: {err}")))
    }

    /// Verifies that the configured API key is accepted by CurseForge.
    pub async fn validate_key(&self) -> Result<()> {
        let _: ApiResponse<Vec<CfGame>> = self
            .api_get_json("/v1/games", &[("pageSize", "1".to_owned())])
            .await?;
        Ok(())
    }

    /// Dynamically resolves Hytale's `gameId` via `GET /v1/games`.
    pub async fn discover_hytale_game_id(&self) -> Result<u64> {
        let mut index = 0u32;
        let page_size = 50u32;
        for _ in 0..20 {
            let page: ApiPagedResponse<CfGame> = self
                .api_get_json(
                    "/v1/games",
                    &[
                        ("index", index.to_string()),
                        ("pageSize", page_size.to_string()),
                    ],
                )
                .await?;
            if let Some(game) = page.data.iter().find(|g| {
                g.slug.eq_ignore_ascii_case("hytale") || g.name.eq_ignore_ascii_case("hytale")
            }) {
                return Ok(game.id);
            }
            if page.data.len() < page_size as usize {
                break;
            }
            index += page_size;
        }
        Err(HyxiumError::CurseForgeApi(
            "Could not find Hytale in CurseForge /v1/games.".to_owned(),
        ))
    }

    /// Lists CurseForge categories & classes for `game_id`.
    pub async fn list_categories(&self, game_id: u64) -> Result<Vec<CfCategory>> {
        let resp: ApiResponse<Vec<CfCategory>> = self
            .api_get_json("/v1/categories", &[("gameId", game_id.to_string())])
            .await?;
        Ok(resp.data)
    }

    /// Lists available game versions for `game_id` via `GET /v1/games/{gameId}/versions`.
    pub async fn list_game_versions(&self, game_id: u64) -> Result<Vec<String>> {
        let resp: ApiResponse<Vec<CfGameVersionGroup>> = self
            .api_get_json(&format!("/v1/games/{game_id}/versions"), &[])
            .await?;
        let mut versions = Vec::new();
        for group in resp.data {
            for v in group.versions {
                let trimmed = v.trim();
                if !trimmed.is_empty()
                    && !versions.iter().any(|existing: &String| existing == trimmed)
                {
                    versions.push(trimmed.to_owned());
                }
            }
        }
        Ok(versions)
    }

    /// Searches mods on CurseForge for `query`.
    pub async fn search_mods(&self, query: &CfSearchQuery) -> Result<CfSearchResult> {
        let page_size = if query.page_size == 0 {
            20
        } else {
            query.page_size.min(50)
        };
        let mut params = vec![
            ("gameId", query.game_id.to_string()),
            ("sortField", (query.sort_field as u32).to_string()),
            ("sortOrder", "desc".to_owned()),
            ("index", query.index.to_string()),
            ("pageSize", page_size.to_string()),
        ];
        if !query.search_filter.trim().is_empty() {
            params.push(("searchFilter", query.search_filter.trim().to_owned()));
        }
        if let Some(ref game_version) = query.game_version
            && !game_version.trim().is_empty()
        {
            params.push(("gameVersion", game_version.trim().to_owned()));
        }
        if let Some(class_id) = query.class_id {
            params.push(("classId", class_id.to_string()));
        }
        if let Some(cat_id) = query.category_id {
            params.push(("categoryId", cat_id.to_string()));
        }

        let resp: ApiPagedResponse<CfMod> = self.api_get_json("/v1/mods/search", &params).await?;
        Ok(CfSearchResult {
            mods: resp.data,
            pagination: resp.pagination,
        })
    }

    /// Fetches full details for a single mod by CurseForge project ID.
    pub async fn get_mod(&self, mod_id: u64) -> Result<CfMod> {
        let resp: ApiResponse<CfMod> = self
            .api_get_json(&format!("/v1/mods/{mod_id}"), &[])
            .await?;
        Ok(resp.data)
    }

    /// Fetches a mod's HTML description and converts it to plain formatted text (never saved to disk).
    pub async fn get_mod_description_text(&self, mod_id: u64) -> Result<String> {
        let resp: ApiResponse<String> = self
            .api_get_json(&format!("/v1/mods/{mod_id}/description"), &[])
            .await?;
        let plain = html2text::from_read(resp.data.as_bytes(), 84).unwrap_or(resp.data);
        Ok(plain)
    }

    /// Fetches available files for a mod.
    pub async fn get_mod_files(&self, mod_id: u64) -> Result<Vec<CfModFile>> {
        let resp: ApiPagedResponse<CfModFile> = self
            .api_get_json(
                &format!("/v1/mods/{mod_id}/files"),
                &[("pageSize", "50".to_owned())],
            )
            .await?;
        Ok(resp.data)
    }

    /// Fetches metadata for a specific file ID on a mod.
    pub async fn get_file(&self, mod_id: u64, file_id: u64) -> Result<CfModFile> {
        let resp: ApiResponse<CfModFile> = self
            .api_get_json(&format!("/v1/mods/{mod_id}/files/{file_id}"), &[])
            .await?;
        Ok(resp.data)
    }

    /// Fetches an icon into memory ONLY (never written to disk, never sends `x-api-key`).
    pub async fn fetch_icon_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let parsed = self.validate_download_url(url)?;
        let resp = self
            .download_client
            .get(parsed)
            .send()
            .await
            .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?;
        if !resp.status().is_success() {
            return Err(HyxiumError::CurseForgeApi(format!(
                "Icon fetch failed with HTTP {}",
                resp.status().as_u16()
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?;
        if bytes.len() > MAX_ICON_BYTES {
            return Err(HyxiumError::CurseForgeApi(
                "Mod icon exceeded 2 MiB size limit.".to_owned(),
            ));
        }
        Ok(bytes.to_vec())
    }

    /// Downloads a CurseForge mod file to `mods_dir`, verifies its SHA-1/MD5 hash, and moves it
    /// into place atomically. Never sends `x-api-key` to CDN URLs.
    pub async fn download_and_verify_file(
        &self,
        file: &CfModFile,
        mods_dir: &Path,
    ) -> Result<PathBuf> {
        let Some(ref raw_url) = file.download_url else {
            return Err(HyxiumError::CurseForgeApi(format!(
                "'{}' does not provide a third-party download URL.",
                file.file_name
            )));
        };
        let safe_name = sanitize_download_filename(&file.file_name)?;
        let parsed = self.validate_download_url(raw_url)?;

        fs::create_dir_all(mods_dir).map_err(|source| HyxiumError::Io {
            context: format!("Creating mods directory {}", redact_home_path(mods_dir)),
            source,
        })?;

        let mut resp = self
            .download_client
            .get(parsed)
            .send()
            .await
            .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?;
        if !resp.status().is_success() {
            return Err(HyxiumError::CurseForgeApi(format!(
                "Download failed for '{}' with HTTP {}",
                safe_name,
                resp.status().as_u16()
            )));
        }

        let tmp_path = mods_dir.join(format!(".{safe_name}.download.tmp"));
        let mut out_file = File::create(&tmp_path).map_err(|source| HyxiumError::Io {
            context: format!(
                "Creating temp download file {}",
                redact_home_path(&tmp_path)
            ),
            source,
        })?;

        let mut sha1_hasher = Sha1::new();
        let mut md5_hasher = Md5::new();
        let mut total_bytes = 0u64;

        let write_result: Result<()> = async {
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|err| HyxiumError::CurseForgeOffline(sanitize_network_error(&err)))?
            {
                total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                if total_bytes > MAX_MOD_FILE_BYTES {
                    return Err(HyxiumError::CurseForgeApi(format!(
                        "Mod file '{safe_name}' exceeded 512 MiB safety limit."
                    )));
                }
                sha1_hasher.update(&chunk);
                md5_hasher.update(&chunk);
                out_file
                    .write_all(&chunk)
                    .map_err(|source| HyxiumError::Io {
                        context: format!("Writing temp download {}", redact_home_path(&tmp_path)),
                        source,
                    })?;
            }
            out_file.flush().map_err(|source| HyxiumError::Io {
                context: format!("Flushing temp download {}", redact_home_path(&tmp_path)),
                source,
            })?;
            Ok(())
        }
        .await;

        drop(out_file);
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        let actual_sha1 = bytes_to_hex(&sha1_hasher.finalize());
        let actual_md5 = bytes_to_hex(&md5_hasher.finalize());

        if let Some(expected_sha1) = file.sha1_hex()
            && !actual_sha1.eq_ignore_ascii_case(expected_sha1)
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(HyxiumError::HashMismatch {
                file: safe_name,
                expected: expected_sha1.to_owned(),
                actual: actual_sha1,
            });
        }
        if let Some(expected_md5) = file.md5_hex()
            && !actual_md5.eq_ignore_ascii_case(expected_md5)
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(HyxiumError::HashMismatch {
                file: safe_name,
                expected: expected_md5.to_owned(),
                actual: actual_md5,
            });
        }

        let final_path = mods_dir.join(&safe_name);
        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            if final_path.exists() {
                let _ = fs::remove_file(&final_path);
                fs::rename(&tmp_path, &final_path).map_err(|source| {
                    let _ = fs::remove_file(&tmp_path);
                    HyxiumError::Io {
                        context: format!("Finalizing mod file {}", redact_home_path(&final_path)),
                        source,
                    }
                })?;
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(HyxiumError::Io {
                    context: format!("Finalizing mod file {}", redact_home_path(&final_path)),
                    source: err,
                });
            }
        }

        Ok(final_path)
    }
}

pub(crate) fn sanitize_download_filename(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let candidate = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if candidate.is_empty()
        || candidate.contains("..")
        || candidate.contains('/')
        || candidate.contains('\\')
        || candidate.starts_with('.')
    {
        return Err(HyxiumError::InvalidModFile {
            file: raw.to_owned(),
            reason: "Unsafe filename returned by remote source.".to_owned(),
        });
    }
    let lower = candidate.to_ascii_lowercase();
    if !lower.ends_with(".jar") && !lower.ends_with(".zip") {
        return Err(HyxiumError::InvalidModFile {
            file: candidate.to_owned(),
            reason: "Only .jar and .zip mod files are allowed.".to_owned(),
        });
    }
    Ok(candidate.to_owned())
}

pub(crate) fn compute_file_md5(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|source| HyxiumError::Io {
        context: format!("Opening {} for MD5 hash", redact_home_path(path)),
        source,
    })?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).map_err(|source| HyxiumError::Io {
            context: format!("Hashing {}", redact_home_path(path)),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

pub(crate) fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sanitize_network_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "Request timed out.".to_owned()
    } else if err.is_connect() {
        "Could not connect to server (check your internet connection).".to_owned()
    } else {
        "Network request failed.".to_owned()
    }
}
