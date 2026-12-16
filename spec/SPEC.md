# rustbrave

RustBrave: the fastest, lightest Brave-style browser, MAX — a single native
Rust executable with no bundled Chromium. It uses the operating system's
WebView2 engine (already on this Windows 11 machine, runtime 158) through
the wry crate, so the binary stays a few megabytes where Brave ships
hundreds. It is a clean standalone crate at
`C:\Users\DanielsLPT\Documents\rustbrave`, separate from the existing
sivbrowse/Tauri project, which stays untouched as reference.

## Inputs

- Launch arguments, and (for spec-testable core logic) headless commands —
  exact forms still open, see Open questions.
- Address-bar text typed in the GUI: a URL or a search.
- Local data files for history/bookmarks — location and format still open.

## Outputs

- A GUI browser window (tabs and address bar — exact v1 set still open).
- Headless commands print their result to stdout, one line, exit 0 — exact
  commands still open.
- Local data files it writes (history/bookmarks) — still open.
- Measured proof it is lightest: release binary size and RAM compared
  against Brave/Edge on this machine (reported, not a spec case).

## Errors

Not decided yet — invalid address-bar input, offline pages, and a missing
WebView2 runtime each need a decided message/page/exit code.
See Open questions.

## Out of scope

Proposed, pending your answers below — not yet decided:

- Forking Chromium/Brave or writing our own rendering engine (Servo etc.).
- Chrome Web Store / browser extensions, account sync, mobile/Android.
- Any JavaScript/TypeScript or CSS-framework frontend: pure Rust UI.

## REA evidence — installed Brave 159.1.101.63 (static only, no execution)

- Identity: `brave.exe` 4,706,384 bytes, x86-64 PE32+, SHA-256
  `613357cca980d87a4856d395847862ca12f9be44d2e0ee653bf87bd9592b699d`
  (imports ev_633d042c…, resources ev_013d0885…, certs ev_b2aa52d8…).
- Observation: the launcher statically imports only `chrome_elf.dll`
  (5 functions incl. `IsBrowserProcess`, `SignalInitializeCrashReporting`),
  KERNEL32, ntdll and VERSION; 12 further DLLs are delay-loaded. The real
  browser engine is not in brave.exe.
- Observation: the install payload under `159.1.101.63\` is dominated by
  `chrome.dll` (327.6 MB) and `brave_resources.pak` (26.6 MB). Directory
  inventory examined 1174/1174 entries, complete within that view
  (ev_4d5ca3d1…, parent ev_5d07d049…).
- Observation: brave.exe carries a PKCS#7 Authenticode block (DigiCert
  chain structurally decoded; signature validity NOT verified by REA).
- Inference for RustBrave: Brave's weight is the bundled Chromium payload.
  RustBrave's lightness comes from using the OS WebView2 engine instead of
  shipping one — and, by the approved privacy defaults, deliberately
  omitting Brave's crash-reporting behaviour.
- Unknowns after round 1 (not inspected, not claimed): Shields blocklist
  domains/rules inside chrome.dll / brave_resources.pak, and any runtime
  behaviour. A later, specific REA question would need a bounded search of
  those files; full decompilation of chrome.dll is out of scope for v1.

### REA round 2 — chrome.dll target-free PE evidence (static only)

- Identity: `chrome.dll` 343,489,104 bytes, x86-64 PE32+, image base
  `0x180000000`, SHA-256
  `70d9076db0829c37e9a402ce6f05abae0ea87b84b1e098a4b0121b7a7c4934b7`.
- Imports (ev_5400b167…, coverage complete): 9 static DLLs / 548 functions
  (KERNEL32 394, WS2_32 52, CRYPT32 26, WINMM 31, chrome_elf 16, ntdll 14,
  RASAPI32 11, VERSION 3, DWrite 1) and 57 delay-load DLLs / 783 functions
  (USER32 231, ADVAPI32 102, GDI32 95, ole32, SHELL32, MF/MFPlat/d3d11/
  d3d12/dxgi media+GPU, WINHTTP/WININET, ESENT, wevtapi, among others).
  Rows show the import directories only; bound/reachable-at-runtime is
  not established.
- Exports (ev_f9529a4d…, complete, 27): `ChromeMain`,
  `CrashForExceptionInNonABICompliantCodeRange`, `GetHandleVerifier`,
  `IsSandboxedProcess`, the Argon2 family (`argon2_*`, `argon2d_*`,
  `argon2i_*`, `argon2id_*`) and `sqlite3_dbdata_init`. Everything else
  in the engine is internal to the DLL.
- Resources (ev_750da612…, complete): 117 resources in 127 directories —
  cursor/icon/message-table/dialog/version/manifest types and
  `WEVT_TEMPLATE` entries; 28 icon groups.
- Signing (ev_706f65b5…): one PKCS#7 block; signer subject
  `Brave Software, Inc.` (San Francisco) under DigiCert Trusted G4 Code
  Signing CA chain with countersignature. Structurally decoded only;
  signature validity NOT verified.
- Load config (ev_7f66e59a…): security cookie present, Guard CF
  check/dispatch pointers present, 6 TLS callbacks; SE handler table
  absent (x64 unwind instead).
- Hardening (ev_5440df51…, observed DllCharacteristics/GuardFlags):
  dynamic base, high-entropy VA, NX compat and Guard CF enabled;
  force integrity and NO_SEH disabled. CFG-instrumented is a linker
  claim in the flags, not proof checks execute.
- `brave_resources.pak` (26.6 MB): REA `inspect_artifact` rejected it as
  unsupported binary format — a bounded negative; contents not claimed.
- Strings status update: Ghidra 12.2 is now installed (nested at
  `C:\Ghidra\ghidra_12.2_PUBLIC\ghidra_12.2_PUBLIC`), JDK 25.0.5 was
  installed via winget (Ghidra 12.2 requires JDK 25+; machine had 21),
  and REA config in `opencode.json` now points at both with a
  30-minute startup budget. The Ghidra provider reports available
  (MCP post-restart and REA CLI agree). Launcher `brave.exe` analyzed
  successfully via REA CLI (ev_ab436688…: 9,695 procedures, 3,776
  defined strings, PDB chrome.exe.pdb referenced). A first
  `chrome.dll` strings search was killed by a 20-minute shell cap
  mid-import and a second by an OpenCode server restart; relaunched
  in background with a 90-minute REA startup budget — results pending,
  Shields domains still UNKNOWN until it lands. The `.pak` raw-binary
  route is definitively rejected: Windows Ghidra P0 accepts only PE,
  DOS MZ, and raw 6502 targets (`target_format_unsupported`).
- Interim fast raw byte scan of chrome.dll (NOT REA/Ghidra evidence:
  PE-aware mmap substring scan, seconds; Ghidra tailored import still
  running in background for defined-string confirmation): `doubleclick`
  20 ascii hits incl. a `.rdata` domain table (`doubleclick.net` beside
  google.com/youtube.com/gstatic.com/googlesyndication.com/
  google-analytics.com) and a `thirdParties.Google/Doubleclick Ads.blocked`
  dataset string; `google-analytics` 3 hits incl. a collector JSON
  (`has_same_origin_collector`) and detector regexes naming
  `google-analytics.com/(ga|urchin|analytics).js` and gtag.js;
  `googlesyndication` 8 hits (same domain tables + detector regexes);
  `adblock` 206 hits (most code-byte/symbol fragments; real `.rdata`
  hits incl. `brave.shields.adblock_only_mode_prompt_dismissed` and
  `Brave.Adblock.ShouldBlockRequest`); `easylist` 2 hits naming the
  `Easylist-Cookie List` default list source and `brave://adblock`;
  `shields` 386 hits (brave_shields symbols, `brave_shields.mojom`
  interfaces, block-all-cookies setting strings). UTF-16LE: only
  adblock/shields hits. Whether the embedded domain tables are Brave's
  adblock filter rules is UNKNOWN — contexts resemble fingerprinting /
  telemetry datasets; do not claim them as Shields lists.
- REA launcher defined-strings (Ghidra 12.2 via CLI, snapshot reuse):
  `adblock` = 2 hits (ev_95d104fe…: `brave.adblock` @0x1403be488,
  AdBlock Custom Resources value-store path @0x1403dd530); `shields` =
  0 defined-string hits in the launcher (ev_8077c730…).
