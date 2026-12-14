//! Embeds the app icon + version info (assets/rustbrave.rc) into every
//! binary in this package by compiling it with the Windows SDK `rc.exe`
//! and passing the resulting .res to the linker. Std-only on purpose:
//! no build-dependency crates. If rc.exe cannot be found or fails, the
//! build continues with a warning and the exes simply have no icon.

use std::path::{Path, PathBuf};

fn main() {
    #[cfg(windows)]
    embed_resources();
}

#[cfg(windows)]
fn ensure_payload_placeholders() {
    // The setup binary embeds target/release/rustbrave{,-gui}.exe via
    // include_bytes!; on a fresh tree they don't exist yet at that
    // crate's compile time. Create empty placeholders (never
    // overwriting real build outputs) so plain `cargo build` works;
    // tools/build-setup.ps1 builds the real payloads first.
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let Some(profile_dir) = Path::new(&out_dir).ancestors().nth(3) else {
        return;
    };
    for name in ["rustbrave.exe", "rustbrave-gui.exe"] {
        let path = profile_dir.join(name);
        if !path.exists() {
            let _ = std::fs::write(&path, b"");
        }
        println!("cargo:rerun-if-changed={}", path.display());
    }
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
        // Newest SDK version first.
        for dir in dirs.iter().rev() {
            let cand = dir.join("x64").join("rc.exe");
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    // Fall back to rc.exe on PATH (e.g. a VS developer shell).
    Some(PathBuf::from("rc.exe"))
}

#[cfg(windows)]
fn embed_resources() {
    ensure_payload_placeholders();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let assets = manifest.join("assets");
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
