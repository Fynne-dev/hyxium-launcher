fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=../../assets/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico")
            .set("ProductName", "Hyxium Launcher")
            .set(
                "FileDescription",
                "An unofficial instance and modpack manager for Hytale",
            )
            .set("OriginalFilename", "HyxiumLauncher.exe")
            .set("InternalName", "HyxiumLauncher")
            .set("LegalCopyright", "Copyright (c) 2026 Fynne (MIT License)");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows resources: {err}");
        }
    }
}
