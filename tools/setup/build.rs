//! Embeds the app icon + version info (root assets/rustbrave.rc) into
//! the setup exe via the Windows SDK rc.exe. Std-only; warns and
//! continues if rc.exe is unavailable. Mirrors the root build.rs.

use std::path::{Path, PathBuf};

fn main() {
    #[cfg(windows)]
    embed_resources();
}

#[cfg(windows)]
fn find_rc() -> Option<PathBuf> {
    for base in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs.iter().rev() {
            let cand = dir.join("x64").join("rc.exe");
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    Some(PathBuf::from("rc.exe"))
}

#[cfg(windows)]
fn embed_resources() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Some(root) = manifest.parent().and_then(|p| p.parent()) else {
        return;
    };
    let assets = root.join("assets");
    for watched in ["rustbrave.ico", "rustbrave.rc"] {
        println!("cargo:rerun-if-changed={}", assets.join(watched).display());
    }
    println!("cargo:rerun-if-changed=build.rs");

    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found; exe icon/version resources skipped");
        return;
    };
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        println!("cargo:warning=OUT_DIR unset; exe icon/version resources skipped");
        return;
    };
    let res_path = Path::new(&out_dir).join("rustbrave.res");
    let rc_file = assets.join("rustbrave.rc");
    let result = std::process::Command::new(&rc)
        .current_dir(&assets)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_file)
        .status();
    match result {
        Ok(status) if status.success() && res_path.exists() => {
            println!("cargo:rustc-link-arg={}", res_path.display());
        }
        other => {
            println!("cargo:warning=resource compile failed ({other:?}); exe icon skipped");
        }
    }
}
