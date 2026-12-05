//! `hyxium-server` binary: runs the Axum modpack share server and admin CLI commands.
//!
//! Usage:
//! - `hyxium-server` / `hyxium-server serve` — starts the HTTP share server (requires secrets via env vars).
//! - `hyxium-server admin remove <CODE> [--db <path>]` — removes a shared pack directly from SQLite.
//! - `hyxium-server admin list-reports [--db <path>]` — lists stored moderation reports.
//! - `hyxium-server admin dismiss-report <ID> [--db <path>]` — clears a report without removing the pack.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use hyxium_server::config::ServerConfig;
use hyxium_server::db::{ShareDb, normalize_share_code};
use hyxium_server::{AppState, build_router};
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("admin") {
        return run_admin_cli(&args[1..]);
    }

    if args
        .first()
        .is_some_and(|a| a != "serve" && !a.starts_with('-'))
    {
        print_usage();
        return ExitCode::FAILURE;
    }

    run_server().await
}

async fn run_server() -> ExitCode {
    let config = match ServerConfig::from_env() {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    let db = match ShareDb::open(&config.db_path) {
        Ok(db) => db,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    let bind_addr = config.bind_addr;
    let db_display = hyxium_core::redact_home_path(&config.db_path);
    let state = Arc::new(AppState::new(config, db));

    // Background hourly cleanup of expired share codes.
    let cleanup_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            if let Ok(purged) = cleanup_state.db.purge_expired()
                && purged > 0
            {
                info!(purged, "Purged expired shared modpacks");
            }
        }
    });

    let app = build_router(state);
    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            error!("Failed to bind {bind_addr}: {err}");
            return ExitCode::FAILURE;
        }
    };

    info!(
        db = %db_display,
        "hyxium-server listening on http://{bind_addr} (IP logging disabled)"
    );

    if let Err(err) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        error!("Server error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn run_admin_cli(args: &[String]) -> ExitCode {
    let Some(subcmd) = args.first().map(String::as_str) else {
        print_usage();
        return ExitCode::FAILURE;
    };

    let db_flag = match extract_db_flag(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    let db_path = db_flag
        .or_else(|| std::env::var("HYXIUM_DB_PATH").ok().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("./data/hyxium-server.db"));

    if !db_path.is_file() {
        eprintln!(
            "Database file not found: {}\nMake sure --db <path> (or HYXIUM_DB_PATH) matches the running server's database file.",
            hyxium_core::redact_home_path(&db_path)
        );
        return ExitCode::FAILURE;
    }

    let db = match ShareDb::open(&db_path) {
        Ok(db) => db,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    match subcmd {
        "remove" => {
            let Some(raw_code) = args.get(1) else {
                eprintln!("Usage: hyxium-server admin remove <CODE> [--db <path>]");
                return ExitCode::FAILURE;
            };
            let code = match normalize_share_code(raw_code) {
                Ok(c) => c,
                Err(msg) => {
                    eprintln!("{msg}");
                    return ExitCode::FAILURE;
                }
            };
            match db.admin_remove_pack(&code) {
                Ok(true) => {
                    println!("Removed pack '{code}' and its associated reports.");
                    ExitCode::SUCCESS
                }
                Ok(false) => {
                    eprintln!("Pack '{code}' was not found.");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("Failed to remove pack: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        "list-reports" => match db.list_reports() {
            Ok(reports) => {
                if reports.is_empty() {
                    println!(
                        "No pending reports in {}.",
                        hyxium_core::redact_home_path(&db_path)
                    );
                } else {
                    for r in reports {
                        println!(
                            "#{} [{}] (unix {}) {}",
                            r.id, r.code, r.created_at, r.reason
                        );
                    }
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("Failed listing reports: {err}");
                ExitCode::FAILURE
            }
        },
        "dismiss-report" => {
            let Some(raw_id) = args.get(1) else {
                eprintln!("Usage: hyxium-server admin dismiss-report <ID> [--db <path>]");
                return ExitCode::FAILURE;
            };
            let cleaned = raw_id.trim().trim_start_matches('#');
            let Ok(report_id) = cleaned.parse::<i64>() else {
                eprintln!("Invalid report ID '{raw_id}'. Expected a numeric ID from list-reports.");
                return ExitCode::FAILURE;
            };
            match db.dismiss_report(report_id) {
                Ok(true) => {
                    println!("Dismissed report #{report_id} (pack was kept intact).");
                    ExitCode::SUCCESS
                }
                Ok(false) => {
                    eprintln!("Report #{report_id} was not found.");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("Failed to dismiss report: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn extract_db_flag(args: &[String]) -> Result<Option<PathBuf>, String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--db" {
            let Some(val) = iter.next() else {
                return Err("Missing path after --db. Usage: --db <path>".to_owned());
            };
            let trimmed = val.trim();
            if trimmed.is_empty() || trimmed.starts_with('-') {
                return Err("Missing path after --db. Usage: --db <path>".to_owned());
            }
            return Ok(Some(PathBuf::from(trimmed)));
        }
        if let Some(val) = arg.strip_prefix("--db=") {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err("Empty path in --db=<path>.".to_owned());
            }
            return Ok(Some(PathBuf::from(trimmed)));
        }
    }
    Ok(None)
}

fn print_usage() {
    eprintln!(
        "Usage:\n  hyxium-server [serve]\n  hyxium-server admin remove <CODE> [--db <path>]\n  hyxium-server admin list-reports [--db <path>]\n  hyxium-server admin dismiss-report <ID> [--db <path>]"
    );
}
