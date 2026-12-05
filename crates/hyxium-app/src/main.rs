#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod curseforge_ui;
mod fonts;
mod icon;
mod modpacks_ui;
mod mods_ui;
mod theme;
mod worker;
mod worlds_ui;

use std::path::PathBuf;
use std::process::ExitCode;

use egui::ViewportBuilder;
use hyxium_core::{default_app_data_dir, redact_home_path};
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::app::HyxiumApp;

struct LaunchOverrides {
    app_data_dir: Option<PathBuf>,
    hytale_user_data_dir: Option<PathBuf>,
}

fn parse_launch_overrides() -> LaunchOverrides {
    let mut app_data_dir = std::env::var_os("HYXIUM_APP_DATA_DIR").map(PathBuf::from);
    let mut hytale_user_data_dir =
        std::env::var_os("HYXIUM_HYTALE_USERDATA_DIR").map(PathBuf::from);

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy();
        if s == "--data-dir" || s == "--app-data" {
            if let Some(val) = args.next() {
                app_data_dir = Some(PathBuf::from(val));
            }
        } else if s == "--hytale-dir"
            && let Some(val) = args.next()
        {
            hytale_user_data_dir = Some(PathBuf::from(val));
        }
    }

    LaunchOverrides {
        app_data_dir,
        hytale_user_data_dir,
    }
}

fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let overrides = parse_launch_overrides();
    let Some(app_data_dir) = overrides.app_data_dir.or_else(default_app_data_dir) else {
        eprintln!("Could not determine an application data directory for HyxiumLauncher.");
        return ExitCode::FAILURE;
    };

    info!(
        "Starting Hyxium Launcher (data dir: {})",
        redact_home_path(&app_data_dir)
    );

    let native_options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Hyxium Launcher")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([840.0, 560.0])
            .with_icon(icon::window_icon()),
        ..Default::default()
    };

    let override_hytale_dir = overrides.hytale_user_data_dir;
    let run_result = eframe::run_native(
        "Hyxium Launcher",
        native_options,
        Box::new(move |cc| {
            let app = HyxiumApp::new(cc, app_data_dir, override_hytale_dir)
                .map_err(Box::<dyn std::error::Error + Send + Sync>::from)?;
            Ok(Box::new(app))
        }),
    );

    if let Err(err) = run_result {
        eprintln!("Hyxium Launcher exited with error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
