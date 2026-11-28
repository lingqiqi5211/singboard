fn main() {
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // Same helper payload the Tauri panel embeds: the release service host.
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .map(|dir| if dir.is_absolute() { dir } else { manifest_dir.join(dir) })
        .unwrap_or_else(|| manifest_dir.join("..").join("target"));
    let host = target_dir.join("release").join("singboard-service.exe");
    println!("cargo:rerun-if-changed={}", host.display());
    println!("cargo:rerun-if-env-changed=CARGO_TARGET_DIR");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy(&host, out_dir.join("singboard.service")).expect(
        "build the release helper first: cargo build --release -p singboard-service --bin singboard-service",
    );

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // gpui already links its own application manifest.
        res.set_icon("../icons/icon.ico");
        res.set("ProductName", "Singboard");
        res.set("FileDescription", "Singboard");
        res.compile().expect("compile Windows resources");
    }
}
