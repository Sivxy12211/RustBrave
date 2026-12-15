# RustBrave Total Product Upgrade — Design & Architecture Record

Date: 2026-12-15. Source of truth: this repository (`C:\Users\DanielsLPT\Documents\rustbrave`),
RustBrave 1.0.0, public at github.com/jl485002170020-bit/rustbrave.
Governing brief: user "MASTER PROMPT — RUSTBRAVE TOTAL PRODUCT UPGRADE" (inspect → plan →
implement in safe stages → test → report evidence; no questions, no mock-only work,
no claims without tests/screenshots/measurements; no commit/push without authorization).

## 1. Architecture map (verified by reading source)

Binaries:
- `rustbrave.exe` (4,486,144 B) — the real binary. No args → `gui::launch()`;
  subcommands (`resolve`, `blocked`, `lists`, `list-add/remove`, `search-url`,
  `download-name`, `theme`, `blocker`, `shields`, `tile`, `favicon-path`) are the
  testable surface used by `spec check`.
- `rustbrave-gui.exe` (359,424 B) — thin launcher shim (`src/bin/rustbrave-gui.rs`,
  windows subsystem): spawns/forwards to sibling `rustbrave.exe`.
- `rustbravesetup.exe` (6,043,648 B) — standalone installer crate `tools/setup/`
  (must stay out of the root package; a root-package bin breaks `rust-anything
  spec check` binary discovery). Built by `tools\build-setup.ps1` → `dist\`.

GUI (`src/gui.rs`, 2381 lines):
- tao 0.38.0 main window; wry 0.58.2. Chrome = one WebView2 child webview rendering
  the `CHROME_HTML` const string (hand-written HTML/CSS/JS, no framework).
  One content WebView2 control per tab (`Vec<Tab>`, `build_tab`).
- Layout constants: `TABS_AND_TOOLBAR_H=82`, `FIND_BAR_H=36`, `HISTORY_PANEL_H=320`,
  `DL_PANEL_H=320`, `SHIELDS_PANEL_H=288`, media `30 + rows*47`. `chrome_h()` adds
  panel heights and `layout()` pushes tab content down — **this is the panel bug**
  Phase 4 fixes (page must not move when a panel opens).
- IPC: `window.ipc.postMessage('<cmd>\t<rest>')`, routed in `on_ipc` by `Source`
  (Chrome/Tab(id)/Settings). Page script (`PAGE_SCRIPT`) posts `page\t{json}` and
  extracts favicons; per-tab keydown handler maps Ctrl+T/W/L/F/N/Tab.
- Panels today: history/downloads are full-width in-chrome `#panel`/`#dlpanel`
  (top:82px); shields/media are `.pop` absolute (top:86px;right:8px). All consume
  chrome height via `chrome_h()`.
- Transparency: previously tried for floating panels, reverted — WebView2 child
  webview transparency produced black compositing artifacts. Panels must be
  **opaque native popups**.

Request path (`src/proxy.rs`, 681 lines):
- Local HTTP filter proxy; wry `ProxyConfig` points WebView2 at it.
- HTTPS: CONNECT tunnels expose **host only** (no path/initiator) → decision at
  tunnel time. Plain HTTP: full URL + `Referer` available → engine check with
  source-URL attribution.
- Counters: hand-written parser (`FilterSet`/`RuleCounts` in core.rs) for rule
  counts and per-page blocked counts, not the engine.

Blocking core (`src/core.rs`):
- Brave `adblock` crate **0.11** (`default-features=false`,
  `embedded-domain-resolver`, `full-regex-handling`); `rmp = "=0.8.13"` pin.
- `SharedEngine = Arc<Mutex<adblock::Engine>>`; `lock_engine` recovers poison.
- `engine_from_texts` builds `FilterSet::new(false)` + `ParseOptions::default()`.
- `blocked_governed`: master blocker switch → bundled 16-domain absolute list
  (`bundled_blocks`, engine exceptions cannot unblock) → per-site Shields-down →
  engine check.
- YouTube ad strip: `PAGE_SCRIPT` wrapper around `ytInitialPlayerResponse`/
  fetch/XHR, gated by blocker-on + Shields-up. Fragile if YouTube changes APIs.

