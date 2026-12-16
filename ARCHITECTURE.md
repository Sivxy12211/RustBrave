# Architecture

RustBrave is one native Windows process: a [tao](https://crates.io/crates/tao)
window hosting WebView2 webviews (via [wry](https://crates.io/crates/wry)),
a loopback HTTP/CONNECT proxy, and the Brave `adblock-rust` engine
([adblock](https://crates.io/crates/adblock) 0.11) — all linked into a single
~5 MB binary. There is no bundled browser engine; rendering is the system
WebView2 runtime, already on every Windows 10/11 machine.

```
┌────────────────────────── rustbrave.exe ──────────────────────────┐
│                                                                   │
│  gui.rs ─ tao window + event loop                                 │
│  ├─ chrome webview (tabs, toolbar, panels, settings)              │
│  └─ content webview per tab  ──► WebView2 engine (system)         │
│                                       │                           │
│  webview2_filter.rs ─ WebResourceRequested interception (per-tab) │
│  proxy.rs ─ loopback HTTP/CONNECT fallback proxy                  │
│  core.rs ─ address-bar resolution + blocklist decision            │
│  lists.rs ─ filter lists under <data_dir>\filters                 │
│  store.rs ─ %APPDATA%\rustbrave\*.json (atomic writes)            │
│  favicon.rs ─ favicon cache + letter tiles                        │
└───────────────────────────────────────────────────────────────────┘
```

## The two blocking layers (and why)

HTTPS traffic reaches the loopback proxy only as `CONNECT host:port`
tunnels — no path, no resource type, no initiating page. WebView2 itself
terminates TLS for its own requests, so the *earliest* reliable point
where the full URL, the resource context (script/image/fetch/...), and the
initiating tab are all known is WebView2's native
`WebResourceRequested` event (`webview2_filter.rs`).

- **Primary: native interception.** Every tab webview registers for
  `DOCUMENT`-source requests, attributed to that tab. The chrome webview
  registers profile-wide for non-`DOCUMENT` kinds (service/shared
  workers) exactly once per profile, so worker requests are counted but
  never double-attributed. A blocked request gets a synthesized empty
  403 and never reaches the proxy.
- **Fallback: loopback proxy (`proxy.rs`).** Used only when native
  interception is unavailable. Plain HTTP matches on the absolute URL;
  HTTPS matches on the CONNECT host and answers blocked tunnels with 403.

This layering is deliberate and was fixed in 2.0: a host-only CONNECT
decision cannot see a full-URL path exception, so the two layers never
"double-decide." Once native interception is active, it is the single
blocking decision and the proxy only forwards and tunnels — previously the
two could disagree and the stricter of your rules could be bypassed.

## Data flow

1. **Address bar** — `core.rs` resolves typed text to a URL (no URL
   crate; the spec defines exact outputs, e.g. `example.com` →
   `https://example.com` with no trailing slash added) and ranks local
   suggestions (history, bookmarks, shortcuts).
2. **Navigation** — `gui.rs` creates or reuses a content webview for the
   tab; the chrome webview is a single persistent layer on top.
3. **Requests** — `webview2_filter.rs` consults `core.rs` / `lists.rs`
   (Brave engine with EasyList + EasyPrivacy plus user lists) for the
   verdict; blocks are recorded per-tab and into lifetime counters.
4. **Page JS** — `src/ui/*.js` is the only JavaScript, shipped as
   browser-local files for chrome/newtab/settings/panel UI. Cosmetic
   blocking and the YouTube ad strip are exchanged via a small
   IPC script bridge; the browser contains no analytics or telemetry.
5. **Storage** — `store.rs` writes bounded JSON files
   (history ≤ 5000, bookmarks ≤ 1000, shortcuts ≤ 12) atomically to
   `%APPDATA%\rustbrave` (override with `RUSTBRAVE_DATA_DIR`); the
   WebView2 profile lives in `<data_dir>\webview2`, moved — not deleted —
   across reinstalls.

## Binaries

| Binary | Purpose |
| --- | --- |
| `rustbrave` | Launches the browser; with arguments (`resolve`, `blocked`, `shields`, `lists`, …) runs the spec-testable core headlessly and prints one line to stdout. |
| `rustbrave-gui` | GUI-only entry point for environments where the headless commands are irrelevant. |

The headless commands are the test seam: CI verifies address-bar
resolution, blocking decisions, list management, and settings round-trips
without opening a window, and `tools/verify-ui.ps1` exercises the UI
surface. Build hardening (`strip`, LTO, single codegen unit) keeps the
release binary small.

## Invariants worth knowing before contributing

- **One decision, one counter.** Each blocked request is recorded exactly
  once, by whichever layer blocks it.
- **No JavaScript frameworks.** The UI is plain HTML/CSS/JS files under
  `src/ui/`, loaded from disk — no bundler, no CDN.
- **std-only networking in the proxy** (`ureq` with rustls is used only
  for filter-list updates and favicon fetches; certificate verification
  is never disabled).
- **Bounded everything.** History, bookmarks, shortcuts, proxy
  connections, and request-header sizes all have explicit caps so a
  hostile page or corrupt file cannot make the browser unbounded.

See [spec/SPEC.md](spec/SPEC.md) for the behavioral specification and
[CONTRIBUTING.md](CONTRIBUTING.md) for the checks every change must pass.