- Correction to an earlier note in this ledger: REA **does** expose an
  analyzer-trimming knob — `REA_GHIDRA_DISABLED_ANALYZERS` (comma-
  separated Ghidra analyzer names, at most 32, pattern
  `^[A-Za-z0-9][A-Za-z0-9 ._-]*$`), intended to skip expensive
  analyzers such as `Decompiler Parameter ID`, `Stack`,
  `Apply Data Archives`, `Function ID`. The prior "no trimming knob"
  statement was wrong.
- REA project reuse (`REA_GHIDRA_PROJECT_PATH` + `REA_GHIDRA_PROGRAM_NAME`,
  existing-project-private-copy mode) is **unsupported on Windows**:
  smoke-tested against an imported launcher project, REA returned
  `provider_unavailable` / `unsupported_host` with "An existing Ghidra
  project cannot be opened on the Windows launch path." Consequence:
  every REA `search` on this host re-imports and re-analyzes the target,
  and `--snapshot` caches query results, not the analyzed program.
- Ghidra-direct fallback (not REA; labeled accordingly): `analyzeHeadless`
  import of chrome.dll with `-noanalysis` succeeded (project
  `ChromeStrings`, 343 MB, imports in minutes). A string-only analysis
  preset (`-preScript StringOnlyAnalysis.java`, disables every top-level
  analyzer except `ASCII Strings`) is being applied; first attempt failed
  because `-preScript` does not resolve absolute paths (needs
  `-scriptPath <dir>` + script name) and headless silently fell through
  to full analysis, which was killed. Relaunched with `-scriptPath`.
  String matches from this route are Ghidra-defined-string evidence but
  **not** REA evidence IDs.
- Ghidra-direct result (string-only analysis): after the analyzed import,
  the pass itself took **17 s** (`ASCII Strings` 17.5 s; 34 top-level
  analyzers disabled, incl. `Decompiler Parameter ID`, `Stack`,
  `Apply Data Archives`, `Function ID`, PDB/DWARF, and the new
  `Demangler Rust` / `Rust String Analyzer`). 2,085,230 defined data
  items scanned; 605 keyword matches: `doubleclick` 19,
  `google-analytics` 3, `googlesyndication` 6, `adblock` 201,
  `easylist` 2, `shields` 374. Key defined strings (VA):
  `shields/filters` @0x191df90a0 (on-disk filter-list component dir);
  `adblock-data.s3.brave.com` @0x191f63bd8 (list CDN);
  `Brave.Adblock.ShouldBlockRequest` @0x191dfc610;
  `brave.shields.adblock_only_mode_prompt_dismissed|enabled`;
  `thirdParties.Google/Doubleclick Ads.blocked` @0x193344610;
  `Treat 'Easylist-Cookie List' as a default list source` @0x19283a2c8
  and its regional-toggle description @0x19283a300;
  `brave_adblock.*` WebUI APIs (getRegionalLists, enableFilterList,
  submit/refresh/deleteSubscription, updateCustomFilters, updateFilterLists)
  and `brave_shields.mojom.{BraveShieldsHost,PanelHandler,DataHandler,UIHandler}`.
- REA cross-confirmation (same address set, REA-grade): evidence
  `ev_6a6247e5fc55a77a2b4cf399ca02b83292b97eace5347b43c3c061af7cd9e4c0`,
  operation `search_strings`, exit 0, 30 matches, using
  `REA_GHIDRA_DISABLED_ANALYZERS` (31 names; parentheses are rejected by
  its name pattern) plus `--mode regex` for
  `doubleclick|googlesyndication|google-analytics|easylist|shields/filters|adblock-data`
  in one import. Match addresses equal the Ghidra-direct dump
  (`shields/filters` @0x191df90a0, `adblock-data.s3.brave.com`
  @0x191f63bd8, Easylist pairs @0x19283a2c8/0x19283a300, settings key
  `thirdParties.Google/Doubleclick Ads.blocked` @0x193344610, domain-table
  entries from 0x1938b7350). One string not in the first dump:
  `Reveals adblock filter list components in brave://settings/shields/filters
  that would normally be hidden.` @0x19283a900.
- Sorted 416-domain table @0x1938b7350–0x1938b9040 (0x1CF0 bytes):
  `ad.doubleclick.net, adgoogle.net, admeld.com, admob.*, doubleclick.*,
  fls/g.doubleclick.net, google.* (country TLDs), googleadservices.com,
  googleadsserving.cn, googlesource.com, redirector.googlevideo.com,
  youtu.be, youtube.* , ytimg.com`. Membership and sorting match a
  Google/Doubleclick-owned domain dataset for the Shields
  "block third-party Google/Doubleclick ads" control — it is NOT
  evidence of EasyList/filter-rule content and must not be cited as
  Brave's adblock filter lists. The list sits in `.rdata` beside
  WebSocket strings; adjacency to `thirdParties…blocked` is semantic,
  not a proven code reference.
- Consequence for RustBrave: none required now. v1's 16-domain blocking
  lite remains the approved scope; Brave's real model is subscription
  filter lists downloaded from `adblock-data.s3.brave.com` into a
  `shields/filters` component, parsed and applied per-request in C++.
  A blocking-v2 (list subscriptions) would need a spec round approved in
  the user's terminal before any code; not proposed here.
- Round-3 artifacts (kept under `spec/`): `rea-round3-evidence.json`
  (full REA envelope, 30 matches, 15 KB), `rea-round3-google-domain-table.txt`
  (416 domains with VAs), `rea-ghidra-scripts/` (StringOnlyAnalysis.java,
  DumpStringMatches.java, DumpStringsInRange.java — reproducible method).
  Temp Ghidra projects (1.7 GB) were deleted after archiving.
- Inference for RustBrave: Brave is one monolithic engine DLL (27 exports)
  pulling a broad OS surface at delay-load time. RustBrave inverts this:
  one 0.96 MB binary over the OS WebView2 engine. Round-2 evidence does
  not change the v1 architecture or its approved privacy defaults.

### Shields v2 (v1.3) — filter lists with real subresource blocking (approved, implemented, verified)

- Why: v1's blocking lite only cancels top-level navigations. Round-3
  evidence shows Brave's model is filter lists applied per request. wry
  exposes no request-interception API, and raw WebView2 COM needs unsafe
  code that `spec check` rejects. The safe route found in the pinned wry
  0.58.2 source: `WebViewBuilder::with_proxy_config` on Windows appends
  `--proxy-server=http://<host>:<port>` to WebView2's browser arguments
  (`src/webview2/mod.rs`, `create_environment`), and Microsoft's WebView2
  flag list documents `proxy-server` as a supported switch that overrides
  system proxy settings for HTTP and HTTPS. So RustBrave can run a local
  HTTP CONNECT proxy and block subresources by host without unsafe code
  and without adding a crate.
- Storage: `%APPDATA%\rustbrave\filters\<name>.txt` (or
  `RUSTBRAVE_DATA_DIR\filters`). Each `.txt` file (extension compared
  case-insensitively) is one enabled list, read in ASCII name order — the
  directory is the enable/disable switch. Names are ASCII letters,
  digits, `.`, `_`, `-`, 1–64 chars; other files are ignored.
  `list-add` overwrites an existing list of the same name (the update
  path). No `settings.json` change, so approved v1/v1.1/v1.2 cases keep
  their behaviour once pointed at an isolated data dir.
- Rule subset (EasyList-compatible, deliberately small): blank lines, `!`
  comments, `[Adblock…]` headers and `#` comments (when not a cosmetic
  marker) are ignored uncounted. A rule containing `$` options, a
  `/regex/` form, a cosmetic marker (`##`, `#@#`, `#$#`, `#?#`), ASCII
  whitespace, a leftover `|`, or an empty pattern is skipped and counted;
  hosts-file entries fall under whitespace and are skipped, never guessed.
  Supported: `@@` exceptions, `||host...` host anchors (host plus any
  subdomain at a dot boundary), start `|`, end `|`, `*` wildcard, `^`
  separator (any character except ASCII letter/digit, `_`, `-`, `.`, `%`,
  or end of URL) and plain substrings. ASCII case-insensitive.
- Precedence: any matching exception allows; otherwise any matching block
  rule blocks. The bundled v1 blocklist stays absolute; a list `@@`
  exception does not override it. Lists are read fresh by `blocked` and
  `lists`, and once at GUI startup (restart to apply a list change).
- Proxy: started only when at least one loaded list has a blocking rule.
  HTTPS is matched by CONNECT host as `https://<host>/` (no TLS
  interception, so path rules apply only to plain HTTP and to main-frame
  navigations); plain HTTP is matched on the absolute URL. The bundled v1
  blocklist applies to proxied requests too. Blocked requests get
  `403 Forbidden`; allowed ones are tunneled byte-for-byte. If binding
  fails the GUI logs it and runs without the proxy;
  `RUSTBRAVE_NO_PROXY=1` force-disables it.
