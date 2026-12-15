#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const HELP: &str = "\
rustbrave 1.0.0
Usage:
  rustbrave                      launch the browser
  rustbrave resolve <text>       print the URL for address-bar text
  rustbrave blocked <url>        print blocked or allowed
  rustbrave lists                print the filter lists and their rule counts
  rustbrave list-add <path>      copy a filter list into the filters folder
  rustbrave list-remove <name>   delete a filter list
  rustbrave download-name <url> [filename]  print the sanitized download filename
  rustbrave search-url <engine> <text>  print the search URL for an engine
  rustbrave suggest <text>       print ranked local suggestions (url, title, kind)
  rustbrave theme [light|dark|system]  print or set the theme setting
  rustbrave blocker [on|off]    print or set the master blocker switch
  rustbrave shields <url> [up|down]  print or set shields for a site
  rustbrave tile <host>          print the letter-tile fallback for a host
  rustbrave favicon-path <url>   print the cached favicon filename for a URL
  rustbrave --help               show this help
  rustbrave --version            show the version
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpawnMode {
    DetachedNoWindow,
    VisibleConsole,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match args.as_slice() {
        [] => spawn_browser_detached(),
        [arg] if arg == "--version" => {
            println!("rustbrave {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [arg] if arg == "--help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        _ => forward(&args),
    }
}

fn sibling_exe(exe_path: &Path) -> PathBuf {
    exe_path.parent().map_or_else(
        || PathBuf::from("rustbrave.exe"),
        |p| p.join("rustbrave.exe"),
    )
}

fn current_sibling() -> PathBuf {
    std::env::current_exe().map_or_else(|_| PathBuf::from("rustbrave.exe"), |p| sibling_exe(&p))
}

fn spawn_mode(runtime_present: bool) -> SpawnMode {
    if runtime_present {
        SpawnMode::DetachedNoWindow
    } else {
        SpawnMode::VisibleConsole
    }
}

fn runtime_present() -> bool {
    runtime_present_in(&[
        PathBuf::from(r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application"),
        PathBuf::from(r"C:\Program Files\Microsoft\EdgeWebView\Application"),
    ])
}

fn runtime_present_in(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| {
        std::fs::read_dir(dir).is_ok_and(|mut entries| {
            entries.any(|entry| {
                entry
                    .map(|e| e.path().join("msedgewebview2.exe").exists())
                    .unwrap_or(false)
            })
        })
    })
}

fn spawn_browser_detached() -> ExitCode {
    let mut cmd = Command::new(current_sibling());
    if spawn_mode(runtime_present()) == SpawnMode::DetachedNoWindow {
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(_child) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

fn forward(args: &[String]) -> ExitCode {
    match Command::new(current_sibling()).args(args).status() {
        Ok(status) => {
            let code = status.code().filter(|c| (0..=255).contains(c)).unwrap_or(1);
            ExitCode::from(code as u8)
        }
        Err(_) => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::{SpawnMode, runtime_present_in, sibling_exe, spawn_mode};
    use std::path::{Path, PathBuf};

    #[test]
    fn sibling_is_rustbrave_exe_beside_launcher() {
        assert_eq!(
            sibling_exe(Path::new(r"C:\x\y\rustbrave-gui.exe")),
            PathBuf::from(r"C:\x\y\rustbrave.exe")
        );
    }

    #[test]
    fn spawn_mode_detaches_only_when_runtime_present() {
        assert_eq!(spawn_mode(true), SpawnMode::DetachedNoWindow);
        assert_eq!(spawn_mode(false), SpawnMode::VisibleConsole);
    }

    #[test]
    fn runtime_detection_checks_for_webview2_exe() {
        let base = std::env::temp_dir().join(format!("rustbrave-gui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        assert!(!runtime_present_in(std::slice::from_ref(&base)));
        let version_dir = base.join("150.0.0.0");
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(version_dir.join("msedgewebview2.exe"), b"").unwrap();
        assert!(runtime_present_in(std::slice::from_ref(&base)));
        let _ = std::fs::remove_dir_all(&base);
    }
}
