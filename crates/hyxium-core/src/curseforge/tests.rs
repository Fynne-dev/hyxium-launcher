use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::curseforge::install::{
    CfLinksStore, ManualDownloadItem, apply_mod_updates, check_instance_updates,
    install_mod_with_dependencies,
};
use crate::curseforge::manual::scan_folder_for_manual_matches;
use crate::curseforge::{CfSearchQuery, CurseForgeClient, bytes_to_hex};
use crate::error::{HyxiumError, Result};
use crate::platform::PlatformOps;

const FAKE_TEST_KEY: &str = "fake-unit-test-curseforge-key";

type RouteHandler = Arc<
    dyn Fn(&str, &HashMap<String, String>) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync,
>;

async fn spawn_mock_http_server(handler: RouteHandler) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|source| HyxiumError::Io {
            context: "bind mock server".into(),
            source,
        })?;
    let addr = listener.local_addr().map_err(|source| HyxiumError::Io {
        context: "mock server addr".into(),
        source,
    })?;

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req_text.lines();
                let first = lines.next().unwrap_or("");
                let target_path = first.split_whitespace().nth(1).unwrap_or("/");

                let mut headers = HashMap::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }

                let (status, resp_headers, body) = h(target_path, &headers);
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let mut head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in resp_headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");

                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    Ok(format!("http://{addr}"))
}

fn json_ok(body: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    (
        200,
        vec![("Content-Type".into(), "application/json".into())],
        body.as_bytes().to_vec(),
    )
}

fn sha1_of(bytes: &[u8]) -> String {
    bytes_to_hex(&Sha1::digest(bytes))
}

#[derive(Default)]
struct DummyTrashPlatform {
    trashed: Mutex<Vec<PathBuf>>,
}

