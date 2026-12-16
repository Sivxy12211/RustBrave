# UI assets

The browser chrome, panels and pages are static assets compiled into the
binary with `include_str!`. `src/gui.rs` assembles them and injects JSON
payloads; everything presentational lives here.

| File | Used by | Notes |
| --- | --- | --- |
| `chrome.html` | tab strip, toolbar, bookmarks bar, downloads, find bar | full document |
| `panel.html` | Shields / history / bookmarks / downloads side panel | full document |
| `newtab.css`, `newtab.body.html`, `newtab.js` | New Tab page | CSS fragment with `<style>`, body markup, classic script |
| `settings.css`, `settings.body.html`, `settings.js` | Settings page | body contains `@@LOGO@@` placeholder |
| `page.js` | every content page | WebView2 initialization script |

## Conventions

- Colors come from CSS custom properties. Every surface defines the same
  semantic tokens (`--*-bg`, `--*-fg`, `--*-dim`, `--*-border`, `--*-accent`,
  `--*-focus`) for light and `html[data-theme="dark"]`. Add new colors as
  tokens, not literals.
- Animations are short (≤ 220 ms), use transform/opacity, and are disabled
  under `prefers-reduced-motion: reduce`.
- Scripts are classic scripts (no modules, no build step). They talk to the
  native layer through `window.ipc.postMessage` with tab-separated commands.
- Do not add remote fonts or scripts. Assets must work offline.
- Run `node tools/check-ui.mjs` after editing any script; CI runs the same
  check.
