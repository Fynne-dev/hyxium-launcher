use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::curseforge::CurseForgeClient;
use crate::curseforge::install::{CfLinkEntry, CfLinksStore};
use crate::error::{HyxiumError, Result};
use crate::instances::InstanceManager;
use crate::modpacks::export::{
    ExportPlanRequest, execute_zip_export, prepare_export_review, scan_instance_for_export,
};
use crate::modpacks::import::{import_modpack_zip, preview_modpack_zip};
use crate::modpacks::scanner::{
    FindingKind, FindingResolution, apply_redactions_to_copy, scan_text_content,
};
use crate::modpacks::update::{apply_modpack_update, preview_modpack_update};
use crate::modpacks::{MODPACK_MANIFEST_FILE, ModpackOrigin, sha1_bytes};
use crate::platform::PlatformOps;

const FAKE_TEST_KEY: &str = "fake-modpack-unit-test-key";

#[derive(Default)]
struct FakePlatform {
    running: Mutex<Option<String>>,
    trashed: Mutex<Vec<PathBuf>>,
}

impl PlatformOps for FakePlatform {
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
        Ok(self.running.lock().ok().and_then(|g| g.clone()))
    }
    fn move_to_trash(&self, path: &Path) -> Result<()> {
        if let Ok(mut g) = self.trashed.lock() {
            g.push(path.to_path_buf());
        }
        if path.is_file() {
            fs::remove_file(path).map_err(|source| HyxiumError::Io {
                context: "remove trashed test file".into(),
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
                let first = req_text.lines().next().unwrap_or("");
                let target_path = first.split_whitespace().nth(1).unwrap_or("/");
                let mut headers = HashMap::new();
                for line in req_text.lines().skip(1) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let (status, resp_headers, body) = h(target_path, &headers);
                let reason = if status == 200 { "OK" } else { "Error" };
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

#[test]
fn scanner_detects_secrets_pii_and_redacts_copy_only() {
    let sample = r#"{
  "webhook": "https://discord.com/api/webhooks/1234567890/fakeWebhookTokenABC",
  "Password": "super-secret-world-pass",
  "api_key": "my_fake_secret_token_987654",
  "admin_email": "player@example.org",
  "server_ip": "192.168.1.42",
  "loopback": "127.0.0.1",
  "backup_dir": "C:\\Users\\Alice\\Documents\\HytaleBackups",
  "linux_dir": "/home/alice/mods"
}"#;

    let findings = scan_text_content("Config/sync.json", sample);
    let kinds: Vec<FindingKind> = findings.iter().map(|f| f.kind).collect();

    assert!(kinds.contains(&FindingKind::WebhookUrl));
    assert!(kinds.contains(&FindingKind::Password));
    assert!(kinds.contains(&FindingKind::ApiKeyOrToken));
    assert!(kinds.contains(&FindingKind::EmailAddress));
    assert!(kinds.contains(&FindingKind::IpAddress));
    assert!(kinds.contains(&FindingKind::PersonalFilePath));
    // Loopback 127.0.0.1 should NOT be flagged.
    assert_eq!(
        findings
            .iter()
            .filter(|f| f.kind == FindingKind::IpAddress)
            .count(),
        1
    );

    let mut resolutions = HashMap::new();
    for f in &findings {
        resolutions.insert(f.id.clone(), FindingResolution::RedactInPack);
    }

    let redacted = apply_redactions_to_copy(sample, &findings, &resolutions);
    assert!(redacted.contains("<REDACTED_WEBHOOK>"));
    assert!(redacted.contains("<REDACTED_PASSWORD>"));
    assert!(redacted.contains("<REDACTED_SECRET>"));
    assert!(redacted.contains("<REDACTED_EMAIL>"));
    assert!(redacted.contains("<REDACTED_IP>"));
    assert!(!redacted.contains("Alice"));
    assert!(!redacted.contains("super-secret-world-pass"));
    assert!(!redacted.contains("192.168.1.42"));
    // Original string is completely unchanged.
    assert!(sample.contains("Alice"));
}

#[test]
fn export_blocks_unresolved_findings_and_unconfirmed_local_mods() -> Result<()> {
    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    let mgr = InstanceManager::new(
        dir.path().join("AppData"),
        dir.path().join("FakeHytale"),
        FakePlatform::default(),
    );
    let inst = mgr.create_instance("Alpha", "", Some("2026.10.30"), None)?;
    let inst_dir = mgr.instance_dir(&inst.id);

    // Put a local mod, a config with a secret, and denied files (.log, auth.enc)
    fs::write(
        inst_dir.join("Mods").join("CustomLocal.jar"),
        b"PK\x03\x04local",
    )
    .map_err(|source| HyxiumError::Io {
        context: "write mod".into(),
        source,
    })?;
    fs::create_dir_all(inst_dir.join("Config")).map_err(|source| HyxiumError::Io {
        context: "mkdir config".into(),
        source,
    })?;
    fs::write(
        inst_dir.join("Config").join("my_mod.json"),
        r#"{"email": "user@domain.test"}"#,
    )
    .map_err(|source| HyxiumError::Io {
        context: "write cfg".into(),
        source,
    })?;
    fs::write(inst_dir.join("Config").join("debug.log"), "secret log").map_err(|source| {
        HyxiumError::Io {
            context: "write log".into(),
            source,
        }
    })?;
    fs::create_dir_all(inst_dir.join("Saves").join("W1")).map_err(|source| HyxiumError::Io {
        context: "mkdir world".into(),
        source,
    })?;
    fs::write(inst_dir.join("Saves").join("W1").join("auth.enc"), b"token").map_err(|source| {
        HyxiumError::Io {
            context: "write auth".into(),
            source,
        }
    })?;

    // Scanner must skip .log and auth.enc!
    let candidates = scan_instance_for_export(&inst_dir, &inst)?;
    assert_eq!(candidates.configs.len(), 1);
    assert_eq!(candidates.configs[0].rel_path, "Config/my_mod.json");
    assert!(candidates.worlds.is_empty());

    // Local mod without permission confirmation must fail!
    let bad_req = ExportPlanRequest {
        pack_id: None,
        name: "Test Pack".into(),
        version: "1.0.0".into(),
        author: "Builder".into(),
        description: String::new(),
        changelog: String::new(),
        game_version: inst.game_version.clone(),
        icon_path: None,
        selected_cf_mods: vec![],
        selected_local_mods: vec![("CustomLocal.jar".into(), true)],
        local_mods_permission_confirmed: false,
        selected_configs: vec!["Config/my_mod.json".into()],
        selected_worlds: vec![],
    };
    assert!(matches!(
        prepare_export_review(&inst_dir, &bad_req),
        Err(HyxiumError::PermissionNotConfirmed(_))
    ));

    // With permission confirmed, review succeeds and surfaces the email finding.
    let mut good_req = bad_req;
    good_req.local_mods_permission_confirmed = true;
    let review = prepare_export_review(&inst_dir, &good_req)?;
    assert_eq!(review.findings.len(), 1);

    // Executing export with unresolved finding must fail!
    let out_zip = dir.path().join("pack.zip");
    assert!(matches!(
        execute_zip_export(&inst_dir, &review, None, &HashMap::new(), &out_zip),
        Err(HyxiumError::UnresolvedSecretFindings(1))
    ));
    assert!(!out_zip.exists());

    Ok(())
}

#[test]
fn preview_rejects_zip_slip_and_unlisted_binaries() -> Result<()> {
    let dir = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;

    // 1. Zip-slip attempt (`overrides/../../evil.txt`)
    let slip_zip = dir.path().join("slip.zip");
    {
        let f = File::create(&slip_zip).map_err(|source| HyxiumError::Io {
            context: "create slip zip".into(),
            source,
        })?;
        let mut w = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        w.start_file(MODPACK_MANIFEST_FILE, opts)
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
        w.write_all(br#"{"format_version":1,"pack_id":"p1","name":"Bad","version":"1.0"}"#)
            .map_err(|source| HyxiumError::Io {
                context: "write manifest".into(),
                source,
            })?;
        w.start_file("overrides/../../evil.txt", opts)
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
        w.write_all(b"pwned").map_err(|source| HyxiumError::Io {
            context: "write slip".into(),
            source,
        })?;
        w.finish()
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
    }
    assert!(matches!(
        preview_modpack_zip(&slip_zip, true),
        Err(HyxiumError::UnsafeArchivePath(_))
    ));

    // 2. Unlisted binary inside `overrides/Mods/sneaky.jar`
    let sneaky_zip = dir.path().join("sneaky.zip");
    {
        let f = File::create(&sneaky_zip).map_err(|source| HyxiumError::Io {
            context: "create sneaky zip".into(),
            source,
        })?;
        let mut w = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        w.start_file(MODPACK_MANIFEST_FILE, opts)
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
        w.write_all(br#"{"format_version":1,"pack_id":"p2","name":"Sneaky","version":"1.0"}"#)
            .map_err(|source| HyxiumError::Io {
                context: "write manifest".into(),
                source,
            })?;
        w.start_file("overrides/Mods/sneaky.jar", opts)
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
        w.write_all(b"PK\x03\x04sneaky")
            .map_err(|source| HyxiumError::Io {
                context: "write sneaky".into(),
                source,
            })?;
        w.finish()
            .map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
    }
    assert!(matches!(
        preview_modpack_zip(&sneaky_zip, true),
        Err(HyxiumError::InvalidModpack(_))
    ));

    Ok(())
}

#[tokio::test]
async fn end_to_end_export_import_and_safe_update_between_two_fake_hytale_folders() -> Result<()> {
    // Prepare mock CurseForge mod payloads
    let core_v1 = b"PK\x03\x04core-mod-v1-bytes".to_vec();
    let core_v2 = b"PK\x03\x04core-mod-v2-bytes".to_vec();
    let remove_v1 = b"PK\x03\x04remove-me-v1-bytes".to_vec();
    let optout_v1 = b"PK\x03\x04optout-feature-bytes".to_vec();
    let local_mod_bytes = b"PK\x03\x04local-house-rules-mod".to_vec();

    let core_v1_sha1 = sha1_bytes(&core_v1);
    let core_v2_sha1 = sha1_bytes(&core_v2);
    let remove_v1_sha1 = sha1_bytes(&remove_v1);
    let optout_v1_sha1 = sha1_bytes(&optout_v1);

    let core_v1_cdn = core_v1.clone();
    let core_v2_cdn = core_v2.clone();
    let remove_v1_cdn = remove_v1.clone();

    let cdn_url = spawn_mock_http_server(Arc::new(move |path, _| match path {
        "/files/CoreMod-1.0.jar" => (200, vec![], core_v1_cdn.clone()),
        "/files/CoreMod-2.0.jar" => (200, vec![], core_v2_cdn.clone()),
        "/files/RemoveMe-1.0.jar" => (200, vec![], remove_v1_cdn.clone()),
        _ => (404, vec![], Vec::new()),
    }))
    .await?;

    let cdn_api = cdn_url.clone();
    let c1_sha = core_v1_sha1.clone();
    let c2_sha = core_v2_sha1.clone();
    let r1_sha = remove_v1_sha1.clone();
    let o1_sha = optout_v1_sha1.clone();

    let c1_len = core_v1.len();
    let c2_len = core_v2.len();
    let r1_len = remove_v1.len();
    let o1_len = optout_v1.len();

    let api_url = spawn_mock_http_server(Arc::new(move |path, headers| {
        if headers.get("x-api-key").map(String::as_str) != Some(FAKE_TEST_KEY) {
            return (403, vec![], b"forbidden".to_vec());
        }
        match path {
            "/v1/mods/101" => json_ok(
                r#"{"data":{"id":101,"name":"CoreMod","slug":"core-mod","allowModDistribution":true,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/core-mod"}}}"#,
            ),
            "/v1/mods/101/files/1011" => json_ok(&format!(
                r#"{{"data":{{"id":1011,"modId":101,"displayName":"CoreMod 1.0","fileName":"CoreMod-1.0.jar","releaseType":1,"fileLength":{c1_len},"fileDate":"2026-10-01T00:00:00Z","downloadUrl":"{cdn_api}/files/CoreMod-1.0.jar","hashes":[{{"value":"{c1_sha}","algo":1}}],"dependencies":[]}}}}"#,
            )),
            "/v1/mods/101/files/1012" => json_ok(&format!(
                r#"{{"data":{{"id":1012,"modId":101,"displayName":"CoreMod 2.0","fileName":"CoreMod-2.0.jar","releaseType":1,"fileLength":{c2_len},"fileDate":"2026-11-01T00:00:00Z","downloadUrl":"{cdn_api}/files/CoreMod-2.0.jar","hashes":[{{"value":"{c2_sha}","algo":1}}],"dependencies":[]}}}}"#,
            )),
            "/v1/mods/102" => json_ok(
                r#"{"data":{"id":102,"name":"RemoveMe","slug":"remove-me","allowModDistribution":true,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/remove-me"}}}"#,
            ),
            "/v1/mods/102/files/1021" => json_ok(&format!(
                r#"{{"data":{{"id":1021,"modId":102,"displayName":"RemoveMe 1.0","fileName":"RemoveMe-1.0.jar","releaseType":1,"fileLength":{r1_len},"fileDate":"2026-10-01T00:00:00Z","downloadUrl":"{cdn_api}/files/RemoveMe-1.0.jar","hashes":[{{"value":"{r1_sha}","algo":1}}],"dependencies":[]}}}}"#,
            )),
            "/v1/mods/103" => json_ok(
                r#"{"data":{"id":103,"name":"OptOutFeature","slug":"opt-out-feature","allowModDistribution":false,"links":{"websiteUrl":"https://www.curseforge.com/hytale/mods/opt-out-feature"}}}"#,
            ),
            "/v1/mods/103/files/1031" => json_ok(&format!(
                r#"{{"data":{{"id":1031,"modId":103,"displayName":"OptOutFeature 1.0","fileName":"OptOutFeature-1.0.jar","releaseType":1,"fileLength":{o1_len},"fileDate":"2026-11-01T00:00:00Z","downloadUrl":null,"hashes":[{{"value":"{o1_sha}","algo":1}}],"dependencies":[]}}}}"#,
            )),
            _ => (404, vec![], b"not found".to_vec()),
        }
    }))
    .await?;

    let client =
        CurseForgeClient::new_for_test(api_url, SecretString::from(FAKE_TEST_KEY.to_owned()))?;

    // Set up TWO separate fake Hytale environments (Machine A and Machine B)
    let root = TempDir::new().map_err(|source| HyxiumError::Io {
        context: "tempdir".into(),
        source,
    })?;
    let mgr_a = InstanceManager::new(
        root.path().join("MachineA_AppData"),
        root.path().join("MachineA_FakeHytale"),
        FakePlatform::default(),
    );
    let mgr_b = InstanceManager::new(
        root.path().join("MachineB_AppData"),
        root.path().join("MachineB_FakeHytale"),
        FakePlatform::default(),
    );

    // Populate Instance A
    let inst_a = mgr_a.create_instance("CreatorPack", "Source setup", Some("2026.10.30"), None)?;
    let dir_a = mgr_a.instance_dir(&inst_a.id);
    fs::write(dir_a.join("Mods").join("CoreMod-1.0.jar"), &core_v1).map_err(|source| {
        HyxiumError::Io {
            context: "write core v1".into(),
            source,
        }
    })?;
    fs::write(dir_a.join("Mods").join("RemoveMe-1.0.jar"), &remove_v1).map_err(|source| {
        HyxiumError::Io {
            context: "write remove v1".into(),
            source,
        }
    })?;
    fs::write(dir_a.join("Mods").join("HouseRules.jar"), &local_mod_bytes).map_err(|source| {
        HyxiumError::Io {
            context: "write local mod".into(),
            source,
        }
    })?;

    let mut links_a = CfLinksStore::default();
    links_a.files.insert(
        "CoreMod-1.0.jar".into(),
        CfLinkEntry {
            project_id: 101,
            file_id: 1011,
        },
    );
    links_a.files.insert(
        "RemoveMe-1.0.jar".into(),
        CfLinkEntry {
            project_id: 102,
            file_id: 1021,
        },
    );
    links_a.save(&dir_a)?;

    fs::create_dir_all(dir_a.join("Config")).map_err(|source| HyxiumError::Io {
        context: "mkdir config".into(),
        source,
    })?;
    let original_cfg_v1 = r#"{
  "difficulty": "hard",
  "webhook": "https://discord.com/api/webhooks/999/secretValueXYZ",
  "home_hint": "C:\\Users\\Creator\\Hytale",
  "contact": "creator@example.test"
}"#;
    fs::write(dir_a.join("Config").join("gameplay.json"), original_cfg_v1).map_err(|source| {
        HyxiumError::Io {
            context: "write cfg v1".into(),
            source,
        }
    })?;

    // Export Pack v1 from Machine A with copy-only redaction!
    let req_v1 = ExportPlanRequest {
        pack_id: Some("pack-adventure-01".into()),
        name: "Adventure Pack".into(),
        version: "1.0.0".into(),
        author: "Fynne".into(),
        description: "Co-op adventure mods".into(),
        changelog: "Initial release".into(),
        game_version: Some("2026.10.30".into()),
        icon_path: None,
        selected_cf_mods: vec![
            ("CoreMod-1.0.jar".into(), true),
            ("RemoveMe-1.0.jar".into(), true),
        ],
        selected_local_mods: vec![("HouseRules.jar".into(), true)],
        local_mods_permission_confirmed: true,
        selected_configs: vec!["Config/gameplay.json".into()],
        selected_worlds: vec![],
    };
    let review_v1 = prepare_export_review(&dir_a, &req_v1)?;
    assert_eq!(review_v1.findings.len(), 3);

    let mut resolutions = HashMap::new();
    for f in &review_v1.findings {
        resolutions.insert(f.id.clone(), FindingResolution::RedactInPack);
    }
    let zip_v1 = root.path().join("adventure-1.0.0.zip");
    let export_summary = execute_zip_export(&dir_a, &review_v1, None, &resolutions, &zip_v1)?;
    assert_eq!(export_summary.curseforge_mod_count, 2);
    assert_eq!(export_summary.bundled_local_mod_count, 1);
    assert_eq!(export_summary.redacted_finding_count, 3);

    // Verify Machine A's original config file on disk was NEVER modified!
    let after_export_a =
        fs::read_to_string(dir_a.join("Config").join("gameplay.json")).map_err(|source| {
            HyxiumError::Io {
                context: "read cfg a".into(),
                source,
            }
        })?;
    assert_eq!(after_export_a, original_cfg_v1);

    // Verify CurseForge mods were NOT bundled inside the zip!
    {
        let zf = File::open(&zip_v1).map_err(|source| HyxiumError::Io {
            context: "open v1 zip".into(),
            source,
        })?;
        let mut za = ZipArchive::new(zf).map_err(|e| HyxiumError::InvalidModpack(e.to_string()))?;
        assert!(za.by_name("overrides/Mods/CoreMod-1.0.jar").is_err());
        assert!(za.by_name("overrides/Mods/HouseRules.jar").is_ok());
    }

    // Import Pack v1 into Machine B!
    let preview_b = preview_modpack_zip(&zip_v1, true)?;
    assert_eq!(preview_b.manifest.name, "Adventure Pack");
    assert!(!preview_b.warnings.is_empty()); // Includes .jar executable warning

    let imported =
        import_modpack_zip(&mgr_b, &zip_v1, "Adventure Imported", Some(&client), None).await?;
    assert_eq!(imported.installed_cf_mods.len(), 2);
    assert_eq!(imported.installed_bundled_mods, vec!["HouseRules.jar"]);
    assert!(imported.manual_downloads.is_empty());

    let dir_b = mgr_b.instance_dir(&imported.instance.id);
    assert!(dir_b.join("Mods").join("CoreMod-1.0.jar").is_file());
    assert!(dir_b.join("Mods").join("RemoveMe-1.0.jar").is_file());
    assert!(dir_b.join("Mods").join("HouseRules.jar").is_file());
    assert_eq!(
        imported.instance.game_version.as_deref(),
        Some("2026.10.30")
    );

    // Imported config in Machine B has redacted secrets, while preserving `"difficulty": "hard"`.
    let cfg_b =
        fs::read_to_string(dir_b.join("Config").join("gameplay.json")).map_err(|source| {
            HyxiumError::Io {
                context: "read cfg b".into(),
                source,
            }
        })?;
    assert!(cfg_b.contains("\"difficulty\": \"hard\""));
    assert!(cfg_b.contains("<REDACTED_WEBHOOK>"));
    assert!(cfg_b.contains("<REDACTED_EMAIL>"));
    assert!(!cfg_b.contains("Creator"));

    // Now simulate Player B playing: adds a user mod, saves a world, and customizes Config/gameplay.json!
    fs::write(
        dir_b.join("Mods").join("PlayerExtra.jar"),
        b"PK\x03\x04user-mod",
    )
    .map_err(|source| HyxiumError::Io {
        context: "write user mod".into(),
        source,
    })?;
    fs::create_dir_all(dir_b.join("Saves").join("MyWorld")).map_err(|source| HyxiumError::Io {
        context: "mkdir world b".into(),
        source,
    })?;
    fs::write(
        dir_b.join("Saves").join("MyWorld").join("world.dat"),
        b"precious-player-world-data",
    )
    .map_err(|source| HyxiumError::Io {
        context: "write world b".into(),
        source,
    })?;
    let player_custom_cfg = r#"{"difficulty": "custom_by_player"}"#;
    fs::write(
        dir_b.join("Config").join("gameplay.json"),
        player_custom_cfg,
    )
    .map_err(|source| HyxiumError::Io {
        context: "write player cfg".into(),
        source,
    })?;

    // Creator prepares Pack v2 in Machine A:
    // - Updates CoreMod 1.0 -> 2.0
    // - Removes RemoveMe
    // - Adds OptOutFeature (author disabled third-party downloads -> tests manual fallback!)
    // - Updates Config/gameplay.json to v2
    // - Includes a world in v2 zip (to prove update NEVER touches Saves/!)
    let _ = fs::remove_file(dir_a.join("Mods").join("CoreMod-1.0.jar"));
    let _ = fs::remove_file(dir_a.join("Mods").join("RemoveMe-1.0.jar"));
    fs::write(dir_a.join("Mods").join("CoreMod-2.0.jar"), &core_v2).map_err(|source| {
        HyxiumError::Io {
            context: "write core v2".into(),
            source,
        }
    })?;
    fs::write(dir_a.join("Mods").join("OptOutFeature-1.0.jar"), &optout_v1).map_err(|source| {
        HyxiumError::Io {
            context: "write optout".into(),
            source,
        }
    })?;
    links_a.files.remove("CoreMod-1.0.jar");
    links_a.files.remove("RemoveMe-1.0.jar");
    links_a.files.insert(
        "CoreMod-2.0.jar".into(),
        CfLinkEntry {
            project_id: 101,
            file_id: 1012,
        },
    );
    links_a.files.insert(
        "OptOutFeature-1.0.jar".into(),
        CfLinkEntry {
            project_id: 103,
            file_id: 1031,
        },
    );
    links_a.save(&dir_a)?;
    fs::write(
        dir_a.join("Config").join("gameplay.json"),
        r#"{"difficulty": "nightmare_v2"}"#,
    )
    .map_err(|source| HyxiumError::Io {
        context: "write cfg v2".into(),
        source,
    })?;
    fs::create_dir_all(dir_a.join("Saves").join("PackWorld")).map_err(|source| {
        HyxiumError::Io {
            context: "mkdir pack world".into(),
            source,
        }
    })?;
    fs::write(
        dir_a.join("Saves").join("PackWorld").join("chunk.bin"),
        b"pack-world-bytes",
    )
    .map_err(|source| HyxiumError::Io {
        context: "write pack world".into(),
        source,
    })?;

    let req_v2 = ExportPlanRequest {
        pack_id: Some("pack-adventure-01".into()),
        name: "Adventure Pack".into(),
        version: "2.0.0".into(),
        author: "Fynne".into(),
        description: "Co-op adventure mods v2".into(),
        changelog: "Updated CoreMod, removed RemoveMe, added OptOutFeature".into(),
        game_version: Some("2026.10.30".into()),
        icon_path: None,
        selected_cf_mods: vec![
            ("CoreMod-2.0.jar".into(), true),
            ("OptOutFeature-1.0.jar".into(), true),
        ],
        selected_local_mods: vec![("HouseRules.jar".into(), true)],
        local_mods_permission_confirmed: true,
        selected_configs: vec!["Config/gameplay.json".into()],
        selected_worlds: vec!["PackWorld".into()],
    };
    let review_v2 = prepare_export_review(&dir_a, &req_v2)?;
    assert!(review_v2.findings.is_empty());
    let zip_v2 = root.path().join("adventure-2.0.0.zip");
    execute_zip_export(&dir_a, &review_v2, None, &HashMap::new(), &zip_v2)?;

    // Preview & apply safe update on Machine B!
    let diff = preview_modpack_update(&dir_b, &imported.instance.id, &zip_v2, true)?;
    assert_eq!(diff.added_cf_mods.len(), 1);
    assert_eq!(diff.updated_cf_mods.len(), 1);
    assert_eq!(diff.removed_cf_mods.len(), 1);
    assert_eq!(diff.preserved_user_mods, vec!["PlayerExtra.jar"]);
    assert_eq!(
        diff.configs_to_update_with_backup,
        vec!["Config/gameplay.json"]
    );
    assert_eq!(diff.skipped_save_entries, 1);

    let update_report = apply_modpack_update(
        &mgr_b,
        &imported.instance.id,
        None,
        &zip_v2,
        Some(&client),
        None,
    )
    .await?;

    // Verify all safe-update invariants!
    assert!(dir_b.join("Mods").join("CoreMod-2.0.jar").is_file());
    assert!(!dir_b.join("Mods").join("CoreMod-1.0.jar").exists());
    assert!(!dir_b.join("Mods").join("RemoveMe-1.0.jar").exists());
    assert!(dir_b.join("Mods").join("HouseRules.jar").is_file());
    // User-added mod preserved!
    assert!(dir_b.join("Mods").join("PlayerExtra.jar").is_file());
    // Opt-out mod routed to manual_downloads!
    assert_eq!(update_report.manual_downloads.len(), 1);
    assert_eq!(update_report.manual_downloads[0].project_id, 103);
    // Saves/ completely untouched!
    assert_eq!(
        fs::read(dir_b.join("Saves").join("MyWorld").join("world.dat")).ok(),
        Some(b"precious-player-world-data".to_vec())
    );
    assert!(!dir_b.join("Saves").join("PackWorld").exists());
    // Changed config was backed up before overwriting!
    assert_eq!(
        update_report.backed_up_configs,
        vec!["Config/gameplay.json"]
    );
    let backup_dir = update_report.backup_dir.ok_or_else(|| {
        HyxiumError::InvalidModpack("Expected backup_dir for changed config".into())
    })?;
    let backed_up_text = fs::read_to_string(backup_dir.join("Config").join("gameplay.json"))
        .map_err(|source| HyxiumError::Io {
            context: "read backed up cfg".into(),
            source,
        })?;
    assert_eq!(backed_up_text, player_custom_cfg);
    let new_cfg_text =
        fs::read_to_string(dir_b.join("Config").join("gameplay.json")).map_err(|source| {
            HyxiumError::Io {
                context: "read updated cfg".into(),
                source,
            }
        })?;
    assert_eq!(new_cfg_text, r#"{"difficulty": "nightmare_v2"}"#);

    // ModpackOrigin updated to 2.0.0
    let origin = ModpackOrigin::load(&dir_b)?.ok_or_else(|| {
        HyxiumError::InvalidModpack("Expected updated modpack_origin.json".into())
    })?;
    assert_eq!(origin.installed_version, "2.0.0");

    Ok(())
}
