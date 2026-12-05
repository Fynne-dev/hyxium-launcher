use std::path::PathBuf;
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};
use tracing::{debug, info};

/// Installs OS CJK fallback fonts so Japanese, Chinese, and Korean text renders cleanly.
pub fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut loaded_count = 0usize;

    for (name, path) in candidate_cjk_fonts() {
        if !path.is_file() {
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) => {
                fonts
                    .font_data
                    .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                    family.push(name.to_owned());
                }
                if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                    family.push(name.to_owned());
                }
                loaded_count += 1;
                debug!("Loaded CJK fallback font '{}'", name);
            }
            Err(err) => {
                debug!("Skipping font '{}': {}", name, err);
            }
        }
    }

    if loaded_count > 0 {
        info!("Registered {} CJK fallback font(s)", loaded_count);
    }
    ctx.set_fonts(fonts);
}

fn candidate_cjk_fonts() -> Vec<(&'static str, PathBuf)> {
    #[cfg(windows)]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = windir.join("Fonts");
        vec![
            ("cjk_jp_meiryo", fonts_dir.join("meiryo.ttc")),
            ("cjk_jp_yugothic", fonts_dir.join("YuGothM.ttc")),
            ("cjk_kr_malgun", fonts_dir.join("malgun.ttf")),
            ("cjk_sc_yahei", fonts_dir.join("msyh.ttc")),
            ("cjk_tc_jhenghei", fonts_dir.join("msjh.ttc")),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            (
                "cjk_macos_hiragino",
                PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
            ),
            (
                "cjk_macos_pingfang",
                PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
            ),
            (
                "cjk_macos_apple_kr",
                PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc"),
            ),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            (
                "cjk_linux_noto_cjk",
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            ),
            (
                "cjk_linux_noto_jp",
                PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
            ),
        ]
    }
}
