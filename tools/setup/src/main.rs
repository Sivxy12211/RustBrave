#![windows_subsystem = "windows"]

//! RustBrave Setup: branded per-user installer wizard (tao window +
//! wry page). Embeds the payload exes at compile time — build via
//! `tools/build-setup.ps1`, which builds the payload binaries first
//! (see build.rs placeholders for plain `cargo build`). Supports
//! `--uninstall` (confirm UI) and `--uninstall-now <dir>` (headless
//! cleanup worker, spawned detached by the UI flow).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const PAYLOAD_MAIN: &[u8] = include_bytes!("../../../target/release/rustbrave.exe");
const PAYLOAD_LAUNCHER: &[u8] = include_bytes!("../../../target/release/rustbrave-gui.exe");
const WORDMARK_PNG: &[u8] = include_bytes!("../../../assets/wordmark-760.png");
const LOGO_RGBA: &[u8] = include_bytes!("../../../assets/logo-64.rgba");

const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\RustBrave";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--uninstall-now") {
        // Guard: this headless mode recursively deletes a directory,
        // so it must refuse anything but the real per-user install
        // dir. A same-user process passing an arbitrary path (social
        // engineering, stray script) must not become a delete-anything
        // primitive.
        if let Some(dir) = args.get(pos + 1)
            && is_install_dir(Path::new(dir))
        {
            uninstall_now(Path::new(dir));
        }
        return ExitCode::SUCCESS;
    }
    let uninstall = args.iter().any(|a| a == "--uninstall");
    match run_ui(uninstall) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn install_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("Programs").join("RustBrave");
    }
    std::env::temp_dir().join("RustBrave")
}

/// True only for the exact per-user install directory (canonical
/// comparison where possible, lexical otherwise).
fn is_install_dir(dir: &Path) -> bool {
    let expected = install_dir();
    match (
        std::fs::canonicalize(dir),
        std::fs::canonicalize(&expected),
    ) {
        (Ok(actual), Ok(want)) => actual == want,
        _ => dir == expected.as_path(),
    }
}

fn start_menu_link() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("RustBrave.lnk"),
    )
}

fn desktop_link() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(profile).join("Desktop").join("RustBrave.lnk"))
}

fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.stdout(Stdio::null()).stderr(Stdio::null())
}

fn ps_escape(text: &str) -> String {
    text.replace('\'', "''")
}

fn make_shortcut(link: &Path, target: &Path, workdir: &Path) {
    if let Some(parent) = link.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');\
         $s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Save()",
        ps_escape(&link.display().to_string()),
        ps_escape(&target.display().to_string()),
        ps_escape(&workdir.display().to_string()),
    );
    let _ = quiet(Command::new("powershell").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &script,
    ]))
    .status();
}

fn reg_add(name: &str, value: &str) {
    let _ = quiet(Command::new("reg").args([
        "add",
        UNINSTALL_KEY,
        "/v",
        name,
        "/t",
        "REG_SZ",
        "/d",
        value,
        "/f",
    ]))
    .status();
}

fn reg_delete() {
    let _ = quiet(Command::new("reg").args(["delete", UNINSTALL_KEY, "/f"])).status();
}

fn write_payload(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let tmp = dir.join(format!("{name}.tmp"));
    let dest = dir.join(name);
    std::fs::write(&tmp, bytes).map_err(|e| format!("could not write {name}: {e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not write {name} ({e}) — close RustBrave and try again")
    })
}

fn do_install(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create folder: {e}"))?;
    write_payload(dir, "rustbrave.exe", PAYLOAD_MAIN)?;
    write_payload(dir, "rustbrave-gui.exe", PAYLOAD_LAUNCHER)?;
    // Self-copy so Settings > Apps can uninstall from the install folder.
    if let Ok(me) = std::env::current_exe() {
        let _ = std::fs::copy(&me, dir.join("rustbrave-setup.exe"));
    }
    let launcher = dir.join("rustbrave-gui.exe");
    if let Some(link) = start_menu_link() {
        make_shortcut(&link, &launcher, dir);
    }
    if let Some(link) = desktop_link() {
        make_shortcut(&link, &launcher, dir);
    }
    reg_add("DisplayName", "RustBrave");
    reg_add("DisplayVersion", env!("CARGO_PKG_VERSION"));
    reg_add("Publisher", "RustBrave");
    reg_add("InstallLocation", &dir.display().to_string());
    reg_add("DisplayIcon", &launcher.display().to_string());
    reg_add(
        "UninstallString",
        &format!(
            "\"{}\" --uninstall",
            dir.join("rustbrave-setup.exe").display()
        ),
    );
    Ok(())
}

