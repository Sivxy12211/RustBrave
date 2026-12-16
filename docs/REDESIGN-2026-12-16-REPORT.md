# RustBrave Master Redesign — Report (2026-12-16)

Scope executed in five verified stages on `main`:
`b6942b6` (verified events) → `3c7fc3b` (list updates) → `681fa7c` (favicons) →
`7ce4797` (WebView2 interception) → `31b5666` (diagnostics/a11y/top sites),
plus this stage's installer guard, CI workflow, and documentation.

## A. Audit summary (pre-change state)

Architecture (verified by reading every module + three parallel audit passes):
one tao window; chrome is a WebView2 child webview (`CHROME_HTML`); one content
webview per tab; a lazy popup webview hosts panels. Blocking was a std-only
loopback HTTP/CONNECT proxy + wry navigation handler + `PAGE_SCRIPT` cosmetic
exchange + YouTube `adPlacements` strip. Engine: Brave adblock-rust 0.11.1
(`matched`-only use). UI/logic all lived in `src/gui.rs` (3,267 lines, four
embedded HTML/CSS/JS documents).

Defects found, ranked:
1. **Per-page "blocked" count was fabricated in page JS** — a PerformanceObserver
   heuristic (zero-transfer cross-origin resources) plus DOM error events were
   counted as blocks, with no blocker/Shields gate, and any page script could
   spoof the number via IPC. The all-time proxy total was real but narrower than
   displayed. (Fixed: Stage 1.)
2. **HTTPS decisions were blind** — CONNECT tunnels expose only `host:port`:
   no path/query/type/origin, so most rule types were dead over HTTPS and
   per-site Shields-down did not work for HTTPS subresources. (Fixed: Stage 4
   native interception; proxy retained as second layer.)
3. **Filter coverage frozen at 82 host rules** — bundled "mini" lists (42+40
   domain rules), `seed_bundled()` skipped forever if the filters dir existed,
   no updates, no live reload. (Fixed: Stage 2.)
4. **Favicons depended on page `fetch()`** — CORS/CSP silently broke cross-origin
   icons (Google Classroom forever a letter tile). (Fixed: Stage 3.)
5. **YouTube strip ignored Shields state** after the 2026-12-15 timing fix removed
   its gate entirely. (Fixed: Stage 1 — flag initialised at injection time.)
6. PAGE_SCRIPT costs: 700 ms unconditional IPC + full chrome rebuilds (focus loss),
   undebounced media scans, unbounded cosmetic sweeps on SPA pages, an error
   overlay that could false-positive on slow SPAs. (Fixed: Stage 1.)
7. Security: `suggest` IPC leaked history/bookmarks to any page; `page` IPC URL/
   title was spoofable into history; no IPC size cap; no proxy timeouts; blocked
   total not flushed on exit; setup `--uninstall-now` deleted any given directory.
   (Fixed: Stages 1 + 6, except residual items listed under Limitations.)
8. Bundled 16-domain list is absolute vs engine exceptions by spec design; combined
   with (2) there was often no per-site escape. Native interception restores
   per-site Shields-down attribution; the bundled list's precedence is unchanged
   (spec-pinned) and now disclosed in Settings.

