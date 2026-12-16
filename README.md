<p align="center">
  <img src="assets/rustbrave-wordmark.png" alt="RustBrave" width="560">
</p>

<h1 align="center">RustBrave</h1>

<p align="center"><b>Fastest, lightest — private by default.</b></p>

<p align="center">A Brave-style browser for Windows in a single native Rust binary riding the<br>
system WebView2 engine. No bundled Chromium, no telemetry, no account.</p>

## Download

Grab **[rustbravesetup.exe](../../releases/latest/download/rustbravesetup.exe)** from the
[Releases page](../../releases) and run it — per-user install, no administrator rights
needed. Requires the Microsoft Edge WebView2 Runtime (preinstalled on Windows 11).

## Features

- **Shields ad blocking** — Brave's `adblock-rust` engine with full EasyList +
  EasyPrivacy (auto-updated from easylist.to, verified before install), enforced at
  WebView2's native `WebResourceRequested` interception (full URL, resource type,
  initiating tab) with the loopback proxy as a second layer. Per-site toggle in the
  Shields panel, which shows only verified counts: network blocks, cosmetic rules
  applied, YouTube strips, and the recently blocked domains with reasons.
- **YouTube without the ads** — in-stream ad placements stripped from player responses
  (embedded response + fetch/XHR), gated by the same Shields state and counted when
  they actually happen.
- **Media controls** — speaker indicator on playing tabs (click to mute), plus a
  transient media popover with play/pause, volume and title.
- **Calls built in** — WebView2-native microphone/camera prompts and the native
  screen-share picker (Window / Entire Screen).
- **Clean chrome** — light & dark themes that follow Windows, a full settings page,
  incognito tabs, downloads with a dangerous-file hold, favicons cached for offline use.
- **Your New Tab** — the Ember Ink start page with a persistent shortcut grid: add,
  edit, reorder (buttons or drag) and remove up to 12 shortcuts, with a 5-second undo
  and duplicate/invalid-URL checks. Optional custom wallpaper (downscaled and re-encoded
  in the browser, stored only in the local data folder, never shown in private tabs).
  Recent sites and bookmark chips carry favicons.
- **Keyboard-first** — Ctrl+L / Ctrl+F / Ctrl+T / Ctrl+W / Ctrl+Tab, Ctrl+wheel zoom.

Honest limits are documented in [spec/SPEC.md](spec/SPEC.md) and in
[docs/REDESIGN-2026-12-16-REPORT.md](docs/REDESIGN-2026-12-16-REPORT.md) (e.g. the
proxy layer still cannot attribute HTTPS CONNECT tunnels to a page, scriptlets are
deliberately not executed, some YouTube placements are server-side, and private tabs
share the network session with normal tabs — bookmarks, downloads and the Shields
counter are shared on purpose, and the Settings page says so).

## Build from source

```powershell
cargo build --release                 # target\release\rustbrave.exe (+ rustbrave-gui.exe launcher)
pwsh tools\build-setup.ps1            # dist\rustbravesetup.exe (branded installer)
```

Requires a Rust MSVC toolchain and the Windows SDK (used only to embed the app icon /
version info; the build continues without it). `cargo test` runs the unit suite;
`rust-anything spec check .` runs the approved-case gate (see `spec/`).

## Credits

Built on [wry](https://github.com/tauri-apps/wry) + [tao](https://github.com/tauri-apps/tao)
over the system WebView2 runtime, with Brave's
[adblock-rust](https://github.com/brave/adblock-rust) engine. Not affiliated with
Brave Software, Microsoft, or the Chromium project.

## License

MIT — see [LICENSE](LICENSE).