- Stated limits, not hidden: no cosmetic filtering; `$` options are
  skipped, not approximated; no TLS interception; no automatic
  subscription download/update yet (import local list files; the
  download/update round needs a network-dependency decision); the proxy
  sees HTTP URLs and HTTPS hostnames in memory only; one thread per
  connection side.
- CLI: `rustbrave lists` prints one line per readable list in ASCII name
  order, `name: 1 rule, 0 skipped` (the word `rules` unless the count is
  exactly 1), or `name: unreadable` for a file that cannot be read as
  UTF-8, or `no lists` when none; `rustbrave list-add <path>` copies the
  file to `filters/<name>.txt` (overwriting) and prints
  `added <name>: N rules, M skipped`; `rustbrave list-remove <name>`
  deletes it and prints `removed <name>`; `blocked <url>` also consults
  the lists. `--help` lists the three new commands.
- CLI errors (exit 2, stderr): `rustbrave list-add: missing path`,
  `rustbrave list-add: cannot read: <path>`,
  `rustbrave list-add: invalid list name: <name>`,
  `rustbrave list-remove: missing name`,
  `rustbrave list-remove: unknown list: <name>`. Names are validated the
  same way on add and remove; an invalid remove name is reported as
  unknown. Disk failures are reported as `rustbrave list-add: cannot
  write: <name>` and `rustbrave list-remove: cannot remove: <name>`.
- Proof plan: cargo tests for the parser, matcher (domain/subdomain/
  suffix trap/separator/exception/globs/anchors/skips/case), list
  add/remove and unreadable lists, and a real loopback proxy run (blocked
  CONNECT and HTTP get 403; allowed CONNECT tunnels to a local echo
  server; allowed HTTP forwards a local response). Live WebView2 routing
  check is disclosed as manual, like downloads.
- Cases drafted: 22 new — `filter-domain-blocked`,
  `filter-subdomain-blocked`, `filter-suffix-trap`,
  `filter-separator-end`, `filter-path-glob`, `filter-exception`,
  `filter-plain`, `filter-anchors`, `filter-end-anchor-trap`,
  `filter-options-not-applied`, `filter-case`, `lists-none`,
  `lists-two`, `lists-skipped`, `lists-invalid`, `list-add`,
  `list-add-missing`, `list-add-unreadable`, `list-add-bad-name`,
  `list-remove-missing`, `list-remove-unknown`, `list-remove-ok`.
  Because lists now live in the data dir, 14 approved cases also gain
  `RUSTBRAVE_DATA_DIR=data` so they never read the real profile:
  `blocked-allowed`, `blocked-subdomain`, `blocked-suffix-trap`,
  `blocked-tracker`, and the 10 non-empty `resolve-*` cases. `help` and
  `gui-help` gain the three commands. All 38 changed or new cases are
  approved in your terminal.
- Plan (steps): parser+matcher → list storage/CLI → proxy+GUI wiring →
  cargo tests → `spec check` → live check → report. No app code until the
  cases are approved in your terminal.
- Result (2026-12-14, this machine, WebView2 158): 74 of 74 approved cases
  pass `spec check` (fmt, clippy `-D warnings`, cargo test, no unsafe, no
  placeholders). 57 cargo tests pass (54 binary + 3 launcher).
- Live WebView2-to-proxy proof, with two identical runs differing only in
  the filter directory:
  - control, no lists: page reported `loaded`, tracker server was reached,
    no proxy line in stderr — an unfiltered run really loads the tracker.
  - block, `filters/easylist.txt` = `||localtest.me^`: stderr
    `[rustbrave] filter proxy listening on 127.0.0.1:53225`; page reported
    `blocked`; tracker server was never reached; 0 leftover
    `msedgewebview2` processes after both runs.
  - Why `localtest.me`: Chromium implicitly bypasses proxies for
    `localhost` and literal loopback, so a loopback tracker would not prove
    proxying. `localtest.me` resolves to 127.0.0.1 but is not on that
    bypass list, and only the blocked run fails to reach it.
  - Harness (manual, temporary, not shipped): local page server + tracker
    server, test page with an `<img>` to the tracker and an onload/onerror
    beacon; the address bar was driven through UI Automation. The only
    browser difference between runs was the list file.
- UI: chrome controls are inline SVG symbols (13 icons, Lucide-style
  geometry, currentColor, no icon font, no files, no requests, no new
  crate); tab close, star, history, find, downloads, settings and zoom all
  use them. Release sizes as of the v1.6 round (2026-12-14):
  `rustbrave.exe` 4,486,144 bytes (4.28 MiB), launcher 359,424 bytes
  (includes the logo icon/resources, v1.5 shields/media code, and
  the adblock engine).

### UI polish round (2026-12-14, approved direction, verified)

- Motion: named-property transitions only, ≤150 ms — `background-color`/
  `color`/`border-color`/`box-shadow` at .12s, `transform: scale` at .15s
  on `:active` presses; `prefers-reduced-motion: reduce` disables the
  panel entrance animation and all transforms; panels enter with
  `panelIn .18s ease-out`.
- Focus: `:focus-visible` outline `#1a73e8` on toolbar buttons, tab
  close, newtab input and go button — keyboard-only navigation shows a
  visible ring, mouse clicks do not.
- Layout fix: history/find/downloads panels sat at `top:34px`,
  covering the very buttons that toggle them; moved to `top:82px`
  (find offsets to `118px` via `body.find-open`), plus
  `border-bottom:1px solid #dadce0` so open panels read as attached.
- Tabs: hover states, `.tabclose:active` press scale, `min-width:0`
  with ellipsis overflow so long titles shrink instead of pushing.
- New tab page: search input and go button got focus rings and press
  states matching the toolbar.
- Window floor: `with_min_inner_size(640.0, 420.0)` logical.
- Verification (temporary UIA harness, not shipped; screenshots kept):
  default/history-open/history-closed/hover/press/downloads-open/
  downloads-closed/focus/min-size all captured and reviewed — icons
  crisp at 1.25 DPI, panel opens below its toolbar button and toggles
  back closed, focus ring and pressed scale visible, min-size layout
  intact. Min floor confirmed at the Win32 level: `WM_GETMINMAXINFO`
  reports min track 818×572 physical = 800×525 client (640×420 logical
  at 125% + frame). Every click guarded by a `WindowFromPoint`/
  `GetAncestor` hit-test against the app HWND with the window
  HWND_TOPMOST. After the round: `cargo test` 57 pass, clippy clean,
  `spec check` 74/74, release rebuilt at the sizes above.

### v1.4 — dark mode, settings page, favicons, loading UI, keyboard essentials (approved, implemented, verified)

- User-selected scope (2026-12-14): dark mode Light/Dark/System; full
  settings page replacing the gear panel; real favicons in tabs with a
  letter-tile fallback, downloaded and cached so they work offline; a
  loading progress bar plus tab spinner; more CSS animations; Ctrl+L and
  the Ctrl+T/W/Tab keyboard set.
