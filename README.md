<p align="center">
  <img src="assets/rustbrave-wordmark.png" alt="RustBrave" width="560">
</p>

<h1 align="center">RustBrave</h1>

<p align="center"><b>Fastest, lightest — private by default.</b></p>

<p align="center">A Brave-style browser for Windows in a single native Rust binary riding the<br>
system WebView2 engine. No bundled Chromium, no telemetry, no account.</p>

<p align="center">
  <a href="../../releases/latest/download/rustbravesetup.exe"><img src="https://img.shields.io/badge/download-v2.0.0-ff7a29?style=for-the-badge" alt="Download v2.0.0"></a>
</p>

<p align="center">
  <a href="https://github.com/Sivxy12211/RustBrave/actions/workflows/ci.yml"><img src="https://github.com/Sivxy12211/RustBrave/actions/workflows/ci.yml/badge.svg" alt="CI Status"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-blue" alt="Platform">
  <img src="https://img.shields.io/badge/binary-~5%20MB-success" alt="Binary Size">
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-MIT-yellow" alt="License"></a>
  <a href="../../releases"><img src="https://img.shields.io/github/v/release/Sivxy12211/RustBrave" alt="Latest Release"></a>
</p>

<p align="center">
  <img src="assets/rustbrave-preview.png" alt="RustBrave New Tab" width="800">
</p>

## ✨ Why RustBrave?

- 🛡️ **Shields adblocking** — Brave's `adblock-rust` engine with EasyList + EasyPrivacy, enforced at the network layer before ads ever load.
- 📺 **Ad-free YouTube** — in-stream ad placements are stripped natively from player responses.
- 🪶 **Featherweight** — a ~5 MB installer over the WebView2 runtime already on your PC. No bundled Chromium.
- 🎨 **Yours** — New Tab shortcut tiles (drag to reorder, 5-second undo) and custom wallpapers.
- 🔒 **Private by default** — zero telemetry. Your profile lives in your AppData, not on a server.
- ⌨️ **Fast hands** — the keyboard shortcuts you already know: `Ctrl+L`, `Ctrl+T`, `Ctrl+Tab`, `Ctrl+F`, and friends.

## 🤔 Why you should use RustBrave

- You want a browser that **blocks ads before they download**, not one that hides them after.
- You want a **small, native binary** instead of a 300 MB Chromium fork updating in the background.
- You're on **Windows 10/11** and want something that starts instantly and stays out of your way.
- You read [spec/SPEC.md](spec/SPEC.md) and like a project that documents exactly what its Shields do and don't do.

## 🙅 Why you shouldn't (yet)

Honesty is part of the project. RustBrave is **not** a replacement for a mature browser if you need:

- **Extension support** — there is no extension system. If uBlock Origin's full rule language, scripting applets, or dynamic filtering is essential to you, stay on Firefox + uBlock Origin or Brave.
- **Cross-platform** — Windows only, by design.
- **Sync and accounts** — no sync engine, no cloud. Your data is local, full stop.
- **Battle-tested authenticated-site coverage** — Google account flows (Gmail, Classroom, Docs, Meet), Discord, ChatGPT, Gemini, and Microsoft 365 work in testing but have **not been systematically verified** behind login. See [docs/COMPAT-2026-12-16.md](docs/COMPAT-2026-12-16.md).
- **Fingerprinting protection or cookie management** — Shields currently covers network + cosmetic blocking; see the [Roadmap](#️-roadmap).

## 📦 Install

**Download:** grab [rustbravesetup.exe](../../releases/latest/download/rustbravesetup.exe) from Releases — per-user install, no administrator rights. Requires the Microsoft Edge WebView2 Runtime (pre-installed on Windows 11). Verify your download against the published `.sha256` file.

**Upgrading from v1?** Your history, bookmarks, and settings migrate automatically on first launch.

**Build from source:**

```powershell
cargo build --release
pwsh tools/build-setup.ps1   # produces dist/rustbravesetup.exe
```

Requires Rust 1.75+ (MSVC) and the Windows SDK.

## 📚 Documentation

| Doc | What's in it |
| --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the shell, WebView2, engine, and proxy fit together |
| [spec/SPEC.md](spec/SPEC.md) | The behavioral specification and its test gate |
| [CHANGELOG.md](CHANGELOG.md) | Every release, Keep a Changelog format |
| [docs/](docs/) | Design notes, audits, and compatibility reports |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute |
| [SECURITY.md](SECURITY.md) | How to report a vulnerability |

## ⌨️ Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Ctrl + L` | Focus URL / search bar |
| `Ctrl + T` / `Ctrl + Shift + T` | New tab / reopen closed tab |
| `Ctrl + W` | Close tab |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Next / previous tab |
| `Ctrl + F` | Find in page |
| `Ctrl + H` | History & bookmarks panel |
| `Ctrl + ,` | Settings |
| `Ctrl + +/-` | Zoom in / out |

## 🗺️ Roadmap

Where RustBrave is and where it's going — stated plainly:

- **Done** — network + cosmetic blocking, YouTube ad stripping, New Tab personalization, profile hardening, popup-to-tab routing.
- **Next** — broader authenticated-site compatibility testing; cookie and storage controls behind Shields; fingerprinting resistance research; CNAME-based tracker detection.
- **Not planned** — extensions, sync, accounts, non-Windows platforms.

*(Not a promise calendar — a direction. Feature requests go in [Issues](../../issues).)*

## 🤝 Contributing

PRs welcome — read [CONTRIBUTING.md](CONTRIBUTING.md) first. Every change must pass `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, and the UI/spec verification suites (CI enforces all of it).

## 📄 License

MIT — see [LICENSE](LICENSE). RustBrave is an independent project and is not affiliated with Brave Software, Microsoft, or the Chromium project.

---

<p align="center"><i>If RustBrave saved you RAM, a star helps others find it. ⭐</i></p>