fn remove_links() {
    for link in [start_menu_link(), desktop_link()].into_iter().flatten() {
        let _ = std::fs::remove_file(link);
    }
}

fn uninstall_now(dir: &Path) {
    // The UI process is exiting; give it a moment to release handles.
    std::thread::sleep(Duration::from_millis(800));
    for _ in 0..6 {
        if !dir.exists() {
            break;
        }
        let _ = std::fs::remove_dir_all(dir);
        if !dir.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    remove_links();
    reg_delete();
    if let Ok(me) = std::env::current_exe() {
        let _ = std::fs::remove_file(me);
    }
}

fn spawn_uninstall_now(dir: &Path) {
    let tmp = std::env::temp_dir().join(format!("rustbrave-uninstall-{}.exe", std::process::id()));
    if let Ok(me) = std::env::current_exe()
        && std::fs::copy(&me, &tmp).is_ok()
    {
        let _ = quiet(Command::new(&tmp).arg("--uninstall-now").arg(dir)).spawn();
    }
}

fn b64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn window_icon() -> Option<tao::window::Icon> {
    tao::window::Icon::from_rgba(LOGO_RGBA.to_vec(), 64, 64).ok()
}

fn setup_html(dir: &Path, uninstall: bool) -> String {
    let initial = if uninstall {
        "page-uninstall"
    } else {
        "page-install"
    };
    format!(
        r###"<!doctype html><html lang="en"><head><meta charset="utf-8">
<title>RustBrave Setup</title><style>
html,body{{height:100%;margin:0;background:#141519;color:#e8eaed;font-family:'Segoe UI',system-ui,sans-serif}}
body{{display:flex;flex-direction:column;align-items:center;padding:36px 34px;box-sizing:border-box;text-align:center}}
.wm{{width:340px;max-width:88vw}}
img.lion{{width:74px;height:74px;object-fit:contain;margin-bottom:6px}}
.tag{{color:#aeb4be;font-size:14px;margin:14px 0 4px}}
h2{{font-size:21px;font-weight:600;margin:10px 0 8px}}
p.sub{{color:#aeb4be;font-size:13px;line-height:1.55;margin:0 0 18px;max-width:420px}}
.pathbox{{background:#1d1f24;border:1px solid #2c2f36;border-radius:10px;padding:10px 14px;margin:18px 0 20px;width:100%;max-width:430px;box-sizing:border-box;text-align:left}}
.pathbox span{{display:block;color:#8b9099;font-size:11px;text-transform:uppercase;letter-spacing:.08em;margin-bottom:4px}}
.pathbox code{{font-family:Consolas,monospace;font-size:12.5px;color:#e8eaed;word-break:break-all}}
button{{font-family:inherit;font-size:15px;font-weight:600;border-radius:24px;padding:12px 28px;border:none;cursor:pointer;transition:background-color .15s ease-out,transform .15s ease-out}}
button.primary{{background:#f06423;color:#fff}}
button.primary:hover{{background:#d9541c}}
button.primary:active{{transform:scale(.97)}}
button.danger{{background:#b3261e;color:#fff}}
button.danger:hover{{background:#9c1f19}}
button.ghost{{background:transparent;color:#aeb4be}}
button.ghost:hover{{background:#1d1f24;color:#e8eaed}}
.fine{{color:#7c828d;font-size:12px;line-height:1.5;margin-top:18px}}
.btnrow{{display:flex;gap:10px;justify-content:center;margin-top:8px}}
.spinner{{width:42px;height:42px;border-radius:50%;border:4px solid #2c2f36;border-top-color:#f06423;animation:spin .8s linear infinite;margin:26px auto 18px}}
@keyframes spin{{to{{transform:rotate(360deg)}}}}
.check{{width:56px;height:56px;border-radius:50%;border:2px solid #f06423;color:#f06423;font-size:30px;line-height:56px;margin:22px auto 14px}}
.errbox{{background:#2a1715;border:1px solid #6b2d27;color:#f2b8b1;border-radius:10px;padding:12px 16px;font-size:13px;line-height:1.5;margin:16px 0 18px;max-width:430px}}
@media (prefers-reduced-motion: reduce){{button:active{{transform:none}}.spinner{{animation:none}}}}
</style></head><body>
<img class="wm" src="data:image/png;base64,{wm}" alt="RustBrave">
<div class="tag">Fastest, lightest — private by default.</div>
<div id="page-install">
<div class="pathbox"><span>Install to</span><code>{dir}</code></div>
<button id="b-install" class="primary">Install RustBrave</button>
<div class="fine">Per-user install — no administrator rights needed.<br>Requires the Microsoft Edge WebView2 Runtime (included with Windows 11).</div>
</div>
<div id="page-working" hidden><div class="spinner"></div><div id="working-text">Installing…</div></div>
<div id="page-done" hidden>
<div class="check">&#10003;</div>
<h2>RustBrave is installed</h2>
<p class="sub">Blockers on, trackers counted, YouTube ad-free. Find it on your desktop and Start menu.</p>
<div class="btnrow"><button id="b-launch" class="primary">Launch RustBrave</button><button id="b-close" class="ghost">Close</button></div>
</div>
<div id="page-error" hidden>
<h2>Something went wrong</h2>
<div class="errbox" id="errtext"></div>
<div class="btnrow"><button id="b-retry" class="primary">Try again</button><button id="b-close2" class="ghost">Close</button></div>
</div>
<div id="page-uninstall" hidden>
<h2>Uninstall RustBrave?</h2>
<p class="sub">This removes the browser and its shortcuts. Your browsing data (history, bookmarks, settings) in %APPDATA%\rustbrave is kept.</p>
<div class="btnrow"><button id="b-uninstall" class="danger">Uninstall</button><button id="b-cancel" class="ghost">Cancel</button></div>
</div>
<script>
function rbIpc(m){{try{{window.ipc.postMessage(m);}}catch(e){{}}}}
function rbShow(id){{['page-install','page-working','page-done','page-error','page-uninstall'].forEach(function(p){{document.getElementById(p).hidden=(p!==id);}});}}
function rbError(msg){{document.getElementById('errtext').textContent=msg;rbShow('page-error');}}
document.getElementById('b-install').onclick=function(){{rbShow('page-working');rbIpc('install');}};
document.getElementById('b-retry').onclick=function(){{rbShow('page-working');rbIpc('install');}};
document.getElementById('b-launch').onclick=function(){{rbIpc('launch');}};
document.getElementById('b-close').onclick=function(){{rbIpc('close');}};
document.getElementById('b-close2').onclick=function(){{rbIpc('close');}};
document.getElementById('b-uninstall').onclick=function(){{rbIpc('uninstall');}};
document.getElementById('b-cancel').onclick=function(){{rbIpc('close');}};
rbShow('{initial}');
</script></body></html>"###,
        wm = b64(WORDMARK_PNG),
        dir = dir.display(),
        initial = initial,
    )
}

fn run_ui(uninstall: bool) -> Result<(), String> {
    let mut builder = EventLoopBuilder::<String>::with_user_event();
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();
    let dir = install_dir();
    let window = WindowBuilder::new()
        .with_title("RustBrave Setup")
        .with_inner_size(LogicalSize::new(540.0, 620.0))
        .with_resizable(false)
        .with_window_icon(window_icon())
        .build(&event_loop)
        .map_err(|e| e.to_string())?;
    let html = setup_html(&dir, uninstall);
    let webview = WebViewBuilder::new()
        .with_html(html)
        .with_ipc_handler(move |req| {
            let _ = proxy.send_event(req.body().clone());
        })
        .build(&window)
        .map_err(|e| e.to_string())?;
    let dir2 = dir.clone();
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            Event::UserEvent(msg) => match msg.as_str() {
                "install" => {
                    let _ = webview.evaluate_script(
                        "document.getElementById('working-text').textContent='Installing…';",
                    );
                    match do_install(&dir2) {
                        Ok(()) => {
                            let _ = webview.evaluate_script("rbShow('page-done');");
                        }
                        Err(error) => {
                            let _ = webview.evaluate_script(&format!(
                                "rbError({});",
                                serde_json::to_string(&error)
                                    .unwrap_or_else(|_| "\"install failed\"".to_string())
                            ));
                        }
                    }
                }
                "uninstall" => {
                    spawn_uninstall_now(&dir2);
                    *control_flow = ControlFlow::Exit;
                }
                "launch" => {
                    let exe = dir2.join("rustbrave-gui.exe");
                    let _ = quiet(Command::new(&exe).current_dir(&dir2)).spawn();
                    *control_flow = ControlFlow::Exit;
                }
                "close" => *control_flow = ControlFlow::Exit,
                _ => {}
            },
            _ => {}
        }
    })
}