- Theme system: every internal HTML surface (chrome bar, tab strip,
  panels, new tab, error page, new settings page) moves to CSS variables
  under `html[data-theme="light"|"dark"]`. Dark palette follows Brave's
  dark chrome (near-#202124 surfaces, same #1a73e8 accent, white text).
  `settings.json` gains `"theme": "light" | "dark" | "system"`, default
  `system`. `system` resolves via the Windows registry
  (`AppsUseLightTheme`) at startup and when the setting is re-applied;
  the CLI prints the stored value only, resolution is GUI-side
  (disclosed, registry reads are not sandbox-deterministic). Theme
  changes apply live via script attribute swap — no restart, no rebuild,
  no flicker. Web page content itself is never forced dark: WebView2
  exposes no API for that (disclosed, same honesty rule as
  download-cancel).
- Settings page: new internal page `rustbrave://settings` rendered in
  the page area like the new-tab page; the gear button navigates to it.
  Sections: Appearance (theme radio), Search engine (moved from the old
  panel), Privacy (blocklist on/off + list overview + folder note),
  Clear browsing data (history / downloads list / favicon cache, one
  Clear button), About (version, engine, sizes). Same settings store,
  atomic writes, corrupt-file silent-fallback precedent.
- Favicons: on page load finish, a small script in the page extracts the
  icon URL (`link[rel~=icon]`, else `<origin>/favicon.ico`; `data:`/
  `javascript:` hrefs rejected — http(s) only) and — because the page can
  reach its own origin — fetches the icon itself same-origin, then hands
  the bytes to Rust as a base64 `data:` URL over the existing IPC channel
  (`fav`). Rust never fetches URLs itself: std has no TLS client, so a
  Rust-side fetch would silently lose all https icons; a cross-origin
  icon that fails CORS (or no icon at all) falls back to the letter tile.
  On success Rust caches the bytes at
  `%APPDATA%\rustbrave\favicons\<host>.<ext>` (SVG preferred when
  offered, .ico/.png accepted), then shows it in the tab as a base64
  `data:` URI. Cache key = URL host, lowercased, leading `www.` stripped
  (same keying as tiles). Subsequent/offline visits load from cache.
  Fetch timeout 5 s, failure silent. Cache is LRU-capped at 2 MB.
  Incognito tabs read the cache but never write it. Letter-tile fallback:
  colored circle + first character of the keyed host, `?` when it is not
  alphanumeric; color from a fixed 12-color palette indexed by FNV-1a
  32-bit of the keyed host (palette and example hashes pinned in cases).
- Loading UI: wry 0.58.2 `with_on_page_load_handler` (`PageLoadEvent::
  Started`/`Finished`) drives a thin indeterminate progress bar across
  the top of the page area plus a spinner replacing the loading tab's
  favicon. New-tab, settings and error pages never spin. Verified caveat
  (2026-12-14): wry maps `Started` to WebView2's `ContentLoading`, which
  does not fire for every navigation (e.g. a re-issued navigation while
  one is in flight). The app therefore also marks the active tab
  loading when it initiates a navigation itself (`load_url` success in
  navigate_active, and `reload`), cleared by `Finished`;
  `on_page_load` stays idempotent (`tab.loading == started` → no-op), so
  a real `Started` event changes nothing.
- Animations (CSS only, ≤250 ms, `prefers-reduced-motion: reduce`
  always wins): tab open/close transitions, panel exit transition,
  theme color cross-fade, new-tab mark stagger, settings section
  fade-slide, progress-bar slide and fade-out.
- Keyboard: page-keydown IPC (the Ctrl+Shift+N path) gains Ctrl+T (new
  tab), Ctrl+W (close tab), Ctrl+Tab / Ctrl+Shift+Tab (cycle),
  Ctrl+L (focus address bar, select all).
- New CLI (sandbox-provable parts only): `theme [light|dark|system]`
  prints the stored theme (missing/corrupt settings → `system`) or sets
  it atomically preserving the engine (case-insensitive input, stored
  lowercase; bad value → stderr exit 2). `tile <host>` prints
  `<letter> <#hex>`; missing host → stderr exit 2. `favicon-path <url>`
  prints `cached <filename>` for a cached host or stderr exit 2 (absent
  resource, list-remove precedent); missing URL → stderr exit 2.
  Favicon fetching/extracting, settings-page GUI, theme resolution,
  loading bar and keyboard behaviour are proven by cargo tests + live
  GUI checks, disclosed like the store. `--help` gains the three lines,
  so `help` and `gui-help` are re-approved.
- 16 new cases: theme-none-default, theme-set-dark, theme-set-light,
  theme-set-system, theme-upper, theme-bad-value, theme-corrupt-fallback,
  tile-basic, tile-www, tile-upper, tile-numeric, tile-weird, tile-empty,
  favicon-path-hit, favicon-path-miss, favicon-path-missing-url.
- Plan (steps): settings store + theme CLI → favicon cache + tile CLI +
  favicon-path CLI → cargo tests → GUI theming + settings page →
  favicon display + loading bar + keyboard + animations → `spec check`
  → live UIA check → report. No app code until the cases are approved
  in your terminal.
- Verification (2026-12-14, approved cases 90/90, temporary UIA harness
  in the live dir, not shipped): `cargo test` 66 pass, clippy clean with
  `-D warnings`, no unsafe, no placeholders; release `rustbrave.exe`
  1,357,312 bytes (1.29 MiB), launcher 238,592. Live checks (window
  1264×780 physical at 125% + title bar, every click guarded by
  `WindowFromPoint`/`GetAncestor` hit-test with the window HWND_TOPMOST):
  default theme follows registry dark (mean luma 38.2); Light applies
  live (luma 230.4); Dark (43.3); Follow system resolves to registry
  dark (43.3); theme persisted in settings.json. Favicon fetched by the
  page over IPC and cached on disk (`favicons\127.0.0.1.svg`); letter
  tile fallback captured. Loading bar: seen full-width at the chrome
  bottom edge during a 3 s load and gone after it (burst-frame check +
  harness check; note the focused address field's 1 px `--focus` border
  also matches the accent color detector, so the harness detector only
  counts accent pixels outside the input's extent). Tab spinner replaced
  the favicon while loading in the same shots. Ctrl+T / Ctrl+Tab /
  Ctrl+L verified by keyboard harness. Min floor still 818×572 physical.

### Logo (2026-12-14, verified)

- Source: `assets/logo.png` (transparent rusty lion-shield emblem,
  1196×1315). Derived assets are generated by `tools/make-assets.ps1`
  (PowerShell + GDI+; a build-time generator, not runtime code): trim to
  content, pad square, then `assets/logo-256.png` (in-app display),
  `assets/logo-64.rgba` (raw RGBA for the tao window icon), and
  `assets/rustbrave.ico` (7 PNG-compressed sizes, 256→16).
- `build.rs` (std-only, zero new crates) locates the Windows SDK
  `rc.exe`, compiles `assets/rustbrave.rc` (app icon + version info:
  ProductName "RustBrave", FileDescription "RustBrave Browser",
  version 0.1.0.0) and passes the `.res` to both binaries via
  `cargo:rustc-link-arg`; if rc.exe is missing or fails it warns and
  the build continues without resources. Gotcha (verified): the
  version block must start `1 VERSIONINFO`; the
  `VS_VERSION_INFO VERSIONINFO` form makes rc emit a string-typed
  resource that Windows version APIs cannot find.
- Display: new-tab page logo (112 px above the title, markIn entrance,
  disabled under `prefers-reduced-motion`), settings About logo (72 px),
  title-bar/taskbar icon from the embedded 64×64 RGBA, Explorer icon
  from the embedded RT_ICON. In-app images ride the existing
  `favicon::base64_encode` as data URIs computed once via OnceLock.
- Verification (2026-12-14): `ExtractAssociatedIcon` returns the lion
  from both exes; `FileVersionInfo` reads the version strings; live UI
  harness re-passed in full (`ALL V14 UI CHECKS PASSED`) with the logo
  pixel-verified on the new-tab page (5,157 rusty-orange px in the logo
  zone vs 0 in a control zone) and in the title bar (107 px in the
  corner); the settings About logo uses the identical data-URI path
  (below the fold in harness shots, not pixel-verified). `spec check`
  90/90, clippy `-D warnings` clean, 66 tests pass. Release sizes now
  `rustbrave.exe` 1,581,568 bytes, launcher 359,424 bytes (the icon
  resources land in both exes; the display PNG/RGBA code-embed only in
  the main exe).
- Publishing to GitHub deliberately deferred pending the user's go
  signal; repo files (README/LICENSE) come with that step.

### v1.5 — Brave-style Shields: default-on blocking, per-site toggle + counts, media controls, call permissions (approved, implemented, verified)

- User-selected scope (2026-12-14): ad/tracker blocking like Brave,
  toggleable, with blocked counts (reference: Brave Shields panel);
  essential Brave features organised so the top bar stays clean, light
  and premium (no clutter); audio controls (per-tab speaker/mute/volume);
  screen sharing in calls/Meet with tab-or-screen choice. Priority:
  ad blocking.
- Blocking baseline (v1.3/v1.4, verified): `core::BLOCKLIST` (16 bundled
  domains, absolute against list exceptions) + user EasyList-subset
  lists from `<data>/filters/*.txt` (`||host^`, wildcards, `@@`
  exceptions; `$options`/`##` cosmetic/regex rules skipped), enforced
  by the std CONNECT/HTTP proxy plus a top-level navigation check.
  Gaps: the proxy only starts when user lists contain blocks, so out
  of the box almost nothing blocks; no shipped lists; no UI; no counts.
- Default-on blocking:
  - Bundled starter lists ship in `assets/filters/`
    (`easylist-mini.txt`, `easyprivacy-mini.txt` — curated `||domain^`
    rules for the major ad/tracker networks, parser-supported subset
    only, zero skipped rules by construction). On GUI startup only, if
    `<data>/filters` does not exist, both files are seeded there
    (removable via `list-remove` like any list). CLI paths never seed,
    so existing sandbox goldens stay pure.
  - The filter proxy now starts whenever the bundled blocklist is
    non-empty (always), regardless of user lists;
    `RUSTBRAVE_NO_PROXY=1` still disables it. Live toggles consult
    shared state per request — no webview recreation, no restart.
  - Global toggle: `settings.json "blocker": "on" | "off"` (default
    on; garbage falls back to on, theme precedent). Off = proxy
    forwards everything, nav handler allows, `blocked` prints
    allowed. CLI: `rustbrave blocker [on|off]` (bare prints `on`/`off`;
    set prints `rustbrave blocker: set to off`; bad value → stderr
    exit 2).
- Shields per site:
  - `settings.json "shields_off": [host, ...]`, hosts keyed lowercase
    with leading `www.` stripped (same keying as favicons/tiles). CLI:
    `rustbrave shields <url> [up|down]` (bare prints `up`/`down` for
    that keyed host; set prints `rustbrave shields: <host> set to
    down`; missing URL / invalid URL / bad value → stderr exit 2).
    Bare hosts accepted as well as URLs.
  - Semantics (honest best-effort, disclosed in panel copy): shields
    down for H unblocks (a) top-level navigations to H, (b) HTTP
    subresources whose Referer host keys to H, (c) CONNECT requests
    to H itself. HTTPS subresources to third-party trackers on page
    H cannot be attributed by a CONNECT proxy and stay blocked.
    Engine-level interception would fix attribution but wry 0.58.2
    does not expose WebView2 `WebResourceRequested` (verified in
    pinned source) and raw COM needs unsafe (banned). Brave-exact
    per-frame semantics are therefore not achievable in this stack.
    Shields-down is a deliberate user decision and overrides even
    the bundled list for matching requests (list `@@` exceptions
    still cannot).
  - UI: ONE shield button inside the address bar's right end (Brave's
    lion position — no new toolbar row, no clutter). Panel mirrors
    the reference: keyed host, "Shields up/down for this site" +
    toggle switch, blocked-on-this-page count, all-time total,
    "If this site seems broken, try Shields down." note, Advanced
    options → settings Privacy. Disabled on new-tab/settings/error
    pages. Toggling persists and applies to subsequent requests
    immediately (no forced reload).
- Counting:
  - The proxy increments exact counters on every 403: session and
    lifetime (`settings.json "blocked_total"`, u64, flushed to disk
    by the UI thread on panel/settings renders — single-writer
    atomic-JSON precedent). Shown in the panel and in settings
    Privacy ("Blocked N trackers & ads all time").
  - Per-page count: the injected page script counts failed
    cross-origin resource loads for the current page this visit
    (PerformanceObserver zero-transfer entries; proxy 403s on https
    surface as failed loads), reports the cumulative count over IPC,
    reset on navigation. Labelled this-page/this-visit and documented
    as an estimate (plain-http 403 responses and genuine 404s blur
    the line).
- Media controls (speaker):
  - Injected page script watches media elements (play/pause/
    volumechange/ended + MutationObserver + 1 s poll) and reports
    `{playing, muted, volume, title}` over IPC (`media`); title from
    `navigator.mediaSession.metadata` when the page sets it. Playing
    tabs show a speaker SVG (click toggles mute without switching
    tabs — controls eval JS on that tab's media elements). A media
    button appears in the toolbar ONLY while something plays,
    opening a small panel per playing tab: title or host,
    play/pause, volume slider, mute. Volume is per-tab across its
    media elements.
  - Honest limits: `<audio>`/`<video>` elements only (Web Audio API
    graph output is invisible/uncontrollable); no Media Session
    transport interception (no next/prev); `play()` may be rejected
    by autoplay policy and is best-effort.
- Calls & sharing (Meet/Zoom):
  - Tabs get wry `with_permission_handler`: Microphone/Camera →
    Default (wry leaves state untouched → WebView2 shows its native
    permission prompt, persisted by the WebView2 profile);
    Notifications → Deny; everything else Default. Internal pages
    (chrome/settings/new-tab) get no handler.
  - Screen sharing needs no app UI: WebView2 shows its native
    "Choose what to share" picker (Entire screen / Window / Tab) for
    `getDisplayMedia` — confirmed in wry/Tauri apps on Windows.
    Known upstream caveats (host app window listed under Window; a
    rare picker-close deadlock) are disclosed, not hidden. Verified
    live in RustBrave with a test page before claiming; if the
    picker/prompts misbehave live, the gap is recorded in the
    verification note instead of papered over.
- Toolbar organisation (clean/premium): exactly one new permanent
  control (shield, inside the address field) + transient media
  button only while playing. All new chrome surfaces reuse the theme
  variables, inline SVG icons, ≤250 ms transitions, and
  `prefers-reduced-motion` behaviour.
- YouTube honesty: domain rules block the DoubleClick/Google Ads
  endpoints behind many YouTube ad calls; in-stream video ads served
  from `*.googlevideo.com` still play — blocking that host breaks
  playback, and stripping ads from player responses needs engine
  response interception (not in wry; raw COM unsafe-banned).
  Cosmetic `##` rules remain unsupported by the parser (v1.3
  limitation). "No ads on YouTube" is therefore best-effort here,
  never absolute.
- New CLI (sandbox-provable core): `blocker [on|off]`,
  `shields <url> [up|down]`; `blocked` gains blocker-off and
  shields-down semantics. 16 new cases: blocker-none-default,
  blocker-set-off, blocker-set-on, blocker-upper, blocker-bad-value,
  blocker-corrupt-fallback, shields-up-default, shields-set-down,
  shields-set-up, shields-host-normalize, shields-bad-value,
  shields-missing-url, shields-bad-url, blocked-blocker-off,
  blocked-shields-down-same-host, blocked-shields-down-other-host.
  `help` and `gui-help` goldens updated (two new lines in both HELP
  texts). Panel/media/permissions/picker/seeding are proven by cargo
  tests (proxy counting, media IPC parsing, shields keying) + live
  UI harness, disclosed like favicon fetching.
- Plan (steps): store fields + CLI → blocked semantics → proxy
  shared state/counters → starter lists + seeding → shields UI →
  media watcher/popover → permissions → `spec check` → live harness
  (incl. getUserMedia/getDisplayMedia test pages, YouTube-domain
  check) → report. No app code until the cases are approved in your
  terminal.
- Verification (2026-12-14, approved cases 106/106, temporary UIA
  harnesses in the live dir, not shipped): `cargo test` 77 pass,
  clippy clean with `-D warnings`, no unsafe, no placeholders;
  release `rustbrave.exe` 1,644,032 bytes, launcher 359,424 bytes.
  Live v1.5 harness (`ui-v15-check.ps1`): first GUI run seeds both
  starter lists; a `localtest.me` tracker pixel is blocked by
  default (0 server hits, page shows blocked, panel shows the
  per-page count and "1 blocked all time"); toggling Shields down
  for the site lets the pixel through (server hit, page loaded);
  settings Privacy shows the persisted total ≥ 1. Media page
  (local WAV): tab speaker appears, media button + popover mute,
  volume 0.25 and pause all confirmed against the element's own
  reported state. Calls page (`probe-calls.ps1`): WebView2's native
  microphone prompt appears and is answered (the promise settles;
  this machine's OS-level mic privacy then rejects with
  NotAllowedError — device layer, not the browser), and
  `getDisplayMedia` opens the native Window/Entire Screen picker,
  which cancels cleanly (the host app's own window is listed under
  Window, a known WebView2-in-host quirk). The v1.4 harness
  re-passed in full (theme/favicon/loadbar/keyboard/min-size
  unchanged). Implementation notes found live: (a) the media
  button must toggle the `hidden` attribute — Chromium's UA
  `[hidden]{display:none!important}` beats author display rules,
  so inline-style toggling silently fails; (b) popover panels must
  grow `chrome_h()` or they render clipped below the toolbar
  strip; (c) an extra `}` in the injected page script silently
  killed the media/page-block watchers (found via `node --check`
  on the extracted script).

### v1.6 — real ad blocking: Brave adblock engine, cosmetic filtering, YouTube in-stream strip, floating panels, Ctrl+F/Ctrl+wheel (approved, implemented, verified)

- User-reported issues (2026-12-14, with screenshot): (1) YouTube
  in-stream ads still play even though Shields counts blocks;
  (2) opening Shields (and the other popover buttons) shows a
  blank void and pushes the page down instead of floating over
  it; (3) remove the magnifier (find) button — find activates via
  Ctrl+F instead — and zoom via Ctrl+mouse-wheel. Authorisation:
  Brave's `adblock-rust` crate may be used.
- Engine swap (hybrid, golden-preserving): network matching moves
  from the hand-written subset parser to the `adblock` crate
  (Brave's engine: full EasyList incl. `$options` — third-party,
  domain, important, media types — plus cosmetic rules). The
  bundled 16-domain list stays a code-level absolute pre-check.
  The existing `FilterSet::parse` remains for `lists` summaries/
  rule counts only (display), so `lists-*` goldens are unchanged;
  matching semantics for the `filter-*` subset cases are standard
  EasyList and are expected to keep passing (any flip is reported,
  never silently re-approved). The Engine lives behind
  `Arc<Mutex<Engine>>` shared by proxy threads, nav handler, CLI.
  Requests are built as `Request::new(url, source_url, type, "")`:
  nav = "document"; CONNECT = "other" (host-only, as today);
  HTTP infers a coarse type from Accept (image/script/stylesheet/
  media/document/other). One new dependency (`adblock = "0.11"`,
  exact pin at implementation); the std-only rule is lifted for
  this crate only, by explicit user authorisation.
- Cosmetic filtering: domain-specific hide selectors from
  `Engine::url_cosmetic_resources` are delivered to the page on
  navigation (init-script helper applies them as an injected
  `<style>` once `<head>` exists). Generic (non-domain) rules and
  procedural/scriptlet actions are NOT applied in v1.6
  (disclosed); domain rules cover the visible ad slots on most
  sites, including youtube.com's sponsored renderers.
- YouTube in-stream (the actual fix for issue 1): domain rules
  already block DoubleClick/Google Ads endpoints (20 blocked on
  the reported page), but the playable ad itself is requested
  after the player API (`/youtubei/v1/player`) returns
  `adPlacements`. The injected page script therefore wraps
  `fetch` (and, best-effort, `XMLHttpRequest`) for youtube.com
  hosts: when the blocker is on and Shields are up for the site
  (flag set by Rust per navigation), player-API JSON responses
  have `adPlacements` deleted before page code sees them; every
  failure path falls through to the original response untouched.
  With Shields down or the blocker off the wrapper is inert.
  Residual honesty: this is the standard players-strip technique,
  not engine-level interception — YouTube API changes can defeat
  it (ads return; playback is not broken by design), and
  server-inserted mid-roll cues beyond `adPlacements` are not
  addressed.
- Floating panels (issue 2): the chrome webview is created
  transparent; body/tabbar backgrounds move onto the tab strip
  and toolbar themselves, so expanded panel space shows the page
  through around the opaque popover cards (Shields/media float
  over content like Brave instead of pushing it down).
  History/downloads strips keep their opaque full-width panels.
  Verified live by screenshot; if WebView2 child-window
  transparency does not composite on this stack, the fallback is
  opaque panels at content height (disclosed in verification).
- Keyboard (issue 3): the find (magnifier) toolbar button is
  removed; Ctrl+F toggles find-in-page from page focus (existing
  page keydown path) and from chrome focus (new chrome keydown).
  Ctrl+L focuses the address bar from chrome focus too.
  Ctrl+wheel zooms the page (+/− one step per gesture burst,
  accumulated in the page script, default browser pinch-zoom
  prevented); implemented via the existing `key` IPC
  (`zoomin`/`zoomout` tokens → `step_zoom`).
- New cases (3): blocked-important-wins (`$important` block beats
  exception — flips vs the old subset engine, by design),
  blocked-cosmetic-only (cosmetic rules never network-block),
  blocked-domain-option (`$domain=` with no source does not
  match). No CLI surface changes; `help`/`gui-help` goldens
  unchanged. Engine/cosmetic/YouTube-strip/transparency/keyboard
  behaviours are proven by cargo tests (resource-type inference,
  important/third-party decisions, cosmetic resources for a
  youtube.com URL from a synthetic list) + live harness
  (YouTube watch page ad check, panel overlay screenshot,
  Ctrl+F findbar, Ctrl+wheel zoom step), disclosed like favicon
  fetching.
- Plan (steps): Cargo dep + engine load path (lists files →
  Engine) → governed decision via engine (proxy counters/nav/
  CLI unchanged in shape) → cosmetic delivery → YouTube strip →
  transparent chrome + panel CSS → find button removal + chrome
  keydown + Ctrl+wheel → `spec check` → live harness (incl.
  youtube.com watch page, screenshot review) → report. No app
  code until the cases are approved in your terminal.
- Verification (2026-12-14, approved cases 109/109, temporary UIA
  harnesses in the live dir, not shipped): `cargo test` 80 pass,
  clippy clean with `-D warnings`, no unsafe, no placeholders;
  release `rustbrave.exe` 4,486,144 bytes (adblock engine bulk),
  launcher 359,424 bytes. Live v1.6 harness (`ui-v16-check.ps1`):
  the exact reported YouTube watch URL now plays its content with
  no in-stream ad (debug-instrumented run proved both strip paths
  firing — embedded `ytInitialPlayerResponse` setter trap and
  fetch `/youtubei/v1/player` wrap — then instrumentation removed;
  clean-build screenshot confirms content playing, no Skip/
  Sponsored overlay); cosmetic `.ad-banner` hidden on the test
  page; find button absent from the toolbar (UIA: 0), Ctrl+F
  opens the findbar; Ctrl+wheel zoomed 100% → 125% (two steps).
  Transparency was attempted for floating panels and REVERTED:
  WebView2 child-webview transparency composites with persistent
  black artifacts on resize in this stack (screenshots), so
  panels are opaque at content height (SHIELDS_PANEL_H 288)
  instead — the page still shifts down while a panel is open;
  Brave-style true overlay would need a separate bubble window.
  The v1.5 and v1.4 harnesses re-passed in full (v1.5's picker
  step needed an Esc dismiss in the harness so the modal picker
  doesn't swallow the settings click; calls themselves verified
  in v1.5). Implementation notes found live: (d) removing the
  find button also required removing its `rbFind` class toggle —
  `getElementById('findbtn').classList` on null aborted the
  entire joined refresh eval (theme/loadbar/history/downloads/
  shields/media all dead downstream while tabs still rendered);
  (e) adblock 0.11.1 needs `default-features = false` minus
  `single-thread` (Engine is `!Send` otherwise) plus
  `embedded-domain-resolver` + `full-regex-handling`, and `rmp`
  pinned `=0.8.13` (rmp-serde 0.15.5 breaks on rmp 0.8.15);
  (f) engine empty-source counts as third-party (CONNECT gets
  `$third-party` coverage; CLI/nav pass self-source).

### Release 1.0.0 (2026-12-14)

- Public repo: https://github.com/jl485002170020-bit/rustbrave (MIT).
  Release `v1.0.0` ("Version 1") carries exactly one asset,
  `rustbravesetup.exe` (6,043,648 bytes at release time).
- Installer: standalone crate `tools/setup/` (own Cargo.toml and
  target dir — kept out of the root package because a third bin
  there breaks `spec check` binary discovery, which then runs the
  build-script artifact instead of the app; found live). Branded
  tao+wry wizard (wordmark page, install path, spinner,
  done/error states), per-user install to
  `%LOCALAPPDATA%\Programs\RustBrave`, Start-menu + Desktop
  shortcuts, HKCU uninstall registry entry, self-copy for
  `--uninstall` with detached temp-copy cleanup. Verified
  end-to-end live (`ui-setup-check.ps1`: install → launch from
  wizard → uninstall cleanup).
- Build: `pwsh tools\build-setup.ps1` (payloads first, then the
  setup crate, which embeds them via `include_bytes!`).

### Future-work feasibility spike (Context7 + pinned wry 0.58.2 source)

- Incognito tabs: FEASIBLE — `WebViewBuilder::with_incognito(bool)` exists
  (Context ignored; Windows needs WebView2 >= 101, this machine has 158).
- Console polish: FEASIBLE without unsafe — a second GUI-subsystem
  launcher binary spawning the console binary with CREATE_NO_WINDOW
  (std `CommandExt`), keeping RA spec-check's no-unsafe rule intact.
- Settings page: FEASIBLE — pure JSON settings + existing chrome IPC.
- Subresource blocking, extensions, download cancel/resume: BLOCKED in
  v1.x — wry exposes no request-interception, extension, or download
  operation handles; the raw COM routes need unsafe code that
  `spec check` rejects. Noted, not faked.

## Open questions

- [x] Build where: clean new standalone rustbrave (pure Rust + wry/WebView2), sivbrowse untouched — approved by user
- [x] What must v1 do: Lean MAX v1 — tabs, omnibox (URL or search), back/forward/reload, history, bookmarks, find-in-page, zoom, new-tab page, ad/tracker blocking lite. Downloads manager, incognito, sync and extensions later, each with its own spec cases — approved by user
- [x] Default search engine and omnibox rule: Google default. Text that looks like a URL (dot/no spaces, localhost/IP) navigates, adding https:// if missing; anything else is a Google search — approved by user
- [x] Privacy defaults: Balanced Brave-like — bundled lite blocklist blocks known trackers and ad domains, omnibox upgrades to https://, zero telemetry in RustBrave itself, no fingerprint spoofing in v1 — approved by user
- [x] Local data: JSON files under %APPDATA%\rustbrave\ (history.json, bookmarks.json), pure Rust with atomic writes, local-only with no sync in v1 — approved by user
- [x] Headless CLI: core only — `rustbrave resolve <text>` prints the final URL (navigate or Google search); `rustbrave blocked <url>` prints blocked/allowed; `--version`, `--help`; bad flag -> stderr + exit 2. Store logic proven by cargo tests + manual GUI check, disclosed in report — approved by user
- [x] Bad input: CLI empty/malformed/bad-flag -> stderr message, exit 2, empty stdout. GUI navigation failure -> in-tab RustBrave error page ("Can't reach this page" + Retry), tab and address bar preserved. Missing WebView2 runtime -> clear stderr message, exit 1, no auto-download in v1 — approved by user
- [x] Platforms: Windows-only for v1 (wry/WebView2, verified on this machine); other platforms later with their own verification — approved by user
- [x] REA reverse-engineering target: installed Brave at C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe (v159.1.101.63). REA evidence shapes replicated Brave behaviour for RustBrave v1 (blocking, defaults, feature list); it is not a line-by-line Chromium translation — approved by user
- [x] Appearance: light theme only, Brave-like full chrome (toolbar with home/history-style buttons) — approved by user
- [x] Console polish architecture: second GUI-subsystem binary `rustbrave-gui.exe` double-click-spawns the real `rustbrave.exe` with CREATE_NO_WINDOW (pure std `CommandExt`, no unsafe); terminal CLI use stays on `rustbrave.exe`. If the WebView2 runtime is missing (no `msedgewebview2.exe` under the Evergreen Application folders), the launcher spawns with a visible console instead so the child's stderr error shows — approved by user
- [x] Console polish launcher arguments: no args = detached CREATE_NO_WINDOW spawn, launcher exits 0; with args = forward to sibling rustbrave.exe inheriting stdio, wait, propagate exit code; --version/--help answered by the launcher itself — approved by user
- [x] Console polish launcher CLI: launcher `--version`/`--help` print text identical to the main binary (`rustbrave 0.1.0` + main usage) — the spec runner's binary glob resolves `rustbrave*` to `rustbrave-gui.exe` first (`-` < `.`), so identical self-contained output passes whichever binary it selects for the v1 cases; two spec cases on the gui binary pin this. Sibling-path resolution, spawn-mode decision, and runtime-missing fallback proven by cargo unit tests + live launch tests, disclosed like the store — approved by user, output-identity revised after runner evidence
- [x] Settings v1.2 scope: search engine choice only (Google / DuckDuckGo / Brave Search) via gear panel in chrome, persisted in `settings.json` in the data dir; no settings file means Google, so all approved v1/v1.1 cases stay valid in a clean sandbox — approved by user
- [x] Settings v1.2 CLI: `rustbrave search-url google|duckduckgo|brave <text…>` prints that engine's search URL (resolve's form-encoding); unknown engine or missing engine/text -> stderr exit 2 (exact messages pinned in cases). `resolve` (CLI + GUI omnibox) honors `settings.json` engine; absent file = Google. Endpoints: `google.com/search?q=`, `duckduckgo.com/?q=`, `search.brave.com/search?q=` — approved by user
- [x] Settings v1.2 bad settings file: missing/corrupt/unknown/wrong-typed `settings.json` silently falls back to Google (existing corrupt-store precedent, cargo-tested); file untouched until the user picks an engine, which overwrites it atomically — approved by user
- [x] Incognito v1.2 opening: tab-bar incognito button next to `+` plus Ctrl+Shift+N (page keydown IPC, standard Chrome/Brave shortcut); both create and switch to a new incognito tab — approved by user
- [x] Incognito v1.2 history: NEVER record incognito navigations or titles in history.json, via any write path (navigate handler, title poll, star sync) — enforced by one core should-record check, cargo-tested — approved by user
- [x] Incognito v1.2 bookmarks/downloads: both allowed — downloads run the normal pipeline (partials, dedup, dangerous-hold) and bookmark star saves to normal bookmarks.json; cookies/cache never persist (WebView2 incognito profile), history never records (previous decision) — approved by user
- [x] Incognito v1.2 appearance: tab title prefixed `Incognito:` plus a distinct purple-grey tab tint, so private tabs are unmistakable at a glance — approved by user
- [x] Incognito v1.2 proof: no new CLI — core `should_record(is_incognito, url)` cargo-tested for every history write path; live GUI proof (incognito navigation leaves history.json untouched while a normal tab records; badge screenshot; cookie set in incognito gone after tab close via local-server Cookie log) — approved by user
- [x] Downloads v1.1 save behavior: auto-save into the system Windows Downloads folder, no dialog; downloads panel shows progress with open-file/open-folder — approved by user
- [x] Downloads v1.1 filename rules: Content-Disposition filename first, else URL last segment (percent-decoded), else `download`; then sanitize — strip directory parts, replace `<>:"/\|?*` and control chars, trim trailing dots/spaces, `_` prefix for reserved Windows names (CON, PRN, AUX, NUL, COM1-9, LPT1-9), length cap. Exact edges pinned in spec cases — approved by user
- [x] Downloads v1.1 collisions: rename as `name (1).ext`, `name (2).ext`, never overwrite an existing file (Chrome-style). Disk dedup proven by cargo tests, disclosed like the store — approved by user
- [x] Downloads v1.1 partial files: write to `<final name>.crdownload`, rename to the deduped final name only on completion (Chrome-style) — approved by user
- [x] Downloads v1.1 UI: downloads panel (toolbar Downloads button) listing name/size/status; per item open file, open containing folder, plus clear-finished. Cancel omitted: wry/WebView2 exposes no cancel/pause/progress handle (Context7 + pinned source verified at implementation); progress shown from the .crdownload partial size. Resume/retry deferred — approved by user, cancel clause resolved by evidence
- [x] Downloads v1.1 safety: dangerous types (.exe/.msi/.bat/.cmd/.ps1/.vbs/.js/.jar/.scr/.com/.reg/.lnk…) complete into the .crdownload partial and are held un-promoted until the user picks Keep anyway (rename) or Discard (delete) in the panel (Chrome-like) — approved by user
- [x] Downloads v1.1 headless CLI: `rustbrave download-name <url> [filename]` prints the sanitized final filename pre-dedup, exit 0; missing/empty URL -> `rustbrave download-name: missing URL` on stderr, exit 2. Disk dedup + dangerous-hold proven by cargo tests + live GUI check, disclosed like the store. `--help` gains a download-name line, so the v1 `help` case is re-approved with all new cases — approved by user
- [x] v1.4 dark mode: Light/Dark/System setting in settings.json (default system, system resolves via registry in GUI only), CSS-variable theming applied live to all internal pages, web content never force-darkened (no WebView2 API) — approved by user
- [x] v1.4 settings page: `rustbrave://settings` internal page replaces the gear panel; Appearance, Search engine, Privacy (blocklist on/off + overview), Clear browsing data (history/downloads-list/favicon-cache), About — approved by user
- [x] v1.4 favicons: real favicons — the page fetches its own same-origin icon and hands the bytes to Rust as a base64 data URL over IPC (`fav`; Rust-side fetching is impossible with std: no TLS client), cached per host (www. stripped) under favicons\, served from cache offline, LRU 2 MB cap, incognito reads but never writes; cross-origin-without-CORS or missing icon → letter-tile fallback (FNV-1a 32-bit over keyed host, fixed 12-color palette, first char else `?`) — approved by user (revised from letter-tiles-only after first answer)
- [x] v1.4 loading UI: thin indeterminate progress bar over the page area + tab spinner driven by wry with_on_page_load_handler Finished plus loading-marked-when-we-initiate (wry maps Started to WebView2 ContentLoading, which does not fire for every navigation — verified live 2026-12-14) — approved by user
- [x] v1.4 essentials: Ctrl+L focus address bar, Ctrl+T/W/Tab keyboard set via existing page-keydown IPC; home button and zoom indicator deliberately not selected — approved by user
- [x] v1.5 shields: default-on blocking (bundled starter lists seeded on first GUI run, proxy always starts), global blocker toggle (settings.json + CLI), per-site shields_off + Brave-style panel with page/all-time blocked counts: verified 2026-12-14 live (seeded lists block by default, panel counts, shields-down unblocks, settings total); HTTPS per-site attribution limits as specified
- [x] v1.5 media: tab speaker indicator + click-to-mute, transient media popover (play/pause, volume, title) for audio/video elements: verified 2026-12-14 live (speaker on tab, media button/popover mute, volume 0.25 and pause all drive the element)
- [x] v1.5 calls: mic/camera via WebView2 native permission prompt, notifications denied, native getDisplayMedia tab/window/screen picker verified live: verified 2026-12-14 (native prompt answered and settles — OS mic privacy decides the device outcome here; native Window/Entire Screen picker opens and cancels cleanly)
- [x] v1.6 engine: network matching via Brave adblock-rust (full EasyList $options), bundled list stays absolute, cosmetic domain rules injected per site: verified 2026-12-14 (109/109 cases; $important flips vs the old subset engine by design; cosmetic banner hidden live)
- [x] v1.6 youtube/panels/keys: player-API adPlacements strip on youtube.com (fetch/XHR wrap, gated by blocker+Shields), floating transparent-chrome panels, find button removed (Ctrl+F), Ctrl+wheel zoom: verified 2026-12-14 (same reported video now plays ad-free; transparency reverted — black compositing artifacts — panels opaque at content height instead; Ctrl+F findbar and Ctrl+wheel 100%→125% live)

- [x] v1.7 cosmetic depth: generic class/id hiding (`##` rules via engine `hidden_class_id_selectors` with per-URL exceptions, generichide respected) and procedural `:style()` CSS, composed in `core::url_cosmetic`/`generic_cosmetic_css` (1MB stylesheet cap, breakout-char guard), requested by `PAGE_SCRIPT` at document start and re-swept on DOM mutation; CSS-only by design (list scriptlets are never executed). Verified live 2026-12-15: specific, generic and styled slots hidden, control element untouched; blocker-off and Shields-down show everything
- [x] v1.7 floating panels: history/downloads/Shields/media render in a reusable opaque native popup (tao owner window, skip-taskbar, borderless) hosting one wry child webview that shares the chrome webview's environment (a second environment is rejected with 0x8007139F). Opening a panel never moves the page (chrome height is constant). Dismissal: Esc (webview + window level), toggle button, mousedown outside (chrome toggles exempted, page clicks). In-chrome strips remain as fallback if popup creation fails. Verified live 2026-12-15 (rects, bounds-constant layout log, +1 WebView2 process one-time)
- [x] v1.7 Ember Ink theme: warm paper (#fffdf8/#ece7de) and ink (#201c17/#16130f) surfaces with ember-orange accent (`#c14e08` light / `#ff8a3d` dark, contrast-checked >= 4.5:1 for text pairs) across chrome, new-tab, settings and panels; design tokens only, layout metrics unchanged, reduced-motion blocks preserved
- [x] v1.7 suggestions: ranked local omnibox/new-tab suggestions (URL-prefix > URL-substring > title; bookmarks win ties/dedup), address-bar dropdown hosted in the popup anchored to the measured address-bar rect (in-chrome rendering would clip at the toolbar-high chrome webview), keyboard navigation with listbox/activedescendant ARIA, debounce + stale-reply dropping. Opt-in remote completions fetched in Rust over HTTP from Google's suggest endpoint (Google/DuckDuckGo engines, off by default, disclosed in Settings). Headless `rustbrave suggest <text>` prints ranked `url<TAB>title<TAB>kind` lines; cases suggest-basic/-empty/-no-match added, help/gui-help goldens updated for the new line - all five pending user re-approval (`rust-anything spec approve`), 109/109 previously approved cases still pass
- [x] v1.7 verification: fmt/clippy (`-D warnings`)/90 cargo tests/spec gate green; live probes re-run (network control/block, cosmetic 3-phase, panels, local+remote suggestions); idle startup (~105-140ms to window) and RAM unchanged vs pre-upgrade baseline (popup webview is lazy, +1 process only after first open); release binary 4,653,568 B (was 4,486,144 B)

### v2.0 (2026-12-16) - RustBrave 2.0: hardening, New Tab shortcuts, UI extraction, wallpaper, favicons in panel/New Tab (implemented, verified)

- [x] v2.0 audit: full 2.0 audit recorded in `docs/AUDIT-2026-12-16.md` (P0-P3 findings with file/line evidence) - baseline for all v2.0 work
- [x] v2.0 P0 fixes (commit `3c6a11e`): the audit's P0-A/B/C/D findings fixed with dedicated cargo tests
- [x] v2.0 IPC/proxy hardening (commit `de6abc8`): IPC dispatch and loopback-proxy request paths hardened per audit; existing verified-events/list-updater/favicon/interception work preserved
- [x] v2.0 New Tab shortcuts (commit `7668d0d`): persistent shortcut tile grid on the Ember Ink New Tab, max 12 (`MAX_SHORTCUTS`), stored in `top_sites.json` (atomic writes via the normal store); add, edit, reorder (buttons or drag) and remove with a 5-second undo; duplicate and invalid-URL checks; mutations only from normal (non-settings, non-incognito) New Tab - incognito hides shortcuts, the add tile and wallpaper. Distinct from the auto-generated recent-sites chips
- [x] v2.0 UI extraction (commit `6437fb2`): chrome/new-tab/settings/panel HTML+CSS+JS moved out of Rust string literals into `src/ui/`, compiled in with `include_str!`; `node tools\check-ui.mjs` (5/5) guards asset wiring
- [x] v2.0 custom wallpaper (commit `bf5def0`, 9 files +181/-16): chosen in Settings, downscaled/re-encoded in the Settings page via canvas (max 1600x1000, JPEG quality 0.82, fallback 0.7), sent as base64; native side validates the data-URL prefix, base64 body, JPEG magic bytes and a 2 MiB cap, then writes `<data_dir>\wallpaper.jpg` atomically (`.tmp` + rename). New Tab embeds it as `--nt-wall` behind a theme-aware `--nt-wash` wash; `refresh_newtabs` pushes `rbWallpaper(json)` before `rbTopRender(json)`. Settings payload carries `"wallpaper": <exists>`. Never shown in incognito. Cargo test `wallpaper_data_url_rejects_invalid_files` covers missing/non-JPEG/oversized rejection and a valid JPEG round-trip
- [x] v2.0 favicons in panel/New Tab: recent-sites chips and bookmark tiles render cached favicons (`.chipico`/`.pico` elements appear only when the favicon cache has entries - sandbox probe showed `recentIcons:0/bookmarkIcons:0` with an empty cache, which is expected, not a failure)
- [x] v2.0 verification (2026-12-16): `cargo fmt --check` exit 0; `cargo check` clean; `cargo clippy -- -D warnings` clean; 118 binary tests + 3 launcher tests pass; `node tools\check-ui.mjs` 5/5; release build 7,562,240 B; `pwsh tools\build-setup.ps1` -> `dist\rustbravesetup.exe` 9,123,840 B; `rust-anything spec check .` 112/112 cases; 4 `unsafe` uses all annotated `// SAFETY:`; no placeholders
- [x] v2.0 live wallpaper proof (CDP, sandbox data dir): New Tab computed `has-wall: true` with `url(data:image/jpeg;base64,/9j...)`; Settings shows "Custom wallpaper set. Change image / Remove" after set and "not set. Choose image" after clear; a bogus PNG data URL is rejected. Screenshot: `stage2-rustbrave.png`
- [x] v2.0 perf spot-checks: `rustbrave.exe --help` ~325 ms (cold process spawn), `--version` ~11.5 ms; full startup/RAM comparison in `docs/PERFORMANCE-2026-12-16.md` vs the Dec-16 baseline
- [x] v2.0 unverified (disclosed): authenticated-site compatibility (Discord, Gmail, Classroom, Docs, Meet, ChatGPT, Gemini, M365) - no credentials available in this environment, reported as unverified in `docs/COMPAT-2026-12-16.md`
