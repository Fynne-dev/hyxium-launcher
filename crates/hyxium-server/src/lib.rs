//! Hyxium Share Server library (Axum HTTP API + SQLite + strict zip validation).
//!
//! Privacy & security guarantees:
//! - Accepts ONLY `modpack.json`, optional validated icon, and allowlisted UTF-8 text configs.
//! - Rejects `.jar`, executables, nested archives, worlds, and login/token files.
//! - Stores ONLY peppered SHA-256 hashes of owner keys.
//! - Never logs IP addresses (used only in transient in-memory rate-limit buckets).
//! - Never accepts, stores, or proxies CurseForge API keys.

pub mod config;
pub mod db;
pub mod ratelimit;
pub mod validation;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::config::ServerConfig;
use crate::db::{
    NewPackRecord, OwnerAuthError, PackMetaRow, ShareDb, constant_time_eq, normalize_share_code,
};
use crate::ratelimit::{InMemoryRateLimiter, RateBucket};
use crate::validation::{MAX_SERVER_ZIP_BYTES, validate_share_zip};

pub const OWNER_KEY_HEADER: &str = "x-hyxium-owner-key";

/// Shared application state for all Axum handlers.
pub struct AppState {
    pub config: ServerConfig,
    pub db: ShareDb,
    pub limiter: InMemoryRateLimiter,
}

impl AppState {
    pub fn new(config: ServerConfig, db: ShareDb) -> Self {
        Self {
            config,
            db,
            limiter: InMemoryRateLimiter::new(120, 20),
        }
    }

    pub fn new_with_limits(
        config: ServerConfig,
        db: ShareDb,
        read_per_min: usize,
        write_per_min: usize,
    ) -> Self {
        Self {
            config,
            db,
            limiter: InMemoryRateLimiter::new(read_per_min, write_per_min),
        }
    }
}

/// Builds the complete `hyxium-server` Axum router.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/v1/packs", post(create_pack_handler))
        .route(
            "/v1/packs/{code}",
            get(get_pack_handler)
                .put(update_pack_handler)
                .delete(delete_pack_handler),
        )
        .route("/v1/packs/{code}/download", get(download_pack_handler))
        .route("/v1/packs/{code}/icon", get(get_pack_icon_handler))
        .route("/v1/packs/{code}/report", post(report_pack_handler))
        .route("/v1/public/packs", get(list_public_packs_handler))
        .route("/v1/admin/packs/{code}", delete(admin_remove_pack_handler))
        .layer(DefaultBodyLimit::max(MAX_SERVER_ZIP_BYTES + 64 * 1024))
        .with_state(state)
}

#[derive(Debug, Deserialize, Default)]
struct CreatePackQuery {
    #[serde(default)]
    keep: bool,
    #[serde(default)]
    public: bool,
}

#[derive(Debug, Deserialize, Default)]
struct UpdatePackQuery {
    #[serde(default)]
    keep: bool,
    #[serde(default)]
    public: bool,
}

#[derive(Debug, Deserialize, Default)]
struct PublicListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    game_version: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ReportPayload {
    reason: String,
}

#[derive(Debug, Serialize)]
struct CreatePackResponse {
    #[serde(flatten)]
    pack: PackMetaRow,
    owner_key: String,
}

#[derive(Debug, Serialize)]
struct PublicListResponse {
    packs: Vec<PackMetaRow>,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Debug, Serialize)]
