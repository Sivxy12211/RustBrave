// Syntax-check the browser's UI scripts.
//
// The pages live in src/ui/: chrome/panel are complete documents with an
// inline <script>, while page/newtab/settings are plain classic scripts
// assembled by gui.rs. Compiling each with vm.Script catches syntax errors
// without running the code.
import { readFileSync } from "node:fs";
import { Script } from "node:vm";

let checked = 0;
let failed = 0;

function check(name, source) {
  try {
    new Script(source, { filename: name });
    checked += 1;
    console.log(`ok   ${name} (${source.length} chars)`);
  } catch (err) {
    failed += 1;
    console.error(`FAIL ${name}: ${err.message}`);
  }
}

for (const file of ["newtab.js", "settings.js", "page.js"]) {
  check(`src/ui/${file}`, readFileSync(new URL(`../src/ui/${file}`, import.meta.url), "utf8"));
}

for (const file of ["chrome.html", "panel.html"]) {
  const html = readFileSync(new URL(`../src/ui/${file}`, import.meta.url), "utf8");
  const start = html.indexOf("<script>");
  const end = html.indexOf("</script>");
  if (start < 0 || end < start) {
    failed += 1;
    console.error(`FAIL src/ui/${file}: no inline <script> block`);
    continue;
  }
  check(`src/ui/${file}`, html.slice(start + "<script>".length, end));
}

if (failed > 0) {
  console.error(`${failed} UI script(s) failed`);
  process.exit(1);
}
console.log(`${checked} UI script(s) passed`);
