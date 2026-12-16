# Changelog

All notable changes to RustBrave are documented here. Format based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); ISO dates.

## [Unreleased]

## [2.0.0] - 2026-12-16

The 2.0 release hardens how and where blocking decisions are made, fixes the
WebView2 profile location, and makes the New Tab yours: persistent shortcuts
and a custom wallpaper. Installer: `rustbravesetup.exe` (SHA-256
`2CACBB5864D80CE365DC59A14C05CEF373839B60007F2708D000289341E0F01F`).

### Security

- A full-URL exception can no longer be overridden by a host-only proxy rule:
  once native interception is active, it is the single blocking decision, and
  the proxy only acts as a fallback. Previously the two could disagree and
  the stricter of your rules could be bypassed.
- Page Shields counters are now accurate: blocks that cannot be attributed to
  a tab (web workers, fallback CONNECT) still count toward lifetime totals
  but are never charged to the page you are looking at.
- Your browsing profile moved out of the install directory to
  `<data_dir>\webview2`. Uninstalling or reinstalling can no longer delete
  cookies, sessions, or site data. On first launch after the upgrade the old
  profile is **moved, not deleted** — nothing is lost.
- The loopback proxy now refuses malformed authorities (embedded userinfo,
  control characters, non-ASCII, oversized) before DNS, caps concurrent
  connections at 256, and bounds idle tunnels and slow responses with
  timeouts, so a flood or a hung upstream cannot grow it without limit.
- Unchanged invariants: no TLS interception, no disabled certificate checks,
  scriptlets never execute (cosmetic filtering is CSS-only).

### Added

- **New Tab shortcuts**: pin the sites you actually use as tiles — add, edit,
  reorder (drag or buttons), remove, with a 5-second undo. Duplicates and
  invalid URLs are rejected; capped at 12; they survive history clears.
  Only a normal New Tab can change them; private tabs never show them.
- **Custom wallpaper**: pick any image in Settings; it is downscaled and
  re-encoded to a JPEG (max 1600×1000, 2 MiB cap) and shown behind a
  theme-aware wash on the New Tab. Hidden in private tabs.
- **Favicons in more places**: history and bookmark panel rows and New Tab
  bookmark chips now show cached favicons. (Icons appear only when the
  favicon cache has entries — an empty cache shows no icons, by design.)

### Changed

- `window.open` and `target=_blank` links now open as managed tabs instead
  of native popup windows; non-web schemes (e.g. `file:`) are refused.
- Private tabs now state in-product exactly what they do **not** isolate:
  downloads, bookmarks, the Shields counter, and the network address.

### Fixed

- Reinstalling or moving the EXE no longer silently resets your profile
  (cookies, localStorage, permissions, service workers were tied to the
  EXE path before).
- Development and installed builds now share one profile layout rooted at
  the data dir (honouring `RUSTBRAVE_DATA_DIR`).

### Known limits

- Authenticated-site compatibility (Gmail, Classroom, Docs, Meet, Discord,
  ChatGPT, Gemini, Microsoft 365) is **unverified** — no test credentials
  were available. Report issues if you hit them.
- Some YouTube ad placements are server-side and out of reach; cosmetic
  filtering stays CSS-only; no TLS interception.

**Full diff:** [604cda9...92afeb5](https://github.com/Sivxy12211/RustBrave/compare/604cda9...92afeb5)
