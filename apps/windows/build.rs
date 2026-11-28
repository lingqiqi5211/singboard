use std::{env, fs, path::PathBuf};

fn main() {
    // The service helper is embedded so the panel can install and update it. Release builds take
    // it from SINGBOARD_SERVICE_HOST (set by scripts/build.ps1); local builds fall back to the
    // release helper in the shared target directory.
    println!("cargo:rerun-if-env-changed=SINGBOARD_SERVICE_HOST");
    println!("cargo:rerun-if-env-changed=CARGO_TARGET_DIR");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let host = env::var_os("SINGBOARD_SERVICE_HOST").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let target_dir = env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .map(|dir| if dir.is_absolute() { dir } else { manifest_dir.join(dir) })
            .unwrap_or_else(|| manifest_dir.join("..").join("..").join("target"));
        target_dir.join("release").join("singboard-service.exe")
    });
    println!("cargo:rerun-if-changed={}", host.display());
    fs::copy(&host, out_dir.join("singboard.service"))
        .expect("build the helper first: cargo build --release -p singboard-service, or set SINGBOARD_SERVICE_HOST");

    println!("cargo:rerun-if-changed=resources/icons/icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // gpui already links its own application manifest.
        res.set_icon("resources/icons/icon.ico");
        res.set("ProductName", "Singboard");
        res.set("FileDescription", "Singboard");
        res.compile().expect("compile Windows resources");
    }
}
