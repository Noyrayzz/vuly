use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/controls.slint");
    println!("cargo:rerun-if-changed=ui/library.slint");
    println!("cargo:rerun-if-changed=ui/playlist.slint");
    println!("cargo:rerun-if-changed=ui/settings.slint");
    println!("cargo:rerun-if-changed=ui/theme.slint");
    println!("cargo:rerun-if-changed=assets/vuly.svg");
    println!("cargo:rerun-if-changed=assets/vuly.ico");
    println!("cargo:rerun-if-env-changed=MPV_LIB_DIR");

    // On Windows, allow locating mpv.lib via MPV_LIB_DIR or a local .deps/mpv folder,
    // and embed the application icon into vuly.exe.
    #[cfg(target_os = "windows")]
    {
        if let Ok(dir) = std::env::var("MPV_LIB_DIR") {
            println!("cargo:rustc-link-search=native={dir}");
        } else if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
            let local_mpv = PathBuf::from(manifest_dir).join(".deps").join("mpv");
            if local_mpv.exists() {
                println!("cargo:rustc-link-search=native={}", local_mpv.display());
            }
        }

        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/vuly.ico");
        res.compile()
            .expect("Failed to compile Windows icon resource");
    }

    slint_build::compile("ui/app.slint").expect("Failed to compile Slint UI");
}
