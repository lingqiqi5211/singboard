#[cfg(windows)]
fn version_parts() -> (u16, u16, u16) {
    let raw = std::env::var("SINGBOARD_RELEASE_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_default();
    let mut parts = raw.trim().trim_start_matches('v').split('.');
    let mut next = || parts.next().and_then(|p| p.split('-').next()).and_then(|p| p.parse().ok()).unwrap_or(0);
    (next(), next(), next())
}

#[cfg(windows)]
fn main() {
    use std::{env, fs, path::PathBuf};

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

    // gpui-fast leaves the application manifest to the host, so the icon, manifest and version
    // info are compiled from resources/panel.rc.
    println!("cargo:rerun-if-changed=resources/panel.rc");
    println!("cargo:rerun-if-changed=resources/singboard.exe.manifest");
    println!("cargo:rerun-if-changed=resources/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=SINGBOARD_RELEASE_VERSION");
    let (major, minor, patch) = version_parts();
    let macros = [format!("VER_MAJOR={major}"), format!("VER_MINOR={minor}"), format!("VER_PATCH={patch}")];
    embed_resource::compile_for("resources/panel.rc", ["singboard"], &macros)
        .manifest_required()
        .expect("compile Windows resources");
}

#[cfg(not(windows))]
fn main() {}
