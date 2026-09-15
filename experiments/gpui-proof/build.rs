#![forbid(unsafe_code)]

use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }

    let Some(runtime_library) = runtime_xkbcommon_x11() else {
        return;
    };

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo always sets OUT_DIR"));
    let linker_name = out_dir.join("libxkbcommon-x11.so");

    if fs::symlink_metadata(&linker_name).is_err() {
        if let Err(error) = std::os::unix::fs::symlink(&runtime_library, &linker_name) {
            println!("cargo:warning=unable to create private xkbcommon-x11 linker link: {error}");
            return;
        }
    }

    // GPUI 0.2.2 asks the native linker for -lxkbcommon-x11 even for the
    // Wayland-only proof. Keep the compatibility link inside Cargo's target
    // directory; never modify a system directory or the source tree.
    println!("cargo:rustc-link-search=native={}", out_dir.display());
}

fn runtime_xkbcommon_x11() -> Option<String> {
    let output = Command::new("ldconfig").arg("-p").output().ok()?;
    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| line.contains("libxkbcommon-x11.so.0"))
        .and_then(|line| line.split("=>").nth(1))
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}
