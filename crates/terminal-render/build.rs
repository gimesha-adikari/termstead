use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    // GPUI 0.2.2's Linux renderer uses xkbcommon-x11 in its link line even for a
    // Wayland-only build. Keep the workaround private to the package output.
    if cfg!(target_os = "linux") {
        let Ok(output) = Command::new("ldconfig").arg("-p").output() else {
            return;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let Some(path) = text.lines().find_map(|line| {
            line.contains("libxkbcommon-x11.so.0")
                .then(|| line.split("=>").nth(1).map(|value| value.trim().to_owned()))
                .flatten()
        }) else {
            return;
        };

        let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set"));
        let link_dir = out_dir.join("gpui-xkb-link");
        let _ = fs::create_dir_all(&link_dir);
        let link = link_dir.join("libxkbcommon-x11.so");
        if !link.exists() {
            let _ = std::os::unix::fs::symlink(path, &link);
        }
        println!("cargo:rustc-link-search=native={}", link_dir.display());
    }
}