struct OkBody {
    status: &'static str,
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

fn rate_limited_response(retry_after_secs: u64) -> Response {
    let mut resp = json_error(
        StatusCode::TOO_MANY_REQUESTS,
        format!("Rate limit exceeded. Retry after {retry_after_secs}s."),
    );
    if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
}

fn extract_rate_limit_ip(addr: &SocketAddr, headers: &HeaderMap, trust_proxy: bool) -> IpAddr {
    if trust_proxy
        && let Some(val) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = val.split(',').next()
        && let Ok(parsed) = first.trim().parse::<IpAddr>()
    {
        return parsed;
    }
    addr.ip()
}

async fn health_handler() -> impl IntoResponse {
    Json(OkBody { status: "ok" })
}

async fn create_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<CreatePackQuery>,
    body: Bytes,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Write) {
        return rate_limited_response(retry);
    }

    let validated = match validate_share_zip(&body) {
        Ok(v) => v,
        Err(reason) => return json_error(StatusCode::BAD_REQUEST, reason),
    };

    let m = &validated.manifest;
    let rec = NewPackRecord {
        pack_id: &m.pack_id,
        name: &m.name,
        version: &m.version,
        author: &m.author,
        description: &m.description,
        changelog: &m.changelog,
        game_version: m.game_version.as_deref(),
        mod_count: m.curseforge_mods.len() as u64,
        keep: query.keep,
        is_public: query.public,
        zip_blob: &body,
        icon_blob: validated.icon_bytes.as_deref(),
        icon_mime: validated.icon_mime.as_deref(),
    };

    match state
        .db
        .insert_pack(&rec, state.config.owner_key_pepper_str())
    {
        Ok((pack, owner_key)) => {
            // Log ONLY non-sensitive metadata (NEVER log IP addresses or owner keys!).
            info!(
                code = %pack.code,
                version = %pack.version,
                public = pack.is_public,
                keep = pack.keep,
                "Stored new shared modpack"
            );
            (
                StatusCode::CREATED,
                Json(CreatePackResponse { pack, owner_key }),
            )
                .into_response()
        }
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn get_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Read) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    match state.db.get_pack_meta(&code) {
        Ok(Some(meta)) => Json(meta).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Share code not found or expired."),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn download_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Read) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    match state.db.get_pack_zip_and_bump_downloads(&code) {
        Ok(Some(blob)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/zip"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            blob,
        )
            .into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Share code not found or expired."),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn get_pack_icon_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Read) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    match state.db.get_pack_icon(&code) {
        Ok(Some((blob, mime))) => {
            let mut resp = (StatusCode::OK, blob).into_response();
            if let Ok(val) = HeaderValue::from_str(&mime) {
                resp.headers_mut().insert(header::CONTENT_TYPE, val);
            }
            resp.headers_mut().insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            resp
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Pack icon not found."),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn update_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
    Query(query): Query<UpdatePackQuery>,
    body: Bytes,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Write) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let Some(owner_key) = headers
        .get(OWNER_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Missing X-Hyxium-Owner-Key header.",
        );
    };

    let validated = match validate_share_zip(&body) {
        Ok(v) => v,
        Err(reason) => return json_error(StatusCode::BAD_REQUEST, reason),
    };

    let m = &validated.manifest;
    let rec = NewPackRecord {
        pack_id: &m.pack_id,
        name: &m.name,
        version: &m.version,
        author: &m.author,
        description: &m.description,
        changelog: &m.changelog,
        game_version: m.game_version.as_deref(),
        mod_count: m.curseforge_mods.len() as u64,
        keep: query.keep,
        is_public: query.public,
        zip_blob: &body,
        icon_blob: validated.icon_bytes.as_deref(),
        icon_mime: validated.icon_mime.as_deref(),
    };

    match state
        .db
        .update_pack_as_owner(&code, owner_key, state.config.owner_key_pepper_str(), &rec)
    {
        Ok(Some(meta)) => {
            info!(code = %meta.code, version = %meta.version, "Updated shared modpack");
            Json(meta).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Share code not found or expired."),
        Err(OwnerAuthError::Unauthorized) => {
            json_error(StatusCode::FORBIDDEN, "Invalid owner key for this pack.")
        }
        Err(OwnerAuthError::Internal(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn delete_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Write) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let Some(owner_key) = headers
        .get(OWNER_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Missing X-Hyxium-Owner-Key header.",
        );
    };

    match state
        .db
        .delete_pack_as_owner(&code, owner_key, state.config.owner_key_pepper_str())
    {
        Ok(true) => {
            info!(code = %code, "Owner deleted shared modpack");
            Json(OkBody { status: "deleted" }).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "Share code not found."),
        Err(OwnerAuthError::Unauthorized) => {
            json_error(StatusCode::FORBIDDEN, "Invalid owner key for this pack.")
        }
        Err(OwnerAuthError::Internal(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn report_pack_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
    Json(payload): Json<ReportPayload>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Write) {
        return rate_limited_response(retry);
    }
    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let reason = payload.reason.trim();
    if reason.is_empty() || reason.len() > 500 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Report reason must be between 1 and 500 characters.",
        );
    }
    match state.db.add_report(&code, reason) {
        Ok(true) => {
            info!(code = %code, "Recorded abuse report");
            (StatusCode::CREATED, Json(OkBody { status: "reported" })).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "Share code not found or expired."),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn list_public_packs_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<PublicListQuery>,
) -> Response {
    let ip = extract_rate_limit_ip(&addr, &headers, state.config.trust_proxy_headers);
    if let Err(retry) = state.limiter.check(ip, RateBucket::Read) {
        return rate_limited_response(retry);
    }
    let sort_by_downloads = query.sort.as_deref() == Some("downloads");
    let limit = query.limit.unwrap_or(20);
    let offset = query.offset.unwrap_or(0);
    match state.db.list_public_packs(
        query.q.as_deref(),
        query.game_version.as_deref(),
        sort_by_downloads,
        limit,
        offset,
    ) {
        Ok(packs) => Json(PublicListResponse { packs }).into_response(),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn admin_remove_pack_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> Response {
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
    else {
        return json_error(StatusCode::UNAUTHORIZED, "Missing Bearer admin token.");
    };

    if !constant_time_eq(auth.as_bytes(), state.config.admin_token_bytes()) {
        return json_error(StatusCode::FORBIDDEN, "Invalid admin token.");
    }

    let code = match normalize_share_code(&raw_code) {
        Ok(c) => c,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    match state.db.admin_remove_pack(&code) {
        Ok(true) => {
            info!(code = %code, "Admin removed shared modpack");
            Json(OkBody { status: "removed" }).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "Share code not found."),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::net::SocketAddr;
    use std::sync::Arc;

    use secrecy::SecretString;
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use crate::config::ServerConfig;
    use crate::db::{SHARE_CODE_ALPHABET, ShareDb};
    use crate::validation::validate_share_zip;
    use crate::{AppState, OWNER_KEY_HEADER, build_router};

    const FAKE_ADMIN: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4";
    const FAKE_PEPPER: &str = "f0e1d2c3b4a5f0e1d2c3b4a5f0e1d2c3f0e1d2c3b4a5f0e1d2c3b4a5f0e1d2c3";

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in entries {
                if w.start_file(*name, opts).is_ok() {
                    let _ = w.write_all(data);
                }
            }
            let _ = w.finish();
        }
        cursor.into_inner()
    }

    fn valid_manifest_json(version: &str) -> Vec<u8> {
        format!(
            r#"{{
                "format_version": 1,
                "pack_id": "test-pack-1",
                "name": "Test Shared Pack",
                "version": "{version}",
                "author": "Tester",
                "description": "Config-only shared pack",
                "changelog": "Release {version}",
                "game_version": "2026.10.30",
                "curseforge_mods": [
                    {{"project_id": 100, "file_id": 1001, "file_name": "Core-1.0.jar", "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "required": true}}
                ],
                "bundled_local_mods": [],
                "overrides_dir": "overrides"
            }}"#
        )
        .into_bytes()
    }

    #[test]
    fn config_refuses_missing_short_or_example_secrets() {
        assert!(ServerConfig::validate_secret_value("HYXIUM_ADMIN_TOKEN", "").is_err());
        assert!(ServerConfig::validate_secret_value("HYXIUM_ADMIN_TOKEN", "short").is_err());
        assert!(
            ServerConfig::validate_secret_value(
                "HYXIUM_ADMIN_TOKEN",
                "CHANGE_ME_REPLACE_WITH_64_HEX_CHARS"
            )
            .is_err()
        );
        assert!(ServerConfig::validate_secret_value("HYXIUM_ADMIN_TOKEN", FAKE_ADMIN).is_ok());
    }

    #[test]
    fn validation_rejects_jars_exes_worlds_and_nested_archives() {
        // Valid pack passes
        let good = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/mod.json", br#"{"enabled": true}"#),
        ]);
        assert!(validate_share_zip(&good).is_ok());

        // Rejects .jar inside overrides/Mods/
        let with_jar = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Mods/evil.jar", b"PK\x03\x04fake"),
        ]);
        assert!(validate_share_zip(&with_jar).is_err());

        // Rejects executables (.exe)
        let with_exe = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/run.exe", b"MZfake"),
        ]);
        assert!(validate_share_zip(&with_exe).is_err());

        // Rejects nested .zip
        let with_nested_zip = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/nested.zip", b"PK\x03\x04"),
        ]);
        assert!(validate_share_zip(&with_nested_zip).is_err());

        // Rejects worlds (Saves/)
        let with_world = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Saves/MyWorld/config.json", b"{}"),
        ]);
        assert!(validate_share_zip(&with_world).is_err());

        // Rejects non-empty bundled_local_mods in manifest
        let with_bundled_manifest = make_zip(&[(
            "modpack.json",
            br#"{"format_version":1,"pack_id":"p","name":"Bad","version":"1.0","bundled_local_mods":[{"file_name":"x.jar","sha1":"aa","required":true}]}"#,
        )]);
        assert!(validate_share_zip(&with_bundled_manifest).is_err());
    }

    #[tokio::test]
    async fn full_server_lifecycle_owner_auth_rate_limit_report_and_admin_remove() {
        let Ok(tmp) = TempDir::new() else {
            panic!("tempdir");
        };
        let db_path = tmp.path().join("test.db");
        let Ok(db) = ShareDb::open(&db_path) else {
            panic!("db open");
        };
        let cfg = ServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            db_path,
            admin_token: SecretString::from(FAKE_ADMIN.to_owned()),
            owner_key_pepper: SecretString::from(FAKE_PEPPER.to_owned()),
            trust_proxy_headers: false,
        };
        let state = Arc::new(AppState::new_with_limits(cfg, db, 50, 10));
        let app = build_router(Arc::clone(&state));

        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("bind");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("addr");
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. Upload valid pack (7-day expiry, keep=false)
        let zip_v1 = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/gameplay.json", br#"{"hard": true}"#),
        ]);
        let Ok(resp) = client
            .post(format!("{base}/v1/packs?keep=false&public=false"))
            .body(zip_v1.clone())
            .send()
            .await
        else {
            panic!("upload request");
        };
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
        let Ok(created) = resp.json::<serde_json::Value>().await else {
            panic!("json");
        };
        let code = created["code"].as_str().unwrap_or("").to_owned();
        let owner_key = created["owner_key"].as_str().unwrap_or("").to_owned();

        assert_eq!(code.len(), 8);
        assert!(code.bytes().all(|b| SHARE_CODE_ALPHABET.contains(&b)));
        assert!(created["expires_at"].as_i64().is_some());
        assert!(!owner_key.is_empty());

        // 2. Fetch metadata & download zip
        let Ok(meta_resp) = client.get(format!("{base}/v1/packs/{code}")).send().await else {
            panic!("meta");
        };
        assert_eq!(meta_resp.status(), reqwest::StatusCode::OK);

        let Ok(dl_resp) = client
            .get(format!("{base}/v1/packs/{code}/download"))
            .send()
            .await
        else {
            panic!("dl");
        };
        assert_eq!(dl_resp.status(), reqwest::StatusCode::OK);
        let Ok(dl_bytes) = dl_resp.bytes().await else {
            panic!("dl bytes");
        };
        assert_eq!(dl_bytes.as_ref(), zip_v1.as_slice());

        // 3. Wrong owner key must be rejected (403)
        let zip_v2 = make_zip(&[
            ("modpack.json", &valid_manifest_json("2.0.0")),
            ("overrides/Config/gameplay.json", br#"{"hard": false}"#),
        ]);
        let Ok(bad_upd) = client
            .put(format!("{base}/v1/packs/{code}?keep=true&public=true"))
            .header(OWNER_KEY_HEADER, "wrong-owner-key")
            .body(zip_v2.clone())
            .send()
            .await
        else {
            panic!("bad upd");
        };
        assert_eq!(bad_upd.status(), reqwest::StatusCode::FORBIDDEN);

        // 4. Correct owner key updates to v2 and publishes
        let Ok(good_upd) = client
            .put(format!("{base}/v1/packs/{code}?keep=true&public=true"))
            .header(OWNER_KEY_HEADER, &owner_key)
            .body(zip_v2)
            .send()
            .await
        else {
            panic!("good upd");
        };
        assert_eq!(good_upd.status(), reqwest::StatusCode::OK);
        let Ok(updated_json) = good_upd.json::<serde_json::Value>().await else {
            panic!("upd json");
        };
        assert_eq!(updated_json["version"].as_str(), Some("2.0.0"));
        assert_eq!(updated_json["is_public"].as_bool(), Some(true));
        assert!(updated_json["expires_at"].is_null());

        // 5. Report pack
        let Ok(rep_resp) = client
            .post(format!("{base}/v1/packs/{code}/report"))
            .json(&serde_json::json!({ "reason": "Spam test report" }))
            .send()
            .await
        else {
            panic!("report");
        };
        assert_eq!(rep_resp.status(), reqwest::StatusCode::CREATED);
        assert_eq!(state.db.list_reports().map(|r| r.len()).unwrap_or(0), 1);

        // 6. Admin token removal
        let Ok(bad_admin) = client
            .delete(format!("{base}/v1/admin/packs/{code}"))
            .header("Authorization", "Bearer wrong-token")
            .send()
            .await
        else {
            panic!("bad admin");
        };
        assert_eq!(bad_admin.status(), reqwest::StatusCode::FORBIDDEN);

        let Ok(ok_admin) = client
            .delete(format!("{base}/v1/admin/packs/{code}"))
            .header("Authorization", format!("Bearer {FAKE_ADMIN}"))
            .send()
            .await
        else {
            panic!("ok admin");
        };
        assert_eq!(ok_admin.status(), reqwest::StatusCode::OK);

        // Gone after admin remove
        let Ok(after_rm) = client.get(format!("{base}/v1/packs/{code}")).send().await else {
            panic!("after rm");
        };
        assert_eq!(after_rm.status(), reqwest::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn share_client_end_to_end_and_rate_limiting() {
        let Ok(tmp) = TempDir::new() else {
            panic!("tempdir");
        };
        let db_path = tmp.path().join("client_e2e.db");
        let Ok(db) = ShareDb::open(&db_path) else {
            panic!("db");
        };
        let cfg = ServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            db_path,
            admin_token: SecretString::from(FAKE_ADMIN.to_owned()),
            owner_key_pepper: SecretString::from(FAKE_PEPPER.to_owned()),
            trust_proxy_headers: false,
        };
        // Low write limit (2/min) to prove rate limiting enforces 429 cleanly.
        let state = Arc::new(AppState::new_with_limits(cfg, db, 50, 2));
        let app = build_router(Arc::clone(&state));

        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("bind");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("addr");
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let Ok(share_client) = hyxium_core::ShareClient::new(&format!("http://{addr}")) else {
            panic!("share client");
        };

        let zip_bytes = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/mod.json", br#"{"ok": true}"#),
        ]);

        // Upload via ShareClient (keep = true)
        let Ok(created) = share_client
            .upload_pack(zip_bytes.clone(), true, false)
            .await
        else {
            panic!("upload via client");
        };
        assert_eq!(created.pack.code.len(), 8);
        assert!(created.pack.expires_at.is_none());

        // Store owner key in MemorySecretStore and read back
        let store = hyxium_core::MemorySecretStore::new();
        assert!(
            hyxium_core::save_pack_owner_key(&store, &created.pack.code, created.owner_key).is_ok()
        );
        let stored_key = hyxium_core::get_pack_owner_key(&store, &created.pack.code)
            .ok()
            .flatten();
        assert!(stored_key.is_some());

        // Download & preview via hyxium-core untrusted previewer
        let dl_path = tmp.path().join("downloaded.zip");
        assert!(
            share_client
                .download_pack_zip(&created.pack.code, &dl_path)
                .await
                .is_ok()
        );
        let Ok(preview) = hyxium_core::preview_modpack_zip(&dl_path, false) else {
            panic!("preview");
        };
        assert_eq!(preview.manifest.name, "Test Shared Pack");

        // Second write succeeds, third write hits 429 rate limit!
        assert!(
            share_client
                .upload_pack(zip_bytes.clone(), false, false)
                .await
                .is_ok()
        );
        let limited = share_client.upload_pack(zip_bytes, false, false).await;
        assert!(limited.is_err());
        if let Err(err) = limited {
            assert!(err.to_string().contains("429"));
        }
    }

    #[tokio::test]
    async fn public_browser_publish_update_diff_and_report_flow() {
        let Ok(tmp) = TempDir::new() else {
            panic!("tempdir");
        };
        let db_path = tmp.path().join("public_e2e.db");
        let Ok(db) = ShareDb::open(&db_path) else {
            panic!("db");
        };
        let cfg = ServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            db_path,
            admin_token: SecretString::from(FAKE_ADMIN.to_owned()),
            owner_key_pepper: SecretString::from(FAKE_PEPPER.to_owned()),
            trust_proxy_headers: false,
        };
        let state = Arc::new(AppState::new_with_limits(cfg, db, 100, 30));
        let app = build_router(Arc::clone(&state));

        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("bind");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("addr");
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let Ok(share_client) = hyxium_core::ShareClient::new(&format!("http://{addr}")) else {
            panic!("share client");
        };

        // 1. Creator publishes v1 publicly (with an unlisted pack alongside to prove public filter!)
        let v1_zip = make_zip(&[
            ("modpack.json", &valid_manifest_json("1.0.0")),
            ("overrides/Config/mod.json", br#"{"mode": "v1"}"#),
        ]);
        let Ok(unlisted) = share_client.upload_pack(v1_zip.clone(), false, false).await else {
            panic!("unlisted");
        };
        let Ok(published) = share_client.upload_pack(v1_zip, true, true).await else {
            panic!("publish v1");
        };
        let code = published.pack.code.clone();
        assert!(published.pack.is_public);
        assert!(published.pack.expires_at.is_none());

        // 2. Public browser lists ONLY the public pack (never the unlisted share code!)
        let Ok(public_list) = share_client
            .list_public_packs(Some("Test Shared"), Some("2026.10.30"), false, 20, 0)
            .await
        else {
            panic!("list public");
        };
        assert_eq!(public_list.len(), 1);
        assert_eq!(public_list[0].code, code);
        assert_ne!(public_list[0].code, unlisted.pack.code);

        // 3. Creator publishes v2 using owner key stored in keyring
        let store = hyxium_core::MemorySecretStore::new();
        assert!(hyxium_core::save_pack_owner_key(&store, &code, published.owner_key).is_ok());
        let Some(owner_key) = hyxium_core::get_pack_owner_key(&store, &code)
            .ok()
            .flatten()
        else {
            panic!("owner key missing");
        };

        let v2_zip = make_zip(&[
            ("modpack.json", &valid_manifest_json("2.0.0")),
            ("overrides/Config/mod.json", br#"{"mode": "v2"}"#),
        ]);
        let Ok(updated) = share_client
            .update_pack(&code, &owner_key, v2_zip, true, true)
            .await
        else {
            panic!("update v2");
        };
        assert_eq!(updated.version, "2.0.0");

        // 4. Player checks for updates via get_pack_info and sees v2.0.0 != v1.0.0
        let Ok(remote_info) = share_client.get_pack_info(&code).await else {
            panic!("remote info");
        };
        assert_eq!(remote_info.version, "2.0.0");

        // 5. Player submits an anonymous report, operator dismisses false-alarm report (pack stays!)
        assert!(
            share_client
                .report_pack(&code, "Suspicious config test")
                .await
                .is_ok()
        );
        let reports = state.db.list_reports().unwrap_or_default();
        assert_eq!(reports.len(), 1);
        assert_eq!(state.db.dismiss_report(reports[0].id).ok(), Some(true));
        assert!(state.db.list_reports().unwrap_or_default().is_empty());
        assert!(share_client.get_pack_info(&code).await.is_ok());

        // 6. Creator deletes published pack using owner key -> gone from public browser!
        assert!(share_client.delete_pack(&code, &owner_key).await.is_ok());
        let Ok(after_del) = share_client
            .list_public_packs(None, None, false, 20, 0)
            .await
        else {
            panic!("list after delete");
        };
        assert!(after_del.is_empty());
    }
}
