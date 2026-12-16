# RustBrave 2.0 - Performance Report (2026-12-16)

Baseline: `docs/AUDIT-2026-12-16.md` section 10 (measured at `604cda9`),
which itself re-measured the redesign-round numbers. All v2.0 numbers were
measured on the same machine (Windows 11, WebView2 158, 125% DPI) against
the fresh release build.

## 1. Binary and installer size

| Artifact | Baseline (`604cda9`) | After 2.0 (`bf5def0`) | Delta |
|---|---|---|---|
| `rustbrave.exe` (release) | 7,476,736 B | 7,562,240 B | +85,504 B (+1.1%) |
| `dist\rustbravesetup.exe` | 9.04 MB (prior measurement) | 9,123,840 B | ~+0.7% |

The +1.1% binary covers the shortcut store/UI, wallpaper pipeline, scope
plumbing, proxy hardening, and the fact that UI assets moved to
`include_str!` (same bytes, different home).

## 2. Process-level spot checks (this round, release build)

| Probe | Result |
|---|---|
| `rustbrave.exe --help` (cold process spawn) | ~325 ms |
| `rustbrave.exe --version` | ~11.5 ms |

`--version` short-circuits before store/engine work; `--help` includes the
full-list CLI verdict path context, consistent with the audited ~572 ms
full-list verdict figure being dominated by engine parsing, not process
overhead.

## 3. Startup and RAM - status vs baseline

- Baseline idle window creation was ~255 ms (audit section 10) and the
  v1.7 round measured ~105-140 ms to window on warm start. 2.0 adds no new
  startup work on the hot path: UI assets are compile-time `include_str!`
  (no file I/O), the shortcut store and wallpaper are loaded lazily with
  the New Tab payload (one small JSON read + one optional file stat/read),
  and the popup webview stays lazy.
- The WebContext migration runs once on first launch after upgrade and
  then never again.
- **Not re-measured this round:** idle RAM with many tabs and warm-start
  window-creation timing. Nothing in the 2.0 diff touches the tab-creation
  or event-loop hot paths, and the audit's profile findings (largest
  resident components) are unchanged structurally. Stated rather than
  implied - no number is claimed without a fresh measurement.

## 4. Latency-sensitive changes and their guardrails

| Change | Latency risk | Guardrail |
|---|---|---|
| Proxy defers to native interception | One extra flag check, not a round trip | Decision tests; fallback path unchanged |
| Proxy worker cap (256) + timeouts | Prevents unbounded threads from a flood | 503 overflow; authority rejected pre-DNS |
| New Tab payload (shortcuts + wallpaper) | Data-URL size | 2 MiB native cap; wallpaper read once per refresh |
| `refresh_newtabs` extra push (`rbWallpaper`) | One IPC before `rbTopRender` | Ordered push, no extra webview evaluation pass |

## 5. What would regress and how to check

If future work touches the New Tab payload builder or the proxy decision
path, re-run: cold `--help` timing, a warm-start window-creation timing,
and the idle RAM profile - the audit's measurement recipes are the
baseline.