impl PlatformOps for DummyTrashPlatform {
    fn create_dir_link(&self, _link: &Path, _target: &Path) -> Result<()> {
        Ok(())
    }
    fn remove_dir_link(&self, _link: &Path) -> Result<()> {
        Ok(())
    }
    fn is_dir_link(&self, _path: &Path) -> Result<bool> {
        Ok(false)
    }
    fn read_dir_link_target(&self, _path: &Path) -> Result<PathBuf> {
        Ok(PathBuf::new())
    }
    fn is_hytale_running(&self) -> Result<Option<String>> {
        Ok(None)
    }
    fn move_to_trash(&self, path: &Path) -> Result<()> {
        if let Ok(mut guard) = self.trashed.lock() {
            guard.push(path.to_path_buf());
        }
        if path.is_file() {
            fs::remove_file(path).map_err(|source| HyxiumError::Io {
                context: "remove test file".into(),
                source,
            })?;
        }
        Ok(())
    }
    fn default_hytale_user_data_dir(&self) -> Option<PathBuf> {
        None
    }
    fn detect_official_launcher(&self) -> Option<PathBuf> {
        None
    }
    fn launch_official_launcher(&self, _launcher_path: &Path) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn rejects_bad_key_and_handles_rate_limit() -> Result<()> {
    let base_url = spawn_mock_http_server(Arc::new(|path, headers| {
        if path.starts_with("/v1/games") {
            let key = headers.get("x-api-key").map(String::as_str);
            if key == Some("rate-limited-key") {
                return (
                    429,
                    vec![("Retry-After".into(), "42".into())],
                    b"rate limited".to_vec(),
                );
            }
            if key != Some(FAKE_TEST_KEY) {
                return (403, vec![], b"forbidden".to_vec());
            }
            return json_ok(
                r#"{"data":[{"id":70216,"name":"Hytale","slug":"hytale"}],"pagination":{"index":0,"pageSize":50,"resultCount":1,"totalCount":1}}"#,
            );
        }
        (404, vec![], b"not found".to_vec())
    }))
    .await?;

    let bad = CurseForgeClient::new_for_test(
        base_url.clone(),
        SecretString::from("wrong-key".to_owned()),
    )?;
    let err = bad.validate_key().await;
    assert!(matches!(err, Err(HyxiumError::CurseForgeKeyRejected)));
    if let Err(e) = err {
        assert!(!e.to_string().contains("wrong-key"));
    }

    let limited = CurseForgeClient::new_for_test(
        base_url.clone(),
        SecretString::from("rate-limited-key".to_owned()),
    )?;
    assert!(matches!(
        limited.validate_key().await,
        Err(HyxiumError::CurseForgeRateLimited {
            retry_after_secs: 42
        })
    ));

    let good =
        CurseForgeClient::new_for_test(base_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;
    good.validate_key().await?;
    assert_eq!(good.discover_hytale_game_id().await?, 70216);
    Ok(())
}

#[tokio::test]
async fn drops_api_key_header_on_cross_host_redirect() -> Result<()> {
    let saw_key_on_other_host = Arc::new(Mutex::new(false));
    let saw_clone = Arc::clone(&saw_key_on_other_host);

    // Server 2 (different port/origin): must NEVER receive `x-api-key`!
    let other_server_url = spawn_mock_http_server(Arc::new(move |_path, headers| {
        if headers.contains_key("x-api-key")
            && let Ok(mut g) = saw_clone.lock()
        {
            *g = true;
        }
        json_ok(r#"{"data":[]}"#)
    }))
    .await?;

    // Server 1 redirects /v1/games to Server 2.
    let primary_url = spawn_mock_http_server(Arc::new(move |_path, _headers| {
        (
            302,
            vec![("Location".into(), format!("{other_server_url}/redirected"))],
            Vec::new(),
        )
    }))
    .await?;

    let client =
        CurseForgeClient::new_for_test(primary_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;
    client.validate_key().await?;

    let leaked = saw_key_on_other_host.lock().map(|g| *g).unwrap_or(true);
    assert!(
        !leaked,
        "x-api-key must be stripped on cross-host redirects"
    );
    Ok(())
}

#[tokio::test]
async fn install_resolves_deps_verifies_hash_and_routes_opt_out_to_manual() -> Result<()> {
    let main_bytes = b"PK\x03\x04fake-main-mod-content".to_vec();
    let dep_bytes = b"PK\x03\x04fake-dep-lib-content".to_vec();
    let main_sha1 = sha1_of(&main_bytes);
    let dep_sha1 = sha1_of(&dep_bytes);

    let cdn_seen_key = Arc::new(Mutex::new(false));
    let cdn_seen_key_clone = Arc::clone(&cdn_seen_key);
    let main_bytes_cdn = main_bytes.clone();
    let dep_bytes_cdn = dep_bytes.clone();

    let cdn_url = spawn_mock_http_server(Arc::new(move |path, headers| {
        if headers.contains_key("x-api-key")
            && let Ok(mut g) = cdn_seen_key_clone.lock()
        {
            *g = true;
        }
        if path == "/files/main.jar" {
            return (200, vec![], main_bytes_cdn.clone());
        }
        if path == "/files/dep.jar" {
            return (200, vec![], dep_bytes_cdn.clone());
        }
        if path == "/files/corrupt.jar" {
            return (200, vec![], b"corrupted-bytes".to_vec());
        }
        (404, vec![], Vec::new())
    }))
    .await?;

    let cdn_for_api = cdn_url.clone();
    let main_sha1_api = main_sha1.clone();
    let dep_sha1_api = dep_sha1.clone();

    let api_url = spawn_mock_http_server(Arc::new(move |path, headers| {
        if headers.get("x-api-key").map(String::as_str) != Some(FAKE_TEST_KEY) {
            return (403, vec![], b"bad key".to_vec());
        }
        match path {
            p if p.starts_with("/v1/mods/search") => json_ok(
                r#"{"data":[{"id":100,"name":"MainMod","slug":"main-mod","summary":"Test mod","downloadCount":500,"authors":[{"name":"Dev"}],"allowModDistribution":true,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/main-mod"}}],"pagination":{"index":0,"pageSize":20,"resultCount":1,"totalCount":1}}"#,
            ),
            "/v1/mods/100/description" => json_ok(r#"{"data":"<h1>MainMod</h1><p>Hello <b>Hytale</b>!</p>"}"#),
            "/v1/mods/100" => json_ok(
                r#"{"data":{"id":100,"name":"MainMod","slug":"main-mod","allowModDistribution":true,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/main-mod"}}}"#,
            ),
            "/v1/mods/100/files/1001" => json_ok(&format!(
                r#"{{"data":{{"id":1001,"modId":100,"displayName":"MainMod 1.0","fileName":"MainMod-1.0.jar","releaseType":1,"fileLength":{},"fileDate":"2026-10-01T00:00:00Z","downloadUrl":"{cdn_for_api}/files/main.jar","hashes":[{{"value":"{main_sha1_api}","algo":1}}],"dependencies":[{{"modId":200,"relationType":3}},{{"modId":300,"relationType":3}}]}}}}"#,
                main_bytes.len()
            )),
            "/v1/mods/200" => json_ok(
                r#"{"data":{"id":200,"name":"DepLib","slug":"dep-lib","allowModDistribution":true,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/dep-lib"}}}"#,
            ),
            p if p.starts_with("/v1/mods/200/files") => json_ok(&format!(
                r#"{{"data":[{{"id":2001,"modId":200,"displayName":"DepLib 1.0","fileName":"DepLib-1.0.jar","releaseType":1,"fileLength":{},"fileDate":"2026-10-01T00:00:00Z","downloadUrl":"{cdn_for_api}/files/dep.jar","hashes":[{{"value":"{dep_sha1_api}","algo":1}}],"dependencies":[]}}],"pagination":{{"index":0,"pageSize":50,"resultCount":1,"totalCount":1}}}}"#,
                dep_bytes.len()
            )),
            "/v1/mods/300" => json_ok(
                r#"{"data":{"id":300,"name":"OptOutDep","slug":"opt-out-dep","allowModDistribution":false,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/opt-out-dep"}}}"#,
            ),
            p if p.starts_with("/v1/mods/300/files") => json_ok(
                r#"{"data":[{"id":3001,"modId":300,"displayName":"OptOut 1.0","fileName":"OptOut-1.0.jar","releaseType":1,"fileLength":100,"fileDate":"2026-10-01T00:00:00Z","downloadUrl":null,"hashes":[{"value":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","algo":1}],"dependencies":[]}],"pagination":{"index":0,"pageSize":50,"resultCount":1,"totalCount":1}}"#,
            ),
            "/v1/mods/400" => json_ok(
                r#"{"data":{"id":400,"name":"BadHashMod","slug":"bad-hash","allowModDistribution":true}}"#,
            ),
            "/v1/mods/400/files/4001" => json_ok(&format!(
                r#"{{"data":{{"id":4001,"modId":400,"displayName":"BadHash 1.0","fileName":"BadHash-1.0.jar","releaseType":1,"fileLength":15,"fileDate":"2026-10-01T00:00:00Z","downloadUrl":"{cdn_for_api}/files/corrupt.jar","hashes":[{{"value":"ffffffffffffffffffffffffffffffffffffffff","algo":1}}],"dependencies":[]}}}}"#
            )),
            _ => (404, vec![], b"not found".to_vec()),
        }
    }))
    .await?;

    let client =
        CurseForgeClient::new_for_test(api_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;

    // Verify search & plain-text description rendering.
    let search = client
        .search_mods(&CfSearchQuery {
            game_id: 70216,
            search_filter: "Main".into(),
            ..Default::default()
        })
        .await?;
    assert_eq!(search.mods.len(), 1);
    let plain_desc = client.get_mod_description_text(100).await?;
    assert!(plain_desc.contains("MainMod"));
    assert!(plain_desc.contains("Hytale"));
    assert!(!plain_desc.contains("<h1>"));

    // Install MainMod -> should auto-install DepLib AND return OptOutDep in manual_downloads!
    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    let summary = install_mod_with_dependencies(&client, dir.path(), 100, Some(1001), None).await?;

    assert!(
        summary
            .installed_files
            .contains(&"MainMod-1.0.jar".to_owned())
    );
    assert!(
        summary
            .installed_files
            .contains(&"DepLib-1.0.jar".to_owned())
    );
    assert_eq!(summary.manual_downloads.len(), 1);
    assert_eq!(summary.manual_downloads[0].mod_name, "OptOutDep");
    assert!(dir.path().join("Mods").join("MainMod-1.0.jar").is_file());
    assert!(dir.path().join("Mods").join("DepLib-1.0.jar").is_file());

    // CDN must never have received `x-api-key`.
    assert!(!cdn_seen_key.lock().map(|g| *g).unwrap_or(true));

    // Verify cf_links.json stores ONLY minimal project_id/file_id pointers.
    let links = CfLinksStore::load(dir.path())?;
    assert_eq!(links.files.len(), 2);

    // Verify corrupted download fails hash check and does NOT leave file behind.
    let bad_res = install_mod_with_dependencies(&client, dir.path(), 400, Some(4001), None).await;
    assert!(matches!(bad_res, Err(HyxiumError::HashMismatch { .. })));
    assert!(!dir.path().join("Mods").join("BadHash-1.0.jar").exists());

    Ok(())
}

#[tokio::test]
async fn check_updates_and_update_all_replaces_old_file() -> Result<()> {
    let v2_bytes = b"PK\x03\x04updated-mod-v2".to_vec();
    let v2_sha1 = sha1_of(&v2_bytes);
    let v2_cdn_bytes = v2_bytes.clone();

    let cdn_url = spawn_mock_http_server(Arc::new(move |path, _headers| {
        if path == "/files/mod-2.0.jar" {
            return (200, vec![], v2_cdn_bytes.clone());
        }
        (404, vec![], Vec::new())
    }))
    .await?;

    let cdn_for_api = cdn_url.clone();
    let sha1_for_api = v2_sha1.clone();
    let api_url = spawn_mock_http_server(Arc::new(move |path, _| match path {
        "/v1/mods/500" => json_ok(
            r#"{"data":{"id":500,"name":"UpdatableMod","slug":"updatable","allowModDistribution":true}}"#,
        ),
        p if p.starts_with("/v1/mods/500/files/5002") => json_ok(&format!(
            r#"{{"data":{{"id":5002,"modId":500,"displayName":"2.0","fileName":"Updatable-2.0.jar","releaseType":1,"fileLength":{},"fileDate":"2026-11-01T00:00:00Z","downloadUrl":"{cdn_for_api}/files/mod-2.0.jar","hashes":[{{"value":"{sha1_for_api}","algo":1}}],"dependencies":[]}}}}"#,
            v2_bytes.len()
        )),
        p if p.starts_with("/v1/mods/500/files") => json_ok(&format!(
            r#"{{"data":[{{"id":5002,"modId":500,"displayName":"2.0","fileName":"Updatable-2.0.jar","releaseType":1,"fileLength":{},"fileDate":"2026-11-01T00:00:00Z","downloadUrl":"{cdn_for_api}/files/mod-2.0.jar","hashes":[{{"value":"{sha1_for_api}","algo":1}}],"dependencies":[]}}],"pagination":{{"index":0,"pageSize":50,"resultCount":1,"totalCount":1}}}}"#,
            v2_bytes.len()
        )),
        _ => (404, vec![], Vec::new()),
    }))
    .await?;

    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    fs::create_dir_all(dir.path().join("Mods")).map_err(|source| HyxiumError::Io {
        context: "mods dir".into(),
        source,
    })?;
    fs::write(dir.path().join("Mods").join("Updatable-1.0.jar"), b"old-v1").map_err(|source| {
        HyxiumError::Io {
            context: "write v1".into(),
            source,
        }
    })?;
    let mut links = CfLinksStore::default();
    links.files.insert(
        "Updatable-1.0.jar".to_owned(),
        crate::curseforge::install::CfLinkEntry {
            project_id: 500,
            file_id: 5001,
        },
    );
    links.save(dir.path())?;

    let client =
        CurseForgeClient::new_for_test(api_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;
    let updates = check_instance_updates(&client, dir.path(), None).await?;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].latest_file_id, 5002);

    let platform = DummyTrashPlatform::default();
    let applied = apply_mod_updates(&client, dir.path(), &updates, &platform).await?;
    assert_eq!(applied.installed_files, vec!["Updatable-2.0.jar"]);
    assert!(dir.path().join("Mods").join("Updatable-2.0.jar").is_file());
    assert!(!dir.path().join("Mods").join("Updatable-1.0.jar").exists());
    assert_eq!(platform.trashed.lock().map(|g| g.len()).unwrap_or(0), 1);

    let new_links = CfLinksStore::load(dir.path())?;
    assert_eq!(
        new_links.files.get("Updatable-2.0.jar").map(|e| e.file_id),
        Some(5002)
    );
    Ok(())
}

#[test]
fn manual_downloads_scanner_matches_only_by_hash_and_ignores_other_files() -> Result<()> {
    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    let downloads = dir.path().join("Downloads");
    let instance_dir = dir.path().join("Instance");
    fs::create_dir_all(&downloads).map_err(|source| HyxiumError::Io {
        context: "downloads".into(),
        source,
    })?;
    fs::create_dir_all(instance_dir.join("Mods")).map_err(|source| HyxiumError::Io {
        context: "mods".into(),
        source,
    })?;

    let expected_bytes = b"PK\x03\x04exact-opt-out-mod-payload";
    let expected_sha1 = sha1_of(expected_bytes);

    // Put the real file in Downloads under a browser-renamed name `(1)`, plus unrelated files!
    fs::write(downloads.join("OptOut-1.0 (1).jar"), expected_bytes).map_err(|source| {
        HyxiumError::Io {
            context: "write matched".into(),
            source,
        }
    })?;
    fs::write(downloads.join("unrelated-mod.jar"), b"something else").map_err(|source| {
        HyxiumError::Io {
            context: "write unrelated".into(),
            source,
        }
    })?;
    fs::write(downloads.join("tax-return.pdf"), b"private doc").map_err(|source| {
        HyxiumError::Io {
            context: "write pdf".into(),
            source,
        }
    })?;
    fs::write(downloads.join("OptOut-1.0.jar.crdownload"), expected_bytes).map_err(|source| {
        HyxiumError::Io {
            context: "write partial".into(),
            source,
        }
    })?;

    let pending = vec![ManualDownloadItem {
        project_id: 300,
        file_id: 3001,
        mod_name: "OptOutDep".into(),
        file_name: "OptOut-1.0.jar".into(),
        website_url: "https://www.curseforge.com/hytale/mods/opt-out-dep".into(),
        expected_sha1: Some(expected_sha1),
        expected_md5: None,
        expected_size: Some(expected_bytes.len() as u64),
        reason: "Author disabled third-party downloads".into(),
    }];

    let matches = scan_folder_for_manual_matches(&downloads, &pending, &instance_dir)?;
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].installed_file_name, "OptOut-1.0.jar");
    assert!(instance_dir.join("Mods").join("OptOut-1.0.jar").is_file());
    assert!(!instance_dir.join("Mods").join("unrelated-mod.jar").exists());
    assert!(!instance_dir.join("Mods").join("tax-return.pdf").exists());

    let links = CfLinksStore::load(&instance_dir)?;
    assert_eq!(
        links.files.get("OptOut-1.0.jar").map(|e| e.file_id),
        Some(3001)
    );
    Ok(())
}

#[tokio::test]
async fn game_versions_and_preferred_version_filter_work() -> Result<()> {
    let old_bytes = b"PK\x03\x04mod-for-older-version".to_vec();
    let old_sha1 = sha1_of(&old_bytes);
    let old_cdn_bytes = old_bytes.clone();

    let cdn_url = spawn_mock_http_server(Arc::new(move |path, _headers| {
        if path == "/files/mod-oldver.jar" {
            return (200, vec![], old_cdn_bytes.clone());
        }
        (404, vec![], Vec::new())
    }))
    .await?;

    let saw_game_version_query = Arc::new(Mutex::new(false));
    let saw_query_clone = Arc::clone(&saw_game_version_query);
    let cdn_for_api = cdn_url.clone();
    let sha1_for_api = old_sha1.clone();

    let api_url = spawn_mock_http_server(Arc::new(move |path, _| match path {
        "/v1/games/70216/versions" => json_ok(
            r#"{"data":[{"type":1,"versions":["2026.10.30","2026.09.01"]},{"type":2,"versions":["2026.10.30","Early Access"]}]}"#,
        ),
        p if p.starts_with("/v1/mods/search") => {
            if p.contains("gameVersion=2026.09.01")
                && let Ok(mut guard) = saw_query_clone.lock()
            {
                *guard = true;
            }
            json_ok(
                r#"{"data":[],"pagination":{"index":0,"pageSize":20,"resultCount":0,"totalCount":0}}"#,
            )
        }
        "/v1/mods/600" => json_ok(
            r#"{"data":{"id":600,"name":"VersionedMod","slug":"versioned","allowModDistribution":true}}"#,
        ),
        p if p.starts_with("/v1/mods/600/files") => json_ok(&format!(
            r#"{{"data":[{{"id":6002,"modId":600,"displayName":"For 2026.10.30","fileName":"Versioned-new.jar","releaseType":1,"fileLength":10,"fileDate":"2026-11-01T00:00:00Z","gameVersions":["2026.10.30"],"downloadUrl":"{cdn_for_api}/files/mod-newver.jar","hashes":[],"dependencies":[]}},{{"id":6001,"modId":600,"displayName":"For 2026.09.01","fileName":"Versioned-old.jar","releaseType":1,"fileLength":{},"fileDate":"2026-09-10T00:00:00Z","gameVersions":["2026.09.01"],"downloadUrl":"{cdn_for_api}/files/mod-oldver.jar","hashes":[{{"value":"{sha1_for_api}","algo":1}}],"dependencies":[]}}],"pagination":{{"index":0,"pageSize":50,"resultCount":2,"totalCount":2}}}}"#,
            old_bytes.len()
        )),
        _ => (404, vec![], Vec::new()),
    }))
    .await?;

    let client =
        CurseForgeClient::new_for_test(api_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;

    let versions = client.list_game_versions(70216).await?;
    assert_eq!(versions, vec!["2026.10.30", "2026.09.01", "Early Access"]);

    let _ = client
        .search_mods(&CfSearchQuery {
            game_id: 70216,
            game_version: Some("2026.09.01".into()),
            ..Default::default()
        })
        .await?;
    assert!(saw_game_version_query.lock().map(|g| *g).unwrap_or(false));

    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    let summary =
        install_mod_with_dependencies(&client, dir.path(), 600, None, Some("2026.09.01")).await?;
    assert_eq!(summary.installed_files, vec!["Versioned-old.jar"]);
    assert!(dir.path().join("Mods").join("Versioned-old.jar").is_file());
    Ok(())
}