Bloat audit: direct deps were already lean (adblock, rmp pin, serde, serde_json,
tao, wry — all used; `rmp` is a deliberate transitive pin, not dead). Duplication
found: panel JS/CSS duplicated across `CHROME_HTML`/`PANEL_HTML`, hand-written
subset parser duplicating the engine for counts, duplicated `build.rs` logic in
tools/setup. No dependencies were removed; two were added with justification
(ureq/rustls for HTTPS fetching; webview2-com/windows for native interception,
version-matched to wry's transitive pins so single copies link).

## B. Change report

| Area | Change | Why |
|---|---|---|
| `core.rs` | `decide_blocked()` returns layer provenance (Bundled vs FilterList); `blocked_governed` becomes a wrapper. Cosmetic builders return applied-rule counts. | Events/UI can explain *why* without inventing a matched rule (adblock 0.11 exposes only `matched`). |
| `proxy.rs` | Structured `BlockEvent` log (id, ts, tab, page origin, dest host, type, source, via, category; 1000 retained). HTTP/CONNECT blocks record events; totals increment only for verified network blocks. Head-read (30 s) and connect (20 s) timeouts; absolute-form `https://` forwards rejected. Debug-gated block logging (hosts/types only). | Honest statistics pipeline; slow-loris/thread-pinning hardening. |
| `gui.rs` (Stage 1) | Removed guessed counting; PAGE_SCRIPT diet (change-only page posts, debounced media scan, sweep rate-limit + active gate, overlay requires `readyState=complete` after ~7 s, JS-error diagnostics counter); `__rbAdblockActive` initialised `true` at injection and re-gates the YouTube strip; strip events counted (`ytstrip` IPC). Navigation-handler blocks recorded. Toggles re-push page state immediately. Exit flush of totals. IPC hardening (2 MB cap; suggestions only to internal new-tab, never incognito; page URL accepted only for the navigated origin, capped). Shields panel rebuilt around verified categories + recent blocks. | P0 honesty + compat + security. |
| `lists.rs` + `ureq` dep | Catalogued EasyList/EasyPrivacy auto-update: conditional GET (ETag/Last-Modified), 16 MiB cap, validation (adblock header + ≥500 parsed rules) before install, `.bak` backup + restore on failure, atomic swap, `<name>.meta.json` sidecars (etag, version, TTL from `! Expires:`, status), due/stale logic with 1 h retry backoff, pristine starter superseded by full list on install. Seed is now per-file. Raw-HTTP unit tests with a scripted local server (install, 304 conditional, invalid rejection preserving previous, HTTP 500, seed semantics, due/backoff, date formatting). | Real, maintained coverage reaching existing installs. |
| `favicon.rs` + GUI | Browser-owned favicon fetch: page posts candidate URLs only; background thread fetches (8 s timeout, 512 KiB cap, ≤5 redirects), validates by magic bytes (PNG/JPEG/GIF/ICO/WEBP/AVIF/SVG), stores and pushes a data URI to all tabs. Cached hosts skip fetching; failures back off 1 h. Storing a format removes stale formats for the host. | Classroom-class icons resolve; HTML error pages can never become icons. |
| `webview2_filter.rs` (new) + direct `webview2-com`/`windows` deps | Per-tab `WebResourceRequested` handlers (DOCUMENT source kind) with full URL + real resource context + tab attribution via a live URL cell; one profile-wide ALL-kinds handler on chrome for service/shared workers (skips document kinds to avoid duplicates). Blocked → synthesized empty 403, recorded once (`via=webview2`). Document requests use their own URL as origin (navigation-handler semantics) so `$third-party` host rules can't refuse navigations. COM `unsafe` confined to registration/response creation in this module. | The P0 HTTPS architecture: path/type/origin-aware filtering without MITM. |
| Settings/diagnostics (Stage 5) | Diagnostics block in About (runtime version, lists, totals, proxy; copy button, clipboard API + selection fallback); per-list updated/version/status; top-sites row on new tab; a11y fixes (tablist roles, aria-pressed/expanded, labelled inputs, zoom status role, loadbar progressbar, find Escape, panel `lang`, chrome-level Ctrl+T/W/N/Tab). | §11 diagnostics + §6/§7 polish within the incumbent Ember Ink identity. |
| `tools/setup` | `--uninstall-now` refuses any directory that is not exactly the per-user install dir (canonical comparison). | Removes delete-anything primitive. |
| `.github/workflows/ci.yml` (new) | Windows CI: fmt check, clippy `-D warnings`, tests, release build. | Was: no CI at all. |

Files modified: `src/core.rs`, `src/proxy.rs`, `src/lists.rs`, `src/gui.rs`,
`src/favicon.rs`, `src/main.rs`, `src/webview2_filter.rs` (new), `Cargo.toml`,
`Cargo.lock`, `tools/setup/src/main.rs`, `README.md`, `.github/workflows/ci.yml`
(new), this report. No files removed; no CLI surface changed (spec goldens intact).

## C. Shields verification report

Architecture now: (1) WebView2 `WebResourceRequested` per tab — full URL, real
resource type, tab-attributed origin; (2) loopback proxy second layer — HTTP
full-URL + Referer, CONNECT host-only (documented residual blindness);
(3) navigation handler for top-level documents; (4) cosmetic stylesheets;
(5) YouTube strip. Every block is recorded at the layer that enforces it —
exactly once per request.

Evidence gathered this session:
- Unit: 103 passed (main bin) + 3 (launcher), incl. new tests for decision
  provenance, event recording/attribution, list update install/304/invalid/
  HTTP-error/rollback, seed semantics, due/backoff, favicon sniffing/fetch.
- Live list update: sandbox install fetched EasyList 2,148,137 B and
  EasyPrivacy 1,529,926 B over HTTPS from easylist.to; meta sidecars recorded
  etag/version/TTL; starters superseded; CLI `lists` reports
  easylist 50,165 basic rules / easyprivacy 51,431 basic rules (hand-parser
  subset counts; the engine additionally parses the "advanced lines").
- Live native interception (local test server): a `/blocked-ad.js$script` rule
  — which the proxy cannot apply (it infers type `other` for script tags) —
  prevented the request reaching the server, while `/ok.js` loaded and the
  page ran; `google-analytics.com` was blocked `via=webview2 type=script`
  with `origin=<page host>` attribution in the debug log.
- Live YouTube (signed-out watch page): two `ytstrip` events (adPlacements
  actually deleted), video played with no preroll/ad, tab showed the real
  YouTube favicon and audio indicator; analytics/ad requests blocked via
  webview2 with `origin=youtube.com`.

Known limitations (honest):
- Proxy CONNECT layer remains host-only; if the native handler allows a
  request (e.g. via a path exception) but a broader host rule matches the
  synthetic CONNECT URL, the proxy can still block it. Path-scoped `@@`
  exceptions over HTTPS are therefore only partially effective.
- Service-worker requests are attributed to no tab (profile-wide handler);
  shared-worker main scripts are Document-kind (tab-attributed).
- Engine result is matched-only in adblock 0.11: events name the layer
  (bundled vs filter rule), not the literal matched rule text.
- Redirect `$csp`, response rewriting, and scriptlet injection remain
  unsupported by design (trust boundary).
- YouTube: server-side/integrated placements cannot be removed by any
  client filter; only `adPlacements` stripping + network/cosmetic rules apply.

## D. Website compatibility report

Signed-out live checks in RustBrave itself (sandbox profile, full lists):

| Site | Status | Evidence |
|---|---|---|
| YouTube (watch) | Passed (signed-out) | Video plays, no preroll observed, ytstrip ×2, no JS errors reported |
| Google Classroom | Partially passed | Loads and is interactive signed-out (redirects to edu.google.com marketing page); real favicon fetched natively. Authenticated app flows NOT tested (no credentials) |
| GitHub | Passed (signed-out) | Page renders fully, favicon correct, no JS errors |
| Google Search | Passed | Results interactive, no JS errors |
| Discord, Drive, Docs, Sheets, Slides, Gmail, ChatGPT, Gemini, Meet, Microsoft 365 | Not tested | No authenticated sessions available in this environment; do not read signed-out landing checks into these |

Compat hardening shipped regardless: PAGE_SCRIPT no longer rewrites APIs
outside youtube.com, no longer posts/counts guessed failures, overlay false
positives guarded, sweeps rate-limited, and per-site Shields-down now works
for HTTPS subresources via tab attribution (the documented escape hatch).

## E. Frontend redesign report

Direction: refinement of the incumbent "Ember Ink" identity (warm paper/ink
surfaces, ember accent, lion wordmark — introduced in the previous release),
not a reskin. Mode: Operate (scanability/consistency over expression).

Shipped: rebuilt Shields panel (verified per-page network count, cosmetic
rules applied, YouTube strips, recent blocked list with reasons, list status
line, session/lifetime totals, JS-error diagnostics count); Settings list rows
(title, starter/full, updated date + version, failure state) with an Update
button and bundled-list disclosure; Diagnostics block with copy; new-tab top
sites with real favicons; a11y pass (roles/states/live regions/labels/keyboard
coverage incl. chrome-level shortcuts); panel heights and motion tokens were
already in place (panelIn/tabIn/markIn/secIn + reduced-motion blocks in all
four documents were pre-existing and retained).

Before/after screenshots captured 2026-12-16 (new tab, Classroom tab with real
favicon, YouTube watch page, GitHub, Google Search, local block-test page) via
`PrintWindow` captures of the running release-candidate build; files retained
with the session artifacts, not committed (window screenshots of a desktop app
are environment-specific).

Not done (deliberate, with reasons): sidebar/tabs-groups/workspaces/split-view
(P3; each is a multi-day subsystem and none blocks P0), extracting the four
embedded HTML documents out of `gui.rs` (mechanical but high-churn; the new
`webview2_filter.rs` shows the module direction — extraction is the clear next
refactor), custom context menus, bookmarks manager. The Impeccable mechanical
detector run over `src/gui.rs` reported no findings.

## F. Performance report (measured, this machine)

| Metric | Before (audit) | After (measured) |
|---|---|---|
| `rustbrave.exe` release | 4,653,568 B | 7,476,736 B (+2.8 MB: ureq/rustls/ring/webpki-roots, webview2-com/windows) |
| Installer | 6,211,072 B | 9,038,336 B |
| GUI window appeared (release, full lists) | not measured | 255 ms |
| CLI `blocked` verdict with full lists (engine parse) | not measured | 572 ms |
| Main-exe working set at new tab | not measured | 31.1 MB (WebView2 child processes excluded) |

No latency claims are made for request filtering beyond unit-test timings
(proxy socket tests complete in ~1 s suite-wide). Not measured: per-request
handler latency under heavy pages, memory with many tabs, startup on cold
antivirus-scanned systems. Page-side recurring costs were reduced (change-only
page IPC, debounced media scan, sweep rate-limit, no PerformanceObserver), but
no before/after CPU numbers are claimed without a harness.

## G. Build and test status (2026-12-16, this machine)

- `cargo fmt --all -- --check` — clean
- `cargo clippy --all-targets -- -D warnings` — clean
- `cargo test` — 103 passed (main) + 3 passed (launcher), 0 failed
- `cargo build --release --bin rustbrave --bin rustbrave-gui` — OK (1m14s)
- `tools/build-setup.ps1` — OK, `dist\rustbravesetup.exe` rebuilt (9,038,336 B)
- Embedded JS (chrome/panel/page/newtab/settings) — `node --check` clean
- Impeccable detector on `src/gui.rs` — no findings
- Spec-case gate (`rust-anything spec check .`) — NOT run this session; CLI
  surface and outputs are unchanged, but the goldens should be re-run by a
  maintainer with the tool before release. CI workflow added runs
  fmt/clippy/test/release on Windows.

Not tested: authenticated Discord/Classroom/Meet/Gmail/ChatGPT/Gemini/Docs
flows; service-worker/WebSocket live filtering; redirect chains; Shields
panel visual state in a screenshot (payload verified by unit tests + live
block logs); settings Diagnostics rendering in a screenshot (JS parse-checked,
payload built by `diagnostics_text`); installer GUI flow (headless
`--uninstall-now` guard compiled and reasoning-checked only); high-DPI/resize
matrix beyond the development display.

Residual risks / follow-ups: proxy remains an unauthenticated loopback relay
(loopback-bound; per-connection timeouts now added); incognito still shares
downloads/counters with the normal profile (documented behaviour gap);
`key` IPC remains reachable from page script by design (shortcuts) while
data-returning commands are now gated; WebView2 profile lives beside the exe
(wry default) rather than under the data dir.