Storage (`src/store.rs`, `src/lists.rs`, `src/favicon.rs`):
- JSON files under `data_dir` (`RUSTBRAVE_DATA_DIR` env override, else
  `%APPDATA%\rustbrave`); atomic writes; partial JSON tolerated (defaults fill).
- Settings: theme light/dark/system (default system), blocker, shields_off,
  search_engine. Filter lists in `<data>/filters/`, seeded from
  `assets/filters/` (bundled mini EasyList/EasyPrivacy). Favicon disk cache +
  letter tiles.

Spec gate: `spec/SPEC.md` + `approved.json`, 109 cases. `rust-anything spec check .`
needs a debug build of `rustbrave`. User approves new cases (`rust-anything spec
approve`) in their own terminal — assistant never approves.

Tooling: cargo 1.100.1; `gh` at `C:\Program Files\GitHub CLI\gh.exe`.
Harness: `C:\Users\DanielsLPT\AppData\Local\Temp\opencode\rustbrave-live\`
(live-driver.ps1 — real WebView2 blocking proof; screenshot.ps1; probe-*.ps1).

## 2. Baseline measurements (pre-upgrade, release build, 2026-12-15)

Binary sizes: rustbrave.exe 4,486,144 B · rustbrave-gui.exe 359,424 B ·
rustbravesetup.exe 6,043,648 B.

Idle (new-tab page, 1264×780 window, `baseline.ps1`):

| Run | Theme | Time to window | rustbrave WS | WebView2 WS (7 procs) |
|---|---|---|---|---|
| light1 | light | 141 ms | 22.5 MB | 361.5 MB |
| light2 | light | 109 ms | 21.5 MB | 354.5 MB |
| dark1  | dark  | 103 ms | 21.4 MB | 360.6 MB |

Private memory: rustbrave ~3.6–3.9 MB; WebView2 tree ~221–227 MB.
Screenshots: `baseline-light1.png`, `baseline-dark1.png` (harness dir).
Reading: the Rust process is negligible; WebView2 (Chromium) is the floor.
Every extra webview root (e.g. a popup panel) must be measured against this.

## 3. Risks

1. `gui.rs` monolith + minified `CHROME_HTML`: redesign edits can silently break
   element IDs / IPC names. Mitigation: keep IDs and `rbIpc` messages stable;
   screenshot-verify each stage (light/dark, panels open/closed, settings, new tab).
2. Popup webview process cost: each WebView2 root adds processes/RAM. Measure
   before/after; reuse one popup webview for all panels.
3. tao popup semantics: `with_owner_window` + `with_focusable(false)` vs focusable
   panels (suggestions need keyboard). Verify DPI, activation, dismissal, and
   that page bounds never change. (tao 0.38.0 exposes `with_parent_window(HWND)`,
   `with_owner_window(HWND)`, `set_skip_taskbar`, `hwnd()`, `set_focusable`;
   wry exposes `set_bounds/set_visible/focus/focus_parent` — verified in crate source.)
4. Cosmetic CSS injection can be CSP-blocked on strict pages; best-effort only,
   never break page rendering. Must respect Shields-down and exceptions.
5. Hand-parser counts vs engine-loaded rules may diverge; `blocked` CLI + spec
   cases are the check.
6. Spec gate: new features need new cases; unapproved cases will show as pending.
   Never auto-approve; list them for the user.
7. Installer rebuild required after binary changes (`tools\build-setup.ps1`);
   release must keep exactly one asset: `rustbravesetup.exe`.
8. YouTube strip parity is best-effort; do not regress its gating.

## 4. Approaches considered

**Floating panels**
- A (chosen): reusable opaque native popup window (tao `WindowBuilder`, owner =
  main window, skip-taskbar) hosting one wry child webview; panels render inside
  it; main window layout untouched. Proven mechanism (no transparency).
- B: keep single window, overlay panels in chrome webview and merely stop
  shrinking content (content webview is a sibling — chrome cannot paint over it
  without transparency). Rejected: z-order/transparency artifacts already proven.
- C: raw WebView2 COM / DirectComposition overlay. Rejected: no COM code in repo,
  large new dependency + risk surface, no measured need.

**Interception / RustShield**
- A (chosen): keep proxy architecture; close verified gaps (cosmetic filtering
  via engine rules + injected stylesheet where the engine supports it, counter
  accuracy, CONNECT-path correctness), benchmark with the live harness.
- B: raw WebView2 `WebResourceRequested` via COM. Rejected for now: rewrite-scale
  change, new crates (`webview2-com`, `windows`), loses the proven harness;
  revisit only if measurements show proxy ceiling is the binding constraint.
- C: Tauri migration. Rejected: framework swap without measured reason; master
  prompt forbids.

## 5. Phase plan & acceptance criteria

- Phase 0 (done): audit + this record + baseline above.
- Phase 1: correct RustShield skill docs to this repo (delegated; correction log
  must exist under `rustshield/references/`).
- Phase 2: trace request path in code; fix verified gaps only; live-harness
  control/block proof; unit tests for new logic. No claim of Brave parity.
- Phase 3: premium UI — design tokens (light/dark), chrome/tabs/toolbar/new-tab/
  settings/panels restyle in CSS+HTML only (no JS framework); reduced-motion and
  keyboard states preserved; before/after screenshots.
- Phase 4: reusable opaque native popup; proof: page bounds unchanged with panel
  open (screenshot + layout assertion), focus/DPI/dismiss correct, RAM delta measured.
- Phase 5: omnibox + new-tab suggestions — local history/bookmarks first, remote
  search-suggest only behind an explicit setting (default off), ranking, keyboard
  navigation, ARIA listbox semantics, debounce + race cancellation, no fake data.
- Phase 6: `cargo fmt --check`, `cargo check`, `cargo test`,
  `cargo clippy --all-targets -- -D warnings`, `rust-anything spec check .`;
  rebuild installer; final report with before/after evidence table. No commit
  without explicit authorization.

## 6. Non-negotiables carried from the master prompt

No mockups-as-features, no fake counters/suggestions, no visual-only security,
no heavy frontend framework, no unsafe code in first-party code, existing user
data/settings survive upgrades, small reviewable changes, local checkout is truth.

## 7. Implementation addendum (2026-12-15, same day)

Order executed: Phase 4 (popup mechanism) before Phase 3 (visual redesign),
so panels were styled once. Findings that changed the design:

- **WebView2 environment sharing is mandatory.** Creating the popup webview
  failed with 0x8007139F until the builder shared the chrome webview's
  environment (`WebViewBuilderExtWindows::with_environment`). Window-style
  variants (owner/decorations/taskbar/visibility) were bisected first-all
  failed identically; the environment was the cause. Tabs still create
  their own environments successfully (loader dedup), left as-is.
- **tao `Focused` is HWND keyboard focus, not activation.** Focusing the
  popup's own webview fires `Focused(false)` on the popup window, so
  focus-loss dismissal self-triggered on every open. Dismissal is now
  explicit: Esc (webview + window level), toggles, and outside mousedown
  posted from chrome (toggle buttons exempted) and from pages.
- **Omnibox dropdown cannot live in the chrome webview** (it is only
  toolbar-high; lower content clips). It renders in the same popup under
  the measured address-bar rect, without taking focus (showing an owned
  window activates it via SW_SHOW; focus is handed back to chrome).
- **Remote suggestions fetch in Rust over plain HTTP** to Google's
  suggest endpoint: the browser JS fetch is CORS-blocked (no ACAO header)
  and there is no TLS client. DuckDuckGo's endpoint is HTTPS-only, so
  remote applies to Google/DuckDuckGo engines via Google's endpoint and
  is disclosed as such in Settings. Off by default.
- Cosmetic filtering shipped beyond the original plan (generic sweep +
  procedural CSS) after a live probe proved URL-specific-only hiding left
  generic `##` slots visible. Scriptlets remain out of scope by design.
- **Phase 1 note:** the RustShield skill folders were relocated mid-session
  to `Documents/Default Project/.opencode/skills/` by a skill-package
  replacement; that package already documents the shipped cosmetic model
  (verified, no further edits made).

Final measurements: startup/RAM idle unchanged vs baseline; popup webview
+1 process / ~+85MB only after first open; binary 4,653,568 B (+3.7%);
installer 6,211,072 B. Spec: 109/109 previously approved cases pass;
help/gui-help goldens updated (new `suggest` CLI line) and 3 new suggest
cases pass - all five await user `rust-anything spec approve`.
